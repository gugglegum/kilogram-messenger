"""Disposable browser gestures on the real background desktop and shared Owner."""

import argparse
from pathlib import Path
import runpy
import time


IMAGE = runpy.run_path(str(Path(__file__).with_name("test-peer-chat-image-viewing.py")))
FILES = IMAGE["FILES"]
SEARCH = IMAGE["SEARCH"]
ROOMS = IMAGE["ROOMS"]
ROOM_FILES = IMAGE["ROOM_FILES"]
SCOPED = IMAGE["SCOPED"]


def browse(window, event):
    wall = time.time_ns()
    window.click("conversation-files-open")
    opened = window.frame["seq"]
    tag = "conversation-files-row:" + event
    ready = window.wait(lambda view: (page := view["conversation_files"]["page"])
                        and page["sequence"] > 0 and any(row["event"] == event for row in page["rows"]), 35)
    window.click(tag)
    chosen = window.frame["seq"]
    shown = window.wait(lambda view: (card := view["conversation_files"]["card"])
                        and card["original"]["event"] == event and not view["conversation_files"]["pending"], 35)
    assert ready["owner"] == shown["owner"]
    return {
        "owner": shown["owner"], "desktop_pid": window.process.pid,
        "begin_pointer": opened, "card_pointer": chosen,
        "started_unix_ns": wall, "open_unix_ns": time.time_ns(),
        "page": ready["conversation_files"]["page"], "card": shown["conversation_files"]["card"],
    }


def filter_for(window, name):
    window.click("conversation-files-query")
    field = window.widget("conversation-files-query")
    SEARCH["command"](window, "text", widget="conversation-files-query", id=field["id"], text=name, replace=True)
    window.click("conversation-files-filter")
    return window.wait(lambda view: (page := view["conversation_files"]["page"])
                       and page["progress"] == "Complete", 35)["conversation_files"]["page"]


def save(window, name):
    FILES.fixture(window, name)
    FILES.pick(window, name, True)
    window.click("conversation-files-save")


def wait_export(window, state):
    return window.wait(lambda view: (card := view["conversation_files"]["card"])
                       and (saved := card["export"]) and saved["state"] == state
                       and not view["conversation_files"]["pending"], 50)


def copy_state(window, state):
    return window.wait(lambda view: (card := view["conversation_files"]["card"])
                       and isinstance(card["copy"], dict)
                       and card["copy"].get("Known", {}).get("state") == state
                       and not view["conversation_files"]["pending"], 120)["conversation_files"]


def exercise(fixture):
    a, b = fixture.start("A-first"), IMAGE["narrow_reader"](fixture, "B-first")
    SCOPED["fresh_pair"](a, b, "B", "A")
    a.select("B")
    context = b.select("A")["selected"]
    source = IMAGE["pattern"](a, "СТАРОЕ.png")
    incoming = IMAGE["receive_file"](a, b, source)
    IMAGE["verified_direct"](b, incoming)
    event = incoming["event_id"]
    b.stage("Черновик переживает карточку файла")
    before = b.wait(lambda view: any(d["context"] == context and d["saved"] for d in view["drafts"]), 30)
    SEARCH["begin"](b, "старое.png")
    parked_search = SEARCH["wait_page"](b, "complete")
    assert [row["event"] for row in parked_search["hits"]] == [event]
    browse(b, event)
    b.click("conversation-files-back")
    b.click("conversation-files-back")
    assert SEARCH["wait_page"](b, "complete") == parked_search
    b.click("search-cancel")
    fixture.results["personal"] = browse(b, event)
    b.click("conversation-files-message-open")
    b.ready_widget("conversation-files-message:" + event)
    fixture.results["exact_message"] = IMAGE["WORKSPACE"]["snap"](b, ["conversation-files-message:" + event])
    b.click("conversation-files-back")
    b.ready_widget("conversation-files-save")

    name = "выгрузка.png"
    save(b, name)
    wait_export(b, "saved")
    dest = FILES.fixture(b, name)
    fixture.results["created"] = FILES.same_file(source, dest)
    b.click("conversation-files-close-export")
    old = b"existing bytes kept until consent"
    dest.write_bytes(old)
    save(b, name)
    wait_export(b, "conflict")
    b.click("conversation-files-keep")
    assert dest.read_bytes() == old
    save(b, name)
    wait_export(b, "conflict")
    assert dest.read_bytes() == old
    b.click("conversation-files-replace")
    wait_export(b, "saved")
    fixture.results["replaced"] = FILES.same_file(source, dest)
    b.click("conversation-files-close-export")
    b.click("image-open:" + event)
    b.ready_widget("image-pixels", 35)
    fixture.results["verified_png"] = IMAGE["read_pixels"](b, colors=IMAGE["COLORS"])
    b.click("image-back")
    b.click("conversation-files-back")
    empty = filter_for(b, "имя вне среза")
    assert empty["rows"] == [] and not empty["partial"]
    exact = filter_for(b, "старОЕ.PNG")
    assert [row["event"] for row in exact["rows"]] == [event]
    fixture.results["name_filter"] = dict(empty=empty, matched=exact)
    b.click("conversation-files-back")
    after = b.inspect()
    assert [d for d in before["drafts"] if d["context"] == context] == [d for d in after["drafts"] if d["context"] == context]
    assert before["reading"]["selected"]["anchor"] == after["reading"]["selected"]["anchor"]
    fixture.checkpoint()

    for channel in (False, True):
        room = fixture.create_room(a, b, channel=channel)
        ROOMS.open_group(a, room)
        path = IMAGE["pattern"](a, "канал.jpg" if channel else "группа.jpg", orientation=6)
        sent = ROOM_FILES.send(a, room, ROOM_FILES.ready(a, room, path))
        ROOMS.open_group(b, room)
        offered = ROOM_FILES.matching(b, room, sent, "available")
        file_event = offered["id"]
        record = browse(b, file_event)
        assert record["card"]["copy"] == {"Missing": {"downloadable": True}}
        b.click("conversation-files-download")
        copy_state(b, "Verified")
        b.click("image-open:" + file_event)
        b.ready_widget("image-pixels", 35)
        record["verified_jpeg"] = IMAGE["read_pixels"](b, colors=IMAGE["COLORS"], rotated=True)
        b.click("image-back")
        name = "выгрузка-канал.jpg" if channel else "выгрузка-группа.jpg"
        save(b, name)
        wait_export(b, "saved")
        record["exact_export"] = FILES.same_file(path, FILES.fixture(b, name))
        b.click("conversation-files-close-export")
        retired = b.click("conversation-files-remove")
        missing = b.wait(lambda view: (card := view["conversation_files"]["card"])
                         and "Missing" in card["copy"], 30)["conversation_files"]
        assert missing["card"]["original"]["event"] == file_event and missing["page"] == record["page"]
        record["retirement"] = dict(pointer=retired, after=missing)
        b.click("conversation-files-back")
        b.click("conversation-files-back")
        fixture.results["channel" if channel else "group"] = record
        if not channel:
            path = FILES.fixture(a, "пауза.bin")
            ROOM_FILES.patterned(path, 24 * 1024 * 1024, 42)
            sent = ROOM_FILES.send(a, room, ROOM_FILES.ready(a, room, path))
            offered = ROOM_FILES.matching(b, room, sent, "available")
            start = browse(b, offered["id"])
            b.click("conversation-files-download")
            running = copy_state(b, "Downloading")
            b.click("conversation-files-download")
            paused = copy_state(b, "Paused")
            b.click("conversation-files-download")
            complete = copy_state(b, "Verified")
            assert running["page"] == paused["page"] == complete["page"] == start["page"]
            assert paused["card"]["downloaded"] < complete["card"]["downloaded"] == path.stat().st_size
            fixture.results["pause_resume"] = dict(start=start, paused=paused, complete=complete)
            b.click("conversation-files-back")
            b.click("conversation-files-back")
        fixture.checkpoint()

    a.close()
    b.close()
    b = IMAGE["narrow_reader"](fixture, "B-reopen")
    b.select("A")
    fixture.results["offline_reopen"] = browse(b, event)
    b.click("image-open:" + event)
    b.ready_widget("image-pixels", 35)
    fixture.results["offline_png"] = IMAGE["read_pixels"](b, colors=IMAGE["COLORS"])
    b.click("image-back")
    b.close()

    legacy(fixture)


def legacy(fixture):
    left, right = fixture.start("LegacyA-first"), fixture.start("LegacyB-first")
    ROOMS.DESKTOP.pair(left, right, "Right", right_label="Left")
    left.select("Right")
    right.select("Left")
    source = FILES.fixture(left, "legacy.txt")
    source.write_text("ordinary file in Legacy history", encoding="utf-8")
    received = FILES.receive(left, right, FILES.sent_file(left, source), [], download=False)
    fixture.results["legacy"] = browse(right, received["event_id"])
    assert fixture.results["legacy"]["card"]["original"]["direction"] == "Incoming"


def historical(fixture):
    a, b = fixture.start("A-first"), fixture.start("B-first")
    SCOPED["fresh_pair"](a, b, "Борис", "Анна")
    room = IMAGE["WORKSPACE"]["create_room"](a, b, "Архив после повторного вступления", False)
    for window in (a, b):
        ROOMS.open_group(window, room)
    old_member = next(member for member in ROOMS.group(b.inspect(), room)["members"] if member["local"])
    own = ROOM_FILES.send(b, room, ROOM_FILES.ready(b, room, fixture.file(b, "прежний-свой.bin", 16)))
    ROOM_FILES.matching(a, room, own)
    incoming = ROOM_FILES.send(a, room, ROOM_FILES.ready(a, room, fixture.file(a, "прежняя-аудитория.bin", 29)))
    ROOM_FILES.matching(b, room, incoming, "available")

    def acknowledged(window, event):
        return window.wait(lambda view: (page := ROOMS.page(view, room)) and any(
            row["id"] == event and row["delivery"] and all(
                item["state"] == "Stored" and item["wire"] is None for item in row["delivery"])
            for row in page["rows"]), 45)
    acknowledged(a, incoming["id"])
    acknowledged(b, own["id"])
    ROOMS.remove_member(a, room, old_member["peer"]["account"])
    removed = ROOMS.wait_group(b, room, "Removed")

    def originals(window):
        exact_own = browse(window, own["id"])
        assert exact_own["card"]["original"]["direction"] == "Own"
        assert exact_own["card"]["original"]["attachment"] == own["file"]["attachment"]
        window.click("conversation-files-back")
        window.click("conversation-files-back")
        exact_incoming = browse(window, incoming["id"])
        assert exact_incoming["card"]["original"]["direction"] == "Incoming"
        assert exact_incoming["card"]["copy"] == {"Missing": {"downloadable": False}}
        assert window.widget("conversation-files-download") is None
        window.click("conversation-files-back")
        window.click("conversation-files-back")
        return {"own": exact_own, "incoming": exact_incoming}

    b.close()
    b = fixture.start("B-reopen")
    ROOMS.open_group(b, room)
    archived = originals(b)
    fixture.results["archived_historical"] = dict(room=room, removed_head=removed["head"],
                                                  old_member=old_member, **archived)
    fixture.checkpoint()
    SCOPED["join_scoped_room"](a, b, "Борис", ROOMS.group(a.inspect(), room))
    rejoined = ROOMS.wait_group(b, room, count=2)
    new_member = next(member for member in rejoined["members"] if member["local"])
    assert new_member["id"] != old_member["id"] and new_member["peer"]["device"] != old_member["peer"]["device"]
    ROOMS.open_group(b, room)
    fixture.results["historical"] = dict(room=room, removed_head=removed["head"],
                                        old_member=old_member, new_member=new_member, **originals(b))


def visibility(fixture):
    a, b = fixture.start("A-first"), fixture.start("B-first")
    SCOPED["fresh_pair"](a, b, "B", "A")
    a.select("B")
    b.select("A")
    body = "Другое непрочитанное остаётся"
    a.send(body, settle_draft=True)
    text = SCOPED["text_row"](b, body)
    source = IMAGE["pattern"](a, "нужно-прочитать.png")
    received = FILES.receive(a, b, FILES.sent_file(a, source), [], download=False)
    event = received["event_id"]

    def exact(view):
        reading = view["reading"]["selected"]
        return {bytes(entry[1]).hex() for entry in reading["exact"]} if reading else set()

    initial = b.wait(lambda view: {event, text["event_id"]} <= exact(view), 30)
    before = initial["reading"]["selected"]
    browse(b, event)
    SEARCH["UNREAD"]["modeled_observation"](b, True)
    end_dwell = time.perf_counter() + .4
    while time.perf_counter() < end_dwell:
        assert exact(b.inspect()) == exact(initial)
    b.click("conversation-files-message-open")
    b.ready_widget("conversation-files-message:" + event)
    after = b.wait(lambda view: exact(view) == exact(initial) - {event}, 20)
    assert after["native_focused"] is False
    assert after["reading"]["selected"]["anchor"] == before["anchor"]
    assert after["reading"]["selected"]["anchor_revision"] == before["anchor_revision"]
    SEARCH["UNREAD"]["modeled_observation"](b, False)
    fixture.results["visible_original"] = {
        "event": event, "other": text["event_id"], "before": before, "after": after["reading"]["selected"],
        "physical_focus": False,
    }
    b.click("conversation-files-back")
    b.wait(lambda view: (card := view["conversation_files"]["card"]) and card["message"] is None, 15)
    b.click("conversation-files-back")
    b.wait(lambda view: view["conversation_files"]["card"] is None, 15)
    b.click("conversation-files-back")
    b.wait(lambda view: not view["conversation_files"]["open"], 15)
    fixture.checkpoint()
    protected_editors(fixture, a, b, text["event_id"], event)


def protected_editors(fixture, a, b, text_event, file_event):
    replies = runpy.run_path(str(Path(__file__).with_name("test-peer-chat-message-replies.py")))
    revisions = SEARCH["REVISIONS"]
    b_context = b.inspect()["selected"]
    reply = "Сохранённый отдельный ответ"
    replies["choose"](b, text_event)
    b.text("composer", reply)
    saved_reply = replies["saved"](b, b_context, reply, text_event)

    b.click("conversation-files-open")
    b.ready_widget("conversation-files-query")
    b.text("conversation-files-query", "НУЖНО-ПРОЧИТАТЬ.png")
    SEARCH["command"](b, "enter")
    filtered = b.wait(lambda view: (page := view["conversation_files"]["page"])
                      and page["progress"] == "Complete" and [row["event"] for row in page["rows"]] == [file_event],
                      35)["conversation_files"]["page"]
    SEARCH["command"](b, "escape")
    b.wait(lambda view: not view["conversation_files"]["open"], 10)
    assert replies["saved"](b, b_context, reply, text_event) == saved_reply

    a_context = a.inspect()["selected"]
    draft = "Сохранённый независимый черновик"
    a.text("composer", draft)
    saved = SEARCH["WORKSPACE"]["saved_direct"]
    ordinary = saved(a.wait(lambda view: saved(view, a_context, draft), 25), a_context, draft)
    a.click("revision-actions:" + text_event)
    a.click("revision-edit:" + text_event)
    a.wait(lambda view: revisions.slot(view, text_event), 25)
    edit = "Независимый буфер редакции"
    revisions.replace_editor(a, edit)
    before = revisions.slot(a.wait(lambda view: (slot := revisions.slot(view, text_event))
                           and slot["text"] == edit, 25), text_event)
    SEARCH["command"](a, "escape")
    modal = SEARCH["command"](a, "enter")
    assert not modal["conversation_files"]["open"]
    author_buffer = modal["revision_buffer"][0]
    assert author_buffer in (edit, edit + "\n")
    after = a.wait(lambda view: (slot := revisions.slot(view, text_event)) and slot["text"] == author_buffer, 25)
    assert revisions.slot(after, text_event)["pending"] is None
    assert saved(after, a_context, draft) == ordinary
    assert revisions.row(b.inspect(), text_event)["version"] is None
    assert not any(row["text"] in (reply, draft, edit) for window in (a, b)
                   for row in window.inspect()["history"])
    revisions.close_editor(a, text_event)
    assert not any(row["text"] in (reply, draft, edit) for window in (a, b) for row in window.history())
    fixture.results["protected_editors"] = dict(reply=saved_reply, filtered=filtered,
                                               ordinary=ordinary, edit_before=before,
                                               edit_after=revisions.slot(after, text_event))


def load(fixture):
    IMAGE["load"](fixture, browse=browse)
    a, b = fixture.windows[:2]
    event = fixture.results["preview_source"]["event"]
    a.select("B")
    b.select("A")
    for index in range(4):
        body = f"Сообщение за пределами измерений {index}"
        a.send(body, settle_draft=True)
        SCOPED["text_row"](b, body)
    cache = a.wait(lambda view: len(view["history"]) == 64
                   and not any(row["event_id"] == event for row in view["history"]), 30)
    found = browse(a, event)
    assert found["owner"] == cache["owner"]
    fixture.results["older_than_gui_cache"] = found
    a.click("conversation-files-back")
    a.click("conversation-files-back")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--exe", type=Path, required=True)
    parser.add_argument("--evidence", type=Path, required=True)
    parser.add_argument("--seconds", type=int, required=True)
    parser.add_argument("--background", action="store_true", required=True)
    mode = parser.add_mutually_exclusive_group()
    mode.add_argument("--load", action="store_true")
    mode.add_argument("--legacy-only", action="store_true")
    mode.add_argument("--historical-only", action="store_true")
    mode.add_argument("--visibility-only", action="store_true")
    fixture = SEARCH["Fixture"](parser.parse_args())
    fixture.report = "conversation-files-result.json"
    primary = None
    try:
        if fixture.options.load:
            load(fixture)
        elif fixture.options.legacy_only:
            legacy(fixture)
        elif fixture.options.historical_only:
            historical(fixture)
        elif fixture.options.visibility_only:
            visibility(fixture)
        else:
            exercise(fixture)
    except BaseException as error:
        primary = error
        fixture.results["primary"] = repr(error)
        raise
    finally:
        cleanup = []
        for window in reversed(fixture.windows):
            if not window.closed:
                try:
                    window.close()
                except Exception as error:
                    cleanup.append((window.name, repr(error)))
        fixture.results["closures"] = {window.name: window.closure for window in fixture.windows}
        fixture.results["window_directories"] = {window.name: str(window.directory.relative_to(fixture.out)) for window in fixture.windows}
        fixture.results["cleanup_errors"] = cleanup
        fixture.results["passed"] = primary is None and not cleanup
        fixture.checkpoint()
        if primary is None:
            assert not cleanup, cleanup


if __name__ == "__main__":
    main()
