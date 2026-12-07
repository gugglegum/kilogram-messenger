"""Disposable group file messages through the offscreen desktop and actual transport."""

import argparse
import hashlib
import importlib.util
import json
import math
from pathlib import Path
import time
import traceback


def load_groups():
    path = Path(__file__).with_name("test-peer-chat-groups.py")
    spec = importlib.util.spec_from_file_location("peer_chat_groups", path)
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


GROUPS = load_groups()
FILES = GROUPS.FILES
DESKTOP = GROUPS.DESKTOP


def file_row(view, group, name, event_id=None, object_id=None):
    history = GROUPS.page(view, group)
    return next((row for row in history["rows"] if (row.get("file") or {}).get("name") == name
                 and (event_id is None or row["id"] == event_id)
                 and (object_id is None or row["file"]["object"] == object_id)), None) if history else None


def observe_file(window, group, name, status=None, limit=90, event_id=None, object_id=None):
    view = window.wait(lambda view: (row := file_row(view, group, name, event_id, object_id))
                       and (status is None or row["file"]["status"] == status), limit)
    return file_row(view, group, name, event_id, object_id)


def ready(window, group, source):
    window.ready_widget("group-attachment", 90)
    FILES.pick(window, source.name, False)
    window.click("group-attachment")
    view = window.wait(lambda view: (card := GROUPS.group(view, group)) and any(
        row["name"] == source.name and row["status"] == "ready" for row in card["imports"]), 120)
    return next(row for row in GROUPS.group(view, group)["imports"] if row["name"] == source.name and row["status"] == "ready")


def send(window, group, prepared):
    window.click("group-file-send:" + prepared["object"])
    row = observe_file(window, group, prepared["name"], "local", object_id=prepared["object"])
    assert row["file"]["object"] == prepared["object"] and row["request"]
    return row


def matching(window, group, origin, status=None, seconds=90):
    row = observe_file(window, group, origin["file"]["name"], status, seconds, event_id=origin["id"])
    assert (row["id"], row["head"], row["request"]) == (origin["id"], origin["head"], origin["request"])
    return row


def show_history_control(window, tag):
    def center(widget):
        return (widget["rect"][1] + widget["rect"][3]) / 2

    def reveal(_):
        target = window.widget(tag)
        if target and target["enabled"] and target["eligible_center"]:
            return True
        if not target or not target["enabled"]:
            return False
        anchors = [widget for widget in window.frame["widgets"] if widget["eligible_center"]
                   and widget["tag"].startswith(("group-file:", "group-row:"))]
        if not anchors:
            return False
        anchor = min(anchors, key=lambda widget: abs(center(widget) - center(target)))
        shift = center(anchor) - center(target)
        points = int(math.copysign(min(240, max(32, abs(shift))), shift))
        sequence = window.command("scroll-group-history", widget=anchor["tag"], id=anchor["id"], points=points)
        window.until(lambda event: event["kind"] == "frame" and event["seq"] == sequence)
        return False

    window.wait(reveal, 30)


def download(window, row):
    tag = "group-download:" + row["id"]
    show_history_control(window, tag)
    window.click(tag)

def open_forward(window, event):
    menu = "revision-actions:" + event
    show_history_control(window, menu)
    window.click(menu)
    window.click("forward-select:" + event)
    window.wait(lambda view: (view["forward"]["status"] or {}).get("state") == "empty", 30)


def forward_to(window, event, title, *, already_open=False):
    if not already_open:
        open_forward(window, event)
    window.click("forward-choice:" + title)
    prepared = window.wait(lambda view: (view["forward"]["status"] or {}).get("state") == "prepared", 120)
    request = prepared["forward"]["status"]["request"]
    window.click("forward-send")
    accepted = window.wait(lambda view: (view["forward"]["status"] or {}).get("state") == "accepted", 90)
    assert accepted["forward"]["status"]["request"] == request
    window.click("forward-dismiss")
    return request


def save(window, group, row, name):
    show_history_control(window, "group-save:" + row["id"])
    path = FILES.fixture(window, name)
    FILES.pick(window, name, True)
    window.click("group-save:" + row["id"])
    return path


def saved(window, group, name, status="Saved"):
    return window.wait(lambda view: any(row["result"] == status and row["destination"].endswith(name)
                                       for row in GROUPS.group(view, group)["exports"]), 90)


def patterned(path, size, offset):
    block = bytes((value + offset) % 256 for value in range(256)) * 1024
    with path.open("wb") as stream:
        for _ in range(size // len(block)):
            stream.write(block)
        stream.write(block[:size % len(block)])


def profile_files(directory):
    profile = directory / "profile"
    vaults = list(profile.glob("account-*/device/state-vault.redb"))
    assert len(vaults) == 1
    return {str(path.relative_to(directory)): hashlib.sha256(path.read_bytes()).hexdigest()
            for path in (profile / "setup.json", profile / "composer/state.dpapi", vaults[0])}


def local_parts(window, object_id):
    assert object_id and len(object_id) == 64
    root = window.home / "attachments-v1" / object_id
    return sum(1 for path in root.iterdir() if path.is_file() and len(path.name) == 3
               and all(char in "0123456789abcdef" for char in path.name)) if root.is_dir() else 0


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--exe", type=Path, required=True)
    parser.add_argument("--evidence", type=Path, required=True)
    parser.add_argument("--seconds", type=int, required=True)
    parser.add_argument("--samples", type=int, default=62)
    parser.add_argument("--background", action="store_true", required=True)
    parser.add_argument("--seed-v5", action="store_true")
    parser.add_argument("--v5-evidence", type=Path)
    parser.add_argument("--v6-refusal", type=Path)
    parser.add_argument("--mixed-v5", type=Path)
    parser.add_argument("--membership", action="store_true")
    options = parser.parse_args()
    evidence = options.evidence.resolve()
    evidence.mkdir(parents=True, exist_ok=False)
    deadline = time.perf_counter() + options.seconds
    processes = []
    result = {"passed": False, "latency": [], "membership": [], "small": [], "closures": []}

    def record():
        (evidence / "group-files-result.json").write_text(json.dumps(result, indent=2, ensure_ascii=False), encoding="utf-8")

    def start(name, previous=None, directory=None, ttl=1800, executable=None):
        window = DESKTOP.Window(executable or options.exe, evidence, name, deadline, ttl=ttl,
                                directory=previous.directory if previous else directory, background=True)
        processes.append(window)
        window.create()
        return window

    try:
        if options.mixed_v5:
            assert options.mixed_v5.resolve() == DESKTOP.ROOT / ".tmp/usable-peer-chat/gui-bin-v5-compat/kilogram-windows.exe"
            a, b = start("A"), start("B-v5", executable=options.mixed_v5)
            DESKTOP.pair(a, b, "B", right_label="A")
            identifier = GROUPS.create_group(a, "Совместимая группа")
            GROUPS.open_group(a, identifier)
            GROUPS.invite(a, b, identifier, "B", 2, ())
            mixed = {}
            for sender, receiver, label in ((a, b, "Новый клиент"), (b, a, "Клиент v5")):
                original = GROUPS.group_send(sender, identifier, label)[1]
                GROUPS.expect_group(receiver, identifier, original)
                mixed[label] = original["id"]
            view = a.inspect()
            assert not GROUPS.group(view, identifier)["files_ready"]
            assert not a.widget("group-attachment")["enabled"]
            a.select("B")
            b.select("A")
            source = FILES.fixture(a, "mixed-personal.bin")
            patterned(source, 49163, 29)
            direct = FILES.receive(a, b, FILES.sent_file(a, source), set())
            FILES.wait_save(b, direct)
            output = FILES.fixture(b, "mixed-personal-export.bin")
            FILES.export(b, direct, output.name)
            b.wait(lambda view: view.get("file_action") == "saved", 90)
            result["mixed_v5"] = {"group_text": mixed, "disabled_group_file": True,
                                  "personal": FILES.same_file(source, output)}
            assert json.loads((b.home / "setup.json").read_text(encoding="utf-8"))["version"] == 5
            b.close()
            b = start("B-updated", previous=b)
            GROUPS.open_group(a, identifier)
            GROUPS.open_group(b, identifier)
            after = FILES.fixture(a, "mixed-group.bin")
            patterned(after, 32921, 43)
            row = send(a, identifier, ready(a, identifier, after))
            download(b, matching(b, identifier, row, "available"))
            output = save(b, identifier, matching(b, identifier, row, "verified"), "mixed-group-export.bin")
            saved(b, identifier, output.name)
            result["mixed_v5"]["updated_group"] = {"event": row["id"], **FILES.same_file(after, output)}
            assert json.loads((b.home / "setup.json").read_text(encoding="utf-8"))["version"] == 6
            a.close()
            b.close()
            result["passed"] = True
            return
        if options.seed_v5:
            a, b = start("A"), start("B")
            DESKTOP.pair(a, b, "B")
            group = GROUPS.create_group(a, "Архив профиля v5")
            GROUPS.open_group(a, group)
            GROUPS.invite(a, b, group, "B", 2, ())
            text = GROUPS.group_send(a, group, "Групповая история профиля v5")[1]
            GROUPS.expect_group(b, group, text)
            a.select("B")
            b.select("A")
            source = FILES.fixture(a, "копия-v5.bin")
            patterned(source, 33887, 47)
            direct = FILES.receive(a, b, FILES.sent_file(a, source), set())
            FILES.wait_save(b, direct)
            GROUPS.open_group(a, group)
            draft = "Черновик группы из v5"
            a.text("group-editor", draft)
            a.wait(lambda view: GROUPS.draft(view, group, draft), 25)
            result["legacy"] = {"group": group, "text": text, "draft": draft, "direct": direct, "profiles": {}}
            for window in (a, b):
                window.close()
                header = json.loads((window.home / "setup.json").read_text(encoding="utf-8"))
                assert header["version"] == 5 and header["groups"]["ready"]
                result["legacy"]["profiles"][window.name] = {"header": header, "hashes": profile_files(window.directory)}
            result["passed"] = True
            return
        if options.v5_evidence:
            parent = options.v5_evidence.resolve()
            assert parent.parent == DESKTOP.ROOT / ".tmp/usable-peer-chat" and parent.name.startswith("gui-public-group-files-v5-")
            outer = json.loads((parent / "outer.json").read_text(encoding="utf-8-sig"))
            assert outer["passed"] and outer["empty_owned_job"] and not outer["forced"]
            old = parent / "gui-public-case"
            legacy = json.loads((old / "group-files-result.json").read_text(encoding="utf-8"))["legacy"]
            if options.v6_refusal:
                conversion = options.v6_refusal.resolve()
                assert conversion.parent == parent.parent and conversion.name.startswith("gui-public-group-files-v6-")
                receipt = json.loads((conversion / "outer.json").read_text(encoding="utf-8-sig"))
                converted = json.loads((conversion / "gui-public-case/group-files-result.json").read_text(encoding="utf-8"))
                assert receipt["passed"] and converted["passed"]
                profile = old / "A"
                before = profile_files(profile)
                assert before == converted["v6_profiles"]["A"]
                window = DESKTOP.Window(options.exe, evidence, "A-old-image-refusal", deadline,
                                        directory=profile, background=True)
                processes.append(window)
                state = window.wait(lambda view: view["lifecycle"] == "Failed", 50)
                assert any(marker in state.get("problem", "") for marker in (
                    "group_files", "Unsupported account header", "Неизвестный формат профиля"))
                window.close(expected_failure=True)
                assert profile_files(profile) == before
                result["refusal"] = {"problem": state["problem"], "retained": before}
                result["passed"] = True
                return
            for name in "AB":
                assert profile_files(old / name) == legacy["profiles"][name]["hashes"]
            a, b = (start(name + "-converted", directory=old / name) for name in "AB")
            for name, window in (("A", a), ("B", b)):
                prev = legacy["profiles"][name]["header"]
                header = json.loads((window.home / "setup.json").read_text(encoding="utf-8"))
                assert header["version"] == 6 and header["group_files"]["ready"]
                assert all(header[field] == prev[field] for field in ("local_id", "public", "groups", "attachments", "composer"))
                GROUPS.open_group(window, legacy["group"])
                GROUPS.expect_group(window, legacy["group"], legacy["text"])
            a.wait(lambda view: GROUPS.draft(view, legacy["group"], legacy["draft"]), 25)
            b.select("A")
            FILES.wait_save(b, legacy["direct"])
            FILES.fixture(b, "после-v6.bin")
            FILES.export(b, legacy["direct"], "после-v6.bin")
            b.wait(lambda view: view.get("file_action") == "saved", 90)
            result["migrated"] = {"group_event": legacy["text"]["id"], "direct_event": legacy["direct"]["event_id"],
                                  "export": FILES.same_file(FILES.fixture(a, "копия-v5.bin"), FILES.fixture(b, "после-v6.bin"))}
            b.close()
            # Model unavailable attachment storage on the same Ready profile.
            # Keep the original encrypted directory for the evidence.
            store = b.home / "attachments-v1"
            store.rename(b.home / "attachments-v1-preserved")
            store.write_bytes(b"disposable file where the attachment directory is expected")
            b = start("B-storage-unavailable", b)
            GROUPS.open_group(a, legacy["group"])
            GROUPS.open_group(b, legacy["group"])
            GROUPS.expect_group(b, legacy["group"], legacy["text"])
            follow = GROUPS.group_send(a, legacy["group"], "Текст после отказа файлового хранилища")[1]
            GROUPS.expect_group(b, legacy["group"], follow)
            result["migrated"]["unavailable_storage_text"] = follow["id"]
            a.close()
            b.close()
            result["v6_profiles"] = {name: profile_files(old / name) for name in "AB"}
            result["passed"] = True
            return
        a, b, c, d = (start(name) for name in "ABCD")
        for left, right, lname, rname in ((a, b, "A", "B"), (a, c, "A", "C"), (b, c, "B", "C"),
                                        (a, d, "A", "D"), (b, d, "B", "D"), (c, d, "C", "D")):
            DESKTOP.pair(left, right, rname, right_label=lname)
        result["accounts"] = {name: window.inspect()["account"] for name, window in zip("ABCD", (a, b, c, d))}
        identifier = GROUPS.create_group(a, "Файлы закрытой группы")
        result["group"] = identifier
        GROUPS.open_group(a, identifier)
        GROUPS.invite(a, b, identifier, "B", 2, ())
        GROUPS.invite(a, c, identifier, "C", 3, (b,))
        GROUPS.open_group(b, identifier)
        GROUPS.open_group(c, identifier)
        if options.membership:
            size = 24 * 1024 * 1024
            a_file = FILES.fixture(a, "состав-исходный.bin")
            patterned(a_file, size, 17)
            outgoing = send(a, identifier, ready(a, identifier, a_file))
        else:
            draft = "Групповой черновик остаётся после файла"
            a.text("group-editor", draft)
            a.wait(lambda view: GROUPS.draft(view, identifier, draft), 25)

            # Edit the source only after the actual worker has published Ready. Both
            # recipients are offline when we submit and while the author reopens.
            original = FILES.fixture(a, "неизменяемый.bin")
            expected = FILES.fixture(a, "неизменяемый-ожидаемый.bin")
            patterned(original, 256 * 1024 + 73, 11)
            patterned(expected, 256 * 1024 + 73, 11)
            prepared = ready(a, identifier, original)
            original.write_bytes(b"edited after Ready")
            if options.samples != 1:
                b.close()
                c.close()
            first = send(a, identifier, prepared)
            assert len(first["delivery"]) == 2
            if options.samples != 1:
                assert all(row["wire"] for row in first["delivery"])
                a.close()
                a = start("A-original-reopened", a)
                GROUPS.open_group(a, identifier)
                reopened = matching(a, identifier, first, "local")
                assert reopened["delivery"] == first["delivery"]
                assert a.wait(lambda view: GROUPS.draft(view, identifier, draft), 25)
                result["offline"] = {"original": first, "reopened_before_recipients": reopened}
                record()
                b = start("B-original-reopened", b)
                c = start("C-original-reopened", c)
            for window in (b, c):
                GROUPS.open_group(window, identifier)
                incoming = matching(window, identifier, first, "available")
                assert incoming["file"]["object"] is None
                download(window, incoming)
            for window in (b, c):
                incoming = matching(window, identifier, first, "verified")
                output = save(window, identifier, incoming, "проверенный.bin")
                saved(window, identifier, output.name)
                result["small"].append({"peer": window.name, "event": incoming["id"], **FILES.same_file(expected, output)})
            a.wait(lambda view: (row := file_row(view, identifier, first["file"]["name"])) and len(row["file"]["verified"]) == 2, 60)

            output = FILES.fixture(b, "заменяемый.bin")
            output.write_bytes(b"existing destination")
            save(b, identifier, matching(b, identifier, first, "verified"), output.name)
            show_history_control(b, "group-replace:" + first["id"])
            assert output.read_bytes() == b"existing destination"
            b.click("group-replace:" + first["id"])
            saved(b, identifier, output.name)
            result["replacement"] = FILES.same_file(expected, output)

            zero = FILES.fixture(a, "пустой.bin")
            zero.write_bytes(b"")
            empty = send(a, identifier, ready(a, identifier, zero))
            download(b, matching(b, identifier, empty, "available"))
            empty_received = matching(b, identifier, empty, "verified")
            empty_saved = save(b, identifier, empty_received, "пустой-выгруженный.bin")
            saved(b, identifier, empty_saved.name)
            result["zero"] = FILES.same_file(zero, empty_saved)
            record()
            if options.samples == 1:
                for window in (a, b, c, d):
                    window.close()
                result["scope"] = "small immutable, two online recipients, ordinary export and replacement"
                result["passed"] = True
                return

            size = 128 * 1024 * 1024
            too_large = FILES.fixture(a, "слишком-большой.bin")
            with too_large.open("wb") as stream:
                stream.truncate(size + 1)
            FILES.pick(a, too_large.name, False)
            a.click("group-attachment")
            a.wait(lambda view: GROUPS.group(view, identifier)["file_import_notice"] == "failed", 30)
            assert not any(row["name"] == too_large.name for row in GROUPS.group(a.inspect(), identifier)["imports"])
            result["oversize_refused"] = True
            # A following valid reservation must still progress.
            a_file, b_file = FILES.fixture(a, "группа-A.bin"), FILES.fixture(b, "группа-B.bin")
            patterned(a_file, size, 17)
            patterned(b_file, size, 23)
            outgoing = send(a, identifier, ready(a, identifier, a_file))
            reciprocal = send(b, identifier, ready(b, identifier, b_file))
            want_a = matching(a, identifier, reciprocal, "available")
            want_b = matching(b, identifier, outgoing, "available")
            download(a, want_a)
            download(b, want_b)
            want_a = matching(a, identifier, reciprocal, "downloading")
            want_b = matching(b, identifier, outgoing, "downloading")

            # The file scheduler keeps serving committed objects while the same
            # devices navigate to their personal dialogue.
            a.select("B")
            b.select("A")
            direct_source = FILES.fixture(a, "личный-параллельно.bin")
            patterned(direct_source, size, 31)
            personal = FILES.receive(a, b, FILES.sent_file(a, direct_source), set())
            b.wait(lambda view: any(copy["event"] == personal["event_id"] and copy["state"] == "downloading"
                                    and copy["chunks"] > 0 for copy in view["files"]), 90)
            first_counts = (local_parts(a, want_a["file"]["object"]), local_parts(b, want_b["file"]["object"]))
            assert all(0 < part_count < 512 for part_count in first_counts), first_counts
            under_load = GROUPS.group_send(c, identifier, "Групповое сообщение во время передачи файлов")[1]
            for sample in range(options.samples):
                text = f"Сообщение при обмене файлами {sample:03d}"
                GROUPS.stage_load_message(a, text, evidence / "load-input-retries.jsonl")
                watch = b.command("watch", text=text)
                b.until(lambda notice: notice["kind"] == "watching" and notice["seq"] == watch)
                button = a.ready_widget("send", 30)
                sent_at = time.perf_counter()
                click = a.command("click", widget="send", id=button["id"])
                a.until(lambda notice: notice["kind"] == "frame" and notice["seq"] == click)
                rendered_at, rendered = b.until(lambda notice: notice["kind"] == "render" and notice["seq"] == watch, 30)
                assert rendered["witness"]["passed"]
                snapshot = next(copy for copy in b.inspect()["files"] if copy["event"] == personal["event_id"])
                result["latency"].append({"sample": sample, "ms": (rendered_at - sent_at) * 1000,
                                          "start": sent_at, "render": rendered_at, "event": rendered["witness"]["event_id"],
                                          "direct_parts": snapshot["chunks"], "direct_state": snapshot["state"],
                                          "group_a": local_parts(a, want_a["file"]["object"]),
                                          "group_b": local_parts(b, want_b["file"]["object"])})
            counts = result["latency"][-1]
            assert counts["group_a"] > first_counts[0] and counts["group_b"] > first_counts[1]
            assert counts["direct_parts"] > result["latency"][0]["direct_parts"]
            times = sorted(row["ms"] for row in result["latency"] if row["direct_state"] == "downloading"
                           and 0 < row["group_a"] < 512 and 0 < row["group_b"] < 512)
            result["load"] = {"first_group_parts": first_counts, "qualifying": len(times),
                              "p95_ms": times[math.ceil(0.95 * len(times)) - 1] if times else None,
                              "max_ms": max(times) if times else None}
            record()

            FILES.wait_save(b, personal)
            direct_out = FILES.fixture(b, "личный-сохранён.bin")
            FILES.export(b, personal, direct_out.name)
            b.wait(lambda view: view.get("file_action") == "saved", 90)
            result["direct"] = FILES.same_file(direct_source, direct_out)
            for receiver, sent, source in ((a, reciprocal, b_file), (b, outgoing, a_file)):
                GROUPS.open_group(receiver, identifier)
                GROUPS.expect_group(receiver, identifier, under_load)
                received = matching(receiver, identifier, sent, "verified", 420)
                exported = save(receiver, identifier, received, f"{receiver.name}-группа-128.bin")
                saved(receiver, identifier, exported.name)
                result["small"].append({"peer": receiver.name, "event": sent["id"], **FILES.same_file(source, exported)})
            result["group_text_during_transfer"] = under_load["id"]
            record()

        original_c = matching(c, identifier, outgoing, "available")
        download(c, original_c)
        paused = matching(c, identifier, outgoing, "downloading")
        c.wait(lambda view: (row := file_row(view, identifier, a_file.name)) and
               0 < row["file"]["downloaded"] < size, 60)
        download(c, paused)
        paused = matching(c, identifier, outgoing, "paused")
        c.close()
        # A continuing member must acknowledge the proposed roster. Confirm
        # the Add waits for C, then bring back the same paused local copy.
        contact = next(row for row in a.inspect()["contacts"] if row["label"] == "D")
        invite = "group-invite:" + contact["relationship"]
        if not a.widget(invite):
            a.click("group-invite-list")
        a.click(invite)
        GROUPS.wait_group(d, identifier, "Invited")
        GROUPS.open_group(d, identifier)
        d.click("group-accept")
        waited = a.wait(lambda view: (card := GROUPS.group(view, identifier))
                        and len(card["members"]) == 3 and card["invitation"]
                        and card["invitation"]["ready"] == 3, 70)
        waiting_invite = GROUPS.group(waited, identifier)["invitation"]["id"]
        c = start("C-resumed", c)
        for window in (a, b, c, d):
            GROUPS.wait_group(window, identifier, "Active", 4)
        assert file_row(d.inspect(), identifier, a_file.name) is None
        GROUPS.open_group(c, identifier)
        retained = matching(c, identifier, outgoing, "paused")
        assert (retained["file"]["object"], retained["file"]["downloaded"]) == (
            paused["file"]["object"], paused["file"]["downloaded"])
        download(c, retained)
        resumed = matching(c, identifier, outgoing, "verified", 420)
        assert resumed["id"] == outgoing["id"] and resumed["file"]["object"] == retained["file"]["object"]
        exported = save(c, identifier, resumed, "продолженный.bin")
        saved(c, identifier, exported.name)
        result["membership"].append({"continued_after_head_change": resumed["id"], "waited_for_offline_member": waiting_invite,
                                     "before": retained["file"]["downloaded"], "new_member_old_event_absent": True,
                                     "exact_saved": FILES.same_file(a_file, exported)})
        revoked_source = FILES.fixture(a, "остановится-после-выхода.bin")
        patterned(revoked_source, 24 * 1024 * 1024, 53)
        revoked = send(a, identifier, ready(a, identifier, revoked_source))
        download(d, matching(d, identifier, revoked, "available"))
        d.wait(lambda view: (row := file_row(view, identifier, revoked_source.name)) and
               0 < row["file"]["downloaded"] < row["file"]["size"], 60)
        d_leaf = GROUPS.remove_member(a, identifier, result["accounts"]["D"])
        GROUPS.wait_group(d, identifier, "Removed")
        revoked_copy = matching(d, identifier, revoked, "blocked")
        assert not revoked_copy["file"]["can_download"] and revoked_copy["file"]["downloaded"] < revoked_copy["file"]["size"]
        GROUPS.invite(a, d, identifier, "D", 4, (b, c))
        rejoined = GROUPS.wait_group(d, identifier, "Active", 4)
        assert next(row for row in rejoined["members"] if row["local"])["id"] != d_leaf
        retained = matching(d, identifier, revoked, "blocked")
        assert retained["file"]["object"] == revoked_copy["file"]["object"]
        assert retained["file"]["downloaded"] == revoked_copy["file"]["downloaded"]
        result["membership"].append({"removed_leaf": d_leaf, "original": revoked["id"],
                                     "partial_rejoined_without_access": retained["file"]["downloaded"]})
        # A rejoined device still cannot continue the original. The sender
        # makes a new copy for the presently displayed audience.
        original_local = matching(a, identifier, revoked, "local")
        object_id = original_local["file"]["object"]
        destination = GROUPS.group(a.inspect(), identifier)["title"]
        request = forward_to(a, original_local["id"], "Группа · " + destination)
        def exact_forward(view):
            page = GROUPS.page(view, identifier)
            return next((row for row in page["rows"] if row["request"] == request), None) if page else None
        forwarded = exact_forward(a.wait(exact_forward, 120))
        assert forwarded["id"] != revoked["id"] and forwarded["request"] != revoked["request"]
        assert forwarded["file"]["object"] != object_id
        new_incoming = matching(d, identifier, forwarded, "available")
        download(d, new_incoming)
        new_incoming = matching(d, identifier, forwarded, "verified", 120)
        forward_saved = save(d, identifier, new_incoming, "новая-аудитория.bin")
        saved(d, identifier, forward_saved.name)
        result["forwarded"] = {"original": revoked["id"], "new": forwarded["id"],
                               "original_object": object_id, "new_object": forwarded["file"]["object"],
                               "export": FILES.same_file(revoked_source, forward_saved)}
        missing_source = FILES.fixture(a, "удалён-у-автора.bin")
        patterned(missing_source, 9501, 59)
        missing = send(a, identifier, ready(a, identifier, missing_source))
        missing_on_b = matching(b, identifier, missing, "available")
        a.wait(lambda view: (row := file_row(view, identifier, missing_source.name))
               and all(debt["state"] == "Stored" for debt in row["delivery"]), 70)
        show_history_control(a, "group-file-remove:" + missing["id"])
        a.click("group-file-remove:" + missing["id"])
        a.wait(lambda view: (row := file_row(view, identifier, missing_source.name)) and row["file"]["object"] is None, 45)
        assert not (a.home / "attachments-v1" / missing["file"]["object"]).exists()
        download(b, missing_on_b)
        unavailable = matching(b, identifier, missing, "unavailable")
        assert unavailable["file"]["downloaded"] == 0
        result["unavailable"] = {"event": unavailable["id"], "source_deleted": True}
        for window in (a, b, c, d):
            header = json.loads((window.home / "setup.json").read_text(encoding="utf-8"))
            assert header["version"] == 6 and header["group_files"]["ready"]
            window.close()
        record()

        # A separate short signed consent exercises expiry and renewal without
        # editing clocks or reusing the benchmark connections.
        x, y = start("X-expiry", ttl=48), start("Y-expiry", ttl=48)
        DESKTOP.pair(x, y, "Y", right_label="X")
        expiry_group = GROUPS.create_group(x, "Файлы и срок разрешения")
        GROUPS.open_group(x, expiry_group)
        GROUPS.invite(x, y, expiry_group, "Y", 2, ())
        after_renewal = FILES.fixture(x, "разрешение.bin")
        patterned(after_renewal, 18333, 71)
        original_expiry = send(x, expiry_group, ready(x, expiry_group, after_renewal))
        incoming = matching(y, expiry_group, original_expiry, "available")
        expired = lambda view: bool(view["contacts"]) and all(
            not ctx["permission_current"] for contact in view["contacts"] for ctx in contact["contexts"])
        x.wait(lambda view: expired(view) and not GROUPS.group(view, expiry_group)["files_ready"], 80)
        y.wait(expired, 20)
        download(y, incoming)
        refused = y.wait(lambda view: "ConsentExpired" in ((view.get("groups") or {}).get("notice") or ""), 20)
        assert matching(y, expiry_group, original_expiry, "available")["file"]["object"] is None
        decisions = DESKTOP.renew(x, y, "Y", right_label="X")
        GROUPS.open_group(x, expiry_group)
        GROUPS.open_group(y, expiry_group)
        x.wait(lambda view: GROUPS.group(view, expiry_group)["files_ready"], 45)
        download(y, matching(y, expiry_group, original_expiry, "available"))
        matched = matching(y, expiry_group, original_expiry, "verified", 35)
        result["expiry_and_renewal"] = {"original": matched["id"], "decisions": decisions,
                                        "notice": refused["groups"]["notice"],
                                        "reserved_while_expired": False}
        x.click("group-leave")
        x.click("group-confirm")
        GROUPS.wait_group(x, expiry_group, "Closed")
        GROUPS.wait_group(y, expiry_group, "Closed")
        matched = matching(y, expiry_group, original_expiry, "verified")
        close_saved = save(y, expiry_group, matched, "сохранён-после-закрытия.bin")
        saved(y, expiry_group, close_saved.name)
        result["closed_export"] = FILES.same_file(after_renewal, close_saved)
        # A controlled alteration of a committed part must fail the full
        # verification during a new Save As and keep the prior destination.
        bad_part = y.home / "attachments-v1" / matched["file"]["object"] / "000"
        original_ciphertext = bad_part.read_bytes()
        bad_part.write_bytes(bytes([original_ciphertext[0] ^ 1]) + original_ciphertext[1:])
        preserved = FILES.fixture(y, "оставить-прежний.bin")
        preserved.write_bytes(b"existing destination")
        save(y, expiry_group, matching(y, expiry_group, original_expiry, "verified"), preserved.name)
        saved(y, expiry_group, preserved.name, "Refused")
        assert preserved.read_bytes() == b"existing destination"
        result["controlled_corruption"] = {"event": matched["id"], "retained_destination": True}
        GROUPS.archive(x, expiry_group)
        assert not (x.home / "attachments-v1" / original_expiry["file"]["object"]).exists()
        result["archive"] = {"archive": expiry_group, "retired_object": original_expiry["file"]["object"]}
        x.close()
        y.close()
        if not options.membership and options.samples >= 62:
            assert len(times) >= 62 and result["load"]["p95_ms"] < 500 and result["load"]["max_ms"] <= 2000, result["load"]
        result["passed"] = True
    except Exception:
        result["primary_error"] = traceback.format_exc()
        raise
    finally:
        for window in reversed(processes):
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
