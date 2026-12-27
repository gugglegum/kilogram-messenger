"""One immutable index build, same encrypted SQLite container for FTS and maps."""
import argparse
from array import array
import ctypes
import hashlib
import json
from pathlib import Path
import secrets
import sys
import tempfile
import zlib

import search_sidecar as side
import search_study as harness


def encode(ids, rows):
    # Hybrid representation only for this fixed-size segment experiment.
    assert sys.byteorder == "little" and ids.itemsize == 2 and rows % 8 == 0
    sparse = b"S" + ids.tobytes()
    if len(ids) < 16:
        return sparse
    dense = bytearray(rows // 8)
    for i in ids:
        dense[i // 8] |= 1 << (i % 8)
    return min(sparse, b"B" + dense, b"Z" + zlib.compress(dense, 1), key=len)


def decode(raw, rows):
    if raw[0] == ord("S"):
        assert (len(raw) - 1) % 2 == 0
        mask = bytearray(rows // 8)
        for i in array("H", raw[1:]):
            mask[i // 8] |= 1 << (i % 8)
    else:
        assert raw[0] in b"BZ"
        mask = zlib.decompress(raw[1:]) if raw[0] == ord("Z") else raw[1:]
        assert len(mask) == rows // 8
    return int.from_bytes(mask, "little")


def build(db, docs, width):
    assert 0 < len(docs) <= 65536
    postings = {}
    for i, body in docs:
        for term in harness.grams(body, width):
            ids = postings.get(term)
            if ids is None:
                ids = postings[term] = array("H")
            ids.append(i - 1)
    db.execute("CREATE TABLE lookup(term TEXT PRIMARY KEY, mask BLOB NOT NULL)")
    used = dict(S=0, B=0, Z=0, payload=0)
    for term, ids in sorted(postings.items()):
        raw = encode(ids, len(docs))
        used[chr(raw[0])] += 1
        used["payload"] += len(raw)
        db.execute("INSERT INTO lookup VALUES (?,?)", (term, raw))
    return used


def check(db, docs, expected, width, query, limit):
    harness_start = (1 << len(docs)) - 1
    db.execute("PRAGMA shrink_memory")
    before = harness.counters()
    mask = harness_start
    for term in harness.grams(query, width):
        row = db.execute("SELECT mask FROM lookup WHERE term=?", (term,)).fetchone()
        mask &= decode(row[0], len(docs)) if row else 0
        if not mask:
            break
    count, hits = 0, []
    while mask:
        i = mask.bit_length()
        mask ^= 1 << (i - 1)
        count += 1
        if query in docs[i - 1][1]:
            hits.append(i)
            if limit and len(hits) == limit:
                break
    assert hits == expected[:limit or None]
    io = harness.delta(before)
    assert not io["writes"]
    return dict(hits=len(hits), candidates=count, scanned=len(query) < width,
                index_read=io["read_bytes"])


def run(root, docs, expected, mode, journal):
    key = secrets.token_hex(32)
    width = {"map2": 2, "map3": 3}.get(mode)
    with tempfile.TemporaryDirectory(dir=root) as work:
        path = Path(work) / "index.db"
        before = harness.counters()
        db = harness.connect(path, key)
        meta = {}
        try:
            if journal == "delete":
                assert db.execute("PRAGMA journal_mode=DELETE").fetchone() == ("delete",)
            assert db.execute("PRAGMA synchronous").fetchone() == (2,)
            db.execute("BEGIN")
            if width:
                meta = build(db, docs, width)
            else:
                side.index(db, mode, docs, 0)
            db.execute("COMMIT")
            if journal == "wal":
                harness.checkpoint(db)
        finally:
            db.close()
        result = dict(io=harness.delta(before), size=path.stat().st_size, distribution=meta)
        assert not path.read_bytes().startswith(b"SQLite format 3")
        # Only data up to the first close is charged to building the index.
        db = harness.connect(path, key)
        try:
            assert db.execute("PRAGMA integrity_check").fetchall() == [("ok",)]
            if width:
                assert db.execute("SELECT count(*) FROM lookup").fetchone()[0] == sum(
                    meta[k] for k in ("B", "Z", "S"))
            for group, limit in (("page", 16), ("all", 0)):
                result[group] = {q: (check(db, docs, ids, width, q, limit) if width else
                                     side.check(db, docs, ids, mode, set(), q, limit))
                                 for q, ids in expected.items()}
        finally:
            db.close()
        return result


def main(args):
    args.root.mkdir(parents=False, exist_ok=False)
    assert 512 <= args.rows <= 65536 and args.rows % harness.BATCH == 0
    originals = harness.synthetic(args.rows)
    for label, docs in [("original", originals), ("mixed", side.variant(originals))]:
        expected = {q: harness.oracle(docs, q)[::-1] for q in harness.QUERIES}
        inputs = dict(rows=len(docs), corpus=hashlib.sha256(json.dumps(docs).encode()).hexdigest(),
                      study=hashlib.sha256(Path(__file__).read_bytes()).hexdigest(),
                      side=hashlib.sha256(Path(side.__file__).read_bytes()).hexdigest(),
                      harness=hashlib.sha256(Path(harness.__file__).read_bytes()).hexdigest(),
                      dll=hashlib.sha256(args.dll.read_bytes()).hexdigest(),
                      text_bytes=sum(len(s.encode()) for _, s in docs))
        harness.write(args.root, label, inputs)
        for mode, journal in [("map2", "wal"), ("map2", "delete"), ("map3", "delete"),
                              ("bi", "delete"), ("tri_compact", "delete")]:
            data = run(args.root, docs, expected, mode, journal)
            name = f"{label}_{mode}_{journal}"
            harness.write(args.root, name, data)
            print(name, data["size"], data["io"], data["distribution"], flush=True)


if __name__ == "__main__":
    cli = argparse.ArgumentParser(description=__doc__)
    cli.add_argument("dll", type=Path)
    cli.add_argument("root", type=Path)
    cli.add_argument("--rows", type=int, default=32768)
    args = cli.parse_args()
    harness.dll = ctypes.WinDLL(str(args.dll.resolve()))
    harness.dll.study_counter.argtypes = [ctypes.c_int]
    harness.dll.study_counter.restype = ctypes.c_ulonglong
    import sqlite3
    harness.sqlite3 = sqlite3
    if not __debug__:
        raise RuntimeError("run with verification enabled")
    main(args)
