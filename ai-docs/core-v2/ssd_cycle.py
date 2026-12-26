"""Measure real Direct traffic and quiet controls on a single Windows volume.

No artifact writes between samples. Directory, NTFS and device counters
cover the entire volume/device. Observations never measure NAND writes.
"""
import argparse
from hashlib import sha256
import json
from pathlib import Path
from statistics import median
import time

import buffered_cycle
from direct_v2_cases import write
from windows_disk import Disks, Ntfs, cluster_size, difference


def summarize(run):
    cost = buffered_cycle.check(run["trial"])
    assert cost == run["trial"]["cost"]
    series = run["samples"]
    assert [s[0] for s in series] == ["pre", "initial"] + ["send"] * 38 + [
        "receive", "ack", "cut", "post"]
    assert all(len(s) == 2 for s in series)
    assert run["trial"]["signed"] and run["trial"]["batched"]
    delta = [difference(x[1], y[1]) for x, y in zip(series[:-1], series[1:], strict=True)]
    spans = dict(before=delta[0], sends=difference(series[1][1], series[39][1]),
                 receive=delta[39], ack=delta[40], cut=delta[41], after=delta[-1],
                 delivery=difference(series[1][1], series[41][1]),
                 whole=difference(series[1][1], series[42][1]))
    for key in spans["whole"]:
        assert spans["whole"][key] == sum(spans[k][key] for k in ("sends","receive","ack","cut"))
    for data in spans.values():
        data["ntfs_bytes"] = data["ntfs_meta_bytes"] + data["ntfs_user_bytes"]
        data["ntfs_subtotal"] = sum(data["ntfs_"+k+"_bytes"] for k in
                                    ("mft", "mirror", "root", "bitmap", "mft_bitmap", "index", "log"))
    # Label quiet windows without rejecting or correcting busier trials.
    quiet = not any(spans[k]["disk_bytes"] or spans[k]["ntfs_bytes"] for k in ("before","after"))
    return dict(quiet=quiet, spans=spans, individual=[s["disk_bytes"] for s in delta[1:39]],
                application=cost["including_cut"])


def audit(results):
    rows = [summarize(r) for r in results["runs"]]
    report = {}
    for key, chosen in (("all", rows), ("quiet", [r for r in rows if r["quiet"]])):
        summary = {"count":len(chosen)}
        if chosen:
            for phase in ("before", "sends", "receive", "ack", "delivery", "cut", "whole", "after"):
                parts = [r["spans"][phase] for r in chosen]
                summary[phase] = {field:median(p[field] for p in parts) for field in parts[0]}
                summary[phase]["range"] = [min(p["disk_bytes"] for p in parts),
                                           max(p["disk_bytes"] for p in parts)]
            summary["application"] = median(r["application"]["bytes"] for r in chosen)
        report[key] = summary
    return dict(summary=report, rows=rows)


def run(exe, output, instance, repeats, group, wait):
    output.mkdir(exist_ok=False)
    checksum = sha256(exe.read_bytes()).hexdigest()
    disk = Disks(output, instance)
    ntfs = Ntfs(output)
    results = dict(image=checksum, paths=disk.paths, cluster=cluster_size(output), runs=[])
    try:
        for _ in range(repeats):
            samples, background = [], []

            def snap(name):
                samples.append((name, disk.snapshot() | ntfs.snapshot()))

            def observe(phase, peers):
                if phase == "initial":
                    assert all(p.path.resolve().is_relative_to(output) for p in peers)
                    time.sleep(0.35)
                    snap("pre")
                    for attempt in range(wait + 1):
                        time.sleep(1)
                        snap("initial")
                        prior = difference(samples[0][1], samples[1][1])
                        if attempt == wait or not (prior["disk_bytes"] or prior["ntfs_user_bytes"]
                                                   or prior["ntfs_meta_bytes"]):
                            return
                        # Postpone the first send only. Never retry a measured run.
                        background.append(samples.pop(0)[1])
                        samples[0] = ("pre", samples[0][1])
                snap(phase)
                if phase == "cut":
                    time.sleep(1)
                    snap("post")

            trial = buffered_cycle.run(exe, True, True, True, root=output, observe=observe,
                                       send_group=group)
            results["runs"].append(dict(samples=samples, trial=trial, background=background))
    finally:
        ntfs.close()
        disk.close()
    assert sha256(exe.read_bytes()).hexdigest() == checksum
    write(output / "data.json", results)
    checked = audit(json.loads((output / "data.json").read_bytes()))
    write(output / "summary.json", checked)
    for row in checked["rows"]:
        s = row["spans"]["whole"]
        print(row["quiet"], row["application"]["bytes"], s["disk_bytes"], s["volume_bytes"],
              s["ntfs_user_bytes"], s["ntfs_meta_bytes"], s["ntfs_subtotal"], s["disk_calls"])


if __name__ == "__main__":
    if not __debug__:
        raise RuntimeError("Run without -O")
    cli = argparse.ArgumentParser(description=__doc__)
    cli.add_argument("exe", type=Path)
    cli.add_argument("directory", type=Path)
    cli.add_argument("instance")
    cli.add_argument("--repeats", type=int, choices=range(1, 21), default=9)
    cli.add_argument("--send-group", type=int, choices=range(1, 17), default=1)
    cli.add_argument("--wait-quiet", type=int, choices=range(16), default=0,
                     help="additional one-second control windows before starting each trial")
    args = cli.parse_args()
    run(args.exe.resolve(strict=True), args.directory.resolve(), args.instance, args.repeats, args.send_group, args.wait_quiet)
