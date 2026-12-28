"""Report startup and idle socket counters, including optional second-cycle totals."""
import json
import sys
from pathlib import Path


def intervals(path):
    rows = [json.loads(line) for line in path.read_text(encoding="utf-8-sig").splitlines()]
    samples = [row for row in rows if row["event"] == "idle"]
    if len(samples) not in (7, 13) or not all(row["online"] for row in samples[1:]):
        raise ValueError(f"{path}: incomplete or offline run")
    if any(row.get("skipped") for row in rows):
        raise ValueError(f"{path}: incomplete phase log")
    spans = [("startup", samples[0], samples[1]), ("idle", samples[1], samples[6])]
    if len(samples) == 13:
        spans.extend([("next", samples[6], samples[-1]), ("combined", samples[1], samples[-1])])
    for label, start, end in spans:
        ms = end["at_ms"] - start["at_ms"]
        if abs(ms - {"startup": 30000, "idle": 300000, "next": 360000,
                     "combined": 660000}[label]) > 1000:
            raise ValueError(f"{path}: unexpected interval")
        # TCP already contains relay traffic. STUN replies enter the
        # ordinary UDP receive path, only their sends bypass Iroh counters.
        tcp_out, tcp_in, dns_out, dns_in = (
            y - x for x, y in zip(start["io"], end["io"], strict=True))
        def diff(key):
            return end[key] - start[key]
        udp_out = diff("v4_tx") + diff("v6_tx") + diff("stun_tx")
        udp_in = diff("v4_rx") + diff("v6_rx")
        values = [tcp_out, tcp_in, dns_out, dns_in, udp_out, udp_in]
        if min(values) < 0:
            raise ValueError(f"{path}: counters moved backwards")
        yield dict(interval=label, ms=ms, tcp=tcp_out + tcp_in, dns=dns_out + dns_in,
                   udp=udp_out + udp_in, tx=tcp_out + dns_out + udp_out,
                   rx=tcp_in + dns_in + udp_in, total=sum(values))


if __name__ == "__main__":
    for arg in sys.argv[1:]:
        print(arg, json.dumps(list(intervals(Path(arg)))))
