"""Sealed segment experiment. Encrypted index only, bodies fetched from a RAM oracle."""
import argparse
from collections import Counter
import ctypes
import hashlib
import json
from pathlib import Path
import random
import secrets
import tempfile

import search_study as harness


def variant(rows):
    # A sensitivity check for a less repetitive alphabet and vocabulary.
    rand = random.Random(9710)
    extra = ["договор", "посмотреть", "саппорт", "алгоритм", "καλημέρα", "ångström",
             "машина", "кроссовка", "продажа", "сообщество", "дедлайн", "график",
             "душ", "авто", "🚲", "🔎", "съёмка", "名字", "Казань", "Иван", "長い"]
    return [(i, s if i % 2 or i <= 30 else
             s + harness.fold(" " + rand.choice(extra)) + " #" + format(rand.getrandbits(48), "012x"))
            for i, s in rows]


def index(db, mode, docs, divisor):
    # Discard only *whole* posting lists. The set of omitted pairs is part
    # of the specific encrypted segment. It is not safe to treat them as absent.
    opts = "content='',detail=none,columnsize=0"
    token = "ascii" if mode == "bi" else "trigram case_sensitive 1"
    db.execute(f"CREATE VIRTUAL TABLE f USING fts5(body,tokenize='{token}',{opts})")
    dropped = set()
    if divisor:
        freq = Counter()
        for _, body in docs:
            freq.update(harness.grams(body, 2).keys())
        dropped = {pair for pair, n in freq.items() if n > len(docs) // divisor}
        db.execute("CREATE TABLE skip(pair TEXT PRIMARY KEY) WITHOUT ROWID")
        db.executemany("INSERT INTO skip VALUES(?)", ((p,) for p in sorted(dropped)))
    for offset in range(0, len(docs), harness.BATCH):
        group = docs[offset:offset + harness.BATCH]
        if mode == "bi":
            group = [(i, " ".join(harness.encoded(pair) for pair in harness.grams(s, 2)
                                  if pair not in dropped)) for i, s in group]
        harness.add(db, "f", group)
    return len(dropped)


def check(db, docs, expected, mode, dropped, query, limit):
    expr = harness.expression(mode, query)
    if mode == "bi" and dropped:
        expr = " AND ".join(harness.encoded(pair) for pair in harness.grams(query, 2)
                            if pair not in dropped)
    db.execute("PRAGMA shrink_memory")
    start = harness.counters()
    if expr:
        cursor = db.execute("SELECT rowid FROM f WHERE f MATCH ? ORDER BY rowid DESC", (expr,))
        ids = (row[0] for row in cursor)
    else:
        ids = range(len(docs), 0, -1)
    hits = []
    examined = 0
    for i in ids:
        examined += 1
        assert docs[i - 1][0] == i
        if query in docs[i - 1][1]:
            hits.append(i)
            if limit and len(hits) == limit:
                break
    if expr:
        cursor.close()
    assert hits == expected[:limit or None], (query, hits[:5], expected[:5])
    io = harness.delta(start)
    assert not io["writes"]
    return dict(hits=len(hits), candidates=examined, scanned=not expr, index_read=io["read_bytes"])


def run(root, docs, expected, mode, divisor):
    key = secrets.token_hex(32)
    with tempfile.TemporaryDirectory(dir=root) as work:
        path = Path(work) / "index.db"
        start = harness.counters()
        db = harness.connect(path, key)
        try:
            db.execute("BEGIN")
            n = index(db, mode, docs, divisor)
            db.execute("COMMIT")
            harness.checkpoint(db)
        finally:
            db.close()
        result = dict(io=harness.delta(start), size=path.stat().st_size, dropped=n)
        # Reopen the real FTS file. Neither originals nor snippets in it.
        db = harness.connect(path, key)
        try:
            assert db.execute("PRAGMA integrity_check").fetchall() == [("ok",)]
            assert not db.execute("SELECT 1 FROM sqlite_schema WHERE name IN ('docs','f_content')").fetchall()
            dropped = {r[0] for r in db.execute("SELECT pair FROM skip")} if divisor else set()
            assert len(dropped) == n
            for key, limit in (("page", 16), ("all", 0)):
                result[key] = {q: check(db, docs, ids, mode, dropped, q, limit) for q, ids in expected.items()}
        finally:
            db.close()
        return result


def main(args):
    args.root.mkdir(parents=False, exist_ok=False)
    assert args.rows >= 512 and args.rows % harness.BATCH == 0
    originals = harness.synthetic(args.rows)
    for label, docs in [("original", originals), ("mixed", variant(originals))]:
        expected = {q: harness.oracle(docs, q)[::-1] for q in harness.QUERIES}
        inputs = dict(rows=len(docs), corpus=hashlib.sha256(json.dumps(docs).encode()).hexdigest(),
                      study=hashlib.sha256(Path(__file__).read_bytes()).hexdigest(),
                      harness=hashlib.sha256(Path(harness.__file__).read_bytes()).hexdigest(),
                      dll=hashlib.sha256(args.dll.read_bytes()).hexdigest(),
                      text_bytes=sum(len(s.encode()) for _, s in docs))
        harness.write(args.root, label, inputs)
        for mode, divisor in [("bi", 0), ("bi", 8), ("bi", 32), ("tri_compact", 0)]:
            data = run(args.root, docs, expected, mode, divisor)
            name = f"{label}_{mode}_{divisor}"
            harness.write(args.root, name, data)
            print(name, data["size"], data["io"], data["dropped"], flush=True)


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
