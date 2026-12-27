"""Replay actual sealed Direct writes in SQLite, measure Windows disk traffic.

The SQL comparison is a storage replay. It keeps existing records and
checkpoint contents. It does not replace the live Rust storage engine.
"""
import argparse
from hashlib import sha256
import json
import sqlite3
from pathlib import Path
import tempfile
import time
from statistics import median

import buffered_cycle
from direct_v2_cases import CASES, Peer, inspect, pair, transport, write
from windows_disk import Disks, Ntfs, cluster_size, difference

MARKER = 44


def capture(exe, root, group):
    """Stop only fresh synthetic owners with the existing fault fixture.

    Use the sealed files after releasing the native writer locks. All bytes
    are transient. Measure ordinary live delivery separately without stops.
    """
    def freeze(peer):
        peer.stop(crash=True)
        items = {}
        for name, (size, digest) in peer.sessions[-1]["profile_files"].items():
            data = (peer.path.parent / name).read_bytes()
            assert len(data) == size and sha256(data).hexdigest() == digest
            # The live profile catalog is outside the dialog writer and
            # changes only during these artificial close/reopen operations.
            if Path(name).parts[0] == peer.path.name + ".chats":
                items[name] = data
            elif name == peer.path.name and name not in catalogs:
                catalogs[name] = data
            else:
                assert name in (peer.path.name, peer.path.name + ".lock")
        peer.start()
        peer.ready()
        return items

    def append(before, after):
        log, = [name for name in before if before[name] != after[name]]
        assert log.endswith((".kgj0", ".kgj1")) and len(before[log]) >= MARKER
        head = before[log][:-MARKER]
        assert after[log].startswith(head)
        entry = after[log][len(head):]
        assert len(entry) > MARKER * 2
        return entry

    catalogs = {}
    commands = CASES["one_way"]
    assert len(commands) == 40 and all(len(c.body.encode()) == 17 for c in commands)
    with pair(exe, "Segmented", root=root) as (a, b):
        assert a.native and b.native
        events = []
        for n in (1, 2):
            c = commands[n - 1]
            payload = dict(request=list(bytes.fromhex(c.request)), text=c.body)
            event = a.call("send", payload)
            assert event == transport(a, b, "original", n)
            assert b.call("flush") == dict(number=n, event=event)
            assert transport(b, a, "receipt", n) == 0
            events.append(event)
        assert [p.call("checkpoint") for p in (a, b)] == [1, 1]
        initial = [freeze(p) for p in (a, b)]
        previous = initial[0]
        frames = []
        for offset in range(2, 40, group):
            rows = [[list(bytes.fromhex(c.request)), c.body] for c in commands[offset:offset + group]]
            if group == 1:
                fresh = [a.call("send", dict(request=rows[0][0], text=rows[0][1]))]
            else:
                fresh = a.call("send_ready", rows)
            assert len(fresh) == len(rows)
            events.extend(fresh)
            current = freeze(a)
            frames.append(append(previous, current))
            previous = current
            for i, (request, _) in enumerate(rows):
                assert a.call("lookup", request) == [offset + i + 1, fresh[i]]
            assert a.call("status")["debt"] == len(events) - 2
        assert len(events) == 40
        for n in range(3, 41):
            assert transport(a, b, "original", n) == events[n - 1]
        assert b.call("flush") == dict(number=40, event=events[-1])
        assert transport(b, a, "range", [3, 40]) == 0
        acked = [freeze(p) for p in (a, b)]
        ack = append(previous, acked[0])
        received = append(initial[1], acked[1])
        new, = acked[1].keys() - initial[1].keys()
        assert new.endswith(".pending")
        assert [p.call("checkpoint") for p in (a, b)] == [2, 2]
        final = [freeze(p) for p in (a, b)]
        assert final[1][str(Path(new).with_suffix(".block"))] == acked[1][new]
        interval = b.call("range_proof", [3, 40])
        assert a.call("status")["debt"] == 0
        for n, event in enumerate(events, 1):
            sent = inspect(a, n, True)
            assert sent == inspect(b, n, False)
            assert sent[0]["text"] == commands[n - 1].body and sent[1] == event
            buffered_cycle.checked_member(a, b, n, interval if n > 2 else None)
        assert all(s["exit"] == 73 for p in (a, b) for s in p.sessions[:-1])
    assert all(p.sessions[-1]["exit"] == 0 for p in (a, b))
    return dict(catalogs=catalogs, init=[a.init, b.init], events=events,
                initial=initial, frames=frames, previous=previous, acked=acked, final=final,
                ack=ack, received=received, pending=new, group=group)


def connect(path, size):
    db = sqlite3.connect(path, isolation_level=None)
    db.execute(f"PRAGMA page_size={size}")
    db.execute("PRAGMA temp_store=MEMORY")
    assert db.execute("PRAGMA journal_mode=WAL").fetchone() == ("wal",)
    db.execute("PRAGMA synchronous=FULL")
    db.execute("PRAGMA wal_autocheckpoint=0")
    assert db.execute("PRAGMA page_size").fetchone() == (size,)
    assert db.execute("PRAGMA synchronous").fetchone() == (2,)
    assert db.execute("PRAGMA wal_autocheckpoint").fetchone() == (0,)
    return db


def checkpoint(db):
    assert db.execute("PRAGMA wal_checkpoint(TRUNCATE)").fetchone() == (0, 0, 0)


def initialize(path, size, state):
    db = connect(path, size)
    db.execute("BEGIN")
    db.execute("CREATE TABLE objects(name TEXT, body BLOB NOT NULL)")
    db.execute("CREATE TABLE frames(id INTEGER PRIMARY KEY, entry BLOB NOT NULL)")
    db.executemany("INSERT INTO objects VALUES(?,?)", sorted(state.items()))
    db.execute("COMMIT")
    checkpoint(db)
    return db


def append(db, entry, pending=None):
    db.execute("BEGIN")
    if pending:
        db.execute("INSERT INTO objects VALUES(?,?)", pending)
    db.execute("INSERT INTO frames(entry) VALUES(?)", (entry,))
    db.execute("COMMIT")


def cut(db, old, target):
    db.execute("BEGIN")
    for name in old.keys() - target.keys():
        assert db.execute("DELETE FROM objects WHERE name=?", (name,)).rowcount == 1
    for name, body in sorted(target.items()):
        if name not in old:
            db.execute("INSERT INTO objects VALUES(?,?)", (name, body))
        elif body != old[name]:
            assert db.execute("UPDATE objects SET body=? WHERE name=?", (body, name)).rowcount == 1
    db.execute("DELETE FROM frames")
    db.execute("COMMIT")
    checkpoint(db)


def extract(db):
    state = dict(db.execute("SELECT name, body FROM objects"))
    frames = list(db.execute("SELECT entry FROM frames ORDER BY id"))
    if frames:
        journal, = [name for name, data in state.items()
                    if name.endswith((".kgj0", ".kgj1")) and len(data) == MARKER]
        for (frame,) in frames:
            state[journal] = state[journal][:-MARKER] + frame
    return state


def verify(exe, root, source, recovered, stage):
    """Use a fresh disposable copy, before clean-up, outside measured windows."""
    with tempfile.TemporaryDirectory(dir=root) as work:
        for i, peer_files in enumerate(recovered):
            role = str(i)
            for name, body in peer_files.items():
                assert Path(name).parts[0] == role + ".chats"
                item = Path(work) / name
                assert item.resolve().is_relative_to(Path(work).resolve())
                item.parent.mkdir(parents=True, exist_ok=True)
                with item.open("xb") as f:
                    f.write(body)
            path = Path(work) / role
            path.write_bytes(source["catalogs"][role])
            path.with_suffix(".lock").touch(exist_ok=False)
            p = Peer(exe, path, "Segmented")
            p.init = dict(source["init"][i], path=str(path))
            try:
                p.start()
                p.ready()
                count = 2 if stage == "sent" and i else 40
                assert p.call("status")["debt"] == (38 if not i and stage == "sent" else 0)
                for n in range(1, count + 1):
                    row, event = inspect(p, n, not i)[:2]
                    assert event == source["events"][n - 1]
                    assert row["text"] == CASES["one_way"][n - 1].body
                    if not i:
                        c = CASES["one_way"][n - 1]
                        assert p.call("lookup", list(bytes.fromhex(c.request))) == [n, event]
                if not i and stage != "sent":
                    interval = p.call("covered", 40)
                    assert interval["bounds"]["first"] == 3 and interval["bounds"]["last"] == 40
                p.stop()
            finally:
                p.cleanup()


def replay(exe, root, source, size, observe, validate=False):
    a0, b0 = source["initial"]
    pending = source["pending"]
    inputs = source["acked"]
    with tempfile.TemporaryDirectory(dir=root) as work:
        paths = [Path(work) / f"{i}.db" for i in range(2)]
        owners = [initialize(path, size, s) for path, s in zip(paths, (a0, b0), strict=True)]

        def restored(stage, reference):
            got = []
            for path in paths:
                reader = connect(path, size)
                try:
                    assert reader.execute("PRAGMA integrity_check").fetchall() == [("ok",)]
                    got.append(extract(reader))
                finally:
                    reader.close()
            assert got == reference
            if validate:
                verify(exe, root, source, got, stage)

        try:
            a, b = owners
            observe("initial")
            for frame in source["frames"]:
                append(a, frame)
                observe("send")
            if validate:
                restored("sent", [source["previous"], b0])
            append(b, source["received"], (pending, inputs[1][pending]))
            observe("receive")
            append(a, source["ack"])
            observe("ack")
            if validate:
                restored("acked", inputs)
            for db, old, target in zip(owners, inputs, source["final"], strict=True):
                cut(db, old, target)
            observe("cut")
            assert all(Path(str(path)+"-wal").stat().st_size == 0 for path in paths)
        finally:
            for db in owners:
                db.close()
        restored("final", source["final"])
        return sum(path.stat().st_size for path in paths)


def evidence(source):
    def total(objs):
        return sum(len(x) for x in objs.values())

    return dict(group=source["group"], lengths=[len(x) for x in source["frames"]],
                receive=len(source["received"]) + len(source["acked"][1][source["pending"]]),
                ack=len(source["ack"]), final=[total(x) for x in source["final"]],
                events=sha256(bytes(x for row in source["events"] for x in row)).hexdigest(),
                stages_verified=["sent", "acked", "final"])


def report(samples):
    assert [name for name, _ in samples] == [
        "pre", "initial", *(["send"] * (len(samples) - 6)), "receive", "ack", "cut", "post"]
    s = [x for _, x in samples]
    delta = dict(before=difference(s[0], s[1]), sends=difference(s[1], s[-5]),
                 receive=difference(s[-5], s[-4]), ack=difference(s[-4], s[-3]),
                 delivery=difference(s[1], s[-3]), cut=difference(s[-3], s[-2]),
                 whole=difference(s[1], s[-2]), after=difference(s[-2], s[-1]))
    for key, value in delta["whole"].items():
        assert value == sum(delta[k][key] for k in ("sends", "receive", "ack", "cut"))
    quiet = not any(delta[k][field] for k in ("before", "after")
                    for field in ("disk_bytes", "ntfs_user_bytes", "ntfs_meta_bytes"))
    return dict(quiet=quiet, spans=delta)


def measure(exe, root, source, disk, ntfs, size, wait, schedule=None):
    group = source["group"]
    samples, postponed = [], []

    def snap(label):
        samples.append((label, disk.snapshot() | ntfs.snapshot()))

    def observe(label, peers=None):
        if label == "initial":
            if peers:
                assert all(p.native and p.path.resolve().is_relative_to(root) for p in peers)
            time.sleep(0.35)
            snap("pre")
            for attempt in range(wait + 1):
                time.sleep(1)
                snap("initial")
                window = difference(samples[0][1], samples[1][1])
                if attempt == wait or not any(window[k] for k in (
                        "disk_bytes", "ntfs_user_bytes", "ntfs_meta_bytes")):
                    return
                postponed.append(samples.pop(0)[1])
                samples[0] = ("pre", samples[0][1])
        else:
            if schedule:
                # The continuous Rust exchange includes the link, the receipt
                # checks and 38 commands. Equalize exposure to background I/O
                # using observed cumulative offsets, without polling.
                offset = schedule[len(samples) - 2]
                remaining = samples[1][1]["elapsed_ns"] + offset - time.perf_counter_ns()
                if remaining > 0:
                    time.sleep(remaining / 1e9)
            snap(label)
            if label == "cut":
                time.sleep(1)
                snap("post")

    if size:
        length = replay(exe, root, source, size, observe)
        result = dict(file_bytes=length)
    else:
        trial = buffered_cycle.run(exe, True, True, True, root=root, observe=observe,
                                   send_group=group)
        assert trial["cost"] == buffered_cycle.check(trial)
        # A fresh session can vary in encoded size. Report all mismatches
        # and preserve the measured trial instead of triggering a new run.
        assert trial["cost"]["send"]["syncs"] == len(source["frames"])
        result_delta = dict(send=trial["cost"]["send"]["bytes"] - sum(map(len, source["frames"])),
                            ack=trial["cost"]["ack"]["bytes"] - len(source["ack"]),
                            receive=trial["cost"]["receive"]["bytes"] - evidence(source)["receive"])
        result = dict(native=trial, size_delta=result_delta)
    assert len(samples) == 6 + (len(source["frames"]) if size else 38)
    return dict(group=group, page=size, samples=samples, postponed=postponed,
                **report(samples), **result)


def summarize(rows):
    for group in sorted({r["group"] for r in rows}):
        for size in sorted({r["page"] for r in rows}):
            all_rows = [r for r in rows if (r["group"], r["page"]) == (group, size)]
            for subset in (all_rows, [r for r in all_rows if r["quiet"]]):
                if subset:
                    print(group, size, len(subset), *[
                        median(r["spans"][phase]["disk_bytes"] for r in subset) / 1024
                        for phase in ("sends", "delivery", "cut", "whole")],
                        median(r["spans"]["whole"]["disk_calls"] for r in subset))


def timing(reference, i, group):
    row, = [r for r in reference["rows"]
            if r["round"] == i and r["group"] == group and r["page"] == 0]
    assert buffered_cycle.check(row["native"]) == row["native"]["cost"]
    assert report(row["samples"])["spans"] == row["spans"]
    start = row["samples"][1][1]["elapsed_ns"]
    # Only the first send in each group writes. Charge the intervening
    # network commands to that group, through its last delivery.
    samples = row["samples"][2:40]
    deadlines = [samples[min(j + group, len(samples)) - 1] for j in range(0, 38, group)]
    deadlines.extend(row["samples"][40:43])
    return [point["elapsed_ns"] - start for _, point in deadlines]


def run(exe, root, instance, repeats, wait, pages, pace_from):
    root.mkdir(exist_ok=False)
    checksum = sha256(exe.read_bytes()).hexdigest()
    data = dict(image=checksum, sqlite=sqlite3.sqlite_version, instance=instance,
                cluster=cluster_size(root), repeats=repeats, rows=[], fixtures={},
                script=sha256(Path(__file__).read_bytes()).hexdigest())
    reference = None
    if pace_from:
        raw = pace_from.read_bytes()
        reference = json.loads(raw)
        assert reference["image"] == checksum and reference["instance"] == instance
        assert reference["cluster"] == data["cluster"]
        data["reference"] = sha256(raw).hexdigest()
    disk = Disks(root, instance)
    ntfs = Ntfs(root)
    try:
        cases = {}
        for group in (1, 16):
            source = capture(exe, root, group)
            for size in pages:
                replay(exe, root, source, size, lambda _: None, validate=True)
            data["fixtures"][group] = evidence(source)
            cases[group] = source
        modes = pages if reference else [0, *pages]
        for i in range(repeats):
            for group in ((1, 16) if i % 2 == 0 else (16, 1)):
                start = (i + int(group == 16)) % len(modes)
                for size in modes[start:] + modes[:start]:
                    schedule = timing(reference, i, group) if reference else None
                    row = measure(exe, root, cases[group], disk, ntfs, size, wait, schedule)
                    data["rows"].append(dict(round=i, **row))
    finally:
        ntfs.close()
        disk.close()
    assert sha256(exe.read_bytes()).hexdigest() == checksum
    write(root / "data.json", data)
    summarize(data["rows"])


if __name__ == "__main__":
    if not __debug__:
        raise RuntimeError("run with verification enabled")
    cli = argparse.ArgumentParser(description=__doc__)
    cli.add_argument("exe", type=Path)
    cli.add_argument("root", type=Path)
    cli.add_argument("instance")
    cli.add_argument("--repeats", type=int, choices=range(1, 21), default=9)
    cli.add_argument("--wait", type=int, choices=range(0, 11), default=3)
    cli.add_argument("--pages", type=int, nargs="+", choices=(1024, 2048, 4096, 8192),
                     default=[4096, 1024])
    cli.add_argument("--pace-from", type=Path, help="replay only SQL using native offsets in data.json")
    args = cli.parse_args()
    assert len(set(args.pages)) == len(args.pages)
    run(args.exe.resolve(strict=True), args.root.resolve(), args.instance, args.repeats,
        args.wait, args.pages, args.pace_from)
