"""Disposable attachment actions through the background eframe qualification port."""

import argparse
import hashlib
import importlib.util
import json
import math
from pathlib import Path
import time


def load_desktop_driver():
    source = Path(__file__).with_name("test-peer-chat-desktop.py")
    spec = importlib.util.spec_from_file_location("peer_chat_desktop", source)
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


def fixture(window, name):
    directory = window.directory / "attachment-fixtures"
    directory.mkdir(exist_ok=True)
    return directory / name


def pick(window, name, export):
    seq = window.command("file-picker", export=export, name=name)
    window.until(lambda event: event.get("kind") == "frame" and event["seq"] == seq)


def same_file(source, destination):
    digest = hashlib.sha256()
    size = 0
    with source.open("rb") as expected, destination.open("rb") as saved:
        while chunk := expected.read(256 * 1024):
            assert saved.read(len(chunk)) == chunk
            size += len(chunk)
            digest.update(chunk)
        assert saved.read(1) == b""
    return {"bytes": size, "sha256": digest.hexdigest()}


def file_in_history(view, name, excluded):
    return next((row for row in view["history"]
                 if row.get("attachment", {}).get("name") == name and row["event_id"] not in excluded), None)


def sent_file(sender, source):
    sender.ready_widget("file-attach", 90)
    pick(sender, source.name, False)
    sender.click("file-attach")
    ready = sender.wait(lambda view: any(copy["state"] == "ready" and copy["name"] == source.name
                                         for copy in view.get("files", [])), 120)
    descriptor = next(copy for copy in ready["files"] if copy["state"] == "ready" and copy["name"] == source.name)
    return descriptor


def receive(sender, receiver, descriptor, excluded, download=True):
    name = descriptor["name"]
    sender.click("file-send")
    local = sender.wait(lambda view: file_in_history(view, name, excluded)
                        or view.get("file_action") in ("absent", "failed", "changed"), 90)
    own = file_in_history(local, name, excluded)
    assert own and not own["incoming"], (name, local.get("file_action"), local.get("problem"))
    view = receiver.wait(lambda view: file_in_history(view, name, excluded), 90)
    row = file_in_history(view, name, excluded)
    assert row["incoming"] and row["attachment"]["id"] == descriptor["attachment"]
    assert row["attachment"]["size"] == descriptor["size"]
    assert row["event_id"] and row["request_id"]
    assert (own["event_id"], own["request_id"]) == (row["event_id"], row["request_id"])
    if download:
        receiver.click("file-download:" + row["event_id"])
    return row


def wait_save(window, row):
    event = row["event_id"]
    window.wait(lambda view: any(copy["event"] == event and copy["state"] == "verified"
                                 for copy in view.get("files", [])), 360)
    tag = "file-save:" + event
    widget = window.widget(tag)
    if not (widget and widget["enabled"] and widget["eligible_center"]):
        # Return through the real history action when subsequent messages have
        # scrolled the original file card out of the visible area.
        window.click("history-first")
    return window.ready_widget(tag, 30)


def export(window, row, name):
    pick(window, name, True)
    window.click("file-save:" + row["event_id"])


def main():
    args = argparse.ArgumentParser(description=__doc__)
    args.add_argument("--exe", type=Path, required=True)
    args.add_argument("--evidence", type=Path, required=True)
    args.add_argument("--seconds", type=int, required=True)
    args.add_argument("--samples", type=int, default=62)
    args.add_argument("--previous-exe", type=Path)
    args.add_argument("--seed-legacy", action="store_true")
    args.add_argument("--legacy-evidence", type=Path)
    args.add_argument("--background", action="store_true", required=True)
    options = args.parse_args()
    assert 1 <= options.samples <= 100 and 120 <= options.seconds <= 1440
    desktop = load_desktop_driver()
    out = options.evidence.resolve()
    out.mkdir(parents=True, exist_ok=False)
    deadline = time.perf_counter() + options.seconds
    actors = []
    results = {"transfers": [], "latency": []}

    def start(name, directory=None):
        actor = desktop.Window(options.exe, out, name, deadline, directory=directory, background=True)
        actors.append(actor)
        actor.create()
        return actor

    def record():
        (out / "attachments-result.json").write_text(json.dumps(results, ensure_ascii=False, indent=2), encoding="utf-8")

    def profile_header(actor):
        return json.loads((actor.home / "setup.json").read_text(encoding="utf-8"))

    def retained_draft(actor, text):
        return actor.wait(lambda view: any(draft["saved"] and draft["text"] == text
                                          and draft["context"] == view["selected"]
                                          for draft in view["drafts"]), 40)

    try:
        if options.seed_legacy:
            a, b = start("A"), start("B")
            desktop.pair(a, b, "B")
            assert profile_header(a)["version"] == profile_header(b)["version"] == 3
            a.select("B")
            b.select("A")
            text = "Сообщение, сохранённое прежней версией Kilogram"
            a.send(text)
            model = b.wait(lambda view: any(row["text"] == text for row in view["history"]), 60)
            original = next(row for row in model["history"] if row["text"] == text)
            draft = "Защищённый черновик в прежнем профиле"
            a.stage(draft)
            retained_draft(a, draft)
            results["legacy_seed"] = {"A": profile_header(a)["local_id"], "B": profile_header(b)["local_id"],
                                      "original": original, "draft": draft, "header": 3}
            results["passed"] = True
            return
        if options.legacy_evidence:
            legacy = options.legacy_evidence.resolve()
            own = legacy.relative_to(desktop.ROOT / ".tmp/usable-peer-chat")
            assert len(own.parts) == 1 and own.name.startswith("gui-public-attachments-legacy-")
            outer = json.loads((legacy / "outer.json").read_text(encoding="utf-8-sig"))
            assert outer["passed"] and outer["empty_owned_job"] and not outer["forced"]
            seed_case = legacy / "gui-public-case"
            seed_result = json.loads((seed_case / "attachments-result.json").read_text(encoding="utf-8"))
            assert seed_result["passed"] and seed_result["legacy_seed"]["header"] == 3
            baseline = json.loads((legacy / "before-upgrade.json").read_text(encoding="utf-8-sig"))
            seed = seed_result["legacy_seed"]
            old = seed["original"]
            assert (baseline["text_event"], baseline["request"]) == (old["event_id"], old["request_id"])
            for name, peer in (("A", "B"), ("B", "A")):
                home = seed_case / name
                profile = home / "profile"
                vaults = list(profile.glob("account-*/device/state-vault.redb"))
                assert len(vaults) == 1
                for pinned in (profile / "setup.json", profile / "composer/state.dpapi", vaults[0]):
                    with pinned.open("rb") as source:
                        assert hashlib.file_digest(source, "sha256").hexdigest() == baseline["profiles"][name][pinned.name]
                before = json.loads((profile / "setup.json").read_text(encoding="utf-8"))
                assert before["version"] == 3 and before["local_id"] == seed[name]
                upgraded = start(name + "-legacy-upgraded", directory=home)
                after = profile_header(upgraded)
                assert after["version"] == 4 and after["local_id"] == before["local_id"]
                assert after["public"] == before["public"]
                upgraded.select(peer)
                upgraded.wait(lambda view: any(row["text"] == old["text"] and row["event_id"] == old["event_id"]
                                               and row["request_id"] == old["request_id"] for row in view["history"]), 45)
                if name == "A":
                    retained_draft(upgraded, seed["draft"])
                upgraded.close()
            results["upgraded_v3_text_and_draft"] = {"event": old["event_id"], "request": old["request_id"], "source": legacy.name}
            record()

        a = start("A")
        b = start("B")
        desktop.pair(a, b, "B")
        c = start("C")
        desktop.pair(a, c, "C")
        a.select("B")
        b.select("A")
        duplicate = desktop.Window(options.exe, out, "A-duplicate", deadline, background=True)
        actors.append(duplicate)
        duplicate.wait(lambda view: view["lifecycle"] == "Failed", 30)
        duplicate.close(expected_failure=True)
        results["duplicate_opener_refused"] = True
        filename = "документ-資料.bin"
        source = fixture(a, filename)
        first = fixture(a, "expected-v1.bin")
        first.write_bytes(bytes(range(256)) + b"\x00\xff Kilogram V1")
        source.write_bytes(first.read_bytes())
        a.ready_widget("file-attach", 90)
        a.click("file-attach")  # The disposable chooser has no selected path.
        assert not a.inspect().get("files")
        results["chooser_cancelled_without_copy"] = True
        pick(a, "absent-source.bin", False)
        a.click("file-attach")
        a.wait(lambda view: view.get("file_action") == "failed", 30)
        assert not a.inspect().get("files")
        results["missing_source_refused_without_copy"] = True
        protected = "Черновик остаётся после отправки файла"
        a.stage(protected)
        draft = sent_file(a, source)
        source.write_bytes(b"new bytes after the ready receipt")
        witness = b.command("watch", text=filename)
        b.until(lambda event: event.get("kind") == "watching" and event["seq"] == witness)
        v1 = receive(a, b, draft, set())
        _, rendered_file = b.until(lambda event: event.get("kind") == "render" and event["seq"] == witness)
        assert rendered_file["witness"]["passed"] and rendered_file["witness"]["event_id"] == v1["event_id"]
        wait_save(b, v1)
        a.wait(lambda view: any(copy["event"] == v1["event_id"] and copy["state"] == "peer-verified"
                                for copy in view.get("files", [])), 60)
        saved = fixture(b, filename)
        export(b, v1, filename)
        b.wait(lambda view: view.get("file_action") == "saved", 60)
        results["transfers"].append({"version": 1, "row": v1, "render": rendered_file, "peer_verified": True, **same_file(first, saved)})
        b.click("file-save:" + v1["event_id"])  # Cancel the chooser before an export exists.
        assert same_file(first, saved)["bytes"] == first.stat().st_size
        bad_destination = fixture(b, "каталог")
        bad_destination.mkdir()
        export(b, v1, bad_destination.name)
        b.wait(lambda view: view.get("file_action") == "failed", 60)
        assert not list(bad_destination.iterdir())
        results["invalid_save_preserved_existing_version"] = same_file(first, saved)
        record()
        a.wait(lambda view: view["draft_bytes"].get(view["selected"]) == len(protected.encode("utf-8")))
        a.click("send")
        text_view = b.wait(lambda view: any(row["text"] == protected for row in view["history"]))
        text_event = next(row for row in text_view["history"] if row["text"] == protected)
        results["draft_preserved_after_file_send"] = True
        c.select("A")
        a.select("C")
        assert not file_in_history(a.inspect(), filename, set())
        assert not file_in_history(c.inspect(), filename, set())
        a.select("B")

        first_event = {v1["event_id"]}
        source.write_bytes(bytes(range(255, -1, -1)) * 2200 + b"\xff update")
        v2 = receive(a, b, sent_file(a, source), first_event)
        wait_save(b, v2)
        export(b, v2, filename)
        b.ready_widget("file-keep", 60)
        unchanged = same_file(first, saved)
        b.click("file-keep")
        assert same_file(first, saved) == unchanged
        results["unconfirmed_conflict_and_decline_preserve_v1"] = unchanged
        export(b, v2, filename)
        b.click("file-replace")
        b.wait(lambda view: view.get("file_action") == "saved", 60)
        results["transfers"].append({"version": 2, "row": v2, "confirmed_replace": True, **same_file(source, saved)})

        empty = fixture(a, "пустой.bin")
        empty.write_bytes(b"")
        zero = receive(a, b, sent_file(a, empty), set())
        wait_save(b, zero)
        export(b, zero, empty.name)
        b.wait(lambda view: view.get("file_action") == "saved", 60)
        results["transfers"].append({"row": zero, **same_file(empty, fixture(b, empty.name))})

        large = fixture(a, "maximum.bin")
        block = bytes(range(256)) * 4096
        with large.open("wb") as file:
            for _ in range(128):
                file.write(block)
        large_draft = sent_file(a, large)
        incoming = receive(a, b, large_draft, set(), download=False)
        event = incoming["event_id"]
        part_button = "file-download:" + event
        a.close()
        b.click(part_button)
        reserved = b.wait(lambda view: any(copy["event"] == event and copy["state"] == "downloading" and copy["chunks"] == 0
                                            for copy in view.get("files", [])), 30)
        object_id = next(copy["object"] for copy in reserved["files"] if copy["event"] == event)
        b.close()

        # Inject only inside the closed disposable receiver's known reservation.
        # Derive the retained prefixes from the real sender's ciphertext files.
        sender_object = a.home / "attachments-v1" / large_draft["object"]
        receiver_object = b.home / "attachments-v1" / object_id
        receiver_object.mkdir(exist_ok=True)
        manifest_path = receiver_object / "manifest"
        manifest_source = (sender_object / "manifest").read_bytes()
        manifest_prefix = manifest_source[:len(manifest_source) // 2]
        assert manifest_prefix
        bad_prefix = bytes([manifest_prefix[0] ^ 1]) + manifest_prefix[1:]
        with manifest_path.open("xb") as file:
            file.write(bad_prefix)
        chunk_name = "1ff"  # Last chunk of the maximum-sized fixture.
        chunk_source = (sender_object / chunk_name).read_bytes()
        chunk_prefix = chunk_source[:len(chunk_source) // 2]
        assert chunk_prefix
        with (receiver_object / chunk_name).open("xb") as file:
            file.write(chunk_prefix)

        a = start("A-parts-reopened")
        a.select("B")
        b = start("B-parts-error")
        b.select("A")
        b.wait(lambda view: any(copy["event"] == event and copy["object"] == object_id
                                and copy["state"] == "storage-integrity" and copy["chunks"] == 0
                                for copy in view.get("files", [])), 90)
        b.close()
        assert manifest_path.read_bytes() == bad_prefix
        assert (receiver_object / chunk_name).read_bytes() == chunk_prefix
        # Remove the injected corruption while the receiver is closed. Leave
        # an exact short prefix to model a retained, uncommitted write.
        manifest_path.write_bytes(manifest_prefix)
        b = start("B-parts-resumed")
        b.select("A")
        b.wait(lambda view: any(copy["event"] == event and copy["object"] == object_id
                                and copy["state"] == "storage-integrity" and copy["chunks"] == 0
                                for copy in view.get("files", [])), 30)
        resume_button = b.ready_widget(part_button)
        remove_button = b.widget("file-remove:" + object_id)
        assert remove_button and remove_button["enabled"]
        left, top, right, bottom = resume_button["rect"]
        remove_left, remove_top, remove_right, remove_bottom = remove_button["rect"]
        assert right <= remove_left or remove_right <= left or bottom <= remove_top or remove_bottom <= top
        resumed = b.click(part_button)
        assert resumed["qualification_interaction"]["clicked"] == resume_button["id"]
        before_close = b.wait(lambda view: any(copy["event"] == event and copy["object"] == object_id
                                                and (copy["chunks"] or 0) > 0
                                                and copy["state"] == "downloading" for copy in view.get("files", [])), 70)
        receiver_draft = "Черновик получателя до перезапуска"
        b.stage(receiver_draft)
        b.close()
        offline = fixture(a, "queued-offline.bin")
        offline.write_bytes(b"Same original survives the receiver's offline window\0\xff")
        offline_draft = sent_file(a, offline)
        a.click("file-send")
        offline_state = a.wait(lambda view: file_in_history(view, offline.name, set()), 80)
        queued = file_in_history(offline_state, offline.name, set())
        assert queued["attachment"]["id"] == offline_draft["attachment"]
        b = start("B-reopened")
        b.select("A")
        reopened_state = b.wait(lambda view: any(row["event_id"] == text_event["event_id"]
                                                and row["request_id"] == text_event["request_id"]
                                                and row["text"] == protected for row in view["history"])
                                and view["draft_bytes"].get(view["selected"]) == len(receiver_draft.encode("utf-8")), 90)
        results["retained_text_and_draft_on_reopen"] = {
            "event": text_event["event_id"], "request": text_event["request_id"],
            "draft_bytes": reopened_state["draft_bytes"][reopened_state["selected"]],
        }
        before_count = next(copy["chunks"] for copy in before_close["files"] if copy["event"] == event)
        b.wait(lambda view: any(copy["event"] == event and (copy["chunks"] or 0) >= before_count
                                for copy in view.get("files", [])), 80)
        reciprocal_source = fixture(b, "встречный.bin")
        with reciprocal_source.open("wb") as file:
            for _ in range(12):
                file.write(block)
        reciprocal = receive(b, a, sent_file(b, reciprocal_source), set())
        reciprocal_event = reciprocal["event_id"]
        reciprocal_progress = a.wait(lambda view: next((copy for copy in view.get("files", [])
                                                       if copy["event"] == reciprocal_event and (copy["chunks"] or 0) > 0), None), 90)
        main_progress = b.inspect()
        parallel = next(copy for copy in main_progress["files"] if copy["event"] == event)
        assert parallel["state"] == "downloading" and parallel["chunks"] >= before_count
        results["overlapping_reciprocal_downloads"] = {
            "B_chunks": parallel["chunks"],
            "A_chunks": next(copy["chunks"] for copy in reciprocal_progress["files"] if copy["event"] == reciprocal_event),
        }
        a.select("C")
        c.select("A")
        other_text = "Текст в другой переписке во время скачивания"
        c.send(other_text)
        other_view = a.wait(lambda view: any(row["text"] == other_text for row in view["history"]), 40)
        results["other_conversation"] = next(row for row in other_view["history"] if row["text"] == other_text)
        for sample in range(options.samples):
            same_chat = sample < 8
            if sample in (0, 8):
                a.select("B" if same_chat else "C")
            peer = b if same_chat else c
            sender, receiver = (peer, a) if sample % 2 == 0 else (a, peer)
            label = receiver_draft if sample == 0 else f"Текст под файловой нагрузкой {sample:03d}"
            if sample != 0:
                sender.stage(label)
            sender.ready_widget("send")
            watch = receiver.command("watch", text=label)
            receiver.until(lambda notification: notification.get("kind") == "watching" and notification["seq"] == watch)
            started = time.perf_counter()
            seq = sender.command("click", widget="send", id=sender.widget("send")["id"])
            sender.until(lambda notification: notification.get("kind") == "frame" and notification["seq"] == seq)
            visible, rendered = receiver.until(lambda notification: notification.get("kind") == "render" and notification["seq"] == watch, 30)
            assert rendered["witness"]["passed"]
            download = next((copy for copy in b.inspect().get("files", []) if copy["event"] == event), None)
            results["latency"].append({"number": sample, "ms": (visible - started) * 1000, "event": rendered["witness"]["event_id"],
                                       "sender": sender.name, "receiver": receiver.name,
                                       "controller_before_input": started, "controller_render_observed": visible,
                                       "download_active": download is not None and download["state"] == "downloading",
                                       "verified_chunks": download["chunks"] if download else None})
            record()
        a.select("B")
        wait_save(a, reciprocal)
        export(a, reciprocal, reciprocal_source.name)
        a.wait(lambda view: view.get("file_action") == "saved", 90)
        results["transfers"].append({"row": reciprocal, "reciprocal": True, **same_file(reciprocal_source, fixture(a, reciprocal_source.name))})
        wait_save(b, incoming)
        export(b, incoming, large.name)
        b.wait(lambda view: view.get("file_action") == "saved", 90)
        results["transfers"].append({"row": incoming, "chunks_before_restart": before_count, **same_file(large, fixture(b, large.name))})
        verified_object = next(copy for copy in b.inspect()["files"] if copy["event"] == event)
        assert verified_object["object"] == object_id and verified_object["state"] == "verified"
        assert manifest_path.read_bytes() == manifest_source
        assert (receiver_object / chunk_name).read_bytes() == chunk_source
        results["recovered_uncommitted_parts"] = {
            "event": event, "object": object_id, "sender_object": large_draft["object"],
            "blocked_status": "storage-integrity", "recovered_chunk": chunk_name,
            "manifest_prefix_bytes": len(manifest_prefix), "chunk_prefix_bytes": len(chunk_prefix),
            "final_manifest_and_chunk_match": True,
        }
        reopened = b.wait(lambda view: file_in_history(view, offline.name, set()), 90)
        received = file_in_history(reopened, offline.name, set())
        assert (received["event_id"], received["request_id"]) == (queued["event_id"], queued["request_id"])
        b.click("file-download:" + received["event_id"])
        wait_save(b, received)
        export(b, received, offline.name)
        b.wait(lambda view: view.get("file_action") == "saved", 60)
        results["transfers"].append({"row": received, "queued_offline": True, **same_file(offline, fixture(b, offline.name))})
        samples = sorted(sample["ms"] for sample in results["latency"] if sample["download_active"])
        results["p95_ms"] = samples[math.ceil(0.95 * len(samples)) - 1] if samples else None
        results["max_ms"] = samples[-1] if samples else None

        # A committed part is never repaired by the uncommitted-part writer.
        # Modify only the disposable receiver ciphertext after ordinary close.
        b.close()
        committed = receiver_object / "000"
        committed_bytes = committed.read_bytes()
        assert committed_bytes == (sender_object / "000").read_bytes()
        corrupt_committed = bytes([committed_bytes[0] ^ 1]) + committed_bytes[1:]
        committed.write_bytes(corrupt_committed)
        b = start("B-committed-corruption")
        b.select("A")
        wait_save(b, incoming)
        rejected_name = "corrupt-export.bin"
        export(b, incoming, rejected_name)
        b.wait(lambda view: view.get("file_action") == "failed", 60)
        assert not fixture(b, rejected_name).exists()
        assert committed.read_bytes() == corrupt_committed
        results["committed_corruption_refused"] = {
            "retained_corrupt_part_sha256": hashlib.sha256(corrupt_committed).hexdigest(),
            "saved_file": same_file(large, fixture(b, large.name)),
        }

        if options.previous_exe:
            a.close()
            header = a.home / "setup.json"
            before = header.read_bytes()
            assert json.loads(before)["version"] == 4
            previous = desktop.Window(options.previous_exe, out, "A-previous", deadline, background=True)
            actors.append(previous)
            previous.wait(lambda view: view["lifecycle"] == "Failed", 60)
            previous.close(expected_failure=True)
            assert header.read_bytes() == before
            results["previous_image_refused_before_owner_start"] = True
        if options.samples >= 62:
            p95, maximum = results["p95_ms"], results["max_ms"]
            assert len(samples) >= 62 and p95 < 500 and maximum <= 2000, (
                f"Text latency under transfer: {len(samples)} active samples, p95={p95}, max={maximum}"
            )
        results["passed"] = True
    except Exception as error:
        results["failure"] = repr(error)
        raise
    finally:
        closure_errors = []
        for actor in reversed(actors):
            try:
                actor.close()
            except Exception as error:
                closure_errors.append((actor.name, repr(error)))
        results["closures"] = [actor.closure for actor in actors]
        results["closure_errors"] = closure_errors
        results["passed"] = results.get("passed", False) and not closure_errors
        record()
        if closure_errors and "failure" not in results:
            raise RuntimeError(closure_errors)


if __name__ == "__main__":
    main()
