"""Local Direct v2 acceptance. Control only via stdin/stdout of the stable binary."""
import argparse
import base64
import hashlib
import json
import os
from pathlib import Path
import queue
import subprocess
import tempfile
import threading
import time

ROOT = Path(__file__).resolve().parents[1]
EXE = ROOT / "target/verification/kilogram-direct-v2.exe"
TIMEOUT = 28


def request(n):
    return base64.urlsafe_b64encode(n.to_bytes(16, "big")).decode().rstrip("=")


def require(condition, message):
    if not condition:
        raise AssertionError(message)


class Client:
    def __init__(self, path, create, running, *, inbox=None):
        self.path = path
        self.queue = queue.Queue() if inbox is None else inbox
        self.view = 0
        self.pending = []
        self.received = []
        self.process = subprocess.Popen(
            [EXE, "create" if create else "open", path],
            stdin=subprocess.PIPE, stdout=subprocess.PIPE,
            creationflags=subprocess.CREATE_NO_WINDOW,
        )
        running.append(self)
        self.thread = threading.Thread(target=self.reader, daemon=True)
        self.thread.start()
        self.ready = self.wait("opened")
        print("started", path.name, self.process.pid, self.ready["port"], flush=True)

    def reader(self):
        try:
            for line in self.process.stdout:
                self.queue.put(json.loads(line))
        finally:
            self.queue.put(None)

    def send(self, op, **args):
        if op in ("draft","history","read","leave_view","send"):
            args.setdefault("view", self.view)
        data = json.dumps(dict(op=op, **args), ensure_ascii=False).encode("utf-8")
        self.process.stdin.write(data + b"\n")
        self.process.stdin.flush()

    def wait(self, name, *, timeout=None, **expected):
        deadline = time.monotonic() + (TIMEOUT if timeout is None else timeout)
        while True:
            for pos, event in enumerate(self.pending):
                if event["event"] == name and all(event.get(k) == v for k, v in expected.items()):
                    return self.pending.pop(pos)
            try:
                event = self.queue.get(timeout=max(0, deadline - time.monotonic()))
            except queue.Empty as err:
                raise TimeoutError((self.path.name, name, [e["event"] for e in self.pending])) from err
            require(event is not None, f"{self.path.name} closed before {name}")
            if event["event"] == "error" and name != "error":
                raise RuntimeError((self.path.name, name, event))
            if event["event"] == "incoming":
                self.received.append(event["item"]["event_id"])
            self.pending.append(event)

    def call(self, op, result="updated", **args):
        self.send(op, **args)
        return self.wait(result)

    def select(self, scope):
        event = self.call("select", "selected", scope=scope)
        self.view = event["view"]
        return event

    def post(self, scope, n, text):
        return self.call("send", "sent", scope=scope, request=request(n), text=text)

    def status(self, scope, n):
        return self.call("status", "sent", scope=scope, request=request(n))

    def history(self, scope, outgoing, **args):
        return self.call("history", "history", scope=scope, outgoing=outgoing, limit=16, **args)

    def close(self, crash=False, finish=False):
        if crash:
            self.process.kill()
        else:
            self.call("finish" if finish else "stop", "stopped")
            # wait("stopped") retains preceding events in wire order.
            progress = sum(e["event"] == "closing_connections" for e in self.pending)
            require(progress == int(finish), "unexpected close progress before stopped")
        code = self.process.wait(timeout=10)
        require((code != 0) == crash, "unexpected process exit")
        self.thread.join(timeout=2)
        require(not self.thread.is_alive(), "reader did not reach EOF")
        self.process.stdin.close()
        self.process.stdout.close()
        print("crashed" if crash else "closed", self.path.name, code, flush=True)


def answer(client, scope, expected, reply, *, timeout=None):
    """Persist and answer immediately. Older outgoing ACKs may still be missing."""
    item = client.wait("incoming", scope=scope, timeout=timeout)["item"]
    require((item["number"], item["request"], item["text"]) == expected, "wrong incoming")
    client.call("flush", scope=scope)
    client.wait("persisted", scope=scope, through=item["number"])
    number, key, text = reply
    result = client.call("send", "sent", scope=scope, request=key, text=text)
    require((result["scope"], result["number"], result["request"]) == (scope, number, key),
            "wrong reply")
    return result


def verify_receipts(client, scope, sent, *, timeout=None):
    """Check all pending notifications and exact durable results after the exchange."""
    outstanding = {row["number"] for row in sent if not row["delivered"]}
    deadline = time.monotonic() + (TIMEOUT if timeout is None else timeout)
    while outstanding:
        ack = client.wait("delivered", scope=scope, timeout=max(0, deadline - time.monotonic()))
        covered = {n for n in outstanding if ack["first"] <= n <= ack["last"]}
        require(covered, "unexpected delivery range")
        outstanding -= covered
    for row in sent:
        status = client.call("status", "sent", scope=scope, request=row["request"])
        require(row["scope"] == scope and status["delivered"] and
                all(status[k] == row[k] for k in ("scope", "request", "number", "event_id")),
                "unconfirmed or mismatched send")


def confirm_pair(a, b, checks=False, restart=None):
    if checks:
        bad = a.call("invite", "invitation")["ticket"]
        damaged = bad[:25] + ("A" if bad[25] != "A" else "B") + bad[26:]
        b.call("join", "error", ticket=damaged)
        a.call("cancel", "cancelled")
        b.call("join", "joining", ticket=bad)
        b.wait("join_failed")
    ticket = a.call("invite", "invitation")["ticket"]
    b.call("join", "joining", ticket=ticket)
    left = a.wait("compare", peer=b.ready["device"])
    right = b.wait("compare", peer=a.ready["device"])
    require(left["code"] == right["code"], "comparison mismatch")
    if checks:
        a.call("confirm", "error", code="wrong")
    scope = a.call("confirm", "confirmed", code=left["code"])["scope"]
    if checks:
        require(not a.call("list", "chats")["chats"], "single consent exposed a chat")
        require(a.call("waiting","waiting")["pending"] == [[scope,b.ready["device"]]], "missing pending")
        a.call("select", "error", scope=scope)
        original = a.ready
        a.close()
        a = restart()
        require(a.ready == original, "A identity changed between consents")
        require(a.call("waiting","waiting")["pending"] == [[scope,b.ready["device"]]], "lost pending")
    require(scope == b.call("confirm", "confirmed", code=right["code"])["scope"], "scope mismatch")
    a.wait("paired", scope=scope)
    b.wait("paired", scope=scope)
    a.select(scope)
    b.select(scope)
    return a, scope, ticket


def transfer(a, b, scope, n, text, number):
    original = a.post(scope, n, text)
    require(original["number"] == number, "unexpected ordinal")
    incoming = b.wait("incoming", scope=scope)["item"]
    require(incoming["event_id"] == original["event_id"] and incoming["text"] == text, "wrong incoming")
    require(not a.status(scope, n)["delivered"], "premature receipt")
    b.call("flush", scope=scope)
    b.wait("persisted", scope=scope, through=number)
    a.wait("delivered", scope=scope, last=number)
    require(a.status(scope, n)["delivered"], "missing delivery proof")
    return incoming


def cancelled_review(a, b):
    ticket = a.call("invite", "invitation")["ticket"]
    b.call("join", "joining", ticket=ticket)
    offer = a.wait("compare")
    other = b.wait("compare")
    require(offer["code"] == other["code"], "wrong comparison")
    old = a.call("confirm", "confirmed", code=offer["code"])["scope"]
    b.call("cancel", "cancelled")
    b.call("confirm", "error", code=other["code"])
    a.call("forget_pending", "cancelled", scope=old)
    require(a.call("waiting", "waiting")["pending"] == [], "withdrawal failed")
    a, scope, _ = confirm_pair(a, b)
    require(scope != old, "reused pending scope")
    a.call("select", "error", scope=old)
    require([card["scope"] for card in a.call("list", "chats")["chats"]] == [scope],
            "late activation after cancellation")
    original = a.post(scope, 1, "read while buffered")
    b.wait("incoming", scope=scope)
    old_view = b.view
    b.call("leave_view")
    selected = b.select(scope)
    require(selected["buffered"][0]["event_id"] == original["event_id"], "lost preview")
    b.call("read", "error", view=old_view, scope=scope, number=1, event_id=original["event_id"])
    require(not a.status(scope, 1)["delivered"], "stale Read flushed the message")
    b.call("read", scope=scope, number=1, event_id=original["event_id"])
    b.wait("persisted", scope=scope, through=1)
    a.wait("delivered", scope=scope, last=1)
    require(b.call("list", "chats")["chats"][0]["unread"] == 0, "missing read")
    require(a.status(scope, 1)["delivered"], "missing ACK after explicit Read")
    a.close()
    b.close()


def desktop(a, b, start):
    """The desktop envelope, mixed timeline, volatile read, orderly close and resume."""
    serial = 0

    def ui(c, op, kind="updated", **data):
        nonlocal serial
        serial += 1
        msg = c.call("ui", "result", serial=serial, body=dict(op=op, **data))
        require(msg["serial"] == serial and msg["response"]["event"] == kind, (op, msg))
        return msg["response"]

    def page(c, start=0, limit=8, **params):
        return ui(c, "page", "page", scope=scope, view=c.view, start=start,
                  limit=limit, **params)["rows"]

    def card(c):
        return ui(c, "cards", "cards", more=False)["rows"][0]

    ticket = ui(a, "invite", "invitation")["ticket"]
    ui(b, "join", "joining", ticket=ticket)
    left, right = a.wait("compare"), b.wait("compare")
    require(left["code"] == right["code"], "code mismatch")
    scope = ui(a, "confirm", "confirmed", name="Bob", code=left["code"])["scope"]
    ui(b, "confirm", "confirmed", name="Alice", code=right["code"])
    for c in (a, b):
        c.wait("paired", scope=scope)
        c.select(scope)
    ui(a, "pin", scope=scope, pinned=True)
    for bad in ("  ", "x" * 49, "bad\nname"):
        ui(a, "save_contact", "error", scope=scope, name=bad)
    require(card(a)["name"] == "Bob", "invalid alias replaced contact")
    ui(a, "save_contact", scope=scope, name="  Ноутбук  ")
    ui(a, "park", scope=scope, view=a.view, draft="old", anchor=None)
    original = ui(a, "send", "sent", scope=scope, view=a.view, request=request(1), text="Автомобиль")
    item = b.wait("incoming")["item"]
    require(item["event_id"] == original["event_id"], "wrong original")
    received_at = a.wait("buffered", scope=scope, number=1)["observed"]
    require(received_at > 0 and page(a)[0]["times"] == [received_at, None], "buffered time")
    require(card(a)["peer_read"] == 0, "buffered means read")
    ui(b, "seen", scope=scope, view=b.view, number=1, event_id=item["event_id"])
    read_at = a.wait("peer_read", scope=scope, through=1)["observed"]
    require(read_at > 0 and card(a)["times"] == [received_at, read_at], "live read time")
    require(card(a)["peer_read"] == 1 and card(a)["debt"] == 1, "read settled the outbox")
    require(card(b)["unread"] == 0 and not a.status(scope, 1)["delivered"], "seen forced receipt")
    require(page(b, query="ВТо") == [0] and page(b)[0]["item"] == item, "missing RAM row")
    b.post(scope, 2, "reply")
    reply = a.wait("incoming", scope=scope)["item"]
    require(a.select(scope)["draft"] == "", "draft survived successful send")
    require(card(a)["divider"] == 1, "wrong unread position")
    ui(a, "park", "error", scope=scope, view=a.view, draft="bad",
       anchor=[0, reply["event_id"], 21.0])
    ui(a, "park", scope=scope, view=a.view, draft="next",
       anchor=[0, item["event_id"], 7.5])
    require(page(a, 1, 1)[0]["item"] == reply, "bad keyset page")
    require(not b.status(scope, 2)["delivered"], "premature proof")
    verify_receipts(a, scope, [original])
    a.close(finish=True)
    b.wait("delivered", last=1)
    require(b.status(scope, 2)["delivered"], "no final receipt")
    a = start("a")
    require(a.select(scope)["draft"] == "next", "draft lost")
    details = card(a)
    require(details["name"] == "Ноутбук" and details["pinned"] and details["anchor"] == [0,7.5],
            "lost alias, pin or bookmark")
    require(page(a)[0]["times"] == [received_at, read_at], "times lost after park and reopen")
    ui(a, "remove_contact", scope=scope)
    require(card(a)["name"] == "" and card(a)["draft"] == "next", "lost draft or saved alias")
    for c in (a, b):
        rows = page(c)
        require([r["item"] for r in rows] == [item, reply] and
                [r["pos"] for r in rows] == [0,1] and
                all(x["mine"] == x["done"] and x["time"] > 0 for x in rows), "bad merged history")
    require(card(b)["name"] == "Alice", "peer overwrote local alias")
    # Two unread originals. Search and an earlier view cannot authorize Seen.
    for n in (3, 4):
        a.post(scope, n, f"scroll {n}")
        b.wait("incoming", scope=scope)
    b.call("flush", scope=scope)
    a.wait("delivered", scope=scope, last=3)
    middle, last = (r["item"] for r in page(b, 2, 2))
    require(card(a)["peer_read"] == 1, "storage or reopening advanced peer read")
    require(card(b)["unread"] == 2, "measurement marked as read")
    stale = b.view
    b.select(scope)
    require(page(b, query="scroll") == [2, 3], "bad search")
    ui(b, "seen", "error", scope=scope, view=b.view, number=2, event_id=middle["event_id"])
    page(b)
    ui(b, "seen", "error", scope=scope, view=stale, number=2, event_id=middle["event_id"])
    ui(b, "seen", "error", scope=scope, view=b.view, number=2, event_id=last["event_id"])
    require(card(a)["peer_read"] == 1, "search or stale read notified sender")
    ui(b, "seen", scope=scope, view=b.view, number=2, event_id=middle["event_id"])
    middle_read = a.wait("peer_read", scope=scope, through=2)["observed"]
    require(page(a)[2]["times"][1] == middle_read and page(a)[3]["times"][1] is None,
            "partial read time crossed unread boundary")
    require(card(a)["peer_read"] == 2, "partial read was not reported")
    details = card(b)
    require((details["unread"], details["incoming"], details["divider"]) == (1, 3, 3),
            "partial scroll skipped unread messages")
    ui(b, "park", scope=scope, view=b.view, draft="", anchor=None)
    b.close(finish=True)
    b = start("b")
    b.select(scope)
    require(card(b)["unread"] == 1, "partial read lost on reopen")
    require(page(b)[-1]["item"] == last, "last unread changed")
    ui(b, "seen", scope=scope, view=b.view, number=3, event_id=last["event_id"])
    require(card(b)["unread"] == 0, "tail unread")
    last_read = a.wait("peer_read", scope=scope, through=3)["observed"]
    ui(b, "seen", "error", scope=scope, view=b.view, number=2, event_id=middle["event_id"])
    a.close(finish=True)
    b.close(finish=True)
    a = start("a")
    require(card(a)["peer_read"] == 3, "peer read lost while contact offline")
    require(card(a)["name"] == "" and card(a)["pinned"], "removed contact returned on reopen")
    a.select(scope)
    final = page(a)
    require(final[0]["times"] == [received_at, read_at] and
            final[2]["times"][1] == middle_read and final[3]["times"][1] == last_read,
            "receipt timestamps changed across reopen")
    ui(a, "save_contact", scope=scope, name="Bob")
    require(card(a)["name"] == "Bob" and page(a) == final, "restoring contact altered transcript")
    ui(a, "delete_chat", scope=scope)
    ui(a, "page", "error", scope=scope, view=a.view, start=0, limit=1)
    ui(a, "delete_chat", "error", scope=scope)
    require(not ui(a, "cards", "cards", more=False)["rows"], "local deletion retained chat")
    a.close(finish=True)
    a = start("a")
    require(not ui(a, "cards", "cards", more=False)["rows"], "local deletion lost on reopen")
    ui(a, "select", "error", scope=scope)
    a.close()
    b = start("b")
    b.select(scope)
    require(page(b)[-1]["item"] == last, "local deletion touched remote history")
    b.close()


class HoldFirstReceipt(queue.Queue):
    """Delay only the harness notification. Both real workers run unmodified."""

    def __init__(self):
        super().__init__()
        self.held = queue.Queue()

    def put(self, event, *args, **kwargs):
        if event and event["event"] == "delivered" and event["first"] == event["last"] == 1:
            self.held.put(event)
        else:
            super().put(event, *args, **kwargs)

    def release(self, scope):
        event = self.held.get(timeout=TIMEOUT)
        require(event["scope"] == scope, "wrong withheld receipt")
        super().put(event)


def duplex(root, running):
    inbox = HoldFirstReceipt()
    a = Client(root / "a", True, running, inbox=inbox)
    b = Client(root / "b", True, running)
    require(a.ready["ip"] == b.ready["ip"] == "127.0.0.1", "unexpected network")
    # Even explicit consent cannot authorize the LAN gateway for a local profile.
    require(a.call("port_adapters", "port_mapping")["state"] == "disabled", "local adapter discovery")
    require(a.call("map_udp", "port_mapping", method="pcp", adapter="invalid", trusted=True)["state"]
            == "disabled", "local adapter token")
    for method in ("pcp", "nat_pmp", "upnp", "off"):
        state = a.call("map_udp", "port_mapping", method=method, trusted=True)["state"]
        require(state == ("off" if method == "off" else "disabled"), "mapping escaped local mode")
    a, scope, _ = confirm_pair(a, b)
    old = a.post(scope, 1, "old")
    require(b.wait("incoming", scope=scope)["item"]["event_id"] == old["event_id"], "wrong old")
    # The driver cannot observe the first confirmation before the new
    # round trip completes, regardless of when the worker produces it.
    b.call("flush", scope=scope)
    b.wait("persisted", scope=scope, through=1)
    first = b.post(scope, 2, "fresh")
    reply = answer(a, scope, (1, request(2), "fresh"), (2, request(3), "response"))
    item = b.wait("incoming", scope=scope)["item"]
    require(item["event_id"] == reply["event_id"] and item["text"] == "response", "wrong reply")
    b.call("flush", scope=scope)
    b.wait("persisted", scope=scope, through=2)
    verify_receipts(b, scope, [first])
    print("new input and reply persisted before releasing old notification")
    inbox.release(scope)
    verify_receipts(a, scope, [old, reply])
    for peer in (a, b):
        cards = peer.call("cards", "cards", more=False)["rows"]
        require(len(cards) == 1 and cards[0]["scope"] == scope and
                cards[0]["total"] == 3 and cards[0]["debt"] == 0, "unfinished exchange")
        peer.close()
    print("verified old and new receipts, both queues empty")


def friends(a, b, start):
    a.call("set_profile", "profile", name="Алиса", about="Привет", avatar="")
    b.call("set_profile", "profile", name="Боб", about="", avatar="")
    ticket = a.call("invite", "invitation")["ticket"]
    b.call("join", "joining", ticket=ticket)
    left, right = a.wait("compare"), b.wait("compare")
    require(left["profile"]["name"] == "Боб" and right["profile"]["about"] == "Привет"
            and left["code"] == right["code"], "wrong profiles")
    scope = a.call("confirm", "confirmed", name="Bob", code=left["code"])["scope"]
    b.call("confirm", "confirmed", name="Alice", code=right["code"])
    for c in (a, b):
        c.wait("paired", scope=scope)
        c.select(scope)
    transfer(a, b, scope, 1, "До передачи", 1)
    for active in (True, False):
        a.call("typing", scope=scope, view=a.view, active=active)
        b.wait("typing", scope=scope, active=active)
    sample = a.path.parent / "проба 1.bin"
    payload = bytes(range(256)) * 1125 + b"\x00"
    sample.write_bytes(payload)
    a.call("send_file", "sent", scope=scope, view=a.view, request=request(2), path=str(sample))
    sample.unlink()
    b.wait("incoming", scope=scope)
    b.wait("file_cached", scope=scope)
    def check(c, outgoing):
        c.send("get_file", scope=scope, view=c.view, number=2, outgoing=outgoing)
        event = c.wait("file_ready", scope=scope)
        require(event["name"] == sample.name and
                base64.urlsafe_b64decode(event["data"] + "===") == payload, "attachment mismatch")
    check(b, False)
    check(a, True)
    b.close(finish=True)
    a.close(finish=True)
    restored = a.path.parent / "restored"
    restored.mkdir()
    (restored / "writer.lock").touch()
    for file in ("device.dpapi", "key.dpapi", "history.db"):
        (restored / file).write_bytes((a.path / file).read_bytes())
    subprocess.run([EXE, "check-copy", restored], creationflags=subprocess.CREATE_NO_WINDOW,
                   check=True, timeout=10)
    restored_a = Client(restored, False, [])
    try:
        restored_a.select(scope)
        check(restored_a, True)
    finally:
        restored_a.close()
    b = start("b")
    b.select(scope)
    check(b, False)
    require(b.call("get_profile", "profile")["name"] == "Боб", "lost profile")
    b.call("delete_chat", scope=scope)
    b.call("get_file", "error", scope=scope, view=b.view, number=2, outgoing=False)
    b.close()



def run(root, running, case):
    def start(name, first=False):
        return Client(root / name, first, running)

    if case == "duplex":
        duplex(root, running)
        return
    a, b = start("a", True), start("b", True)
    require(a.ready["device"] != b.ready["device"] and a.ready["endpoint"] != b.ready["endpoint"],
            "shared identity")
    require(a.ready["ip"] == b.ready["ip"] == "127.0.0.1", "unexpected network")
    if case == "friends":
        friends(a, b, start)
        return
    if case == "desktop":
        desktop(a, b, start)
        return
    if case == "consent":
        cancelled_review(a,b)
        return
    a, scope, ticket = confirm_pair(a, b, case == "full", lambda: start("a"))
    first = transfer(a, b, scope, 1, "Автомобилем до дома", 1)
    if case == "smoke":
        a.close()
        b.close()
        return
    print("verified independent keys, rejected mutation and cancellation, mutual confirmation")
    a.call("forget_pending","error",scope=scope)
    a.post(scope, 1, first["text"])
    a.call("send", "error", scope=scope, request=request(1), text="changed")
    b.call("read", "error", scope=scope, number=1, event_id=request(1))
    b.select(scope)
    b.call("read","error",scope=scope, number=1, event_id=first["event_id"])
    b.history(scope,False)
    b.call("read", scope=scope, number=1, event_id=first["event_id"])
    b.call("draft", scope=scope, text="черновик")
    page = b.history(scope, False, query="АВТОмобил")
    require(page["items"] == [first], "substring or readback mismatch")
    require(b.call("list", "chats")["chats"][0]["unread"] == 0, "read marker lost")
    # Submit independently, without a controller forwarding bytes or proofs.
    a.send("send", scope=scope, request=request(2), text="A2")
    b.send("send", scope=scope, request=request(1), text="B1")
    a2, b1 = a.wait("sent"), b.wait("sent")
    a.wait("incoming", scope=scope)
    b.wait("incoming", scope=scope)
    a.call("flush", scope=scope)
    b.call("flush", scope=scope)
    a.wait("delivered", scope=scope, last=2)
    b.wait("delivered", scope=scope, last=1)
    print("verified crossed sends and acknowledgements")
    # Unflushed last message and lost response. No later message nudges delivery.
    lost = a.post(scope, 3, "volatile")
    b.wait("incoming", scope=scope)
    require(not a.status(scope, 3)["delivered"], "volatile message acknowledged")
    old_b = b.ready
    b.close(crash=True)
    b = start("b")
    require(b.ready == old_b, "B identity changed")
    recovered = b.wait("incoming", scope=scope)["item"]
    require(recovered["event_id"] == lost["event_id"], "wrong repeated original")
    require(b.select(scope)["draft"] == "черновик", "lost draft")
    b.close()  # shutdown saves the suffix, without waiting for any network ACK
    require(not a.status(scope, 3)["delivered"], "shutdown invented receipt")
    old_a = a.ready
    a.close()
    b = start("b")
    a = start("a")
    require(a.ready == old_a and b.ready == old_b, "reopen identity")
    a.wait("delivered", scope=scope, last=3)
    a.select(scope)
    b.select(scope)
    require(len(b.received) == 0, "duplicate incoming on lost ACK")
    require(a.status(scope, 3)["delivered"], "last ACK not restored")
    require(a.history(scope, True)["items"] == b.history(scope, False)["items"], "asymmetric history")
    require([x["event_id"] for x in b.history(scope, False)["items"]] ==
            [first["event_id"], a2["event_id"], lost["event_id"]], "wrong ordered history")
    require(b.history(scope, True)["items"] == a.history(scope, False)["items"], "wrong reverse")
    require(a.history(scope, False)["items"][0]["event_id"] == b1["event_id"], "wrong B1")
    require(b.history(scope, False, before=2)["items"] == [first], "wrong cursor")
    print("verified abrupt receiver loss, exact replay, lost last ACK and full restart")
    # Replay from a fresh third profile with B disconnected, keeping two processes.
    b.close()
    offline = a.post(scope, 4, "offline")
    c = start("c", True)
    c.call("join", "joining", ticket=ticket)
    c.wait("join_failed")
    a, ac, _ = confirm_pair(a, c)
    stale = a.view
    a.select(scope)
    a.select(ac)
    a.call("draft", "error", scope=ac, view=stale, text="stale ABA")
    a.call("draft", "error", scope=scope, text="stale")
    a.call("history", "error", scope=scope, outgoing=False, limit=1)
    transfer(a, c, ac, 1, "parallel", 1)
    require(not a.status(scope, 4)["delivered"], "offline ACK")
    c.close()
    a.close()
    a = start("a")
    b = start("b")
    inbox = b.wait("incoming", scope=scope)["item"]
    require(inbox["event_id"] == offline["event_id"], "offline lost")
    b.select(scope)
    b.call("flush", scope=scope)
    a.wait("delivered", scope=scope, last=4)
    require(a.status(scope, 4)["delivered"], "debt after offline recovery")
    cards = a.call("list", "chats")["chats"]
    require({x["scope"] for x in cards} == {scope, ac} and not any(x["debt"] for x in cards), "card debt")
    require(b.call("list", "chats")["chats"][0]["unread"] == 3, "wrong unread count")
    require(not any(x["event_id"] == first["event_id"] for x in b.history(scope,False,query="offline")["items"]), "search leaked")
    a.close()
    b.close()
    print("verified offline sender restart, stale selection refusal and independent second contact")


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--case", required=True, choices=["smoke", "consent", "desktop", "friends", "duplex", "full"])
    args = parser.parse_args()
    require(os.name == "nt", "Windows DPAPI required")
    print("image", hashlib.sha256(EXE.read_bytes()).hexdigest(), flush=True)
    running = []
    with tempfile.TemporaryDirectory(prefix="kg2-direct-") as path:
        try:
            run(Path(path), running, args.case)
        finally:
            for child in running:
                if child.process.poll() is None:
                    child.process.kill()
                    child.process.wait(timeout=10)
                    print("forced test cleanup", child.path.name, flush=True)
    print("PASS", args.case)


if __name__ == "__main__":
    main()
