"""Direct behavior checks for two fresh test profiles. No network or wall clock.

The reference below only specifies product behavior. A real implementation
must supply observations from its own two owners, not call Reference.
"""
import argparse
from dataclasses import dataclass, replace
from hashlib import sha256
import json
from pathlib import Path
import re

from model import Buffer, MAX_AGE_MS


@dataclass(frozen=True)
class Send:
    role: int
    request: str
    body: str = "one local message"


@dataclass(frozen=True)
class Observation:
    role: int
    ordinal: int
    request: str
    sent: str
    readable: str
    receipt_for: str
    received_receipt: str
    committed_receipt: str
    both_bodies_match: bool
    debt: int


# These sequences match scoped_direct_latency_tests.rs. The interactive caller
# waits for durable completion between commands. This is not a batching workload.
CASES = {
    "alternating": [Send(i % 2, bytes([120 + i]).hex() * 16) for i in range(8)],
    "one_way": [Send(0, bytes([120 + i]).hex() * 16) for i in range(40)],
}
FIXTURES = {
    "alternating": ("local-msg-test-56",
                    "3563150901deb6407d4587b51a1807d190c67d1583b59eb557009c2edac70ba0"),
    "one_way": ("local-msg-test-depth56",
                "524ef8e6f5fd54ddfb8607ddb37c8d4f0b52d79cec5944eced47829782314ea4"),
}


def verify(case, rows, cursor):
    """IDs vary across fresh accounts. Check all joins before comparing meaning."""
    next_number = [1, 1]
    events, receipts = set(), set()
    result = []
    for command, row in zip(CASES[case], rows, strict=True):
        assert type(row.role) is int and row.role == command.role
        assert type(row.ordinal) is int and row.ordinal == next_number[row.role]
        assert row.request == command.request and row.both_bodies_match is True
        assert row.sent == row.readable == row.receipt_for
        assert row.received_receipt == row.committed_receipt
        for key, used in ((row.sent, events), (row.committed_receipt, receipts)):
            assert isinstance(key, str) and key.strip() and key not in used
            used.add(key)
        assert type(row.debt) is int and row.debt == 0
        result.append((row.role, row.ordinal, row.request))
        next_number[row.role] += 1
    assert cursor == next_number and all(type(n) is int for n in cursor)
    return result


def legacy(directory, case):
    """Only decode these two archived fixtures, never infer success from exit 0."""
    name, digest = FIXTURES[case]
    raw = (directory / name / "latency.stderr.log").read_bytes()
    assert sha256(raw).hexdigest() == digest
    log = raw.decode().splitlines()
    chunks = "\n".join(log).split("DIRECT_BEGIN ")[1:]
    rows = []
    for i, chunk in enumerate(chunks):
        def one(pattern):
            match, = re.finditer("^" + pattern + "$", chunk, re.MULTILINE)
            return match

        role = one(rf"seq={i} role=([01])")
        visible = one(r"od2_readable_commit context=128 role=([01]) n=(\d+) .* id=([a-f0-9]{64}) .*")
        picked = one(r"ack_trace_selected c=128 queried=false n=(\d+) "
                     r"event=([a-f0-9]{64}) receipt=([a-f0-9]{64}) direct=true")
        saved = one(r"ack_trace_committed c=128 n=(\d+) receipt=([a-f0-9]{64})")
        exact = one(rf"DIRECT_EXACT seq={i} request=([a-f0-9]{{32}}) "
                    r"event=([a-f0-9]{64}) debt=(\d+)")
        sent, received, ack = [
            one(rf"od2_commit_end operation={op} context=8 generation=\d+ ok=true .*")
            for op in ("SendText", "ReceiveText", "Acknowledge")
        ]
        steps = [role, sent, received, visible, picked, ack, saved, exact]
        assert all(a.start() < b.start() for a, b in zip(steps, steps[1:]))
        assert role[1] == visible[1] and visible[2] == picked[1] == saved[1]
        # DIRECT_EXACT is emitted after both histories match the supplied body,
        # request and role, and both parsed receipts agree. No text in this log.
        rows.append(Observation(int(role[1]), int(visible[2]), exact[1], exact[2],
                                visible[3], picked[2], picked[3], saved[2], True, int(exact[3])))
    cursor, = re.findall(r"^DIRECT_CURSOR durable=(\d+),(\d+) retained_bindings=true$",
                         chunks[-1], re.MULTILINE)
    return rows, list(map(int, cursor))


@dataclass(frozen=True)
class Original:
    command: Send
    number: int
    event: str


class Reference:
    """Abstract durable sender and receiver lists, one ordered direction.

    Losing RAM throws away exactly the volatile suffix and its timer.
    Identifiers here are symbolic, not cryptographic objects.
    """

    def __init__(self):
        self.sent = {}
        self.event_ids = []
        self.highest_acked = 0
        self.outbox = {}
        self.saved = {}
        self.pending = {}
        self.acked = {}
        self.timer = Buffer()

    def send(self, command):
        prior = self.sent.get(command.request)
        if prior:
            if prior.command != command:
                raise ValueError("conflicting request")
            return prior
        n = len(self.sent) + 1
        item = Original(command, n, f"event-{command.role}-{n}")
        self.sent[command.request] = self.outbox[item.event] = item
        self.event_ids.append(item.event)
        return item

    def _commit(self, batches):
        for _, count in batches:
            assert 0 < count <= len(self.pending)
            for event in list(self.pending)[:count]:
                self.saved[event] = self.pending.pop(event)
        assert len(self.pending) == self.timer.count

    def receive(self, t, item):
        self._commit(self.timer.advance(t))
        if item.event in self.saved or item.event in self.pending:
            assert self.saved.get(item.event, self.pending.get(item.event)) == item
            return
        assert item.number == len(self.saved) + len(self.pending) + 1
        self.pending[item.event] = item
        self._commit(self.timer.receive(t))

    def advance(self, t):
        self._commit(self.timer.advance(t))

    def flush(self, t):
        self._commit(self.timer.flush(t))

    def crash(self):
        self.pending.clear()
        self.timer = Buffer()

    def resume_from(self):
        # The receiver knows nothing about a lost tail, not even its length.
        return len(self.saved), next(reversed(self.saved), None)

    def plan_resume(self, number, event):
        # Sender side, one fixed direction and generation. This toy model uses
        # exact ordered records in place of authenticated prefix verification.
        if (type(number) is not int or not 0 <= number <= len(self.sent)
                or (number == 0 and event is not None)
                or (number and self.event_ids[number - 1] != event)):
            raise ValueError("unrecognized frontier")
        if self.highest_acked > number:
            raise ValueError("receiver behind a proven durable receipt")
        # A frontier alone never releases an envelope. Request missing proofs
        # for the saved prefix and offer only the unseen suffix for replay.
        proofs = [item.event for item in self.outbox.values() if item.number <= number]
        missing = [item for item in self.outbox.values() if item.number > number]
        return proofs, missing

    def receipt(self, event):
        return "stored-" + event if event in self.saved else None

    def acknowledge(self, event, receipt):
        if not receipt or receipt != self.receipt(event):
            raise ValueError("unconfirmed or mismatched receipt")
        if event not in self.acked:
            self.highest_acked = max(self.highest_acked, self.outbox.pop(event).number)
            self.acked[event] = receipt


def reference(case):
    lines = [Reference(), Reference()]
    rows = []
    for i, command in enumerate(CASES[case]):
        line = lines[command.role]
        item = line.send(command)
        line.receive(i, item)
        # Explicit request for durable completion. No simulated clock wait.
        line.flush(i)
        stored = line.saved[item.event]
        reply = line.receipt(stored.event)
        line.acknowledge(item.event, reply)
        rows.append(Observation(stored.command.role, stored.number, stored.command.request,
                                item.event, stored.event, stored.event, reply,
                                line.acked[item.event], command == stored.command,
                                len(line.outbox)))
    return rows, [len(line.saved) + 1 for line in lines]


def must_reject(call, error):
    try:
        call()
    except error:
        return
    raise AssertionError("invalid input accepted")


def recovery_cases():
    line = Reference()
    # Send while offline, then retry after losing the local response.
    commands = CASES["one_way"][:10]
    items = [line.send(command) for command in commands]
    line.crash()
    assert list(line.outbox.values()) == items
    assert line.send(commands[0]) == items[0] and len(line.sent) == 10
    must_reject(lambda: line.send(replace(commands[0], body="changed")), ValueError)
    for i, item in enumerate(items):
        line.receive(i * 256, item)
    first, last = items[0].event, items[-1].event
    line.receive(MAX_AGE_MS - 1, items[-1])
    assert len(line.pending) == 10 and not line.saved and line.receipt(last) is None
    must_reject(lambda: line.acknowledge(last, None), ValueError)
    line.crash()
    assert not line.pending and not line.saved and len(line.outbox) == 10
    # Recovery starts at the durable frontier, with the original envelopes.
    assert line.resume_from() == (0, None)
    proofs, missing = line.plan_resume(*line.resume_from())
    assert not proofs and missing == items
    for i, item in enumerate(missing):
        line.receive(i, item)
    line.advance(MAX_AGE_MS)
    assert list(line.saved.values()) == items and not line.pending
    previous = line.receipt(last)
    assert previous
    line.crash()  # after stable storage but before sender gets the answer
    proofs, missing = line.plan_resume(*line.resume_from())
    assert proofs == list(line.outbox) and len(proofs) == 10 and not missing
    # Even an already in-flight duplicate must be safe.
    line.receive(MAX_AGE_MS + 1, items[-1])
    assert line.receipt(last) == previous and len(line.saved) == 10
    must_reject(lambda: line.acknowledge(first, previous), ValueError)
    assert len(line.outbox) == 10
    for item in items:
        line.acknowledge(item.event, line.receipt(item.event))
    line.acknowledge(last, previous)
    assert not line.outbox and len(line.acked) == 10
    # Recover the unknown tail, then close normally before the deadline.
    item = line.send(CASES["one_way"][10])
    line.receive(MAX_AGE_MS + 2, item)
    line.crash()  # the only unsaved message was also the last one
    assert line.resume_from() == (10, last)
    must_reject(lambda: line.plan_resume(10, first), ValueError)
    must_reject(lambda: line.plan_resume(0, None), ValueError)
    must_reject(lambda: line.plan_resume(12, item.event), ValueError)
    proofs, missing = line.plan_resume(*line.resume_from())
    assert not proofs and missing == [item] and list(line.outbox.values()) == [item]
    line.receive(MAX_AGE_MS + 3, missing[0])
    assert not line.receipt(item.event)
    line.flush(MAX_AGE_MS + 4)
    line.crash()
    assert line.saved[item.event] == item and line.receipt(item.event)
    assert line.plan_resume(*line.resume_from()) == ([item.event], [])
    assert item.event in line.outbox
    line.acknowledge(item.event, line.receipt(item.event))
    assert line.plan_resume(*line.resume_from()) == ([], [])


def main():
    if not __debug__:
        raise RuntimeError("Run without -O so the checks are active")
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--legacy-dir", type=Path, help="directory with the pinned Rust logs")
    parser.add_argument("--candidate", type=Path, help="fresh JSON observations from an adapter")
    args = parser.parse_args()
    candidate = None
    if args.candidate:
        candidate = json.loads(args.candidate.read_text(encoding="utf-8"))
        assert set(candidate) == set(CASES)
    recovery_cases()
    print("reference only: retry, conflict, buffering, crash, unknown tail, replay, lost ACK, shutdown passed")
    for case in CASES:
        rows, cursor = reference(case)
        expected = verify(case, rows, cursor)
        for wrong in (dict(debt=1), dict(role=1), dict(ordinal=2), dict(both_bodies_match=False),
                      dict(request="other"), dict(receipt_for="other"), dict(readable="other"),
                      dict(committed_receipt="other")):
            bad = [replace(rows[0], **wrong), *rows[1:]]
            must_reject(lambda: verify(case, bad, cursor), AssertionError)
        must_reject(lambda: verify(case, rows, [1, 1]), AssertionError)
        must_reject(lambda: verify(case, rows[:-1], cursor), ValueError)
        print(case, len(expected), "reference and negative controls passed")
        if args.legacy_dir:
            assert verify(case, *legacy(args.legacy_dir, case)) == expected
            print(case, len(expected), "archived first-generation records matched")
        if candidate is not None:
            data = candidate[case]
            assert set(data) == {"rows", "cursor"}
            records = [Observation(**row) for row in data["rows"]]
            assert verify(case, records, data["cursor"]) == expected
            print(case, len(expected), "supplied observations matched")


if __name__ == "__main__":
    main()
