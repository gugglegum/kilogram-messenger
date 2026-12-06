"""Use the reaction palette on real cards in disposable offscreen profiles."""

import argparse
import hashlib
import json
from pathlib import Path
import runpy


HERE = Path(__file__).resolve().parent
REPLIES = runpy.run_path(str(HERE / "test-peer-chat-message-replies.py"))
SEARCH, WORKSPACE, ROOMS, SCOPED, FILES = (
    REPLIES[name] for name in ("SEARCH", "WORKSPACE", "ROOMS", "SCOPED", "FILES")
)


def choose(window, event, choice, *, open_menu=True):
    menu = "reaction-menu:" + event
    REPLIES["reveal"](window, menu)
    if open_menu:
        window.click(menu)
    option = ("reaction-clear:" + event if choice is None
              else f"reaction-choice:{event}:{choice}")
    window.ready_widget(option)
    evidence = WORKSPACE["snap"](window, [menu, option])
    window.click(option)
    return evidence


def visible_total(window, event):
    tag = "reaction-summary:" + event
    REPLIES["reveal"](window, tag)
    return WORKSPACE["snap"](window, [tag])


def empty_total(window, event):
    menu = "reaction-menu:" + event
    REPLIES["reveal"](window, menu)
    view = window.wait(lambda _: window.widget("reaction-summary:" + event) is None
                       and window.widget(menu) is not None, 25)
    assert view is not None
    return WORKSPACE["snap"](window, [menu])


def empty_room_total(window, event):
    row = "group-row:" + event
    REPLIES["reveal"](window, row)
    window.wait(lambda _: window.widget(row) is not None
                and window.widget("reaction-summary:" + event) is None, 25)
    return WORKSPACE["snap"](window, [row])


def exercise_direct(fixture, a, b):
    a.select("B")
    context = b.select("A")["selected"]
    text = "Точное сообщение для реакции"
    original = WORKSPACE["original_pair"](a, b, text)
    event = original["event_id"]
    draft_text = "Не отправленный черновик рядом с реакцией"
    b.text("composer", draft_text)
    before = REPLIES["saved"](b, context, draft_text, None)
    REPLIES["open_search_row"](b, event, text)
    palette = choose(b, event, 0)
    incoming = visible_total(a, event)
    b.click("search-back")
    b.click("search-cancel")
    b.wait(lambda view: not view["search"]["open"], 25)
    assert REPLIES["saved"](b, context, draft_text, None) == before
    b.close()
    b = fixture.start("B-reopen")
    assert b.select("A")["selected"] == context
    assert REPLIES["saved"](b, context, draft_text, None) == before
    REPLIES["open_search_row"](b, event, text)
    b.click("reaction-menu:" + event)
    b.ready_widget("reaction-clear:" + event)
    restored_choice = WORKSPACE["snap"](b, ["reaction-menu:" + event, "reaction-clear:" + event])
    changed = choose(b, event, 1, open_menu=False)
    cleared = choose(b, event, None)
    erased = empty_total(a, event)
    fixture.results["direct"] = dict(original=original, draft=before, palette=palette,
                                     received=incoming, restored_choice=restored_choice,
                                     changed=changed, clear=cleared, erased=erased)
    fixture.checkpoint()

    REPLIES["choose"](b, event)
    REPLIES["saved"](b, context, draft_text, event)
    b.click("search-back")
    b.click("search-cancel")
    assert REPLIES["saved"](b, context, draft_text, event)["reply_target"] == event
    b.click("send")
    reply = SCOPED["text_row"](a, draft_text)
    assert reply["reply"] and reply["event_id"] == SCOPED["text_row"](b, draft_text)["event_id"]
    new_draft = "Черновик во время просмотра ответа"
    a_context = a.inspect()["selected"]
    a.text("composer", new_draft)
    held = REPLIES["saved"](a, a_context, new_draft, None)
    revisions = WORKSPACE["REVISIONS"]
    edit_text = "Текст в отдельном редакторе"
    REPLIES["open_search_row"](a, event, text)
    REPLIES["reveal"](a, "revision-actions:" + event)
    a.click("revision-actions:" + event)
    a.click("revision-edit:" + event)
    a.ready_widget("revision-editor")
    revisions.replace_editor(a, edit_text)
    editor = a.wait(lambda view: (slot := revisions.slot(view, event)) and slot["text"] == edit_text, 25)
    action = a.widget("reaction-menu:" + event)
    assert action is None or not action["enabled"]
    editor_capture = WORKSPACE["snap"](a, ["revision-editor"])
    revisions.close_editor(a, event)
    if a.widget("search-back"):
        a.click("search-back")
    if a.widget("search-cancel"):
        a.click("search-cancel")
    assert REPLIES["saved"](a, a_context, new_draft, None) == held
    point = REPLIES["open_target"](a, reply["event_id"], event, text, "OriginalText",
                                    on_card=lambda window: choose(window, event, 2))
    assert REPLIES["saved"](a, a_context, new_draft, None) == held
    reaction_for_reply = choose(a, reply["event_id"], 4)
    reply_total = visible_total(b, reply["event_id"])
    source = fixture.file(a, "файл-для-реакции.bin", 79)
    file = FILES.receive(a, b, FILES.sent_file(a, source), [], download=False)
    on_file = choose(b, file["event_id"], 0)
    file_total = visible_total(a, file["event_id"])
    b.ready_widget("file-download:" + file["event_id"])
    assert b.widget("file-save:" + file["event_id"]) is None
    b.click("file-download:" + file["event_id"])
    FILES.wait_save(b, file)
    destination = FILES.fixture(b, "сохранённая-копия.bin")
    FILES.export(b, file, destination.name)
    b.wait(lambda view: view.get("file_action") == "saved", 60)
    created = FILES.same_file(source, destination)
    previous = b"disposable existing file"
    destination.write_bytes(previous)
    FILES.export(b, file, destination.name)
    b.ready_widget("file-keep", 60)
    assert destination.read_bytes() == previous
    b.click("file-keep")
    b.wait(lambda view: view.get("file_action") == "accepted" and view.get("problem") is None, 60)
    assert destination.read_bytes() == previous
    FILES.export(b, file, destination.name)
    b.click("file-replace")
    b.wait(lambda view: view.get("file_action") == "saved", 60)
    replaced = FILES.same_file(source, destination)
    assert REPLIES["saved"](a, a_context, new_draft, None) == held
    fixture.results["cards"] = dict(reply=reply, point=point, draft=held,
                                    editor=revisions.slot(editor, event), editor_capture=editor_capture,
                                    reaction_for_reply=reaction_for_reply, reply_total=reply_total,
                                    file=file, on_file=on_file, file_total=file_total,
                                    file_created=created, file_replaced=replaced)
    fixture.checkpoint()
    return b, (event, text, a_context, new_draft, held)


def exercise_rooms(fixture, a, b, previous_direct):
    for channel in (False, True):
        title = "Канал с реакциями" if channel else "Группа с реакциями"
        room = WORKSPACE["create_room"](a, b, title, channel=channel, contact_label="B")
        windows = [a, b]
        if channel:
            c = fixture.start("C-first")
            SCOPED["fresh_pair"](a, c, "C", "A")
            a.select("B")
            if previous_direct:
                direct_event, text, a_context, new_draft, held = previous_direct
                REPLIES["open_search_row"](a, direct_event, text)
                before_switch = visible_total(a, direct_event)
                a.select("C")
                assert a.widget("reaction-summary:" + direct_event) is None
                assert not a.inspect()["search"]["open"]
                assert a.select("B")["selected"] == a_context
                assert REPLIES["saved"](a, a_context, new_draft, None) == held
                fixture.results["navigation"] = dict(event=direct_event, before_switch=before_switch,
                                                      restored_draft=held)
            card = ROOMS.wait_group(a, room, "Active", 2)
            SCOPED["join_scoped_room"](a, c, "C", card)
            for window in (a, b, c):
                ROOMS.wait_group(window, room, "Active", 3)
            windows.append(c)
        for window in windows:
            ROOMS.open_group(window, room)
        original = ROOMS.group_send(a, room, "Сообщение для реакции в комнате")[1]
        for window in windows[1:]:
            ROOMS.expect_group(window, room, original)
        SEARCH["await_cut"](b, room, 1)
        event = original["id"]
        palette = choose(b, event, 3)
        received = visible_total(a, event)
        other_reader = None
        if channel:
            assert b.widget("reaction-summary:" + event) is None
            menu = "reaction-menu:" + event
            REPLIES["reveal"](c, menu)
            assert c.widget("reaction-summary:" + event) is None
            other_reader = WORKSPACE["snap"](c, [menu])
        cleared = choose(b, event, None)
        if not channel:
            erased = empty_total(a, event)
        else:
            a.wait(lambda _: a.widget("reaction-summary:" + event) is None, 30)
            erased = WORKSPACE["snap"](a, ["conversation-details"])
        fixture.results["channel" if channel else "group"] = dict(
            original=original, palette=palette, received=received, clear=cleared, erased=erased,
            private_subscriber_delivery=channel, other_reader=other_reader)
        fixture.checkpoint()
        if channel:
            previous_head = original["head"]
            for position in range(2, 66):
                last = ROOMS.group_send(a, room, f"Публикация {position:02d}")[1]
                if position == 64:
                    assert last["head"] == previous_head
                    fixture.results["channel"]["previous_tail"] = last
            assert last["head"] != previous_head
            ROOMS.expect_group(b, room, last)
            REPLIES["open_search_row"](b, event, original["text"])
            historical = choose(b, event, 4)
            REPLIES["open_search_row"](a, event, original["text"])
            historic_effect = visible_total(a, event)
            fixture.results["channel"].update(
                new_head=last, historical_choice=historical, historical_effect=historic_effect)
            fixture.checkpoint()


def offline_group(fixture, a, b):
    c = fixture.start("C-first")
    SCOPED["fresh_pair"](a, c, "C", "A")
    SCOPED["fresh_pair"](b, c, "C", "B")
    a.select("B")
    room = WORKSPACE["create_room"](a, b, "Реакции без сети", channel=False, contact_label="B")
    def finish_first_admission():
        if a.widget("conversation-details-close"):
            a.click("conversation-details-close")
        published = ROOMS.group_send(a, room, "Первое присоединение подтверждено")[1]
        ROOMS.expect_group(b, room, published)

    SCOPED["join_scoped_room"](a, c, "C", ROOMS.wait_group(a, room, "Active", 2),
                             before_repeat=finish_first_admission)
    for window in (a, b, c):
        ROOMS.wait_group(window, room, "Active", 3)
        ROOMS.open_group(window, room)
    original = ROOMS.group_send(a, room, "Реакция на сохранённое сообщение")[1]
    for window in (b, c):
        ROOMS.expect_group(window, room, original)
    event = original["id"]
    c.close()
    effects = []
    for choice in range(4):
        palette = choose(a, event, choice)
        received = "reaction-total:" + event + f":{choice}:1"
        REPLIES["reveal"](b, received)
        effects.append(dict(choice=choice, palette=palette, received=WORKSPACE["snap"](b, [received])))
    clear = choose(a, event, None)
    cleared = empty_room_total(b, event)
    continued = ROOMS.group_send(a, room, "Собеседник получает текст, пока третий профиль закрыт")[1]
    ROOMS.expect_group(b, room, continued)
    fixture.results["offline_group"] = dict(original=original, effects_before_c=effects, clear=clear,
                                           b_cleared=cleared, continued=continued, c_closed=c.closure)
    fixture.checkpoint()
    a.close()
    a = fixture.start("A-reopen")
    ROOMS.wait_group(a, room, "Active", 3)
    ROOMS.open_group(a, room)
    REPLIES["open_search_row"](a, event, original["text"])
    own_clear = "reaction-status:" + event
    REPLIES["reveal"](a, own_clear)
    assert a.widget("reaction-summary:" + event) is None
    reopened = WORKSPACE["snap"](a, [own_clear])
    c = fixture.start("C-reopen")
    ROOMS.wait_group(c, room, "Active", 3)
    ROOMS.open_group(c, room)
    ROOMS.expect_group(c, room, continued)
    REPLIES["open_search_row"](c, event, original["text"])
    final = empty_room_total(c, event)
    fixture.results["offline_group"].update(before_c_return=reopened, c_final=final)
    fixture.checkpoint()


def migrate(fixture, previous):
    def open_window(executable, name, directory=None, boundary=None):
        controls = {"KILOGRAM_TEST_REACTIONS_INIT_STOP": boundary} if boundary else None
        window = ROOMS.DESKTOP.Window(executable, fixture.out, name, fixture.deadline,
                                     directory=directory, extra_env=controls, background=True)
        fixture.windows.append(window)
        return window

    a, b = (open_window(previous, name) for name in ("PA-v11", "PB-v11"))
    for window in (a, b):
        window.create()
        assert json.loads((window.home / "setup.json").read_bytes())["version"] == 11
    ROOMS.DESKTOP.pair(a, b, "B", right_label="A")
    a.select("B")
    context = b.select("A")["selected"]
    original = WORKSPACE["original_pair"](a, b, "Сообщение из прежнего профиля")
    SEARCH["await_cut"](b, context, 1)
    reading = b.inspect()["reading"]["selected"]
    draft = "Черновик из прежнего профиля"
    b.text("composer", draft)
    before = REPLIES["saved"](b, context, draft, None)
    b.close()
    _, admission = a.send("Личный оригинал на границе обновления", settle_draft=True)
    pending = SCOPED["sent_original"](a, admission)

    checkpoint = []
    for boundary in ("profile-written", "vault-written"):
        interrupted = open_window(fixture.options.exe, "PB-" + boundary, b.directory, boundary)
        failure = interrupted.wait(lambda view: view["lifecycle"] == "Failed", 75)
        assert "Controlled reactions initialization interruption: " + boundary in failure["problem"]
        interrupted.close(expected_failure=True, expected_owner_started=True)
        raw = (b.home / "setup.json").read_bytes()
        header = json.loads(raw)
        assert header["version"] == 12 and not header["reactions"]["ready"]
        reason = SCOPED["predecessor_refusal"](previous, fixture.out, fixture.deadline,
                                              b.directory, fixture.windows, "PB-old-refusal-" + boundary)
        checkpoint.append(dict(boundary=boundary, pending_sha=hashlib.sha256(raw).hexdigest(),
                               old_refusal=reason, closure=interrupted.closure))
        fixture.results["migration"] = dict(checkpoint=checkpoint, pending=pending, original=original)
        fixture.checkpoint()
    assert checkpoint[0]["pending_sha"] == checkpoint[1]["pending_sha"]
    reader = open_window(fixture.options.exe, "PB-current", b.directory)
    reader.create()
    assert reader.select("A")["selected"] == context
    profile = json.loads((reader.home / "setup.json").read_bytes())
    assert profile["version"] == 12 and profile["reactions"]["ready"]
    assert profile["reactions"]["token"] == header["reactions"]["token"]
    mixed = SCOPED["text_row"](reader, pending["text"])
    assert all(mixed[key] == pending[key] for key in ("event_id", "request_id", "text"))
    retained = SCOPED["text_row"](reader, original["text"])
    assert all(retained[key] == original[key] for key in ("event_id", "request_id", "text"))
    assert REPLIES["saved"](reader, context, draft, None) == before
    SEARCH["await_cut"](reader, context, 2)
    after = reader.inspect()["reading"]["selected"]
    assert all(after[key] == reading[key] for key in ("target", "binding", "anchor", "anchor_revision"))
    assert all(point in after["exact"] for point in reading["exact"])
    reader.click("send")
    ordinary = SCOPED["text_row"](a, draft)
    assert ordinary["event_id"] == SCOPED["text_row"](reader, draft)["event_id"]
    a.close()
    upgraded = open_window(fixture.options.exe, "PA-current", a.directory)
    upgraded.create()
    upgraded.select("B")
    upgraded.live("B")
    reader.live("A")
    REPLIES["open_search_row"](upgraded, original["event_id"], original["text"])
    REPLIES["open_search_row"](reader, original["event_id"], original["text"])
    picked = choose(reader, original["event_id"], 0)
    shown = visible_total(upgraded, original["event_id"])
    unavailable = REPLIES["history_without_composer"](
        fixture, upgraded, lambda: open_window(fixture.options.exe, "PA-history-only", a.directory),
        "B", original)
    history_only = fixture.windows[-1]
    REPLIES["open_search_row"](history_only, original["event_id"], original["text"])
    retained_reaction = visible_total(history_only, original["event_id"])
    assert history_only.widget("reaction-menu:" + original["event_id"]) is None
    fixture.results["migration"].update(
        ready=True, mixed=mixed, reading_before=reading, reading_after=after, draft=before,
        ordinary=ordinary, picked=picked, shown=shown, composer_unavailable=unavailable,
        history_only_reaction=retained_reaction)
    fixture.checkpoint()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--exe", type=Path, required=True)
    parser.add_argument("--evidence", type=Path, required=True)
    parser.add_argument("--seconds", type=int, required=True)
    parser.add_argument("--background", action="store_true", required=True)
    parser.add_argument("--previous", type=Path)
    parser.add_argument("--only", choices=("direct", "rooms", "offline"))
    fixture = SEARCH["Fixture"](parser.parse_args())
    fixture.report = "message-reactions-result.json"
    primary = None
    try:
        if fixture.options.previous:
            migrate(fixture, fixture.options.previous)
        else:
            a, b = (fixture.start(name) for name in ("A-first", "B-first"))
            SCOPED["fresh_pair"](a, b, "B", "A")
            previous_direct = None
            if fixture.options.only == "offline":
                offline_group(fixture, a, b)
            else:
                if fixture.options.only != "rooms":
                    b, previous_direct = exercise_direct(fixture, a, b)
                if fixture.options.only != "direct":
                    exercise_rooms(fixture, a, b, previous_direct)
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
        fixture.results["window_directories"] = {
            window.name: str(window.directory.relative_to(fixture.out)) for window in fixture.windows
        }
        fixture.results["cleanup_errors"] = cleanup
        fixture.results["passed"] = primary is None and not cleanup
        fixture.checkpoint()
        if primary is None:
            assert not cleanup, cleanup


if __name__ == "__main__":
    main()
