"""Disposable ordinary recovery wizard, using the checked GUI Job wrapper."""

import argparse
import hashlib
import json
from pathlib import Path
import secrets
import subprocess
import sys
import time

from importlib.util import module_from_spec, spec_from_file_location


def load(name):
    spec = spec_from_file_location(name, Path(__file__).with_name(f"test-peer-chat-{name}.py"))
    module = module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


CONTEXT = load("contextual-identity")
FILES = load("attachments")
DESKTOP = CONTEXT.DESKTOP


def seed(exe, home):
    """Use the ordinary bootstrap pipe privately to retain disposable words."""
    home.mkdir(parents=True)
    claim = secrets.token_hex(32)
    process = subprocess.Popen(
        [str(exe.with_name("kilogram-bootstrap.exe")), "create-peer-account",
         "--workspace-dir", str(home / f"account-{claim}"), "--claim", claim],
        stdin=subprocess.DEVNULL, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL,
        creationflags=subprocess.CREATE_NO_WINDOW,
    )
    try:
        raw, _ = process.communicate(timeout=90)
        if process.returncode or len(raw) > 96 * 1024:
            raise RuntimeError("Disposable bootstrap failed")
        try:
            output = json.loads(raw)
            public = output["public"]
            words = output["recovery_phrase"]
        except Exception:
            raise RuntimeError("Invalid disposable bootstrap output") from None
    finally:
        if process.poll() is None:
            process.kill()
            process.wait(5)
        raw = None
    if len(words.split()) != 24 or public["claim"] != claim:
        raise RuntimeError("Disposable recovery material mismatch")
    # This fixture records the same acknowledgement as the creation screen,
    # allowing the driver to exercise re-entry without exporting from the UI.
    header = dict(version=2, profile_mode="peer-account-v3", local_id=claim,
                  workspace=public["workspace_dir"], public=public, acknowledged=True,
                  migration=None, network_digest=None)
    with (home / "setup.json").open("x", encoding="utf-8") as file:
        json.dump(header, file)
    return words


def reveal_recovery_control(window, tag):
    def eligible():
        control = window.widget(tag)
        return control and control["enabled"] and control["eligible_center"]

    window.inspect()
    if eligible():
        return
    for points in (-196, 196, -196):
        for _ in range(10):
            viewport = next((name for name in ("scope-recovery-viewport", "account-restore-viewport")
                             if (widget := window.widget(name)) and widget["eligible_center"]), None)
            if viewport is None:
                window.ready_widget(tag)
                return
            anchor = window.widget(viewport)
            number = window.command("scroll-recovery-form", widget=viewport, id=anchor["id"], points=points)
            _, window.frame = window.until(lambda event: event["kind"] == "frame" and event["seq"] == number)
            if eligible():
                return
    window.ready_widget(tag)


def recovery_click(window, tag):
    reveal_recovery_control(window, tag)
    return window.click(tag)


def displayed_recovery_action(window, tag):
    reveal_recovery_control(window, tag)
    widget = window.ready_widget(tag)
    return dict(actor=window.name, tag=tag, widget_id=widget["id"])


def click_displayed_recovery_action(window, action):
    # The recovery form contains protected inputs. Read back the registered
    # action and send the ordinary widget gesture with its displayed ID.
    seq = window.command("click", widget=action["tag"], id=action["widget_id"])
    tick, window.frame = window.until(lambda event: event["kind"] == "frame" and event["seq"] == seq)
    return dict(action, seq=seq, tick=tick)


def recovery_text(window, tag, text):
    reveal_recovery_control(window, tag)
    window.click(tag)
    widget = window.widget(tag)
    assert widget and widget["enabled"]
    sequence = window.command("text", widget=tag, id=widget["id"], text=text, replace=True)
    _, window.frame = window.until(lambda event: event["kind"] == "frame" and event["seq"] == sequence)
    return window.frame["view"]


def export(window, package, witness, password, words=None):
    recovery_click(window, "scope-recovery-open")
    if words is not None:
        recovery_text(window, "account-prepare-words", "incorrect synthetic transcription")
        recovery_click(window, "account-prepare-check")
        window.ready_widget("account-prepare-mismatch")
        recovery_text(window, "account-prepare-words", words)
        recovery_click(window, "account-prepare-check")
        window.ready_widget("account-prepare-match")
    recovery_text(window, "scope-recovery-package", str(package))
    recovery_text(window, "scope-recovery-witness", str(witness))
    recovery_text(window, "scope-recovery-passphrase", password)
    recovery_click(window, "scope-recovery-save")
    saved = window.wait(lambda state: (job := state["scoped_recovery"]) and job["state"] == "saved", 90)
    recovery_text(window, "scope-recovery-passphrase", password)
    recovery_click(window, "scope-recovery-verify")
    verified = window.wait(lambda state: (job := state["scoped_recovery"]) and job["state"] == "verified", 90)
    assert saved["scoped_recovery"]["revision"] == verified["scoped_recovery"]["revision"]
    if words is not None:
        window.ready_widget("scope-recovery-status")
        recovery_text(window, "scope-recovery-witness", str(witness.with_suffix(".missing")))
        assert not window.widget("scope-recovery-status")
        recovery_text(window, "scope-recovery-witness", str(witness))
        assert not window.widget("scope-recovery-status")
    recovery_click(window, "scope-recovery-close")
    return verified["scoped_recovery"]


def discovery_env(ready, index):
    bootstrap = ready["bootstrap"]
    destinations = ready["destinations"]
    assert len(bootstrap) == 2 and len(set(destinations)) == 8
    bind = destinations[2 + index]
    assert bind not in bootstrap and all(address.startswith("127.0.0.1:") for address in destinations)
    return {"KILOGRAM_RECOVERY_TEST_DHT": json.dumps({
        "bind": bind, "bootstrap": bootstrap, "destinations": destinations,
    })}


def preparation(view, card):
    settings = view.get("recovery_discovery") or {}
    return next((entry for entry in settings.get("preparations", []) if entry["card"] == card), None)


def prepare_pair(owners):
    for window, card in owners:
        recovery_click(window, "scope-recovery-open")
        recovery_click(window, f"recovery-prepare-allow-{card}")
    for window, card in owners:
        window.wait(lambda view: (entry := preparation(view, card)) and entry["selected"], 60)
    for window, card in owners:
        recovery_click(window, f"recovery-prepare-approve-{card}")
    for window, card in owners:
        window.wait(lambda view: (entry := preparation(view, card)) and entry["ready"], 60)
        assert not window.inspect()["recovery_discovery"]["enabled"]
        recovery_click(window, "scope-recovery-close")


def saved_draft(window, context, text):
    def matching(view):
        return next((row for row in view["drafts"] if row["context"] == context
                     and row["text"] == text and row["saved"]), None)

    return matching(window.wait(matching, 40))


def discovery_contact(view, card):
    settings = view.get("recovery_discovery") or {}
    return next((entry for entry in settings.get("contacts", []) if entry["card"] == card), None)


def choose_discovery(window, card):
    recovery_click(window, "scope-recovery-open")
    found = window.wait(lambda view: discovery_contact(view, card), 30)
    entry = discovery_contact(found, card)
    assert not entry["allowed"] and not found["recovery_discovery"]["enabled"]
    recovery_click(window, f"recovery-contact-permission-{entry['slot']}")
    window.wait(lambda view: (entry := discovery_contact(view, card)) and entry["allowed"], 30)
    recovery_click(window, "recovery-network-permission")
    window.wait(lambda view: view["recovery_discovery"]["enabled"], 30)
    return entry["slot"]


def begin_recovery(restored, retained, restored_card, retained_card):
    restored_slot = choose_discovery(restored, restored_card)
    retained_slot = choose_discovery(retained, retained_card)
    restored.click(f"recovery-propose-{restored_slot}")
    for window, slot, card in ((restored, restored_slot, restored_card),
                               (retained, retained_slot, retained_card)):
        window.wait(lambda view: (entry := discovery_contact(view, card)) and entry.get("propose_review"), 60)
        recovery_click(window, f"recovery-review-{slot}")
    return restored_slot, retained_slot


def send_saved_original(sender, text):
    before = sender.inspect()
    context = before["selected"]
    assert context and saved_draft(sender, context, text)["saved"]
    known = {row["request_id"] for source in ("history", "pending", "send_states") for row in before[source]}
    button = sender.ready_widget("send")
    captured = sender.frame["view"]
    assert captured["selected"] == context
    assert any(row["context"] == context and row["text"] == text and row["saved"] for row in captured["drafts"])
    seq = sender.command("click", widget="send", id=button["id"])
    _, sender.frame = sender.until(lambda event: event["kind"] == "frame" and event["seq"] == seq, 30)
    assert any(widget["tag"] == "send" and widget["clicked"] for widget in sender.frame["widgets"])
    original, = (row for row in sender.frame["view"]["send_states"]
                 if row["context"] == context and row["request_id"] not in known)
    return dict(context=context, request_id=original["request_id"], event_id=None, text=text)


def ordinary_original(sender, recipient, text, contextual, saved=False):
    watch = recipient.command("watch", text=text)
    recipient.until(lambda event: event.get("kind") == "watching" and event["seq"] == watch, 30)
    if saved:
        pending = send_saved_original(sender, text)
    else:
        _, pending = sender.send(text, settle_draft=True)
    deadline = time.perf_counter() + 40
    _, rendered = recipient.until(lambda event: event.get("kind") == "render" and event["seq"] == watch, 30)
    observed = contextual.text_row(recipient, text)
    exact = contextual.sent_original(sender, pending)
    assert (exact["request_id"], exact["event_id"]) == (observed["request_id"], observed["event_id"])
    assert rendered["witness"]["passed"] and rendered["witness"]["event_id"] == exact["event_id"]

    def remaining():
        value = deadline - time.perf_counter()
        if value <= 0:
            raise TimeoutError("Exact sender delivery receipt deadline")
        return value

    def state(view):
        assert view["selected"] == pending["context"]
        return next((row["state"] for row in view["send_states"]
                     if row["context"] == pending["context"] and row["request_id"] == exact["request_id"]), None)

    def can_read(view):
        phase = state(view)
        if phase == "Delivered":
            return True
        shown = sender.widget("send-inspect")
        return phase == "Materialized" and shown and shown["enabled"] and shown["eligible_center"]

    # The protected send slot can settle before the sender's ACK. Keep
    # querying the same original during the existing 40-second deadline;
    # rendering this panel alone does not read new Owner status.
    readbacks = []
    for _ in range(10):
        view = sender.wait(can_read, remaining())
        if state(view) == "Delivered":
            break
        shown = sender.widget("send-inspect")
        seq = sender.command("click", widget="send-inspect", id=shown["id"])
        tick, sender.frame = sender.until(lambda event: event["kind"] == "frame" and event["seq"] == seq, remaining())
        assert any(widget["tag"] == "send-inspect" and widget["clicked"] for widget in sender.frame["widgets"])
        readbacks.append(dict(seq=seq, tick=tick, request=exact["request_id"], event=exact["event_id"]))
        try:
            sender.wait(lambda view: state(view) == "Delivered", min(4, remaining()))
            break
        except TimeoutError:
            remaining()

    confirmed = sender.wait(lambda view: state(view) == "Delivered", remaining())
    presentation = next(row for row in confirmed["send_states"] if row["request_id"] == exact["request_id"])
    assert presentation["context"] == pending["context"] and presentation["state"] == "Delivered"
    return dict(original=exact, rendered=rendered, sender_presentation=presentation, status_readbacks=readbacks)


def open_archive_original(window, event, file=False):
    window.click("conversation-details")
    window.click("scope-archive-open")
    window.click("scope-archive-generation-0")
    key = f"scope-archive-{'save' if file else 'original'}-{event}"
    window.wait(lambda _: window.widget(key) or window.widget("scope-archive-next"), 30)
    for _ in range(8):
        if window.widget(key):
            break
        previous = window.widget("scope-archive-next")["id"]
        window.click("scope-archive-next")
        window.wait(lambda _: window.widget(key) or ((new := window.widget("scope-archive-next"))
                    and new["id"] != previous), 30)
    window.ready_widget(key)
    return key


def saved_reading_position(window, event):
    def qualify(enabled):
        seq = window.command("reading-observation", enabled=enabled)
        _, frame = window.until(lambda row: row.get("kind") == "frame" and row.get("seq") == seq)
        assert frame["view"]["native_focused"] is False
        assert frame["view"]["modeled_reading_observation"] is enabled

    def parked(view):
        selected = view["reading"]["selected"]
        anchor = selected and selected["anchor"]
        return anchor and bytes(anchor["Direct"]["event"]).hex() == event

    qualify(True)
    try:
        selected = window.wait(parked, 25)["reading"]["selected"]
        return dict(point=selected["anchor"], binding=selected["binding"],
                    revision=selected["anchor_revision"], event=event,
                    modeled_observation=True)
    finally:
        qualify(False)


def retained_archive(window, event, parked):
    open_archive_original(window, event)
    original = window.screenshot()
    previous = window.ready_widget("scope-archive-saved-position")["id"]
    window.click("scope-archive-saved-position")
    window.wait(lambda _: (button := window.widget("scope-archive-saved-position"))
                and button["id"] != previous, 30)
    window.ready_widget(f"scope-archive-original-{parked['event']}")
    position = window.screenshot()
    window.click("scope-archive-close")
    return original, position


def old_verified_attachment(sender, receiver, label):
    receiver.select(label)
    source = FILES.fixture(sender, "сохранённое до замены.bin")
    with source.open("xb") as stream:
        stream.write(bytes(range(256)) * 129 + b"kilogram retained archive fixture")
    row = FILES.receive(sender, receiver, FILES.sent_file(sender, source), [], download=False)
    event = row["event_id"]
    receiver.click("file-download:" + event)
    received = receiver.wait(lambda view: any(copy["event"] == event and copy["state"] == "verified"
                             and copy["verification_reported"] for copy in view["files"]), 100)
    sender.wait(lambda view: any(copy["event"] == event and copy["state"] == "peer-verified"
                                 for copy in view["files"]), 100)
    copy = next(copy for copy in received["files"] if copy["event"] == event and copy["state"] == "verified")
    return source, row, copy


def archive_attachment_exports(window, source, original, copy):
    key = open_archive_original(window, original["event_id"], file=True)
    name = "выгрузка из прежнего периода.bin"
    destination = FILES.fixture(window, name)
    assert not destination.exists()

    def pick():
        FILES.pick(window, name, True)
        window.click(key)

    pick()
    window.ready_widget("scope-archive-file-saved", 45)
    created = FILES.same_file(source, destination)
    created_capture = window.screenshot()
    window.click("scope-archive-file-close")
    window.ready_widget(key)
    previous = b"synthetic existing bytes keep until exact replacement consent"
    destination.write_bytes(previous)
    pick()
    window.ready_widget("scope-archive-file-replace", 45)
    assert destination.read_bytes() == previous
    conflict_capture = window.screenshot()
    window.click("scope-archive-file-replace")
    window.ready_widget("scope-archive-file-saved", 45)
    replaced = FILES.same_file(source, destination)
    window.click("scope-archive-file-close")
    window.ready_widget(key)
    window.click("scope-archive-close")
    return dict(original=original, copy=copy, created=created, replaced=replaced,
                captures=[created_capture, conflict_capture])


def confirm_exact_change(actors, contextual):
    displayed = []
    for window, slot, card, _ in actors:
        window.wait(lambda view: (entry := discovery_contact(view, card)) and entry["final_review"], 70)
        displayed.append(displayed_recovery_action(window, f"recovery-final-{slot}"))
    confirmed = [dict(click_displayed_recovery_action(window, action), card=card)
                 for (window, _, card, _), action in zip(actors, displayed, strict=True)]
    captures = []
    for window, _, card, label in actors:
        recovery_click(window, "scope-recovery-close")
        active = contextual.active_scope(window, label, card)
        assert len(active["contexts"]) == 2
        window.select(label)
        captures.append(window.screenshot())
    return confirmed, captures

def room_preparation(view, identifier):
    settings = view.get("recovery_discovery") or {}
    for row in settings.get("rooms", []):
        if row["room"] == identifier:
            return row["policy"]
    return None


def room_replacement(view, identifier, action=None, reader=None):
    settings = view.get("recovery_discovery") or {}
    return next((row for row in settings.get("replacements", []) if row["room"] == identifier
                 and (action is None or row["action"] == action)
                 and (reader is None or row["reader"] == reader)), None)


def allow_room_preparation(window, room):
    recovery_click(window, f"recovery-room-listen-{room}")
    window.wait(lambda view: any(row["room"] == room and row.get("listening")
                                 for row in view["recovery_discovery"]["rooms"]), 35)
    assert not window.inspect()["recovery_discovery"]["enabled"]


def build_recovery_room(author, holder, reader, channel, qualify_holder_permission=False):
    title = "Сохранённый канал" if channel else "Сохранённая группа"
    groups = load("groups")
    author.click("scoped-channel-new" if channel else "scoped-group-new")
    author.text("group-title", title)
    author.click("group-create")

    def created(view):
        return next((entry for entry in view["groups"]["groups"] if entry["title"] == title), None)

    room = created(author.wait(created, 30))
    assert room["scoped"] and room["is_creator"] and (room["channel_audience"] is not None) == channel
    identifier = room["id"]
    author_record, holder_record = CONTEXT.join_scoped_room(author, holder, "Хранитель", room)
    predecessor = None

    def settle_first_invitation():
        nonlocal predecessor
        # Active is displayed before the creator processes the signed Installed
        # receipt. This path is used only after an explicit refusal of the second
        # invitation, and the next invitation still has to pass the real gate.
        if author.widget("conversation-details-close"):
            author.click("conversation-details-close")
        groups.open_group(holder, identifier)
        _, original = groups.group_send(author, identifier, "Проверка доставки первому участнику · " + title)
        assert original["head"] == author_record["head"]
        delivery = groups.expect_group(holder, identifier, original)
        confirmed = author.wait(lambda view: (row := groups.row(view, identifier, original["text"]))
                                and row["id"] == original["id"] and len(row["delivery"]) == 1
                                and row["delivery"][0]["state"] == "Stored"
                                and row["delivery"][0]["wire"] is None, 60)
        predecessor = dict(original=original, observed=delivery,
                           sender=groups.row(confirmed, identifier, original["text"]))

    author_record, reader_record = CONTEXT.join_scoped_room(author, reader, "Вернувшийся читатель", author_record,
                                                            before_repeat=settle_first_invitation)
    holder_record = groups.wait_group(holder, identifier, count=3)
    assert holder_record["head"] == author_record["head"]
    holder_leaf = next(member["id"] for member in holder_record["members"] if member["local"])
    reader_leaf = next(member["id"] for member in reader_record["members"] if member["local"])
    holder_position = next(index for index, member in enumerate(author_record["members"], 1)
                           if member["id"] == holder_leaf)
    for window in (author, holder, reader):
        recovery_click(window, "scope-recovery-open")
    if channel:
        recovery_click(author, f"recovery-room-allow-gap-{identifier}")
    allow_room_preparation(reader, identifier)
    if not qualify_holder_permission:
        allow_room_preparation(holder, identifier)
    recovery_click(author, f"recovery-room-holder-list-{identifier}")
    recovery_click(author, f"recovery-room-holder-{identifier}-{holder_position}")
    if qualify_holder_permission:
        reader.wait(lambda view: (p := room_preparation(view, identifier)) and p["displayed"], 65)
        untouched = holder.inspect()
        assert not untouched["recovery_discovery"]["enabled"]
        assert room_preparation(untouched, identifier) is None
        allow_room_preparation(holder, identifier)
    for window in (holder, reader):
        window.wait(lambda view: (p := room_preparation(view, identifier)) and p["displayed"], 65)
        recovery_click(window, f"recovery-room-policy-{identifier}")
    for window in (author, holder, reader):
        state = window.wait(lambda view: (p := room_preparation(view, identifier)) and p["ready"], 120)
        assert room_preparation(state, identifier)["allow_cut"] == channel
        assert not state["recovery_discovery"]["enabled"]
        recovery_click(window, "scope-recovery-close")
        groups.open_group(window, identifier)
    _, original = groups.group_send(author, identifier, "Общий сохранённый оригинал · " + title)
    groups.expect_group(holder, identifier, original)
    groups.expect_group(reader, identifier, original)
    return dict(room=identifier, title=title, channel=channel, parent=author_record["head"],
                original=original, reader_leaf=reader_leaf, holder_leaf=holder_leaf, predecessor=predecessor)


def allow_room_recovery(window, identifier, restored=False):
    tag = "recovery-restored-room-permission" if restored else "recovery-room-permission"
    observe = room_replacement if restored else room_preparation
    state = window.wait(lambda view: observe(view, identifier), 45)
    if not observe(state, identifier)["allowed"]:
        recovery_click(window, f"{tag}-{identifier}")
        window.wait(lambda view: (p := observe(view, identifier)) and p["allowed"], 35)
    if not window.inspect()["recovery_discovery"]["enabled"]:
        recovery_click(window, "recovery-network-permission")
        window.wait(lambda view: view["recovery_discovery"]["enabled"], 35)


def choose_room_action(window, identifier, action, reader=None):
    state = window.wait(lambda view: room_replacement(view, identifier, action, reader), 95)
    selected = room_replacement(state, identifier, action, reader)
    tag = f"recovery-room-{action}-{identifier}"
    if reader is not None:
        tag += f"-{reader}"
    shown = displayed_recovery_action(window, tag)
    return dict(selected=selected, confirmation=click_displayed_recovery_action(window, shown))


def restored_same_room(author, holder, copied):
    identifier = copied["room"]
    groups = load("groups")
    allow_room_recovery(holder, identifier)
    allow_room_recovery(author, identifier, restored=True)
    stages = [choose_room_action(author, identifier, "find"),
              choose_room_action(holder, identifier, "holder"),
              choose_room_action(author, identifier, "confirm")]
    own = groups.wait_group(author, identifier, count=3)
    retained = groups.wait_group(holder, identifier, count=3)
    assert own["head"] == retained["head"] and own["head"] != copied["parent"]
    assert own["is_creator"] and not retained["is_creator"]
    assert any(member["id"] == copied["holder_leaf"] and member["local"] for member in retained["members"])
    return dict(current=own["head"], stages=stages)


def returning_room_reader(author, holder, reader, copied, resumed):
    identifier = copied["room"]
    groups = load("groups")
    allow_room_recovery(reader, identifier)
    if copied["channel"]:
        prompt = choose_room_action(reader, identifier, "request-cut")
        assert prompt["selected"]["saved_through"] == 1
        assert groups.group(reader.inspect(), identifier)["head"] == copied["parent"]
        holder_state = holder.wait(lambda view: room_replacement(view, identifier, "approve-cut"), 95)
        position = room_replacement(holder_state, identifier, "approve-cut")["reader"]
        assert position is not None
        holder_choice = choose_room_action(holder, identifier, "approve-cut", position)
        assert groups.group(reader.inspect(), identifier)["head"] == copied["parent"]
        publisher_choice = choose_room_action(author, identifier, "approve-cut", position)
        resumed["gap"] = [prompt, holder_choice, publisher_choice]
    reader.wait(lambda view: (entry := groups.group(view, identifier))
                and entry["head"] == resumed["current"], 100)
    assert any(member["id"] == copied["reader_leaf"] and member["local"]
               for member in groups.group(reader.inspect(), identifier)["members"])


def check_room_originals(actors, copied, resumed):
    author, holder, reader = actors
    identifier = copied["room"]
    groups = load("groups")
    for window in actors:
        groups.open_group(window, identifier)
    groups.expect_group(holder, identifier, copied["original"])
    groups.expect_group(reader, identifier, copied["original"])
    if copied["channel"]:
        assert not reader.widget("group-send") or not reader.widget("group-send")["enabled"]
        assert not holder.widget("group-send") or not holder.widget("group-send")["enabled"]
        assert groups.row(reader.inspect(), identifier, copied["missing"]["text"]) is None
    _, exact = groups.group_send(author, identifier, "Первый новый оригинал · " + copied["title"])
    observed = [groups.expect_group(window, identifier, exact) for window in (holder, reader)]
    assert all(row["id"] != copied["original"]["id"] for row in observed)
    resumed["ordinary"] = dict(exact=exact, observed=observed, capture=reader.screenshot())


def activate_permitted_contact(window, card):
    view = window.wait(lambda observed: discovery_contact(observed, card), 50)
    contact = discovery_contact(view, card)
    if not contact["allowed"]:
        recovery_click(window, f"recovery-contact-permission-{contact['slot']}")
        window.wait(lambda observed: (current := discovery_contact(observed, card)) and current["allowed"], 35)
    return contact["slot"]


def restore_room_carrier(author, participant, cards):
    a_card, b_card = cards
    actions = [(author, a_card, activate_permitted_contact(author, a_card)),
               (participant, b_card, activate_permitted_contact(participant, b_card))]
    recovery_click(author, f"recovery-propose-{actions[0][2]}")
    for window, card, slot in actions:
        window.wait(lambda view: (entry := discovery_contact(view, card)) and entry["propose_review"], 70)
        recovery_click(window, f"recovery-review-{slot}")
    for window, card, slot in actions:
        window.wait(lambda view: (entry := discovery_contact(view, card)) and entry["final_review"], 70)
        recovery_click(window, f"recovery-final-{slot}")


def bind_room_carrier(author, participant, identifier, retained_leaf, cards, retained_head, *, seats=3):
    groups = load("groups")
    author_state = groups.wait_group(author, identifier, count=seats)
    reader_state = groups.wait_group(participant, identifier, count=seats)
    assert author_state["head"] == reader_state["head"] == retained_head
    author_leaf = next(row["id"] for row in author_state["members"] if row["local"])
    assert any(row["id"] == retained_leaf and row["local"] for row in reader_state["members"])

    def ready_route(view, leaf):
        card = groups.group(view, identifier)
        return card and card["head"] == retained_head and any(
            row["id"] == leaf and row["route"] == "Ready" for row in card["members"])

    groups.open_group(author, identifier)
    groups.open_group(participant, identifier)
    if not ready_route(author.inspect(), retained_leaf):
        if not author.widget("conversation-details-close"):
            author.click("conversation-details")
        choices = f"scoped-room-bind-list:{retained_leaf}"
        if not author.widget(choices):
            author.click("group-member-list")
        action = f"scoped-room-bind:{retained_leaf}:{cards[0]}"
        if not author.widget(action):
            author.click(choices)
        author.click(action)
        def exact_pending(view):
            card = groups.group(view, identifier)
            return card and card["head"] == retained_head and (offer := card.get("scoped_binding")) and offer["relationship"] == cards[1]
        participant.wait(exact_pending, 80)
        if not participant.widget("scoped-room-confirm-binding") and not participant.widget("conversation-details-close"):
            participant.click("conversation-details")
        participant.click("scoped-room-confirm-binding")
    author.wait(lambda view: ready_route(view, retained_leaf), 75)
    participant.wait(lambda view: ready_route(view, author_leaf), 75)


def qualify_rooms(exe, out, open_window, result):
    groups = load("groups")
    words = seed(exe, out / "RoomA" / "profile")
    password = secrets.token_urlsafe(27)
    old = open_window("RoomA")
    old.wait(lambda v: v["lifecycle"] == "Ready", 150)
    holder_old, reader_old = open_window("Holder-old"), open_window("Reader-old")
    holder_old.create()
    reader_old.create()
    first = CONTEXT.fresh_pair(old, holder_old, "Хранитель", "Старый создатель")
    second = CONTEXT.fresh_pair(old, reader_old, "Вернувшийся читатель", "Старый издатель")
    first_cards = tuple(row["relationship"] for row in first["current"])
    second_cards = tuple(row["relationship"] for row in second["current"])
    prepare_pair(((old, first_cards[0]), (holder_old, first_cards[1])))
    prepare_pair(((old, second_cards[0]), (reader_old, second_cards[1])))
    copied = [build_recovery_room(old, holder_old, reader_old, channel) for channel in (False, True)]
    group_room, channel_room = copied
    # A shorter saved channel prefix is a real absence, because the reader
    # process has finished before the second publication is admitted.
    reader_old.close()
    groups.open_group(old, channel_room["room"])
    groups.open_group(holder_old, channel_room["room"])
    _, missing = groups.group_send(old, channel_room["room"], "Публикация после закрытия читателя")
    groups.expect_group(holder_old, channel_room["room"], missing)
    channel_room["missing"] = missing
    package, witness = out / "room-original.bundle", out / "room-independent.proof"
    before = export(old, package, witness, password)
    old.close()
    holder_old.close()
    assert all(window.process.poll() == 0 for window in (old, holder_old, reader_old))

    target = open_window("RoomRestored")
    target.wait(lambda v: v["lifecycle"] == "Welcome", 90)
    recovery_click(target, "account-restore-open")
    recovery_text(target, "account-restore-package", str(package))
    recovery_text(target, "account-restore-witness", str(witness))
    recovery_text(target, "account-restore-words", words)
    recovery_text(target, "account-restore-password", password)
    recovery_click(target, "account-restore-inspect")
    target.ready_widget("account-restore-replace", 75)
    recovered_catalogue = target.screenshot()
    for widget in ("old-closed", "known", "replace", "next"):
        recovery_click(target, f"account-restore-{widget}")
    recovery_text(target, "account-restore-words", words)
    recovery_text(target, "account-restore-password", password)
    recovery_click(target, "account-restore-confirm")
    target.ready_widget("account-restore-close", 180)
    target.close()
    assert target.closure["reports"][0]["owner_started"] is False

    author = open_window("Room-new-normal", target, dht_slot=0)
    holder = open_window("Holder-normal", holder_old, dht_slot=1)
    for window in (author, holder):
        window.wait(lambda view: view["lifecycle"] == "Ready", 120)
        recovery_click(window, "scope-recovery-open")
    replaced = [restored_same_room(author, holder, old_room) for old_room in copied]
    assert old.process.poll() == 0
    reader = open_window("Reader-return", reader_old, dht_slot=2)
    reader.wait(lambda view: view["lifecycle"] == "Ready", 120)
    recovery_click(reader, "scope-recovery-open")
    for old_room, new_room in zip(copied, replaced):
        returning_room_reader(author, holder, reader, old_room, new_room)
    restore_room_carrier(author, holder, first_cards)
    restore_room_carrier(author, reader, second_cards)
    for window in (author, holder, reader):
        recovery_click(window, "scope-recovery-close")
    CONTEXT.active_scope(author, "Хранитель", first_cards[0])
    CONTEXT.active_scope(author, "Вернувшийся читатель", second_cards[0])
    CONTEXT.active_scope(holder, "Старый создатель", first_cards[1])
    CONTEXT.active_scope(reader, "Старый издатель", second_cards[1])
    assert len(holder.inspect()["contacts"]) == len(reader.inspect()["contacts"]) == 1
    for old_room, new_room in zip(copied, replaced):
        identifier, head = old_room["room"], new_room["current"]
        bind_room_carrier(author, holder, identifier, old_room["holder_leaf"], first_cards, head)
        bind_room_carrier(author, reader, identifier, old_room["reader_leaf"], second_cards, head)
        check_room_originals((author, holder, reader), old_room, new_room)
    result.update(before=before, catalogue_capture=recovered_catalogue, old_rooms=copied, current_rooms=replaced)


def qualify_early_target(exe, out, open_window, result):
    words = seed(exe, out / "Initial" / "profile")
    password = secrets.token_urlsafe(27)
    original = open_window("Initial")
    before = original.wait(lambda view: view["lifecycle"] == "Ready", 120)
    package, witness = out / "original.bundle", out / "independent.proof"
    export(original, package, witness, password)
    original.close()

    blocked = out / "Blocked"
    blocked.mkdir()
    denied = blocked / "profile"
    chosen_parent = out / "Chosen"
    chosen_parent.mkdir()
    chosen = chosen_parent / "profile"
    subprocess.run(
        ["icacls.exe", str(blocked), "/deny", "*S-1-1-0:(AD)"],
        stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
        creationflags=subprocess.CREATE_NO_WINDOW, timeout=15, check=True,
    )
    try:
        (blocked / "unwritable-probe").mkdir()
    except PermissionError:
        pass
    else:
        raise AssertionError("Fixture parent must deny directory creation")

    wizard = open_window("Wizard")
    wizard.wait(lambda view: view["lifecycle"] == "Welcome", 90)
    recovery_click(wizard, "account-restore-open")
    recovery_text(wizard, "account-restore-target", str(denied))
    recovery_text(wizard, "account-restore-package", str(package))
    recovery_text(wizard, "account-restore-witness", str(witness))

    def inspect_plan():
        recovery_text(wizard, "account-restore-words", words)
        recovery_text(wizard, "account-restore-password", password)
        recovery_click(wizard, "account-restore-inspect")
        wizard.ready_widget("account-restore-replace", 75)

    def confirm():
        for action in ("old-closed", "known", "replace", "next"):
            recovery_click(wizard, f"account-restore-{action}")
        recovery_text(wizard, "account-restore-words", words)
        recovery_text(wizard, "account-restore-password", password)
        recovery_click(wizard, "account-restore-confirm")

    inspect_plan()
    confirm()
    wizard.ready_widget("account-restore-early-refusal", 90)
    refusal = {"seq": wizard.frame["seq"], "widget": wizard.widget("account-restore-early-refusal")["id"]}
    assert wizard.inspect()["owner"] is None and not denied.exists() and not chosen.exists()
    assert not wizard.widget("account-restore-close")
    recovery_text(wizard, "account-restore-target", str(chosen))
    inspect_plan()
    decision = wizard.screenshot()
    assert decision
    confirm()
    wizard.ready_widget("account-restore-close", 180)
    assert wizard.inspect()["owner"] is None and not denied.exists()
    status = wizard.screenshot()
    assert (chosen / "setup.json").is_file() and (chosen / ".account-recovery-complete").is_file()
    setup_bytes = (chosen / "setup.json").read_bytes()
    assert (chosen / "recovery-pending.json").read_bytes() == setup_bytes
    prepared = json.loads(setup_bytes)
    assert prepared["network_digest"] is None
    wizard.close()
    assert wizard.closure["reports"][0]["owner_started"] is False
    restored = open_window("Chosen-reopen")
    assert restored.home == chosen
    ready = restored.wait(lambda view: view["lifecycle"] == "Ready", 120)
    assert ready["account"] == before["account"] and ready["device"] != before["device"], "Reopened account or successor changed"
    ready_bytes = (chosen / "setup.json").read_bytes()
    opened = json.loads(ready_bytes)
    digest = opened["network_digest"]
    assert isinstance(digest, str) and len(digest) == 64 and all(n in "0123456789abcdef" for n in digest)
    # Ordinary startup pins its network configuration and preserves the
    # authenticated account, successor, profile binding and layout fields.
    assert dict(opened, network_digest=None) == prepared, "Unexpected ordinary header change"
    assert (chosen / "recovery-pending.json").read_bytes() == setup_bytes
    assert bytes(prepared["public"]["device_id"]).hex() == ready["device"]
    result.update(refusal=refusal, decision_capture=decision, success_capture=status,
                  prior_device=before["device"], new_device=ready["device"], account=ready["account"],
                  published_setup=hashlib.sha256(setup_bytes).hexdigest(),
                  ready_setup=hashlib.sha256(ready_bytes).hexdigest(),
                  network_digest_pinned=digest, denied_target_absent=True, early_target_only=True)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--exe", required=True, type=Path)
    parser.add_argument("--evidence", required=True, type=Path)
    parser.add_argument("--seconds", required=True, type=int)
    parser.add_argument("--background", action="store_true", required=True)
    parser.add_argument("--isolated-dht", type=Path, required=True)
    modes = parser.add_mutually_exclusive_group()
    modes.add_argument("--load", action="store_true")
    modes.add_argument("--rooms", action="store_true")
    modes.add_argument("--member-rooms", action="store_true")
    modes.add_argument("--legacy-rooms", action="store_true")
    modes.add_argument("--early-target", action="store_true")
    args = parser.parse_args()
    deadline = time.perf_counter() + args.seconds
    out = args.evidence.resolve()
    assert out.name == "gui-public-case"
    out.mkdir()
    ready_file = args.isolated_dht.resolve(strict=True)
    assert ready_file.is_file() and ready_file.name == "dht-ready.json"
    assert ready_file.stat().st_size <= 4096
    topology = json.loads(ready_file.read_text(encoding="utf-8"))
    assert set(topology) == {"bootstrap", "destinations"}
    windows = []
    dht_slots = {}

    def open_window(name, earlier=None, dht_slot=None):
        available = set(range(len(topology["destinations"]) - 2))
        available.difference_update(slot for actor, slot in dht_slots.items() if not actor.closed)
        if dht_slot is None:
            dht_slot = min(available)
        assert dht_slot in available, "one live process per exact DHT socket"
        environment = discovery_env(topology, dht_slot)
        actor = DESKTOP.Window(args.exe, out, name, deadline, extra_env=environment,
                               directory=earlier.directory if earlier else None, background=True)
        windows.append(actor)
        dht_slots[actor] = dht_slot
        return actor

    primary = None
    result = {}
    try:
        if args.load:
            load("account-recovery-load").run(sys.modules[__name__], args.exe, out, open_window, result)
        elif args.rooms:
            qualify_rooms(args.exe, out, open_window, result)
        elif args.member_rooms:
            load("account-recovery-member-rooms").run(sys.modules[__name__], args.exe, out, open_window, result)
        elif args.legacy_rooms:
            load("account-recovery-legacy-rooms").run(sys.modules[__name__], args.exe, out, open_window, result)
        elif args.early_target:
            qualify_early_target(args.exe, out, open_window, result)
        else:
            words = seed(args.exe, out / "Old" / "profile")
            password = secrets.token_urlsafe(27)
            old = open_window("Old")
            before = old.wait(lambda v: v["lifecycle"] == "Ready", 180)
            peer = open_window("Peer")
            peer.create()
            previous = CONTEXT.fresh_pair(old, peer, "Старый контакт", "Прежний контекст")
            own_card, peer_card = (entry["relationship"] for entry in previous["current"])
            prepare_pair(((old, own_card), (peer, peer_card)))
            old.select("Старый контакт")
            archive_source, archive_original, archive_copy = old_verified_attachment(old, peer, "Прежний контекст")
            peer.select("Прежний контекст")
            retained_context = peer.inspect()["selected"]
            parked = saved_reading_position(peer, previous["received"]["event_id"])
            draft = "Защищённый черновик у прежнего собеседника"
            peer.stage(draft)
            previous_draft = saved_draft(peer, retained_context, draft)
            peer_proc = peer.process.pid
            original_dir = old.directory / "profile"
            package, witness = out / "original.bundle", out / "independent.proof"
            saved = export(old, package, witness, password, words)
            assert len(saved["scopes"]) == 1
            pinned_files = [package, witness, original_dir / "setup.json"]
            old.close()
            peer.close()
            assert old.process.poll() == peer.process.poll() == 0
            pinned = {path.name: hashlib.sha256(path.read_bytes()).hexdigest() for path in pinned_files}
            new = open_window("New")
            new.wait(lambda v: v["lifecycle"] == "Welcome", 90)
            recovery_click(new, "account-restore-open")
            recovery_click(new, "account-restore-cancel")
            assert not new.home.exists()
            recovery_click(new, "account-restore-open")
            recovery_text(new, "account-restore-package", str(package))
            recovery_text(new, "account-restore-witness", str(witness))
            recovery_text(new, "account-restore-password", password)
            recovery_click(new, "account-restore-inspect")
            new.ready_widget("account-restore-inspect", 75)
            assert not new.home.exists() and not new.widget("account-restore-confirm")
            recovery_text(new, "account-restore-words", words)
            recovery_text(new, "account-restore-password", password)
            recovery_click(new, "account-restore-inspect")
            new.ready_widget("account-restore-replace", 75)
            decision_capture = new.screenshot()

            def confirm():
                recovery_click(new, "account-restore-old-closed")
                recovery_click(new, "account-restore-known")
                recovery_click(new, "account-restore-replace")
                recovery_click(new, "account-restore-next")
                recovery_text(new, "account-restore-words", words)
                recovery_text(new, "account-restore-password", password)
                recovery_click(new, "account-restore-confirm")

            retained = witness.read_bytes()
            try:
                witness.write_bytes(b"corrupt synthetic confirmation")
                confirm()
                new.ready_widget("account-restore-status", 90)
                assert not new.home.exists() and not new.widget("account-restore-close")
            finally:
                witness.write_bytes(retained)
            recovery_text(new, "account-restore-words", words)
            recovery_text(new, "account-restore-password", password)
            recovery_click(new, "account-restore-inspect")
            new.ready_widget("account-restore-replace", 75)
            confirm()
            new.ready_widget("account-restore-close", 180)
            assert new.inspect()["owner"] is None
            capture = new.screenshot()
            new.close()
            assert new.closure["reports"][0]["owner_started"] is False
            recovered = open_window("New-normal", new, dht_slot=0)
            retained = open_window("Peer-normal", peer, dht_slot=1)
            ready = recovered.wait(lambda v: v["lifecycle"] == "Ready", 120)
            retained.wait(lambda v: v["lifecycle"] == "Ready", 120)
            retained.select("Прежний контекст")
            assert retained.inspect()["selected"] == retained_context
            reopened_draft = saved_draft(retained, retained_context, draft)
            assert reopened_draft["revision"] == previous_draft["revision"]
            book = retained.wait(lambda view: (slot := view["reading"]["selected"])
                                 and slot["anchor"] == parked["point"], 30)["reading"]["selected"]
            assert (book["binding"], book["anchor_revision"]) == (parked["binding"], parked["revision"])
            assert ready["account"] == before["account"] and ready["device"] != before["device"]
            assert retained.process.pid != peer_proc and old.process.poll() == 0
            recovered.wait(lambda v: discovery_contact(v, own_card), 40)
            assert not recovered.inspect()["recovery_discovery"]["enabled"]
            recovered.ready_widget("account-recovery-update-kit")
            prepared_capture = recovered.screenshot()
            restored_slot, retained_slot = begin_recovery(recovered, retained, own_card, peer_card)
            change_controls, change_captures = confirm_exact_change(
                ((recovered, restored_slot, own_card, "Старый контакт"),
                 (retained, retained_slot, peer_card, "Прежний контекст")), CONTEXT)
            assert recovered.inspect()["history"] == []
            assert retained.inspect()["selected"] == retained_context
            updated_draft = saved_draft(retained, retained_context, draft)
            assert updated_draft["revision"] > reopened_draft["revision"]
            fresh = retained.wait(lambda view: (slot := view["reading"]["selected"])
                                  and slot["binding"] != parked["binding"], 30)["reading"]["selected"]
            assert fresh["anchor"] is None
            old_history, old_position = retained_archive(retained, previous["received"]["event_id"], parked)
            old_file = archive_attachment_exports(retained, archive_source, archive_original, archive_copy)
            assert retained.inspect()["selected"] == retained_context
            assert saved_draft(retained, retained_context, draft)["revision"] == updated_draft["revision"]
            new_send = ordinary_original(recovered, retained, "Новый оригинал после смены устройства", CONTEXT)
            result["sent"] = new_send
            reverse = ordinary_original(retained, recovered, draft, CONTEXT, saved=True)
            result["received"] = reverse
            for window in (recovered, retained):
                recovery_click(window, "scope-recovery-open")
                assert window.inspect()["recovery_discovery"]["enabled"]
                recovery_click(window, "recovery-network-permission")
                window.wait(lambda v: not v["recovery_discovery"]["enabled"], 30)
                recovery_click(window, "scope-recovery-close")
            prepare_pair(((recovered, own_card), (retained, peer_card)))
            latest = export(recovered, out / "updated.bundle", out / "updated.proof", password)
            assert latest["revision"] > saved["revision"] and latest["scopes"] == saved["scopes"]
            recovered.stage("Защищённый черновик после восстановления")
            recovered.close()
            reopened = open_window("New-after-send", recovered, dht_slot=2)
            reopened.wait(lambda v: v["lifecycle"] == "Ready", 120)
            assert not reopened.widget("account-recovery-update-kit")
            reopened.select("Старый контакт")
            reopened.wait(lambda view: any(draft["text"] == "Защищённый черновик после восстановления"
                          and draft["saved"] for draft in view["drafts"]), 30)
            expected = {new_send["original"]["event_id"], reverse["original"]["event_id"]}
            reopened.wait(lambda v: expected.issubset({row["event_id"] for row in v["history"]}), 40)
            assert pinned == {path.name: hashlib.sha256(path.read_bytes()).hexdigest() for path in pinned_files}
            narrow = open_window("Narrow")
            narrow.wait(lambda v: v["lifecycle"] == "Welcome", 90)
            narrow.command("narrow-workspace")
            narrow.inspect()
            narrow_capture = narrow.screenshot()
            assert narrow_capture["size"][0] < decision_capture["size"][0]
            narrow.click("account-restore-open")
            narrow.click("account-restore-cancel")
            assert not narrow.home.exists()
            narrow.close()
            result.update(account=ready["account"], prior_device=before["device"], new_device=ready["device"],
                          cards=[own_card, peer_card], previous=previous["received"], sent=new_send, received=reverse,
                          changed_confirmation_refused_before_reservation=True,
                          retained_pre_replacement_draft=[previous_draft, reopened_draft, updated_draft],
                          previous_kit=saved, current_kit=latest, archived_file=old_file, change_controls=change_controls,
                          archived_reading=dict(old=parked, active_binding=fresh["binding"]),
                          captures=[decision_capture, capture, prepared_capture, *change_captures,
                                    old_history, old_position, *old_file["captures"], narrow_capture],
                          source_bytes=pinned)
    except Exception as error:
        primary = f"{type(error).__name__}: {error}"
    finally:
        cleanup = []
        for window in reversed(windows):
            try:
                window.close()
            except Exception as error:
                cleanup.append(dict(actor=window.name, error=f"{type(error).__name__}: {error}"))
        result.update(passed=not primary and not cleanup, error=primary, cleanup_errors=cleanup,
                      closures={window.name: window.closure for window in windows})
        (out / "account-recovery-result.json").write_text(json.dumps(result, ensure_ascii=False, indent=2), encoding="utf-8")
    if primary or cleanup:
        raise SystemExit("Disposable account recovery did not complete. See account-recovery-result.json.")


if __name__ == "__main__":
    main()
