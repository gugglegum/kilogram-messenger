"""Disposable closed-group flows using the actual offscreen desktop widgets."""

import argparse
from concurrent.futures import ThreadPoolExecutor
import hashlib
import importlib.util
import json
import math
from pathlib import Path
import time


def load(name, file):
    source = Path(__file__).with_name(file)
    spec = importlib.util.spec_from_file_location(name, source)
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


FILES = load("files", "test-peer-chat-attachments.py")
DESKTOP = FILES.load_desktop_driver()


def group(view, identifier):
    return next((card for card in (view.get("groups") or {}).get("groups", [])
                 if card["id"] == identifier), None)


def page(view, identifier):
    raw = (view.get("groups") or {}).get("page")
    return raw if raw and raw["id"] == identifier else None


def row(view, identifier, text):
    current = page(view, identifier)
    return next((row for row in current["rows"] if row["text"] == text), None) if current else None


def wait_group(window, identifier, phase="Active", count=None):
    def exists(view):
        card = group(view, identifier)
        return card and card["phase"] == phase and (count is None or len(card["members"]) == count)
    return group(window.wait(exists, 100), identifier)


def open_group(window, identifier):
    window.click("group-open:" + identifier)
    return window.wait(lambda view: view["group_selection"] == identifier and page(view, identifier), 30)

def create_group(window, title):
    window.click("group-new")
    window.text("group-title", title)
    window.click("group-create")
    def card(view):
        return next((entry for entry in (view.get("groups") or {}).get("groups", [])
                     if entry["title"] == title), None)
    return card(window.wait(card, 30))["id"]

def archive(window, identifier):
    window.ready_widget("group-archive", 50)
    window.click("group-archive")
    window.click("group-archive-confirm")
    window.wait(lambda view: group(view, identifier) is None and not any(
        slot["group"] == identifier for slot in view["group_drafts"]), 40)

def remove_member(window, identifier, account):
    member = next(entry for entry in group(window.inspect(), identifier)["members"]
                  if entry["peer"]["account"] == account)
    tag = "group-remove:" + member["id"]
    if not window.widget(tag):
        window.click("group-member-list")
    window.click(tag)
    window.click("group-confirm")
    return member["id"]

def schedule(path, **entries):
    staged = path.with_suffix(".next")
    staged.write_text(json.dumps(entries), encoding="utf-8")
    until = time.perf_counter() + 2
    while True:
        try:
            staged.replace(path)
            return
        except PermissionError:
            if time.perf_counter() >= until:
                raise
            time.sleep(.017)

def barrier(window, path, point):
    hit = path.with_suffix(".group-hit")
    cutoff = min(window.deadline - 60, time.perf_counter() + 16)
    while time.perf_counter() < cutoff:
        if hit.is_file():
            try:
                details = json.loads(hit.read_bytes())
            except json.JSONDecodeError:
                details = {}
            if details.get("point") == point and details.get("pid") == window.process.pid:
                return
        time.sleep(.025)
    raise TimeoutError("group presenter barrier: " + point)

def replace_group_text(window, text):
    window.click("group-editor")
    widget = window.widget("group-editor")
    seq = window.command("text", widget="group-editor", id=widget["id"], text=text, replace=True)
    window.until(lambda event: event["kind"] == "frame" and event["seq"] == seq)

def stage_load_message(window, text, retry_log):
    before = window.wait(lambda view: view["selected"]
                         and view["draft_bytes"].get(view["selected"]) == 0, 15)
    selected = before["selected"]
    try:
        window.stage(text)
    except TimeoutError:
        after = window.inspect()
        def exact_draft(view):
            return next((slot for slot in view["drafts"] if slot["context"] == selected), None)
        assert after["selected"] == selected and after["draft_bytes"].get(selected) == 0, after
        assert exact_draft(after) == exact_draft(before) and not after.get("problem"), after
        assert all(row["text"] != text for row in [*after["history"], *after["pending"]]), after
        # A modeled edit was lost before any send gesture. Record the empty
        # readback and repeat this edit once, before the measurement begins.
        with retry_log.open("a", encoding="utf-8") as log:
            log.write(json.dumps({"actor": window.name, "text": text, "context": selected,
                                  "unchanged_empty_draft": exact_draft(after)}, ensure_ascii=False) + "\n")
        window.stage(text)

def draft_race(window, receiver, identifier, path, original, latest, close=False):
    replace_group_text(window, original)
    first = draft(window.wait(lambda view: draft(view, identifier, original), 20), identifier, original)
    try:
        schedule(path, pause="group-before-work")
        barrier(window, path, "group-before-work")
        window.click("group-send")
        replace_group_text(window, "Intermediate group edit")
        replace_group_text(window, latest)
        schedule(path, pause="group-before-receipt")
        barrier(window, path, "group-before-receipt")
        visible = window.wait(lambda view: (slot := draft(view, identifier, latest)) and slot["pending"], 20)
        pending = draft(visible, identifier, latest)
        assert pending["stamp"]["revision"] > first["stamp"]["revision"]
        assert pending["pending"]["stamp"] == first["stamp"]
        received = receiver.wait(lambda view: row(view, identifier, original), 50)
        sent = row(received, identifier, original)
        assert sent["request"] == bytes(pending["pending"]["request"]).hex()
        assert latest == original or row(received, identifier, latest) is None
        if close:
            window.close()
        else:
            schedule(path)
            saved = window.wait(lambda view: (slot := draft(view, identifier, latest))
                                and slot["pending"] is None and row(view, identifier, original), 25)
            assert draft(saved, identifier, latest)["stamp"] == pending["stamp"]
        return {"original": first, "protected": pending, "receiver_event": sent, "closed_at_receipt": close}
    finally:
        schedule(path)


def invite(creator, candidate, identifier, label, size, continuing):
    assert group(creator.inspect(), identifier)["is_creator"]
    contact = next(row for row in creator.inspect()["contacts"] if row["label"] == label)
    action = "group-invite:" + contact["relationship"]
    if not creator.widget(action):
        creator.click("group-invite-list")
    creator.click(action)
    wait_group(candidate, identifier, "Invited")
    open_group(candidate, identifier)
    candidate.click("group-accept")
    for window in (creator, candidate, *continuing):
        wait_group(window, identifier, "Active", size)


def draft(window, identifier, text):
    return next((draft for draft in window.get("group_drafts", [])
                 if draft["group"] == identifier and draft["text"] == text), None)


def group_send(window, identifier, text, prepared=False):
    if not prepared:
        replace_group_text(window, text)
    window.wait(lambda view: draft(view, identifier, text), 15)
    button = window.ready_widget("group-send")
    started = time.perf_counter()
    seq = window.command("click", widget="group-send", id=button["id"])
    window.until(lambda event: event["kind"] == "frame" and event["seq"] == seq)
    saved = window.wait(lambda view: row(view, identifier, text) and draft(view, identifier, ""), 35)
    return started, row(saved, identifier, text)


def expect_group(window, identifier, expected):
    snapshot = window.wait(lambda view: row(view, identifier, expected["text"]), 70)
    matches = [event for event in page(snapshot, identifier)["rows"] if event["text"] == expected["text"]]
    assert len(matches) == 1, (window.name, expected["id"])
    actual = matches[0]
    assert (actual["id"], actual["request"], actual["head"]) == (expected["id"], expected["request"], expected["head"])
    return actual


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--exe", type=Path, required=True)
    parser.add_argument("--evidence", type=Path, required=True)
    parser.add_argument("--seconds", type=int, required=True)
    parser.add_argument("--samples", type=int, default=62)
    parser.add_argument("--background", action="store_true", required=True)
    parser.add_argument("--legacy-seed", action="store_true")
    parser.add_argument("--legacy-evidence", type=Path)
    parser.add_argument("--resume-pending", action="store_true")
    parser.add_argument("--legacy-refusal", action="store_true")
    args = parser.parse_args()
    out = args.evidence.resolve()
    out.mkdir(parents=True, exist_ok=False)
    deadline = time.perf_counter() + args.seconds
    actors = []
    result = {"latency": [], "membership": [], "group_load": [], "passed": False}

    def record():
        (out / "groups-result.json").write_text(json.dumps(result, ensure_ascii=False, indent=2), encoding="utf-8")

    def start(name, directory=None, control=None, ttl=1800):
        env = {"KILOGRAM_TEST_OD2_SCHEDULE": str(control)} if control else None
        window = DESKTOP.Window(args.exe, out, name, deadline, ttl=ttl, extra_env=env,
                                directory=directory, background=True)
        actors.append(window)
        window.create()
        return window

    try:
        if args.legacy_seed:
            a, b = start("A"), start("B")
            DESKTOP.pair(a, b, "B", fresh_stale_decisions=True)
            migration_text = "Сохранённое личное сообщение из профиля v4"
            a.send(migration_text)
            before = b.wait(lambda view: any(row["text"] == migration_text for row in view["history"]), 60)
            original = next(row for row in before["history"] if row["text"] == migration_text)
            legacy_draft = "Черновик из профиля v4"
            a.stage(legacy_draft)
            a.wait(lambda view: any(slot["saved"] and slot["text"] == legacy_draft for slot in view["drafts"]), 30)
            file = FILES.fixture(a, "migration-v4.bin")
            file.write_bytes(b"v4 retained attachment" + bytes(range(256)))
            original_file = FILES.receive(a, b, FILES.sent_file(a, file), set())
            FILES.wait_save(b, original_file)
            result["legacy"] = {"text":original,"file":original_file,"draft":legacy_draft,"headers":{}}
            for window in (a, b):
                window.close()
                header = json.loads((window.home / "setup.json").read_text(encoding="utf-8"))
                assert header["version"] == 4 and header["attachments"]["ready"]
                result["legacy"]["headers"][window.name] = header
            result["passed"] = True
            return
        if args.legacy_evidence:
            previous = args.legacy_evidence.resolve()
            parent = DESKTOP.ROOT / ".tmp/usable-peer-chat"
            assert previous.parent == parent and previous.name.startswith("gui-public-groups-legacy-")
            prior_outer = json.loads((previous / "outer.json").read_text(encoding="utf-8-sig"))
            assert prior_outer["passed"] and prior_outer["empty_owned_job"] and not prior_outer["forced"]
            case = previous / "gui-public-case"
            prior_result = json.loads((case / "groups-result.json").read_text(encoding="utf-8"))
            assert prior_result["passed"]
            legacy = prior_result["legacy"]
            snapshot_file = "before-resume.json" if args.resume_pending else "before-upgrade.json"
            snapshot = json.loads((previous / snapshot_file).read_text(encoding="utf-8-sig"))
            if args.resume_pending:
                assert snapshot["A"]["version"] == 5 and not snapshot["A"]["groups"]["ready"]
                assert snapshot["B"]["version"] == 4 and snapshot["B"]["groups"] is None
            for label in ("A", "B"):
                profile = case / label / "profile"
                vaults = list(profile.glob("account-*/device/state-vault.redb"))
                assert len(vaults) == 1
                for file in (profile / "setup.json", profile / "composer/state.dpapi", vaults[0]):
                    with file.open("rb") as stream:
                        hashes = snapshot[label]["files"] if args.resume_pending else snapshot[label]
                        assert hashlib.file_digest(stream, "sha256").hexdigest() == hashes[file.name]
            if args.legacy_refusal:
                rejected = DESKTOP.Window(args.exe, out, "A-predecessor-refusal", deadline,
                                          directory=case / "A", background=True)
                actors.append(rejected)
                rejected.wait(lambda view: view["lifecycle"] == "Failed", 30)
                rejected.close(expected_failure=True)
                profile = case / "A" / "profile"
                for file in (profile / "setup.json", profile / "composer/state.dpapi",
                             *profile.glob("account-*/device/state-vault.redb")):
                    with file.open("rb") as stream:
                        assert hashlib.file_digest(stream, "sha256").hexdigest() == snapshot["A"]["files"][file.name]
                result["refused_before_owner_start"] = rejected.closure
                result["passed"] = True
                return
            a, b = (start(label + "-converted", case / label) for label in ("A", "B"))
            for window, label, peer in ((a, "A", "B"), (b, "B", "A")):
                header = json.loads((window.home / "setup.json").read_text(encoding="utf-8"))
                before = legacy["headers"][label]
                assert header["version"] == 5 and header["groups"]["ready"]
                assert header["local_id"] == before["local_id"] and header["public"] == before["public"]
                assert header["attachments"] == before["attachments"] and header["composer"] == before["composer"]
                if args.resume_pending and label == "A":
                    expected = dict(snapshot["A"]["groups"], ready=True)
                    assert header["groups"] == expected
                    result["resumed_pending"] = expected
                window.select(peer)
                state = window.wait(lambda view: any(row["event_id"] == legacy["text"]["event_id"] for row in view["history"]), 60)
                preserved = next(row for row in state["history"] if row["event_id"] == legacy["text"]["event_id"])
                assert preserved["request_id"] == legacy["text"]["request_id"] and preserved["text"] == legacy["text"]["text"]
            a.wait(lambda view: any(slot["saved"] and slot["text"] == legacy["draft"] for slot in view["drafts"]), 40)
            FILES.wait_save(b, legacy["file"])
            destination = FILES.fixture(b, "conversion-output.bin")
            FILES.export(b, legacy["file"], "conversion-output.bin")
            b.wait(lambda view: view.get("file_action") == "saved", 90)
            result["migration_export"] = FILES.same_file(FILES.fixture(a, "migration-v4.bin"), destination)
            result["preserved_text"] = legacy["text"]["event_id"]
            result["preserved_file"] = legacy["file"]["event_id"]
            result["passed"] = True
            return
        control = out / "a-group-schedule.json"
        schedule(control)
        a = start("A", control=control)
        b, c, d = (start(label) for label in "BCD")
        for left, right, lname, rname in ((a,b,"A","B"), (a,c,"A","C"), (b,c,"B","C"),
                                          (a,d,"A","D"), (b,d,"B","D"), (c,d,"C","D")):
            DESKTOP.pair(left, right, rname, right_label=lname, fresh_stale_decisions=True)
        result["accounts"] = {window.name: window.inspect()["account"] for window in (a, b, c, d)}
        identifier = create_group(a, "Закрытая группа")
        result["group"] = identifier
        open_group(a, identifier)
        invite(a, b, identifier, "B", 2, ())
        result["draft_races"] = [
            draft_race(a, b, identifier, control, "Исходный X", "Новый Y"),
            draft_race(a, b, identifier, control, "Повторно набранный X", "Повторно набранный X", close=True),
        ]
        a = start("A-after-receipt-barrier", a.directory)
        open_group(a, identifier)
        equal = result["draft_races"][-1]
        reopened = a.wait(lambda view: (slot := draft(view, identifier, equal["protected"]["text"])) and slot["pending"], 20)
        assert draft(reopened, identifier, equal["protected"]["text"]) == equal["protected"]
        a.click("group-send-check")
        confirmed = a.wait(lambda view: (slot := draft(view, identifier, equal["protected"]["text"]))
                           and slot["pending"] is None, 25)
        assert draft(confirmed, identifier, equal["protected"]["text"])["stamp"] == equal["protected"]["stamp"]
        assert expect_group(a, identifier, equal["receiver_event"])["id"] == equal["receiver_event"]["id"]
        record()
        pre_join = group_send(a, identifier, "История только для первых участников")[1]
        expect_group(b, identifier, pre_join)
        invite(a, c, identifier, "C", 3, (b,))
        assert row(c.inspect(), identifier, pre_join["text"]) is None
        c.select("B")
        watch = b.command("watch", text="Текст пока C читает личный чат")
        b.until(lambda event: event["kind"] == "watching" and event["seq"] == watch)
        started, first = group_send(a, identifier, "Текст пока C читает личный чат")
        observed, rendered = b.until(lambda event: event["kind"] == "render" and event["seq"] == watch)
        assert rendered["witness"]["passed"] and rendered["witness"]["event_id"] == first["id"]
        result["group_render_ms"] = (observed - started) * 1000
        assert c.inspect()["group_selection"] is None
        open_group(c, identifier)
        expect_group(c, identifier, first)
        a.click("group-attachment")
        a.wait(lambda view: (view.get("groups") or {}).get("notice") == "Вложения в группах пока недоступны", 30)
        result["membership"].append({"epoch":first["head"],"three_members":True,"background_event":first["id"]})
        record()

        concurrent = ("Независимый текст B", "Независимый текст C")
        b.text("group-editor", concurrent[0])
        c.text("group-editor", concurrent[1])
        with ThreadPoolExecutor(max_workers=2) as pool:
            sends = [pool.submit(group_send, window, identifier, text, True)
                     for window, text in zip((b, c), concurrent)]
            events = [send.result()[1] for send in sends]
        for window in (a, b, c):
            for event in events:
                expect_group(window, identifier, event)
        orders = [[event["id"] for event in page(window.inspect(), identifier)["rows"]
                   if event["text"] in concurrent] for window in (a, b, c)]
        assert all(len(order) == 2 and order == orders[0] for order in orders)
        result["concurrent_order"] = orders

        b.close()
        queued = group_send(a, identifier, "Сохраняется пока B офлайн")[1]
        assert len(queued["delivery"]) == 2
        queued_to_b = next(delivery for delivery in queued["delivery"]
                           if delivery["peer"]["account"] == result["accounts"]["B"])
        assert queued_to_b["wire"] and queued_to_b["state"] in ("Queued", "Unknown")
        expect_group(c, identifier, queued)
        a.close()
        a = start("A-reopened", a.directory)
        open_group(a, identifier)
        a_reopened = expect_group(a, identifier, queued)
        assert next(delivery for delivery in a_reopened["delivery"]
                    if delivery["peer"]["account"] == result["accounts"]["B"])["wire"] == queued_to_b["wire"]
        b = start("B-reopened", b.directory)
        open_group(b, identifier)
        expect_group(b, identifier, queued)
        result["offline"] = queued
        invite(a, d, identifier, "D", 4, (b, c))
        assert row(d.inspect(), identifier, queued["text"]) is None
        a.close()
        offline_creator = group_send(c, identifier, "Доставка без создателя")[1]
        expect_group(b, identifier, offline_creator)
        expect_group(d, identifier, offline_creator)
        a = start("A-returned", a.directory)
        open_group(a, identifier)
        expect_group(a, identifier, offline_creator)
        result["creator_offline"] = offline_creator
        record()

        a.select("B")
        b.select("A")
        source = FILES.fixture(a, "под-нагрузкой.bin")
        block = bytes(range(256)) * 4096
        with source.open("wb") as file:
            for _ in range(128):
                file.write(block)
        incoming = FILES.receive(a, b, FILES.sent_file(a, source), set())
        event = incoming["event_id"]
        b.wait(lambda view: any(copy["event"] == event and (copy["chunks"] or 0) > 0
                                 for copy in view.get("files", [])), 90)
        for sample in range(args.samples):
            text = f"Личный под нагрузкой {sample:03d}"
            group_text = f"Групповой под нагрузкой {sample:03d}"
            stage_load_message(a, text, out / "load-input-retries.jsonl")
            c.text("group-editor", group_text)
            c.wait(lambda view: draft(view, identifier, group_text), 15)
            watch = b.command("watch", text=text)
            b.until(lambda notice: notice["kind"] == "watching" and notice["seq"] == watch)
            a.ready_widget("send")
            group_button = c.ready_widget("group-send")
            group_tick = time.perf_counter()
            group_seq = c.command("click", widget="group-send", id=group_button["id"])
            start_tick = time.perf_counter()
            direct_seq = a.command("click", widget="send", id=a.widget("send")["id"])
            a.until(lambda notice: notice["kind"] == "frame" and notice["seq"] == direct_seq)
            visible_tick, rendered = b.until(lambda notice: notice["kind"] == "render" and notice["seq"] == watch, 30)
            assert rendered["witness"]["passed"]
            snapshot = next(copy for copy in b.inspect()["files"] if copy["event"] == event)
            result["latency"].append({"sample":sample, "ms":(visible_tick-start_tick)*1000,
                                      "start":start_tick,"render":visible_tick,"event":rendered["witness"]["event_id"],
                                      "file_state":snapshot["state"],"chunks":snapshot["chunks"],"group_start":group_tick})
            c.until(lambda notice: notice["kind"] == "frame" and notice["seq"] == group_seq)
            sent = row(c.wait(lambda view: row(view, identifier, group_text) and draft(view, identifier, ""), 30),
                       identifier, group_text)
            result["group_load"].append(expect_group(d, identifier, sent)["id"])
            record()
        times = sorted(mark["ms"] for mark in result["latency"] if mark["file_state"] == "downloading")
        result["p95_ms"] = times[math.ceil(0.95 * len(times)) - 1] if times else None
        result["max_ms"] = max(times) if times else None
        if args.samples >= 62:
            assert len(times) >= 62 and result["p95_ms"] < 500 and result["max_ms"] <= 2000, result
        FILES.wait_save(b, incoming)
        destination = FILES.fixture(b, source.name)
        FILES.export(b, incoming, source.name)
        b.wait(lambda view: view.get("file_action") == "saved", 90)
        result["direct_export"] = FILES.same_file(source, destination)
        local_original = b"explicitly replace this local version"
        destination.write_bytes(local_original)
        FILES.wait_save(b, incoming)
        FILES.export(b, incoming, source.name)
        b.ready_widget("file-replace", 30)
        assert destination.read_bytes() == local_original
        b.click("file-replace")
        b.wait(lambda view: view.get("file_action") == "saved", 90)
        result["direct_confirmed_replacement"] = FILES.same_file(source, destination)

        open_group(a, identifier)
        open_group(b, identifier)
        prior_d = wait_group(d, identifier)
        d.close()
        d_account = result["accounts"]["D"]
        d_member = next(member for member in group(a.inspect(), identifier)["members"] if member["peer"]["account"] == d_account)
        a.click("group-member-list")
        a.click("group-remove:" + d_member["id"])
        a.click("group-confirm")
        wait_group(a, identifier, "Active", 3)
        wait_group(b, identifier, "Active", 3)
        wait_group(c, identifier, "Active", 3)
        removed = group_send(a, identifier, "После исключения D")[1]
        assert all(delivery["peer"]["account"] != d_account for delivery in removed["delivery"])
        d = start("D-reopened", d.directory)
        wait_group(d, identifier, "Removed")
        open_group(d, identifier)
        assert row(d.inspect(), identifier, removed["text"]) is None
        invite(a, d, identifier, "D", 4, (b, c))
        new_d = wait_group(d, identifier)
        assert new_d["head"] != prior_d["head"]
        assert next(member for member in new_d["members"] if member["local"])["id"] != d_member["id"]
        assert row(d.inspect(), identifier, removed["text"]) is None
        result["membership"].append({"removed":d_member["id"],"new_head":new_d["head"],"private_event":removed["id"]})
        protected = "Защищённый черновик группы"
        c.text("group-editor", protected)
        c.wait(lambda view: draft(view, identifier, protected), 25)
        c.close()
        c = start("C-reopened", c.directory)
        open_group(c, identifier)
        c.wait(lambda view: draft(view, identifier, protected), 25)
        c.live("A")
        a.live("C")
        assert json.loads((c.home / "setup.json").read_text(encoding="utf-8"))["version"] == 5
        result["retained_draft"] = True
        result["resources"] = {window.name: window.inspect()["groups"]["resources"] for window in (a, b, c, d)}
        assert all(resource["peak_group_turns"] <= 1 and resource["peak_mailbox"] <= resource["mailbox_limit"]
                   for resource in result["resources"].values())
        assert result["resources"][a.name]["peak_group_turns"] == result["resources"][b.name]["peak_group_turns"] == 1
        # Leave is persisted at the old exact member/head while the creator
        # is offline. Two separate reopens make the delivery order deterministic.
        a.close()
        d.click("group-leave")
        d.click("group-confirm")
        left = wait_group(d, identifier, "Left")
        d.close()
        a = start("A-before-terminal", a.directory)
        # Confirm the existing carrier has resumed after the creator opens.
        # B still stops before either Commit so it misses both transitions.
        a.live("C")
        c.live("A")
        b.close()
        open_group(a, identifier)
        remove_member(a, identifier, result["accounts"]["C"])
        advanced = wait_group(a, identifier, "Active", 3)
        assert advanced["head"]["epoch"] == left["head"]["epoch"] + 1
        wait_group(c, identifier, "Removed")
        d = start("D-before-leave-delivery", d.directory)
        converged = wait_group(a, identifier, "Active", 2)
        removed_d = wait_group(d, identifier, "Removed")
        assert removed_d["head"] == converged["head"]
        a.click("group-leave")
        a.click("group-confirm")
        closed = wait_group(a, identifier, "Closed")
        assert closed["head"]["epoch"] == converged["head"]["epoch"] + 1
        a.close()
        a = start("A-terminal-reopened", a.directory)
        b = start("B-terminal-lagging", b.directory)
        assert wait_group(b, identifier, "Closed")["head"] == closed["head"]
        result["leave_and_close"] = {"old_leave": left["head"], "independent_commit": advanced["head"],
                                     "removed": removed_d["head"], "lagging_converged": closed["head"]}

        permanent = create_group(a, "Независимая группа")
        open_group(a, permanent)
        invite(a, b, permanent, "B", 2, ())
        neighbor_message = group_send(a, permanent, "История соседней группы сохраняется")[1]
        expect_group(b, permanent, neighbor_message)
        neighbor_text = "Черновик соседней группы сохраняется"
        replace_group_text(a, neighbor_text)
        neighbor_draft = draft(a.wait(lambda view: draft(view, permanent, neighbor_text), 20),
                               permanent, neighbor_text)
        old_ids = [identifier]
        for index in range(6):
            disposable = create_group(a, f"Архив для удаления {index}")
            assert disposable not in old_ids
            old_ids.append(disposable)
            open_group(a, disposable)
            if index == 0:
                contact = next(row for row in a.inspect()["contacts"] if row["label"] == "C")
                if not a.widget("group-invite:" + contact["relationship"]):
                    a.click("group-invite-list")
                a.click("group-invite:" + contact["relationship"])
                wait_group(c, disposable, "Invited")
                open_group(c, disposable)
                c.click("group-decline")
                wait_group(c, disposable, "Closed")
                archive(c, disposable)
            a.click("group-leave")
            a.click("group-confirm")
            wait_group(a, disposable, "Closed")
            archive(a, disposable)
            wait_group(a, permanent, "Active")
        a.close()
        a = start("A-after-archive", a.directory)
        catalogue = a.wait(lambda view: group(view, permanent), 30)
        assert group(catalogue, permanent)["phase"] == "Active"
        assert not any(group(catalogue, retired) for retired in old_ids[1:])
        open_group(a, permanent)
        assert expect_group(a, permanent, neighbor_message)["id"] == neighbor_message["id"]
        reopened_draft = a.wait(lambda view: draft(view, permanent, neighbor_text), 20)
        assert draft(reopened_draft, permanent, neighbor_text) == neighbor_draft
        result["archive"] = {"active": permanent, "retired": old_ids[1:], "reopened": True,
                             "declined_then_archived": True, "neighbor_event": neighbor_message["id"],
                             "neighbor_draft": neighbor_draft}
        a.close()
        b.close()
        c.close()
        d.close()
        record()

        # A separate two-device group gives a genuine expiry for every
        # signed carrier permission, independent of the four-device flow.
        x, y = start("X", ttl=48), start("Y", ttl=48)
        DESKTOP.pair(x, y, "Y", right_label="X")
        expiry_group = create_group(x, "Группа со срочным разрешением")
        open_group(x, expiry_group)
        invite(x, y, expiry_group, "Y", 2, ())
        allowed = group_send(x, expiry_group, "С действующим разрешением")[1]
        expect_group(y, expiry_group, allowed)
        def all_expired(view):
            return bool(view["contacts"]) and all(
                not context["permission_current"] for contact in view["contacts"]
                for context in contact["contexts"])
        x.wait(all_expired, 80)
        y.wait(all_expired, 20)
        refused = "Черновик после истечения разрешения"
        x.text("group-editor", refused)
        x.wait(lambda view: draft(view, expiry_group, refused), 15)
        old_history = page(x.inspect(), expiry_group)["rows"]
        x.click("group-send")
        blocked = x.wait(lambda view: (slot := draft(view, expiry_group, refused))
                         and slot["pending"] and "требует действующих разрешений" in
                         ((view.get("groups") or {}).get("notice") or ""), 25)
        assert page(blocked, expiry_group)["rows"] == old_history
        original = draft(blocked, expiry_group, refused)
        x.click("group-send-check")
        x.wait(lambda view: "Отправка отсутствует" in ((view.get("groups") or {}).get("notice") or ""), 25)
        approvals = DESKTOP.renew(x, y, "Y", right_label="X")
        assert len(approvals) == 2, approvals
        open_group(x, expiry_group)
        open_group(y, expiry_group)
        assert draft(x.inspect(), expiry_group, refused) == original
        assert row(y.inspect(), expiry_group, refused) is None
        x.click("group-send-keep")
        x.wait(lambda view: (slot := draft(view, expiry_group, refused)) and slot["pending"] is None, 25)
        fresh = group_send(x, expiry_group, refused, prepared=True)[1]
        assert fresh["request"] != bytes(original["pending"]["request"]).hex()
        expect_group(y, expiry_group, fresh)
        result["permission"] = {"genuine_expiry": True, "blocked_notice": blocked["groups"]["notice"],
                                "retained": original, "allowed_before": allowed["id"],
                                "renewal_decisions": approvals, "allowed_after": fresh["id"]}
        result["passed"] = True
    except Exception as error:
        result["error"] = repr(error)
        raise
    finally:
        closure_errors = []
        for actor in reversed(actors):
            try:
                actor.close()
            except Exception as error:
                closure_errors.append((actor.name, repr(error)))
        result["closures"] = [actor.closure for actor in actors]
        result["closure_errors"] = closure_errors
        if closure_errors:
            result["passed"] = False
        record()
        if closure_errors and "error" not in result:
            raise RuntimeError(closure_errors)


if __name__ == "__main__":
    main()
