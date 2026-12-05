"""Disposable offscreen desktop evidence for signed message revisions."""

import argparse
from concurrent.futures import ThreadPoolExecutor
import importlib.util
import json
import math
from pathlib import Path
import time
import traceback


def load_channel_driver():
    path = Path(__file__).with_name("test-peer-chat-channels.py")
    spec = importlib.util.spec_from_file_location("peer_chat_revision_channels", path)
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


CHANNELS = load_channel_driver()
GROUPS = CHANNELS.GROUPS
GROUP_FILES = CHANNELS.GROUP_FILES
FILES = CHANNELS.FILES
DESKTOP = CHANNELS.DESKTOP


def slot(view, event):
    return next((row for row in view.get("revision_slots", []) if row["event"] == event), None)


def row(view, event, context=None):
    if context is None:
        return next((item for item in view["history"] if item["event_id"] == event), None)
    page = (view.get("groups") or {}).get("page") or {}
    return next((item for item in page.get("rows", []) if page["id"] == context and item["id"] == event), None)


def replace_editor(window, text):
    window.click("revision-editor")
    widget = window.ready_widget("revision-editor")
    request = window.command("text", widget="revision-editor", id=widget["id"], text=text, replace=True)
    window.until(lambda event: event["kind"] == "frame" and event["seq"] == request)


def get_original(window, event):
    view = window.wait(lambda view: (saved := slot(view, event)) and saved["pending"] is not None, 25)
    original = slot(view, event)["pending"]
    assert original["request"] != [0]*16
    return original


def edit(window, event, text):
    window.click("revision-edit:" + event)
    window.wait(lambda view: slot(view, event) is not None, 25)
    replace_editor(window, text)
    window.wait(lambda view: (saved := slot(view, event)) and saved["text"] == text, 25)
    window.click("revision-submit")
    return get_original(window, event)


def reconcile(window, event):
    cutoff = min(window.deadline - 20, time.perf_counter() + 40)
    next_check = time.perf_counter() + 1.0
    while time.perf_counter() < cutoff:
        view = window.inspect()
        saved = slot(view, event)
        if saved and saved["pending"]:
            state = saved["pending"]["state"]
            if isinstance(state, dict) and "Event" in state:
                return saved
            if state in ("Absent", "Terminal"):
                raise RuntimeError(f"Revision {event} ended in {state}: {view.get('revision_notice')}")
        widget = window.widget("revision-inspect")
        # A group or channel operation returns its EventId directly. Only the
        # personal queue and the deliberately lost personal reply need a check.
        if (view["group_selection"] is None and time.perf_counter() >= next_check
                and widget and widget["enabled"] and widget["eligible_center"]):
            request = window.command("click", widget="revision-inspect", id=widget["id"])
            window.until(lambda event: event["kind"] == "frame" and event["seq"] == request)
            next_check = time.perf_counter() + 2.0
        time.sleep(.15)
    raise RuntimeError(f"Revision {event} has no immutable EventId: {window.inspect().get('revision_notice')}")


def close_editor(window, event):
    window.click("revision-close")
    window.wait(lambda view: slot(view, event) is None, 20)


def retry_original(window, event, request):
    window.click("revision-retry")
    window.wait(lambda view: (saved := slot(view, event)) and saved["pending"]["request"] == request
                and saved["pending"]["state"] != "Absent", 35)
    accepted = reconcile(window, event)
    assert accepted["pending"]["request"] == request
    return accepted


def group_current(window, group, event, text=None, retracted=False):
    def applicable(view):
        found = row(view, event, group)
        version = found and found.get("version")
        return version and version["retracted"] == retracted and version.get("text") == text

    return row(window.wait(applicable, 45), event, group)["version"]


def wait_predecessor(window, event, revision, context=None):
    def shown(view):
        item = row(view, event, context)
        if context is None:
            return (item and (item.get("version") or {}).get("event") == revision
                    and window.widget("revision-actions:" + event))
        target = item and item.get("edit")
        return target and bytes(target["predecessor"]).hex() == revision

    window.wait(shown, 30)


def open_room(window, room):
    view = GROUPS.open_group(window, room)
    if view.get("problem") == "Представление занято":
        # A contended view refresh can leave a notice over the already opened
        # room. Acknowledge it only for this exact read-only selection.
        assert view["group_selection"] == room and GROUPS.page(view, room)
        with (window.out / "revision-selection-notices.jsonl").open("a", encoding="utf-8") as log:
            log.write(json.dumps({"actor":window.name, "room":room, "notice":view["problem"]},ensure_ascii=False)+"\n")
        window.click("problem-ack")
        view = window.wait(lambda view: view["group_selection"] == room and not view.get("problem"), 10)
    return view


def invite_reader(creator, candidate, room, label, size, continuing):
    current = creator.inspect()
    assert GROUPS.group(current, room)["is_creator"] and current["group_selection"] == room
    relationship = next(contact["relationship"] for contact in current["contacts"] if contact["label"] == label)
    action = "group-invite:" + relationship
    if not creator.widget(action):
        creator.click("group-invite-list")
    creator.click(action)
    GROUPS.wait_group(candidate, room, "Invited")
    open_room(candidate, room)
    candidate.click("group-accept")
    for window in (creator, candidate, *continuing):
        GROUPS.wait_group(window, room, "Active", size)


def watch(window, text):
    request = window.command("watch", text=text)
    window.until(lambda event: event["kind"] == "watching" and event["seq"] == request)
    return request


def render(window, request):
    at, event = window.until(lambda value: value["kind"] == "render" and value["seq"] == request, 50)
    assert event["witness"]["passed"]
    return at, event["witness"]["event_id"]


def send_protected_text(window, text, prepared=False):
    if not prepared:
        window.stage(text)
    before = window.wait(lambda view: any(slot["context"] == view["selected"] and slot["saved"]
                                         and slot["text"] == text for slot in view["drafts"]), 15)
    context = before["selected"]
    def fingerprint(view):
        saved = next((slot for slot in view["drafts"] if slot["context"] == context), None)
        return (view["selected"], saved, {item["request_id"] for item in view["pending"]},
                {item["event_id"] for item in view["history"]})

    original = fingerprint(before)
    for attempt in range(2):
        button = window.ready_widget("send", 15)
        seq = window.command("click", widget="send", id=button["id"])
        _, release = window.until(lambda event: event["kind"] == "frame" and event["seq"] == seq)
        shown = next((widget for widget in release["widgets"] if widget["tag"] == "send"), None)
        if shown and shown["clicked"]:
            return
        current = window.inspect()
        if fingerprint(current) != original:
            # A changed operation may be admitted. Check for delivery without
            # issuing another send against that protected draft.
            return
        assert shown and not current.get("problem") and attempt == 0, "Modeled Send gesture did not activate"
        with (window.out / "revision-missed-input.jsonl").open("a", encoding="utf-8") as log:
            log.write(json.dumps({"actor":window.name, "click":seq, "context":context,
                                  "no_activation":True, "same_draft_and_requests":True},ensure_ascii=False)+"\n")


def open_retraction_preview(window, event):
    shown = window.wait(lambda view: row(view, event, view["group_selection"]), 35)
    message = row(shown, event, shown["group_selection"])
    version = message.get("version") or {}
    expected_body = version.get("text", message["text"])
    expected_event = version.get("event", event)
    expected_version = version.get("version", 0)
    window.click("revision-retract:" + event)
    old = window.wait(lambda view: slot(view, event) is not None
                      and window.widget("revision-retract-preview:" + event), 20)
    assert slot(old, event)["pending"] is None
    preview = old["revision_retraction"]
    assert preview["text"] == expected_body
    assert bytes(preview["target"]["original"]["event"]).hex() == event
    assert bytes(preview["target"]["predecessor"]).hex() == expected_event
    assert preview["target"]["version"] == expected_version + 1
    assert preview["conversation"] and preview["audience"]
    return preview


def retract(window, event):
    preview = open_retraction_preview(window, event)
    window.click("revision-confirm-retract")
    resolved = reconcile(window, event)
    event_id = bytes(resolved["pending"]["state"]["Event"]).hex()
    def matching_projection(view):
        found = row(view, event, view["group_selection"])
        version = found and found.get("version")
        return (version and version["event"] == event_id and version["retracted"]
                and version["version"] == preview["target"]["version"])
    window.wait(matching_projection, 35)
    return resolved


def assert_versions(window, event, retracted=False, final_version=2):
    window.click("revision-history:" + event)
    window.ready_widget(f"revision-version:{event}:0", 30)
    window.ready_widget(f"revision-version:{event}:1", 30)
    if retracted:
        window.click("revision-history-next")
        window.ready_widget(f"revision-version:{event}:{final_version}", 30)
    window.click("revision-history-close")


def assert_delivery(window, event, version):
    until = min(window.deadline - 60, time.perf_counter() + 35)
    while time.perf_counter() < until:
        window.click("revision-history:" + event)
        window.ready_widget(f"revision-version:{event}:0", 10)
        if version > 1:
            window.click("revision-history-next")
            window.ready_widget(f"revision-version:{event}:{version}", 10)
        confirmed = window.widget(f"revision-delivered:{event}:{version}") is not None
        window.click("revision-history-close")
        if confirmed:
            return
        time.sleep(.15)
    raise TimeoutError("Persisted revision delivery never appeared in version history")


def direct_commit_refusal(window, event, control):
    point = "QueueRevision.staged"
    marker = control.with_suffix(".hit")
    GROUPS.schedule(control,pause=point)
    try:
        original = edit(window,event,"Редакция, остановленная проверкой полномочий")
        cutoff = min(window.deadline-45,time.perf_counter()+22)
        hit = None
        while time.perf_counter() < cutoff:
            if marker.is_file():
                try:
                    captured = json.loads(marker.read_bytes())
                except json.JSONDecodeError:
                    captured = {}
                if captured.get("point") == point:
                    hit = captured["public"]
                    break
            time.sleep(.025)
        assert hit and hit["native_hash"], "Direct revision must stage its actual Vault plan"
        GROUPS.schedule(control,authority_read_failure=True)
        refusal = window.wait(lambda view: (saved := slot(view,event)) and saved["pending"]["state"] == "Absent",25)
        assert "AuthorityReadFailure" in (refusal.get("revision_notice") or "")
        assert slot(refusal,event)["pending"]["request"] == original["request"]
        assert row(refusal,event)["version"] is None
    finally:
        GROUPS.schedule(control)
    close_editor(window,event)
    return {"request":original["request"],"staged":hit,"refused":refusal["revision_notice"]}


def direct_flow(a, b, start, stop, control=None):
    a.select("B")
    b.select("Автор")
    initial = "Личный оригинал 日本"
    replacement = "Личное изменение 🧪"
    retained_draft = "Черновик обычной отправки останется"
    receivable = watch(b, initial)
    send_protected_text(a, initial)
    _, event = render(b, receivable)
    assert row(a.wait(lambda view: row(view, event), 30), event)["text"] == initial
    a.stage(retained_draft)
    stop(b)
    refusal = direct_commit_refusal(a,event,control) if control else None
    if control:
        GROUPS.schedule(control, pause="revision-after-runtime-reply")
    request = edit(a, event, replacement)
    if control:
        GROUPS.barrier(a,control,"revision-after-runtime-reply")
        assert request["state"] == "Unknown"
        before_view = a.wait(lambda view: (found := row(view,event)) and (found.get("version") or {}).get("text") == replacement, 30)
        materialized = row(before_view,event)["version"]["event"]
        replace_editor(a,"Новая промежуточная правка")
        replace_editor(a,replacement)
        a.wait(lambda view: (buffer := view.get("revision_buffer")) and buffer[0] == replacement
               and buffer[1] > request["stamp"]["revision"] and buffer[2], 10)
        before = None
    else:
        before = reconcile(a, event)
        assert before["pending"]["request"] == request["request"]
        materialized = bytes(before["pending"]["state"]["Event"]).hex()
    stop(a)
    if control:
        GROUPS.schedule(control)
    a = start("Автор-повторно-до-B", a)
    a.select("B")
    reopen_view = a.wait(lambda view: (saved := slot(view, event)) and saved["pending"]["request"] == request["request"], 35)
    reopened = slot(reopen_view, event)
    if control:
        assert reopened["pending"] == request and reopened["text"] == replacement
        assert reopened["stamp"]["revision"] > request["stamp"]["revision"]
        before = reconcile(a,event)
        assert bytes(before["pending"]["state"]["Event"]).hex() == materialized
        assert before["stamp"] == reopened["stamp"] and before["text"] == reopened["text"]
    else:
        assert reopened == before
    assert any(item["saved"] and item["text"] == retained_draft for item in a.inspect()["drafts"])
    b = start("B-повторно", b)
    b.select("Автор")
    assert render(b, watch(b, replacement))[1] == event
    b.click("revision-actions:" + event)
    b.ready_widget("revision-history:" + event)
    assert not b.widget("revision-edit:" + event)
    b.click("revision-history:" + event)
    b.click("revision-history-close")
    continuation = None
    version = 2
    if control:
        a.click("revision-continue")
        resumed = slot(a.wait(lambda view: (saved := slot(view, event)) and saved["pending"] is None, 25), event)
        assert resumed["stamp"] == reopened["stamp"] and resumed["text"] == replacement
        a.click("revision-submit")
        continuation = reconcile(a, event)
        next_event = bytes(continuation["pending"]["state"]["Event"]).hex()
        assert continuation["pending"]["request"] != request["request"] and next_event != materialized
        b.wait(lambda view: (found := row(view,event)) and (found.get("version") or {}).get("event") == next_event, 40)
        assert any(item["saved"] and item["text"] == retained_draft for item in a.inspect()["drafts"])
        version = 3
    else:
        next_event = materialized
    close_editor(a, event)
    wait_predecessor(a, event, next_event)
    confirm = watch(b, "Сообщение отозвано автором")
    terminal = retract(a, event)
    assert render(b, confirm)[1] == event
    assert terminal["pending"]["request"] != request["request"]
    close_editor(a, event)
    assert_versions(b, event, retracted=True, final_version=version)
    ready = watch(b, retained_draft)
    send_protected_text(a, retained_draft, prepared=True)
    _, progressed = render(b,ready)
    assert_delivery(a, event, version)
    previews = None
    if control:
        first = open_retraction_preview(a, progressed)
        close_editor(a, progressed)
        long_text = "Предпросмотр 日本 👩‍💻\n" * 14
        send_protected_text(a, long_text)
        shown = a.wait(lambda view: any(item["text"] == long_text for item in view["history"]), 35)
        other = next(item["event_id"] for item in shown["history"] if item["text"] == long_text)
        second = open_retraction_preview(a, other)
        assert first["target"]["version"] == second["target"]["version"] == 1
        assert first["text"] != second["text"] and second["text"] == long_text
        geometry = a.widget("revision-retract-preview:" + other)
        assert geometry["rect"][3] - geometry["rect"][1] > 100
        assert 0 < geometry["interact_rect"][3] - geometry["interact_rect"][1] <= 105
        a.select("D")
        a.select("B")
        visible = a.wait(lambda view: view["revision_retraction"] is None and row(view, other), 20)
        assert not a.widget("revision-confirm-retract")
        assert row(visible, other)["version"] is None
        close_editor(a, other)
        previews = {"first": first, "second": second, "geometry": geometry, "changed_selection_refused": True}
    return a, b, {"original":event, "before_return":before, "sender_reopened":reopened,
                   "materialized_before_close":materialized,"controlled_reply_interruption":bool(control),
                   "retract":terminal, "history_widgets":True,"delivery_witness":True,
                   "refusal_at_commit":refusal,"later_plain_event":progressed,
                   "retained_continuation":continuation,"retraction_previews":previews}


def mixed_load(a, b, d, sender, group, channel, evidence, samples):
    open_room(a, channel)
    source = FILES.fixture(a, "редакции-параллельно-128.bin")
    GROUP_FILES.patterned(source, 128 * 1024 * 1024, 33)
    file = GROUP_FILES.send(a, channel, GROUP_FILES.ready(a, channel, source))
    published = GROUPS.group_send(a, channel, "Публикация перед изменением")[1]
    open_room(a, group)
    grouped = GROUPS.group_send(a, group, "Сообщение перед изменением")[1]
    for reader in (b, d):
        open_room(reader, channel)
        original = GROUP_FILES.matching(reader, channel, file, "available")
        GROUP_FILES.download(reader, original)
    copies = [GROUP_FILES.matching(reader, channel, file, "downloading")["file"]["object"] for reader in (b,d)]
    for reader, copy in zip((b,d), copies):
        reader.wait(lambda view: 0 < GROUP_FILES.local_parts(reader,copy) < 512, 30)
    sender.select("B")
    b.select("C")

    def concurrent_edits():
        started = time.perf_counter()
        edit(a, grouped["id"], "Редакция группы во время загрузки")
        group_edit = reconcile(a, grouped["id"])
        close_editor(a, grouped["id"])
        open_room(a, channel)
        edit(a, published["id"], "Редакция канала во время загрузки")
        channel_edit = reconcile(a, published["id"])
        close_editor(a, published["id"])
        return started, time.perf_counter(), group_edit, channel_edit

    timings = []
    with ThreadPoolExecutor(max_workers=1) as tasks:
        revisions = tasks.submit(concurrent_edits)
        for number in range(samples):
            body = f"Личное сообщение под файловой нагрузкой {number:03d}"
            GROUPS.stage_load_message(sender, body, evidence / "load-input-retries.jsonl")
            waiting = watch(b, body)
            button = sender.ready_widget("send",30)
            entered = time.perf_counter()
            click = sender.command("click", widget="send", id=button["id"])
            sender.until(lambda event: event["kind"] == "frame" and event["seq"] == click)
            observed, event = render(b, waiting)
            record = {"sample":number, "start":entered, "render":observed, "ms":(observed-entered)*1000,
                      "event":event, "body":body,
                      "b_parts":GROUP_FILES.local_parts(b,copies[0]), "d_parts":GROUP_FILES.local_parts(d,copies[1])}
            timings.append(record)
            with (evidence / "revision-latency.jsonl").open("a", encoding="utf-8") as stream:
                stream.write(json.dumps(record,ensure_ascii=False)+"\n")
        began, finished, group_edit, channel_edit = revisions.result()
    group_current(d, channel, published["id"], "Редакция канала во время загрузки")
    assert any(began <= item["start"] <= finished for item in timings)
    matched = {item.get("event_id",item.get("event")) for item in b.history()}
    assert len({item["event"] for item in timings}) == samples and all(item["event"] in matched for item in timings)
    eligible = sorted(item["ms"] for item in timings if 0 < item["b_parts"] < 512 and 0 < item["d_parts"] < 512)
    assert eligible and all(timings[-1][key] > timings[0][key] for key in ("b_parts", "d_parts"))
    p95, maximum = eligible[math.ceil(.95*len(eligible))-1], eligible[-1]
    assert len(eligible) >= 62 and p95 < 500 and maximum <= 2000, (len(eligible),p95,maximum)
    exports = []
    for reader in (b,d):
        open_room(reader,channel)
        complete = GROUP_FILES.matching(reader,channel,file,"verified",420)
        path = GROUP_FILES.save(reader,channel,complete,f"{reader.name}-после-изменения.bin")
        GROUP_FILES.saved(reader,channel,path.name)
        exports.append(FILES.same_file(source,path))
        if reader is b:
            replacement = FILES.fixture(reader,"существующая-копия.bin")
            replacement.write_bytes(b"old contents")
            GROUP_FILES.save(reader,channel,complete,replacement.name)
            GROUP_FILES.show_history_control(reader,"group-replace:"+file["id"])
            assert replacement.read_bytes() == b"old contents"
            reader.click("group-replace:"+file["id"])
            GROUP_FILES.saved(reader,channel,replacement.name)
            exports.append(FILES.same_file(source,replacement))
    open_room(b, group)
    group_current(b, group, grouped["id"], "Редакция группы во время загрузки")
    return {"samples":len(eligible),"p95_ms":p95,"max_ms":maximum,"exports":exports,"revision_interval":[began,finished],
            "channel_edit":channel_edit,"group_edit":group_edit,"event_matches":len(timings)}


def compatibility(start, stop, windows, args, evidence, deadline):
    a, b = start("A-v8"), start("B-v7", executable=args.mixed_v7)
    DESKTOP.pair(a,b,"B",right_label="Автор")
    group = GROUPS.create_group(a,"Группа до редакций")
    open_room(a,group)
    invite_reader(a,b,group,"B",2,())
    group_original = GROUPS.group_send(a,group,"Групповой оригинал v7")[1]
    GROUPS.expect_group(b,group,group_original)
    channel = CHANNELS.create_channel(a,"Канал до редакций")
    open_room(a,channel)
    invite_reader(a,b,channel,"B",2,())
    channel_original = GROUPS.group_send(a,channel,"Канальный оригинал v7")[1]
    GROUPS.expect_group(b,channel,channel_original)
    open_room(b,group)
    GROUPS.replace_group_text(b,"Сохраняемый черновик v7")
    b.wait(lambda view: GROUPS.draft(view,group,"Сохраняемый черновик v7"),30)
    a.select("B")
    b.select("Автор")
    proof = watch(b,"Личный оригинал v7")
    send_protected_text(a, "Личный оригинал v7")
    _,original = render(b,proof)
    source = FILES.fixture(a,"документ-v7.bin")
    GROUP_FILES.patterned(source, 11817, 44)
    direct_file = FILES.receive(a,b,FILES.sent_file(a,source),set())
    FILES.wait_save(b,direct_file)
    before = json.loads((b.home/"setup.json").read_text(encoding="utf-8"))
    assert before["version"] == 7
    stop(b)
    b = start("B-профиль-v8",b)
    after = json.loads((b.home/"setup.json").read_text(encoding="utf-8"))
    assert after["version"] == 8 and after["revisions"]["ready"]
    assert all(after[field] == before[field] for field in ("local_id","public","groups","group_files","attachments","channels","composer"))
    open_room(b,group)
    GROUPS.expect_group(b,group,group_original)
    b.wait(lambda view: GROUPS.draft(view,group,"Сохраняемый черновик v7"),30)
    open_room(b,channel)
    GROUPS.expect_group(b,channel,channel_original)
    b.select("Автор")
    direct_rows = b.history()
    assert any(item["event_id"] == original and item["text"] == "Личный оригинал v7" for item in direct_rows)
    path = FILES.fixture(b,"сохранённый-v7.bin")
    FILES.export(b,direct_file,path.name)
    b.wait(lambda view: view.get("file_action") == "saved",85)
    assert path.read_bytes() == source.read_bytes()
    stop(b)
    stop(a)
    prior = GROUP_FILES.profile_files(b.directory)
    old = DESKTOP.Window(args.mixed_v7,evidence,"Старый-образ-отказ",deadline,directory=b.directory,background=True)
    windows.append(old)
    failed = old.wait(lambda view: view["lifecycle"] == "Failed",45)
    assert any(reason in failed.get("problem", "") for reason in (
        "Unsupported account header", "Неизвестный формат профиля", "Account revisions version fence")), failed
    old.close(expected_failure=True)
    assert GROUP_FILES.profile_files(b.directory) == prior
    return {"before":7,"after":8,"direct":original,"group":group_original["id"],"channel":channel_original["id"],
            "saved_file":FILES.same_file(source,path),"old_image_refused":failed["problem"]}


def changed_group(a, b, group, start, stop):
    open_room(a, group)
    open_room(b, group)
    original = GROUPS.group_send(a, group, "Исходный текст прежней группы")[1]
    GROUPS.expect_group(b, group, original)
    stop(b)
    text = "Редакция до перехода группы"
    edit(a, original["id"], text)
    saved = reconcile(a, original["id"])
    close_editor(a, original["id"])
    a.click("group-leave")
    a.click("group-confirm")
    head = GROUPS.wait_group(a, group, "Closed")["head"]
    assert head != original["head"]
    b = start("B-после-закрытия-группы", b)
    open_room(b, group)
    assert GROUPS.wait_group(b, group, "Closed")["head"] == head
    member = b.wait(lambda view: (shown := GROUPS.page(view, group)) and shown["head"] == head, 30)
    assert row(member, original["id"], group)["version"] is None
    GROUPS.archive(a, group)
    assert row(b.inspect(), original["id"], group)["text"] == original["text"]
    return b, {"original": original, "before_transition": saved, "head": head,
               "old_revision_unapplied": True, "author_archive_explicit": True}


def changed_channel(a, b, d, channel):
    for window in (a, b, d):
        open_room(window, channel)
    original = GROUPS.group_send(a, channel, "Публикация до исключения читателя")[1]
    GROUPS.expect_group(b, channel, original)
    GROUPS.expect_group(d, channel, original)
    old_leaf = GROUPS.remove_member(a, channel, d.inspect()["account"])
    GROUPS.wait_group(d, channel, "Removed")
    smaller = GROUPS.wait_group(a, channel, "Active", 2)["head"]
    assert GROUPS.wait_group(b, channel, "Active", 2)["head"] == smaller
    a.wait(lambda view: (shown := GROUPS.page(view, channel)) and shown["head"] == smaller, 30)
    text = "Редакция только продолжающему читателю"
    edit(a, original["id"], text)
    accepted = reconcile(a, original["id"])
    received = group_current(b, channel, original["id"], text)
    assert received["event"] == bytes(accepted["pending"]["state"]["Event"]).hex()
    close_editor(a, original["id"])
    invite_reader(a, d, channel, "D", 3, (b,))
    rejoined = GROUPS.wait_group(d, channel, "Active", 3)
    assert old_leaf not in {leaf["id"] for leaf in rejoined["members"]}
    visible = a.wait(lambda view: (shown := GROUPS.page(view, channel)) and shown["head"] == rejoined["head"], 30)
    assert row(visible, original["id"], channel)["edit"] is None
    open_room(d, channel)
    fresh = GROUPS.group_send(a, channel, "Публикация для нового состава")[1]
    GROUPS.expect_group(d, channel, fresh)
    retained = row(d.inspect(), original["id"], channel)
    assert retained is None or retained["version"] is None
    return {"original": original, "removed_leaf": old_leaf, "continuing_head": smaller,
            "rejoined_head": rejoined["head"], "revision": received, "later_event": fresh["id"]}


def renewed_permission(start, stop):
    a, b = start("X-разрешение", ttl=68), start("Y-разрешение", ttl=68)
    DESKTOP.pair(a, b, "Y", right_label="X")
    initial = "Текст с разрешением на ограниченный срок"
    original = watch(b, initial)
    send_protected_text(a, initial)
    _, event = render(b, original)
    a.wait(lambda view: row(view, event), 30)

    def expired(view):
        return bool(view["contacts"]) and all(
            not context["permission_current"] for contact in view["contacts"] for context in contact["contexts"])

    a.wait(expired, 100)
    b.wait(expired, 25)
    replacement = "Редакция после явного возобновления разрешения"
    refused = edit(a, event, replacement)
    view = a.wait(lambda view: (saved := slot(view, event)) and saved["pending"]["state"] == "Absent", 25)
    persisted = slot(view, event)
    assert persisted["text"] == replacement and row(view, event)["version"] is None
    assert row(b.inspect(), event)["version"] is None
    # Keep X's refused original in the editor while Y initiates renewal from
    # the ordinary contact view. Both clients still explicitly approve it.
    decisions = DESKTOP.renew(b, a, "X", right_label="Y")
    assert len(decisions) == 2
    assert slot(a.inspect(), event) == persisted
    progress = "Обычное сообщение после явного возобновления разрешения"
    received = watch(b, progress)
    send_protected_text(a, progress)
    _, progressed = render(b, received)
    observed = watch(b, replacement)
    accepted = retry_original(a, event, refused["request"])
    assert render(b, observed)[1] == event
    for window in (b, a):
        stop(window)
    return {"original": event, "refused": persisted, "decisions": decisions,
            "later_ordinary_send": progressed, "accepted": accepted}


def rollover(a,b,d,channel,start,stop,control):
    open_room(a,channel)
    former = GROUPS.wait_group(a,channel,"Active",3)
    for position in range(1,64):
        front = GROUPS.group_send(a,channel,f"Публикация {position:02d}")[1]
    open_room(b,channel)
    GROUPS.expect_group(b,channel,front)
    stop(b)
    payload = FILES.fixture(a,"готовый-файл-перед-переходом.bin")
    GROUP_FILES.patterned(payload,65567,26)
    ready = GROUP_FILES.ready(a,channel,payload)
    original = GROUPS.group_send(a,channel,"Последний оригинал прежней эпохи")[1]
    assert original["head"] == former["head"]
    viewed = GROUPS.expect_group(d,channel,original)
    assert viewed["id"] == original["id"]
    text = "Редакция на позиции 65 • прежняя аудитория"
    point = "channel-publication-commit"
    hit_path = control.with_suffix(".hit")
    GROUPS.schedule(control,pause=point)
    attempted = edit(a,original["id"],text)
    gate = None
    cutoff = min(a.deadline-60,time.perf_counter()+25)
    try:
        while time.perf_counter() < cutoff:
            if hit_path.is_file():
                try:
                    frame = json.loads(hit_path.read_bytes())
                except json.JSONDecodeError:
                    frame = {}
                if frame.get("point") == point and frame.get("public",{}).get("event"):
                    gate = frame["public"]
                    break
            time.sleep(.025)
        assert gate, "The revision did not reach the combined channel commit gate"
        GROUPS.schedule(control,clock=gate["expires"])
        refused = a.wait(lambda view: (saved := slot(view,original["id"])) and saved["pending"]["state"] == "Absent",30)
        assert "ConsentExpired" in (refused.get("revision_notice") or "")
        assert GROUPS.group(refused,channel)["head"] == former["head"]
        assert row(refused,original["id"],channel)["version"] is None
        assert row(d.inspect(),original["id"],channel)["version"] is None
    finally:
        GROUPS.schedule(control)
    accepted = retry_original(a, original["id"], attempted["request"])
    rolled_view = a.wait(lambda view: (shown := GROUPS.group(view,channel)) and shown["phase"] == "Active"
                         and len(shown["members"]) == 3 and shown["head"] != former["head"],30)
    rolled = GROUPS.group(rolled_view,channel)
    assert rolled["channel_audience"] == former["channel_audience"]
    state = rolled
    assert any(obj["object"] == ready["object"] and obj["revision"] == ready["revision"] and obj["status"] == "ready"
               for obj in state["imports"])
    assert group_current(d,channel,original["id"],text)["event"] == bytes(accepted["pending"]["state"]["Event"]).hex()
    stop(a)
    a = start("Издатель-после-65-до-B",a)
    open_room(a,channel)
    before_return = slot(a.wait(lambda view: (saved := slot(view,original["id"])) and saved == accepted,40),original["id"])
    assert before_return == accepted
    b = start("B-после-65",b)
    open_room(b,channel)
    received = group_current(b,channel,original["id"],text)
    assert GROUPS.wait_group(b,channel,"Active",3)["head"] == rolled["head"]
    assert_versions(b,original["id"])
    for window in (b,d,a):
        stop(window)
    return {"original":original,"before_return":before_return,"former":former["head"],"rolled":rolled["head"],
            "read_back":received,"ready_unchanged":ready["object"],"refused_gate":gate,
            "refused_request":attempted["request"],"later_explicit_request":accepted["pending"]["request"]}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--exe",type=Path,required=True)
    parser.add_argument("--evidence",type=Path,required=True)
    parser.add_argument("--seconds",type=int,required=True)
    parser.add_argument("--samples",type=int,required=True)
    parser.add_argument("--mixed-v7",type=Path)
    parser.add_argument("--rollover",action="store_true")
    parser.add_argument("--rooms-only",action="store_true")
    parser.add_argument("--background",action="store_true",required=True)
    args = parser.parse_args()
    evidence = args.evidence.resolve()
    evidence.mkdir(parents=True,exist_ok=False)
    deadline = time.perf_counter()+args.seconds
    windows = []
    result = {"passed":False,"closures":[]}

    def start(name,previous=None,executable=None,control=None,ttl=1800):
        env = {"KILOGRAM_TEST_OD2_SCHEDULE":str(control)} if control else {}
        if args.samples == 2:
            owner_trace = evidence / "owner-numeric"
            owner_trace.mkdir(exist_ok=True)
            env.update(KILOGRAM_TEST_OD2_TIMINGS="1", KILOGRAM_TEST_OD2_TIMING_DIRECTORY=str(owner_trace))
        window = DESKTOP.Window(executable or args.exe,evidence,name,deadline,
                                directory=previous.directory if previous else None,background=True,ttl=ttl,
                                extra_env=env or None)
        windows.append(window)
        window.create()
        return window

    def stop(window):
        window.close()

    def save():
        (evidence/"revisions-result.json").write_text(json.dumps(result,ensure_ascii=False,indent=2),encoding="utf-8")

    try:
        if args.mixed_v7:
            assert args.mixed_v7.resolve() == DESKTOP.ROOT/".tmp/usable-peer-chat/gui-bin-v7-compat/kilogram-windows.exe"
            result["compatibility"] = compatibility(start,stop,windows,args,evidence,deadline)
            result["passed"] = True
            return
        control = evidence / "revision-schedule.json" if args.samples == 1 and not args.rooms_only else None
        if control:
            GROUPS.schedule(control)
        a,b,d = start("Автор",control=control),start("B"),start("D")
        DESKTOP.pair(a,b,"B",right_label="Автор")
        DESKTOP.pair(a,d,"D",right_label="Автор")
        group = GROUPS.create_group(a,"Группа редакций")
        open_room(a,group)
        invite_reader(a,b,group,"B",2,())
        channel = CHANNELS.create_channel(a,"Канал редакций")
        open_room(a,channel)
        invite_reader(a,b,channel,"B",2,())
        early = GROUPS.group_send(a,channel,"До приёма нового подписчика")[1] if args.samples == 1 and not args.rollover else None
        invite_reader(a,d,channel,"D",3,(b,))
        if early:
            open_room(a,channel)
            ready = a.wait(lambda view: (visible := GROUPS.page(view,channel)) and visible["head"] == GROUPS.group(view,channel)["head"],25)
            assert row(ready,early["id"],channel)["edit"] is None
            open_room(d,channel)
            assert row(d.inspect(),early["id"],channel) is None
            result["new_audience"] = {"original":early["id"],"edit_gesture_refused":True,"not_visible_to_new_reader":True}
        if args.rollover:
            result["rollover"] = rollover(a,b,d,channel,start,stop,control)
            result["passed"] = True
            return
        if not args.rooms_only:
            a,b,direct = direct_flow(a,b,start,stop,control)
            result["direct"] = direct
        save()
        if args.samples >= 62:
            sender = start("C")
            DESKTOP.pair(sender,b,"B",right_label="C")
            result["load"] = mixed_load(a,b,d,sender,group,channel,evidence,args.samples)
            stop(sender)
            save()
        for room,name in ((group,"Группа"),(channel,"Канал")):
            open_room(a,room)
            if room == group and args.samples == 1:
                open_room(b,room)
                foreign = GROUPS.group_send(b,room,"Текст другого участника")[1]
                GROUPS.expect_group(a,room,foreign)
                assert row(a.inspect(),foreign["id"],room)["edit"] is None
                result["creator_cannot_edit_member"] = foreign["id"]
            original = GROUPS.group_send(a,room,name+" • исходный текст 日本")[1]
            open_room(b,room)
            GROUPS.expect_group(b,room,original)
            original_id = original["id"]
            assert row(b.inspect(), original_id, room)["edit"] is None
            text = name+" • версия 👩‍💻"
            edit(a,original_id,text)
            confirmed = reconcile(a,original_id)
            received = group_current(b,room,original_id,text)
            assert received["event"] == bytes(confirmed["pending"]["state"]["Event"]).hex()
            close_editor(a,original_id)
            wait_predecessor(a, original_id, received["event"], room)
            terminal = retract(a,original_id)
            assert group_current(b,room,original_id,retracted=True)["event"] == bytes(terminal["pending"]["state"]["Event"]).hex()
            close_editor(a,original_id)
            assert_versions(b,original_id,retracted=True)
            result[name] = {"original":original,"edit":confirmed,"retract":terminal,"history_widgets":True}
            save()
        if args.samples == 1 and not args.rooms_only:
            b, result["changed_group"] = changed_group(a, b, group, start, stop)
            save()
            result["changed_channel"] = changed_channel(a, b, d, channel)
            save()
        for window in (b,d,a):
            stop(window)
        if args.samples == 1 and not args.rooms_only:
            result["permission"] = renewed_permission(start, stop)
        result["passed"] = True
    except Exception:
        result["primary_error"] = traceback.format_exc()
        raise
    finally:
        for window in reversed(windows):
            if not window.closed:
                try:
                    window.close()
                except Exception as error:
                    result.setdefault("cleanup_errors",[]).append(str(error))
            result["closures"].append({"name":window.name,"close":window.closed,"reports":window.closure,"journal":str(window.directory)})
        save()


if __name__ == "__main__":
    main()
