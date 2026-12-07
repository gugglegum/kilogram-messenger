"""Use real reply actions on disposable offscreen desktop profiles."""

import argparse
import hashlib
import json
from pathlib import Path
import runpy
import time


HERE = Path(__file__).resolve().parent
SEARCH = runpy.run_path(str(HERE / "test-peer-chat-local-search.py"))
WORKSPACE, ROOMS, SCOPED, FILES = (SEARCH[key] for key in ("WORKSPACE", "ROOMS", "SCOPED", "FILES"))
UNREAD = SEARCH["UNREAD"]
REVISIONS = WORKSPACE["REVISIONS"]
RECOVERY = WORKSPACE["RECOVERY"]
ROOM_FILES = WORKSPACE["ROOM_FILES"]


def reveal(window, tag):
    window.inspect()
    widget = window.widget(tag)
    if (widget is None or not widget["eligible_center"]) and window.widget("history-return-latest"):
        window.click("history-return-latest")
    return window.ready_widget(tag)


def choose(window, event):
    window.wait(lambda view: view["reading"]["selected"] is not None, 35)
    tag = "revision-actions:" + event
    reveal(window, tag)
    window.click(tag)
    window.click("reply-select:" + event)
    window.ready_widget("reply-cancel")


def saved(window, context, text, target):
    def matched(view):
        return next((draft for draft in view["drafts"] if draft["context"] == context
                     and draft["text"] == text and draft["saved"] and draft["reply_target"] == target), None)

    return matched(window.wait(matched, 35))


def open_search_row(window, event, text):
    SEARCH["begin"](window, text)
    page = SEARCH["wait_page"](window, "complete")
    assert [row["event"] for row in page["hits"]] == [event]
    window.click("search-open:" + event)
    window.wait(lambda view: view["search"]["opened"] == event, 35)
    return page


def click_reply_preview(window, tag, reading):
    widget = window.ready_widget(tag)
    view = SEARCH["command"](window, "click", widget=tag, id=widget["id"])
    current = window.widget(tag)
    if current and current["id"] == widget["id"] and current["clicked"]:
        return

    # Applying incoming history can replace the preview widget between pointer
    # down and release. Only repeat a gesture consumed by the old widget.
    assert current and current["id"] != widget["id"] and current["enabled"] and current["eligible_center"]
    assert view["qualification_interaction"]["clicked"] in (None, widget["id"])
    reply = view["reply"]
    assert not reply["waiting"] and all(reply[key] is None for key in ("preview", "open", "notice"))
    current_reading = view["reading"]["selected"]
    assert current_reading is not None
    assert all(current_reading[key] == reading[key] for key in ("target", "binding", "anchor", "anchor_revision"))
    SEARCH["command"](window, "click", widget=tag, id=current["id"])
    observed = window.widget(tag)
    assert observed and observed["id"] == current["id"] and observed["clicked"]


def open_target(window, reply, original, excerpt, version, *, verify_reading=False, on_card=None,
                settle_position=False):
    tag = "reply-preview:" + reply
    reveal(window, tag)
    last_view = None
    observed_at = 0.0

    def positioned(view):
        nonlocal last_view, observed_at
        reading = view["reading"]
        selected = reading["selected"]
        if not settle_position:
            return selected is not None
        widget = window.widget(tag)
        if selected is None or reading["pending"] or not widget or not widget["eligible_center"]:
            last_view = None
            return False
        shown = (widget["id"], widget["rect"], reading["position"], selected["target"],
                 selected["binding"], selected["anchor"], selected["anchor_revision"])
        if shown != last_view:
            last_view, observed_at = shown, time.perf_counter()
            return False
        return time.perf_counter() - observed_at >= .25

    before = window.wait(positioned, 35)["reading"]["selected"]
    click_reply_preview(window, tag, before)
    shown = window.wait(lambda view: (shown := view["reply"]["preview"])
                        and shown["reply"] == reply and shown["verified"], 30)["reply"]["preview"]
    assert shown["text"] == excerpt and shown["version"] == version, shown
    preview = WORKSPACE["snap"](window, ["reply-quote:" + reply, "reply-open:" + reply])
    after_preview = window.inspect()["reading"]["selected"]
    for key in ("target", "binding", "anchor", "anchor_revision"):
        assert after_preview[key] == before[key], key
    assert after_preview["cut"] >= before["cut"]
    assert all(entry in after_preview["exact"] for entry in before["exact"])
    window.click("reply-open:" + reply)
    opened = window.wait(lambda view: (shown := view["reply"]["open"])
                         and shown["event"] == original, 30)
    capture = WORKSPACE["snap"](window, ["reply-target", "reply-back"])
    after_dwell = after_preview
    if verify_reading:
        assert any(bytes(event).hex() == original for _, event in after_preview["exact"])
        UNREAD["modeled_observation"](window, True)
        try:
            exact = [entry for entry in after_preview["exact"] if bytes(entry[1]).hex() != original]
            observed = window.wait(lambda v: (m := v["reading"]["selected"])
                                   and all(entry in m["exact"] for entry in exact)
                                   and not any(bytes(event).hex() == original for _, event in m["exact"]), 30)
            after_dwell = observed["reading"]["selected"]
            assert after_dwell["cut"] >= after_preview["cut"]
        finally:
            UNREAD["modeled_observation"](window, False)
    action_result = on_card(window) if on_card else None
    window.click("reply-back")
    returned = window.wait(lambda view: view["reply"]["open"] is None, 25)
    assert returned["reading"]["selected"]["anchor"] == before["anchor"]
    assert returned["reading"]["selected"]["anchor_revision"] == before["anchor_revision"]
    return dict(preview=shown, target=opened["reply"]["open"], gpu=[preview, capture], reading=before,
                after_preview=after_preview, returned=returned["reading"]["selected"], after_dwell=after_dwell,
                modeled_observation=verify_reading, action=action_result)


def direct(fixture, a, b):
    a.select("B")
    context = b.select("A")["selected"]
    target_text = "Оригинал для ответа в личной переписке"
    original = WORKSPACE["original_pair"](a, b, target_text)
    other = WORKSPACE["original_pair"](a, b, "Другой оригинал для того же черновика")
    b.text("composer", "Сохранённый личный ответ")
    plain = saved(b, context, "Сохранённый личный ответ", None)
    choose(b, original["event_id"])
    first = saved(b, context, plain["text"], original["event_id"])
    choose(b, other["event_id"])
    second = saved(b, context, plain["text"], other["event_id"])
    choose(b, original["event_id"])
    third = saved(b, context, plain["text"], original["event_id"])
    assert plain["revision"] < first["revision"] < second["revision"] < third["revision"]
    b.click("reply-cancel")
    cancelled = saved(b, context, plain["text"], None)
    assert cancelled["revision"] > third["revision"]
    choose(b, original["event_id"])
    initial = saved(b, context, plain["text"], original["event_id"])
    b.close()
    b = fixture.start("B-reopen")
    assert b.select("A")["selected"] == context
    restored = saved(b, context, plain["text"], original["event_id"])
    assert restored["revision"] == initial["revision"] and restored["reply_version"] == "OriginalText"
    b.live("A")
    b.click("send")
    incoming = SCOPED["text_row"](a, plain["text"])
    own = SCOPED["text_row"](b, plain["text"])
    assert own["reply"] and incoming["reply"] and incoming["incoming"] and not own["incoming"]
    assert own["event_id"] == incoming["event_id"] and own["request_id"] == incoming["request_id"]
    saved(b, context, "", None)
    guide = open_target(a, incoming["event_id"], original["event_id"], target_text, "OriginalText")
    fixture.results["direct"] = dict(original=original, reply=incoming, own=own, draft=initial,
                                     restored=restored, aba=[first, second, third], cancelled=cancelled, flow=guide)
    fixture.checkpoint()
    return b, incoming


def versioned(fixture, a, b, *, verify_card=False):
    a.select("B")
    context = b.select("A")["selected"]
    original = WORKSPACE["original_pair"](a, b, "Исходная формулировка перед редакцией")
    target = original["event_id"]
    ordinary = "Независимый черновик у редактора"
    a.text("composer", ordinary)
    a_context = a.inspect()["selected"]
    independent = saved(a, a_context, ordinary, None)

    def edit(previous, text, *, check_modal=False):
        open_search_row(a, target, previous)
        if check_modal:
            a.click("revision-edit:" + target)
            a.wait(lambda v: REVISIONS.slot(v, target) is not None, 25)
            REVISIONS.replace_editor(a, text)
            a.wait(lambda v: REVISIONS.slot(v, target)["text"] == text, 25)
            entered = SEARCH["command"](a, "enter")
            assert entered["revision_buffer"][0] in (text, text + "\n")
            assert REVISIONS.slot(entered, target)["pending"] is None
            assert WORKSPACE["saved_direct"](entered, a_context, ordinary) == independent
            assert not any(row["text"] == ordinary for row in entered["history"])
            fixture.results["revision_enter"] = dict(window=a.name, frame=a.frame["seq"], draft=independent,
                                                     editor=entered["revision_buffer"][0])
            if entered["revision_buffer"][0] != text:
                REVISIONS.replace_editor(a, text)
                a.wait(lambda v: REVISIONS.slot(v, target)["text"] == text, 25)
            a.click("revision-submit")
        else:
            REVISIONS.edit(a, target, text)
        accepted = REVISIONS.reconcile(a, target)
        event = bytes(accepted["pending"]["state"]["Event"]).hex()
        b.wait(lambda v: (item := REVISIONS.row(v, target))
               and (item.get("version") or {}).get("event") == event, 30)
        REVISIONS.close_editor(a, target)
        if a.inspect()["search"]["open"]:
            a.click("search-cancel")
        assert saved(a, a_context, ordinary, None)["revision"] == independent["revision"]
        return event

    excerpt = "Первая редакция — цель ответа"
    first = edit(original["text"], excerpt, check_modal=True)
    open_search_row(b, target, excerpt)
    choose(b, target)
    saved(b, context, "", target)
    b.click("search-cancel")
    b.wait(lambda v: not v["search"]["open"], 25)
    body = "Ответ на точно показанную редакцию"
    b.text("composer", body)
    committed = saved(b, context, body, target)
    assert committed["reply_version"] == {"Edit": list(bytes.fromhex(first))}
    b.click("send")
    reply = SCOPED["text_row"](a, body)
    assert reply["reply"]
    latest = "Вторая редакция, выпущенная после ответа"
    second = edit(excerpt, latest)
    page = open_search_row(a, reply["event_id"], body)
    def history_from_card(window):
        return card_history(window, target, 2)

    flow = open_target(a, reply["event_id"], target, excerpt, {"Edit": list(bytes.fromhex(first))},
                       on_card=history_from_card if verify_card else None)
    assert flow["target"]["text"] == latest
    assert flow["target"]["version"] == {"Edit": list(bytes.fromhex(second))}
    assert a.inspect()["search"]["opened"] == reply["event_id"]
    a.click("search-back")
    assert SEARCH["wait_page"](a, "complete") == page
    a.click("search-cancel")
    assert saved(a, a_context, ordinary, None)["revision"] == independent["revision"]
    open_search_row(b, reply["event_id"], body)
    b.click("reply-preview:" + reply["event_id"])
    b.wait(lambda v: (p := v["reply"]["preview"]) and p["verified"] and p["text"] == excerpt, 30)
    open_search_row(a, target, latest)
    revoked = REVISIONS.retract(a, target)
    revoked_event = bytes(revoked["pending"]["state"]["Event"]).hex()
    b.wait(lambda v: (item := REVISIONS.row(v, target)) and item["version"]
           and item["version"]["event"] == revoked_event and item["version"]["retracted"], 45)
    b.wait(lambda v: v["reply"]["preview"] is None, 25)
    if b.inspect()["search"]["open"]:
        b.click("search-cancel")
    open_search_row(b, reply["event_id"], body)
    b.click("reply-preview:" + reply["event_id"])
    unavailable = b.wait(lambda v: (p := v["reply"]["preview"])
                         and p["reply"] == reply["event_id"] and p["verified"] is False, 30)
    assert unavailable["reply"]["preview"]["text"] is None
    assert REVISIONS.row(unavailable, reply["event_id"])["text"] == body
    REVISIONS.close_editor(a, target)
    if a.inspect()["search"]["open"]:
        a.click("search-cancel")
    reply_edit = "Новая редакция самого ответа"
    REVISIONS.edit(b, reply["event_id"], reply_edit)
    reply_version = REVISIONS.reconcile(b, reply["event_id"])
    reply_revision = bytes(reply_version["pending"]["state"]["Event"]).hex()
    edited = a.wait(lambda v: (item := REVISIONS.row(v, reply["event_id"])) and item["version"]
                    and item["version"]["event"] == reply_revision and item["version"]["text"] == reply_edit, 45)
    assert REVISIONS.row(edited, reply["event_id"])["reply"]
    REVISIONS.close_editor(b, reply["event_id"])
    if b.inspect()["search"]["open"]:
        b.click("search-cancel")
    fixture.results["versioned"] = dict(original=original, first=first, second=second, reply=reply,
                                        flow=flow, page=page, ordinary_draft=independent, revoked=revoked_event,
                                        after_revoke=unavailable["reply"]["preview"], reply_revision=reply_revision)
    fixture.checkpoint()


def room_flow(fixture, a, b, channel):
    kind = "channel" if channel else "group"
    identifier = fixture.create_room(a, b, channel=channel)
    for window in (a, b):
        ROOMS.open_group(window, identifier)
    reply_author, reader = (a, b) if channel else (b, a)
    if channel:
        before = ROOMS.group(a.inspect(), identifier)
        for number in range(1, 64):
            last = ROOMS.group_send(a, identifier, f"Публикация перед переходом {number:02d}")[1]
        ROOMS.expect_group(b, identifier, last)
    original_text = "Объявление — исходная запись" if channel else "Группа — исходная запись"
    original = ROOMS.group_send(a, identifier, original_text)[1]
    ROOMS.expect_group(b, identifier, original)
    # History may show the row before the reading controls reflect that arrival.
    SEARCH["await_cut"](b, identifier, 64 if channel else 1)
    choose(reply_author, original["id"])
    body = "Ответ издателя" if channel else "Ответ участника группы"
    ROOMS.replace_group_text(reply_author, body)
    reply_author.wait(lambda view: (draft := ROOMS.draft(view, identifier, body))
                      and draft["reply_target"] == original["id"], 35)
    if channel:
        # Exercise the durable publication and rollover while the original
        # subscriber is absent, then reopen the publisher before its return.
        reader.close()
        reply_author.wait(lambda view: any(lane["permission_current"] and not lane["connected"]
                                          for contact in view["contacts"] for lane in contact["contexts"]), 40)
    reply = ROOMS.group_send(reply_author, identifier, body, prepared=True)[1]
    reopened = None
    if channel:
        reply_author.close()
        a = fixture.start("A-channel-reopen")
        ROOMS.open_group(a, identifier)
        reopened = ROOMS.expect_group(a, identifier, reply)
        assert reopened["id"] == reply["id"] and reopened["request"] == reply["request"] and reopened["reply"]
        reply_author = a
        b = fixture.start("B-channel-return")
        ROOMS.open_group(b, identifier)
        reader = b
    incoming = ROOMS.expect_group(reader, identifier, reply)
    assert reply["reply"] and incoming["reply"]
    SEARCH["await_cut"](reader, identifier, 65 if channel else 1)
    rollover = None
    if channel:
        after = ROOMS.group(a.inspect(), identifier)
        assert original["head"] == before["head"] and reply["head"] == after["head"] != original["head"]
        assert after["channel_audience"] == before["channel_audience"]
        rollover = dict(original_head=original["head"], reply_head=reply["head"], audience=after["channel_audience"])
        fixture.results["channel_reopened"] = dict(sent=reply, publisher_before_reader=reopened, received=incoming)
        fixture.checkpoint()
        page = open_search_row(reader, reply["id"], body)
    flow = open_target(reader, reply["id"], original["id"], original_text, "OriginalText", verify_reading=channel)
    if channel:
        reader.click("search-back")
        assert SEARCH["wait_page"](reader, "complete") == page
        reader.click("search-cancel")
    fixture.results["rooms"][kind] = dict(room=identifier, original=original, reply=reply, incoming=incoming, flow=flow,
                                         rollover=rollover, publisher_reopened_before_reader=reopened)
    fixture.checkpoint()
    return a, b


def changed_group_audience(fixture, a, b):
    observed = fixture.results["rooms"]["group"]
    group = observed["room"]
    target = observed["original"]["id"]
    ROOMS.open_group(a, group)
    if a.widget("conversation-details-close"):
        a.click("conversation-details-close")
    choose(a, target)
    body = "Черновик со ссылкой из прежнего состава"
    ROOMS.replace_group_text(a, body)
    stored = a.wait(lambda v: (d := ROOMS.draft(v, group, body)) and d["reply_target"] == target, 40)
    before = ROOMS.group(stored, group)
    member = next(row for row in ROOMS.group(b.inspect(), group)["members"] if row["local"])
    ROOMS.remove_member(a, group, member["peer"]["account"])
    ROOMS.wait_group(b, group, "Removed")
    SCOPED["join_scoped_room"](a, b, "B", ROOMS.group(a.inspect(), group))
    after = ROOMS.wait_group(b, group, "Active", 2)
    successor = next(row for row in after["members"] if row["local"])
    assert successor["id"] != member["id"] and after["head"] != before["head"]
    ROOMS.open_group(a, group)
    if a.widget("conversation-details-close"):
        a.click("conversation-details-close")
    a.click("group-send")
    refused = a.wait(lambda v: (d := ROOMS.draft(v, group, body)) and d["pending"]
                     and (v.get("groups") or {}).get("notice")
                     and "Состав группы изменился" in v["groups"]["notice"], 45)
    pending = ROOMS.draft(refused, group, body)
    assert pending["reply_target"] == target and not ROOMS.row(refused, group, body)
    assert not ROOMS.row(b.inspect(), group, body)
    a.wait(lambda v: not v["reply"]["waiting"] and v["reply"]["notice"]
           and "недоступны для ответа" in v["reply"]["notice"], 35)
    a.click("group-send-keep")
    a.wait(lambda v: (d := ROOMS.draft(v, group, body)) and d["pending"] is None and d["reply_target"] == target, 35)
    a.click("reply-cancel")
    a.wait(lambda v: (d := ROOMS.draft(v, group, body)) and d["reply_target"] is None, 35)
    normal = ROOMS.group_send(a, group, body, prepared=True)[1]
    assert not normal.get("reply")
    received = ROOMS.expect_group(b, group, normal)
    fixture.results["audience"] = dict(before=before["head"], after=after["head"],
                                        old_leaf=member["id"], next_leaf=successor["id"],
                                        refused=pending["pending"], plain=received)
    fixture.checkpoint()


def offline(fixture, a, b):
    a.select("B")
    context = b.select("A")["selected"]
    draft = fixture.results["versioned"]["ordinary_draft"]
    assert saved(a, a.inspect()["selected"], draft["text"], None) == draft
    a.click("send")
    incoming_target = SCOPED["text_row"](b, draft["text"])
    own_target = SCOPED["text_row"](a, draft["text"])
    keys = ("event_id", "request_id", "text")
    assert all(own_target[key] == incoming_target[key] for key in keys)
    assert incoming_target["incoming"] and not own_target["incoming"]
    assert not incoming_target["reply"] and not own_target["reply"]
    original_target = {key: own_target[key] for key in keys}
    target = original_target["event_id"]
    page = open_search_row(b, target, original_target["text"])
    choose(b, target)
    saved(b, context, "", target)
    b.click("search-back")
    assert SEARCH["wait_page"](b, "complete") == page
    b.click("search-cancel")
    body = "Ответ сохранён до возвращения собеседника"
    b.text("composer", body)
    prepared = saved(b, context, body, target)
    fixture.results["offline_preparation"] = dict(target=original_target, draft=prepared, search_page=page)
    fixture.checkpoint()
    a.close()
    b.wait(lambda v: any(lane["context"] == context and not lane["connected"] and lane["permission_current"]
                         for contact in v["contacts"] for lane in contact["contexts"]), 55)
    b.click("send")
    original = SCOPED["text_row"](b, body)
    assert original["reply"] and not original["incoming"]
    b.close()
    b = fixture.start("B-offline-reopen")
    assert b.select("A")["selected"] == context
    reopened = next(row for row in b.history() if row["event_id"] == original["event_id"])
    assert reopened == original
    a = fixture.start("A-return")
    a.select("B")
    a.wait(lambda v: (m := v["reading"]["selected"])
           and any(bytes(event).hex() == original["event_id"] for _, event in m["exact"]), 40)
    incoming = next(row for row in a.history() if row["event_id"] == original["event_id"])
    assert incoming["text"] == body
    assert incoming["incoming"] and incoming["reply"]
    assert (incoming["event_id"], incoming["request_id"]) == (reopened["event_id"], reopened["request_id"])
    fixture.results["offline"] = dict(target=original_target, original=original,
                                      sender_reopened_before_peer=reopened, incoming=incoming)
    fixture.checkpoint()
    return a, b


def history_without_composer(fixture, previous, reopen, label, expected):
    previous.close()
    composer = previous.home / "composer"
    assert fixture.out in composer.resolve().parents
    state = composer / "state.dpapi"
    before = hashlib.sha256(state.read_bytes()).hexdigest()
    with (composer / "unsupported-disposable-entry").open("xb") as marker:
        marker.write(b"Controlled unavailable-composer fixture")
    window = reopen()
    window.create()
    window.select(label)
    row = next(item for item in window.history() if item["event_id"] == expected["event_id"])
    assert row["request_id"] == expected["request_id"] and row["text"] == expected["text"]
    view = window.inspect()
    assert view["lifecycle"] == "Ready" and not view["composer_available"] and view["composer_problem"]
    assert hashlib.sha256(state.read_bytes()).hexdigest() == before
    return dict(event=row["event_id"], request=row["request_id"], original_composer_intact=True,
                composer_sha256=before, ready=True, composer_problem=view["composer_problem"])


def exercise(fixture):
    a, b = (fixture.start(name) for name in ("A-first", "B-first"))
    SCOPED["fresh_pair"](a, b, "B", "A")
    if fixture.options.only == "room-export":
        room_export_continuation(fixture, a, b)
        return
    if fixture.options.only == "cards":
        exercise_cards(fixture, a, b)
        return
    if fixture.options.only == "room-revision":
        room_revision_projection(fixture, a, b)
        return
    if fixture.options.only == "rooms":
        exercise_rooms(fixture, a, b)
        return
    b, first = direct(fixture, a, b)
    choose(a, first["event_id"])
    nested_body = "Ответ на уже отправленный ответ"
    _, nested = a.send(nested_body, settle_draft=True)
    nested = SCOPED["sent_original"](a, nested)
    nested_remote = SCOPED["text_row"](b, nested_body)
    assert nested_remote["reply"] and nested_remote["event_id"] == nested["event_id"]
    nested_flow = open_target(b, nested["event_id"], first["event_id"], first["text"], "OriginalText")
    fixture.results["reply_to_reply"] = dict(original_reply=first, reply=nested_remote, flow=nested_flow)
    if fixture.options.only is None:
        a, b = exercise_rooms(fixture, a, b)
    a.select("B")
    context = b.select("A")["selected"]
    source = fixture.file(a, "исходная-карточка.bin", 32)
    prepared = FILES.sent_file(a, source)
    file = FILES.receive(a, b, prepared, [], download=False)
    reveal(b, "file-download:" + file["event_id"])
    state_before = RECOVERY["direct_event"](b.inspect(), file["event_id"])
    assert state_before is None
    choose(b, file["event_id"])
    b.text("composer", "Ответ на карточку вложения")
    draft = saved(b, context, "Ответ на карточку вложения", file["event_id"])
    b.click("send")
    reply = SCOPED["text_row"](a, draft["text"])
    flow = open_target(a, reply["event_id"], file["event_id"], source.name, "FileCard")
    state_after = RECOVERY["direct_event"](b.inspect(), file["event_id"])
    assert state_after == state_before
    fixture.results["file"] = dict(original=file, reply=reply, flow=flow, downloaded=False, state=state_after)
    versioned(fixture, a, b)
    a, _ = offline(fixture, a, b)
    narrow = SEARCH["command"](a, "narrow-workspace")
    assert narrow["selected"] is not None
    fixture.results["narrow"] = WORKSPACE["snap"](a, ["composer", "conversation-details"])
    assert fixture.results["narrow"]["render"]["size"] == [680, 520]
    fixture.results["history_only"] = history_without_composer(
        fixture, a, lambda: fixture.start("A-history-only"), "B", fixture.results["offline"]["incoming"])


def exercise_rooms(fixture, a, b):
    for channel in (False, True):
        a, b = room_flow(fixture, a, b, channel)
    changed_group_audience(fixture, a, b)
    return a, b


def card_history(window, event, version):
    window.click("revision-actions:" + event)
    window.click("revision-history:" + event)
    original = f"revision-version:{event}:0"
    latest = f"revision-version:{event}:{version}"
    window.ready_widget(original, 30)
    if version > 1:
        window.click("revision-history-next")
    window.ready_widget(latest, 30)
    screenshot = WORKSPACE["snap"](window, [latest, "revision-history-close"])
    window.click("revision-history-close")
    assert window.inspect()["reply"]["open"]["event"] == event
    return screenshot


def room_revision_projection(fixture, a, b):
    a, b = room_flow(fixture, a, b, channel=False)
    observed = fixture.results["rooms"]["group"]
    group, reply = observed["room"], observed["reply"]
    before = ROOMS.group(a.inspect(), group)["revision"]
    text = "Редакция самого ответа в группе"
    open_search_row(b, reply["id"], reply["text"])
    REVISIONS.edit(b, reply["id"], text)
    original = REVISIONS.reconcile(b, reply["id"])["pending"]
    event = bytes(original["state"]["Event"]).hex()
    REVISIONS.close_editor(b, reply["id"])
    b.click("search-cancel")
    received = a.wait(lambda v: (card := ROOMS.group(v, group)) and card["revision"] > before, 35)
    fixture.results["room_revision_admitted"] = dict(room=group, reply=reply["id"], event=event,
                                                    request=bytes(original["request"]).hex(),
                                                    receiver_revision=ROOMS.group(received, group)["revision"])
    fixture.checkpoint()
    SEARCH["begin"](a, text)
    state = a.wait(lambda v: (p := v["search"]["page"]) and p["progress"] != "scanning"
                   or v["search"].get("problem"), 60)["search"]
    fixture.results["room_revision_search"] = state
    fixture.checkpoint()
    hits = state["page"]
    assert hits and hits["progress"] == "complete" and [hit["event"] for hit in hits["hits"]] == [reply["id"]], state
    a.click("search-open:" + reply["id"])
    opened = a.wait(lambda v: v["search"]["opened"] == reply["id"], 35)
    row = REVISIONS.row(opened, reply["id"], group)
    assert row and row["version"]["event"] == event and row["reply"]
    assert row["request"] == reply["request"]
    fixture.results["room_revision_current"] = row
    fixture.checkpoint()


def room_export_continuation(fixture, a, b):
    group = fixture.create_room(a, b, channel=False)
    ROOMS.open_group(a, group)
    ROOMS.open_group(b, group)
    source = fixture.file(a, "карточка-продолжение.bin", 37)
    file = ROOM_FILES.send(a, group, ROOM_FILES.ready(a, group, source))
    incoming = ROOM_FILES.matching(b, group, file, "available")
    assert incoming["file"]["object"] is None

    def room_reply(target, body):
        choose(a, target["id"])
        ROOMS.replace_group_text(a, body)
        a.wait(lambda v: (slot := ROOMS.draft(v, group, body)) and slot["reply_target"] == target["id"], 35)
        reply = ROOMS.group_send(a, group, body, prepared=True)[1]
        assert ROOMS.expect_group(b, group, reply)["reply"]
        return reply

    first = room_reply(file, "Ответ на карточку для проверки сохранения")
    other = ROOMS.group_send(a, group, "Другой оригинал для нового поиска")[1]
    ROOMS.expect_group(b, group, other)
    second = room_reply(other, "Другой ответ после сохранения")
    SEARCH["await_cut"](b, group, 4)
    draft_text = "Групповой черновик остаётся на месте"
    ROOMS.replace_group_text(b, draft_text)
    draft = ROOMS.draft(b.wait(lambda v: ROOMS.draft(v, group, draft_text), 35), group, draft_text)

    def reading(view):
        return view["reading"]["selected"]

    UNREAD["modeled_observation"](b, True)
    try:
        anchored = reading(b.wait(lambda v: (mark := reading(v)) and mark["anchor"]
                                  and mark["anchor_revision"] > 0 and not v["reading"]["pending"], 35))
    finally:
        UNREAD["modeled_observation"](b, False)
    owner = b.inspect()["owner"]
    process = b.process.pid
    page = open_search_row(b, first["id"], first["text"])

    def room_actions(window):
        event = file["id"]
        assert ROOM_FILES.matching(window, group, file, "available")["file"]["object"] is None
        window.click("group-download:" + event)
        verified = ROOM_FILES.matching(window, group, file, "verified", 120)
        copy = verified["file"]["object"]
        assert copy and copy != file["file"]["object"]

        def find(view, name, status):
            return next((row for row in (ROOMS.group(view, group) or {}).get("exports", [])
                         if row["destination"].endswith(name) and row["result"] == status), None)

        def closed(view, operation):
            card = ROOMS.group(view, group)
            return card is not None and all(row["id"] != operation for row in card["exports"])

        def wait_for_card_refresh():
            # The open card polls its exact point every second. A catalogue
            # acknowledgement can arrive before that independent projection.
            after = time.monotonic() + 1.25
            window.wait(lambda v: time.monotonic() >= after and not v["reply"]["waiting"]
                        and (v["reply"]["open"] or {}).get("event") == event, 8)

        def export(name, choice):
            destination = FILES.fixture(window, name)
            if choice:
                previous = ("Прежние байты · " + name).encode("utf-8")
                destination.write_bytes(previous)
            ROOM_FILES.save(window, group, verified, name)
            confirmation = None
            if choice:
                pending = window.wait(lambda v: find(v, name, "Conflict"), 30)
                conflict = find(pending, name, "Conflict")
                action = f"group-{choice}:{event}"
                window.ready_widget(action, 35)
                assert destination.read_bytes() == previous
                confirmation = WORKSPACE["snap"](window, ["reply-target", action])
                window.click(action)
            if choice == "keep":
                assert destination.read_bytes() == previous
                window.wait(lambda v: closed(v, conflict["id"]), 35)
                assert destination.read_bytes() == previous
                return dict(confirmation=confirmation, bytes=len(previous), sha256=hashlib.sha256(previous).hexdigest())
            complete = window.wait(lambda v: find(v, name, "Saved"), 90)
            operation = find(complete, name, "Saved")
            output = FILES.same_file(source, destination)
            window.click("group-resolve-export:" + operation["id"])
            window.wait(lambda v: closed(v, operation["id"]), 35)
            wait_for_card_refresh()
            return dict(confirmation=confirmation, operation=operation["id"], output=output)

        created = export("группа-новый.bin", None)
        replaced = export("группа-замена.bin", "replace")
        kept = export("группа-прежний.bin", "keep")
        assert created["operation"] != replaced["operation"]
        return dict(created=created, replaced=replaced, kept=kept, copy=copy)

    opened = open_target(b, first["id"], file["id"], source.name, "FileCard", on_card=room_actions)
    fixture.results["room_export"] = dict(room=group, original=file, reply=first, flow=opened)
    b.click("search-back")
    assert SEARCH["wait_page"](b, "complete") == page
    b.click("search-cancel")
    fixture.checkpoint()

    new_page = open_search_row(b, second["id"], second["text"])
    next_view = open_target(b, second["id"], other["id"], other["text"], "OriginalText")
    assert b.inspect()["search"]["opened"] == second["id"]
    b.click("search-back")
    assert SEARCH["wait_page"](b, "complete") == new_page
    b.click("search-cancel")
    current = b.inspect()
    assert current["owner"] == owner and b.process.pid == process and current["group_selection"] == group
    assert ROOMS.draft(current, group, draft_text) == draft
    for key in ("target", "binding", "anchor", "anchor_revision"):
        assert reading(current)[key] == anchored[key], key
    copy = ROOM_FILES.matching(b, group, file, "verified")["file"]["object"]
    assert copy == opened["action"]["copy"]
    fixture.results["room_export_continuation"] = dict(window=b.name, process=process, owner=owner, group=group,
        draft=draft, reading=anchored, final_reading=reading(current), copy=copy, new_page=new_page,
        original=other, reply=second, flow=next_view)
    fixture.checkpoint()


def exercise_cards(fixture, a, b):
    a.select("B")
    b_context = b.select("A")["selected"]
    source = fixture.file(a, "карточка-личная.bin", 22)
    file = FILES.receive(a, b, FILES.sent_file(a, source), [], download=False)
    event = file["event_id"]
    a_context = a.inspect()["selected"]
    choose(a, event)
    body = "Личный ответ на файл с действиями"
    a.text("composer", body)
    saved(a, a_context, body, event)
    a.click("send")
    reply = SCOPED["text_row"](b, body)
    assert reply["reply"]
    draft = "Сохранённый черновик рядом с карточкой"
    b.text("composer", draft)
    retained = saved(b, b_context, draft, None)
    b.wait(lambda v: RECOVERY["direct_event"](v, event) is None, 25)
    page = open_search_row(b, reply["event_id"], body)

    def direct_actions(window):
        assert RECOVERY["direct_event"](window.inspect(), event) is None
        pull, save = "file-download:" + event, "file-save:" + event
        before = WORKSPACE["snap"](window, ["reply-target", pull])
        assert RECOVERY["direct_event"](window.inspect(), event) is None
        window.click(pull)
        verified = window.wait(lambda v: (row := RECOVERY["direct_event"](v, event))
                               and row["state"] == "verified", 120)
        exact = RECOVERY["direct_event"](verified, event)
        assert exact["event"] == event and exact["attachment"] == file["attachment"]["id"]
        after = WORKSPACE["snap"](window, ["reply-target", save])
        destination = FILES.fixture(window, "личная-копия.bin")
        FILES.export(window, file, destination.name)
        window.wait(lambda v: v["file_action"] == "saved", 90)
        replacement = FILES.fixture(window, "личная-замена.bin")
        previous = b"previous direct destination"
        replacement.write_bytes(previous)
        FILES.export(window, file, replacement.name)
        window.wait(lambda v: v["file_action"] == "conflict", 35)
        assert replacement.read_bytes() == previous
        confirmation = WORKSPACE["snap"](window, ["file-replace", "reply-target"])
        window.click("file-replace")
        window.wait(lambda v: v["file_action"] == "saved", 90)
        return dict(before=before, after=after, confirmation=confirmation, copy=exact,
                    export=FILES.same_file(source, destination), replacement=FILES.same_file(source, replacement))

    flow = open_target(b, reply["event_id"], event, source.name, "FileCard", on_card=direct_actions)
    assert b.inspect()["search"]["opened"] == reply["event_id"]
    b.click("search-back")
    assert SEARCH["wait_page"](b, "complete") == page
    b.click("search-cancel")
    assert saved(b, b_context, draft, None) == retained
    fixture.results["direct_card"] = dict(original=file, reply=reply, flow=flow, draft=retained)
    # Keep that draft independent of subsequent sends in this pair.
    b.click("draft-discard")
    b.wait(lambda v: any(slot["context"] == b_context and slot["saved"] and not slot["text"] for slot in v["drafts"]), 35)
    versioned(fixture, a, b, verify_card=True)
    fixture.checkpoint()

    group = fixture.create_room(a, b, channel=False)
    ROOMS.open_group(a, group)
    ROOMS.open_group(b, group)
    source = fixture.file(a, "карточка-группы.bin", 29)
    origin = ROOM_FILES.send(a, group, ROOM_FILES.ready(a, group, source))
    incoming = ROOM_FILES.matching(b, group, origin, "available")
    assert incoming["file"]["object"] is None
    SEARCH["await_cut"](b, group, 1)
    choose(a, origin["id"])
    body = "Групповой ответ на файл с действиями"
    ROOMS.replace_group_text(a, body)
    a.wait(lambda v: (draft := ROOMS.draft(v, group, body)) and draft["reply_target"] == origin["id"], 35)
    reply = ROOMS.group_send(a, group, body, prepared=True)[1]
    assert ROOMS.expect_group(b, group, reply)["reply"]
    SEARCH["await_cut"](b, group, 2)
    page = open_search_row(b, reply["id"], body)

    def room_actions(window):
        event = origin["id"]
        assert ROOM_FILES.matching(window, group, origin, "available")["file"]["object"] is None
        before = WORKSPACE["snap"](window, ["reply-target", "group-download:" + event])
        assert ROOM_FILES.matching(window, group, origin, "available")["file"]["object"] is None
        window.click("group-download:" + event)
        verified = ROOM_FILES.matching(window, group, origin, "verified", 120)
        assert verified["file"]["object"] and verified["file"]["object"] != origin["file"]["object"]
        window.ready_widget("group-save:" + event, 30)
        after = WORKSPACE["snap"](window, ["reply-target", "group-save:" + event])
        destination = ROOM_FILES.save(window, group, verified, "групповая-копия.bin")
        ROOM_FILES.saved(window, group, destination.name)
        replacement = FILES.fixture(window, "групповая-замена.bin")
        previous = b"previous room destination"
        replacement.write_bytes(previous)
        ROOM_FILES.save(window, group, verified, replacement.name)
        window.ready_widget("group-replace:" + event, 35)
        assert replacement.read_bytes() == previous
        confirmation = WORKSPACE["snap"](window, ["reply-target", "group-replace:" + event])
        window.click("group-replace:" + event)
        ROOM_FILES.saved(window, group, replacement.name)
        return dict(before=before, after=after, confirmation=confirmation, copy=verified["file"],
                    export=FILES.same_file(source, destination), replacement=FILES.same_file(source, replacement))

    flow = open_target(b, reply["id"], origin["id"], source.name, "FileCard", on_card=room_actions)
    fixture.results["room_file_card"] = dict(original=origin, reply=reply, flow=flow)
    b.click("search-back")
    assert SEARCH["wait_page"](b, "complete") == page
    b.click("search-cancel")
    fixture.checkpoint()

    b.close()
    b = fixture.start("B-cards-reopen")
    assert b.select("A")["selected"] == b_context
    verified = b.wait(lambda v: (row := RECOVERY["direct_event"](v, event))
                      and row["state"] == "verified", 45)
    direct_copy = RECOVERY["direct_event"](verified, event)
    assert direct_copy["object"] == fixture.results["direct_card"]["flow"]["action"]["copy"]["object"]
    ROOMS.open_group(b, group)
    room_copy = ROOM_FILES.matching(b, group, origin, "verified", 60)
    assert room_copy["file"]["object"] == fixture.results["room_file_card"]["flow"]["action"]["copy"]["object"]
    fixture.results["card_reopen"] = dict(window=b.name, direct=direct_copy, room=room_copy)
    fixture.checkpoint()

    edited = "Групповой ответ после редакции"
    open_search_row(a, reply["id"], body)
    REVISIONS.edit(a, reply["id"], edited)
    original_edit = REVISIONS.reconcile(a, reply["id"])["pending"]
    edit_event = bytes(original_edit["state"]["Event"]).hex()
    b.wait(lambda v: (row := REVISIONS.row(v, reply["id"], group))
           and (row.get("version") or {}).get("event") == edit_event, 45)
    REVISIONS.close_editor(a, reply["id"])
    a.click("search-cancel")
    # The outgoing reply remains a typed text target even after its own edit.
    open_search_row(b, reply["id"], edited)
    choose(b, reply["id"])
    b.click("search-back")
    b.click("search-cancel")
    body = "Ответ на отредактированный групповой ответ"
    ROOMS.replace_group_text(b, body)
    nested = ROOMS.group_send(b, group, body, prepared=True)[1]
    assert ROOMS.expect_group(a, group, nested)["reply"]
    SEARCH["await_cut"](a, group, 1)
    page = open_search_row(a, nested["id"], body)
    flow = open_target(a, nested["id"], reply["id"], edited, {"Edit": list(bytes.fromhex(edit_event))},
                       on_card=lambda window: card_history(window, reply["id"], 1))
    assert a.inspect()["search"]["opened"] == nested["id"]
    a.click("search-back")
    assert SEARCH["wait_page"](a, "complete") == page
    a.click("search-cancel")
    fixture.results["room_text_card"] = dict(original=reply, reply=nested, flow=flow)
    page = open_search_row(b, reply["id"], edited)
    assert page["hits"][0]["event"] == reply["id"]
    b.click("search-back")
    assert SEARCH["wait_page"](b, "complete") == page
    b.click("search-cancel")
    fixture.results["card_reopen"]["edited"] = reply["id"]
    fixture.checkpoint()


def load(fixture):
    a, b, c, d = (fixture.start(name) for name in ("A-first", "B-first", "C-first", "D-first"))
    SCOPED["fresh_pair"](a, b, "B", "A")
    SCOPED["fresh_pair"](c, d, "D отдельно", "C отдельно для D")
    b, reply = direct(fixture, a, b)
    group = fixture.create_room(a, b, channel=False)
    channel = fixture.create_room(a, b, channel=True)

    def while_sending(sample):
        if sample == 0:
            fixture.results["navigation_under_load"] = open_target(
                a, reply["event_id"], fixture.results["direct"]["original"]["event_id"],
                fixture.results["direct"]["flow"]["preview"]["text"], "OriginalText", settle_position=True)
            if b.widget("history-return-latest"):
                b.click("history-return-latest")

            def clear_known_unread():
                reading = b.wait(lambda v: (m := v["reading"]["selected"]) and m["cut"] >= 3
                                 and not v["reading"]["pending"], 35)["reading"]["selected"]
                if reading["exact_count"]:
                    b.click("reading-mark")
                b.wait(lambda v: (m := v["reading"]["selected"]) and m["exact_count"] == 0
                       and not m["overflow"] and not v["reading"]["pending"], 35)

            clear_known_unread()
            text = "Проверка хвоста перед замерами ответов"
            ROOMS.stage_load_message(a, text, fixture.out / "load-input-retries.jsonl")
            context = a.inspect()["selected"]
            button = SCOPED["ready_scope_send"](a, context, text)
            SEARCH["command"](a, "click", widget="send", id=button["id"])
            tail = SCOPED["text_row"](b, text)
            b.wait(lambda v: (m := v["reading"]["selected"]) and m["exact_count"] == 1
                   and bytes(m["exact"][0][1]).hex() == tail["event_id"], 40)
            b.click("reading-open")
            b.wait(lambda v: UNREAD["shown"](v, tail["event_id"]) and not v["reading"]["pending"], 35)
            clear_known_unread()
            assert UNREAD["shown"](b.inspect(), tail["event_id"])
            fixture.results["measured_tail"] = tail

    metrics = SCOPED["scope_load"](a, b, c, d, group, channel, fixture.out, before_sample=while_sending)
    fixture.results["load"] = metrics
    assert metrics["samples"] == 62 and metrics["p95_ms"] < 500 and metrics["max_ms"] <= 2000, metrics


def migrate(fixture, previous):
    def open_window(executable, name, directory=None, boundary=None):
        extra = {"KILOGRAM_TEST_REPLIES_INIT_STOP": boundary} if boundary else None
        window = ROOMS.DESKTOP.Window(executable, fixture.out, name, fixture.deadline,
                                     directory=directory, extra_env=extra, background=True)
        fixture.windows.append(window)
        return window

    a, b = (open_window(previous, name) for name in ("PA-old", "PB-old"))
    for window in (a, b):
        window.create()
        assert json.loads((window.home / "setup.json").read_bytes())["version"] == 10
    ROOMS.DESKTOP.pair(a, b, "B", right_label="A")
    a.select("B")
    context = b.select("A")["selected"]
    original = WORKSPACE["original_pair"](a, b, "Оригинал до перехода на профиль v11")
    version_text = "Редакция, сохранённая ещё в профиле v10"
    reveal(a, "revision-actions:" + original["event_id"])
    REVISIONS.edit(a, original["event_id"], version_text)
    revision = REVISIONS.reconcile(a, original["event_id"])
    previous_version = bytes(revision["pending"]["state"]["Event"]).hex()
    REVISIONS.close_editor(a, original["event_id"])
    b.wait(lambda v: (item := REVISIONS.row(v, original["event_id"]))
           and (item.get("version") or {}).get("event") == previous_version, 30)
    SEARCH["await_cut"](b, context, 1)
    b.click("reading-open")
    b.wait(lambda v: UNREAD["shown"](v, original["event_id"]) and not v["reading"]["pending"], 35)
    UNREAD["modeled_observation"](b, True)
    try:
        b.wait(lambda v: (m := v["reading"]["selected"]) and m["anchor"]
               and bytes(m["anchor"]["Direct"]["event"]).hex() == original["event_id"], 35)
    finally:
        UNREAD["modeled_observation"](b, False)
    source = fixture.file(a, "сохранённая-карточка-v10.bin", 16)
    prepared = FILES.sent_file(a, source)
    original_file = FILES.receive(a, b, prepared, [], download=False)
    SEARCH["await_cut"](b, context, 2)
    before_reading = b.inspect()["reading"]["selected"]
    assert bytes(before_reading["anchor"]["Direct"]["event"]).hex() == original["event_id"]
    assert any(bytes(event).hex() == original_file["event_id"] for _, event in before_reading["exact"])
    b.text("composer", "Незавершённый прежний черновик")
    draft = WORKSPACE["saved_direct"](b.wait(lambda v: WORKSPACE["saved_direct"](
        v, context, "Незавершённый прежний черновик"), 35), context, "Незавершённый прежний черновик")
    b.close()
    _, admission = a.send("Ранее отправленный оригинал для mixed-version проверки", settle_draft=True)
    original_pending = SCOPED["sent_original"](a, admission)
    checkpoints = []
    for boundary in ("profile-written", "vault-written"):
        interrupted = open_window(fixture.options.exe, "PB-" + boundary, b.directory, boundary)
        failed = interrupted.wait(lambda view: view["lifecycle"] == "Failed", 75)
        assert "Controlled replies initialization interruption: " + boundary in failed["problem"]
        interrupted.close(expected_failure=True, expected_owner_started=True)
        raw = (b.home / "setup.json").read_bytes()
        header = json.loads(raw)
        assert header["version"] == 11 and not header["replies"]["ready"]
        checkpoints.append(dict(boundary=boundary, pending_sha=hashlib.sha256(raw).hexdigest(),
                                closure=interrupted.closure))
        checkpoints[-1]["old_refusal"] = SCOPED["predecessor_refusal"](
            previous, fixture.out, fixture.deadline, b.directory, fixture.windows, "PB-old-refusal-" + boundary)
    assert checkpoints[0]["pending_sha"] == checkpoints[1]["pending_sha"]
    reader = open_window(fixture.options.exe, "PB-current", b.directory)
    reader.create()
    assert reader.select("A")["selected"] == context
    ready = json.loads((reader.home / "setup.json").read_bytes())
    assert ready["version"] == 11 and ready["replies"]["ready"] and ready["replies"]["token"] == header["replies"]["token"]
    mixed = SCOPED["text_row"](reader, original_pending["text"])
    assert mixed["event_id"] == original_pending["event_id"] and mixed["request_id"] == original_pending["request_id"]
    original_after = SCOPED["text_row"](reader, original["text"])
    assert original_after["event_id"] == original["event_id"] and original_after["version"]["event"] == previous_version
    row = next(item for item in reader.history() if item["event_id"] == original_file["event_id"])
    assert row["attachment"] == original_file["attachment"]
    assert saved(reader, context, draft["text"], None)["revision"] == draft["revision"]
    SEARCH["await_cut"](reader, context)
    after_reading = reader.inspect()["reading"]["selected"]
    for field in ("anchor", "anchor_revision", "binding"):
        assert before_reading[field] == after_reading[field]
    assert all(entry in after_reading["exact"] for entry in before_reading["exact"])
    choose(reader, original["event_id"])
    selected = saved(reader, context, draft["text"], original["event_id"])
    reader.click("send")
    refused = reader.wait(lambda v: any(row["state"] == "Refused" for row in v["send_states"]), 30)
    assert not any(row["text"] == draft["text"] for row in refused["history"])
    assert saved(reader, context, draft["text"], original["event_id"]) == selected
    reader.click("reply-cancel")
    saved(reader, context, draft["text"], None)
    reader.click("send")
    outgoing = SCOPED["text_row"](a, draft["text"])
    same = SCOPED["text_row"](reader, draft["text"])
    assert outgoing["event_id"] == same["event_id"] and outgoing["request_id"] == same["request_id"] and not same["reply"]
    a.close()
    current = open_window(fixture.options.exe, "PA-current", a.directory)
    current.create()
    current.select("B")
    current.live("B")
    reader.live("A")
    choose(reader, original["event_id"])
    body = "Ответ в прежней личной переписке после обновления обоих клиентов"
    reader.text("composer", body)
    saved(reader, context, body, original["event_id"])
    reader.click("send")
    legacy = SCOPED["text_row"](current, body)
    assert legacy["reply"] and legacy["incoming"]
    version = {"Edit": list(bytes.fromhex(previous_version))}
    legacy_flow = open_target(current, legacy["event_id"], original["event_id"], version_text, version)
    legacy_history_only = history_without_composer(
        fixture, current, lambda: open_window(fixture.options.exe, "PA-history-only", a.directory), "B", legacy)
    fixture.results["migration"] = dict(checkpoints=checkpoints, original=original, original_file=original_file,
                                         old_edit=previous_version, same_edit_after_ready=original_after["version"],
                                         pending=original_pending, mixed=mixed, draft=draft, reading=before_reading,
                                         reading_after=after_reading, old_capability_refusal=True, plain_after_refusal=same,
                                         legacy_reply=legacy, legacy_flow=legacy_flow, history_only=legacy_history_only)
    fixture.checkpoint()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--exe", type=Path, required=True)
    parser.add_argument("--evidence", type=Path, required=True)
    parser.add_argument("--seconds", type=int, required=True)
    parser.add_argument("--background", action="store_true", required=True)
    case = parser.add_mutually_exclusive_group()
    case.add_argument("--previous", type=Path)
    case.add_argument("--load", action="store_true")
    case.add_argument("--only", choices=("direct", "rooms", "cards", "room-revision", "room-export"))
    fixture = SEARCH["Fixture"](parser.parse_args())
    fixture.report = "message-replies-result.json"
    primary = None
    try:
        if fixture.options.previous:
            migrate(fixture, fixture.options.previous)
        elif fixture.options.load:
            load(fixture)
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
        fixture.results["cleanup_errors"] = cleanup
        fixture.results["passed"] = primary is None and not cleanup
        fixture.checkpoint()
        if primary is None:
            assert not cleanup, cleanup


if __name__ == "__main__":
    main()
