"""Disposable SQLCipher exercise. Never pass profile keys via argv or logs."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import secrets
import subprocess
import sys
import tempfile
import threading
import time

HERE = Path(__file__).resolve().parent
ROOT = HERE.parents[1]
EXE = HERE / "target/release/kilogram-private-session-lab.exe"
SCRATCH = ROOT / ".tmp/usable-peer-chat"


def check(condition, message):
    if not condition:
        raise RuntimeError(message)


def invoke(engine, area, keys, mode, layout, page, counters=None):
    result = {}
    with subprocess.Popen([EXE, "db", engine, area, mode, layout, str(page)], stdin=subprocess.PIPE,
                          stdout=subprocess.PIPE, creationflags=subprocess.CREATE_NO_WINDOW) as child:
        watchdog = threading.Timer(45, child.kill)
        watchdog.start()
        try:
            child.stdin.write(keys)
            child.stdin.flush()
            if mode == "footprint":
                result = json.loads(child.stdout.readline())
                check(result["page"] == page, "wrong ledger page size")
            elif mode in ("loss", "batch", "alternate", "state"):
                ready = json.loads(child.stdout.readline())
                check(ready["event"] == "ready" and ready["page"] == page, "handshake failed")
                if counters:
                    before = counters.snapshot()
                child.stdin.write(b"\x01")
                child.stdin.flush()
                if mode != "loss":
                    result = json.loads(child.stdout.readline())
                    check(result.pop("event") == "done", "missing checkpoint")
                    result["sqlcipher"] = ready["version"]
                    if counters:
                        after = counters.snapshot()
                        for label in ("disk_bytes", "volume_bytes", "disk_calls", "elapsed_ns"):
                            result[label] = after[label] - before[label]
                        time.sleep(result["elapsed_ns"] / 1e9)
                        result["idle_bytes"] = counters.snapshot()["disk_bytes"] - after["disk_bytes"]
                    child.stdin.write(b"\x01")
                    child.stdin.flush()
            expected = {"loss": 71, "replay": 72}.get(mode, 0)
            check(child.wait() == expected, f"{engine}/{layout}/{mode} exit {child.returncode}")
        finally:
            watchdog.cancel()
            if child.poll() is None:
                child.kill()
    return result


def recovery(page, rowid):
    SCRATCH.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(dir=SCRATCH) as area:
        layout = "inline-rowid" if rowid else "inline"
        print(json.dumps(invoke("ledger", area, secrets.token_bytes(64), "footprint", layout, page)))
    for engine in ("olm", "signal"):
        for layout in (("inline-rowid",) if rowid else ("separate", "inline")):
            with tempfile.TemporaryDirectory(dir=SCRATCH) as area:
                keys = secrets.token_bytes(64)
                for step in ("loss", "replay", "confirm", "verify"):
                    invoke(engine, area, keys, step, layout, page)
                    for db in ("a.db", "b.db"):
                        with (Path(area) / db).open("rb") as f:
                            header = f.read(16)
                        check(len(header) == 16 and not header.startswith(b"SQLite format"), "unencrypted DB")
                print(json.dumps(dict(engine=engine, layout=layout, page=page, recovery="passed")))


def exercise(counters, repeats, pages, batch_only, rowid):
    for page in pages:
        recovery(page, rowid)
    cases = (("state", "separate"), ("batch", "separate"),
             ("batch", "inline"), ("alternate", "separate"))
    if rowid:
        cases = (("batch", "inline-rowid"),)
    for i in range(repeats):
        for mode, layout in cases:
            if batch_only and mode != "batch":
                continue
            for page in (pages[i:] + pages[:i]):
                for engine in (("olm", "signal") if i % 2 == 0 else ("signal", "olm")):
                    with tempfile.TemporaryDirectory(dir=SCRATCH) as area:
                        data = invoke(engine, area, secrets.token_bytes(64), mode, layout, page, counters)
                        print(json.dumps(dict(engine=engine, mode=mode, layout=layout,
                                              trial=i, page=page, **data)))


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--physical", help="Windows PDH PhysicalDisk instance containing the workspace")
    parser.add_argument("--rounds", type=int, choices=range(6), default=1)
    parser.add_argument("--pages", nargs="+", type=int, choices=(1024, 2048, 4096, 8192),
                        default=[4096])
    parser.add_argument("--batch-only", action="store_true", help="omit state and alternating workloads")
    parser.add_argument("--rowid", action="store_true", help="only batch with rowid and inline queue")
    args = parser.parse_args()
    check(os.name == "nt", "Windows required")
    print(json.dumps(dict(sha256=hashlib.sha256(EXE.read_bytes()).hexdigest())))
    counters = None
    if args.physical:
        sys.path.insert(0, str(ROOT / "ai-docs/core-v2"))
        from windows_disk import Disks
        counters = Disks(ROOT, args.physical)
    try:
        exercise(counters, args.rounds, args.pages, args.batch_only, args.rowid)
    finally:
        if counters:
            counters.close()


if __name__ == "__main__":
    main()
