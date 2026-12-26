"""Bound the measured interval by two real checkpoints on both peers."""
import argparse
from collections import Counter
from hashlib import sha256
from pathlib import Path

from direct_v2_cases import CASES, inspect, pair, transport, write


def run(exe, batched):
    commands = CASES["one_way"]
    assert len(commands) == 40 and all(len(c.body.encode()) == 17 for c in commands)
    events, samples, proofs = [], [], []

    with pair(exe, "Segmented") as peers:
        a, b = peers

        def meter(phase):
            samples.append([phase, a.call("writes"), b.call("writes")])

        def deliver(n):
            command = commands[n - 1]
            request = list(bytes.fromhex(command.request))
            event = a.call("send", dict(request=request, text=command.body))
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
            for n in range(first, last + 1):
                proof = b.call("proof", n)
                assert proof["event"] == events[n - 1]
                assert transport(b, a, "receipt", n) == last - n
                assert a.call("committed", n) == proof
                proofs.append(proof)
                if n > 2:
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
            assert a.call("committed", n) == b.call("proof", n) == proofs[n - 1]
    result = dict(batched=batched, sessions=[p.sessions for p in peers],
                  events=events, proofs=proofs, samples=samples)
    result["cost"] = check(result)
    return result


def check(result):
    a, b = result["sessions"]
    assert all(p["exit"] == 0 and p["before_stop"]["debt"] == 0 for p in a + b)
    assert a[0]["outgoing"] == b[0]["incoming"] and b[0]["outgoing"] == a[0]["incoming"]
    assert len(a[0]["outgoing"]) == len(b[0]["outgoing"]) == 40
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
    assert costs["send"]["syncs"] == costs["ack"]["syncs"] == 38
    assert costs["receive"]["syncs"] == (1 if result["batched"] else 38)
    costs["including_cut"] = sum(costs.values(), Counter())
    return costs


if __name__ == "__main__":
    if not __debug__:
        raise RuntimeError("Run without -O")
    cli = argparse.ArgumentParser(description=__doc__)
    cli.add_argument("exe", type=Path)
    cli.add_argument("directory", type=Path)
    args = cli.parse_args()
    args.directory.mkdir(exist_ok=False)
    exe = args.exe.resolve(strict=True)
    checksum = sha256(exe.read_bytes()).hexdigest()
    for name in ("serial", "batch"):
        result = run(exe, name == "batch")
        assert checksum == sha256(exe.read_bytes()).hexdigest()
        write(args.directory / (name + ".json"), dict(image=checksum, **result))
        print(name, result["cost"])
