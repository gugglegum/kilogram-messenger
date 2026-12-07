"""Exercise forwarding through real desktop widgets in disposable offscreen profiles."""

import argparse
import hashlib
import json
from pathlib import Path
import runpy


HERE = Path(__file__).resolve().parent
REPLIES = runpy.run_path(str(HERE / "test-peer-chat-message-replies.py"))
SEARCH, WORKSPACE, ROOMS, SCOPED, FILES, ROOM_FILES = (
    REPLIES[name] for name in ("SEARCH", "WORKSPACE", "ROOMS", "SCOPED", "FILES", "ROOM_FILES")
)
RECOVERY = REPLIES["RECOVERY"]


def forward_state(window, state):
    try:
        seen = window.wait(lambda view: (view["forward"]["status"] or {}).get("state") == state
                           and not view["forward"]["pending"], 75)
    except TimeoutError as error:
        observed = window.frame["view"]["forward"]
        actual = (observed["status"] or {}).get("state")
        raise RuntimeError(f"{window.name} forwarding state {actual!r}, expected {state!r}; "
                           f"pending {observed['pending']}, problem {observed['problem']}") from error
    return seen["forward"]["status"]


def choose(window, event, recipient, *, excluded=None, prepared_state="prepared"):
    menu = "revision-actions:" + event
    REPLIES["reveal"](window, menu)
    window.click(menu)
    window.click("forward-select:" + event)
    forward_state(window, "empty")
    if excluded:
        assert window.widget("forward-choice:" + excluded) is None
    tag = "forward-choice:" + recipient
    window.ready_widget(tag)
    window.click(tag)
    return forward_state(window, prepared_state)


def submit(window, prepared):
    preview = WORKSPACE["snap"](window, ["forward-send", "forward-preview"])
    window.click("forward-send")
    accepted = forward_state(window, "accepted")
    assert accepted["request"] == prepared["request"]
    window.click("forward-dismiss")
    return accepted, preview


def room_file(window, room, filename, request, status):
    def row(view):
        page = ROOMS.page(view, room)
        if page:
            return next((item for item in page["rows"] if item.get("request") == request
                         and (item.get("file") or {}).get("name") == filename
                         and item["file"]["status"] == status), None)
    return row(window.wait(row, 120))


def room_text(window, room, body, request):
    def row(view):
        page = ROOMS.page(view, room)
        if page:
            return next((item for item in page["rows"] if item.get("request") == request
                         and item.get("text") == body and not item.get("reply")
                         and not item.get("file")), None)
    return row(window.wait(row, 90))


def direct_file(window, filename, request):
    def row(view):
        return next((item for item in view["history"] if item["request_id"] == request
                     and (item.get("attachment") or {}).get("name") == filename), None)
    return row(window.wait(row, 120))


def save_direct(window, file, source, name, replace=False):
    event = file["event_id"]
    download = "file-download:" + event
    REPLIES["reveal"](window, download)
    window.click(download)
    FILES.wait_save(window, file)
    destination = FILES.fixture(window, name)
    if replace:
        destination.write_bytes(b"previous destination")
    FILES.export(window, file, name)
    if replace:
        window.wait(lambda view: view["file_action"] == "conflict", 35)
        assert destination.read_bytes() == b"previous destination"
        window.click("file-replace")
    window.wait(lambda view: view["file_action"] == "saved", 90)
    return FILES.same_file(source, destination)


def save_room(window, room, file, source, name):
    ROOM_FILES.download(window, file)
    ready = ROOM_FILES.matching(window, room, file, "verified", 120)
    destination = ROOM_FILES.save(window, room, ready, name)
    view = ROOM_FILES.saved(window, room, destination.name)
    export = next(row for row in ROOMS.group(view, room)["exports"]
                  if row["result"] == "Saved" and row["destination"].endswith(name))
    window.click("group-resolve-export:" + export["id"])
    return FILES.same_file(source, destination)


def cleanup_exercise(fixture):
    a, b = (fixture.start(name) for name in ("A-first", "B-first"))
    SCOPED["fresh_pair"](a, b, "B", "A")
    context = a.select("B")["selected"]
    b.select("A")
    source = fixture.file(a, "пересылка-очистка.bin", 153)
    first = FILES.receive(a, b, FILES.sent_file(a, source), [], download=False)
    event = first["event_id"]
    destination = "Контекстная · B · переписка 1"
    a.wait(lambda view: any(copy["event"] == event and copy["state"] == "delivered"
                             for copy in view["files"]), 60)

    # Keep the existing single IO worker in a controlled ordinary export. The
    # forward import can reserve, but its completion cannot race ahead of Cancel.
    REPLIES["reveal"](a, "file-save:" + event)
    RECOVERY["control"](a, "hold-export-before-publish")
    try:
        FILES.export(a, first, "original-during-cancel.bin")
        held = RECOVERY["hit"](a, "hold-export-before-publish")
        queued = choose(a, event, destination, prepared_state="preparing")
        a.click("forward-cancel")
        retiring = forward_state(a, "retiring")
        assert retiring["revision"] > queued["revision"] and not retiring["cleanup_failed"]
    finally:
        RECOVERY["control"](a)
    completed = forward_state(a, "empty")
    a.click("forward-back")
    a.wait(lambda view: view["file_action_id"] == held["id"] and view["file_action"] == "saved", 90)
    export = FILES.same_file(source, FILES.fixture(a, "original-during-cancel.bin"))
    assert all(row["request_id"] != queued["request"] for row in b.inspect()["history"])
    fixture.results["cancel_during_io"] = dict(queued=queued, retiring=retiring, completed=completed,
                                               other_operation=held["id"], original_export=export)
    fixture.checkpoint()

    store = a.home / "attachments-v1"
    before = {item for item in store.iterdir() if item.is_dir()}
    prepared = choose(a, event, destination)
    reserved, = {item for item in store.iterdir() if item.is_dir()} - before
    assert len(reserved.name) == 64 and all(char in "0123456789abcdef" for char in reserved.name)
    assert reserved.parent == store and (reserved / "manifest").is_file()
    marker = reserved / "qualification-keeps-this.txt"
    with marker.open("xb") as stream:
        stream.write(b"owned disposable probe")
    a.click("forward-cancel")
    blocked = a.wait(lambda view: (status := view["forward"]["status"])
                     and status["state"] == "retiring" and status["cleanup_failed"]
                     and not view["forward"]["pending"], 45)["forward"]["status"]
    assert blocked["revision"] > prepared["revision"] and marker.read_bytes() == b"owned disposable probe"
    a.close()
    a = fixture.start("A-reopen")
    assert a.select("B")["selected"] == context
    a.click("forward-resume")
    assert forward_state(a, "retiring") == blocked
    failure_preview = WORKSPACE["snap"](a, ["forward-retry-cleanup"])
    assert marker.read_bytes() == b"owned disposable probe"
    marker.unlink()
    a.click("forward-retry-cleanup")
    dismissed = forward_state(a, "empty")
    a.click("forward-back")
    assert dismissed["revision"] > blocked["revision"] and not reserved.exists()
    assert {item for item in store.iterdir() if item.is_dir()} == before
    assert all(row["request_id"] != prepared["request"] for row in b.inspect()["history"])
    fixture.results["cleanup_failure"] = dict(prepared=prepared, blocked=blocked, dismissed=dismissed,
                                              reservation=reserved.name, retained_marker=True,
                                              previous_objects_preserved=True, review=failure_preview)
    fixture.checkpoint()


def exercise(fixture):
    a, b, c = (fixture.start(name) for name in ("A-first", "B-first", "C-first"))
    SCOPED["fresh_pair"](a, b, "B", "A")
    SCOPED["fresh_pair"](b, c, "C", "B")
    a.select("B")
    source_context = b.select("A")["selected"]
    c.select("B")
    text = "Точное сообщение из другой переписки"
    original = WORKSPACE["original_pair"](a, b, text)
    draft = "Черновик остаётся в исходной переписке"
    b.text("composer", draft)
    before = REPLIES["saved"](b, source_context, draft, None)
    result_page = REPLIES["open_search_row"](b, original["event_id"], text)
    prepared = choose(b, original["event_id"], "Контекстная · C · переписка 1")
    cancelled = WORKSPACE["snap"](b, ["forward-cancel", "forward-preview"])
    b.click("forward-cancel")
    forward_state(b, "empty")
    b.click("forward-back")
    assert SEARCH["wait_page"](b, "complete") == result_page
    assert REPLIES["saved"](b, source_context, draft, None) == before
    prepared = choose(b, original["event_id"], "Контекстная · C · переписка 1")
    c.close()
    b.close()
    b = fixture.start("B-reopen")
    assert b.select("A")["selected"] == source_context
    b.click("forward-resume")
    restored = forward_state(b, "prepared")
    assert restored == prepared
    accepted, review = submit(b, restored)
    assert not accepted["delivered"]
    c = fixture.start("C-reopen")
    c.select("B")
    received = SCOPED["text_row"](c, text)
    assert received["incoming"] and not received["reply"] and received["request_id"] == accepted["request"]
    assert received["event_id"] != original["event_id"]
    assert REPLIES["saved"](b, source_context, draft, None) == before
    fixture.results["text"] = dict(original=original, received=received, prepared=prepared, accepted=accepted,
                                  draft=before, cancel_capture=cancelled, restored_capture=review,
                                  recipient_closed_before_send=True)
    fixture.checkpoint()

    a.select("B")
    reply_text = "Только внешний текст ответа"
    REPLIES["choose"](a, original["event_id"])
    a_context = a.inspect()["selected"]
    a.text("composer", reply_text)
    REPLIES["saved"](a, a_context, reply_text, original["event_id"])
    a.click("send")
    reply = SCOPED["text_row"](b, reply_text)
    assert reply["reply"]
    accepted, review = submit(b, choose(b, reply["event_id"], "Контекстная · C · переписка 1"))
    copied = SCOPED["text_row"](c, reply_text)
    assert not copied["reply"] and copied["request_id"] == accepted["request"]
    assert copied["event_id"] != reply["event_id"]
    fixture.results["reply"] = dict(source=reply, received=copied, review=review)
    fixture.checkpoint()

    previous_text = "Исходная версия, которую выбирает пользователь"
    previous = WORKSPACE["original_pair"](a, b, previous_text)
    revised_text = "Новая версия того же сообщения"
    revisions = WORKSPACE["REVISIONS"]
    event = previous["event_id"]
    REPLIES["reveal"](a, "revision-actions:" + event)
    a.click("revision-actions:" + event)
    revisions.edit(a, event, revised_text)
    revisions.reconcile(a, event)
    revisions.close_editor(a, event)
    changed = SCOPED["direct_revision"](b, event, revised_text)
    stale = choose(b, event, "Контекстная · C · переписка 1")
    revisions.edit(a, event, revised_text)
    resolved = revisions.reconcile(a, event)
    revised_id = bytes(resolved["pending"]["state"]["Event"]).hex()
    revisions.close_editor(a, event)
    assert revised_id != changed["version"]["event"]
    b.wait(lambda view: any(row["event_id"] == event and row.get("version")
                            and row["version"]["event"] == revised_id
                            and row["version"]["text"] == revised_text
                            for row in view["history"]), 40)
    b.click("forward-send")
    refused = b.wait(lambda view: not view["forward"]["pending"]
                     and "версия изменилась" in (view["forward"]["problem"] or ""), 60)
    assert refused["forward"]["status"] == stale
    assert all(row["request_id"] != stale["request"] for row in c.inspect()["history"])
    b.click("forward-cancel")
    forward_state(b, "empty")
    b.click("forward-back")
    retracted = revisions.retract(a, event)
    retraction = bytes(retracted["pending"]["state"]["Event"]).hex()
    revisions.close_editor(a, event)
    b.wait(lambda view: any(row["event_id"] == event and row.get("version")
                            and row["version"]["event"] == retraction
                            and row["version"]["retracted"] for row in view["history"]), 40)
    REPLIES["reveal"](b, "revision-actions:" + event)
    b.click("revision-actions:" + event)
    b.click("revision-history:" + event)
    b.click("forward-version:" + event)
    forward_state(b, "empty")
    b.click("forward-choice:Контекстная · C · переписка 1")
    versioned = forward_state(b, "prepared")
    accepted, review = submit(b, versioned)
    copied = SCOPED["text_row"](c, previous_text)
    assert copied["request_id"] == accepted["request"] and copied["event_id"] != event
    b.click("revision-history-close")
    fixture.results["retained_version"] = dict(selected=previous, prior_visible=changed,
                                                same_body_edit=revised_id, retraction=retraction,
                                                stale=refused["forward"], received=copied, review=review)
    fixture.checkpoint()

    group = WORKSPACE["create_room"](a, b, "Получатели файла", channel=False, contact_label="B")
    channel = WORKSPACE["create_room"](a, b, "Канал для файла", channel=True, contact_label="B")
    a.select("B")
    b.select("A")
    source = fixture.file(a, "пересылаемый-файл.bin", 137)
    first = FILES.receive(a, b, FILES.sent_file(a, source), [], download=False)
    ordinary_before = sorted((copy["object"], copy["event"], copy["attachment"]) for copy in a.inspect()["files"])
    cancelled_file = choose(a, first["event_id"], "Контекстная · B · переписка 1")
    assert sorted((copy["object"], copy["event"], copy["attachment"]) for copy in a.inspect()["files"]) == ordinary_before
    a.click("forward-cancel")
    forward_state(a, "empty")
    a.click("forward-back")
    assert all(row["request_id"] != cancelled_file["request"] for row in b.inspect()["history"])
    fixture.results["cancelled_file"] = cancelled_file

    received_copies = []
    accepted, review = submit(a, choose(a, first["event_id"], "Контекстная · B · переписка 1"))
    direct = direct_file(b, source.name, accepted["request"])
    assert direct["event_id"] != first["event_id"] and direct["attachment"]["id"] != first["attachment"]["id"]
    saved = save_direct(b, direct, source, "direct-direct.bin", replace=True)
    received_copies.append(dict(flow="Direct→Direct", source=first, received=direct, review=review, saved=saved))
    fixture.results["files"] = received_copies
    fixture.checkpoint()

    accepted, review = submit(a, choose(a, first["event_id"], "Группа · Получатели файла"))
    for window in (a, b):
        ROOMS.open_group(window, group)
    group_own = room_file(a, group, source.name, accepted["request"], "local")
    group_remote = room_file(b, group, source.name, accepted["request"], "available")
    assert (group_own["id"], group_own["request"]) == (group_remote["id"], group_remote["request"])
    saved = save_room(b, group, group_remote, source, "direct-room.bin")
    received_copies.append(dict(flow="Direct→Room", source=first, sent=group_own, received=group_remote, review=review, saved=saved))
    fixture.checkpoint()

    accepted, review = submit(a, choose(a, group_own["id"], "Канал · Канал для файла"))
    for window in (a, b):
        ROOMS.open_group(window, channel)
    ch_own = room_file(a, channel, source.name, accepted["request"], "local")
    ch_remote = room_file(b, channel, source.name, accepted["request"], "available")
    assert ch_own["id"] != group_own["id"] and ch_own["file"]["object"] != group_own["file"]["object"]
    saved = save_room(b, channel, ch_remote, source, "room-room.bin")
    received_copies.append(dict(flow="Room→Room", source=group_own, sent=ch_own, received=ch_remote, review=review, saved=saved))
    fixture.checkpoint()

    prepared = choose(b, ch_remote["id"], "Контекстная · C · переписка 1",
                      excluded="Канал · Канал для файла")
    accepted, review = submit(b, prepared)
    copied = direct_file(c, source.name, accepted["request"])
    assert copied["event_id"] != ch_remote["id"] and copied["attachment"]["id"] != direct["attachment"]["id"]
    saved = save_direct(c, copied, source, "room-direct.bin")
    received_copies.append(dict(flow="Room→Direct", source=ch_remote, received=copied, review=review, saved=saved))
    assert len({(entry["saved"]["sha256"], entry["saved"]["bytes"]) for entry in received_copies}) == 1
    fixture.checkpoint()

    a.select("B")
    b.select("A")
    text = "Точное содержание нового сообщения в комнате"
    ordinary = WORKSPACE["original_pair"](a, b, text)
    accepted, group_preview = submit(a, choose(a, ordinary["event_id"], "Группа · Получатели файла"))
    for window in (a, b):
        ROOMS.open_group(window, group)
    group_row = room_text(a, group, text, accepted["request"])
    assert group_row["id"] != ordinary["event_id"]
    assert ROOMS.expect_group(b, group, group_row)["origin"] == "incoming"

    accepted, channel_preview = submit(a, choose(a, group_row["id"], "Канал · Канал для файла"))
    for window in (a, b):
        ROOMS.open_group(window, channel)
    publication = room_text(a, channel, text, accepted["request"])
    subscriber = ROOMS.expect_group(b, channel, publication)
    assert subscriber["id"] != group_row["id"] and subscriber["origin"] == "incoming"

    channel_results = REPLIES["open_search_row"](b, subscriber["id"], text)
    prepared = choose(b, subscriber["id"], "Контекстная · C · переписка 1",
                      excluded="Канал · Канал для файла")
    accepted, subscriber_preview = submit(b, prepared)
    copy = SCOPED["text_row"](c, text)
    assert copy["event_id"] != subscriber["id"]
    assert copy["incoming"] and not copy["reply"] and copy["request_id"] == accepted["request"]
    b.click("search-back")
    assert SEARCH["wait_page"](b, "complete") == channel_results
    fixture.results["room_text"] = dict(source=ordinary, group=group_row, channel=subscriber, copied=copy,
                                       group_preview=group_preview, channel_preview=channel_preview,
                                       subscriber_preview=subscriber_preview)
    fixture.checkpoint()


def migrate(fixture, previous):
    def open_window(executable, name, directory=None, boundary=None):
        controls = {"KILOGRAM_TEST_FORWARDING_INIT_STOP": boundary} if boundary else None
        window = ROOMS.DESKTOP.Window(executable, fixture.out, name, fixture.deadline,
                                     directory=directory, extra_env=controls, background=True)
        fixture.windows.append(window)
        return window

    a, b = (open_window(previous, name) for name in ("PA-v12", "PB-v12"))
    for window in (a, b):
        window.create()
        assert json.loads((window.home / "setup.json").read_bytes())["version"] == 12
    ROOMS.DESKTOP.pair(a, b, "B", right_label="A")
    a.select("B")
    context = b.select("A")["selected"]
    original = WORKSPACE["original_pair"](a, b, "Исходная история профиля версии 12")
    draft = "Черновик прежнего профиля"
    b.text("composer", draft)
    before = REPLIES["saved"](b, context, draft, None)
    b.close()
    checkpoints = []
    for boundary in ("profile-written", "vault-written"):
        stopped = open_window(fixture.options.exe, "PB-" + boundary, b.directory, boundary)
        failure = stopped.wait(lambda view: view["lifecycle"] == "Failed", 75)
        assert "Controlled forwarding initialization interruption: " + boundary in failure["problem"]
        stopped.close(expected_failure=True, expected_owner_started=True)
        raw = (b.home / "setup.json").read_bytes()
        header = json.loads(raw)
        assert header["version"] == 13 and not header["forwarding"]["ready"] and header["reactions"]["ready"]
        reason = SCOPED["predecessor_refusal"](previous, fixture.out, fixture.deadline, b.directory,
                                              fixture.windows, "PB-predecessor-" + boundary)
        checkpoints.append(dict(boundary=boundary, pending_sha=hashlib.sha256(raw).hexdigest(),
                                refusal=reason, closure=stopped.closure))
        fixture.results["checkpoints"] = checkpoints
        fixture.checkpoint()
    assert checkpoints[0]["pending_sha"] == checkpoints[1]["pending_sha"]
    current = open_window(fixture.options.exe, "PB-current", b.directory)
    current.create()
    assert current.select("A")["selected"] == context
    profile = json.loads((current.home / "setup.json").read_bytes())
    assert profile["forwarding"]["ready"] and profile["forwarding"]["token"] == header["forwarding"]["token"]
    assert REPLIES["saved"](current, context, draft, None) == before
    # Forward a retained v12 original to an ordinary old peer on the existing wire.
    accepted, review = submit(current, choose(current, original["event_id"], "Личная · A · переписка 1"))
    def forwarded(view):
        return next((row for row in view["history"] if row["request_id"] == accepted["request"]), None)
    copy = forwarded(a.wait(forwarded, 90))
    assert copy["incoming"] and not copy["reply"] and copy["event_id"] != original["event_id"]
    assert copy["text"] == original["text"]
    fixture.results["migration"] = dict(original=original, copy=copy, draft=before, review=review)
    fixture.checkpoint()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--exe", type=Path, required=True)
    parser.add_argument("--evidence", type=Path, required=True)
    parser.add_argument("--seconds", type=int, required=True)
    parser.add_argument("--background", action="store_true", required=True)
    mode = parser.add_mutually_exclusive_group()
    mode.add_argument("--previous", type=Path)
    mode.add_argument("--cleanup", action="store_true")
    fixture = SEARCH["Fixture"](parser.parse_args())
    fixture.report = "message-forwarding-result.json"
    primary = None
    try:
        if fixture.options.previous:
            migrate(fixture, fixture.options.previous)
        elif fixture.options.cleanup:
            cleanup_exercise(fixture)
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
