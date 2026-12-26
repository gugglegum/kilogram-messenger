"""Bound the measured interval by two real checkpoints on both peers."""
import argparse
from collections import Counter
from hashlib import sha256
from pathlib import Path

from direct_v2_cases import CASES, inspect, pair, transport, write


def checked_member(a, b, n, interval):
    saved = a.call("committed", n)
    if interval is None:
        assert saved == b.call("proof", n)
    else:
        single = b.call("proof", n)
        assert all(saved[k] == single[k] for k in ("number", "event", "envelope"))
        assert a.call("covered", n) == interval
        assert saved["signature"] == interval["signature"] and saved["range"] == interval["bounds"]
    return saved


def run(exe, batched, grouped=False, signed=False, *, root=None, observe=None, send_group=1):
    commands = CASES["one_way"]
    assert len(commands) == 40 and all(len(c.body.encode()) == 17 for c in commands)
    events, samples, proofs = [], [], []

    with pair(exe, "Segmented", root=root) as peers:
        a, b = peers

        def meter(phase):
            samples.append([phase, a.call("writes"), b.call("writes")])
            if observe:
                observe(phase, peers)

        assert 1 <= send_group <= 16 and (send_group == 1 or batched)
        ready = []

        def deliver(n):
            command = commands[n - 1]
            request = list(bytes.fromhex(command.request))
            if n <= 2 or send_group == 1:
                event = a.call("send", dict(request=request, text=command.body))
            else:
                if not ready:
                    rows = [[list(bytes.fromhex(c.request)), c.body]
                            for c in commands[n - 1:n - 1 + send_group]]
                    ready.extend(a.call("send_ready", rows))
                    assert len(ready) == len(rows)
                event = ready.pop(0)
            assert a.call("lookup", request) == [n, event]
            if n > 2:
                meter("send")
            assert transport(a, b, "original", n) == event
            assert b.call("proof", n) is None
            assert b.call("buffered", n)["text"] == command.body
            events.append(event)

        def finish(first, last):
            assert b.call("status")["pending"] == last - first + 1
            assert b.call("flush") == dict(number=last, event=events[last - 1])
            if last > 2:
                meter("receive")
            together = grouped and last > 2
            if together:
                assert transport(b, a, "range" if signed else "receipts", [first, last]) == 0
                meter("ack")
            interval = b.call("range_proof", [first, last]) if signed and together else None
            for n in range(first, last + 1):
                proof = b.call("proof", n)
                assert proof["event"] == events[n - 1]
                if not together:
                    assert transport(b, a, "receipt", n) == last - n
                proofs.append(checked_member(a, b, n, interval))
                if n > 2 and not together:
                    meter("ack")

        for n in (1, 2):
            deliver(n)
            finish(n, n)
        for peer in peers:
            assert peer.call("checkpoint") == 1
        meter("initial")
        for n in range(3, 41):
            deliver(n)
            if not batched:
                finish(n, n)
        if batched:
            finish(3, 40)
        for peer in peers:
            assert peer.call("checkpoint") == 2
        meter("cut")
        for peer in peers:
            peer.restart()
            assert peer.call("status")["debt"] == 0
        for n, event in enumerate(events, 1):
            sent = inspect(a, n, True)
            assert sent == inspect(b, n, False)
            assert sent[0]["text"] == commands[n - 1].body and sent[1] == event
            interval = b.call("range_proof", [3, 40]) if signed and n > 2 else None
            assert checked_member(a, b, n, interval) == proofs[n - 1]
    result = dict(batched=batched, grouped=grouped, signed=signed, sessions=[p.sessions for p in peers],
                  events=events, proofs=proofs, samples=samples, send_group=send_group)
    result["cost"] = check(result)
    return result


def check(result):
    a, b = result["sessions"]
    assert all(p["exit"] == 0 and p["before_stop"]["debt"] == 0 for p in a + b)
    assert a[0]["outgoing"] == b[0]["incoming"] and b[0]["outgoing"] == a[0]["incoming"]
    grouped = result.get("grouped", False)
    assert len(a[0]["outgoing"]) == 40
    if grouped:
        assert [x[:2] for x in b[0]["outgoing"]] == [
            ["receipt", 1], ["receipt", 2], ["range" if result.get("signed") else "receipts", [3, 40]]]
        if result.get("signed"):
            proofs = result["proofs"][2:]
            assert all(p["signature"] == proofs[0]["signature"] and p["range"] == proofs[0]["range"]
                       for p in proofs)
            assert (proofs[0]["range"]["first"], proofs[0]["range"]["last"]) == (3, 40)
    else:
        assert len(b[0]["outgoing"]) == 40
    assert [p["event"] for p in result["proofs"]] == result["events"]
    samples = result["samples"]
    costs = {s: Counter() for s in ("send", "receive", "ack", "cut")}
    assert samples[0][0] == "initial" and samples[-1][0] == "cut"
    for prior, (stage, *current) in zip(samples[:-1], samples[1:], strict=True):
        for role, (before, after) in enumerate(zip(prior[1:], current, strict=True)):
            for left, right in zip(before, after, strict=True):
                for key in ("bytes", "syncs", "calls", "resizes"):
                    diff = right[key] - left[key]
                    assert diff >= 0
                    assert not diff or stage == "cut" or role == int(stage == "receive")
                    costs[stage][key] += diff
    group = result.get("send_group", 1)
    assert costs["send"]["syncs"] == (38 + group - 1) // group
    assert costs["ack"]["syncs"] == (1 if grouped else 38)
    # Immutable bodies can move from the checkpoint into the receive
    # phase. Charge that flush too and check the one journal barrier.
    received = [s for s in samples if s[0] == "receive"]
    assert len(received) == (1 if result["batched"] else 38)
    staged = received[-1][2][1]["syncs"] - samples[0][2][1]["syncs"]
    assert costs["receive"]["syncs"] == len(received) + staged
    assert received[-1][2][2]["syncs"] - samples[0][2][2]["syncs"] == len(received)
    costs["including_cut"] = sum(costs.values(), Counter())
    return costs


def replay(exe, signed=False):
    """Crash after a hot grouped ACK, then deliver the same proofs again."""
    with pair(exe, "Segmented") as (a, b):
        for n in range(1, 11):
            command = dict(request=[n] * 16, text=f"grouped ack {n}")
            event = a.call("send", command)
            assert transport(a, b, "original", n) == event
        assert b.call("status")["pending"] == 10
        b.call("flush")
        kind = "range" if signed else "receipts"
        interval = b.call("range_proof", [1, 10]) if signed else None
        assert transport(b, a, kind, [1, 10]) == 0
        a.restart(crash=True)
        assert a.call("status")["debt"] == 0
        before = a.call("writes")
        assert transport(b, a, kind, [1, 10]) == 0
        assert a.call("writes") == before
        proofs = []
        for n in range(1, 11):
            proofs.append(checked_member(a, b, n, interval))
            assert a.call("envelope", n) is None
            assert inspect(a, n, True) == inspect(b, n, False)
    assert a.sessions[0]["exit"] == 73 and a.sessions[1]["exit"] == b.sessions[0]["exit"] == 0
    assert b.sessions[0]["outgoing"][0] == b.sessions[0]["outgoing"][1]
    return dict(proofs=proofs, sessions=[a.sessions, b.sessions])


if __name__ == "__main__":
    if not __debug__:
        raise RuntimeError("Run without -O")
    cli = argparse.ArgumentParser(description=__doc__)
    cli.add_argument("exe", type=Path)
    cli.add_argument("directory", type=Path)
    cli.add_argument("--range-only", action="store_true")
    args = cli.parse_args()
    args.directory.mkdir(exist_ok=False)
    exe = args.exe.resolve(strict=True)
    checksum = sha256(exe.read_bytes()).hexdigest()
    for name in (("range",) if args.range_only else ("serial", "batch", "grouped")):
        result = run(exe, name != "serial", name in ("grouped", "range"), args.range_only)
        assert checksum == sha256(exe.read_bytes()).hexdigest()
        write(args.directory / (name + ".json"), dict(image=checksum, **result))
        print(name, result["cost"])
    result = replay(exe, args.range_only)
    assert checksum == sha256(exe.read_bytes()).hexdigest()
    write(args.directory / "replay.json", dict(image=checksum, **result))
    print("Hot grouped receipt survived crash and duplicate delivery")
