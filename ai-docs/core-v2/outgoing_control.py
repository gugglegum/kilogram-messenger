"""Direct send durability and a separate NTFS log with the same write sizes.

The synthetic file has no database, networking, signatures or ratchet.
It cannot serve as a recovery format. Each command has its own fsync.
"""
import argparse
from hashlib import sha256, shake_256
import os
from pathlib import Path
from tempfile import TemporaryDirectory
import time

from direct_v2_cases import pair, write, transport, digest
from long_cycle import request, TEXT
from windows_disk import Disks, cluster_size, difference

FOOTER = 44
COUNT = 512


def capture(exe, root, group):
    sizes = []
    events = []
    with pair(exe, "Segmented", root=root) as (a, b):
        b.stop()
        prior = a.call("writes")
        commands = []
        for start in range(1, 129, group):
            rows = [[request(n), TEXT] for n in range(start, start + group)]
            commands.append(rows)
            events.extend(a.call("send_ready", rows))
            now = a.call("writes")
            parts = [difference(x, y) for x, y in zip(prior, now, strict=True)]
            assert parts[2]["syncs"] == 1 and parts[2]["calls"] == 2
            # First mutation invalidates the previously clean catalog card.
            if start == 1:
                activation = parts[0]
                assert activation["syncs"] and activation["bytes"]
            else:
                assert not parts[0]["bytes"]
            assert not any(parts[i]["bytes"] for i in (1, 3, 4))
            sizes.append(parts[2]["bytes"])
            prior = now
        assert len(set(map(bytes, events))) == len(events) == 128
        wires = [digest(a.call("envelope", n)) for n in range(1, 129)]
        a.restart(crash=True)
        assert a.call("status")["debt"] == 128
        before = a.call("writes")
        assert [e for batch in commands for e in a.call("send_ready", batch)] == events
        assert a.call("writes") == before
        b.start()
        assert b.ready() == b.init["reopen"][1]
        for n, event in enumerate(events, 1):
            assert digest(a.call("envelope", n)) == wires[n-1]
            assert transport(a, b, "original", n) == event
        assert b.call("flush") == dict(number=128, event=events[-1])
        assert transport(b, a, "receipts", [1, 128]) == 0
        a.restart()
        assert a.call("status")["debt"] == 0
        for n in range(1, 129):
            assert a.call("committed", n) == b.call("proof", n)
            assert a.call("envelope", n) is None
    return dict(group=group, sizes=sizes, activation=activation, events=events,
                wires=wires, sessions=[a.sessions, b.sessions])


def standalone(path, disk, name, widths):
    # Reuse the observed width sequence four times. Include a control
    # with a hypothetical half-size frame. No wait between ready calls.
    assert len(widths) == (COUNT//16 if name == "ready16" else COUNT)
    frames = [shake_256(i.to_bytes(4, "little")).digest(size) for i, size in enumerate(widths)]
    expected = b"".join(frame[:-FOOTER] for frame in frames) + frames[-1][-FOOTER:]
    with path.open("xb", buffering=0) as f:
        # Initial active boundary for the first append.
        assert f.write(bytes(FOOTER)) == FOOTER
        os.fsync(f.fileno())
        begin = disk.snapshot()
        offset = 0
        for record in frames:
            f.seek(offset + FOOTER)
            assert f.write(record[FOOTER:]) == len(record) - FOOTER
            f.seek(offset)
            assert f.write(record[:FOOTER]) == FOOTER
            os.fsync(f.fileno())
            offset += len(record) - FOOTER
        end = disk.snapshot()
    assert path.read_bytes() == expected
    return dict(name=name, length=len(expected), written=sum(widths), syncs=len(widths),
                start=begin, end=end, counters=difference(begin, end))


def run(exe, root, instance):
    checksum = sha256(exe.read_bytes()).hexdigest()
    solo, ready = [capture(exe, root, n) for n in (1, 16)]
    assert sha256(exe.read_bytes()).hexdigest() == checksum
    with TemporaryDirectory(dir=root) as temp:
        cases = [("solo", solo["sizes"]*4), ("half", [size//2 for size in solo["sizes"]]*4),
                 ("ready16", ready["sizes"]*4)]
        disk = Disks(root, instance)
        try:
            time.sleep(2)
            start = disk.snapshot()
            time.sleep(4)
            before = difference(start, disk.snapshot())
            trials = [standalone(Path(temp) / str(i), disk, name, widths)
                      for i, (name, widths) in enumerate(cases + cases[::-1])]
            start = disk.snapshot()
            time.sleep(4)
            after = difference(start, disk.snapshot())
        finally:
            disk.close()
    write(root / "control.json", dict(solo=solo, ready=ready, trials=trials, image=checksum,
          cluster=cluster_size(root), before=before, after=after, paths=disk.paths))
    for row in trials:
        print(row["name"], row["written"], row["syncs"], row["counters"]["disk_bytes"])


if __name__ == "__main__":
    if not __debug__:
        raise RuntimeError("Run without -O")
    cli = argparse.ArgumentParser(description=__doc__)
    cli.add_argument("exe", type=Path)
    cli.add_argument("directory", type=Path)
    cli.add_argument("instance")
    args = cli.parse_args()
    args.directory.mkdir(exist_ok=False)
    run(args.exe.resolve(strict=True), args.directory.resolve(), args.instance)
