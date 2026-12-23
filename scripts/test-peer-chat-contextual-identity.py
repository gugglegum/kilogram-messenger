"""Disposable Windows offscreen qualification for contextual contact migration."""

import argparse
import base64
import hashlib
import importlib.util
import json
import math
import secrets
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path
from threading import Barrier
import time


def load_driver(name):
    script = Path(__file__).with_name(f"test-peer-chat-{name}.py")
    spec = importlib.util.spec_from_file_location(f"kilogram_{name}_driver", script)
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


DESKTOP = load_driver("desktop")


def contact(view, label):
    return next((entry for entry in view["contacts"] if entry["label"] == label), None)


def select_previous(window, label, context):
    card = contact(window.inspect(), label)["relationship"]
    if window.widget("secondary:" + card) is None:
        window.click("secondary-toggle:" + card)
    scope = window.inspect()
    lanes = contact(scope, label)["contexts"]
    index = next(index for index, lane in enumerate(lanes) if lane["context"] == context)
    assert index > 0 and not lanes[index]["queue_ready"]
    tag = "secondary:" + card + (f":{index}" if index > 1 else "")
    window.click(tag)
    window.wait(lambda view: view["selected"] == context, 30)


def open_transition(window, label, present):
    window.select(label)
    if window.widget(present) is None:
        window.click("scope-transition")
    window.ready_widget(present)


def refuse_before_local_seal(start, close, a, b, before, previous_b, draft):
    a_card = before["B"]
    a_wire = a.inspect()["selected"]
    b_card = contact(b.inspect(), "A")
    close(b)
    a.click("scope-seal")
    a.wait(lambda view: not contact(view, "B")["contexts"][0]["queue_ready"], 45)
    close(a)
    a = start("A-sealed-reopen", a)
    pending = a.wait(lambda view: contact(view, "B") is not None, 45)
    assert not contact(pending, "B")["contexts"][0]["queue_ready"]
    b = start("B-refusal-reopen", b)
    open_transition(b, "A", "scope-decline")
    b.click("scope-decline")

    def previous_ready(view, label, card):
        state = contact(view, label)
        return state and state["relationship"] == card["relationship"] and len(state["contexts"]) == 2 \
            and all(current["context"] == old["context"] and not current["scoped"] and current["queue_ready"]
                    for current, old in zip(state["contexts"], card["contexts"]))

    a.wait(lambda view: previous_ready(view, "B", a_card), 75)
    b.wait(lambda view: previous_ready(view, "A", b_card), 75)
    close(a)
    close(b)
    a = start("A-after-refusal-reopen", a)
    b = start("B-after-refusal-reopen", b)
    assert a.select("B")["selected"] == a_wire
    assert b.select("A")["selected"] == previous_b
    a.wait(lambda view: previous_ready(view, "B", a_card)
           and any(slot["context"] == a_wire and slot["saved"] and slot["text"] == draft
                   for slot in view["drafts"]), 45)
    b.wait(lambda view: previous_ready(view, "A", b_card), 45)
    a.click("send")
    incoming = text_row(b, draft)
    sent = sent_original(a, {**incoming, "context": a_wire})
    assert sent["event_id"] == incoming["event_id"] and sent["request_id"] == incoming["request_id"]
    close(b)
    close(a)
    return {"sealed_sender_waited": True, "refused_before_own_seal": True,
            "same_card": a_card["relationship"], "same_scope": a_wire, "sent_after_reopen": sent}


def active_scope(window, label, old_card):
    def qualified(view):
        card = contact(view, label)
        if card is None or card["relationship"] != old_card:
            return False
        current = [lane for lane in card["contexts"] if lane["scoped"]]
        # The primary conversation serves immediate UI traffic. The other
        # scoped lane shares the standby lease with retained Legacy traffic.
        return (len(current) == 2 and all(lane["installed"] for lane in current)
                and current[0]["queue_ready"] and current[0]["connected"])

    state = window.wait(qualified, 70)
    return contact(state, label)


def text_row(window, text):
    state = window.wait(lambda view: any(row["text"] == text for row in view["history"]), 40)
    return next(row for row in state["history"] if row["text"] == text)


def sent_original(window, admitted):
    def matching(row):
        return (not row["incoming"] and row["request_id"] == admitted["request_id"]
                and row["text"] == admitted["text"] and row["event_id"])

    view = window.wait(lambda observed: observed["selected"] == admitted["context"]
                       and any(matching(row) for row in observed["history"]), 40)
    row = next(row for row in view["history"] if matching(row))
    if admitted["event_id"] is not None:
        assert admitted["event_id"] == row["event_id"]
    return row


def direct_revision(window, original, body):
    def matching(row):
        version = row["version"]
        return row["event_id"] == original and version and version["text"] == body and not version["retracted"]
    view = window.wait(lambda state: any(matching(row) for row in state["history"]), 40)
    return next(row for row in view["history"] if matching(row))


def scoped_invitation(left, left_label):
    left.click("scope-invite-open")
    left.text("scope-local-label", left_label)
    left.text("scope-invite-name", f"Имя для {left_label}")
    left.click("scope-invite-create")
    before = left.wait(lambda view: any(stage["label"] == left_label and stage["can_copy"]
                                         for stage in view["scoped_invites"]), 40)
    left_offer = next(stage for stage in before["scoped_invites"] if stage["label"] == left_label)
    mark = left.mark()
    left.click("scope-invite-copy:" + left_offer["card"])
    link = left.until(lambda event: event.get("kind") == "private-copied-invitation", 30, mark)[1]["invitation"]
    assert link.startswith("kilogram://scoped/")
    return left_offer, link


def fresh_pair(left, right, left_label, right_label):
    left_offer, link = scoped_invitation(left, left_label)
    right.click("scope-invite-open")
    right.text("scope-local-label", right_label)
    right.text("scope-invite-value", link)
    link = None
    right.click("scope-invite-join")
    received = right.wait(lambda view: any(stage["label"] == right_label and stage["peer_ready"]
                                           for stage in view["scoped_invites"]), 40)
    right_offer = next(stage for stage in received["scoped_invites"] if stage["label"] == right_label)
    assert right_offer["offered"] == left_offer["offered"]
    assert right_offer["own"] is None and right_offer["peer"] != left.inspect()["account"]
    right.click("scope-invite-reply:" + right_offer["card"])
    pins_left = left.wait(lambda view: any(stage["card"] == left_offer["card"] and stage["intent"]
                                           for stage in view["scoped_invites"]), 40)
    pins_right = right.wait(lambda view: any(stage["card"] == right_offer["card"] and stage["intent"]
                                             for stage in view["scoped_invites"]), 40)
    expected_left = next(stage for stage in pins_left["scoped_invites"] if stage["card"] == left_offer["card"])
    expected_right = next(stage for stage in pins_right["scoped_invites"] if stage["card"] == right_offer["card"])
    assert expected_left["intent"] == expected_right["intent"]
    assert expected_left["own"] == expected_right["peer"] and expected_right["own"] == expected_left["peer"]
    left.click("scope-invite-confirm:" + left_offer["card"])
    right.click("scope-invite-confirm:" + right_offer["card"])
    a = active_scope(left, left_label, left_offer["card"])
    b = active_scope(right, right_label, right_offer["card"])
    assert len(a["contexts"]) == len(b["contexts"]) == 2
    left.click("scope-invite-close")
    right.click("scope-invite-close")
    left.select(left_label)
    right.select(right_label)
    message = f"Контекстное приглашение для {left_label}"
    _, sent = left.send(message, settle_draft=True)
    seen = text_row(right, message)
    exact = sent_original(left, sent)
    assert (exact["request_id"], exact["event_id"]) == (seen["request_id"], seen["event_id"])
    return {"current": [a, b], "pins": [expected_left, expected_right], "received": seen}


def legacy_peer(start, close, predecessor):
    current = start("A-current")
    old = start("B-earlier", executable=predecessor)
    DESKTOP.pair(current, old, "B", right_label="A")
    current.select("B")
    old.select("A")
    before_a = contact(current.inspect(), "B")
    before_b = contact(old.inspect(), "A")
    first = "Прежний формат между двумя версиями"
    _, pending = current.send(first)
    incoming = text_row(old, first)
    original = sent_original(current, pending)
    assert (original["request_id"], original["event_id"]) == (incoming["request_id"], incoming["event_id"])
    _, link = scoped_invitation(current, "Проверка неподдерживаемого формата")
    old.add("Контакт не должен появиться", link)
    link = None
    refusal = old.wait(lambda view: view.get("problem"), 20)
    assert refusal["problem"] == "Expected kilogram invitation"
    assert [(card["label"], card["relationship"]) for card in refusal["contacts"]] == [("A", before_b["relationship"])]
    old.click("problem-ack")
    close(old)
    old = start("B-earlier-reopen", old, executable=predecessor)
    current.click("scope-invite-close")
    old.select("A")
    current.select("B")
    after_b = old.inspect()["contacts"]
    assert [(card["label"], card["relationship"]) for card in after_b] == [("A", before_b["relationship"])]
    assert [lane["context"] for lane in after_b[0]["contexts"]] == [lane["context"] for lane in before_b["contexts"]]
    assert contact(current.inspect(), "B")["relationship"] == before_a["relationship"]
    second = "Прежний чат работает после отказа в новом приглашении"
    _, pending = old.send(second)
    received = text_row(current, second)
    earlier = sent_original(old, pending)
    assert (earlier["request_id"], earlier["event_id"]) == (received["request_id"], received["event_id"])
    close(old)
    close(current)
    return {"refusal": refusal["problem"], "same_legacy_card": before_b["relationship"],
            "current_to_old": original, "old_to_current_after_reopen": earlier}


def disclose_identity(sender, receiver, other, *, check_rendered=False):
    direct = sender.select("D отдельно")["selected"]
    sender_view = sender.inspect()
    another = contact(sender_view, "E отдельно")["contexts"][0]["context"]
    peer = receiver.select("C отдельно для D")["selected"]
    excluded = other.select("C отдельно для E")["selected"]
    assert direct != another and peer == direct and excluded == another
    for window in (sender, receiver, other):
        window.click("scope-disclosure-open")
    for index, context in enumerate((direct, another)):
        sender.click(f"scope-disclosure-menu:{index}")
        sender.click(f"scope-disclosure-choice:{index}:{context}")
    sender.click("scope-disclosure-preview")
    capture = sender.wait(lambda view: (link := view["scoped_disclosure"]) and link["preview"], 30)
    preview = capture["scoped_disclosure"]["preview"]
    assert preview["disclosed"][0]["device"] != preview["disclosed"][1]["device"]
    sender.click("scope-disclosure-send")
    arriving = receiver.wait(lambda view: (link := view["scoped_disclosure"]) and link["received"], 45)
    received = arriving["scoped_disclosure"]["received"]
    assert received["identities"] == preview["disclosed"] and received["recipient"] == preview["recipient"]
    receiver.click("scope-disclosure-confirm")
    acknowledged = sender.wait(lambda view: (link := view["scoped_disclosure"]) and link["sent"]
                               and link["sent"]["confirmed"], 45)["scoped_disclosure"]["sent"]
    unaffected = other.wait(lambda view: (link := view["scoped_disclosure"]) and link["context"] == excluded, 30)
    assert unaffected["scoped_disclosure"]["received"] is None
    assert acknowledged["id"] == received["id"]
    if check_rendered:
        sender.wait(lambda _: sender.widget("scope-disclosure-sent-confirmed") is not None, 15)
        receiver.wait(lambda _: receiver.widget("scope-disclosure-received-confirmed") is not None, 15)
    for window in (sender, receiver, other):
        window.click("scope-disclosure-close")
    return {"recipient_context": peer, "unrelated_context": excluded, "offer": received["id"],
            "confirmed": True, "unrelated_received": False}


def disclosure_roundtrip(start, close):
    sender, receiver, other = (start(name) for name in ("C", "D", "E"))
    cd = fresh_pair(sender, receiver, "D отдельно", "C отдельно для D")
    ce = fresh_pair(sender, other, "E отдельно", "C отдельно для E")
    assert cd["pins"][0]["own"] != ce["pins"][0]["own"]
    result = disclose_identity(sender, receiver, other, check_rendered=True)
    close(sender)
    close(receiver)
    sender = start("C-disclosure-reopen", sender)
    receiver = start("D-disclosure-reopen", receiver)
    render_witnesses = {}
    for window, label, direction in (
        (sender, "D отдельно", "sent"), (receiver, "C отдельно для D", "received")
    ):
        context = result["recipient_context"]
        tag = f"scope-disclosure-{direction}-confirmed"
        assert window.select(label)["selected"] == context
        window.click("scope-disclosure-open")

        def exact_confirmation(view):
            link = view["scoped_disclosure"]
            status = link and link[direction]
            widget = window.widget(tag)
            return (view["selected"] == context and link and link["context"] == context
                    and status and status["id"] == result["offer"] and status["confirmed"]
                    and widget and widget["eligible_center"])

        window.wait(exact_confirmation, 30)
        assert window.widget("scope-disclosure-confirm") is None
        frame_seq, widget = window.frame["seq"], window.widget(tag)
        render = window.screenshot()
        assert exact_confirmation(window.inspect())
        name = render["file"]
        assert name and Path(name).name == name
        width, height = render["size"]
        assert width > 0 and height > 0
        capture = window.directory / name
        header = f"P6\n{width} {height}\n255\n".encode("ascii")
        assert capture.stat().st_size == len(header) + 3 * width * height
        with capture.open("rb") as stream:
            assert stream.read(len(header)) == header
            stream.seek(0)
            sha256 = hashlib.file_digest(stream, "sha256").hexdigest()
        render_witnesses[direction] = {
            "actor": window.name, "context": context, "offer": result["offer"],
            "frame_seq": frame_seq, "widget": widget, "render": render,
            "ppm": capture.relative_to(window.out).as_posix(), "sha256": sha256,
        }
        window.click("scope-disclosure-close")
    result["reopened_exact_confirmations"] = ["sent", "received"]
    result["reopened_confirmation_renders"] = render_witnesses

    def ordinary(author, reader, body):
        _, queued = author.send(body, settle_draft=True)
        got = text_row(reader, body)
        own = sent_original(author, queued)
        assert (got["request_id"], got["event_id"]) == (own["request_id"], own["event_id"])
        return got

    forward = ordinary(sender, receiver, "Обычное сообщение после подтверждения связи")
    reverse = ordinary(receiver, sender, "Ответ после повторного открытия")
    assert sender.select("E отдельно")["selected"] == result["unrelated_context"]
    assert other.select("C отдельно для E")["selected"] == result["unrelated_context"]
    independent = ordinary(other, sender, "Отдельный контекст работает после подтверждения")
    result["ordinary"] = [forward, reverse, independent]
    for window in (sender, receiver, other):
        close(window)
    return result


def recovery_kit(window):
    fixture = load_driver("attachments").fixture
    package = fixture(window, "контекстный-комплект.bin")
    witness = fixture(window, "отдельное-подтверждение.bin")
    assert not package.exists() and not witness.exists()
    passphrase = secrets.token_urlsafe(24)
    window.click("scope-recovery-open")
    window.text("scope-recovery-package", str(package))
    window.text("scope-recovery-witness", str(witness))
    window.text("scope-recovery-passphrase", passphrase)
    window.click("scope-recovery-save")
    saved = window.wait(lambda view: (job := view["scoped_recovery"]) and job["state"] == "saved", 60)["scoped_recovery"]
    hashes = [hashlib.sha256(path.read_bytes()).hexdigest() for path in (package, witness)]
    window.text("scope-recovery-passphrase", secrets.token_urlsafe(24))
    window.click("scope-recovery-verify")
    rejected = window.wait(lambda view: (job := view["scoped_recovery"])
                           and job["state"] in ("failed", "unconfirmed")
                           and job["problem"] == "state vault recovery package authentication failed", 60)["scoped_recovery"]
    window.text("scope-recovery-passphrase", passphrase)
    window.click("scope-recovery-verify")
    verified = window.wait(lambda view: (job := view["scoped_recovery"]) and job["state"] == "verified", 60)["scoped_recovery"]
    assert saved["revision"] == verified["revision"] and len(verified["scopes"]) >= 2
    assert hashes == [hashlib.sha256(path.read_bytes()).hexdigest() for path in (package, witness)]
    return {"revision": verified["revision"], "scopes": verified["scopes"], "sha256": hashes,
            "wrong_password_refused": True, "wrong_password_state": rejected["state"]}


def recovery_checkpoint(window, passphrase, label, previous=None):
    fixture = load_driver("attachments").fixture
    package = fixture(window, f"комплект-{label}.bin")
    witness = fixture(window, f"подтверждение-{label}.bin")
    assert not package.exists() and not witness.exists()
    window.click("scope-recovery-open")
    window.text("scope-recovery-package", str(package))
    window.text("scope-recovery-witness", str(witness))

    def run(operation, state, previous_error=None, supplied=None):
        window.text("scope-recovery-passphrase", supplied or passphrase)
        window.click("scope-recovery-" + operation)
        return window.wait(lambda view: (job := view["scoped_recovery"]) and job["state"] == state
                           and (previous_error is None or job["problem"] != previous_error)
                           and (operation != "save" or package.exists() and witness.exists()), 60)["scoped_recovery"]

    saved = run("save", "saved")
    if previous:
        assert saved["revision"] > previous["revision"]
        window.text("scope-recovery-package", previous["files"][0])
        window.text("scope-recovery-witness", previous["files"][1])
        stale = run("verify", "failed")
        window.text("scope-recovery-package", str(package))
        window.text("scope-recovery-witness", str(witness))
        run("verify", "verified")
        window.text("scope-recovery-witness", previous["files"][1])
        mismatch = run("verify", "failed")
        assert stale["problem"] and mismatch["problem"]
        window.text("scope-recovery-witness", str(fixture(window, "несуществующее-подтверждение.bin")))
        run("verify", "failed", previous_error=mismatch["problem"])
        window.text("scope-recovery-witness", str(witness))
    else:
        rejected = run("verify", "failed", supplied=secrets.token_urlsafe(27))
        assert rejected["problem"] == "state vault recovery package authentication failed"
    verified = run("verify", "verified")
    assert verified["revision"] == saved["revision"]
    window.click("scope-recovery-close")
    return {"revision": verified["revision"], "scopes": verified["scopes"],
            "files": [str(package), str(witness)],
            "sha256": [hashlib.sha256(path.read_bytes()).hexdigest() for path in (package, witness)]}


def recovery_historical(window, former):
    current = window.wait(lambda view: (status := view["scoped_recovery"]) and status["state"] == "historical", 15)
    assert current["scoped_recovery"]["revision"] == former["revision"]
    window.click("scope-recovery-open")
    window.wait(lambda _: window.widget("scope-recovery-status") is not None, 10)
    window.click("scope-recovery-close")


def confirm_permission(author, reader):
    author.click("scope-device-panel")
    author.click("scope-device-renew")
    mark = author.mark()
    author.click("scope-device-copy")
    private = author.until(lambda event: event.get("kind") == "private-copied-invitation", 30, mark)[1]
    reader.click("scope-device-panel")
    reader.text("scope-device-invitation", private["invitation"])
    reader.click("scope-device-start")
    for window in (reader, author):
        state = window.wait(lambda view: (job := view["scoped_advance"]) and job["renew_permission"]
                            and job["confirmation"], 85)["scoped_advance"]
        assert state["former"] and state["former"] == state["successor"]
        window.click("scope-device-confirm")
    for window in (author, reader):
        window.wait(lambda view: (job := view["scoped_advance"]) and job["renew_permission"]
                    and job["status"] == "complete", 110)


def renew_expired_permission(author, reader, out):
    left_label, right_label = "Контакт для продления", "Отправитель для продления"
    initial = fresh_pair(author, reader, left_label, right_label)
    former = initial["current"]
    context = former[0]["contexts"][0]["context"]
    old_deadline = former[0]["contexts"][0]["expires"]
    for window, label in ((author, left_label), (reader, right_label)):
        window.wait(lambda view: all(lane["queue_ready"] for lane in contact(view, label)["contexts"]), 55)
    for window, label in ((author, left_label), (reader, right_label)):
        window.select(label)
        window.wait(lambda view: not contact(view, label)["contexts"][0]["permission_current"], 130)
    previous = text_row(reader, initial["received"]["text"])
    assert previous["event_id"] == initial["received"]["event_id"]
    draft = "Текст ждёт явного нового разрешения"
    load_driver("groups").stage_load_message(author, draft, out / "renewal-input-retries.jsonl")
    disabled = author.wait(lambda view: any(slot["context"] == context and slot["saved"] and slot["text"] == draft
                                            for slot in view["drafts"]), 40)
    assert author.widget("send") and not author.widget("send")["enabled"]
    assert not any(row["text"] == draft for row in disabled["pending"])
    confirm_permission(author, reader)
    active = []
    for window, label, old in ((author, left_label, former[0]), (reader, right_label, former[1])):
        current = active_scope(window, label, old["relationship"])
        assert [lane["context"] for lane in current["contexts"]] == [lane["context"] for lane in old["contexts"]]
        assert current["contexts"][0]["expires"] > old_deadline
        active.append(current)
    author.click("send")
    recorded = text_row(reader, draft)
    exact = sent_original(author, {**recorded, "context": context})
    assert exact["event_id"] == recorded["event_id"] and exact["request_id"] == recorded["request_id"]
    assert recorded["ordinal"] > previous["ordinal"]
    return {"expired_before_approval": True, "context": context, "old_deadline": old_deadline,
            "new_deadline": active[0]["contexts"][0]["expires"], "prior": previous, "new": recorded}


def prepare_legacy_rooms(author, reader):
    groups = load_driver("groups")
    channels = load_driver("channels")
    rooms = []
    for channel in (False, True):
        create = channels.create_channel if channel else groups.create_group
        title = "Прежний закрытый канал" if channel else "Прежняя закрытая группа"
        identifier = create(author, title)
        groups.open_group(author, identifier)
        groups.invite(author, reader, identifier, "B", 2, ())
        groups.open_group(reader, identifier)
        _, sent = groups.group_send(author, identifier, "До перехода · " + title)
        groups.expect_group(reader, identifier, sent)
        rooms.append({"room": identifier, "title": title, "channel": channel, "original": sent})
    return rooms


def verify_legacy_rooms(author, reader, rooms):
    groups = load_driver("groups")
    for room in rooms:
        identifier = room["room"]
        group = groups.wait_group(reader, identifier, count=2)
        assert not group["scoped"]
        groups.open_group(reader, identifier)
        groups.expect_group(reader, identifier, room["original"])
        groups.open_group(author, identifier)
        _, sent = groups.group_send(author, identifier, "После перехода · " + room["title"])
        room["after"] = groups.expect_group(reader, identifier, sent)


def queue_legacy_offline(author, out):
    files = load_driver("attachments")
    group_files = load_driver("group-files")
    body = "Материализованный текст до Seal при закрытом окне получателя"
    load_driver("groups").stage_load_message(author, body, out / "upgrade-input-retries.jsonl")
    author.click("send")
    materialized = author.wait(lambda view: any(row["text"] == body and row["state"] == "Materialized"
                                               and row["event_id"] for row in view["pending"]), 40)
    original = next(row for row in materialized["pending"] if row["text"] == body)
    source = files.fixture(author, "прежний-офлайн-оригинал.bin")
    group_files.patterned(source, 43211, 51)
    prepared = files.sent_file(author, source)
    author.click("file-send")
    local = author.wait(lambda view: files.file_in_history(view, source.name, set()), 90)
    attachment = files.file_in_history(local, source.name, set())
    assert not attachment["incoming"] and attachment["attachment"]["id"] == prepared["attachment"]
    return {"text": original, "file": attachment, "source": str(source)}


def finish_legacy_offline(reader, card, previous, debt):
    files = load_driver("attachments")
    select_previous(reader, card, previous)
    pending = debt["text"]
    arrived = text_row(reader, pending["text"])
    assert (arrived["request_id"], arrived["event_id"]) == (pending["request_id"], pending["event_id"])
    source = Path(debt["source"])
    ready = reader.wait(lambda view: files.file_in_history(view, source.name, set()), 100)
    attachment = files.file_in_history(ready, source.name, set())
    assert attachment["incoming"] and attachment["attachment"] == debt["file"]["attachment"]
    assert (attachment["request_id"], attachment["event_id"]) == (debt["file"]["request_id"], debt["file"]["event_id"])
    reader.click("file-download:" + attachment["event_id"])
    files.wait_save(reader, attachment)
    saved = files.fixture(reader, "прежний-офлайн-экспорт.bin")
    files.export(reader, attachment, saved.name)
    reader.wait(lambda view: view.get("file_action") == "saved", 60)
    history = reader.history()
    assert all(sum(item["event_id"] == event for item in history) == 1 for event in (arrived["event_id"], attachment["event_id"]))
    return {"text": arrived, "file": attachment, "export": files.same_file(source, saved)}


def join_scoped_room(author, reader, contact_label, card, before_repeat=None):
    groups = load_driver("groups")
    identifier = card["id"]
    expected_members = len(card["members"]) + 1
    groups.open_group(author, identifier)
    selected_contact = contact(author.inspect(), contact_label)
    invite = "group-invite:" + selected_contact["relationship"]
    if author.widget("conversation-details") and not author.widget("conversation-details-close"):
        author.click("conversation-details")
        author.inspect()
    if not author.widget(invite):
        author.click("group-invite-list")
    def request_invitation():
        author.click(invite)
        return author.wait(lambda view: (selected := groups.group(view, identifier))
                           and (selected["invitation"] or before_repeat and
                                "Сначала завершите текущее приглашение" in (view["groups"]["notice"] or "")), 60)

    admitted = request_invitation()
    if not groups.group(admitted, identifier)["invitation"]:
        # The Owner explicitly refused before creating a new invitation. Allow
        # the previous signed admission to settle through its ordinary carrier.
        before_repeat()
        group = groups.group(author.inspect(), identifier)
        assert group["head"] == card["head"] and len(group["members"]) == len(card["members"])
        if not author.widget(invite):
            if not author.widget("conversation-details-close"):
                author.click("conversation-details")
            author.click("group-invite-list")
        admitted = request_invitation()
    invitation = groups.group(admitted, identifier)["invitation"]
    assert invitation is not None, admitted["groups"]["notice"]
    prior_roster = [member["peer"] for member in card["members"]]
    incoming = groups.wait_group(reader, identifier, "Invited", len(prior_roster))
    assert incoming["scoped"] and incoming["invitation"]["audience"] == prior_roster
    assert incoming["invitation"]["id"] == invitation["id"] and incoming["invitation"]["expires"] == invitation["expires"]
    groups.open_group(reader, identifier)
    reader.click("group-accept")
    groups.wait_group(reader, identifier, "Joining", len(prior_roster))
    author.click("scoped-room-confirm-candidate")
    active = groups.wait_group(author, identifier, count=expected_members)
    other = groups.wait_group(reader, identifier, count=expected_members)
    assert active["head"] == other["head"] and active["members"] != other["members"]
    assert [member["peer"] for member in active["members"]] == [member["peer"] for member in other["members"]]
    assert all(member["peer"]["account"] not in (author.inspect()["account"], reader.inspect()["account"])
               for member in active["members"])
    return active, other


def scoped_room(author, reader, contact_label, channel=False):
    groups = load_driver("groups")
    files = load_driver("group-files")
    revisions = load_driver("revisions")
    prefix = "Закрытый контекстный канал" if channel else "Малая контекстная группа"
    author.click("scoped-channel-new" if channel else "scoped-group-new")
    author.text("group-title", prefix)
    author.click("group-create")

    def created(view):
        return next((card for card in view["groups"]["groups"] if card["title"] == prefix), None)

    card = created(author.wait(created, 30))
    assert card["scoped"] and card["is_creator"] and (card["channel_audience"] is not None) == channel
    identifier = card["id"]
    active, other = join_scoped_room(author, reader, contact_label, card)
    _, text = groups.group_send(author, identifier, f"Первое защищённое сообщение · {prefix}")
    read = groups.expect_group(reader, identifier, text)
    if not channel:
        _, response = groups.group_send(reader, identifier, "Ответ участника контекстной группы")
        groups.expect_group(author, identifier, response)
    else:
        assert not reader.widget("group-send") or not reader.widget("group-send")["enabled"]
    corrected = f"Уточнённая версия · {prefix}"
    revisions.edit(author, text["id"], corrected)
    original = revisions.reconcile(author, text["id"])
    revisions.close_editor(author, text["id"])
    revised = revisions.group_current(reader, identifier, text["id"], corrected)
    assert revised["event"] == bytes(original["pending"]["state"]["Event"]).hex()
    source = files.FILES.fixture(author, ("scoped-channel" if channel else "scoped-group") + "-data.bin")
    files.patterned(source, 96 * 1024, 53 if channel else 211)
    prepared = files.ready(author, identifier, source)
    sent = files.send(author, identifier, prepared)
    available = files.matching(reader, identifier, sent, "available")
    files.download(reader, available)
    verified = files.matching(reader, identifier, sent, "verified")
    export = files.save(reader, identifier, verified, source.stem + "-saved.bin")
    shown = files.file_row(reader.frame["view"], identifier, source.name, sent["id"])
    assert shown and shown["file"]["object"] == verified["file"]["object"]
    export_revision = shown["file"]["revision"]
    files.saved(reader, identifier, export.name)
    new_file = files.FILES.same_file(source, export)
    # Export status and the history projection arrive independently. Give the
    # second gesture a fresh copy revision after the first Save As completed.
    def refreshed_copy(view):
        row = files.file_row(view, identifier, source.name, sent["id"], shown["file"]["object"])
        return row and row["file"]["status"] == "verified" and row["file"]["revision"] > export_revision

    reader.wait(refreshed_copy, 30)
    existing = files.FILES.fixture(reader, source.stem + "-replaced.bin")
    existing.write_bytes(b"existing version")
    files.save(reader, identifier, verified, existing.name)
    tag = "group-replace:" + sent["id"]
    files.show_history_control(reader, tag)
    assert existing.read_bytes() == b"existing version"
    reader.click(tag)
    files.saved(reader, identifier, existing.name)
    replaced = files.FILES.same_file(source, existing)
    assert replaced == new_file
    return {"room": active, "reader": other, "text": read, "revision": revised, "file": verified,
            "export": str(export), "replacement": str(existing), "bytes": new_file}


def scoped_rejoin(author, reader, room):
    groups = load_driver("groups")
    files = load_driver("group-files")
    identifier = room["room"]["id"]
    former = next(member for member in room["reader"]["members"] if member["local"])
    groups.open_group(author, identifier)
    source = files.FILES.fixture(author, "файл-прежнего-состава.bin")
    files.patterned(source, 32719, 151)
    sent = files.send(author, identifier, files.ready(author, identifier, source))
    groups.open_group(reader, identifier)
    available = files.matching(reader, identifier, sent, "available")
    assert available["file"]["can_download"] and available["file"]["downloaded"] == 0
    assert groups.remove_member(author, identifier, former["peer"]["account"]) == former["id"]
    groups.wait_group(reader, identifier, "Removed")
    removed = files.matching(reader, identifier, sent, "blocked")
    assert not removed["file"]["can_download"] and removed["file"]["downloaded"] == 0
    current = groups.wait_group(author, identifier, count=1)
    _, rejoined = join_scoped_room(author, reader, "B", current)
    new_leaf = next(member for member in rejoined["members"] if member["local"])
    assert new_leaf["id"] != former["id"] and new_leaf["peer"]["device"] != former["peer"]["device"]
    groups.open_group(reader, identifier)
    retained = files.matching(reader, identifier, sent, "blocked")
    assert not retained["file"]["can_download"] and retained["file"]["downloaded"] == 0
    assert retained["file"]["object"] == removed["file"]["object"] == available["file"]["object"]
    tag = "group-download:" + sent["id"]
    assert not reader.widget(tag) or not reader.widget(tag)["enabled"]
    previously_saved = Path(room["export"])
    assert previously_saved.stat().st_size == room["bytes"]["bytes"]
    assert hashlib.sha256(previously_saved.read_bytes()).hexdigest() == room["bytes"]["sha256"]
    fresh_body = "Сообщение после нового вступления с отдельным удостоверением"
    _, fresh = groups.group_send(author, identifier, fresh_body)
    groups.expect_group(reader, identifier, fresh)
    assert not reader.widget(tag) or not reader.widget(tag)["enabled"]
    return {"former_leaf": former["id"], "new_leaf": new_leaf["id"], "old_file": sent["id"],
            "new_text": fresh["id"], "original_download_refused": True}


def advance_device(a, b, reopen_b, old_text, reply, out, interrupted=None):
    a.select("B")
    b.select("A")
    for window, label in ((a, "B"), (b, "A")):
        # A device change endorses both lanes. The standby needs to finish
        # its existing Ready exchange but need not hold a simultaneous lease.
        def both_ready(view):
            lanes = [lane for lane in contact(view, label)["contexts"] if lane["scoped"]]
            return len(lanes) == 2 and all(lane["queue_ready"] for lane in lanes)
        window.wait(both_ready, 65)
    former_a = contact(a.inspect(), "B")
    former_b = contact(b.inspect(), "A")
    exact_context = former_b["contexts"][0]["context"]
    load_driver("groups").stage_load_message(b, reply, out / "device-input-retries.jsonl")

    def protected_reply(view):
        return next((draft for draft in view["drafts"] if draft["context"] == exact_context
                     and draft["text"] == reply and draft["saved"]), None)

    draft_before = protected_reply(b.wait(protected_reply, 30))
    a.click("scope-device-panel")
    a.click("scope-device-start")
    mark = a.mark()
    a.click("scope-device-copy")
    _, private = a.until(lambda event: event.get("kind") == "private-copied-invitation", 30, mark)
    b.click("scope-device-panel")
    b.text("scope-device-invitation", private["invitation"])
    b.click("scope-device-start")
    received = b.wait(lambda view: (stage := view.get("scoped_advance")) and stage["confirmation"], 75)["scoped_advance"]
    assert received["former"] and received["successor"] and received["former"] != received["successor"]
    b.click("scope-device-confirm")
    b.wait(lambda view: (stage := view.get("scoped_advance")) and stage["status"] == "preparing", 40)
    b = reopen_b(b)
    b.select("A")
    a.wait(lambda view: (stage := view.get("scoped_advance")) and stage["confirmation"], 100)
    shown = a.inspect()["scoped_advance"]
    assert [shown["former"], shown["successor"]] == [received["former"], received["successor"]]
    a.click("scope-device-confirm")
    preserved = None
    if interrupted:
        deadline = json.loads(base64.urlsafe_b64decode(private["invitation"].split("/")[-1] + "==="))["expires"]
        a, b, preserved = interrupted(a, b, deadline)
    if preserved and preserved["interruption"] == "lapsed":
        for window, label in ((a, "B"), (b, "A")):
            local = window.wait(lambda view: (stage := view.get("scoped_advance"))
                                and stage["status"] == "renew-after-advance" and stage["can_start"], 65)
            assert not contact(local, label)["contexts"][0]["permission_current"]
            assert window.widget("send") and not window.widget("send")["enabled"]
        confirm_permission(a, b)
        preserved["explicit_new_permission"] = True
    complete = lambda view: (stage := view.get("scoped_advance")) and stage["status"] == "complete"
    a.wait(complete, 140)
    b.wait(complete, 140)
    for window, label, previous in ((a, "B", former_a), (b, "A", former_b)):
        card = contact(window.inspect(), label)
        assert card["relationship"] == previous["relationship"]
        assert [row["context"] for row in card["contexts"]] == [row["context"] for row in previous["contexts"]]
        active_scope(window, label, previous["relationship"])
    prior = text_row(b, old_text)
    content = "Подтверждённое новое устройство в прежней контекстной переписке"
    _, sent = a.send(content, settle_draft=True)
    read = text_row(b, content)
    exact = sent_original(a, sent)
    assert exact["event_id"] == read["event_id"] and exact["request_id"] == read["request_id"]
    assert sent["context"] == former_a["contexts"][0]["context"] and read["ordinal"] > prior["ordinal"]
    return a, b, {"same_wire": sent["context"], "prior": prior, "new": read, "confirmed": [shown["former"], shown["successor"]],
                  "reply_draft_before": draft_before, "expiry_resume": preserved}


def ready_scope_send(window, context, body):
    previous = None

    def stable(view):
        nonlocal previous
        assert view["selected"] == context
        button = window.widget("send")
        # Autosave can temporarily disable Send between down and up without
        # accepting an original. Start the measurement with a durable draft
        # and a stable actionable button. The clock still begins at down.
        if not (button and button["enabled"] and button["eligible_center"] and any(
            draft["context"] == context and draft["text"] == body and draft["saved"] for draft in view["drafts"]
        )):
            previous = None
            return False
        display = button["id"], button["rect"]
        same = display == previous
        previous = display
        return same

    window.wait(stable, 30)
    return window.widget("send")


def scope_load(a, b, c, d, group, channel, evidence, before_sample=None, *,
               before_pointer=None, after_send=None, after_sample=None):
    groups = load_driver("groups")
    files = load_driver("group-files")
    revisions = load_driver("revisions")
    rooms = [group, channel]
    loads = []
    for index, room in enumerate(rooms):
        groups.open_group(a, room)
        source = files.FILES.fixture(a, f"контекст-нагрузка-{index}.bin")
        files.patterned(source, 128 * 1024 * 1024, 33 + index)
        sent = files.send(a, room, files.ready(a, room, source))
        loads.append((room, source, sent))
    copies = []
    for room, _, sent in loads:
        groups.open_group(b, room)
        incoming = files.matching(b, room, sent, "available")
        # The reading toolbar can move or rebind Download when it arrives.
        # Wait for the selected room's ordinary reading projection first.
        b.wait(lambda view: view["group_selection"] == room and not view["reading"]["pending"]
               and bytes(((view["reading"]["selected"] or {}).get("target") or {}).get("Room", [])).hex() == room,
               30)
        files.download(b, incoming)
        copies.append(files.matching(b, room, sent, "downloading")["file"]["object"])
    room_text = []
    for room in rooms:
        groups.open_group(a, room)
        room_text.append(groups.group_send(a, room, f"Текст во время загрузки {room[:8]}")[1])
    measured_context = a.select("B")["selected"]
    b.select("A")
    b.wait(lambda _: all(0 < files.local_parts(b, copy) < 512 for copy in copies), 45)
    other_context = c.select("D отдельно")["selected"]
    assert d.select("C отдельно для D")["selected"] == other_context
    cross_send = Barrier(2, timeout=45)

    def unaffected():
        body = "Другая контекстная переписка во время файловой нагрузки"
        c.stage(body)
        button = ready_scope_send(c, other_context, body)
        cross_send.wait()
        begin = time.perf_counter()
        pointer = c.command("click", widget="send", id=button["id"])
        c.until(lambda event: event["kind"] == "frame" and event["seq"] == pointer)
        row = text_row(d, body)
        exact = sent_original(c, {**row, "context": other_context})
        assert row["event_id"] == exact["event_id"] and row["request_id"] == exact["request_id"]
        return {"start": begin, "end": time.perf_counter(), "event": row["event_id"], "pointer": pointer}

    timings = []
    with ThreadPoolExecutor(max_workers=1) as tasks:
        parallel = None
        for sample in range(62):
            if before_sample is not None:
                before_sample(sample)
            if sample == 12:
                parallel = tasks.submit(unaffected)
            body = f"Контекстный текст при передаче файлов {sample:03d}"
            groups.stage_load_message(a, body, evidence / "load-input-retries.jsonl")
            watch = revisions.watch(b, body)
            button = ready_scope_send(a, measured_context, body)
            if sample == 12:
                cross_send.wait()
            if before_pointer is not None:
                before_pointer(sample)
            started = time.perf_counter()
            pointer = a.command("click", widget="send", id=button["id"])
            send_tick, send_frame = a.until(lambda event: event["kind"] == "frame" and event["seq"] == pointer)
            if after_send is not None:
                after_send(sample, send_tick, send_frame, copies)
            rendered, event = revisions.render(b, watch)
            row = {"sample": sample, "sender_seq": pointer, "watch_seq": watch, "body": body,
                   "start": started, "render": rendered, "ms": (rendered - started) * 1000, "event": event,
                   "parts": [files.local_parts(b, copy) for copy in copies]}
            timings.append(row)
            with (evidence / "scope-latency.jsonl").open("a", encoding="utf-8") as stream:
                stream.write(json.dumps(row, ensure_ascii=False) + "\n")
            if after_sample is not None:
                after_sample(row)
        independent = parallel.result()
    concurrent = max(independent["start"], timings[12]["start"]) < min(independent["end"], timings[12]["render"])
    assert concurrent
    stored = {row["event_id"] for row in b.history()}
    assert len({item["event"] for item in timings}) == 62 and all(item["event"] in stored for item in timings)
    eligible = sorted(row["ms"] for row in timings if all(0 < count < 512 for count in row["parts"]))
    assert len(eligible) == 62 and all(after > before for before, after in zip(timings[0]["parts"], timings[-1]["parts"]))
    p95, maximum = eligible[math.ceil(0.95 * len(eligible)) - 1], eligible[-1]
    exports = []
    for index, (room, source, sent) in enumerate(loads):
        groups.open_group(b, room)
        groups.expect_group(b, room, room_text[index])
        verified = files.matching(b, room, sent, "verified", 420)
        destination = files.save(b, room, verified, f"контекст-после-нагрузки-{index}.bin")
        files.saved(b, room, destination.name)
        exports.append(files.FILES.same_file(source, destination))
    return {"samples": len(eligible), "p95_ms": p95, "max_ms": maximum, "room_events": room_text,
            "saved_drafts_before_pointer": True,
            "other_conversation": independent, "exports": exports, "history_matches": len(timings)}


def seed_v8(start, close, predecessor):
    revisions = load_driver("revisions")
    files = load_driver("attachments")
    group_files = load_driver("group-files")
    a = start("A-predecessor", executable=predecessor, ttl=14400)
    b = start("B-predecessor", executable=predecessor, ttl=14400)
    DESKTOP.pair(a, b, "B", right_label="A")
    a.select("B")
    b.select("A")
    text = "Исходное сообщение до обновления профиля"
    _, sent = a.send(text)
    text_row(b, text)
    sent = sent_original(a, sent)
    changed = "Редакция до контекстной идентичности"
    revisions.edit(a, sent["event_id"], changed)
    edited = revisions.reconcile(a, sent["event_id"])
    revisions.close_editor(a, sent["event_id"])
    prior_version = direct_revision(b, sent["event_id"], changed)
    assert prior_version["version"]["event"] == bytes(edited["pending"]["state"]["Event"]).hex()
    source = files.fixture(a, "вложение-v8.bin")
    group_files.patterned(source, 32719, 51)
    attached = files.receive(a, b, files.sent_file(a, source), set())
    files.wait_save(b, attached)
    draft = "Локальный черновик до перехода формата"
    context = b.inspect()["selected"]
    b.stage(draft)
    matches_draft = lambda view: any(row["context"] == context and row["saved"] and row["text"] == draft for row in view["drafts"])
    b.wait(matches_draft, 30)
    header = lambda window: json.loads((window.home / "setup.json").read_text(encoding="utf-8"))
    prior = header(b)
    assert prior["version"] == 8 and prior["revisions"]["ready"]
    close(b)
    debt = "Отправка из старой версии в отсутствие получателя"
    a.stage(debt)
    a.click("send")
    materialized = a.wait(lambda view: any(row["text"] == debt and row["state"] == "Materialized" and row["event_id"]
                                           for row in view["pending"]), 40)
    original = next(row for row in materialized["pending"] if row["text"] == debt)
    close(a)
    originals = {window.name: group_files.profile_files(window.directory) for window in (a, b)}
    return {"prior": prior, "a": str(a.directory), "b": str(b.directory), "originals": originals,
            "original": sent, "edition": edited["pending"]["state"]["Event"], "changed": changed,
            "source": str(source), "file": attached, "draft": draft, "context": context, "debt": original}


def predecessor_refusal(predecessor, out, deadline, directory, actors, name):
    group_files = load_driver("group-files")
    before = group_files.profile_files(directory)
    old = DESKTOP.Window(predecessor, out, name, deadline, directory=directory, background=True)
    actors.append(old)
    refused = old.wait(lambda view: view["lifecycle"] == "Failed", 45)
    assert any(reason in refused.get("problem", "") for reason in (
        "Unsupported account header", "Неизвестный формат профиля", "Account scoped identity version fence")), refused
    old.close(expected_failure=True)
    assert group_files.profile_files(directory) == before
    return refused["problem"]


def interrupt_v8(exe, predecessor, out, deadline, directory, actors):
    header_path = directory / "profile" / "setup.json"
    steps = []
    for boundary in ("profile-written", "vault-written"):
        interrupted = DESKTOP.Window(exe, out, "B-pending-" + boundary, deadline, directory=directory,
                                     extra_env={"KILOGRAM_TEST_SCOPED_INIT_STOP": boundary}, background=True)
        actors.append(interrupted)
        failed = interrupted.wait(lambda view: view["lifecycle"] == "Failed", 60)
        assert "Controlled scoped initialization interruption: " + boundary in failed["problem"]
        interrupted.close(expected_failure=True, expected_owner_started=True)
        raw = header_path.read_bytes()
        pending = json.loads(raw)["scoped_identity"]
        assert json.loads(raw)["version"] == 9 and not pending["ready"]
        steps.append({"boundary": boundary, "header_sha256": hashlib.sha256(raw).hexdigest(),
                      "fence_sha256": hashlib.sha256(pending["token"].encode()).hexdigest(),
                      "closure": interrupted.closure})
        if boundary == "profile-written":
            steps[-1]["old_image_refused_before_owner"] = predecessor_refusal(
                predecessor, out, deadline, directory, actors, "B-pending-refused-by-predecessor")
    assert steps[0]["header_sha256"] == steps[1]["header_sha256"]
    return steps


def migrate_v8(start, close, actors, predecessor, out, deadline, seed, interrupt_exe=None):
    files = load_driver("attachments")
    group_files = load_driver("group-files")
    prior, sent, changed = seed["prior"], seed["original"], seed["changed"]
    original, draft, context = seed["debt"], seed["draft"], seed["context"]
    source, attached = Path(seed["source"]), seed["file"]
    a_path, b_path = Path(seed["a"]), Path(seed["b"])
    for role, path in (("A-predecessor", a_path), ("B-predecessor", b_path)):
        assert group_files.profile_files(path) == seed["originals"][role]
    interrupted = interrupt_v8(interrupt_exe, predecessor, out, deadline, b_path, actors) if interrupt_exe else []
    matches_draft = lambda view: any(row["context"] == context and row["saved"] and row["text"] == draft for row in view["drafts"])
    b = start("B-new-before-peer", b_path)
    header = lambda window: json.loads((window.home / "setup.json").read_text(encoding="utf-8"))
    upgraded = header(b)
    assert upgraded["version"] == 9 and upgraded["scoped_identity"]["ready"]
    if interrupted:
        assert hashlib.sha256(upgraded["scoped_identity"]["token"].encode()).hexdigest() == interrupted[-1]["fence_sha256"]
    assert all(upgraded[field] == prior[field] for field in ("local_id", "public", "attachments", "groups", "group_files", "channels", "revisions", "composer"))
    b.select("A")
    local = direct_revision(b, sent["event_id"], changed)
    assert local["event_id"] == sent["event_id"] and local["version"]["event"] == bytes(seed["edition"]).hex()
    b.wait(matches_draft, 30)
    assert not any(row["text"] == original["text"] for row in b.history())
    destination = files.fixture(b, "проверенная-копия-из-v8.bin")
    files.export(b, attached, destination.name)
    b.wait(lambda view: view.get("file_action") == "saved", 60)
    equality = files.same_file(source, destination)
    a = start("A-new-with-prior-debt", a_path)
    a.select("B")
    read = text_row(b, original["text"])
    assert read["request_id"] == original["request_id"] and read["event_id"] == original["event_id"]
    assert sum(row["event_id"] == original["event_id"] for row in b.history()) == 1
    close(b)
    close(a)
    refused = predecessor_refusal(predecessor, out, deadline, b.directory, actors, "B-refused-by-predecessor")
    return {"before": 8, "after": 9, "old_original": sent["event_id"], "revision": local["version"]["event"],
            "saved_file": equality, "retained_draft": draft, "queued_original": original["event_id"],
            "old_image_refused_before_owner": refused, "controlled_interruptions": interrupted}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--exe", type=Path, required=True)
    parser.add_argument("--evidence", type=Path, required=True)
    parser.add_argument("--seconds", type=int, required=True)
    parser.add_argument("--background", action="store_true", required=True)
    parser.add_argument("--fresh", action="store_true")
    parser.add_argument("--privacy", action="store_true")
    parser.add_argument("--disclosure-only", action="store_true")
    parser.add_argument("--renewal", action="store_true")
    parser.add_argument("--legacy-continuity", action="store_true")
    parser.add_argument("--rooms", action="store_true")
    parser.add_argument("--device", action="store_true")
    parser.add_argument("--advance-expiry", choices=("staged", "reply", "locators", "lapsed"))
    parser.add_argument("--recovery-checkpoint", action="store_true")
    parser.add_argument("--decline", action="store_true")
    parser.add_argument("--load", action="store_true")
    parser.add_argument("--mixed-v8", type=Path)
    parser.add_argument("--legacy-peer-v8", action="store_true")
    parser.add_argument("--seed-v8", action="store_true")
    parser.add_argument("--resume-v8", type=Path)
    parser.add_argument("--interrupt-v8", action="store_true")
    parser.add_argument("--pair-diagnostic", action="store_true")
    args = parser.parse_args()
    assert not args.load or args.fresh and args.rooms and not args.pair_diagnostic
    assert not args.advance_expiry or args.device and args.pair_diagnostic and not args.load
    assert not args.recovery_checkpoint or args.device and args.pair_diagnostic and not args.advance_expiry
    assert not args.privacy or args.fresh
    if args.disclosure_only and any(value for name, value in vars(args).items()
                                    if name not in {"exe", "evidence", "seconds", "background", "disclosure_only"}):
        parser.error("--disclosure-only must run separately")
    assert not args.renewal or not any((args.fresh, args.rooms, args.device, args.load, args.privacy, args.mixed_v8))
    assert not args.legacy_continuity or not (args.mixed_v8 or args.rooms)
    assert not (args.seed_v8 or args.resume_v8) or args.mixed_v8
    assert not (args.seed_v8 and args.resume_v8)
    assert not args.interrupt_v8 or (args.mixed_v8 and not args.seed_v8)
    assert not args.legacy_peer_v8 or (args.mixed_v8 and not any((args.seed_v8, args.resume_v8, args.interrupt_v8)))
    assert not args.decline or (args.pair_diagnostic and not any((args.fresh, args.rooms, args.device, args.load,
                                                                    args.mixed_v8, args.legacy_continuity, args.renewal)))
    out = args.evidence.resolve()
    assert DESKTOP.ROOT / ".tmp/usable-peer-chat" in out.parents
    out.mkdir(parents=True, exist_ok=False)
    deadline = time.perf_counter() + args.seconds
    actors = []
    observed = {"passed": False, "closures": []}

    controls = {name: out / f"controlled-{name}.json" for name in ("A", "B")} if args.advance_expiry else {}
    def control(name, **schedule):
        destination = controls[name]
        temporary = destination.with_suffix(".next")
        temporary.write_text(json.dumps(schedule), encoding="utf-8")
        temporary.replace(destination)

    for role in controls:
        control(role)

    def start(name, previous=None, executable=None, ttl=1800):
        schedule = controls.get(name.split("-")[0])
        window = DESKTOP.Window(executable or args.exe, out, name, deadline, background=True,
                                directory=previous if isinstance(previous, Path) else previous.directory if previous else None, ttl=ttl,
                                extra_env={"KILOGRAM_TEST_OD2_SCHEDULE": str(schedule)} if schedule else None)
        actors.append(window)
        window.create()
        return window

    def close(window):
        window.close()
        observed["closures"].append(window.name)

    try:
        if args.disclosure_only:
            observed["disclosure"] = disclosure_roundtrip(start, close)
            observed["passed"] = True
            return
        if args.mixed_v8:
            assert args.mixed_v8.resolve() == DESKTOP.ROOT / ".tmp/usable-peer-chat/gui-bin-v8-compat/kilogram-windows.exe"
            if args.legacy_peer_v8:
                observed["legacy_peer"] = legacy_peer(start, close, args.mixed_v8)
                observed["passed"] = True
                return
            if args.resume_v8:
                predecessor = args.resume_v8.resolve()
                assert predecessor.parent == DESKTOP.ROOT / ".tmp/usable-peer-chat" and predecessor.name.startswith("gui-public-")
                earlier = predecessor / "gui-public-case"
                seed = json.loads((earlier / "v8-seed.json").read_text(encoding="utf-8"))
                assert all(earlier in Path(seed[name]).resolve().parents for name in ("a", "b", "source"))
            else:
                seed = seed_v8(start, close, args.mixed_v8)
                (out / "v8-seed.json").write_text(json.dumps(seed, ensure_ascii=False, indent=2), encoding="utf-8")
            if not args.seed_v8:
                observed["migration"] = migrate_v8(start, close, actors, args.mixed_v8, out, deadline, seed,
                                                   interrupt_exe=args.exe if args.interrupt_v8 else None)
            else:
                observed["seeded_profiles"] = 2
            observed["passed"] = True
            return
        if args.renewal:
            author = start("A-permission", ttl=90)
            reader = start("B-permission", ttl=90)
            observed["renewal"] = renew_expired_permission(author, reader, out)
            close(reader)
            close(author)
            observed["passed"] = True
            return
        a = start("A")
        names = ("B",) if args.pair_diagnostic else ("B", "C", "D", "E")
        remote = {name: start(name) for name in names}
        for name, peer in remote.items():
            DESKTOP.pair(a, peer, name, right_label="A")
        b = remote["B"]
        before = {item["label"]: item for item in a.inspect()["contacts"]}
        assert len(before) == len(names) and all(len(card["contexts"]) == 2 for card in before.values())
        other_cards = {}
        for label in names[1:]:
            receiver = remote[label]
            prior_context = a.select(label)["selected"]
            receiver.select("A")
            seed = f"Сообщение для {label} до перехода другой карточки"
            _, pending = a.send(seed, settle_draft=True)
            received = text_row(receiver, seed)
            sent = sent_original(a, pending)
            assert (sent["event_id"], sent["request_id"]) == (received["event_id"], received["request_id"])
            retained = f"Независимый сохранённый черновик для {label}"
            load_driver("groups").stage_load_message(a, retained, out / "full-card-input-retries.jsonl")
            a.wait(lambda view: any(slot["context"] == prior_context and slot["saved"] and slot["text"] == retained
                                    for slot in view["drafts"]), 30)
            other_cards[label] = {"context": prior_context, "original": sent, "draft": retained}
        if args.legacy_continuity:
            observed["legacy_rooms"] = prepare_legacy_rooms(a, b)
        a.select("B")
        b.select("A")
        previous_b = b.inspect()["selected"]
        prior_b = contact(b.inspect(), "A")
        active_old = a.inspect()["selected"]
        old_text = "Прежнее личное сообщение"
        _, legacy_send = a.send(old_text, settle_draft=True)
        legacy_received = text_row(b, old_text)
        legacy_send = sent_original(a, legacy_send)
        assert legacy_send["event_id"] == legacy_received["event_id"]
        draft = "Прежний локальный черновик"
        def retain_draft():
            load_driver("groups").stage_load_message(a, draft, out / "upgrade-input-retries.jsonl")
            a.wait(lambda v: any(d["context"] == active_old and d["saved"] and d["text"] == draft for d in v["drafts"]), 30)
        if not args.legacy_continuity:
            retain_draft()

        open_transition(a, "B", "scope-propose")
        a.text("scope-name", "Имя A только для B")
        a.click("scope-propose")
        open_transition(b, "A", "scope-propose")
        b.wait(lambda v: any(stage["reply_needed"] for stage in v["scoped_upgrades"]), 40)
        b.text("scope-name", "Имя B только для A")
        b.click("scope-propose")
        for left in (a, b):
            left.ready_widget("scope-confirm", 40)
        pins_a = next(entry for entry in a.inspect()["scoped_upgrades"] if entry["card"] == before["B"]["relationship"])
        pins_b = next(entry for entry in b.inspect()["scoped_upgrades"] if entry["card"] == prior_b["relationship"])
        assert pins_a["own"] == pins_b["peer"] and pins_a["peer"] == pins_b["own"]
        assert pins_a["own"] != a.inspect()["account"] and pins_b["own"] != b.inspect()["account"]
        assert pins_a["displayed"] == pins_b["displayed"]
        a.click("scope-confirm")
        b.click("scope-confirm")
        a.ready_widget("scope-seal", 60)
        b.ready_widget("scope-seal", 60)
        if args.decline:
            observed["refused_transition"] = refuse_before_local_seal(start, close, a, b, before, previous_b, draft)
            observed["passed"] = True
            return
        if args.legacy_continuity:
            close(b)
            a.select("B")
            observed["offline_before_seal"] = queue_legacy_offline(a, out)
            retain_draft()
        close(a)
        a = start("A-prepared-reopen", a)
        open_transition(a, "B", "scope-seal")
        a.click("scope-seal")
        a.wait(lambda v: not contact(v, "B")["contexts"][0]["queue_ready"], 40)
        close(a)
        a = start("A-sealed-reopen", a)
        if args.legacy_continuity:
            a.click("contact:" + before["B"]["relationship"])
            a.wait(lambda view: view["selected"] == active_old, 30)
            history = a.history()
            original = observed["offline_before_seal"]
            assert all(any(row["request_id"] == item["request_id"] and row["event_id"] == item["event_id"] for row in history)
                       for item in (original["text"], original["file"]))
            observed["offline_after_seal_reopen_before_peer"] = True
            b = start("B-prepared-reopen", b)
            open_transition(b, "A", "scope-seal")
        b.click("scope-seal")

        active_a = active_scope(a, "B", before["B"]["relationship"])
        active_b = active_scope(b, "A", prior_b["relationship"])
        if not args.pair_diagnostic:
            capacity = a.wait(lambda view: view.get("composer_context_capacity") == 16, 40)
            observed["draft_capacity"] = capacity["composer_context_capacity"]
        new_text = "Первое контекстное сообщение после повторного открытия"
        a.select("B")
        b.select("A")
        _, scoped_send = a.send(new_text, settle_draft=True)
        scoped_received = text_row(b, new_text)
        scoped_send = sent_original(a, scoped_send)
        assert scoped_send["event_id"] == scoped_received["event_id"]
        assert scoped_received["event_id"] != legacy_received["event_id"]
        assert a.inspect()["selected"] != active_old
        select_previous(a, "B", active_old)
        text_row(a, old_text)
        a.wait(lambda v: any(d["context"] == active_old and d["saved"] and d["text"] == draft for d in v["drafts"]), 30)
        remaining = {item["label"]: item for item in a.inspect()["contacts"]}
        assert len(remaining) == len(names)
        for label in names[1:]:
            assert remaining[label]["relationship"] == before[label]["relationship"]
            assert [v["context"] for v in remaining[label]["contexts"]] == [v["context"] for v in before[label]["contexts"]]
            retained = other_cards[label]
            assert a.select(label)["selected"] == retained["context"]
            previous = text_row(a, retained["original"]["text"])
            assert previous["event_id"] == retained["original"]["event_id"] and previous["request_id"] == retained["original"]["request_id"]
            a.wait(lambda view: any(slot["context"] == retained["context"] and slot["saved"] and slot["text"] == retained["draft"]
                                    for slot in view["drafts"]), 30)
        if other_cards:
            observed["other_cards_retained"] = other_cards
        if not args.pair_diagnostic:
            a.select("C")
            remote["C"].select("A")
            a.click("send")
            continuing = text_row(remote["C"], other_cards["C"]["draft"])
            retained_send = sent_original(a, {**continuing, "context": other_cards["C"]["context"]})
            assert retained_send["event_id"] == continuing["event_id"]
            observed["other_card_continued"] = continuing
        observed.update(before=before, after=remaining, scoped_a=active_a, scoped_b=active_b,
                        exact_fingerprints=[pins_a, pins_b], old_send=legacy_send,
                        old_received=legacy_received, new_send=scoped_send, new_received=scoped_received,
                        retained_draft=draft)
        if args.legacy_continuity:
            observed["offline_delivered"] = finish_legacy_offline(b, "A", previous_b, observed["offline_before_seal"])
            verify_legacy_rooms(a, b, observed["legacy_rooms"])
        if args.device:
            if args.recovery_checkpoint:
                passphrase = secrets.token_urlsafe(24)
                first = recovery_checkpoint(a, passphrase, "до-повтора")
                repeated = recovery_checkpoint(a, passphrase, "без-изменения", first)
                assert first["scopes"] == repeated["scopes"] and first["sha256"] != repeated["sha256"]
            def reopen_reader(window):
                close(window)
                return start("B-device-confirmed-reopen", window)
            interrupt = None
            if args.advance_expiry:
                concurrent = None
                if args.advance_expiry == "staged":
                    concurrent = start("C-unaffected")
                    DESKTOP.pair(a, concurrent, "Отдельный прежний контакт", right_label="A")
                options = {
                    "staged": ("before-activation", "before-activation", "staged", "staged"),
                    "reply": ("after-activation-reply", "before-activation", "waiting-routes", "staged"),
                    "locators": ("before-locators", "before-locators", "waiting-routes", "waiting-routes"),
                    "lapsed": ("before-locators", "before-locators", "waiting-routes", "waiting-routes"),
                }
                a_hold, b_hold, a_status, b_status = options[args.advance_expiry]
                control("A", scoped_advance_hold=a_hold)
                control("B", scoped_advance_hold=b_hold)

                def interrupt(a_window, b_window, expiry):
                    states = []
                    for window, state in ((a_window, a_status), (b_window, b_status)):
                        view = window.wait(lambda view: (stage := view.get("scoped_advance"))
                                           and stage["status"] == state, 75)
                        stage = view["scoped_advance"]
                        assert not stage["can_start"]
                        states.append({"status": state, "context": stage["context"]})
                    unaffected = None
                    if concurrent is not None:
                        legacy_context = a_window.select("Отдельный прежний контакт")["selected"]
                        concurrent.select("A")
                        body = "Отдельная личная переписка работает во время смены устройства"
                        _, queued = a_window.send(body, settle_draft=True)
                        sent = sent_original(a_window, queued)
                        unaffected = text_row(concurrent, body)
                        assert queued["context"] == legacy_context
                        assert (sent["event_id"], sent["request_id"]) == (unaffected["event_id"], unaffected["request_id"])
                        close(concurrent)
                    close(b_window)
                    close(a_window)
                    controlled = expiry + (7 * 86400 if args.advance_expiry == "lapsed" else 1)
                    for role in controls:
                        control(role, clock=controlled)
                    a_reopen = start("A-device-after-expiry", a_window)
                    b_reopen = start("B-device-after-expiry", b_window)
                    a_reopen.select("B")
                    b_reopen.select("A")
                    return a_reopen, b_reopen, {"interruption": args.advance_expiry, "before": states,
                                                "approval_deadline": expiry, "controlled_owner_clock": controlled,
                                                "unaffected_legacy": unaffected}

            reply = "Защищённый черновик ответа, созданный до смены устройства"
            a, b, observed["advanced_device"] = advance_device(a, b, reopen_reader, new_text, reply, out, interrupt)
            assert observed["advanced_device"]["prior"]["event_id"] == scoped_received["event_id"]
            stage = observed["advanced_device"]
            def resumed_reply(view):
                return next((draft for draft in view["drafts"] if draft["context"] == stage["same_wire"]
                             and draft["text"] == reply and draft["saved"]
                             and draft["revision"] > stage["reply_draft_before"]["revision"]), None)
            stage["reply_draft_after"] = resumed_reply(b.wait(resumed_reply, 40))
            b.click("send")
            incoming = text_row(a, reply)
            exact = {**incoming, "context": stage["same_wire"]}
            original = sent_original(b, exact)
            assert (incoming["event_id"], incoming["request_id"]) == (original["event_id"], original["request_id"])
            stage["reverse"] = incoming
            if args.recovery_checkpoint:
                recovery_historical(a, repeated)
                advanced = recovery_checkpoint(a, passphrase, "новое-устройство", repeated)
                assert advanced["scopes"] == repeated["scopes"]
                title = "Локальная контекстная группа для проверки комплекта"
                a.click("scoped-group-new")
                a.text("group-title", title)
                a.click("group-create")
                a.wait(lambda view: any(group["title"] == title and group["scoped"] for group in view["groups"]["groups"]), 30)
                recovery_historical(a, advanced)
                room = recovery_checkpoint(a, passphrase, "добавлена-группа", advanced)
                assert len(room["scopes"]) == len(advanced["scopes"]) + 1
                close(a)
                a = start("A-checkpoint-reopen", a)
                after = recovery_checkpoint(a, passphrase, "повторное-открытие", room)
                assert after["scopes"] == room["scopes"]
                observed["checkpoint"] = {"first": first, "repeated": repeated, "advanced": advanced,
                                          "room": room, "reopen": after, "cached_historical": ["device", "room"]}
        if args.rooms:
            observed["scoped_group"] = scoped_room(a, b, "B")
            observed["scoped_channel"] = scoped_room(a, b, "B", channel=True)
            observed["scoped_rejoin"] = scoped_rejoin(a, b, observed["scoped_group"])
        if args.fresh and args.pair_diagnostic:
            close(b)
            close(a)
            remote.update({name: start(name) for name in ("C", "D", "E")})
        if args.fresh:
            cd = fresh_pair(remote["C"], remote["D"], "D отдельно", "C отдельно для D")
            ce = fresh_pair(remote["C"], remote["E"], "E отдельно", "C отдельно для E")
            assert cd["pins"][0]["own"] != ce["pins"][0]["own"]
            assert cd["current"][0]["relationship"] != ce["current"][0]["relationship"]
            observed["fresh"] = [cd, ce]
            if args.privacy:
                observed["disclosure"] = disclose_identity(remote["C"], remote["D"], remote["E"])
        if args.load:
            observed["load"] = scope_load(a, b, remote["C"], remote["D"],
                observed["scoped_group"]["room"]["id"], observed["scoped_channel"]["room"]["id"], out)
            metrics = observed["load"]
            assert metrics["p95_ms"] < 500 and metrics["max_ms"] <= 2000, metrics
        if args.privacy:
            observed["recovery"] = recovery_kit(remote["C"])
        for window in (b, a, *(remote[name] for name in ("C", "D", "E") if name in remote)):
            if not window.closed:
                close(window)
        observed["passed"] = True
    finally:
        cleanup_errors = []
        for window in reversed(actors):
            if not window.closed:
                try:
                    close(window)
                except Exception as error:
                    cleanup_errors.append({"actor": window.name, "error": str(error)})
        observed["cleanup_errors"] = cleanup_errors
        (out / "contextual-identity-result.json").write_text(json.dumps(observed, ensure_ascii=False, indent=2), encoding="utf-8")


if __name__ == "__main__":
    main()
