"""Two disposable Direct processes. Optional final packing is measured outside the flow."""
import argparse
from collections import Counter
from hashlib import sha256
from pathlib import Path
import time

from direct_v2_cases import CASES, pair, transport, write
from windows_disk import Disks, allocation, cluster_size, difference

TEXT = CASES["one_way"][0].body


def request(n):
    return list(sha256(f"direct-long-{n}".encode()).digest()[:16])


def change(before, after):
    return [[difference(a, b) for a, b in zip(left, right, strict=True)]
            for left, right in zip(before, after, strict=True)]


def total(meters):
    return sum((Counter(m) for side in meters for m in side), Counter())


def files(peer):
    folder = peer.path.parent
    return {f: allocation(folder / f) for f in peer.sessions[0]["profile_files"]}


def verify_history(a, b, events):
    cursor = len(events) + 1
    while cursor > 1:
        selection = dict(before=cursor, limit=128)
        page = a.call("page", dict(outgoing=True, **selection))
        assert page == b.call("page", dict(outgoing=False, **selection))
        assert len(page) == min(cursor - 1, 128)
        cursor -= len(page)
        for n, (row, event) in enumerate(page, cursor):
            assert row == dict(number=n, request=request(n), previous=events[n-2] if n > 1 else None,
                               text=TEXT)
            assert event == events[n-1]
    # Check endpoints of every group including both sides of the archive boundary.
    for kind, (first, last), _ in b.sessions[0]["outgoing"]:
        if kind == "range":
            proof = b.call("range_proof", [first, last])
            assert proof["bounds"]["first"] == first and proof["bounds"]["last"] == last
            assert len(proof["signature"]) == 64
            for n in {first, (first+last)//2, last}:
                assert a.call("covered", n) == proof
                assert a.call("lookup", request(n)) == [n, events[n-1]]
                assert a.call("envelope", n) is None
            continue
        assert kind == "receipts"
        for n in {first, last}:
            proof = a.call("committed", n)
            assert proof == b.call("proof", n) and proof["event"] == events[n-1]
            assert a.call("lookup", request(n)) == [n, events[n-1]]
            assert a.call("envelope", n) is None


def audit(result):
    a, b = result["sessions"]
    assert a[0]["outgoing"] == b[0]["incoming"] and b[0]["outgoing"] == a[0]["incoming"]
    assert all(r["exit"] == 0 and not r["before_stop"]["debt"] for r in a+b)
    n = result["n"]
    group = result["group"]
    send_group = result.get("send_group", 1)
    assert send_group in (1, 16) and group % send_group == 0
    assert [s[:2] for s in a[0]["outgoing"]] == [["original", i] for i in range(1, n+1)]
    ack = result.get("ack", "receipts")
    assert ack in ("receipts", "range")
    assert [s[:2] for s in b[0]["outgoing"]] == [
        [ack, [i, i+group-1]] for i in range(1, n+1, group)]
    assert len(result["events"]) == len(set(result["events"])) == n
    assert b[1]["card"]["incoming"]["number"] == a[1]["card"]["outgoing"]["number"] == n
    assert all(x[1]["storage"]["opening"]["archive_read_bytes"] == 0 for x in (a, b))
    for role, sessions in enumerate((a, b)):
        sizes = result["files"][role]
        assert {k: v[0] for k, v in sizes.items()} == {
            k: v[0] for k, v in sessions[0]["profile_files"].items()}
    if result.get("settlement") and "fold" in result["settlement"][0]:
        for sessions in [a, b]:
            assert len(sessions) == 3 and sessions[2]["storage"]["opening"]["archive_read_bytes"] == 0
            assert sessions[2]["storage"]["tail"] == dict(commits=0, sealed_bytes=0)
            assert sessions[2]["card"] == sessions[1]["card"]
            slots = [value[0] for k, value in sessions[1]["profile_files"].items()
                     if k.endswith((".kgp0", ".kgp1"))]
            if sessions[1].get("native"):
                assert not slots
                indexes = sorted(v[0] for k, v in sessions[1]["profile_files"].items()
                                 if k.endswith((".kgi0", ".kgi1")))
                assert len(indexes) == 2 and indexes[0] == 0 < indexes[1]
            else:
                assert sorted(slots) == [0, 44]
    assert len(result["steps"]) == n//256+1
    first, *rest = result["steps"]
    last = rest[-1]
    widths = []
    prev = first
    for pos, part in enumerate(rest, 1):
        assert part["position"] == pos * 256
        delta = change(prev["meters"], part["meters"])
        assert delta[0][2]["syncs"] >= 256//send_group+256//group and delta[1][2]["syncs"] >= 256//group
        widths.append(dict(position=part["position"], application=total(delta),
                           os=difference(prev["sample"], part["sample"])))
        prev = part
    meters = change(first["meters"], last["meters"])
    full = [a[0]["close_writes"], b[0]["close_writes"]]
    return dict(flow=total(meters), meters=meters, intervals=widths, full=total(full),
                close=total(change(last["meters"], full)),
                disk=difference(first["sample"], last["sample"]),
                idle_before=difference(*result["before"]), idle_after=difference(*result["after"]),
                settling=difference(last["sample"], result["after"][0]),
                generations=[p[1]["storage"]["generation"] for p in (a, b)])


def run(exe, root, disk, n, group, pauses, send_group=1, settle=False, ack="range"):
    assert len(TEXT.encode()) == 17 and n % 256 == 0 and 256 % group == 0
    steps, events = [], []
    with pair(exe, "Segmented", root=root, lifetime=900) as peers:
        a, b = peers

        def mark(position):
            meters = [p.call("writes") for p in peers]
            steps.append(dict(position=position, meters=meters, sample=disk.snapshot(),
                              states=[p.call("storage") for p in peers]))

        def idle():
            begin = disk.snapshot()
            time.sleep(pauses)
            return [begin, disk.snapshot()]

        # No writes to the trace directory during the flow or either control window.
        time.sleep(3)
        before = idle()
        mark(0)
        for i in range(1, n+1):
            if (i-1) % send_group == 0:
                if send_group == 1:
                    ready = [a.call("send", dict(request=request(i), text=TEXT))]
                else:
                    ready = a.call("send_ready", [[request(j), TEXT] for j in range(i, i+send_group)])
                assert len(ready) == send_group
            event = ready[(i-1) % send_group]
            assert transport(a, b, "original", i) == event
            events.append(event)
            if i % group:
                continue
            # 256 short texts fill the normal owner buffer. Smaller runs
            # model an explicit drain at a shorter application boundary.
            if group != 256:
                assert b.call("flush") == dict(number=i, event=event)
            assert b.call("status")["frontier"] == dict(number=i, event=event)
            assert transport(b, a, ack, [i-group+1, i]) == 0
            if i % 256 == 0:
                mark(i)
        time.sleep(4)
        after = idle()
        for p in peers:
            p.stop()
        lengths = [files(p) for p in peers]
        for p in peers:
            p.start()
            assert p.ready() == p.init["reopen"][1] and p.call("status")["debt"] == 0
        verify_history(a, b, events)
        settlement = None
        if settle:
            settlement = []
            for p in peers:
                before_cut = p.call("writes")
                generation = p.call("checkpoint")
                state = p.call("storage")
                delta = [difference(x, y) for x, y in zip(before_cut, p.call("writes"), strict=True)]
                assert state["tail"]["commits"] == 0 and state["generation"] == generation
                settlement.append(dict(generation=generation, meters=delta, storage=state))
            verify_history(a, b, events)
            # Charge even the last partial profile generation. Do not mix
            # this with the price of packing the last dialog tail.
            for p, cut in zip(peers, settlement, strict=True):
                prior = p.call("writes")
                assert p.call("consolidate")
                folded = p.call("writes")
                cut["fold"] = [difference(x, y) for x, y in zip(prior, folded, strict=True)]
                assert p.call("consolidate") and p.call("writes") == folded
            for p in peers:
                p.restart()
                assert p.call("status")["debt"] == 0
            verify_history(a, b, events)

    result = dict(settlement=settlement, ack=ack, n=n, group=group, send_group=send_group, before=before, after=after, paths=disk.paths,
                  cluster=cluster_size(root), steps=steps, files=lengths,
                  sessions=[p.sessions for p in peers], events=[bytes(e).hex() for e in events])
    return result


if __name__ == "__main__":
    if not __debug__:
        raise RuntimeError("Run without -O")
    cli = argparse.ArgumentParser(description=__doc__)
    cli.add_argument("exe", type=Path)
    cli.add_argument("directory", type=Path)
    cli.add_argument("instance", help="PhysicalDisk name, e.g. '1 E:'")
    cli.add_argument("--messages", type=int, default=4096)
    cli.add_argument("--group", type=int, choices=[1, 16, 256], default=256)
    cli.add_argument("--send-group", type=int, choices=[1, 16], default=1)
    cli.add_argument("--settle", action="store_true", help="pack both remaining journals after reopen")
    cli.add_argument("--ack", choices=["receipts", "range"], default="range")
    args = cli.parse_args()
    if args.group % args.send_group:
        cli.error("receipt group must be a multiple of the ready send group")
    if not 256 <= args.messages <= 16384 or args.messages % 256:
        cli.error("--messages must be a multiple of 256 from 256 to 16384")
    root = args.directory.resolve()
    root.mkdir(exist_ok=False)
    exe = args.exe.resolve(strict=True)
    checksum = sha256(exe.read_bytes()).hexdigest()
    disk = Disks(root, args.instance)
    try:
        result = run(exe, root, disk, args.messages, args.group, 8, args.send_group, args.settle, args.ack)
    finally:
        disk.close()
    assert sha256(exe.read_bytes()).hexdigest() == checksum
    write(root / "records.json", dict(result, image=checksum))
    summary = audit(result)
    write(root / "summary.json", summary)
    print({k: v for k, v in summary.items() if k not in ("intervals", "meters")})
