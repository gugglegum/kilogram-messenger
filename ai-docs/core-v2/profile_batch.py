"""Immediate individual journals versus one shared commit for ready dialogs.

The measured region contains only sending. Reopen, lookups, result writes
and cleanup are outside it. Disk counters include unrelated Windows writes.
"""
import argparse
from hashlib import sha256
import json
from pathlib import Path
import subprocess
import threading
import time
from tempfile import TemporaryDirectory

from direct_v2_cases import write
from windows_disk import Disks, difference


def verify(report):
    result = []
    for chats, series in zip([2, 4, 8, 16], report["series"], strict=True):
        assert series["chats"] == chats and series["verified"] and series["exit"] == 0
        native = series.get("fold", {}).get("native", False)
        if native:
            assert series["fold"]["syncs"] == 2 and series["fold"]["bytes"] > 0
        elif "fold" in series:
            assert series["fold"]["syncs"] >= 3 and series["fold"]["bytes"] > 0
        for expected, interval in zip([False, True, True, False], series["runs"], strict=True):
            counts = interval["application"]
            assert counts["joint"] == expected
            steps = counts["steps"]
            assert len(steps) == 12
            for key in ("bytes", "syncs"):
                assert sum(step[key] for step in steps) == counts[key]
            for step in steps:
                if native:
                    assert (step["to"] - step["from"] == (step["bytes"] - 44 if expected else 0)) and not step["resizes"]
                elif "fold" in series:
                    assert step["from"] == step["to"] and not step["resizes"]
                grown = step["to"] > step["from"]
                # Redb explicitly resizes its mapping. The native append extends
                # the file by writing the body after the preceding 44-byte tag.
                if not native:
                    assert step["resizes"] == int(step["to"] != step["from"])
                assert step["syncs"] == (1 + int(grown and not native) if expected else chats)
            assert counts["bytes"] > 12 * chats * 17
            os = difference(interval["start"], interval["finish"])
            result.append(dict(dialogs=chats, **counts, disk=os["disk_bytes"],
                               volume=os["volume_bytes"], operations=os["disk_calls"]))
    return result


def probe(exe, path, count, disk):
    process = subprocess.Popen([exe, path, str(count)], stdin=subprocess.PIPE, stdout=subprocess.PIPE)
    timer = threading.Timer(120, process.kill)
    timer.start()
    runs = []
    try:
        assert process.stdout.readline() == b"ready\n"
        time.sleep(1)
        for _ in range(4):
            start = disk.snapshot()
            process.stdin.write(b"run\n")
            process.stdin.flush()
            result = process.stdout.readline()
            finish = disk.snapshot()
            runs.append(dict(start=start, finish=finish, application=json.loads(result)))
        fold = json.loads(process.stdout.readline())
        verified = process.stdout.readline() == b"reopened\n"
        return dict(chats=count, runs=runs, verified=verified, fold=fold, exit=process.wait(timeout=10))
    finally:
        timer.cancel()
        if process.poll() is None:
            process.kill()
            process.wait()
        process.stdin.close()
        process.stdout.close()


def run(exe, root, instance):
    root.mkdir(exist_ok=False)
    checksum = sha256(exe.read_bytes()).hexdigest()
    disk = Disks(root, instance)
    try:
        with TemporaryDirectory(dir=root) as work:
            series = [probe(exe, Path(work) / str(n), n, disk) for n in (2, 4, 8, 16)]
    finally:
        disk.close()
    assert sha256(exe.read_bytes()).hexdigest() == checksum
    report = dict(image=checksum, paths=disk.paths, series=series)
    write(root / "profile.json", report)
    rows = verify(report)
    write(root / "rows.json", rows)
    for row in rows:
        print(row["dialogs"], row["joint"], row["bytes"], row["syncs"], row["disk"])


if __name__ == "__main__":
    if not __debug__:
        raise RuntimeError("Run without -O")
    cli = argparse.ArgumentParser(description=__doc__)
    cli.add_argument("exe", type=Path)
    cli.add_argument("directory", type=Path)
    cli.add_argument("instance")
    args = cli.parse_args()
    run(args.exe.resolve(strict=True), args.directory.resolve(), args.instance)
