"""Existing scoped load contract with real local recovery on the sending Owner."""

import secrets
import time


def make_room(driver, a, b, channel):
    title = "Публикации нагрузки восстановления" if channel else "Переписка нагрузки восстановления"
    a.click("scoped-channel-new" if channel else "scoped-group-new")
    a.text("group-title", title)
    a.click("group-create")
    view = a.wait(lambda v: any(item["title"] == title for item in v["groups"]["groups"]), 35)
    room = next(item for item in view["groups"]["groups"] if item["title"] == title)
    current, _ = driver.CONTEXT.join_scoped_room(a, b, "B", room)
    assert current["id"] == room["id"]
    return current["id"]


def latest_recipient(driver, sender, recipient):
    reading = recipient.wait(lambda v: v["selected"] and v["reading"]["selected"] and not v["reading"]["pending"], 35)["reading"]["selected"]
    if reading["exact_count"]:
        recipient.click("reading-mark")
    recipient.wait(lambda v: v["reading"]["selected"]["exact_count"] == 0 and not v["reading"]["pending"], 35)
    if recipient.widget("history-return-latest"):
        recipient.click("history-return-latest")
    body = "Открываю конец переписки перед проверкой комплекта"
    sender.send(body, settle_draft=True)
    tail = driver.CONTEXT.text_row(recipient, body)
    recipient.wait(lambda v: (held := v["reading"]["selected"]) and held["exact_count"] == 1
                   and bytes(held["exact"][0][1]).hex() == tail["event_id"], 40)
    recipient.click("reading-open")
    shown = driver.load("unread-navigation").shown
    recipient.wait(lambda v: shown(v, tail["event_id"]) and not v["reading"]["pending"], 35)
    recipient.click("reading-mark")
    recipient.wait(lambda v: shown(v, tail["event_id"]) and v["reading"]["selected"]["exact_count"] == 0
                   and not v["reading"]["pending"], 35)
    return tail


def run(driver, exe, out, start, result):
    _disposable_words = driver.seed(exe, out / "A" / "profile")
    a = start("A-first", dht_slot=0)
    b = start("B-first", dht_slot=1)
    c, d = (start(name) for name in ("C-first", "D-first"))
    a.wait(lambda v: v["lifecycle"] == "Ready", 120)
    for window in (b, c, d):
        window.create()
    ab = driver.CONTEXT.fresh_pair(a, b, "B", "A")
    driver.CONTEXT.fresh_pair(c, d, "D отдельно", "C отдельно для D")
    card_a, card_b = (entry["relationship"] for entry in ab["current"])
    driver.prepare_pair(((a, card_a), (b, card_b)))
    group = make_room(driver, a, b, False)
    channel = make_room(driver, a, b, True)
    a.select("B")
    b.select("A")
    package = out / "load-recovery.bundle"
    witness = out / "load-recovery.proof"
    password = secrets.token_urlsafe(27)
    initial = driver.export(a, package, witness, password)
    driver.choose_discovery(a, card_a)
    driver.choose_discovery(b, card_b)
    for window in (a, b):
        window.click("scope-recovery-close")
    # Keep the actual form at the file check so after-send has no setup
    # scrolling delay added to the existing measurement interval.
    a.click("scope-recovery-open")
    driver.reveal_recovery_control(a, "scope-recovery-passphrase")
    a.click("scope-recovery-close")
    expected_owner = a.inspect()["owner"]
    expected_pid = a.process.pid
    groups = driver.load("groups")
    # Membership can be visible before the live carrier supports both room
    # features. Establish the exact ordinary carrier before starting either
    # download. The measured pointer and receiver clock stay unchanged.
    route_preflight = []
    for room in (group, channel):
        def current_route(view, *, publisher=False):
            record = groups.group(view, room)
            if not record or record["phase"] != "Active" or (publisher and not record["files_ready"]):
                return False
            remote = [leaf for leaf in record["members"] if not leaf["local"]]
            return len(remote) == 1 and remote[0]["route"] == "Ready"

        publisher = a.wait(lambda view: current_route(view, publisher=True), 45)
        reader = b.wait(current_route, 45)
        assert publisher["owner"] == expected_owner and a.process.pid == expected_pid
        sender = groups.group(publisher, room)
        assert sender["head"] == groups.group(reader, room)["head"]
        route_preflight.append(dict(room=room, head=sender["head"], sender=publisher["owner"], receiver=reader["owner"]))
    result["route_preflight"] = route_preflight
    files = driver.load("group-files")
    checks = {}
    rendered_overlap = []

    def before(sample):
        if sample == 0:
            result["measured_tail"] = latest_recipient(driver, a, b)

    def after_send(sample, send_tick, frame, copies):
        if sample not in {0, 17, 34, 49}:
            return
        assert frame["view"]["owner"] == expected_owner and a.process.pid == expected_pid
        assert any(widget["tag"] == "send" and widget["clicked"] for widget in frame["widgets"])
        request = next(row for row in frame["view"]["send_states"] if row["context"] == frame["view"]["selected"])
        first = [files.local_parts(b, copy) for copy in copies]
        a.click("scope-recovery-open")
        a.text("scope-recovery-passphrase", password)
        previous = a.inspect().get("scope_recovery_action")
        widget = a.ready_widget("scope-recovery-verify")
        start_tick = time.perf_counter()
        seq = a.command("click", widget="scope-recovery-verify", id=widget["id"])
        _, accepted = a.until(lambda event: event.get("kind") == "frame" and event["seq"] == seq, 30)
        assert accepted["view"]["owner"] == expected_owner
        assert any(widget["tag"] == "scope-recovery-verify" and widget["clicked"] for widget in accepted["widgets"])
        state = accepted["view"].get("scope_recovery_action")
        assert state and (not previous or previous["request"] != state["request"])
        pending = time.perf_counter() if not state["complete"] else None
        def exact_complete(view):
            action = view.get("scope_recovery_action")
            return (action and action["request"] == state["request"] and action["complete"]
                    and (job := view["scoped_recovery"]) and job["state"] == "verified")
        verified = a.wait(exact_complete, 65)
        finished = time.perf_counter()
        assert verified["owner"] == expected_owner and verified["scoped_recovery"]["revision"] == initial["revision"]
        a.click("scope-recovery-close")
        last = [files.local_parts(b, copy) for copy in copies]
        checks[sample] = dict(start=start_tick, pending=pending, end=finished, send=send_tick, seq=seq,
                              request=request["request_id"], owner=expected_owner, pid=expected_pid,
                              recovery_action=state["request"], parts_before=first, parts_after=last,
                              revision=initial["revision"])

    def after_sample(row):
        sample = row["sample"]
        if sample in checks and checks[sample]["pending"] is not None and row["start"] < checks[sample]["pending"] < row["render"]:
            rendered_overlap.append(sample)

    proof = driver.CONTEXT.scope_load(a, b, c, d, group, channel, out, before_sample=before,
                                      after_send=after_send, after_sample=after_sample)
    result.update(load=proof, recovery_checks=checks, measured_overlap=rendered_overlap)
    assert proof["samples"] == 62 and proof["history_matches"] == 62 and len(proof["exports"]) == 2
    assert proof["p95_ms"] < 500 and proof["max_ms"] <= 2000
    assert len(checks) == 4 and rendered_overlap
    assert any(all(end > start for start, end in zip(row["parts_before"], row["parts_after"])) for row in checks.values())
    assert proof["other_conversation"]["event"]
