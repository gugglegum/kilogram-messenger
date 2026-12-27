"""Local comparison, using only new synthetic data and the pinned study DLL."""
import argparse
import ctypes
import hashlib
import json
from pathlib import Path
import random
import secrets
from statistics import median
import tempfile
import time

# The study DLL must be loaded before Python's _sqlite3 extension.
MODES = ("scan", "word", "tri", "tri_compact", "bi", "block_bi")
MARKER = "kgsyntheticmarker86420135"
QUERIES = ("автомобил", "мобил", "томоб", "жф", "то", "я", "фонарь", "ёж", "еж",
           "ёлка", "елка", "дом  на", "файл%_", '"да"', "🤝🚲", "отчёт", "йсналпвл", "zzz")
METRICS = ("write_bytes", "writes", "syncs", "read_bytes", "reads")
BLOCK = 64
BATCH = 256


def fold(s):
    return "".join(c.lower() for c in s)


def synthetic(n):
    rand = random.Random(57039)
    words = ("собрание сегодня завтра утром вечером да нет спасибо где у меня в нам надо за к для тоже "
             "очередь сообщить покажу могу очень важно тут у меня дома это новый фонарь на складе "
             "знакомый из города хорошо этот тот другой кто какой последний первый когда до после "
             "сколько редко вечером около работает закрыто уехал время заказ метро театр магазин "
             "поезд билет адрес цена кот лес за окном погода крыша через уже что почему нет можно "
             "новости вчера пока наверное хорошо будет давай сделаем договор мой ещё тут часто "
             "очень возможно минут телефон связь почта хорошо светлый июнь доставка заказ завтра "
             "получил встречи всё сегодня понял чтобы увидимся вернусь думаю посмотрю это потом "
             "конечно чате вопрос наш ответ отправлю ссылку проверить интересно давно чего сейчас "
             "спасибо кто знает время коротко проблема удалось дальше я починил там тогда так а "
             "буду сделать как спасибо отлично надо вижу фотографии фото видео вечером ёжик").split()
    variants = ("Автомобиль", "в автомобиле", "автомобиля", "автомобилем")
    probes = (MARKER, 'аВТОмоБИЛь', 'в автомобиле', 'автомобиля', 'автомобилем',
              'суперавтомобиля', 'моб би оби бил', 'авт вто том омо моб оби бил',
              'ёж елка', 'ёжик ёлка', 'Дом  на улице', 'Файл%_2026', '«нет» "Да"', '🤝🚲',
              'межфилиальный', 'еж', 'отчёт', 'отчет', 'автомобил', '🤝🚲💬',
              'том оби 💬 моб бил омо', 'жф', 'я', 'йо', 'й', 'е\u0308лка')
    output = []
    for i in range(n):
        tokens = rand.choices(words, k=rand.randint(3, 18))
        if i % 4:
            tokens.insert(1, str(rand.randrange(10000000)))
        if i % 389 == 37:
            tokens.append(variants[(i // 389) % 4])
        if i % 1201 == 31:
            tokens.append("межфилиальный")
        if i % 431 == 36:
            tokens.append("отчёт")
        if i % 563 == 116:
            tokens.append("авт вто том омо моб оби бил")
        text = probes[i] if i < len(probes) else " ".join(tokens)
        output.append((i + 1, fold(text)))
    return output


def counters():
    return [dll.study_counter(i) for i in range(len(METRICS))]


def delta(before):
    return dict(zip(METRICS, [v - u for u, v in zip(before, counters())]))


def connect(path, key):
    db = sqlite3.connect(path, isolation_level=None)
    try:
        assert db.execute("PRAGMA cipher='chacha20'").fetchone() == ("chacha20",)
        db.execute(f"PRAGMA key='{key}'")
        db.execute("PRAGMA temp_store=MEMORY")
        db.execute("PRAGMA mmap_size=0")
        db.execute("PRAGMA cache_size=-8192")
        db.execute("PRAGMA wal_autocheckpoint=0")
        assert db.execute("PRAGMA journal_mode=WAL").fetchone() == ("wal",)
        db.execute("PRAGMA synchronous=FULL")
        assert db.execute("PRAGMA synchronous").fetchone() == (2,)
        assert db.execute("PRAGMA page_size").fetchone() == (4096,)
        assert db.execute("PRAGMA temp_store").fetchone() == (2,)
        return db
    except BaseException:
        db.close()
        raise


def checkpoint(db):
    assert db.execute("PRAGMA wal_checkpoint(TRUNCATE)").fetchone() == (0, 0, 0)


def create(db, mode):
    db.execute("CREATE TABLE docs(id INTEGER PRIMARY KEY, body TEXT NOT NULL)")
    if mode != "scan":
        external = "content='docs',content_rowid='id'"
        compact = "content='',detail=none,columnsize=0"
        token = {"word": "unicode61 remove_diacritics 0", "tri": "trigram case_sensitive 1",
                 "tri_compact": "trigram case_sensitive 1", "bi": "ascii", "block_bi": "ascii"}[mode]
        opts = external if mode in ("word", "tri") else compact
        db.execute(f"CREATE VIRTUAL TABLE f USING fts5(body,tokenize='{token}',{opts})")
    checkpoint(db)


def grams(t, n):
    return dict.fromkeys(t[i:i + n] for i in range(len(t) - n + 1))


def encoded(pair):
    return "b" + pair.encode().hex()


def index_rows(mode, rows):
    if mode == "bi":
        return [(i, " ".join(map(encoded, grams(t, 2)))) for i, t in rows]
    if mode == "block_bi":
        blocks = {}
        for i, t in rows:
            blocks.setdefault(1 + (i - 1) // BLOCK, {}).update(grams(t, 2))
        return [(i, " ".join(map(encoded, pairs))) for i, pairs in blocks.items()]
    return rows


def add(db, table, rows):
    db.executemany(f"INSERT INTO {table}(rowid,body) VALUES(?,?)", rows)


def ingest(db, mode, docs, step, deferred=False):
    # Reuse the same input for each write policy. This is a byte comparison,
    # not an indexing throughput benchmark. Never pre-index unsaved real data.
    assert mode != "block_bi" or step % BLOCK == 0
    start = counters()
    for off in range(0, len(docs), step):
        group = docs[off:off + step]
        db.execute("BEGIN")
        add(db, "docs", group)
        if mode != "scan" and not deferred:
            add(db, "f", index_rows(mode, group))
        db.execute("COMMIT")
        if deferred and ((off + step) % BATCH == 0 or off + step >= len(docs)):
            end = min(off + step, len(docs))
            db.execute("BEGIN")
            add(db, "f", index_rows(mode, docs[off - off % BATCH:end]))
            db.execute("COMMIT")
    wal = delta(start)
    checkpoint(db)
    return {"wal": wal, "with_checkpoint": delta(start)}


def quote(t):
    return '"' + t.replace('"', '""') + '"'


def expression(mode, query):
    if mode in ("bi", "block_bi") and len(query) >= 2:
        return " AND ".join(map(encoded, grams(query, 2)))
    if mode == "tri_compact" and len(query) >= 3:
        return " AND ".join(map(quote, grams(query, 3)))
    if mode == "tri" and len(query) >= 3:
        return quote(query)
    return None


def plan(mode, query):
    match = expression(mode, query)
    if not match:
        return "SELECT id FROM docs WHERE instr(body,?)>0", (query,)
    if mode == "tri":
        return "SELECT rowid FROM f WHERE f MATCH ?", (match,)
    if mode == "block_bi":
        return ("SELECT docs.id FROM f CROSS JOIN docs WHERE f MATCH ? "
                "AND docs.id BETWEEN (f.rowid-1)*?+1 AND f.rowid*? AND instr(docs.body,?)>0",
                (match, BLOCK, BLOCK, query))
    return ("SELECT docs.id FROM f CROSS JOIN docs WHERE f MATCH ? "
            "AND docs.id=f.rowid AND instr(docs.body,?)>0", (match, query))


def oracle(docs, query):
    return [i for i, t in docs if query in t]


def matches(db, sql, args):
    return sorted(r[0] for r in db.execute(sql, args))


def measure(db, mode, query, expected, repeat):
    sql, args = plan(mode, query)
    db.execute("PRAGMA shrink_memory")
    before = counters()
    durations = []
    for _ in range(repeat + 1):
        tic = time.perf_counter_ns()
        ids = matches(db, sql, args)
        durations.append((time.perf_counter_ns() - tic) / 1e6)
        assert ids == expected, (mode, query, len(ids), len(expected))
        if len(durations) == 1:
            reads = delta(before)
    assert delta(before)["writes"] == 0
    result = {"hits": len(expected), "cold_io": reads, "ms": durations,
              "warm_median_ms": median(durations[1:])}
    match = expression(mode, query)
    if match:
        result["candidates"] = db.execute("SELECT COUNT(*) FROM f WHERE f MATCH ?", (match,)).fetchone()[0]
    return result


def stale_check(db, mode, docs, expected):
    # A missing tail plus one changed row and one deletion, with the old
    # index still present. A real store would track its own durable coverage.
    key = "автомобил"
    snapshot = 1 + len(docs)
    db.execute("BEGIN")
    db.execute("DELETE FROM docs WHERE id=2")
    db.execute("UPDATE docs SET body='теперь велосипед' WHERE id=3")
    db.execute("UPDATE docs SET body=? WHERE id=1", (key,))
    db.execute("INSERT INTO docs VALUES(?,?)", (snapshot, key))
    db.execute("COMMIT")
    # Include changed IDs even if the old index never matched them.
    candidates = set(matches(db, *plan(mode, key))) | {1, 2, 3, snapshot}
    current = [i for i in sorted(candidates)
               if db.execute("SELECT id FROM docs WHERE id=? AND instr(body,?)>0", (i, key)).fetchone()]
    assert current == [1, *[i for i in expected[key] if i not in (2, 3)], snapshot]
    return len(current)


def check_markers(path):
    sizes = {}
    for item in path.parent.iterdir():
        raw = item.read_bytes()
        assert MARKER.encode() not in raw and "автомобил".encode() not in raw
        sizes[item.name] = len(raw)
    assert not path.read_bytes().startswith(b"SQLite format 3")
    return sizes


def run(root, mode, docs, expected, repeat, step=BATCH, deferred=False):
    key = secrets.token_hex(32)
    with tempfile.TemporaryDirectory(dir=root) as work:
        path = Path(work) / "sample.db"
        db = connect(path, key)
        try:
            create(db, mode)
            data = {"initial": path.stat().st_size}
            data.update(ingest(db, mode, docs, step, deferred))
            data["size"] = path.stat().st_size
            if not repeat:
                return data
            # Force a non-empty WAL frame after the measured checkpoint.
            db.execute("UPDATE docs SET body=? WHERE id=1", (MARKER + "probe",))
            db.execute("UPDATE docs SET body=? WHERE id=1", (MARKER,))
            data["files"] = check_markers(path)
            assert data["files"]["sample.db-wal"] > 4096
        finally:
            db.close()
        try:
            wrong = connect(path, secrets.token_hex(32))
        except sqlite3.DatabaseError as error:
            assert error.sqlite_errorcode == sqlite3.SQLITE_NOTADB, error
            data["wrong_key"] = error.sqlite_errorname
        else:
            wrong.close()
            raise ValueError("wrong key accepted")
        db = connect(path, key)
        try:
            assert db.execute("PRAGMA integrity_check").fetchall() == [("ok",)]
            assert list(db.execute("SELECT id,body FROM docs ORDER BY id")) == docs
            if mode == "word":
                data["words"] = {}
                for q in ("автомобил", "мобил", "томоб", "жф", "то"):
                    data["words"][q] = [len(matches(db, "SELECT rowid FROM f WHERE f MATCH ?",
                                                   (quote(q) + suffix,))) for suffix in ("", "*")]
            else:
                data["queries"] = {q: measure(db, mode, q, ids, repeat) for q, ids in expected.items()}
                data["changed"] = stale_check(db, mode, docs, expected)
        finally:
            db.close()
        return data


def write(root, name, data):
    with (root / (name + ".json")).open("x", encoding="utf-8") as file:
        json.dump(data, file, ensure_ascii=False, indent=2)


def main(args):
    assert args.rows >= 512 and args.rows % BATCH == 0 and args.repeat > 0
    args.root.mkdir(parents=False, exist_ok=False)
    con = sqlite3.connect(":memory:")
    version = con.execute("SELECT sqlite3mc_version(),sqlite_compileoption_used('ENABLE_FTS5')").fetchone()
    con.close()
    assert sqlite3.sqlite_version == "3.54.1" and version[1] and "2.8.0" in version[0]
    docs = synthetic(args.rows)
    expected = {q: oracle(docs, q) for q in QUERIES}
    info = {"sqlite": sqlite3.sqlite_version, "extension": version[0],
            "dll": hashlib.sha256(args.dll.read_bytes()).hexdigest(),
            "study": hashlib.sha256(Path(__file__).read_bytes()).hexdigest(),
            "rows": args.rows, "repeat": args.repeat, "batch": BATCH, "block": BLOCK,
            "text_bytes": sum(len(t.encode()) for _, t in docs),
            "corpus": hashlib.sha256(json.dumps(docs).encode()).hexdigest()}
    write(args.root, "inputs", info)
    print(info, flush=True)
    for mode in MODES:
        data = run(args.root, mode, docs, expected, args.repeat)
        write(args.root, mode, data)
        print(mode, data["size"], data["with_checkpoint"]["write_bytes"], flush=True)
    costs = {}
    for mode in ("scan", "tri", "tri_compact", "bi"):
        for name, step, deferred in [("each", 1, False), ("grouped", BATCH, False),
                                     ("delayed", 1, True)]:
            if mode == "scan" and deferred:
                continue
            data = run(args.root, mode, docs[:512], {}, 0, step, deferred)
            costs[mode + "_" + name] = data
            print(mode, name, data["with_checkpoint"], flush=True)
    write(args.root, "writes512", costs)


if __name__ == "__main__":
    cli = argparse.ArgumentParser(description=__doc__)
    cli.add_argument("dll", type=Path)
    cli.add_argument("root", type=Path)
    cli.add_argument("--rows", type=int, default=32768)
    cli.add_argument("--repeat", type=int, default=3)
    args = cli.parse_args()
    dll = ctypes.WinDLL(str(args.dll.resolve()))
    dll.study_counter.argtypes = [ctypes.c_int]
    dll.study_counter.restype = ctypes.c_ulonglong
    import sqlite3
    if not __debug__:
        raise RuntimeError("run with verification enabled")
    main(args)
