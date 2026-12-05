"""Exercise two actual desktop images on the same disposable Olm profiles."""

import argparse
import hashlib
import json
from pathlib import Path
import runpy
import subprocess
import time


ROOT = Path(__file__).resolve().parents[1]
LAB = ROOT / ".tmp/usable-peer-chat"
DESKTOP = runpy.run_path(str(ROOT / "scripts/test-peer-chat-desktop.py"))
SCOPED = runpy.run_path(str(ROOT / "scripts/test-peer-chat-contextual-identity.py"))


def original(row):
    return {key: row[key] for key in ("request_id", "event_id", "text", "ordinal", "role")}


def choice(window, label):
    view = window.select(label)
    contact = next(row for row in view["contacts"] if row["label"] == label)
    return {"relationship": contact["relationship"], "context": view["selected"]}


def identity(window):
    view = window.inspect()
    document = json.loads((window.home / "setup.json").read_bytes())
    return {"account": view["account"], "device": view["device"], "local_id": document["local_id"],
            "public": document["public"], "schema": document["version"]}


def fixture_hashes(directory):
    profile = directory / "profile"
    vault, = profile.glob("account-*/device/state-vault.redb")
    return {str(path.relative_to(directory)): hashlib.sha256(path.read_bytes()).hexdigest()
            for path in (profile / "setup.json", vault)}


class Fixture:
    def __init__(self, args):
        self.args = args
        self.deadline = time.perf_counter() + args.seconds
        self.windows = []
        self.closures = []
        self.saved = {}

    def start(self, name, image, location):
        assert all(w.closed or w.directory != location for w in self.windows)
        if location.exists():
            assert (location / "profile/setup.json").is_file(), location
        window = DESKTOP["Window"](image, self.args.evidence, name, self.deadline,
                                   directory=location, background=True)
        self.windows.append(window)
        window.create()
        return window

    def close(self, window):
        window.close()
        self.closures.append(window.name)

    def owner(self, window, binding, request=None):
        args = [str(self.args.observer), str(window.home), binding["relationship"], binding["context"]]
        if request is not None:
            args.append(request)
        result = subprocess.run(args, cwd=ROOT, stdin=subprocess.DEVNULL, capture_output=True,
                                timeout=22, creationflags=subprocess.CREATE_NO_WINDOW)
        assert result.returncode == 0, (window.name, result.stderr.decode(errors="replace"))
        row = json.loads(result.stdout)
        assert row["context"] == binding["context"]
        return row

    def wait_delivery(self, window, binding, item, delivery, debt):
        end = min(self.deadline - 60, time.perf_counter() + 40)
        while time.perf_counter() < end:
            model = self.owner(window, binding, item["request_id"])
            request = model["request"]
            assert request["accepted"] and request["event_id"] == item["event_id"], model
            if request["delivery"] == delivery and model["debt"] == debt:
                return model
            time.sleep(.10)
        raise TimeoutError((window.name, item, delivery, debt, model))

    def round(self, sender, receiver, binding, body):
        _, admitted = sender.send(body, settle_draft=True)
        source = SCOPED["sent_original"](sender, admitted)
        target = SCOPED["text_row"](receiver, body)
        assert not source["incoming"] and target["incoming"] and original(source) == original(target)
        assert sum(row["event_id"] == source["event_id"] for row in receiver.history()) == 1
        return {"original": original(source), "ack": self.wait_delivery(sender, binding, source, 2, 0)}

    def pair(self, left, right, mode):
        if mode == "scoped":
            SCOPED["fresh_pair"](left, right, "B", "A")
        else:
            DESKTOP["pair"](left, right, "B", fresh_stale_decisions=True)
        bindings = (choice(left, "B"), choice(right, "A"))
        for actor, binding in zip((left, right), bindings, strict=True):
            assert self.owner(actor, binding)["identity_mode"] == mode
        return bindings

    def checkpoint(self, mode, stage, receipt):
        self.saved[mode][stage] = receipt
        path = self.args.evidence / f"{mode}-{stage}.json"
        with path.open("x", encoding="utf-8") as file:
            json.dump(receipt, file, ensure_ascii=False, indent=2)

    def exercise(self, mode):
        self.saved[mode] = {}
        old, new = self.args.old, self.args.exe
        directory = self.args.evidence / mode
        left, right = directory / "A", directory / "B"
        a = self.start(f"{mode}-A-old", old, left)
        b = self.start(f"{mode}-B-old", old, right)
        a_binding, b_binding = self.pair(a, b, mode)
        prior_messages = []
        for n in range(2):
            prior_messages.extend((
                self.round(a, b, a_binding, f"{mode} prior A to B {n}"),
                self.round(b, a, b_binding, f"{mode} prior B to A {n}"),
            ))
        a_id, b_id = identity(a), identity(b)
        prior_b_native = self.owner(b, b_binding)["native_generation"]
        self.close(b)
        _, admitted = a.send(f"{mode} retained old original", settle_draft=True)
        retained = original(SCOPED["sent_original"](a, admitted))
        old_queue = self.wait_delivery(a, a_binding, retained, 1, 1)
        assert old_queue["native_generation"] > 0 and prior_b_native > 0
        self.close(a)
        before = {"a": a_id, "b": b_id, "messages": prior_messages, "original": retained,
                  "sender": old_queue, "receiver_generation": prior_b_native,
                  "a_files": fixture_hashes(left), "b_files": fixture_hashes(right)}
        self.checkpoint(mode, "predecessor", before)

        assert fixture_hashes(left) == before["a_files"]
        a = self.start(f"{mode}-A-current-before-peer", new, left)
        assert identity(a) == a_id and choice(a, "B") == a_binding
        assert b.closed and fixture_hashes(right) == before["b_files"]
        prior_rows = [original(row) for row in a.history()]
        assert retained in prior_rows and all(row["original"] in prior_rows for row in prior_messages)
        retained_new = self.wait_delivery(a, a_binding, retained, 1, 1)
        assert retained_new["native_generation"] == old_queue["native_generation"]
        self.checkpoint(mode, "before-peer-return", {"a": a_id, "peer_closed": True,
                                                    "history": prior_rows, "owner": retained_new})

        b = self.start(f"{mode}-B-old-mixed", old, right)
        assert identity(b) == b_id and choice(b, "A") == b_binding
        received = SCOPED["text_row"](b, retained["text"])
        assert received["incoming"] and original(received) == retained
        assert sum(row["event_id"] == retained["event_id"] for row in b.history()) == 1
        ack = self.wait_delivery(a, a_binding, retained, 2, 0)
        mixed = [self.round(a, b, a_binding, f"{mode} current to old existing"),
                 self.round(b, a, b_binding, f"{mode} old to current existing")]
        self.checkpoint(mode, "mixed-existing", {"retained": retained, "ack": ack, "messages": mixed})

        draft = f"{mode} draft kept through the dependency upgrade"
        def draft_saved(view):
            return any(row["context"] == b_binding["context"] and row["text"] == draft and row["saved"]
                       for row in view["drafts"])
        b.stage(draft)
        b.wait(draft_saved, 30)
        self.close(b)
        self.close(a)
        a_after, b_after = fixture_hashes(left), fixture_hashes(right)
        assert a_after != before["a_files"] and b_after != before["b_files"]
        b = self.start(f"{mode}-B-current", new, right)
        assert identity(b) == b_id and choice(b, "A") == b_binding
        receiver_history = [original(row) for row in b.history()]
        assert retained in receiver_history and all(row["original"] in receiver_history for row in prior_messages)
        draft_readback = b.wait(draft_saved, 30)
        assert not any(row["text"] == draft for row in draft_readback["history"] + draft_readback["pending"])
        b.click("draft-discard")
        b.wait(lambda view: view["draft_bytes"].get(b_binding["context"], 0) == 0, 30)
        assert fixture_hashes(left) == a_after
        a = self.start(f"{mode}-A-old-after-new-write", old, left)
        assert identity(a) == a_id and choice(a, "B") == a_binding
        old_reopen = self.wait_delivery(a, a_binding, retained, 2, 0)
        assert any(original(row) == retained for row in a.history())
        rollback_exchange = [
            self.round(a, b, a_binding, f"{mode} old after current pickle write"),
            self.round(b, a, b_binding, f"{mode} current with reopened old pickle reader"),
        ]
        self.checkpoint(mode, "reopen", {"a": a_id, "b": b_id, "new_write_files": a_after,
                                       "old_readback": old_reopen, "messages": rollback_exchange,
                                       "protected_draft": draft, "discarded_explicitly": True})
        self.close(a)
        self.close(b)

        a = self.start(f"{mode}-A-fresh-current", new, directory / "fresh-A")
        b = self.start(f"{mode}-B-fresh-old", old, directory / "fresh-B")
        binding_a, binding_b = self.pair(a, b, mode)
        fresh = [self.round(a, b, binding_a, f"{mode} current-to-old fresh"),
                 self.round(b, a, binding_b, f"{mode} old-to-current fresh")]
        self.checkpoint(mode, "mixed-fresh", fresh)
        self.close(a)
        self.close(b)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    for name in ("exe", "old", "observer", "evidence"):
        parser.add_argument("--" + name, type=lambda s: Path(s).resolve(), required=True)
    parser.add_argument("--seconds", type=int, required=True)
    parser.add_argument("--background", action="store_true", required=True)
    args = parser.parse_args()
    assert args.exe == LAB / "gui-bin/kilogram-windows.exe"
    assert args.old == LAB / "gui-bin-olm-compat/kilogram-windows.exe"
    assert args.observer == ROOT / "target/verification-scale/examples/olm_compat_observer.exe"
    assert args.evidence.parent.parent == LAB and args.evidence.parent.name.startswith("gui-public-olm-")
    args.evidence.mkdir(exist_ok=False)
    fixture = Fixture(args)
    passed = False
    try:
        for mode in ("legacy", "scoped"):
            fixture.exercise(mode)
        passed = True
    finally:
        errors = []
        for window in reversed(fixture.windows):
            if not window.closed:
                try:
                    fixture.close(window)
                except Exception as error:
                    errors.append({"actor": window.name, "error": str(error)})
        (args.evidence / "olm-compatibility-result.json").write_text(json.dumps({
            "passed": passed and not errors, "closures": fixture.closures, "cleanup_errors": errors,
            "checkpoints": fixture.saved,
        }, ensure_ascii=False, indent=2), encoding="utf-8")
        if errors and passed:
            raise RuntimeError(errors)


if __name__ == "__main__":
    main()
