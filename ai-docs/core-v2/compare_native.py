"""Reconcile two matching recordings, including startup, shutdown and repacking."""
from collections import Counter
import argparse
import json
from pathlib import Path

import journal_cost
from long_cycle import total


def account(folder):
    raw, summary = journal_cost.read(folder)
    details = journal_cost.measure(folder)
    native = "index" in details["database"]
    assert raw["n"] % 256 == 0 and raw["ack"] == "range"
    assert all(len(s) == 3 for s in raw["sessions"])
    assert all(s["exit"] == 0 and s["before_stop"]["debt"] == 0
               and s.get("native", False) == native
               for side in raw["sessions"] for s in side)
    steps = raw["steps"]
    flow = Counter(summary["flow"])
    cut = total(c["meters"] for c in raw["settlement"])
    fold = total(c["fold"] for c in raw["settlement"])
    charged = flow + cut + fold
    assert charged["bytes"] == details["final_pack"]["with_consolidation"]
    setup = total(steps[0]["meters"])
    sessions = [total(side[i]["close_writes"] for side in raw["sessions"]) for i in range(3)]
    assert setup + flow + Counter(summary["close"]) == sessions[0]
    assert cut + fold <= sessions[1]
    through_exit = sum(sessions, Counter())
    assert charged <= through_exit
    final = [sum(v[0] for v in role[2]["profile_files"].values()) for role in raw["sessions"]]
    allocated = [sum(v[1] for v in files.values()) for files in raw["files"]]
    return dict(image=raw["image"], n=raw["n"], send_group=raw["send_group"],
                native=native, flow=flow, cut=cut, fold=fold, charged=charged,
                bytes_per_message=charged["bytes"]/raw["n"],
                setup=setup, first_close=summary["close"], all_sessions=through_exit,
                final_lengths=final, first_close_allocated=allocated,
                sender=details["database"], disk=summary["disk"])


def compare(old, new):
    a, b = account(old), account(new)
    assert not a["native"] and b["native"] and a["image"] != b["image"]
    assert (a["n"], a["send_group"]) == (b["n"], b["send_group"])
    change = {key: {metric: b[key][metric] - a[key][metric]
                    for metric in ("bytes", "syncs", "calls")}
              for key in ("flow", "charged", "all_sessions")}
    return dict(control=a, current=b, delta=change)


if __name__ == "__main__":
    if not __debug__:
        raise RuntimeError("Run without -O")
    cli = argparse.ArgumentParser(description=__doc__)
    cli.add_argument("control", type=Path)
    cli.add_argument("current", type=Path)
    args = cli.parse_args()
    print(json.dumps(compare(args.control, args.current), indent=2))
