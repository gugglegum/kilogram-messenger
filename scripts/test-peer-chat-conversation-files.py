"""Disposable browser gestures on the real background desktop and shared Owner."""

import argparse
from pathlib import Path
import runpy
import shutil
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


def acknowledged(window, room, event):
    def exact(view):
        page = ROOMS.page(view, room)
        return next((row for row in page["rows"] if row["id"] == event and row["delivery"]
                     and all(item["state"] == "Stored" and item["wire"] is None
                             for item in row["delivery"])), None) if page else None

    return exact(window.wait(exact, 60))


def group_file_original(window, original, direction, missing=False):
    found = browse(window, original["id"])
    exact = found["card"]["original"]
    assert (exact["event"], exact["attachment"], exact["direction"]) == (
        original["id"], original["file"]["attachment"], direction)
    if missing:
        assert found["card"]["copy"] == {"Missing": {"downloadable": False}}
        assert window.widget("conversation-files-download") is None
    return found


def leave_file_surface(window):
    window.click("conversation-files-back")
    window.wait(lambda view: view["conversation_files"]["card"] is None, 15)
    window.click("conversation-files-back")
    window.wait(lambda view: not view["conversation_files"]["open"], 15)


def close_rejoin_export(window):
    window.click("conversation-files-close-export")
    window.wait(lambda view: (card := view["conversation_files"]["card"]) and card["export"] is None
                and not view["conversation_files"]["pending"], 20)


def current_carriers(a, b, pairs):
    for window, expected in zip((a, b), pairs):
        card = SCOPED["active_scope"](window, expected["label"], expected["relationship"])
        assert [lane["context"] for lane in card["contexts"]] == [
            lane["context"] for lane in expected["contexts"]]
        primary = card["contexts"][0]
        assert primary["scoped"] and primary["installed"] and primary["queue_ready"]
        assert primary["connected"] and primary["permission_current"]


def historical(fixture):
    capacity = {"before_profiles": shutil.disk_usage(fixture.out).free}
    fixture.results["workspace_free"] = capacity
    a, b = fixture.start("A-first"), fixture.start("B-first")
    pair = SCOPED["fresh_pair"](a, b, "Борис", "Анна")
    pairs = pair["current"]
    role = pair["received"]["role"]
    assert role in (0, 1)
    # Use the actually negotiated roles. The future removed actor is the only
    # side that can initiate an exchange on this authenticated Direct carrier.
    if role == 0:
        a, b = b, a
        pairs = pairs[::-1]
    reader_prefix = b.name.split("-")[0]
    fixture.results["roles"] = dict(creator=a.name, removed=b.name, initiator=b.name,
                                    original=pair["received"]["event_id"], original_author_role=role)
    b_context = b.inspect()["selected"]
    direct_body = "Отдельный сохранённый личный черновик Бориса"
    b.text("composer", direct_body)
    saved_direct = SEARCH["WORKSPACE"]["saved_direct"]
    direct = saved_direct(b.wait(lambda view: saved_direct(view, b_context, direct_body), 35),
                          b_context, direct_body)
    room = IMAGE["WORKSPACE"]["create_room"](a, b, "Архив после повторного вступления", False,
                                             contact_label=pairs[0]["label"])
    for window in (a, b):
        ROOMS.open_group(window, room)
    old_member = next(member for member in ROOMS.group(b.inspect(), room)["members"] if member["local"])
    own_source = fixture.file(b, "прежний-свой.bin", 16)
    own = ROOM_FILES.send(b, room, ROOM_FILES.ready(b, room, own_source))
    ROOM_FILES.matching(a, room, own)
    incoming = ROOM_FILES.send(a, room, ROOM_FILES.ready(a, room, fixture.file(a, "прежняя-аудитория.bin", 29)))
    ROOM_FILES.matching(b, room, incoming, "available")
    old_receipts = [acknowledged(a, room, incoming["id"]), acknowledged(b, room, own["id"])]
    draft_text = "Сохранённый групповой черновик для нового состава"
    ROOMS.replace_group_text(b, draft_text)
    draft = ROOMS.draft(b.wait(lambda view: ROOMS.draft(view, room, draft_text), 30), room, draft_text)

    unread = SEARCH["UNREAD"]
    b.click("reading-open")
    b.wait(lambda view: unread["shown"](view, incoming["id"]), 35)
    unread["modeled_observation"](b, True)
    reading = b.wait(lambda view: (selected := view["reading"]["selected"]) and selected["anchor"], 20)["reading"]["selected"]
    unread["modeled_observation"](b, False)

    ROOMS.remove_member(a, room, old_member["peer"]["account"])
    removed = ROOMS.wait_group(b, room, "Removed")
    assert removed["head"]["epoch"] == own["head"]["epoch"] + 1

    def originals(window):
        exact_own = group_file_original(window, own, "Own")
        leave_file_surface(window)
        exact_incoming = group_file_original(window, incoming, "Incoming", missing=True)
        leave_file_surface(window)
        return {"own": exact_own, "incoming": exact_incoming}

    b.close()
    b = fixture.start(f"{reader_prefix}-removed-reopen")
    ROOMS.open_group(b, room)
    archived = originals(b)
    fixture.results["archived_historical"] = dict(room=room, removed_head=removed["head"],
                                                  old_member=old_member, old_receipts=old_receipts, **archived)
    fixture.checkpoint()
    current_carriers(a, b, pairs)
    target = ROOMS.wait_group(a, room, "Active", 1)
    assert target["head"] == removed["head"]
    if not a.widget("conversation-details-close"):
        a.click("conversation-details")
    invite_tag = "group-invite:" + pairs[0]["relationship"]
    if not a.widget(invite_tag):
        a.click("group-invite-list")
    capacity["before_offer"] = shutil.disk_usage(fixture.out).free
    a.click(invite_tag)
    admitted = a.wait(lambda view: (card := ROOMS.group(view, room)) and card["invitation"], 60)
    prepared = ROOMS.group(admitted, room)["invitation"]
    audience = [member["peer"] for member in target["members"]]
    assert prepared["audience"] == audience
    fixture.results["prepared_reinvitation"] = dict(
        id=prepared["id"], head=target["head"], audience=audience, expires=prepared["expires"],
        author_owner=admitted["owner"], receiver_owner=b.inspect()["owner"])
    fixture.checkpoint()

    def exact_offer(view):
        card = ROOMS.group(view, room)
        if not card or card["phase"] != "Invited":
            return False
        return (card["head"] == target["head"] and card["invitation"]["id"] == prepared["id"]
                and card["invitation"]["expires"] == prepared["expires"]
                and card["invitation"]["audience"] == audience)

    # Observe both actors without changing any carrier state while the original
    # earlier deadline runs. A prepared invite is not proof of an exchange.
    deadline = time.perf_counter() + 100
    while time.perf_counter() < deadline:
        if exact_offer(b.inspect()):
            break
        a.inspect()
        time.sleep(.2)
    else:
        raise TimeoutError("Exact re-invitation absent on the observed original carrier")
    fixture.results["offered_reinvitation"] = dict(actor=b.name, card=ROOMS.group(b.inspect(), room))
    fixture.checkpoint()
    # The durable offer is visible again after ordinary close before B accepts.
    b.close()
    b = fixture.start(f"{reader_prefix}-invited-reopen")
    b.wait(exact_offer, 100)
    fixture.results["offered_after_reopen"] = dict(actor=b.name, card=ROOMS.group(b.inspect(), room))
    current_carriers(a, b, pairs)
    other = fixture.start("C-first")
    outside = SCOPED["fresh_pair"](a, other, "Кира", "Анна для Киры")["current"]
    direct_original = IMAGE["WORKSPACE"]["original_pair"](a, other, "Независимый Direct во время приглашения")
    assert a.inspect()["selected"] == outside[0]["contexts"][0]["context"]
    b.wait(exact_offer, 30)
    fixture.results["independent_direct"] = dict(original=direct_original,
                                                  different_context=outside[0]["contexts"][0]["context"],
                                                  held_room_invitation=prepared["id"])
    fixture.checkpoint()
    ROOMS.open_group(a, room)
    ROOMS.open_group(b, room)
    b.click("group-accept")
    ROOMS.wait_group(b, room, "Joining", 1)
    candidate = a.wait(lambda view: (card := ROOMS.group(view, room)) and card["scoped_candidate"], 100)
    candidate_id = ROOMS.group(candidate, room)["scoped_candidate"]
    capacity["before_confirmation"] = shutil.disk_usage(fixture.out).free
    a.click("scoped-room-confirm-candidate")

    def confirmed_head(view):
        notice = (view.get("groups") or {}).get("notice") or ""
        if "operation refused" in notice:
            raise RuntimeError(notice)
        card = ROOMS.group(view, room)
        return card and card["phase"] == "Active" and card["head"]["epoch"] == target["head"]["epoch"] + 1

    confirmed = ROOMS.group(a.wait(confirmed_head, 100), room)
    rejoined = ROOMS.wait_group(b, room, "Active", 2)
    assert rejoined["head"] == confirmed["head"] and rejoined["head"]["epoch"] == target["head"]["epoch"] + 1
    assert [member["peer"] for member in confirmed["members"]] == [member["peer"] for member in rejoined["members"]]
    new_member = next(member for member in rejoined["members"] if member["local"])
    assert new_member["id"] != old_member["id"] and new_member["peer"]["device"] != old_member["peer"]["device"]
    ROOMS.open_group(b, room)
    preserved = originals(b)
    fixture.results["historical"] = dict(room=room, old_member=old_member, new_member=new_member,
                                        candidate=candidate_id, new_head=rejoined["head"], **preserved)
    after = b.wait(lambda view: view["reading"]["selected"], 35)["reading"]["selected"]
    assert (after["anchor"], after["anchor_revision"], after["binding"]) == (
        reading["anchor"], reading["anchor_revision"], reading["binding"])
    assert ROOMS.draft(b.inspect(), room, draft_text) == draft

    b.close()
    b = fixture.start(f"{reader_prefix}-active-reopen")
    assert b.select(pairs[1]["label"])["selected"] == b_context
    assert saved_direct(b.wait(lambda view: saved_direct(view, b_context, direct_body), 35),
                        b_context, direct_body) == direct
    ROOMS.open_group(b, room)
    current_carriers(a, b, pairs)
    assert ROOMS.draft(b.inspect(), room, draft_text) == draft
    reopened_reading = b.wait(lambda view: view["reading"]["selected"], 35)["reading"]["selected"]
    assert (reopened_reading["anchor"], reopened_reading["anchor_revision"], reopened_reading["binding"]) == (
        reading["anchor"], reading["anchor_revision"], reading["binding"])
    fixture.results["reopened_history"] = originals(b)
    retained = group_file_original(b, own, "Own")
    assert retained["card"]["copy"]["Known"]["state"] == "Local"
    export = "старое-собственное.bin"
    save(b, export)
    wait_export(b, "saved")
    destination = FILES.fixture(b, export)
    kept = FILES.same_file(own_source, destination)
    close_rejoin_export(b)
    leave_file_surface(b)

    ROOMS.open_group(a, room)
    _, message = ROOMS.group_send(a, room, "Сообщение для нового состава")
    ROOMS.expect_group(b, room, message)
    receipt = acknowledged(a, room, message["id"])
    new_source = fixture.file(a, "файл-нового-состава.bin", 73)
    newest = ROOM_FILES.send(a, room, ROOM_FILES.ready(a, room, new_source))
    ROOM_FILES.matching(b, room, newest, "available")
    file_receipt = acknowledged(a, room, newest["id"])
    group_file_original(b, newest, "Incoming")
    b.click("conversation-files-download")
    copy_state(b, "Verified")
    destination = FILES.fixture(b, "новое-с-подтверждением.bin")
    previous = b"Keep until the exact replacement is confirmed"
    destination.write_bytes(previous)
    save(b, destination.name)
    wait_export(b, "conflict")
    assert destination.read_bytes() == previous
    b.click("conversation-files-replace")
    wait_export(b, "saved")
    exact = FILES.same_file(new_source, destination)
    close_rejoin_export(b)
    leave_file_surface(b)
    fixture.results["post_rejoin"] = dict(text=receipt, file=file_receipt, retained_export=kept,
                                        current_export=exact, draft=draft, reading=reading)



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
