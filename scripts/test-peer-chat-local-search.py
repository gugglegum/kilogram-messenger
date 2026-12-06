"""Exercise ordinary search widgets and measure search during the existing file load."""

import argparse
import json
import math
from pathlib import Path
import runpy
import time


HERE = Path(__file__).resolve().parent
UNREAD = runpy.run_path(str(HERE / "test-peer-chat-unread-navigation.py"))
WORKSPACE, ROOMS, SCOPED = (UNREAD[key] for key in ("WORKSPACE", "ROOMS", "SCOPED"))
Fixture = UNREAD["Fixture"]
FILES = WORKSPACE["FILES"]
ROOM_FILES = WORKSPACE["ROOM_FILES"]
REVISIONS = WORKSPACE["REVISIONS"]


def command(window, operation, **fields):
    seq = window.command(operation, **fields)
    _, frame = window.until(lambda event: event.get("kind") == "frame" and event.get("seq") == seq)
    window.frame = frame
    return frame["view"]


def begin(window, query, *, keyboard=False):
    window.click("search-open-panel")
    window.text("search-query", query)
    if keyboard:
        command(window, "enter")
    else:
        window.click("search-submit")


def wait_page(window, progress):
    return window.wait(lambda view: (p := view["search"]["page"]) and p["progress"] == progress, 60)["search"]["page"]


def await_cut(window, address, cut=None):
    observed = window.wait(lambda view: (m := UNREAD["known"](view, address)) is not None
                           and view["reading"]["selected"] == m and (cut is None or m["cut"] == cut), 40)
    return UNREAD["known"](observed, address)["cut"]


def exact_result(reader, event, query, address, *, keyboard=False, mark_visible=False):
    await_cut(reader, address)
    before = UNREAD["known"](reader.inspect(), address)
    assert before is not None
    begin(reader, query, keyboard=keyboard)
    page = wait_page(reader, "complete")
    assert [row["event"] for row in page["hits"]] == [event], page
    assert UNREAD["known"](reader.inspect(), address) == before
    assert event not in UNREAD["visible_events"](reader.inspect())
    hit_capture = WORKSPACE["snap"](reader, [f"search-hit:{event}", f"search-open:{event}"])
    reader.click(f"search-open:{event}")
    view = reader.wait(lambda v: v["search"]["opened"] == event and UNREAD["shown"](v, event), 40)
    original = view["search"]["original"]
    assert original["event"] == event and len(original["request"]) == 32
    assert UNREAD["known"](view, address) == before
    opened_capture = WORKSPACE["snap"](reader, ["search-back"])
    after_preview = before
    if mark_visible:
        UNREAD["modeled_observation"](reader, True)
        after_preview = UNREAD["exact"](reader, address, before["exact_count"] - 1, before["cut"], expanded=True)
        UNREAD["modeled_observation"](reader, False)
        assert after_preview["anchor"] == before["anchor"]
        assert after_preview["anchor_revision"] == before["anchor_revision"]
        assert list(after_preview["exact"]) == [entry for entry in before["exact"] if bytes(entry[1]).hex() != event]
    reader.click("search-back")
    returned = wait_page(reader, "complete")
    assert returned == page
    reader.click("search-cancel")
    view = reader.wait(lambda v: not v["search"]["open"], 30)
    assert UNREAD["known"](view, address) == after_preview
    return dict(event=event, original=original, page=page, before=before, after_preview=after_preview,
                hits=hit_capture, history=opened_capture)


def exercise(fixture):
    a, b = (fixture.start(name) for name in ("A-first", "B-first"))
    SCOPED["fresh_pair"](a, b, "Борис", "Анна")
    address = b.select("Анна")["selected"]
    start = await_cut(b, address, 1)
    a.select("Борис")
    old = WORKSPACE["original_pair"](a, b, "Приглашение ИКС — Японский 日本")
    begin(b, "ИКС")
    before_edit = wait_page(b, "complete")
    assert before_edit["hits"][0]["event"] == old["event_id"] and "Приглашение" in before_edit["hits"][0]["excerpt"]
    updated = "Протокол ИКС — Японский 日本"
    REVISIONS.edit(a, old["event_id"], updated)
    REVISIONS.reconcile(a, old["event_id"])
    edited = SCOPED["direct_revision"](b, old["event_id"], updated)
    stale = b.wait(lambda v: v["search"]["page"] is None
                   and "История изменилась" in (v["search"]["problem"] or ""), 40)
    assert stale["search"]["opened"] is None
    b.click("search-cancel")
    REVISIONS.close_editor(a, old["event_id"])
    file = fixture.file(a, "КОНСПЕКТ-японский.bin", 13)
    offered = FILES.sent_file(a, file)
    row = FILES.receive(a, b, offered, [], download=False)
    last = None
    for index in range(65):
        body = f"Обычная строка между результатами {index:02}"
        _, admitted = a.send(body, settle_draft=True)
        last = SCOPED["sent_original"](a, admitted)
    SCOPED["text_row"](b, last["text"])
    await_cut(b, address, start + 67)
    cached = b.inspect()["history"]
    assert len(cached) == 64 and old["event_id"] not in {row["event_id"] for row in cached}
    draft = "Сохранённый черновик рядом с поиском"
    b.text("composer", draft)
    saved = WORKSPACE["saved_direct"]
    durable = saved(b.wait(lambda v: saved(v, address, draft), 40), address, draft)
    fixture.results["direct"] = exact_result(b, old["event_id"], "икс — японский", address, keyboard=True)
    assert fixture.results["direct"]["original"]["version"]["event"] == edited["version"]["event"]
    assert fixture.results["direct"]["original"]["version"]["text"] == updated
    assert fixture.results["direct"]["original"]["request"] == old["request_id"]
    fixture.results["direct"]["preceding_stale"] = dict(page=before_edit, status=stale["search"]["problem"])
    fixture.results["file"] = exact_result(b, row["event_id"], "конспект-ЯПОНСКИЙ", address)
    assert not any(state.get("event") == row["event_id"] and state["state"] in ("verified", "downloading")
                   for state in b.inspect().get("files", []))
    assert saved(b.inspect(), address, draft) == durable
    fixture.checkpoint()

    for kind, is_channel in (("group", False), ("channel", True)):
        room = WORKSPACE["create_room"](a, b, "Поиск · " + kind, is_channel)
        ROOMS.open_group(b, room)
        start = await_cut(b, room)
        ROOMS.open_group(a, room)
        _, old_room = ROOMS.group_send(a, room, "Протокол встречи 署名")
        for index in range(9):
            _, last_room = ROOMS.group_send(a, room, f"Обычная публикация {index}")
        ROOMS.open_group(b, room)
        ROOMS.expect_group(b, room, last_room)
        await_cut(b, room, start + 10)
        assert not any(item["id"] == old_room["id"] for item in ROOMS.page(b.inspect(), room)["rows"])
        if is_channel:
            command(b, "narrow-workspace")
        fixture.results["rooms"][kind] = exact_result(b, old_room["id"], "встречи 署名", room, mark_visible=not is_channel)
        source = fixture.file(a, f"протокол-{kind}.bin", 19)
        attachment = ROOM_FILES.send(a, room, ROOM_FILES.ready(a, room, source))
        incoming = ROOM_FILES.matching(b, room, attachment, "available")
        await_cut(b, room, start + 11)
        fixture.results["rooms"][kind]["file"] = exact_result(b, incoming["id"], f"ПРОТОКОЛ-{kind}.BIN", room)
        fixture.checkpoint()

    b.select("Анна")
    fixture.results["narrow_direct"] = exact_result(b, old["event_id"], "протокол икс", address, keyboard=True)
    assert fixture.results["narrow_direct"]["history"]["render"]["size"] == [680, 520]
    assert saved(b.inspect(), address, draft) == durable
    begin(b, "несуществующая фраза")
    assert wait_page(b, "complete")["matches"] == 0
    b.click("help-open")
    blocked = command(b, "escape")
    assert blocked["search"]["open"] and blocked["search"]["opened"] is None
    if b.widget("help-close"):
        b.click("help-close")
    b.click("search-cancel")
    fixture.results["modal_priority"] = True
    a.close()
    b.close()
    b = fixture.start("B-reopen")
    assert b.select("Анна")["selected"] == address
    assert not b.inspect()["search"]["open"]
    assert saved(b.wait(lambda v: saved(v, address, draft), 40), address, draft) == durable
    fixture.results["offline_reopen"] = exact_result(b, old["event_id"], "ЯПОНСКИЙ 日本", address)


def review(fixture):
    a, b = (fixture.start(name) for name in ("A-review", "B-review"))
    SCOPED["fresh_pair"](a, b, "Борис", "Анна")
    address = a.select("Борис")["selected"]
    b.select("Анна")
    original = WORKSPACE["original_pair"](a, b, "Искомый оригинал для редакции")
    event = original["event_id"]
    ordinary = "Отдельный сохранённый черновик"
    edit = "Самостоятельный буфер редакции"
    a.text("composer", ordinary)
    saved = WORKSPACE["saved_direct"]
    draft = saved(a.wait(lambda v: saved(v, address, ordinary), 40), address, ordinary)
    await_cut(a, address)
    before = UNREAD["known"](a.inspect(), address)
    begin(a, "искомый оригинал", keyboard=True)
    page = wait_page(a, "complete")
    assert [row["event"] for row in page["hits"]] == [event]
    a.click("search-open:" + event)
    opened = a.wait(lambda v: v["search"]["opened"] == event and UNREAD["shown"](v, event), 40)
    assert opened["search"]["original"]["request"] == original["request_id"]
    a.click("revision-edit:" + event)
    a.wait(lambda v: REVISIONS.slot(v, event), 25)
    REVISIONS.replace_editor(a, edit)

    def buffers(view, revision_text):
        slot = REVISIONS.slot(view, event)
        buffer = view["revision_buffer"]
        if (slot and buffer and slot["pending"] is None and revision_text(slot["text"])
                and buffer == [slot["text"], slot["stamp"]["revision"], True]):
            assert saved(view, address, ordinary) == draft
            assert view["search"]["opened"] == event and UNREAD["known"](view, address) == before
            return slot

    pre = buffers(a.wait(lambda v: buffers(v, lambda s: s == edit), 35), lambda s: s == edit)
    fixture.results["review_modal"] = {"original": original, "before": before, "draft": draft, "slot": pre,
                                         "render": WORKSPACE["snap"](a, ["revision-editor", "revision-submit"])}
    command(a, "escape")
    escape_seq = a.frame["seq"]
    assert buffers(a.inspect(), lambda s: s == edit) == pre
    after_enter = command(a, "enter")
    enter_seq = a.frame["seq"]
    entered = after_enter["revision_buffer"][0]
    assert entered in (edit, edit + "\n")
    exact_body = lambda s: s == entered
    post = buffers(a.wait(lambda v: buffers(v, exact_body), 35), exact_body)
    fixture.results["review_modal"].update(escape_seq=escape_seq, enter_seq=enter_seq, kept_after=post)
    assert post["stamp"]["revision"] >= pre["stamp"]["revision"]
    assert REVISIONS.row(b.inspect(), event)["text"] == original["text"]
    assert {row["event_id"] for row in b.history() if row["text"].startswith((ordinary, edit))} == set()
    a.click("revision-submit")
    request = REVISIONS.get_original(a, event)
    reconciled = REVISIONS.reconcile(a, event)["pending"]
    version_id = bytes(reconciled["state"]["Event"]).hex()
    assert request["request"] == reconciled["request"] and request["stamp"] == post["stamp"]
    revised = SCOPED["direct_revision"](b, event, post["text"].strip())
    assert revised["version"]["event"] == version_id and revised["request_id"] == original["request_id"]
    fixture.results["review_modal"].update(explicit_request=request, revision=version_id)
    fixture.checkpoint()
    REVISIONS.close_editor(a, event)
    if a.widget("search-back"):
        a.click("search-back")
    if a.widget("search-cancel"):
        a.click("search-cancel")
    a.wait(lambda v: not v["search"]["open"], 30)
    verified = exact_result(a, event, "самостоятельный буфер", address, keyboard=True)
    assert verified["original"]["version"]["event"] == version_id and verified["before"] == before
    assert saved(a.inspect(), address, ordinary) == draft
    fixture.results["review_modal"].update(reopened_result=verified, final_draft=draft)


def load_search_trace(journal, started, rendered):
    completed = None
    steps = {}
    with journal.open(encoding="utf-8") as stream:
        for line in stream:
            observation = json.loads(line)
            if observation["tick"] < started:
                continue
            if observation["tick"] > rendered:
                break
            search = observation["event"].get("view", {}).get("search", {})
            page = search.get("page")
            if page and page["progress"] == "complete":
                completed = page
            for item in search.get("timings", []):
                key = item["token"], item["step"]
                assert steps.get(key, item) == item
                steps[key] = item
    return completed, steps


def load(fixture):
    a, b = (fixture.start(name) for name in ("A", "B"))
    SCOPED["fresh_pair"](a, b, "B", "A")
    seed = []
    originals = {}
    portions = ((0, 56), (56, 113), (113, 170))
    markers = set(range(7, 136, 8)) | {169}
    for batch, (start, end) in enumerate(portions, 1):
        a.select("B")
        b.select("A")
        sender, reader = (a, b) if batch == 1 else (b, a)
        sender.live("B" if batch == 1 else "A")
        context = sender.inspect()["selected"]
        for index in range(start, end):
            suffix = " контрольный редкий маркер" if index in markers else ""
            body = f"Старая строка {index:03d}{suffix}"
            ROOMS.stage_load_message(sender, body, fixture.out / "seed-input-retries.jsonl")
            button = SCOPED["ready_scope_send"](sender, context, body)
            command(sender, "click", widget="send", id=button["id"])
            received = SCOPED["text_row"](reader, body)
            admission = {**received, "context": context}
            last = SCOPED["sent_original"](sender, admission)
            originals[last["event_id"]] = last["request_id"]
        received = SCOPED["text_row"](reader, last["text"])
        assert received["event_id"] == last["event_id"] and received["request_id"] == last["request_id"]
        seed.append(dict(sender=sender.name, first=start, count=end-start,
                         last_event=last["event_id"], last_request=last["request_id"]))
    fixture.results["seed"] = seed
    c, d = (fixture.start(name) for name in ("C", "D"))
    SCOPED["fresh_pair"](c, d, "D отдельно", "C отдельно для D")
    b.select("A")
    confirmed = {row["event_id"]: row["request_id"] for row in b.history()}
    assert len(originals) == 170 and all(confirmed.get(event) == request for event, request in originals.items())
    fixture.results["seed_confirmed"] = len(originals)
    for window in (b, d):
        window.wait(lambda v: v["reading"]["selected"] and v["reading"]["selected"]["exact_count"] > 0, 40)
        window.click("reading-mark")
        window.wait(lambda v: (m := v["reading"]["selected"]) and m["exact_count"] == 0
                    and not m["overflow"] and not v["reading"]["pending"], 35)
        if window.widget("history-return-latest"):
            window.click("history-return-latest")
    group = fixture.create_room(a, b, channel=False)
    channel = fixture.create_room(a, b, channel=True)
    gestures = []
    wall_origin = time.time() - time.perf_counter()

    def while_sending(sample):
        if sample == 0:
            # The seeded profile can keep an ordinary pinned page after
            # returning from the room transfers. Establish the visible tail
            # through the usual unread jump before arming the first GPU watch.
            if b.widget("history-return-latest"):
                b.click("history-return-latest")
            text = "Проверка хвоста перед замерами"
            ROOMS.stage_load_message(a, text, fixture.out / "seed-input-retries.jsonl")
            context = a.inspect()["selected"]
            button = SCOPED["ready_scope_send"](a, context, text)
            command(a, "click", widget="send", id=button["id"])
            tail = SCOPED["text_row"](b, text)
            b.wait(lambda v: (m := v["reading"]["selected"]) and m["exact_count"] == 1
                   and bytes(m["exact"][0][1]).hex() == tail["event_id"], 40)
            b.click("reading-open")
            b.wait(lambda v: UNREAD["shown"](v, tail["event_id"]) and not v["reading"]["pending"], 35)
            b.click("reading-mark")
            b.wait(lambda v: (m := v["reading"]["selected"]) and m["exact_count"] == 0
                   and not v["reading"]["pending"] and UNREAD["shown"](v, tail["event_id"]), 35)
            fixture.results["measured_tail"] = tail
            search_started = time.perf_counter()
            begin(a, "редкий маркер")
            gestures.append(dict(sample=sample, action="begin", at=search_started))
        if sample in (12, 24, 36, 48, 60):
            view = a.inspect()["search"]
            if view["page"] and view["page"]["progress"] == "continue":
                a.click("search-continue")
                gestures.append(dict(sample=sample, action="continue", at=time.perf_counter()))

    metrics = SCOPED["scope_load"](a, b, c, d, group, channel, fixture.out, before_sample=while_sending)
    wall_tail = time.time() - time.perf_counter()
    assert abs(wall_origin - wall_tail) <= .010, (wall_origin, wall_tail)
    samples = [json.loads(line) for line in (fixture.out / "scope-latency.jsonl").read_text(
        encoding="utf-8").splitlines()]
    # File exports can outlive the search session. Read the observations from
    # the measured interval while the completed search was still on screen.
    completed, measured = load_search_trace(fixture.out / "A.jsonl", gestures[0]["at"], samples[-1]["render"])
    assert completed and completed["total"] >= 170 and completed["matches"] == len(markers)
    assert completed["page"] == 2 and completed["hits"][-1]["event"] == last["event_id"]
    overlaps = []
    for item in measured.values():
        earliest = item["wall_us"] / 1e6 - max(wall_origin, wall_tail) - .002
        latest = item["wall_us"] / 1e6 - min(wall_origin, wall_tail) + item["elapsed_us"] / 1e6 + .002
        for sample in samples:
            if sample["start"] < earliest and latest < sample["render"]:
                overlaps.append(dict(step=item["step"], sample=sample["sample"]))
    timings = sorted(item["elapsed_us"] / 1000 for item in measured.values())
    assert overlaps and any(gesture["action"] == "continue" for gesture in gestures), (gestures, overlaps)
    metrics["search"] = dict(gestures=gestures, overlaps=overlaps, page=completed, owner_steps=len(timings),
                             owner_p95_ms=timings[math.ceil(0.95 * len(timings)) - 1],
                             owner_max_ms=timings[-1], wall_minus_perf_seconds=[wall_origin, wall_tail],
                             containment_margin_seconds=.002)
    fixture.results["load"] = metrics
    assert metrics["samples"] == 62 and metrics["p95_ms"] < 500 and metrics["max_ms"] <= 2000, metrics
    assert metrics["search"]["owner_p95_ms"] <= 20, metrics["search"]


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--exe", type=Path, required=True)
    parser.add_argument("--evidence", type=Path, required=True)
    parser.add_argument("--seconds", type=int, required=True)
    parser.add_argument("--background", action="store_true", required=True)
    scenario = parser.add_mutually_exclusive_group()
    scenario.add_argument("--load", action="store_true")
    scenario.add_argument("--review", action="store_true")
    fixture = Fixture(parser.parse_args())
    fixture.report = "local-search-result.json"
    error = None
    try:
        (load if fixture.options.load else review if fixture.options.review else exercise)(fixture)
    except BaseException as exc:
        error = exc
        fixture.results["primary"] = repr(exc)
        raise
    finally:
        cleanup = []
        for window in reversed(fixture.windows):
            if not window.closed:
                try:
                    window.close()
                except Exception as exc:
                    cleanup.append((window.name, repr(exc)))
        fixture.results["closures"] = {window.name: window.closure for window in fixture.windows}
        fixture.results["cleanup_errors"] = cleanup
        fixture.results["passed"] = error is None and not cleanup
        fixture.checkpoint()
        if error is None:
            assert not cleanup, cleanup


if __name__ == "__main__":
    main()
