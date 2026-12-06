"""Verify ordinary attachment recovery on disposable offscreen desktop profiles."""

import argparse
import hashlib
import json
from pathlib import Path
import runpy
import time


HERE = Path(__file__).resolve().parent
SCOPED = runpy.run_path(str(HERE / "test-peer-chat-contextual-identity.py"))
ROOM_FILES = SCOPED["load_driver"]("group-files")
FILES = ROOM_FILES.FILES
ROOMS = ROOM_FILES.GROUPS


def direct_copy(view, identifier):
    return next((row for row in view.get("files", []) if row["object"] == identifier), None)


def direct_event(view, event):
    return next((row for row in view.get("files", []) if row["event"] == event), None)


def control(window, point=None):
    path = window.directory / "file-schedule.json"
    temporary = path.with_suffix(".next")
    temporary.write_text(json.dumps({"file_fixture": point}), encoding="utf-8")
    deadline = time.monotonic() + 2
    while True:
        try:
            path.with_suffix(".file-hit").unlink(missing_ok=True)
            temporary.replace(path)
            return
        except PermissionError:
            if time.monotonic() >= deadline:
                raise
            time.sleep(.025)


def hit(window, point, identifier=None, seconds=20):
    path = window.directory / "file-schedule.file-hit"
    deadline = time.monotonic() + seconds
    while time.monotonic() < deadline:
        try:
            row = json.loads(path.read_text(encoding="utf-8"))
        except (FileNotFoundError, json.JSONDecodeError, PermissionError):
            time.sleep(.025)
            continue
        if row["point"] == point and (identifier is None or row["id"] == identifier):
            return row
        time.sleep(.025)
    raise TimeoutError((window.name, point, identifier))


def body_hash(data):
    return {"bytes": len(data), "sha256": hashlib.sha256(data).hexdigest()}


def exact(path, data):
    assert path.read_bytes() == data, path.name
    return body_hash(data)


def original(row):
    return {key: row[key] for key in ("event_id", "request_id", "attachment")}


def review(view, operation, status):
    return next((row for row in view.get("file_exports", [])
                 if row["id"] == operation and row["state"] == status), None)


def open_review(window, operation):
    check = f"file-check-export:{operation}"
    window.inspect()
    if not window.widget(check):
        window.click(f"file-export-review:{operation}")
    window.ready_widget(check)


def observe(window, operation, state, discard=False):
    open_review(window, operation)
    widget = "file-discard-export-temp" if discard else "file-check-export"
    window.click(f"{widget}:{operation}")
    view = window.wait(lambda view: review(view, operation, state), 45)
    return review(view, operation, state)


def close_review(window, operation):
    open_review(window, operation)
    window.click(f"file-resolve-export:{operation}")
    window.wait(lambda view: not any(row["id"] == operation for row in view.get("file_exports", [])), 30)


class Fixture:
    def __init__(self, options):
        self.options = options
        self.out = options.evidence.resolve()
        self.out.mkdir(parents=True, exist_ok=False)
        self.deadline = time.perf_counter() + options.seconds
        self.windows = []
        self.results = {"passed": False, "exports": {}, "rooms": {}}
        self.report = ("contextual-identity-result.json" if getattr(options, "load", False)
                       else "file-recovery-result.json")

    def checkpoint(self):
        (self.out / self.report).write_text(
            json.dumps(self.results, ensure_ascii=False, indent=2), encoding="utf-8")

    def start(self, name):
        directory = self.out / name.split("-")[0]
        directory.mkdir(exist_ok=True)
        controls = None
        if not getattr(self.options, "load", False):
            schedule = directory / "file-schedule.json"
            if not schedule.exists():
                schedule.write_text("{}", encoding="utf-8")
            controls = {"KILOGRAM_TEST_OD2_SCHEDULE": str(schedule)}
        window = ROOMS.DESKTOP.Window(
            self.options.exe, self.out, name, self.deadline, directory=directory,
            extra_env=controls, background=True,
        )
        self.windows.append(window)
        window.create()
        return window

    def file(self, window, name, offset):
        path = FILES.fixture(window, name)
        ROOM_FILES.patterned(path, 768 * 1024 + 19, offset)
        return path

    def direct(self, author, reader):
        author.select("B")
        reader.select("A")
        source = self.file(author, "direct-source.bin", 41)
        ready = FILES.sent_file(author, source)
        control(author, "hold-file-read")
        row = FILES.receive(author, reader, ready, [], download=False)
        event = row["event_id"]
        author.wait(lambda view: (copy := direct_event(view, event)) and copy["state"] == "delivered", 60)
        reader.click("file-download:" + event)
        held = hit(author, "hold-file-read", ready["object"])
        before = direct_event(author.inspect(), event)
        widget = "file-remove:" + ready["object"]
        author.click(widget)
        rejected = author.wait(lambda view: view.get("file_action") == "read-in-progress", 12)
        assert direct_event(rejected, event) == before
        assert ROOM_FILES.local_parts(author, before["object"]) > 0
        control(author, "withhold-file-verification")
        missing = hit(author, "withhold-file-verification", event, 90)
        verified = reader.wait(lambda view: (copy := direct_event(view, event)) and copy["state"] == "verified", 45)
        copy = direct_event(verified, event)
        assert not copy["verification_reported"]
        parts = ROOM_FILES.local_parts(reader, copy["object"])
        assert parts > 0
        author.wait(lambda view: (copy := direct_event(view, event)) and copy["state"] == "peer-verified", 45)
        reader.close()
        reader = self.start("B-direct-reopen")
        reader.select("A")
        same = direct_event(reader.wait(lambda view: direct_event(view, event), 30), event)
        assert same == copy and ROOM_FILES.local_parts(reader, copy["object"]) == parts
        control(author)
        done = reader.wait(lambda view: (item := direct_event(view, event)) and item["verification_reported"], 90)
        resumed = direct_event(done, event)
        assert resumed["object"] == copy["object"] and resumed["attachment"] == copy["attachment"]
        assert ROOM_FILES.local_parts(reader, copy["object"]) == parts
        matching = [item for item in done["history"] if item["event_id"] == event]
        assert len(matching) == 1 and original(matching[0]) == original(row)
        self.results["direct"] = dict(original=original(row), object=copy["object"], parts=parts,
                                      sender=before, held=held, withheld=missing, resumed=resumed)
        self.checkpoint()
        return reader, source, row, before["object"]

    def exports(self, reader, source, row):
        data = source.read_bytes()
        old = b"ordinary previous destination"
        results = self.results["exports"]

        def start(name, point, replace=False):
            destination = FILES.fixture(reader, name)
            if replace:
                destination.write_bytes(old)
            control(reader, None if replace else point)
            FILES.wait_save(reader, row)
            FILES.export(reader, row, name)
            if replace:
                reader.wait(lambda view: view.get("file_action") == "conflict", 35)
                exact(destination, old)
                control(reader, point)
                reader.click("file-replace")
            return destination

        first = start("new-lost.bin", "withhold-export-result")
        operation = hit(reader, "withhold-export-result")["id"]
        reader.wait(lambda view: review(view, operation, "unknown"), 30)
        results["lost-create"] = {"id": operation, "on_disk": exact(first, data)}
        reader.close()
        reader = self.start("B-export-reopen")
        reader.select("A")
        reader.wait(lambda view: review(view, operation, "unknown"), 40)
        results["lost-create"]["readback"] = observe(reader, operation, "content-present")
        first.write_bytes(bytes(len(data)))
        results["lost-create"]["modified"] = observe(reader, operation, "content-different")
        first.unlink()
        results["lost-create"]["missing"] = observe(reader, operation, "destination-missing")
        close_review(reader, operation)

        failed = start("refused-replace.bin", "fail-export-before-publish", replace=True)
        operation = hit(reader, "fail-export-before-publish")["id"]
        reader.wait(lambda view: view.get("file_action_id") == operation and view["file_action"] == "failed", 30)
        results["refused-replace"] = {"id": operation, "previous": exact(failed, old)}

        replaced = start("lost-replace.bin", "withhold-export-result", replace=True)
        operation = hit(reader, "withhold-export-result")["id"]
        reader.wait(lambda view: review(view, operation, "unknown"), 30)
        reader.close()
        reader = self.start("B-replace-reopen")
        reader.select("A")
        reader.wait(lambda view: review(view, operation, "unknown"), 40)
        results["lost-replace"] = {"id": operation, "new": exact(replaced, data),
                                   "readback": observe(reader, operation, "content-present")}
        close_review(reader, operation)

        for case, replace in (("temporary-only", False), ("both-paths", True)):
            destination = start(case + ".bin", "retain-export-temp", replace=replace)
            operation = hit(reader, "retain-export-temp")["id"]
            temporary = destination.parent / f".kilogram-export-{operation}.tmp"
            reader.wait(lambda view: review(view, operation, "unknown"), 30)
            copy = exact(temporary, data)
            observed = observe(reader, operation, case)
            assert observed["can_discard"]
            end = observe(reader, operation, "content-different" if replace else "destination-missing",
                          discard=True)
            assert not temporary.exists() and not end["can_discard"]
            results[case] = {"id": operation, "temporary": copy, "readback": observed, "after_discard": end}
            if replace:
                results[case]["old"] = exact(destination, old)
            else:
                assert not destination.exists()
            close_review(reader, operation)

        for phase in ("before", "after"):
            point = f"hold-export-{phase}-publish"
            destination = start(f"cancel-{phase}.bin", point, replace=True)
            operation = hit(reader, point)["id"]
            expected = old if phase == "before" else data
            exact(destination, expected)
            reader.click("file-cancel-save")
            terminal = "cancelled" if phase == "before" else "saved"
            reader.wait(lambda view: view.get("file_action_id") == operation and view["file_action"] == terminal, 30)
            control(reader)
            assert not (destination.parent / f".kilogram-export-{operation}.tmp").exists()
            results[f"cancel-{phase}"] = {"id": operation, "status": terminal, "on_disk": exact(destination, expected)}

        old_choice = FILES.fixture(reader, "stale-choice.bin")
        old_choice.write_bytes(old)
        FILES.wait_save(reader, row)
        FILES.export(reader, row, old_choice.name)
        shown = reader.wait(lambda view: view.get("file_action") == "conflict", 35)
        reader.ready_widget("file-replace")
        reader.select("C")
        assert not reader.widget("file-replace")
        reader.select("A")
        assert not reader.widget("file-replace")
        new_choice = FILES.fixture(reader, "fresh-choice.bin")
        new_choice.write_bytes(old)
        FILES.wait_save(reader, row)
        FILES.export(reader, row, new_choice.name)
        fresh = reader.wait(lambda view: view.get("file_action") == "conflict", 35)
        assert shown["file_action_id"] != fresh["file_action_id"]
        reader.click("file-keep")
        reader.wait(lambda view: view.get("file_action") == "accepted", 30)
        results["changed-selection"] = dict(obsolete=shown["file_action_id"], fresh=fresh["file_action_id"],
                                            unchanged=[exact(old_choice, old), exact(new_choice, old)])

        closing = start("close-before-publication.bin", "hold-export-before-publish", replace=True)
        operation = hit(reader, "hold-export-before-publish")["id"]
        reader.close()
        reader = self.start("B-close-reopen")
        # Release the test control only after the joined ordinary close.
        control(reader)
        reader.select("A")
        exact(closing, old)
        assert not (closing.parent / f".kilogram-export-{operation}.tmp").exists()
        view = reader.inspect()
        if review(view, operation, "unknown"):
            observation = observe(reader, operation, "content-different")
            close_review(reader, operation)
        else:
            assert not any(item["id"] == operation for item in view.get("file_exports", []))
            observation = None
        results["ordinary-close"] = dict(id=operation, on_disk=exact(closing, old), readback=observation)
        self.checkpoint()
        return reader, replaced

    def create_room(self, author, reader, channel):
        title = "Канал проверки файлов" if channel else "Группа проверки файлов"
        author.click("scoped-channel-new" if channel else "scoped-group-new")
        author.text("group-title", title)
        author.click("group-create")
        card = lambda view: next((row for row in view["groups"]["groups"] if row["title"] == title), None)
        created = card(author.wait(card, 30))
        group = created["id"]
        SCOPED["join_scoped_room"](author, reader, "B", created)
        return group

    def room(self, author, reader, channel):
        kind = "channel" if channel else "group"
        group = self.create_room(author, reader, channel)
        source = self.file(author, kind + "-source.bin", 5 if channel else 17)
        ready = ROOM_FILES.ready(author, group, source)
        origin = ROOM_FILES.send(author, group, ready)
        row = ROOM_FILES.matching(reader, group, origin)
        control(author, "withhold-file-verification")
        ROOM_FILES.download(reader, row)
        held = hit(author, "withhold-file-verification", origin["id"], 90)
        checked = ROOM_FILES.matching(reader, group, origin, "verified")
        assert not checked["file"]["verification_reported"]
        object_id = checked["file"]["object"]
        parts = ROOM_FILES.local_parts(reader, object_id)
        assert parts > 0
        author.wait(lambda view: (item := ROOM_FILES.file_row(view, group, source.name, origin["id"]))
                    and item["file"]["verified"], 60)
        reader.close()
        reader = self.start(f"B-{kind}-reopen")
        ROOMS.open_group(reader, group)
        persisted = ROOM_FILES.matching(reader, group, origin, "verified")
        assert persisted["file"]["object"] == object_id and not persisted["file"]["verification_reported"]
        control(author)
        view = reader.wait(lambda view: (item := ROOM_FILES.file_row(view, group, source.name, origin["id"], object_id))
                           and item["file"]["verification_reported"], 90)
        assert sum(item["id"] == origin["id"] for item in ROOMS.page(view, group)["rows"]) == 1
        assert ROOM_FILES.local_parts(reader, object_id) == parts
        name = f"saved-{kind}.bin"
        control(reader, "withhold-export-result")
        path = ROOM_FILES.save(reader, group, persisted, name)
        operation = hit(reader, "withhold-export-result")["id"]
        result_row = lambda view, state: next((entry for entry in ROOMS.group(view, group)["exports"]
                                               if entry["id"] == operation and entry["state"] == state), None)
        reader.wait(lambda view: result_row(view, "unknown"), 30)
        reader.click(f"group-check-export:{operation}")
        observed = result_row(reader.wait(lambda view: result_row(view, "content-present"), 35), "content-present")
        control(reader)
        saved = exact(path, source.read_bytes())
        replace_name = f"confirmed-{kind}.bin"
        replacement = FILES.fixture(reader, replace_name)
        old = b"previous room destination"
        replacement.write_bytes(old)
        # Close the checked operation before choosing another destination.
        reader.click(f"group-resolve-export:{operation}")
        reader.wait(lambda view: not any(row["id"] == operation for row in ROOMS.group(view, group)["exports"]), 35)
        ROOM_FILES.save(reader, group, persisted, replace_name)
        ROOM_FILES.show_history_control(reader, f"group-replace:{origin['id']}")
        exact(replacement, old)
        reader.click(f"group-replace:{origin['id']}")
        ROOM_FILES.saved(reader, group, replace_name)
        self.results["rooms"][kind] = dict(group=group, head=origin["head"], event=origin["id"],
                                           request=origin["request"], sender=ready["object"], reader=object_id,
                                           parts=parts, withheld=held, operation=operation,
                                           state=observed["state"], saved=saved,
                                           replaced=exact(replacement, source.read_bytes()))
        self.checkpoint()
        return reader

    def cleanup(self, author, reader, other, source, row, object_id, exported):
        author.select("B")
        reader.select("A")
        third_text = "Третий профиль доставил обычное сообщение"
        other.select("B")
        reader.select("C")
        other.send(third_text, settle_draft=True)
        seen = SCOPED["text_row"](reader, third_text)
        reader.select("A")
        downloaded = reader.wait(lambda view: (item := direct_event(view, row["event_id"]))
                                 and item["state"] == "verified", 30)
        original_download = direct_event(downloaded, row["event_id"])
        authored_draft = "Черновик рядом с удаляемой копией"
        author.stage(authored_draft)
        directory = author.home / "attachments-v1" / object_id
        marker = directory / "fixture-keeps-directory"
        marker.write_bytes(b"fixture")
        event = row["event_id"]
        current = direct_event(author.wait(lambda view: direct_event(view, event), 30), event)
        assert current["object"] == object_id
        neighbors = {item["sender"]: ROOM_FILES.local_parts(author, item["sender"])
                     for item in self.results["rooms"].values()}
        assert len(neighbors) == 2 and all(count > 0 for count in neighbors.values())
        widget = "file-remove:" + object_id
        author.click(widget)
        refused = author.wait(lambda view: view.get("file_action") == "remove-cleanup"
                              and (copy := direct_copy(view, object_id)) and copy["state"] == "retiring", 45)
        charged = direct_copy(refused, object_id)
        assert charged["size"] == source.stat().st_size and charged["revision"] == current["revision"] + 1
        assert marker.is_file() and ROOM_FILES.local_parts(author, object_id) == 0
        author.close()
        author = self.start("A-cleanup-reopen")
        author.select("B")
        author.wait(lambda view: direct_copy(view, object_id) == charged, 30)
        author.wait(lambda view: any(item["context"] == view["selected"]
                    and item["text"] == authored_draft and item["saved"] for item in view["drafts"]), 30)
        marker.unlink()
        author.click(widget)
        after = author.wait(lambda view: view.get("file_action") == "removed"
                            and direct_copy(view, object_id) is None, 45)
        assert not directory.exists() and not author.widget(widget)
        assert all(ROOM_FILES.local_parts(author, neighbor) == count for neighbor, count in neighbors.items())
        assert original(next(item for item in after["history"] if item["event_id"] == event)) == original(row)
        reader.wait(lambda view: direct_event(view, event) == original_download, 30)
        assert after["draft_bytes"][after["selected"]] == len(authored_draft.encode("utf-8"))
        author.click("send")
        restored = SCOPED["text_row"](reader, authored_draft)
        self.results["cleanup"] = dict(charged=charged, history_survives=True, retired=True,
                                       third_event=seen["event_id"], third_request=seen["request_id"],
                                       restored_draft=restored["event_id"], draft_request=restored["request_id"],
                                       preserved_neighbors=neighbors,
                                       exported=exact(exported, source.read_bytes()))

    def run(self):
        author, reader, other = (self.start(name) for name in ("A-first", "B-first", "C-first"))
        SCOPED["fresh_pair"](author, reader, "B", "A")
        SCOPED["fresh_pair"](reader, other, "C", "B")
        reader, source, row, object_id = self.direct(author, reader)
        reader, exported = self.exports(reader, source, row)
        reader = self.room(author, reader, channel=False)
        reader = self.room(author, reader, channel=True)
        self.cleanup(author, reader, other, source, row, object_id, exported)

    def load(self):
        author, reader, left, right = (self.start(name) for name in ("A", "B", "C", "D"))
        SCOPED["fresh_pair"](author, reader, "B", "A")
        SCOPED["fresh_pair"](left, right, "D отдельно", "C отдельно для D")
        # Start the measurement at the live end. Fresh pairing sends one
        # ordinary onboarding message to each reader before the workload.
        for window in (reader, right):
            if "reading" in window.inspect():
                confirmed = window.wait(lambda view: (shown := view["reading"]["selected"])
                                        and shown["exact_count"] == 1 and not view["reading"]["pending"], 35)
                if confirmed["reading"]["position"] is None:
                    window.click("reading-open")
                    window.wait(lambda view: view["reading"]["position"] is not None
                                and not view["reading"]["pending"], 35)
                window.click("reading-mark")
                window.wait(lambda view: (shown := view["reading"]["selected"])
                            and shown["exact_count"] == 0 and not view["reading"]["pending"], 35)
        group = self.create_room(author, reader, channel=False)
        channel = self.create_room(author, reader, channel=True)
        metrics = SCOPED["scope_load"](author, reader, left, right, group, channel, self.out)
        self.results["load"] = metrics
        assert metrics["samples"] == 62 and metrics["p95_ms"] < 500 and metrics["max_ms"] <= 2000, metrics


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--exe", type=Path, required=True)
    parser.add_argument("--evidence", type=Path, required=True)
    parser.add_argument("--seconds", type=int, required=True)
    parser.add_argument("--background", action="store_true", required=True)
    parser.add_argument("--load", action="store_true")
    fixture = Fixture(parser.parse_args())
    primary = None
    try:
        if fixture.options.load:
            fixture.load()
        else:
            fixture.run()
    except BaseException as error:
        primary = error
        fixture.results["primary"] = repr(error)
        raise
    finally:
        cleanup = []
        for window in reversed(fixture.windows):
            try:
                if not window.closed:
                    if not fixture.options.load:
                        control(window)
                    window.close()
            except Exception as error:
                cleanup.append([window.name, repr(error)])
        fixture.results["closures"] = {window.name: window.closure for window in fixture.windows}
        fixture.results["cleanup_errors"] = cleanup
        fixture.results["passed"] = primary is None and not cleanup
        fixture.checkpoint()
        if primary is None:
            assert not cleanup, cleanup


if __name__ == "__main__":
    main()
