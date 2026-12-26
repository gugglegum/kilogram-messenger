"""Audit successful profile writes of the two-process, serial Direct fixture."""
from collections import Counter, defaultdict
from pathlib import Path
import argparse
import json

from contract_cases import CASES, Observation, verify

CATEGORIES = ("database", "archive", "journal", "catalog", "outbox")


def audit(path):
    def read(name):
        return json.loads((path / name).read_bytes())

    raw = read("Segmented-one_way.json")
    observed = read("Segmented.json")["one_way"]
    rows = [Observation(**item) for item in observed["rows"]]
    verify("one_way", rows, observed["cursor"])
    assert len(rows) == 40 and all(len(c.body.encode()) == 17 for c in CASES["one_way"])
    sides = raw["sessions"]
    assert len(sides) == 2 and all(len(side) == 2 for side in sides)
    for role, side in enumerate(sides):
        assert side[0]["outgoing"] == sides[1-role][0]["incoming"]
        assert side[1]["page_events"] == [r["send_id"] for r in raw["trace"] if r["sender"] == side[0]["pid"]]
        for session in side:
            assert session["exit"] == 0 and session["before_stop"]["debt"] == 0
    for row, item in zip(rows, raw["trace"], strict=True):
        assert bytes(item["request"]).hex() == row.request
        assert item["send_id"] == item["receiver_id"] == item["proof"]["event"]
        assert bytes(item["send_id"]).hex() == row.sent
        assert item["proof"] == item["committed"] and item["debt"] == 0
        assert [item["sender"], item["receiver"]] == [side[0]["pid"] for side in sides]
    samples = raw["writes"]
    assert [s[0] for s in samples] == ["setup"] + ["send", "receive", "ack"] * 40
    assert len(samples[0][1]) in (4, 5)
    categories = CATEGORIES[:len(samples[0][1])]
    phases = defaultdict(Counter)
    files = defaultdict(Counter)

    def delta(phase, now, prior):
        for role, (side, old) in enumerate(zip(now, prior, strict=True)):
            for kind, a, b in zip(categories, side, old, strict=True):
                for key in ("bytes", "syncs", "calls", "resizes"):
                    diff = a[key] - b[key]
                    assert diff >= 0
                    if phase in ("send", "receive", "ack"):
                        assert not diff or role == int(phase == "receive")
                        files[phase][kind + "_" + key] += diff
                    phases[phase][key] += diff

    zero = [[dict(bytes=0, syncs=0, calls=0, resizes=0) for _ in categories]] * 2
    delta("setup", samples[0][1:], zero)
    for i, (phase, *values) in enumerate(samples[1:]):
        delta(phase if i >= 6 else "warmup", values, samples[i][1:])
    cut = [side[0]["cut_writes"] for side in sides]
    closed = [side[0]["close_writes"] for side in sides]
    delta("cut", cut, samples[-1][1:])
    delta("close", closed, cut)
    delta("reopen_and_close", [side[1]["close_writes"] for side in sides], zero)
    delta("full_run_to_first_close", closed, zero)
    measured = phases["send"] + phases["receive"] + phases["ack"]
    assert measured + phases["warmup"] + phases["setup"] + phases["cut"] + phases["close"] == +phases["full_run_to_first_close"]
    assert all(phases[p]["syncs"] >= 38 for p in ("send", "receive", "ack"))
    return dict(measured=measured, phases=phases, files=files, image=read("image.json")["sha256"])


if __name__ == "__main__":
    if not __debug__:
        raise RuntimeError("Run without -O")
    cli = argparse.ArgumentParser(description=__doc__)
    cli.add_argument("directory", type=Path)
    print(json.dumps(audit(cli.parse_args().directory), indent=2))
