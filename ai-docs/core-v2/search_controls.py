"""Small-segment overhead and generated literal queries for the two-character map."""
import argparse
import ctypes
import hashlib
from pathlib import Path
import random

import search_maps as maps
import search_study as harness


def controls(root, dll):
    root.mkdir(parents=False, exist_ok=False)
    harness.write(root, "inputs", {Path(path).name: hashlib.sha256(Path(path).read_bytes()).hexdigest()
                                 for path in [dll, __file__, harness.__file__,
                                              maps.__file__, maps.side.__file__]})
    for n in (256, 1024, 4096, 8192, 16384):
        docs = harness.synthetic(n)
        expected = {q: harness.oracle(docs, q)[::-1] for q in harness.QUERIES}
        item = maps.run(root, docs, expected, "map2", "delete")
        item["text_bytes"] = sum(len(t.encode()) for _, t in docs)
        harness.write(root, str(n), item)
        print(n, item["text_bytes"], item["size"], item["io"]["write_bytes"])

    rand = random.Random(675)
    rows = maps.side.variant(harness.synthetic(2048))
    raw = [s for _, s in rows]
    strings = set()
    while len(strings) < 1000:
        t = rand.choice(raw)
        i = rand.randrange(len(t))
        s = t[i:i + rand.randint(1, 14)]
        if not rand.randrange(4):
            s += rand.choice("!?x")
        strings.add(s)
    expected = {q: [i + 1 for i, t in enumerate(raw) if t.find(q) >= 0][::-1] for q in sorted(strings)}
    data = maps.run(root, rows, expected, "map2", "delete")
    harness.write(root, "property", data)
    print("matched", len(data["page"]), len(data["all"]))
    print("short", sum(len(q) <= 2 for q in strings), "empty", sum(not ids for ids in expected.values()))


if __name__ == "__main__":
    cli = argparse.ArgumentParser(description=__doc__)
    cli.add_argument("dll", type=Path)
    cli.add_argument("root", type=Path)
    args = cli.parse_args()
    harness.dll = ctypes.WinDLL(str(args.dll.resolve()))
    harness.dll.study_counter.argtypes = [ctypes.c_int]
    harness.dll.study_counter.restype = ctypes.c_ulonglong
    import sqlite3
    harness.sqlite3 = sqlite3
    if not __debug__:
        raise RuntimeError("run with verification enabled")
    controls(args.root, args.dll)
