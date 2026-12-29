#!/usr/bin/env python3
"""Offline summary of Kilogram v1 JSONL journals (Python 3.10+).

Pass Logs directories or individual files, in any order, including both
rotations. Never print raw input strings, aliases, session IDs or file paths.
All statistics count local observations. Two participants can report the same
exchange. An unavailable route is not proof of a fault and an unanswered
attempt at the end of a capture is not necessarily a failure.

Relay regions: 1 EU, 2 US East, 3 US West, 4 Asia, 5 other, 0 unavailable.
Exchange ops: 1 pair, 2 hello, 3 push, 4 other. Stages are defined below.
Network varies4/6: 0 no, 1 yes, 2 unknown. QAD, STUN, punch and relay counters
are snapshots per endpoint; do not sum them across the rows of a session.
"""

import argparse
import json
import re
from collections import Counter, defaultdict
from pathlib import Path

HEX = re.compile(r"[a-f0-9]{16}")
ROUTES = {"route_relay", "route_direct"}
INACTIVE = {"route_unavailable", "route_unknown", "route_connecting"}
STAGES = ("unknown", "dial", "path", "open", "write", "read", "decode")
REGION = ("unknown", "eu", "us_east", "us_west", "asia", "other")
EVENTS = {
    "join_failed", "paired", "expired", "command_error", "network_down",
    "network_available", "network_moved", "network_replaced", "bind_retry",
    "route_direct", "route_relay", "route_unavailable", "route_connecting",
    "idle_release", "end_idle", "end_reset", "end_timeout", "end_peer",
    "end_transport", "end_remote_transport", "end_local", "probe_retry",
    "probe_parked", "fresh_fallback", "fresh_stun_agree", "fresh_stun_ip",
    "fresh_stun_both", "fresh_stun_port", "fresh_stun_overlap", "fresh_no_rx",
    "fresh_stun_missing", "fresh_stun_retry_a", "fresh_stun_retry_b",
    "fresh_initial_other_ip", "fresh_initial_other_port", "fresh_peer_declined",
    "fresh_order_deadline", "fresh_order_failed", "fresh_peer_retired",
    "fresh_order_reversed", "fresh_order_reused", "fresh_confirmed",
    "reciprocal_start", "reciprocal_connected", "reciprocal_expired",
    "hello_accepted", "return_available", "standby_return", "standby_dial",
    "push_primary_lost", "push_parallel", "push_leg", "reciprocal_overlap",
    "join_parallel", "join_alternative", "relay_redial", "probe_parked",
    "fresh_wait_offer", "fresh_control_stream", "fresh_control_incomplete",
    "fresh_offer", "fresh_deadline", "fresh_failed",
    "exchange_error", "exchange_timeout", "exchange_refused", "exchange_yielded",
}


def number(row, field, fallback=0):
    v = row.get(field)
    return v if type(v) is int and 0 <= v < 2**64 else fallback


def files(paths):
    for path in paths:
        if path.is_dir():
            for name in ("Kilogram.previous.log", "Kilogram.log"):
                if (path / name).is_file():
                    yield path / name
        else:
            yield path


def read(paths, counts):
    runs = defaultdict(dict)
    for path in files(paths):
        try:
            if not path.is_file() or path.stat().st_size > 2 * 1024 * 1024:
                counts["files_rejected"] += 1
                continue
            with path.open("rb") as f:
                data = f.read(2 * 1024 * 1024 + 1)
        except OSError:
            counts["files_rejected"] += 1
            continue
        run = None
        for line in data.splitlines():
            if not line.strip():
                continue
            try:
                if len(line) > 2048:
                    raise ValueError
                row = json.loads(line)
                if not isinstance(row, dict) or not isinstance(row.get("event"), str):
                    raise ValueError
                if row["event"] == "session":
                    run = None
                    if (row.get("app") != "Kilogram" or row.get("format") != 1
                            or not isinstance(row.get("run"), str) or not HEX.fullmatch(row["run"])):
                        raise ValueError
                    run = row["run"]
                    runs[run][0] = row
                    continue
                seq = number(row, "seq")
                if not run or row.get("run") != run or not seq:
                    raise ValueError
                if seq in runs[run]:
                    counts["duplicate_rows" if row == runs[run][seq] else "conflicting_rows"] += 1
                    continue
                runs[run][seq] = row
            except (ValueError, RecursionError):
                counts["invalid_rows"] += 1
    return runs.values()


def distribution(values):
    values.sort()
    size = len(values)
    return {"n": size, "median": values[(size - 1) // 2],
            "p95": values[(95 * size - 1) // 100], "max": values[-1]}


def summarize(paths):
    counts, events, failures = Counter(), Counter(), Counter()
    samples = defaultdict(list)
    trials_by = defaultdict(Counter)
    for rows in read(paths, counts):
        counts["sessions"] += 1
        counts["missing_sequences"] += max(rows) + 1 - len(rows)
        counts["dropped"] += sum(number(r, "dropped") for r in rows.values())
        last = rows[max(rows)]
        if last["event"] != "exit":
            counts["sessions_without_exit"] += 1
        elif last.get("success") is True:
            counts["clean_exits"] += 1
        else:
            counts["failed_exits"] += 1
        route, began, outage, trials = {}, {}, {}, defaultdict(list)
        for seq in sorted(rows):
            row = rows[seq]
            ev = row["event"]
            if ev in EVENTS:
                events[ev] += 1
            if ev == "push_leg" and number(row, "answered"):
                leg = "backup" if number(row, "backup") else "primary"
                counts["push_answer_" + leg] += 1
            if ev == "relay_health":
                # This is an endpoint snapshot. Repeated samples overlap.
                counts["max_relay_ping_timeouts_on_one_endpoint"] = max(
                    counts["max_relay_ping_timeouts_on_one_endpoint"], number(row, "ping_timeouts")
                )
            if ev in ("exchange_timeout", "exchange_error", "exchange_refused"):
                stage = number(row, "stage")
                failures[STAGES[stage] if stage < len(STAGES) else "unknown"] += 1
            if ev == "exchange_reply":
                op = number(row, "op")
                if 1 <= op <= 3:
                    samples[("", "pair_reply", "hello_reply", "push_reply")[op]].append(number(row, "duration_ms"))
            now = number(row, "core_ms")
            if ev == "close_begin":
                for kind, since in route.values():
                    counts[kind + "_observed_ms"] += max(0, now - since)
                route.clear()
                continue
            peer = row.get("peer")
            if not isinstance(peer, str) or not HEX.fullmatch(peer):
                continue
            trial = number(row, "trial")
            if trial:
                trials[peer, trial].append(row)
                continue
            if ev in ("ipv4_local", "ipv4_public", "ipv6_global", "ipv6_local", "via_relay"):
                region = number(row, "region")
                suffix = "_" + REGION[region] if ev == "via_relay" and region < len(REGION) else ""
                samples[ev + suffix + "_rtt"].append(number(row, "rtt_ms"))
            if ev not in ROUTES | INACTIVE | {"idle_release", "end_idle", "probe_parked"}:
                continue
            previous = route.pop(peer, None)
            if previous:
                kind, since = previous
                counts[kind + "_observed_ms"] += max(0, now - since)
            if ev in ("idle_release", "end_idle", "probe_parked"):
                outage.pop(peer, None)
                began.pop(peer, None)
            elif ev in INACTIVE:
                if previous:
                    outage[peer] = now
                if ev == "route_connecting":
                    began.setdefault(peer, now)
            else:
                if peer in outage:
                    samples["route_recovery"].append(max(0, now - outage.pop(peer)))
                if peer in began:
                    samples["connection"].append(max(0, now - began.pop(peer)))
                if ev == "route_direct" and previous and previous[0] == "route_relay":
                    samples["relay_to_direct"].append(max(0, now - previous[1]))
                route[peer] = (ev, now)
        counts["outages_without_recovery_in_log"] += len(outage)
        counts["connections_without_route_in_log"] += len(began)
        for records in trials.values():
            seen = {r["event"] for r in records}
            if "trial" not in seen:
                counts["trials_without_start"] += 1
                continue
            counts["relay_trials"] += 1
            if "fresh_bound" not in seen:
                counts["trials_without_new_socket"] += 1
                # Both ends can miss each other on a live relay. Neither
                # a late offer nor an ordinary QNT upgrade is a UDP failure.
                if "fresh_deadline" in seen:
                    counts["deadline_before_socket"] += 1
                elif "fresh_failed" in seen:
                    counts["failed_before_socket"] += 1
                continue
            counts["fresh_trials"] += 1
            if "fresh_confirmed" in seen:
                result = "confirmed_reversed" if "fresh_order_reversed" in seen else "confirmed_first"
            elif {"fresh_failed", "fresh_deadline"} & seen:
                result = "fresh_failed"
            else:
                result = "fresh_cancelled_or_incomplete"
            counts[result] += 1
            start = next(r for r in records if r["event"] == "trial")
            role = "server" if number(start, "server") else "client"
            trials_by["parent_" + role][result] += 1
            if "fresh_order_reused" in seen:
                trials_by["remembered_order"][result] += 1
            # Use only the first order's observations. A reversal gets a
            # different UDP socket, so its port preservation can differ.
            for record in records:
                tag = record["event"]
                if tag == "fresh_order_reversed":
                    break
                if tag == "network":
                    variant = number(record, "varies4", 2)
                    mapping = ("stable", "varies", "unknown")[min(2, variant)]
                    trials_by["reported_mapping_" + mapping][result] += 1
                    break
            for record in records:
                tag = record["event"]
                if tag == "fresh_order_reversed":
                    break
                if tag in {"fresh_translated", "fresh_preserved"}:
                    trials_by[tag][result] += 1
                if tag in {"fresh_first_tx", "fresh_start_received"}:
                    trials_by["started_first" if tag == "fresh_first_tx" else "started_second"][result] += 1
                    break
    return {"counts": counts, "events": events, "failed_exchange_stages": failures,
            "fresh_outcomes_by_dimension": trials_by,
            "timings_ms": {name: distribution(v) for name, v in samples.items()}}


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("logs", type=Path, nargs="+")
    result = summarize(parser.parse_args().logs)
    print(json.dumps(result, indent=2, sort_keys=True))
    raise SystemExit(0 if result["counts"]["sessions"] else 1)
