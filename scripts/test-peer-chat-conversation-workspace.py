"""Exercise the daily conversation workspace on disposable offscreen accounts."""

import argparse
from pathlib import Path
import runpy
import time


HERE = Path(__file__).resolve().parent
RECOVERY = runpy.run_path(str(HERE / "test-peer-chat-file-recovery.py"))
FILES, ROOMS, SCOPED = (RECOVERY[name] for name in ("FILES", "ROOMS", "SCOPED"))
ROOM_FILES = RECOVERY["ROOM_FILES"]
REVISIONS = SCOPED["load_driver"]("revisions")


def saved_direct(view, context, text):
    return next((draft for draft in view["drafts"] if draft["context"] == context
                 and draft["saved"] and draft["text"] == text), None)


def snap(window, tags):
    # Read the settled pixels after egui's menu/window appearance transition.
    time.sleep(.25)
    window.inspect()
    widgets = {tag: window.widget(tag) for tag in tags}
    assert all(w and w["eligible_center"] for w in widgets.values()), widgets
    render = window.screenshot()
    assert render["file"] and (window.directory / render["file"]).is_file(), render
    return dict(window=window.name, render=render, widgets=widgets)


def original_pair(sender, receiver, text):
    _started, admitted = sender.send(text, settle_draft=True)
    original = SCOPED["sent_original"](sender, admitted)
    incoming = SCOPED["text_row"](receiver, text)
    assert not original["incoming"] and incoming["incoming"]
    keys = ("event_id", "request_id", "text")
    assert all(original[key] == incoming[key] for key in keys)
    return {key: original[key] for key in keys}


def historical_group_origin(fixture, creator, member, group):
    ROOMS.open_group(member, group)
    old_member = next(row for row in ROOMS.group(member.inspect(), group)["members"] if row["local"])
    _, text = ROOMS.group_send(member, group, "Моё сообщение до повторного вступления.")
    remote_text = ROOMS.expect_group(creator, group, text)
    source = fixture.file(member, "до-повторного-вступления.bin", 23)
    attached = ROOM_FILES.send(member, group, ROOM_FILES.ready(member, group, source))
    remote_file = ROOM_FILES.matching(creator, group, attached)
    assert text["author"] == attached["author"] == old_member["peer"]["device"]
    assert text["origin"] == attached["origin"] == "own"
    assert remote_text["origin"] == remote_file["origin"] == "incoming"

    ROOMS.remove_member(creator, group, old_member["peer"]["account"])
    removed = ROOMS.wait_group(member, group, "Removed")
    retained = ROOMS.group(creator.inspect(), group)
    assert retained["id"] == removed["id"] == group
    SCOPED["join_scoped_room"](creator, member, "Борис", retained)
    rejoined = ROOMS.wait_group(member, group, count=2)
    current_member = next(row for row in rejoined["members"] if row["local"])
    assert current_member["id"] != old_member["id"]
    assert current_member["peer"]["device"] != old_member["peer"]["device"]
    assert all(row["peer"]["device"] != text["author"] for row in rejoined["members"])
    _, new_text = ROOMS.group_send(creator, group, "Входящее после повторного вступления.")
    ROOMS.expect_group(member, group, new_text)
    source = fixture.file(creator, "после-повторного-вступления.bin", 29)
    new_file = ROOM_FILES.send(creator, group, ROOM_FILES.ready(creator, group, source))
    ROOM_FILES.matching(member, group, new_file)

    expected = [(text, "own", "group-row:"), (attached, "own", "group-file:"),
                (new_text, "incoming", "group-row:"), (new_file, "incoming", "group-file:")]

    def rows(window):
        def exact(view):
            page = ROOMS.page(view, group)
            return page and all(any(r["id"] == sent["id"] for r in page["rows"]) for sent, _, _ in expected)
        page = ROOMS.page(window.wait(exact, 50), group)
        selected = {}
        for sent, origin, _ in expected:
            match = [row for row in page["rows"] if row["id"] == sent["id"]]
            assert len(match) == 1, match
            row = match[0]
            assert all(row[key] == sent[key] for key in ("id", "author", "request", "head", "text"))
            assert row["edit"] is None and row["origin"] == origin, row
            selected[row["id"]] = row
        return selected

    before = rows(member)
    member.close()
    reopened = fixture.start("B-reopen")
    ROOMS.open_group(reopened, group)
    after = rows(reopened)
    assert next(row for row in ROOMS.group(reopened.inspect(), group)["members"] if row["local"]) == current_member
    tags = [prefix + sent["id"] for sent, _, prefix in expected]
    screenshot = snap(reopened, tags)
    fixture.results["screens"]["historical-group"] = screenshot
    render = screenshot["render"]
    ppm = reopened.directory / render["file"]
    magic, dimensions, maximum, pixels = ppm.read_bytes().split(b"\n", 3)
    width, height = render["size"]
    assert magic == b"P6" and dimensions == f"{width} {height}".encode() and maximum == b"255"
    assert len(pixels) == width * height * 3
    witnesses = {}
    for (sent, origin, _), tag in zip(expected, tags):
        left, top, _, bottom = screenshot["widgets"][tag]["rect"]
        x, y = round(left) - 5, round((top + bottom) / 2)
        offset = (y * width + x) * 3
        pixel = tuple(pixels[offset:offset + 3])
        colors = ((222, 243, 230), (35, 67, 55)) if origin == "own" else ((235, 239, 246), (43, 48, 57))
        assert 0 <= x < width and 0 <= y < height and pixel in colors, (tag, x, y, pixel)
        witnesses[sent["id"]] = dict(origin=origin, x=x, y=y, rgb=pixel, widget=tag)
    assert min(item["x"] for item in witnesses.values() if item["origin"] == "own") > max(
        item["x"] for item in witnesses.values() if item["origin"] == "incoming") + 50

    # A prior leaf has no current editor or version projection. The original
    # remains visible and explicitly marked as the local user's message.
    assert after[text["id"]]["version"] is None
    reopened.inspect()
    menu = "revision-actions:" + text["id"]
    reopened.click(menu)
    assert reopened.widget("revision-edit:" + text["id"]) is None
    assert reopened.widget("forward-select:" + text["id"]) is not None
    reopened.click(menu)
    fixture.results["historical_group"] = dict(room=group, previous_member=old_member,
        current_member=current_member, removed_head=removed["head"], active_head=rejoined["head"],
        author_before_rejoin=[text, attached], recipient_before_rejoin=[remote_text, remote_file],
        before_reopen=before, after_reopen=after, prior_text_actions_absent=True, gpu=witnesses)


def exercise(fixture):
    results = fixture.results
    screens = results["screens"] = {}
    a, b = (fixture.start(name) for name in ("A-first", "B-first"))
    SCOPED["fresh_pair"](a, b, "Борис", "Анна")
    group = create_room(a, b, "Команда", False)
    channel = create_room(a, b, "Объявления", True)
    for kind, room, body in (("group", group, "Команда: встречаемся во вторник."),
                             ("channel", channel, "Объявление: расписание обновлено.")):
        for window in (a, b):
            ROOMS.open_group(window, room)
        _, sent = ROOMS.group_send(a, room, body)
        received = ROOMS.expect_group(b, room, sent)
        results["rooms"][kind] = dict(room=room, outgoing=sent, incoming=received)
        visible = ["group-open:" + room, "conversation-details"]
        screens[kind + "-publisher"] = snap(a, visible + ["group-editor", "group-send"])
        b.inspect()
        if kind == "channel":
            assert all(not b.widget(tag) for tag in ("group-editor", "group-send", "group-attachment"))
        screens[kind] = snap(b, visible)
        fixture.checkpoint()

    # Leave the reader on the group during delivery to the current Direct context.
    ROOMS.open_group(b, group)
    context_a = a.select("Борис")["selected"]
    background_body = "Личное сообщение пришло, пока открыта команда."
    mark = b.mark()
    _, admitted = a.send(background_body, settle_draft=True)
    original = SCOPED["sent_original"](a, admitted)
    _, observed = b.until(lambda event: event.get("kind") == "history-applied" and event["background"]
                          and any(row["event_id"] == original["event_id"] for row in event["items"]), 45, mark)
    assert b.inspect()["group_selection"] == group
    context_b = b.select("Анна")["selected"]
    incoming = SCOPED["text_row"](b, background_body)
    assert incoming["incoming"] and incoming["event_id"] == original["event_id"]
    assert incoming["request_id"] == original["request_id"] and observed["context"] == context_b
    results["background"] = dict(room=group, original=original, incoming=incoming, applied=observed)
    reply = original_pair(b, a, "Входящее и исходящее различимы в одной истории.")
    screens["direct"] = snap(a, ["composer", "conversation-details"])
    a.click("conversation-details")
    screens["details"] = snap(a, ["conversation-details-close"])
    a.click("conversation-details-close")
    event = original["event_id"]
    a.click("revision-actions:" + event)
    screens["message-menu"] = snap(a, ["revision-edit:" + event, "revision-history:" + event])
    edited = "Уточнение к личному сообщению."
    revision = REVISIONS.edit(a, event, edited)
    reconciled = REVISIONS.reconcile(a, event)["pending"]
    revision_event = bytes(reconciled["state"]["Event"]).hex()
    assert reconciled["request"] == revision["request"] and revision_event != event
    b.wait(lambda v: (row := REVISIONS.row(v, event)) and row["version"]
           and row["version"]["event"] == revision_event and row["version"]["text"] == edited, 45)
    b.click("revision-actions:" + event)
    b.ready_widget("revision-history:" + event)
    assert not b.widget("revision-edit:" + event) and not b.widget("revision-retract:" + event)
    b.click("revision-history:" + event)
    b.click("revision-history-close")
    assert REVISIONS.row(b.inspect(), reply["event_id"])["text"] == reply["text"]
    results["revision"] = dict(target=event, request=revision["request"], event=revision_event,
                               receiver=REVISIONS.row(b.inspect(), event), untouched=reply)
    a.click("revision-close")

    source = fixture.file(a, "workspace-source.bin", 19)
    prepared = FILES.sent_file(a, source)
    file_row = FILES.receive(a, b, prepared, [], download=True)
    first = FILES.fixture(b, "workspace-copy.bin")
    FILES.wait_save(b, file_row)
    FILES.export(b, file_row, first.name)
    b.wait(lambda v: v.get("file_action") == "saved", 60)
    first_export = FILES.same_file(source, first)
    old = b"Existing local destination before explicit confirmation."
    first.write_bytes(old)
    FILES.wait_save(b, file_row)
    FILES.export(b, file_row, first.name)
    b.wait(lambda v: v.get("file_action") == "conflict", 45)
    assert first.read_bytes() == old
    screens["replace"] = snap(b, ["file-replace"])
    b.click("file-replace")
    b.wait(lambda v: v.get("file_action") == "saved", 60)
    results["file"] = dict(prepared=prepared, original=RECOVERY["original"](file_row),
                           create=first_export, prior=RECOVERY["body_hash"](old),
                           replace=FILES.same_file(source, first))
    assert results["file"]["create"] == results["file"]["replace"]

    long_body = ("Длинная строка переносится и не сдвигает редактор. " * 11).strip()
    results["long_original"] = original_pair(b, a, long_body)
    narrow = a.command("narrow-workspace")
    a.until(lambda event: event.get("kind") == "frame" and event["seq"] == narrow)
    direct_text = "Отдельный сохранённый личный черновик"
    a.text("composer", direct_text)
    direct = saved_direct(a.wait(lambda v: saved_direct(v, context_a, direct_text), 30), context_a, direct_text)
    screens["narrow"] = snap(a, ["composer", "send", "file-attach", "conversation-details"])
    assert screens["narrow"]["render"]["size"] == [680, 520], screens["narrow"]
    widget = screens["narrow"]["widgets"]["composer"]
    assert widget["rect"][1] >= 340, widget
    ROOMS.open_group(a, group)
    room_text = "Отдельный сохранённый черновик команды"
    ROOMS.replace_group_text(a, room_text)
    room_draft = ROOMS.draft(a.wait(lambda v: ROOMS.draft(v, group, room_text), 30), group, room_text)
    a.select("Борис")
    a.wait(lambda v: saved_direct(v, context_a, direct_text) == direct, 30)
    ROOMS.open_group(a, channel)
    a.close()
    reopened = fixture.start("A-reopen")
    assert reopened.select("Борис")["selected"] == context_a
    observed_direct = saved_direct(reopened.wait(lambda v: saved_direct(v, context_a, direct_text), 30), context_a, direct_text)
    ROOMS.open_group(reopened, group)
    observed_room = ROOMS.draft(reopened.wait(lambda v: ROOMS.draft(v, group, room_text), 30), group, room_text)
    assert observed_direct == direct and observed_room == room_draft
    results["drafts"] = dict(direct=direct, group=room_draft, reopened_direct=observed_direct, reopened_group=observed_room)
    fixture.checkpoint()
    historical_group_origin(fixture, reopened, b, group)


def create_room(author, reader, title, channel, contact_label="Борис"):
    author.click("scoped-channel-new" if channel else "scoped-group-new")
    author.text("group-title", title)
    author.click("group-create")
    def card(view):
        return next((row for row in (view.get("groups") or {}).get("groups", []) if row["title"] == title), None)
    created = card(author.wait(card, 30))
    SCOPED["join_scoped_room"](author, reader, contact_label, created)
    return created["id"]


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--exe", type=Path, required=True)
    parser.add_argument("--evidence", type=Path, required=True)
    parser.add_argument("--seconds", type=int, required=True)
    parser.add_argument("--background", action="store_true", required=True)
    fixture = RECOVERY["Fixture"](parser.parse_args())
    fixture.report = "conversation-workspace-result.json"
    primary = None
    try:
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
                    cleanup.append([window.name, repr(error)])
        fixture.results["closures"] = {w.name: w.closure for w in fixture.windows}
        fixture.results["cleanup_errors"] = cleanup
        fixture.results["passed"] = primary is None and not cleanup
        fixture.checkpoint()
        if primary is None:
            assert not cleanup, cleanup


if __name__ == "__main__":
    main()
