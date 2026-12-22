"""Disposable offscreen notification qualification. The modeled sink never calls Windows."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import runpy
import time


ROOT = Path(__file__).parent
SEARCH = runpy.run_path(str(ROOT / "test-peer-chat-local-search.py"))
ROOMS = SEARCH["ROOMS"]
SCOPED = SEARCH["SCOPED"]


def settings(window, enabled=True):
    window.click("notification-settings")
    window.ready_widget("notification-enabled", 25)
    if window.inspect()["notifications"]["enabled"] != enabled:
        window.click("notification-enabled")
    window.wait(lambda view: view["notifications"]["enabled"] == enabled, 25)
    window.click("notification-settings-close")


def notification(window, action, **fields):
    return window.command("notification", command={"action": action, **fields})


def exact_record(window, event, outcome):
    final = window.wait(lambda view: any(row["event"] == event and row["outcome"] == outcome
                        and row["unix_ns"] > 0 for row in view["notifications"]["records"]), 20)
    return next(row for row in final["notifications"]["records"] if row["event"] == event)


def toggle_mute(window):
    window.click("notification-settings")
    shown = window.ready_widget("notification-mute", 25)
    window.click("notification-mute")
    window.wait(lambda _: (button := window.widget("notification-mute"))
                and button["enabled"] and button["id"] != shown["id"], 15)
    committed = window.widget("notification-mute")["id"]
    window.click("notification-settings-close")
    return {"before": shown["id"], "committed": committed}


def basic(fixture):
    a, b = [fixture.start(name) for name in ("A-first", "B-first")]
    ROOMS.DESKTOP.pair(a, b, "B", right_label="A")
    a.select("B")
    b.select("A")
    baseline = b.wait(lambda v: v.get("notifications", {}).get("enabled") is False, 25)
    assert baseline["notifications"]["attempts"] == 0
    _, off_send = a.send("Поступление при выключенных уведомлениях", settle_draft=True)
    assert off_send is not None
    off = SCOPED["text_row"](b, "Поступление при выключенных уведомлениях")
    assert b.inspect()["notifications"]["attempts"] == 0
    settings(b)
    draft = "Сохранённый черновик возле уведомления"
    b.stage(draft)
    saved = b.wait(lambda view: next((row for row in view["drafts"] if row["text"] == draft and row["saved"]), None), 25)
    prior = next(row for row in saved["drafts"] if row["text"] == draft)
    b.click("search-open-panel")
    body = "Точный оригинал в карточке уведомления"
    a.send(body, settle_draft=True)
    incoming = SCOPED["text_row"](b, body)
    attempt = exact_record(b, incoming["event_id"], "accepted")
    notification(b, "activate")
    blocked = b.wait(lambda view: view["notifications"]["pending"] and view["search"]["open"], 10)
    assert blocked["notifications"]["open"] is None
    b.click("search-cancel")
    b.click("notification-pending-open")
    opened = b.wait(lambda view: view["notifications"]["open"] == incoming["event_id"]
                    and view["notifications"]["body"] == {"Text": body}, 15)
    assert b.widget("notification-card-body")["eligible_center"]
    card = b.screenshot()
    revisions = SEARCH["REVISIONS"]
    edited = "Текущая редакция в открытой карточке"
    revisions.edit(a, incoming["event_id"], edited)
    edit = revisions.reconcile(a, incoming["event_id"])
    revisions.close_editor(a, incoming["event_id"])
    b.wait(lambda view: view["notifications"]["open"] == incoming["event_id"]
           and view["notifications"]["body"] == {"Text": edited}, 35)
    edited_card = b.screenshot()
    retraction = revisions.retract(a, incoming["event_id"])
    revisions.close_editor(a, incoming["event_id"])
    b.wait(lambda view: view["notifications"]["open"] == incoming["event_id"]
           and view["notifications"]["body"] == "Retracted", 35)
    retracted_card = b.screenshot()
    b.click("notification-back")
    restored = b.wait(lambda view: view["notifications"]["open"] is None and not view["search"]["open"], 10)
    assert restored["owner"] == opened["owner"] == blocked["owner"]
    assert restored["selected"] == saved["selected"]
    assert next(row for row in restored["drafts"] if row["text"] == draft) == prior
    notification(b, "activate")
    b.ready_widget("notification-status", 10)
    seq = b.wait(lambda view: b.widget("notification-card-body") is None and view["notifications"]["open"] is None, 10)
    assert sum(row["event"] == incoming["event_id"] for row in seq["notifications"]["records"]) == 1
    c = fixture.start("C-first")
    SCOPED["fresh_pair"](b, c, "Другой источник", "B")
    c.select("B")
    notification(b, "set", foreground=False, outcome=2)
    unknown_body = "Доставка сообщения при неизвестном результате Show"
    c.send(unknown_body, settle_draft=True)
    b.select("Другой источник")
    unknown = SCOPED["text_row"](b, unknown_body)
    dropped = exact_record(b, unknown["event_id"], "unknown")
    assert b.inspect()["notifications"]["attempts"] == 2
    b.close()
    b = fixture.start("B-reopen")
    restored = b.wait(lambda view: view.get("notifications", {}).get("enabled") is True, 25)
    assert restored["notifications"]["attempts"] == 0
    b.select("A")
    retract = bytes(retraction["pending"]["state"]["Event"]).hex()
    b.wait(lambda view: any(row["event_id"] == incoming["event_id"] and row.get("version")
           and row["version"]["retracted"] and row["version"]["event"] == retract for row in view["history"]), 30)
    b.wait(lambda view: any(row["text"] == draft and row["saved"] for row in view["drafts"]), 20)
    a.select("B")
    attachments = SEARCH["FILES"]
    source = attachments.fixture(a, "вложение-из-уведомления.bin")
    SEARCH["ROOM_FILES"].patterned(source, 32719, 53)
    attached = attachments.receive(a, b, attachments.sent_file(a, source), [], download=False)
    file_record = exact_record(b, attached["event_id"], "accepted")
    notification(b, "activate")
    file_card = b.wait(lambda view: view["notifications"]["open"] == attached["event_id"]
                       and view["notifications"]["body"] == {"File": {"name": source.name, "size": 32719}}, 15)
    # A received original can have no copy record until an explicit download.
    # Either representation must remain free of partial or verified copy data.
    assert all(row["state"] == "available" for row in file_card.get("files", [])
               if row["event"] == attached["event_id"])
    file_capture = b.screenshot()
    b.click("notification-back")
    returned = b.inspect()
    assert all(row["state"] == "available" for row in returned.get("files", [])
               if row["event"] == attached["event_id"])
    selected = b.select("Другой источник")["selected"]
    reader = b.wait(lambda view: view["selected"] == selected and view["reading"]["selected"]
                    and not view["reading"]["pending"], 35)
    if b.widget("history-return-latest"):
        b.click("history-return-latest")
    notification(b, "set", foreground=True, outcome=0)
    if reader["reading"]["selected"]["exact_count"]:
        b.click("reading-mark")
    baseline = b.wait(lambda view: (shown := view["reading"]["selected"]) and shown["exact_count"] == 0
                      and not view["reading"]["pending"], 35)
    unread = SEARCH["UNREAD"]
    unread["modeled_observation"](b, True)
    visible_body = "Показанная строка в активном окне"
    watch = SEARCH["REVISIONS"].watch(b, visible_body)
    c.send(visible_body, settle_draft=True)
    rendered, event = SEARCH["REVISIONS"].render(b, watch)
    b.wait(lambda view: (summary := view["reading"]["selected"])
           and summary["cut"] > baseline["reading"]["selected"]["cut"]
           and summary["exact_count"] == 0 and not view["reading"]["pending"], 35)
    time.sleep(0.9)  # Observe past the fixed coalescing window; this is outside the load gate.
    suppressed = b.inspect()["notifications"]
    assert suppressed["attempts"] == 1 and all(row["event"] != event for row in suppressed["records"])
    unread["modeled_observation"](b, False)
    fixture.results["basic"] = dict(off=off, original=incoming, attempt=attempt, pending=blocked,
                                    opened=opened["notifications"], screenshot=card, restored_draft=prior,
                                    unknown=unknown, unknown_attempt=dropped, file=file_record,
                                    file_body=file_card["notifications"]["body"], file_screenshot=file_capture,
                                    edit_event=edit["pending"]["state"]["Event"], retraction=retract,
                                    edited_card=edited_card, retracted_card=retracted_card,
                                    modeled_foreground=dict(event=event, rendered=rendered, attempts=suppressed["attempts"]))

    notification(b, "set", foreground=False, outcome=0)
    mute = toggle_mute(b)
    b.close()
    b = fixture.start("B-mute-reopen")
    assert b.select("Другой источник")["selected"] == selected
    ready = b.wait(lambda view: view.get("notifications", {}).get("enabled") is True, 25)
    assert ready["notifications"]["attempts"] == 0
    c.select("B")
    muted_body = "Контекстное сообщение после повторного открытия с выключенным показом"
    _, sent = c.send(muted_body, settle_draft=True)
    muted = SCOPED["text_row"](b, muted_body)
    assert muted["event_id"] == SCOPED["sent_original"](c, sent)["event_id"]
    time.sleep(0.9)  # Observe through the fixed polling/coalescing windows, outside Load.
    assert b.inspect()["notifications"]["attempts"] == 0
    unmute = toggle_mute(b)
    time.sleep(0.9)  # Let the Host reattach after the committed settings revision.
    ready_body = "Контекстное сообщение после включения показа"
    _, sent = c.send(ready_body, settle_draft=True)
    readable = SCOPED["text_row"](b, ready_body)
    assert readable["event_id"] == SCOPED["sent_original"](c, sent)["event_id"]
    attempt = exact_record(b, readable["event_id"], "accepted")
    assert b.inspect()["notifications"]["records"] == [attempt]
    fixture.results["mute"] = dict(context=selected, mute=mute, muted=muted,
                                   unmute=unmute, followed_by=readable, attempt=attempt)


def workspace(fixture):
    images = runpy.run_path(str(ROOT / "test-peer-chat-image-viewing.py"))
    forwards = runpy.run_path(str(ROOT / "test-peer-chat-message-forwarding.py"))
    replies = forwards["REPLIES"]
    revisions = SEARCH["REVISIONS"]
    attachments = SEARCH["FILES"]
    a, b = [fixture.start(name) for name in ("A-first", "B-first")]
    ROOMS.DESKTOP.pair(a, b, "B", right_label="A")
    a.select("B")
    context = b.select("A")["selected"]
    _, sent = b.send("Собственный текст для отдельного редактора", settle_draft=True)
    own = SCOPED["sent_original"](b, sent)
    file = images["pattern"](a, "изображение-из-уведомлений.png")
    row = attachments.receive(a, b, attachments.sent_file(a, file), [])
    images["verified_direct"](b, row)
    replies["choose"](b, row["event_id"])
    draft = "Сохранённый ответ рядом с другими действиями"
    b.stage(draft)
    prior = replies["saved"](b, context, draft, row["event_id"])
    settings(b)
    last_attempt = 0
    results = []

    def activate(label, shown_tag, finish, protected=None):
        nonlocal last_attempt
        # All four probes use the same conversation. Respect the ordinary
        # five-second rate window, independently of any delivery or load timing.
        delay = (last_attempt + 5_200_000_000 - time.time_ns()) / 1e9
        if delay > 0:
            time.sleep(delay)
        body = f"Сообщение при открытом действии «{label}»"
        b.ready_widget(shown_tag)
        a.send(body, settle_draft=True)
        actual = SCOPED["text_row"](b, body)
        attempt = exact_record(b, actual["event_id"], "accepted")
        last_attempt = attempt["unix_ns"]
        notification(b, "activate")
        pending = b.wait(lambda v: v["notifications"]["pending"] and b.widget(shown_tag) is not None, 12)
        assert pending["selected"] == context and pending["notifications"]["open"] is None
        assert prior in pending["drafts"]
        if protected is not None:
            assert protected(pending)
        finish()
        b.click("notification-pending-open")
        card = b.wait(lambda v: v["notifications"]["open"] == actual["event_id"]
                      and v["notifications"]["body"] == {"Text": body}, 15)
        assert card["owner"] == pending["owner"]
        b.click("notification-back")
        restored = b.wait(lambda v: v["selected"] == context and v["notifications"]["open"] is None, 15)
        assert prior in restored["drafts"]
        results.append(dict(surface=label, event=actual["event_id"], attempt=attempt, confirmed_draft=prior))
        fixture.results["workspace"] = results
        fixture.checkpoint()

    destination = attachments.fixture(b, "уже-существующая.png")
    original = b"Pre-existing bytes reserved for the explicit choice"
    destination.write_bytes(original)
    replies["reveal"](b, "file-save:" + row["event_id"])
    attachments.export(b, row, destination.name)
    activate("Подтверждение замены", "file-keep", lambda: b.click("file-keep"),
             lambda _view: destination.read_bytes() == original)
    assert destination.read_bytes() == original

    tag = "image-open:" + row["event_id"]
    replies["reveal"](b, tag)
    b.click(tag)
    activate("Просмотр изображения", "image-pixels", lambda: b.click("image-back"))

    menu = "revision-actions:" + own["event_id"]
    replies["reveal"](b, menu)
    b.click(menu)
    b.click("revision-edit:" + own["event_id"])
    edit = "Текст отдельного редактора"
    revisions.replace_editor(b, edit)
    before = revisions.slot(b.wait(lambda v: (slot := revisions.slot(v, own["event_id"]))
                                   and slot["text"] == edit, 30), own["event_id"])
    activate("Редактор исходного сообщения", "revision-close", lambda: revisions.close_editor(b, own["event_id"]),
             lambda view: revisions.slot(view, own["event_id"]) == before)

    recipient = "Личная · A · переписка 1"
    prepared = forwards["choose"](b, row["event_id"], recipient)
    def cancel():
        b.click("forward-cancel")
        forwards["forward_state"](b, "empty")
        b.click("forward-back")
    activate("Подтверждение пересылки", "forward-cancel", cancel,
             lambda view: (view["forward"]["status"] or {}).get("request") == prepared["request"])


def adapter_boundaries(fixture):
    a, b = [fixture.start(name) for name in ("A-first", "B-first")]
    ROOMS.DESKTOP.pair(a, b, "B", right_label="A")
    a.select("B")
    b.select("A")
    settings(b)
    evidence = fixture.results["adapter"] = {}
    draft = "Сохранённый черновик при задержке адаптера"
    b.stage(draft)
    b.wait(lambda v: any(d["text"] == draft and d["saved"] for d in v["drafts"]), 30)
    b.close()

    def received(window, body):
        _, sent = a.send(body, settle_draft=True)
        row = SCOPED["text_row"](window, body)
        exact = SCOPED["sent_original"](a, sent)
        assert (row["request_id"], row["event_id"]) == (exact["request_id"], exact["event_id"])
        return row

    files = SEARCH["FILES"]

    def file_roundtrip(window, label):
        source = files.fixture(a, f"проверка-{label}.bin")
        SEARCH["ROOM_FILES"].patterned(source, 32719, 97)
        row = files.receive(a, window, files.sent_file(a, source), [], download=False)
        download = "file-download:" + row["event_id"]
        widget = window.widget(download)
        if not (widget and widget["eligible_center"]) and window.widget("history-return-latest"):
            window.click("history-return-latest")
        window.click(download)
        files.wait_save(window, row)
        export_name = f"сохранён-{label}.bin"
        saved = files.fixture(window, export_name)
        files.export(window, row, export_name)
        window.wait(lambda _: saved.is_file(), 30)
        return dict(event=row["event_id"], request=row["request_id"], proof=files.same_file(source, saved))

    probe_dir = fixture.out / "B"
    probe = ROOMS.DESKTOP.Window(fixture.options.exe, fixture.out, "B-probe", fixture.deadline,
        directory=probe_dir, extra_env={"KILOGRAM_GUI_TEST_NOTIFICATIONS": "held-probe"}, background=True)
    fixture.windows.append(probe)
    probe.create()
    probe.select("A")
    view = probe.wait(lambda v: v["notifications"] and v["notifications"]["availability"] == "failed"
                      and any(d["text"] == draft and d["saved"] for d in v["drafts"]), 30)
    assert (probe_dir / "notification-probe-entered").is_file()
    assert not (probe_dir / "notification-probe-returned").exists()
    probe_original = received(probe, "Ordinary original while startup probe is held")
    probe_file = file_roundtrip(probe, "probe")
    assert not (probe_dir / "notification-probe-returned").exists()
    (probe_dir / "notification-probe-release").write_bytes(b"release")
    probe.wait(lambda _: (probe_dir / "notification-probe-returned").is_file(), 8)
    after_probe = received(probe, "Ordinary original after the isolated startup probe returns")
    time.sleep(0.9)
    late_view = probe.inspect()
    assert late_view["owner"] == view["owner"] and late_view["notifications"]["availability"] == "failed"
    assert late_view["notifications"]["attempts"] == 0 and not late_view["notifications"]["open"]
    evidence["startup"] = dict(owner=view["owner"], original=probe_original, file=probe_file,
                               successor=after_probe, late=late_view["notifications"])
    probe.close()

    b = fixture.start("B-adapter")
    b.select("A")
    b.wait(lambda v: v["notifications"] and v["notifications"]["availability"] == "available", 20)
    b.click("notification-settings")
    tags = ["notification-privacy", "notification-lifetime", "notification-enabled"]
    ordinary = SEARCH["WORKSPACE"]["snap"](b, tags)
    SEARCH["command"](b, "narrow-workspace")
    b.wait(lambda _: b.ready_widget("notification-enabled", 3), 15)
    narrow = SEARCH["WORKSPACE"]["snap"](b, tags)
    assert ordinary["render"]["size"] != narrow["render"]["size"] and min(narrow["render"]["size"]) >= 500
    before = b.inspect()["notifications"]["settings_revision"]
    notification(b, "hold-reply", kind="settings")
    b.click("notification-sound")
    pending = b.wait(lambda v: v["notifications"]["held_reply"] == "settings"
                     and v["notifications"]["settings_pending"], 15)["notifications"]
    assert pending["settings_revision"] == before
    b.click("notification-settings-close")
    assert any(d["text"] == draft and d["saved"] for d in b.inspect()["drafts"])
    notification(b, "hold-reply", kind=None)
    confirmed = b.wait(lambda v: not v["notifications"]["settings_pending"]
                      and v["notifications"]["settings_revision"] == before + 1, 15)["notifications"]
    assert not confirmed["settings_refused"]
    evidence["settings"] = dict(ordinary=ordinary, narrow=narrow, pending=pending, confirmed=confirmed)

    first = received(b, "Actual Owner Open response held on the Port")
    exact_record(b, first["event_id"], "accepted")
    notification(b, "hold-reply", kind="open")
    notification(b, "activate")
    held = b.wait(lambda v: v["notifications"]["held_reply"] == "open" and v["notifications"]["navigation_pending"], 15)
    assert held["notifications"]["open"] is None
    b.click("notification-back")
    notification(b, "hold-reply", kind=None)
    notification(b, "activate")
    rejected = b.wait(lambda _: b.widget("notification-status") is not None, 18)
    assert not rejected["notifications"]["open"] and any(d["text"] == draft and d["saved"] for d in rejected["drafts"])
    evidence["cancel"] = dict(original=first, pending=held["notifications"], after=rejected["notifications"])

    time.sleep(5.1)  # The existing per-conversation notification rate window.
    notification(b, "hold-show", held=True)
    stalled = received(b, "Original that enters controlled Show and returns late")
    b.wait(lambda v: v["notifications"]["attempts"] == 2 and v["notifications"]["completed"] == 1, 15)
    failed = b.wait(lambda v: v["notifications"]["availability"] == "failed"
                    and v["notifications"]["outcome"] == "unknown", 12)
    assert failed["notifications"]["completed"] == 1
    progressed = file_roundtrip(b, "show")
    assert b.inspect()["notifications"]["completed"] == 1
    settings(b, False)
    notification(b, "hold-show", held=False)
    late_show = b.wait(lambda v: v["notifications"]["completed"] == 2, 15)["notifications"]
    assert late_show["availability"] == "failed" and late_show["outcome"] == "unknown"
    notification(b, "activate")
    settings(b, True)
    successor = received(b, "Ordinary original after the isolated worker returns")
    time.sleep(0.9)
    after = b.inspect()["notifications"]
    assert after["enabled"] and after["availability"] == "failed"
    assert after["attempts"] == 2 and after["open"] is None
    evidence["show_timeout"] = dict(original=stalled, pause=failed["notifications"], late=late_show,
                                    file=progressed, successor=successor, after=after)
    b.close()

    b = fixture.start("B-stuck-close")
    b.select("A")
    settings(b)
    notification(b, "hold-show", held=True)
    closing = received(b, "New original for deliberately withheld adapter cleanup")
    b.wait(lambda v: v["notifications"]["attempts"] == 1 and v["notifications"]["completed"] == 0, 15)
    b.close(expected_notification_cleanup=True)
    evidence["expected_cleanup_failure"] = dict(event=closing["event_id"], closure=b.closure)
    b = fixture.start("B-clean-reopen")
    b.select("A")
    last = b.wait(lambda v: any(d["text"] == draft and d["saved"] for d in v["drafts"])
                  and bool(v["history"]), 30)
    restored = next(row for row in b.history() if row["event_id"] == closing["event_id"])
    assert restored["request_id"] == closing["request_id"] and restored["text"] == closing["text"]
    assert last["notifications"]["attempts"] == 0
    evidence["reopen"] = dict(owner=last["owner"], event=closing["event_id"],
                             restored_draft=next(d for d in last["drafts"] if d["text"] == draft))


def load(fixture):
    a, b, c, d = [fixture.start(name) for name in ("A-first", "B-first", "C-first", "D-first")]
    SCOPED["fresh_pair"](a, b, "B", "A")
    SCOPED["fresh_pair"](c, d, "D отдельно", "C отдельно для D")
    SCOPED["fresh_pair"](a, c, "C входящие", "A для C")
    group = fixture.create_room(a, b, channel=False)
    channel = fixture.create_room(a, b, channel=True)
    a.select("B")
    b.select("A")
    settings(a)
    expected_owner = a.inspect()["owner"]
    source = {}
    observed = {}
    timings = []
    sender_views = {}

    def settle_receiver():
        reading = b.wait(lambda view: view["selected"] and view["reading"]["selected"]
                         and not view["reading"]["pending"], 35)["reading"]["selected"]
        if reading["exact_count"]:
            b.click("reading-mark")
        b.wait(lambda view: (shown := view["reading"]["selected"]) and shown["exact_count"] == 0
               and not view["reading"]["pending"], 35)
        if b.widget("history-return-latest"):
            b.click("history-return-latest")
        body = "Открываю конец переписки перед замерами уведомлений"
        a.send(body, settle_draft=True)
        tail = SCOPED["text_row"](b, body)
        b.wait(lambda view: (shown := view["reading"]["selected"]) and shown["exact_count"] == 1
               and bytes(shown["exact"][0][1]).hex() == tail["event_id"], 40)
        b.click("reading-open")
        shown = SEARCH["UNREAD"]["shown"]
        b.wait(lambda view: shown(view, tail["event_id"]) and not view["reading"]["pending"], 35)
        b.click("reading-mark")
        b.wait(lambda view: (summary := view["reading"]["selected"]) and summary["exact_count"] == 0
               and not view["reading"]["pending"] and shown(view, tail["event_id"]), 35)
        fixture.results["measured_tail"] = tail

    def before(sample):
        if sample == 0:
            settle_receiver()
        if sample not in {2, 28, 48}:
            return
        c.select("A для C")
        body = f"Входящее уведомление при передаче файлов {sample:03d}"
        context = c.inspect()["selected"]
        ROOMS.stage_load_message(c, body, fixture.out / "incoming-input-retries.jsonl")
        button = SCOPED["ready_scope_send"](c, context, body)
        start = time.time_ns()
        seq = c.command("click", widget="send", id=button["id"])
        _, frame = c.until(lambda event: event["kind"] == "frame" and event["seq"] == seq)
        sent = next(item for item in frame["view"]["send_states"] if item["context"] == context)
        source[sample] = dict(start=start, source_owner=frame["view"]["owner"], request=sent["request_id"],
                              body=body, source_context=context, pointer=seq)
        accepted = c.wait(lambda view: any(item["request_id"] == sent["request_id"] and item["context"] == context
                          and item["text"] == body and item["event_id"] and item["state"] == "Materialized"
                          for item in view["pending"]), 40)
        source[sample]["materialized"] = next(item["event_id"] for item in accepted["pending"]
                                               if item["request_id"] == sent["request_id"])
        c.select("D отдельно")

    def observe_sender(sample, _tick, frame, _copies):
        view = frame["view"]
        assert view["owner"] == expected_owner
        assert view["selected"]
        for item in view["notifications"]["records"]:
            observed.setdefault(item["event"], item)
        sender_views[sample] = view["owner"]

    def observe_progress(sample):
        timings.append(dict(sample=sample["sample"], unix_ns=time.time_ns(), parts=sample["parts"],
                            sender_seq=sample["sender_seq"], owner=sender_views.pop(sample["sample"]),
                            desktop_pid=a.process.pid))

    metrics = SCOPED["scope_load"](a, b, c, d, group, channel, fixture.out,
                                  before_sample=before, after_send=observe_sender, after_sample=observe_progress)
    fixture.results["load"] = metrics
    a.select("C входящие")
    joined = []
    for sample, pending in source.items():
        incoming = SCOPED["text_row"](a, pending["body"])
        assert incoming["request_id"] == pending["request"] and incoming["event_id"] == pending["materialized"]
        attempt = observed[incoming["event_id"]]
        assert attempt["outcome"] == "accepted" and attempt["unix_ns"] >= pending["start"]
        before = next(item for item in reversed(timings) if item["unix_ns"] < pending["start"])
        after = next(item for item in timings if item["unix_ns"] >= attempt["unix_ns"])
        assert before["owner"] == after["owner"] == expected_owner
        assert all(0 < initial < final < 512 for initial, final in zip(before["parts"], after["parts"]))
        joined.append(dict(source=pending, incoming=incoming, modeled_attempt=attempt, before=before, after=after))
    fixture.results["same_owner"] = joined
    assert len(joined) == 3 and metrics["samples"] == 62 and metrics["p95_ms"] < 500 and metrics["max_ms"] <= 2000


def migrate(fixture, previous):
    def open_window(executable, name, directory=None, boundary=None):
        controls = {"KILOGRAM_TEST_NOTIFICATIONS_INIT_STOP": boundary} if boundary else None
        window = ROOMS.DESKTOP.Window(executable, fixture.out, name, fixture.deadline,
                                     directory=directory, extra_env=controls, background=True)
        fixture.windows.append(window)
        return window

    a, b = [open_window(previous, name) for name in ("PA-v13", "PB-v13")]
    for window in (a, b):
        window.create()
        header = json.loads((window.home / "setup.json").read_bytes())
        assert header["version"] == 13 and header["forwarding"]["ready"]
    ROOMS.DESKTOP.pair(a, b, "B", right_label="A")
    a.select("B")
    context = b.select("A")["selected"]
    original = SEARCH["WORKSPACE"]["original_pair"](a, b, "Исходная история профиля версии 13")
    draft = "Сохранённый черновик версии 13"
    b.stage(draft)
    def saved(view):
        return next((row for row in view["drafts"] if row["context"] == context
                     and row["text"] == draft and row["saved"]), None)
    prior = saved(b.wait(saved, 25))
    b.close()
    checkpoints = []
    for boundary in ("profile-written", "vault-written"):
        stop = open_window(fixture.options.exe, "PB-" + boundary, b.directory, boundary)
        failure = stop.wait(lambda view: view["lifecycle"] == "Failed", 75)
        assert "Controlled notifications initialization interruption: " + boundary in failure["problem"], failure
        stop.close(expected_failure=True, expected_owner_started=True)
        raw = (b.home / "setup.json").read_bytes()
        header = json.loads(raw)
        assert header["version"] == 14 and not header["notifications"]["ready"]
        refusal = SCOPED["predecessor_refusal"](previous, fixture.out, fixture.deadline, b.directory,
                                               fixture.windows, "PB-predecessor-" + boundary)
        checkpoints.append(dict(boundary=boundary, pending_sha=hashlib.sha256(raw).hexdigest(),
                                refusal=refusal, closure=stop.closure))
        fixture.results["checkpoints"] = checkpoints
        fixture.checkpoint()
    assert checkpoints[0]["pending_sha"] == checkpoints[1]["pending_sha"]
    current = open_window(fixture.options.exe, "PB-current", b.directory)
    current.create()
    assert current.select("A")["selected"] == context
    assert saved(current.wait(saved, 25)) == prior
    ready = json.loads((current.home / "setup.json").read_bytes())
    assert ready["notifications"] == {**header["notifications"], "ready": True}
    assert SCOPED["text_row"](current, original["text"])["event_id"] == original["event_id"]
    view = current.wait(lambda view: view.get("notifications", {}).get("enabled") is False, 25)
    assert view["notifications"]["attempts"] == 0
    body = "После профиля 13, без запуска уведомлений"
    a.send(body, settle_draft=True)
    successor = SCOPED["text_row"](current, body)
    fixture.results["migration"] = dict(original=original, successor=successor, draft=prior, ready=ready["notifications"])


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--exe", type=Path, required=True)
    parser.add_argument("--evidence", type=Path, required=True)
    parser.add_argument("--seconds", type=int, required=True)
    parser.add_argument("--background", action="store_true", required=True)
    mode = parser.add_mutually_exclusive_group()
    mode.add_argument("--load", action="store_true")
    mode.add_argument("--workspace", action="store_true")
    mode.add_argument("--adapter", action="store_true")
    mode.add_argument("--previous", type=Path)
    options = parser.parse_args()
    os.environ["KILOGRAM_GUI_TEST_NOTIFICATIONS"] = "1"
    fixture = SEARCH["Fixture"](options)
    fixture.report = "notifications-result.json"
    fixture.results["modeled_sink"] = True
    primary = None
    try:
        if options.previous:
            migrate(fixture, options.previous)
        elif options.load:
            load(fixture)
        elif options.workspace:
            workspace(fixture)
        elif options.adapter:
            adapter_boundaries(fixture)
        else:
            basic(fixture)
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
