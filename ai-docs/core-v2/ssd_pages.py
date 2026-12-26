"""Cross-check each sync against the pages touched by physical journal writes.

The marker occupies 44 bytes. An ordinary append of a frame of length F
extends by F and overwrites the marker. Page counts model file offsets only.
Do not infer physical flash addresses or a process attribution from PDH.
"""
import argparse
from collections import Counter
import json
from pathlib import Path
from statistics import median

from ssd_cycle import audit
from windows_disk import difference


def reconcile(run, cluster):
    samples = run["samples"]
    trial = run["trial"]
    writes = trial["samples"]
    width = trial.get("send_group", 1)
    assert len(samples) == len(writes) + 2 == 44
    assert [s[0] for s in samples[1:-1]] == [s[0] for s in writes]
    assert len(set(map(bytes, trial["events"]))) == 40
    pages = Counter()
    end = 44
    matches, individual = 0, []
    for i in range(1, 39):
        before, after = writes[i - 1], writes[i]
        assert before[2] == after[2]
        sender = [difference(a, b) for a, b in zip(before[1], after[1], strict=True)]
        assert all(not part["bytes"] for k, part in enumerate(sender) if k != 2)
        journal = sender[2]
        count = int((i - 1) % width == 0)
        assert journal["syncs"] == count and journal["calls"] == 2*count
        assert journal["resizes"] == 0
        start = end - 44
        end += journal["bytes"] - 44*count
        touched = list(range(start//cluster, (end + cluster - 1)//cluster)) if count else []
        pages.update(touched)
        sample = difference(samples[i][1], samples[i+1][1])
        matches += sample["ntfs_user_bytes"] == len(touched)*cluster
        individual.append(dict(pages=touched, bytes=journal["bytes"],
                               disk=sample["disk_bytes"], ntfs=sample["ntfs_user_bytes"],
                               log=sample["ntfs_log_bytes"]))
    assert end - 44 == sum(x["bytes"] for x in individual) - 44*trial["cost"]["send"]["syncs"]
    return dict(pages=dict(pages), touches=sum(pages.values()), matches=matches,
                individual=individual, end=end)


def analyze(folder):
    raw = json.loads((folder / "data.json").read_bytes())
    summary = audit(raw)
    assert summary == json.loads((folder / "summary.json").read_bytes())
    matches = [reconcile(run, raw["cluster"]) for run in raw["runs"]]
    report = {}
    for key in ("sends", "receive", "ack", "cut", "delivery", "whole"):
        phases = [r["spans"][key] for r in summary["rows"]]
        assert all(p["disk_bytes"] == p["volume_bytes"] for p in phases)
        report[key] = dict(disk=median(p["disk_bytes"] for p in phases),
                           app=median(r["trial"]["cost"]["including_cut" if key == "whole"
                                     else key.removesuffix("s")]["bytes"] for r in raw["runs"])
                           if key != "delivery" else
                           median(sum(r["trial"]["cost"][k]["bytes"] for k in ("send","receive","ack"))
                                  for r in raw["runs"]),
                           user=median(p["ntfs_user_bytes"] for p in phases),
                           log=median(p["ntfs_log_bytes"] for p in phases),
                           operations=median(p["disk_calls"] for p in phases))
    return dict(image=raw["image"], group=raw["runs"][0]["trial"].get("send_group", 1),
                report=report, counts=matches,
                exact=sum(m["matches"] == 38 for m in matches))


if __name__ == "__main__":
    if not __debug__:
        raise RuntimeError("Run without -O")
    cli = argparse.ArgumentParser(description=__doc__)
    cli.add_argument("folders", type=Path, nargs="+")
    for folder in cli.parse_args().folders:
        data = analyze(folder)
        print(folder, data["exact"], len(data["counts"]), data["report"])
