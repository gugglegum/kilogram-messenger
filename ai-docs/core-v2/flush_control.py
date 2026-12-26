"""Synthetic NTFS control for a small append with an overlapping footer.

No messenger data. In particular a single sync at the end is NOT a durable
outgoing-message strategy. Report the cost of reserving each file separately.
"""
import argparse
from hashlib import shake_256
import os
from pathlib import Path
from tempfile import TemporaryDirectory
import time

from direct_v2_cases import write
from windows_disk import Disks, cluster_size, difference

RECORD = 704
FOOTER = 92
COUNT = 512
STEP = RECORD - FOOTER


def trial(path, disk, reserve, each):
    length = COUNT * STEP + FOOTER
    source = shake_256(b"test records").digest(COUNT * RECORD)
    expected = b"".join(source[i:i+STEP] for i in range(0, len(source), RECORD)) + source[-FOOTER:]
    begin = disk.snapshot()
    with path.open("xb", buffering=0) as f:
        if reserve:
            assert f.write(b"\x00" * length) == length
            os.fsync(f.fileno())
        ready = disk.snapshot()
        for n in range(COUNT):
            f.seek(STEP * n)
            assert f.write(source[n*RECORD:(n+1)*RECORD]) == RECORD
            if each or n+1 == COUNT:
                os.fsync(f.fileno())
        end = disk.snapshot()
    assert path.read_bytes() == expected
    return dict(reserved=reserve, per_record=each, start=begin, ready=ready, end=end,
                init=difference(begin, ready), records=difference(ready, end))


def run(root, disk):
    modes = [(False, True), (True, True), (False, False), (True, False)]
    rows = []
    with TemporaryDirectory(dir=root) as tmp:
        first = disk.snapshot()
        time.sleep(3)
        second = disk.snapshot()
        for i, (reserve, each) in enumerate(modes + modes[::-1]):
            rows.append(trial(Path(tmp) / str(i), disk, reserve, each))
        third = disk.snapshot()
        time.sleep(3)
        fourth = disk.snapshot()
    return dict(paths=disk.paths, cluster=cluster_size(root), rows=rows,
                before=difference(first, second), after=difference(third, fourth),
                count=COUNT, record=RECORD, footer=FOOTER)


if __name__ == "__main__":
    if not __debug__:
        raise RuntimeError("Run without -O")
    cli = argparse.ArgumentParser(description=__doc__)
    cli.add_argument("directory", type=Path)
    cli.add_argument("instance")
    args = cli.parse_args()
    root = args.directory.resolve()
    root.mkdir(exist_ok=False)
    disk = Disks(root, args.instance)
    try:
        result = run(root, disk)
    finally:
        disk.close()
    write(root / "control.json", result)
    for row in result["rows"]:
        print(row["reserved"], row["per_record"], row["init"]["disk_bytes"],
              row["records"]["disk_bytes"], row["records"]["disk_calls"])
