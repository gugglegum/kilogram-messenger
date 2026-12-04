"""Runs closed-channel gestures through the disposable offscreen desktop."""

import argparse
import importlib.util
import json
import math
from pathlib import Path
import time
import traceback


def load_driver():
    path = Path(__file__).with_name("test-peer-chat-group-files.py")
    spec = importlib.util.spec_from_file_location("peer_chat_channel_files", path)
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


GROUP_FILES = load_driver()
GROUPS = GROUP_FILES.GROUPS
FILES = GROUP_FILES.FILES
DESKTOP = GROUP_FILES.DESKTOP


def create_channel(window, title):
    window.click("channel-new")
    window.text("group-title", title)
    window.click("group-create")

    def card(view):
        return next((entry for entry in (view.get("groups") or {}).get("groups", [])
                     if entry["title"] == title and entry["channel_audience"]), None)

    return card(window.wait(card, 30))["id"]


def contact_labels(window):
    return {entry["label"] for entry in window.inspect()["contacts"]}


def same_identity(before, after):
    assert (before["id"], before["head"], before["request"]) == (after["id"], after["head"], after["request"])

def compatibility(start, stop, windows, args, evidence, deadline):
    a, b = start("Publisher-v7"), start("Reader-v6", executable=args.mixed_v6)
    DESKTOP.pair(a, b, "Reader", right_label="Publisher")
    group = GROUPS.create_group(a, "Группа до обновления")
    GROUPS.open_group(a, group)
    GROUPS.invite(a, b, group, "Reader", 2, ())
    stored = GROUPS.group_send(b, group, "Текст на прежней версии")[1]
    GROUPS.expect_group(a, group, stored)
    a.select("Reader")
    b.select("Publisher")
    source = FILES.fixture(a, "личный-v6.bin")
    GROUP_FILES.patterned(source, 12349, 25)
    direct = FILES.receive(a, b, FILES.sent_file(a, source), set())
    FILES.wait_save(b, direct)
    GROUPS.open_group(b, group)
    draft = "Сохранённый черновик v6"
    GROUPS.replace_group_text(b, draft)
    b.wait(lambda view: GROUPS.draft(view, group, draft), 25)
    channel = create_channel(a, "Канал для актуального клиента")
    GROUPS.open_group(a, channel)
    relationship = next(row["relationship"] for row in a.inspect()["contacts"] if row["label"] == "Reader")
    invite = "group-invite:" + relationship
    if not a.widget(invite):
        a.click("group-invite-list")
    a.click(invite)
    a.wait(lambda view: "ещё не подтвердил поддержку каналов" in (view["groups"].get("notice") or ""), 30)
    assert GROUPS.group(b.inspect(), channel) is None
    before = json.loads((b.home / "setup.json").read_text(encoding="utf-8"))
    assert before["version"] == 6 and before["group_files"]["ready"]
    stop(b)
    b = start("Reader-updated-v7", b)
    after = json.loads((b.home / "setup.json").read_text(encoding="utf-8"))
    assert after["version"] == 7 and after["channels"]["ready"]
    assert all(after[field] == before[field] for field in ("local_id", "public", "groups", "group_files", "attachments", "composer"))
    GROUPS.open_group(b, group)
    GROUPS.expect_group(b, group, stored)
    b.wait(lambda view: GROUPS.draft(view, group, draft), 25)
    b.select("Publisher")
    destination = FILES.fixture(b, "личный-после-v7.bin")
    FILES.export(b, direct, destination.name)
    b.wait(lambda view: view.get("file_action") == "saved", 90)
    exported = FILES.same_file(source, destination)
    a.select("Reader")
    b.select("Publisher")
    marker = "Личный диалог после обновления профиля"
    a.send(marker)
    b.wait(lambda view: any(row["text"] == marker and row["incoming"] for row in view["history"]), 60)
    GROUPS.open_group(a, channel)
    GROUPS.invite(a, b, channel, "Reader", 2, ())
    message = GROUPS.group_send(a, channel, "Публикация после обновления")[1]
    GROUPS.expect_group(b, channel, message)
    stop(b)
    stop(a)

    before_refusal = GROUP_FILES.profile_files(b.directory)
    old = DESKTOP.Window(args.mixed_v6, evidence, "Reader-old-image-refusal", deadline,
                         directory=b.directory, background=True)
    windows.append(old)
    refused = old.wait(lambda view: view["lifecycle"] == "Failed", 50)
    assert any(marker in refused.get("problem", "") for marker in (
        "channels", "Unsupported account header", "Неизвестный формат профиля"))
    old.close(expected_failure=True)
    assert GROUP_FILES.profile_files(b.directory) == before_refusal
    return {"predecessor": before["version"], "current": after["version"],
            "group_original": stored["id"], "draft_retained": True, "export": exported,
            "old_image_refusal": refused["problem"], "channel_original": message["id"]}

def pause_copy(reader, channel, original, evidence):
    log = evidence / "pause-fresh-gesture.jsonl"
    for _ in range(5):
        active = GROUP_FILES.matching(reader, channel, original, "downloading")
        copy = active["file"]
        GROUP_FILES.download(reader, active)

        def result(view):
            row = GROUP_FILES.file_row(view, channel, original["file"]["name"], event_id=original["id"])
            if not row or row["file"]["object"] != copy["object"]:
                return False
            notice = (view["groups"].get("notice") or "")
            return row["file"]["status"] == "paused" or (
                row["file"]["revision"] > copy["revision"] and "Копия изменилась" in notice)

        view = reader.wait(result, 15)
        row = GROUP_FILES.file_row(view, channel, original["file"]["name"], event_id=original["id"])
        if row["file"]["status"] == "paused":
            return row
        with log.open("a", encoding="utf-8") as stream:
            stream.write(json.dumps({"object": copy["object"], "refused_revision": copy["revision"],
                                     "displayed_revision": row["file"]["revision"], "notice": view["groups"]["notice"]},
                                    ensure_ascii=False) + "\n")
    raise RuntimeError("Too many stale pause gestures for the same copy")


def refuse_at_publication_commit(a, online_reader, channel, ready, control):
    head = GROUPS.group(a.inspect(), channel)["head"]
    point = "channel-publication-commit"
    hit = control.with_suffix(".hit")
    GROUPS.schedule(control, pause=point)
    try:
        a.click("group-file-send:" + ready["object"])
        cutoff = min(a.deadline - 60, time.perf_counter() + 30)
        refused = None
        while time.perf_counter() < cutoff:
            if hit.is_file():
                try:
                    frame = json.loads(hit.read_bytes())
                except json.JSONDecodeError:
                    frame = {}
                if frame.get("point") == point:
                    refused = frame["public"]
                    break
            time.sleep(.025)
        assert refused and refused["event"], "Publisher did not reach the durable commit gate"
        GROUPS.schedule(control, clock=refused["expires"])
        view = a.wait(lambda view: "ConsentExpired" in (view["groups"].get("notice") or ""), 30)
        refusal = view["groups"]["notice"]
    finally:
        GROUPS.schedule(control)
    view = a.wait(lambda view: (card := GROUPS.group(view, channel)) and card["files_ready"]
                  and any(item["object"] == ready["object"] and item["status"] == "ready"
                          and item["original"] for item in card["imports"]), 45)
    card = GROUPS.group(view, channel)
    prepared = next(item for item in card["imports"] if item["object"] == ready["object"])
    assert prepared["revision"] == ready["revision"] and card["head"] == head
    assert GROUP_FILES.file_row(view, channel, ready["name"]) is None
    reader = online_reader.inspect()
    assert GROUPS.group(reader, channel)["head"] == head
    assert GROUP_FILES.file_row(reader, channel, ready["name"]) is None
    return {"gate": refused, "original": prepared["original"], "head": head, "refusal": refusal}


def resume_case(start, stop, evidence):
    control = evidence / "reader-schedule.json"
    GROUPS.schedule(control)
    a, b, d = start("Publisher"), start("B-reader", control=control), start("D-reader")
    DESKTOP.pair(a, b, "B", right_label="Publisher")
    DESKTOP.pair(a, d, "D", right_label="Publisher")
    channel = create_channel(a, "Канал с продолжением")
    GROUPS.open_group(a, channel)
    GROUPS.invite(a, b, channel, "B", 2, ())
    source = FILES.fixture(a, "частичное-скачивание.bin")
    GROUP_FILES.patterned(source, 8 * 1024 * 1024 + 73, 71)
    original = GROUP_FILES.send(a, channel, GROUP_FILES.ready(a, channel, source))
    incoming = GROUP_FILES.matching(b, channel, original, "available")
    GROUP_FILES.download(b, incoming)
    b.wait(lambda view: (row := GROUP_FILES.file_row(view, channel, source.name)) and
           0 < row["file"]["downloaded"] < row["file"]["size"], 45)
    paused = pause_copy(b, channel, original, evidence)
    original_parts = GROUP_FILES.local_parts(b, paused["file"]["object"])
    assert 0 < original_parts < 33, original_parts
    before = GROUPS.wait_group(b, channel, "Active", 2)["head"]
    stop(b)

    GROUPS.invite(a, d, channel, "D", 3, ())
    assert GROUP_FILES.file_row(d.inspect(), channel, source.name) is None
    b = start("B-resumed", b, control=control)
    GROUPS.open_group(b, channel)
    after = GROUPS.wait_group(b, channel, "Active", 3)["head"]
    assert before != after
    retained = GROUP_FILES.matching(b, channel, original, "paused")
    assert retained["file"]["object"] == paused["file"]["object"]
    assert retained["file"]["downloaded"] == paused["file"]["downloaded"]
    assert GROUP_FILES.local_parts(b, retained["file"]["object"]) == original_parts
    GROUP_FILES.download(b, retained)
    verified = GROUP_FILES.matching(b, channel, original, "verified", 120)
    output = GROUP_FILES.save(b, channel, verified, "продолженный-файл.bin")
    GROUP_FILES.saved(b, channel, output.name)
    recovered = FILES.same_file(source, output)

    personal = b.select("Publisher")["selected"]
    a.select("B")
    direct_draft = "Черновик личного чата остаётся"
    b.text("composer", direct_draft)
    b.wait(lambda view: view["draft_bytes"].get(personal) == len(direct_draft.encode()), 30)
    GROUPS.open_group(b, channel)
    key = "group-forward:" + verified["file"]["object"]
    target = "group-forward-context:" + personal
    GROUP_FILES.show_history_control(b, key)
    b.click(key)
    GROUPS.schedule(control, pause="group-before-work")
    try:
        GROUPS.barrier(b, control, "group-before-work")
        b.click(target)
        consent = next(context for contact in b.inspect()["contacts"] for context in contact["contexts"]
                       if context["context"] == personal)
        GROUPS.schedule(control, clock=consent["expires"])
        refused = b.wait(lambda view: any(token in (view["groups"].get("notice") or "") for token in
                         ("ConsentExpired", "разрешение измен", "разрешения", "действующего разрешения")), 30)
        refusal = refused["groups"]["notice"]
    finally:
        GROUPS.schedule(control)
    refused_direct = b.select("Publisher")
    assert not any(copy["name"] == source.name for copy in refused_direct.get("files", []))
    b.wait(lambda view: any(
        context["context"] == personal and context["permission_current"]
        for contact in view["contacts"] for context in contact["contexts"]), 30)
    GROUPS.open_group(b, channel)
    same_identity(verified, GROUP_FILES.matching(b, channel, original, "verified"))
    GROUP_FILES.show_history_control(b, key)
    b.click(key)
    b.click(target)
    b.wait(lambda view: "выбранного личного чата" in (view["groups"].get("notice") or ""), 60)
    b.select("Publisher")
    local = b.wait(lambda view: any(copy["name"] == source.name and copy["state"] == "ready"
                                    for copy in view.get("files", [])), 120)
    copy = next(copy for copy in local["files"] if copy["name"] == source.name and copy["state"] == "ready")
    assert copy["object"] != verified["file"]["object"]
    assert local["draft_bytes"][personal] == len(direct_draft.encode())
    assert FILES.file_in_history(a.inspect(), source.name, set()) is None
    direct = FILES.receive(b, a, copy, set())
    assert direct["event_id"] != original["id"] and direct["request_id"] != original["request"]
    FILES.wait_save(a, direct)
    direct_path = FILES.fixture(a, "пересланный-в-личку.bin")
    FILES.export(a, direct, direct_path.name)
    a.wait(lambda view: view["file_action"] == "saved", 90)
    direct_export = FILES.same_file(source, direct_path)
    assert b.inspect()["draft_bytes"][personal] == len(direct_draft.encode())

    destination = GROUPS.create_group(b, "Пересылка в группу")
    GROUPS.open_group(b, destination)
    GROUPS.invite(b, a, destination, "Publisher", 2, ())
    GROUPS.open_group(b, channel)
    key = "group-forward:" + verified["file"]["object"]
    GROUP_FILES.show_history_control(b, key)
    b.click(key)
    b.click("group-forward-target:" + destination)
    available = b.wait(lambda view: (card := GROUPS.group(view, destination)) and any(
        copy["name"] == source.name and copy["status"] == "ready" for copy in card["imports"]), 120)
    ready = next(copy for copy in GROUPS.group(available, destination)["imports"]
                 if copy["name"] == source.name and copy["status"] == "ready")
    GROUPS.open_group(b, destination)
    forwarded = GROUP_FILES.send(b, destination, ready)
    assert forwarded["id"] != original["id"] and forwarded["request"] != original["request"]
    assert forwarded["file"]["object"] != verified["file"]["object"]
    GROUP_FILES.download(a, GROUP_FILES.matching(a, destination, forwarded, "available"))
    forwarded_copy = GROUP_FILES.matching(a, destination, forwarded, "verified", 120)
    forwarded_path = GROUP_FILES.save(a, destination, forwarded_copy, "файл-переслан.bin")
    GROUP_FILES.saved(a, destination, forwarded_path.name)
    exported = FILES.same_file(source, forwarded_path)

    stop(b)
    store = b.home / "attachments-v1"
    store.rename(b.home / "attachments-v1-preserved")
    store.write_bytes(b"disposable file where the attachment directory is expected")
    b = start("B-storage-unavailable", b)
    GROUPS.open_group(a, channel)
    GROUPS.open_group(b, channel)
    GROUP_FILES.matching(b, channel, original, "verified")
    preserved = FILES.fixture(b, "сохранить-при-недоступном-хранилище.bin")
    preserved.write_bytes(b"existing destination")
    GROUP_FILES.save(b, channel, verified, preserved.name)
    GROUP_FILES.saved(b, channel, preserved.name, "Refused")
    assert preserved.read_bytes() == b"existing destination"
    text = GROUPS.group_send(a, channel, "Текст при недоступном хранилище")[1]
    GROUPS.expect_group(b, channel, text)
    for window in (b, d, a):
        stop(window)
    return {"before": before, "after": after, "original": original["id"], "retained": retained["file"],
            "retained_parts": original_parts, "verified": recovered, "forwarded_event": forwarded["id"],
            "forwarded": exported, "storage_unavailable_text": text["id"],
            "personal_forward": {"context": personal, "consent": consent["permission_id"], "refusal": refusal,
                                 "object": copy["object"], "attachment": copy["attachment"],
                                 "event": direct["event_id"], "request": direct["request_id"],
                                 "export": direct_export}}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--exe", type=Path, required=True)
    parser.add_argument("--evidence", type=Path, required=True)
    parser.add_argument("--seconds", type=int, required=True)
    parser.add_argument("--samples", type=int, required=True)
    parser.add_argument("--background", action="store_true", required=True)
    parser.add_argument("--mixed-v6", type=Path)
    parser.add_argument("--file-resume", action="store_true")
    args = parser.parse_args()
    evidence = args.evidence.resolve()
    evidence.mkdir(parents=True, exist_ok=False)
    deadline = time.perf_counter() + args.seconds
    windows = []
    result = {"passed": False, "closures": [], "latency": []}

    def record():
        (evidence / "channels-result.json").write_text(
            json.dumps(result, indent=2, ensure_ascii=False), encoding="utf-8")

    def start(name, previous=None, executable=None, control=None):
        env = {"KILOGRAM_TEST_OD2_SCHEDULE": str(control)} if control else None
        window = DESKTOP.Window(executable or args.exe, evidence, name, deadline, ttl=1800,
                                extra_env=env, directory=previous.directory if previous else None, background=True)
        windows.append(window)
        window.create()
        return window

    def stop(window):
        window.close()

    try:
        if args.mixed_v6:
            assert args.mixed_v6.resolve() == DESKTOP.ROOT / ".tmp/usable-peer-chat/gui-bin-v6-compat/kilogram-windows.exe"
            result["compatibility"] = compatibility(start, stop, windows, args, evidence, deadline)
            result["passed"] = True
            return
        if args.file_resume:
            result["file_resume"] = resume_case(start, stop, evidence)
            result["passed"] = True
            return
        a, b, d = start("Publisher"), start("B-reader"), start("D-reader")
        DESKTOP.pair(a, b, "B", right_label="Publisher")
        DESKTOP.pair(a, d, "D", right_label="Publisher")
        channel = create_channel(a, "Закрытые новости")
        GROUPS.open_group(a, channel)
        GROUPS.invite(a, b, channel, "B", 2, ())
        assert b.widget("group-editor") is None
        assert contact_labels(b) == contact_labels(d) == {"Publisher"}
        old = GROUPS.wait_group(b, channel, "Active", 2)
        stop(b)

        m1 = GROUPS.group_send(a, channel, "Публикация для исходного подписчика")[1]
        source = FILES.fixture(a, "исходный-хвост.bin")
        GROUP_FILES.patterned(source, 256 * 1024 + 73, 21)
        prepared = GROUP_FILES.ready(a, channel, source)
        original_bytes = source.read_bytes()
        source.write_bytes(b"edited after Ready")
        f1 = GROUP_FILES.send(a, channel, prepared)
        GROUPS.invite(a, d, channel, "D", 3, ())
        after = GROUPS.wait_group(a, channel, "Active", 3)
        assert old["head"] != after["head"]
        m2 = GROUPS.group_send(a, channel, "Публикация после подписки D")[1]
        GROUPS.expect_group(d, channel, m2)
        assert GROUPS.row(d.inspect(), channel, m1["text"]) is None
        assert GROUP_FILES.file_row(d.inspect(), channel, f1["file"]["name"]) is None
        stop(a)
        control = evidence / "publisher-schedule.json"
        if args.samples >= 62:
            GROUPS.schedule(control)
        a = start("Publisher-reopened-before-B", a, control=control if args.samples >= 62 else None)
        GROUPS.open_group(a, channel)
        m1_reopened = GROUPS.expect_group(a, channel, m1)
        f1_reopened = GROUP_FILES.matching(a, channel, f1, "local")
        for before, reopened in ((m1, m1_reopened), (f1, f1_reopened)):
            same_identity(before, reopened)
            assert before["delivery"] == reopened["delivery"]
            assert len(before["delivery"]) == 1 and before["delivery"][0]["wire"]
        same_identity(m2, GROUPS.expect_group(a, channel, m2))
        result["before_reader_return"] = {"m1": [m1, m1_reopened], "f1": [f1, f1_reopened],
                                          "m2": m2, "roster": after["members"]}
        record()

        b = start("Reader-B-reopened", b)
        GROUPS.open_group(b, channel)
        GROUPS.expect_group(b, channel, m1)
        GROUP_FILES.matching(b, channel, f1, "available")
        GROUPS.expect_group(b, channel, m2)
        caught_up = GROUPS.wait_group(b, channel, "Active", 3)
        assert caught_up["head"] == after["head"] and contact_labels(b) == {"Publisher"}
        GROUP_FILES.download(b, GROUP_FILES.matching(b, channel, f1, "available"))
        tail = GROUP_FILES.matching(b, channel, f1, "verified", 120)
        exported = GROUP_FILES.save(b, channel, tail, "исходная-копия.bin")
        GROUP_FILES.saved(b, channel, exported.name)
        assert exported.read_bytes() == original_bytes
        replaced = FILES.fixture(b, "явная-замена.bin")
        replaced.write_bytes(b"existing destination")
        GROUP_FILES.save(b, channel, tail, replaced.name)
        GROUP_FILES.show_history_control(b, "group-replace:" + f1["id"])
        assert replaced.read_bytes() == b"existing destination"
        b.click("group-replace:" + f1["id"])
        GROUP_FILES.saved(b, channel, replaced.name)
        assert replaced.read_bytes() == original_bytes
        result["offline_replay"] = {"reader_head": caught_up["head"], "new_reader_old_events_absent": True,
                                    "original_file": str(exported.relative_to(evidence)),
                                    "replacement": FILES.same_file(exported, replaced)}
        record()

        if args.samples < 62:
            bad = b.home / "attachments-v1" / tail["file"]["object"] / "000"
            ciphertext = bad.read_bytes()
            bad.write_bytes(bytes([ciphertext[0] ^ 1]) + ciphertext[1:])
            preserved = FILES.fixture(b, "не-заменять-при-ошибке.bin")
            preserved.write_bytes(b"existing destination")
            try:
                GROUP_FILES.save(b, channel, tail, preserved.name)
                GROUP_FILES.saved(b, channel, preserved.name, "Refused")
                assert preserved.read_bytes() == b"existing destination"
                result["committed_corruption"] = {"event": f1["id"], "existing_destination_preserved": True}
            finally:
                bad.write_bytes(ciphertext)

        if args.samples >= 62:
            # One publication (M2) already belongs to this epoch. The actual
            # Publish widget submits all further originals for the same roster.
            for sequence in range(2, 64):
                GROUPS.group_send(a, channel, f"Номер публикации {sequence:02d}")
            large = FILES.fixture(a, "канал-128.bin")
            GROUP_FILES.patterned(large, 128 * 1024 * 1024, 33)
            ready = GROUP_FILES.ready(a, channel, large)
            stop(b)
            old_text = "Последняя публикация уходящей эпохи"
            race = GROUPS.draft_race(a, d, channel, control, old_text, old_text, close=True)
            offline = race["receiver_event"]
            assert offline["head"] == after["head"]
            a = start("Publisher-reopened-at-rollover", a, control=control)
            GROUPS.open_group(a, channel)
            retained_draft = GROUPS.draft(a.wait(lambda view: GROUPS.draft(view, channel, old_text), 30), channel, old_text)
            assert retained_draft == race["protected"]
            a.click("group-send-check")
            reconciled = a.wait(lambda view: (slot := GROUPS.draft(view, channel, old_text)) and slot["pending"] is None, 25)
            assert GROUPS.draft(reconciled, channel, old_text)["stamp"] == retained_draft["stamp"]
            copies = GROUPS.group(reconciled, channel)["imports"]
            assert any(row["object"] == ready["object"] and row["revision"] == ready["revision"]
                       and row["status"] == "ready" for row in copies), copies
            refused = refuse_at_publication_commit(a, d, channel, ready, control)
            original = GROUP_FILES.send(a, channel, ready)
            assert original["request"] == refused["original"]
            rolled = GROUPS.wait_group(a, channel, "Active", 3)
            assert original["head"] == rolled["head"] and original["head"] != offline["head"]
            assert rolled["channel_audience"] == after["channel_audience"]
            stop(a)
            a = start("Publisher-after-rollover", a)
            GROUPS.open_group(a, channel)
            same_identity(original, GROUP_FILES.matching(a, channel, original, "local"))
            same_identity(offline, GROUPS.expect_group(a, channel, offline))
            b = start("Reader-B-after-rollover", b)
            GROUPS.open_group(b, channel)
            GROUPS.expect_group(b, channel, offline)
            wanted_b = GROUP_FILES.matching(b, channel, original, "available")
            wanted_d = GROUP_FILES.matching(d, channel, original, "available")
            result["rollover"] = {"old": offline, "new": original, "ready_object": ready["object"],
                                  "membership": rolled["channel_audience"], "late_receipt_fixture": race,
                                  "expired_at_commit": refused}
            record()

            ordinary_group = GROUPS.create_group(a, "Обычная группа рядом с каналом")
            GROUPS.open_group(a, ordinary_group)
            GROUPS.invite(a, b, ordinary_group, "B", 2, ())
            GROUPS.open_group(b, channel)
            GROUP_FILES.download(b, wanted_b)
            GROUP_FILES.download(d, wanted_d)
            wanted_b = GROUP_FILES.matching(b, channel, original, "downloading")
            wanted_d = GROUP_FILES.matching(d, channel, original, "downloading")
            ordinary = GROUPS.group_send(a, ordinary_group, "Сообщение группы при загрузке")[1]
            GROUPS.open_group(a, channel)
            posted = GROUPS.group_send(a, channel, "Публикация канала при загрузке")[1]
            GROUPS.expect_group(d, channel, posted)
            a.select("B")
            b.select("Publisher")
            for sample in range(args.samples):
                text = f"Сообщение при передаче файла канала {sample:03d}"
                GROUPS.stage_load_message(a, text, evidence / "load-input-retries.jsonl")
                watch = b.command("watch", text=text)
                b.until(lambda event: event["kind"] == "watching" and event["seq"] == watch)
                button = a.ready_widget("send", 30)
                sent_at = time.perf_counter()
                click = a.command("click", widget="send", id=button["id"])
                a.until(lambda event: event["kind"] == "frame" and event["seq"] == click)
                rendered_at, rendered = b.until(lambda event: event["kind"] == "render" and event["seq"] == watch, 30)
                assert rendered["witness"]["passed"]
                result["latency"].append({
                    "sample": sample, "ms": (rendered_at - sent_at) * 1000, "start": sent_at,
                    "render": rendered_at, "event": rendered["witness"]["event_id"],
                    "b_parts": GROUP_FILES.local_parts(b, wanted_b["file"]["object"]),
                    "d_parts": GROUP_FILES.local_parts(d, wanted_d["file"]["object"]),
                })
            times = sorted(row["ms"] for row in result["latency"]
                           if 0 < row["b_parts"] < 512 and 0 < row["d_parts"] < 512)
            result["load"] = {"qualifying": len(times), "p95_ms": times[math.ceil(0.95 * len(times)) - 1] if times else None,
                              "max_ms": max(times) if times else None, "channel_text": posted["id"], "group_text": ordinary["id"]}
            history = b.history()
            rendered_ids = {row["event"] for row in result["latency"]}
            stored_ids = {row.get("event_id", row.get("event")) for row in history}
            assert len(rendered_ids) == args.samples and rendered_ids <= stored_ids
            result["load"]["render_history_matches"] = len(rendered_ids)
            for key in ("b_parts", "d_parts"):
                assert result["latency"][-1][key] > result["latency"][0][key]
            record()
            GROUPS.open_group(b, ordinary_group)
            GROUPS.expect_group(b, ordinary_group, ordinary)
            for reader in (b, d):
                GROUPS.open_group(reader, channel)
                received = GROUP_FILES.matching(reader, channel, original, "verified", 420)
                destination = GROUP_FILES.save(reader, channel, received, f"{reader.name}-канал.bin")
                GROUP_FILES.saved(reader, channel, destination.name)
                result.setdefault("large", []).append(FILES.same_file(large, destination))
            assert len(times) >= 62 and result["load"]["p95_ms"] < 500 and result["load"]["max_ms"] <= 2000
        GROUPS.open_group(a, channel)
        oversize = FILES.fixture(a, "канал-сверх-лимита.bin")
        with oversize.open("wb") as stream:
            stream.truncate(128 * 1024 * 1024 + 1)
        before_imports = GROUPS.group(a.inspect(), channel)["imports"]
        FILES.pick(a, oversize.name, False)
        a.click("group-attachment")
        refused = a.wait(lambda view: GROUPS.group(view, channel)["file_import_notice"] == "failed", 30)
        assert GROUPS.group(refused, channel)["imports"] == before_imports
        result["oversize"] = {"bytes": oversize.stat().st_size, "reserved": False}
        zero = FILES.fixture(a, "пустая-публикация.bin")
        zero.write_bytes(b"")
        empty = GROUP_FILES.send(a, channel, GROUP_FILES.ready(a, channel, zero))
        GROUP_FILES.matching(d, channel, empty, "available")
        GROUP_FILES.download(b, GROUP_FILES.matching(b, channel, empty, "available"))
        empty = GROUP_FILES.matching(b, channel, empty, "verified")
        empty_saved = GROUP_FILES.save(b, channel, empty, "пустая-сохранённая.bin")
        GROUP_FILES.saved(b, channel, empty_saved.name)
        result["empty"] = FILES.same_file(zero, empty_saved)

        stop(b)
        last_before_removal = GROUPS.group_send(a, channel, "Исходная публикация перед исключением D")[1]
        removed = GROUPS.remove_member(a, channel, d.inspect()["account"])
        GROUPS.wait_group(d, channel, "Removed")
        remaining = GROUPS.wait_group(a, channel, "Active", 2)
        b = start("Reader-B-after-removal", b)
        GROUPS.open_group(b, channel)
        GROUPS.expect_group(b, channel, last_before_removal)
        assert GROUPS.wait_group(b, channel, "Active", 2)["head"] == remaining["head"]
        GROUPS.invite(a, d, channel, "D", 3, (b,))
        assert not any(member["id"] == removed for member in GROUPS.group(d.inspect(), channel)["members"])
        old_file = GROUP_FILES.matching(d, channel, empty, "blocked")
        assert not old_file["file"]["can_download"] and old_file["file"]["object"] is None
        result["removal_and_rejoin"] = {"old_leaf": removed, "old_event": last_before_removal["id"],
                                        "continued_head": remaining["head"], "old_file_blocked": empty["id"]}
        stop(b)
        final_post = GROUPS.group_send(a, channel, "Последняя публикация перед закрытием")[1]
        a.click("group-leave")
        a.click("group-confirm")
        GROUPS.wait_group(a, channel, "Closed")
        GROUPS.wait_group(d, channel, "Closed")
        b = start("Reader-B-after-close", b)
        GROUPS.open_group(b, channel)
        GROUPS.expect_group(b, channel, final_post)
        GROUPS.wait_group(b, channel, "Closed")
        after_close = GROUP_FILES.matching(b, channel, empty, "verified")
        kept = GROUP_FILES.save(b, channel, after_close, "сохранён-после-закрытия.bin")
        GROUP_FILES.saved(b, channel, kept.name)
        result["close"] = {"retained_post": final_post["id"], "reader_phase": "Closed",
                           "verified_export": FILES.same_file(zero, kept)}
        if args.samples < 62:
            GROUPS.archive(d, channel)
            result["archive"] = {"retired_local_channel": channel}
        for window in (b, d, a):
            stop(window)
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
                    result.setdefault("cleanup_errors", []).append({"process": window.name, "error": str(error)})
            result["closures"].append({"process": window.name, "closure": window.closure})
        if result.get("cleanup_errors"):
            result["passed"] = False
        record()
        if "primary_error" not in result:
            assert not result.get("cleanup_errors"), result["cleanup_errors"]


if __name__ == "__main__":
    main()
