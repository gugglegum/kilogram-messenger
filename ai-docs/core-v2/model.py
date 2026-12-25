"""Executable design checks. No sockets, clocks, files, real accounts or telemetry.

Run with Python 3.10+ and normal assertions. Values are model inputs, not
observations of a device. All storage figures are bytes unless indicated.
"""
from collections import deque
from dataclasses import dataclass, replace
from math import ceil, isclose

KIB = 1024
GIB = 1024**3
ITEM = sum([4, 12, 16, 16, 32, 64, 2, 17])
INDEX = sum([40, 28, 20, 8])
AT_REST = ITEM + INDEX + 112 + 32
FRAME = 96
NATIVE_EXAMPLE = 2986
OLD = [
    (38, 665635, 5750656, 40),
    (38, 632879, 5406592, 39),
    (38, 251773, 3506048, 38),
    (10, 37440, 580736, 10),
]


def stream(n, authors, per_min, size):
    assert 0 < authors <= n and n > 1 and per_min >= 0 and size > 0
    events = authors * per_min / 60
    total = events * (n - 1) * size
    average = total / n
    return events, average * 8 / 1e6, average * 86400 / GIB, total * 8 / 1e9


def pack(arrivals, due=250, max_items=256, max_bytes=65536):
    # One stream, arrivals below one page in the example. No disk latency.
    # A deadline before an arrival is handled even without another packet.
    pending = 0
    first = None
    batches = []
    for t, urgent in arrivals:
        if first is not None and t >= first + due:
            batches.append((first + due, pending))
            first, pending = None, 0
        if not pending:
            first = t
        pending += 1
        if urgent or pending >= max_items or pending * ITEM >= max_bytes:
            batches.append((t, pending))
            first, pending = None, 0
    if pending:
        batches.append((first + due, pending))
    return batches


def grant(down, base, factor, spare, speed, remaining, in_per_out):
    # All rates are bytes/s. remaining is the bidirectional daily allowance
    # divided by the accounting interval, not another outgoing-only quota.
    return min(down * factor + base, spare, speed, remaining / (1 + in_per_out))


def fair_share(caps, demand):
    # Ideal upper bound under global reachability. Real nodes use local signals.
    usable = sum(caps)
    ratio = min(1.0, demand / usable) if usable else 0
    grants = [cap * ratio for cap in caps]
    assert all(0 <= g <= cap for g, cap in zip(grants, caps))
    return grants, max(0, demand - sum(grants))


@dataclass(frozen=True)
class Prefix:
    # A has already durably accepted all originals. B is a single receiving line.
    released: int = 0  # A has persisted this ACK and may forget those envelopes
    observed: int = 0  # A observed an ACK, possibly not saved
    durable: int = 0   # B can read through this point after power loss
    visible: int = 0   # B may temporarily show more
    depends: int = 0   # B's durable reply references this local prefix


def valid(s, n):
    return (0 <= s.released <= s.observed <= s.durable <= s.visible <= n
            and 0 <= s.depends <= s.durable)


def next_steps(s, n):
    # Crashes lose only transient knowledge. A lost ACK causes no transition.
    yield "crash-A", replace(s, observed=s.released)
    yield "crash-B", replace(s, visible=s.durable)
    if s.visible < n:
        yield "receive-next", replace(s, visible=s.visible + 1)
    if s.visible > s.durable:
        yield "flush", replace(s, durable=s.visible)
        yield "outgoing-dependent", replace(s, durable=s.visible, depends=s.visible)
    # After restart or lost reply the same saved prefix can be acknowledged.
    for k in range(s.observed + 1, s.durable + 1):
        yield "ack-or-replay", replace(s, observed=k)
    yield "persist-ack", replace(s, released=s.observed)


def check_replay(n):
    states = {Prefix()}
    todo = deque(states)
    transitions = 0
    while todo:
        s = todo.popleft()
        assert valid(s, n)
        for _, after in next_steps(s, n):
            transitions += 1
            assert valid(after, n)
            assert after.durable >= s.durable and after.released >= s.released
            if after not in states:
                states.add(after)
                todo.append(after)
        # Existence of a path after both crashes, assuming eventual access
        # and no further failures. Reuse actual transition rules.
        t = replace(s, visible=s.durable, observed=s.released)
        while t.visible < n:
            assert t.visible + 1 > t.released
            t = dict(next_steps(t, n))["receive-next"]
        if t.durable < n:
            t = dict(next_steps(t, n))["flush"]
        if t.observed < n:
            t = dict(next_steps(t, n))["ack-or-replay"]
        t = dict(next_steps(t, n))["persist-ack"]
        assert valid(t, n) and t.released == t.durable == n
    # Counterexamples when a rule is removed.
    assert not valid(Prefix(1, 1, 0, 0, 0), n)  # early ACK and receiver crash
    assert not valid(Prefix(0, 0, 0, 1, 1), n)  # durable reply to volatile input
    return len(states), transitions


def main():
    if not __debug__:
        raise RuntimeError("Run without -O so the checks are active")
    assert tuple(map(sum, zip(*OLD))) == (124, 1587727, 15244032, 127)
    assert (ITEM, INDEX, AT_REST) == (163, 96, 403)
    ten = 10 * ITEM + FRAME
    assert ten == 1726 and ten + NATIVE_EXAMPLE == 4712
    print("item/index/rest/ten/ten+state", ITEM, INDEX, AT_REST, ten, ten + NATIVE_EXAMPLE)
    print("example blocks if aligned", ceil(ten / 4096), ceil((ten + NATIVE_EXAMPLE) / 4096))
    assert pack([]) == []
    assert pack([(0, False)]) == [(250, 1)]
    assert pack([(t, False) for t in range(0, 100, 10)]) == [(250, 10)]
    assert pack([(0, False), (50, True)]) == [(50, 2)]
    assert pack([(0, False), (249, False), (251, False)]) == [(250, 2), (501, 1)]
    print("N events/s down-Mbit/s down-GiB/day aggregate-Gbit/s")
    for n in (1000, 10000, 100000, 300000):
        print(n, *(round(x, 4) for x in stream(n, n, 2, 512)))
    print("100000 with 100 authors", stream(100000, 100, 2, 512))
    print("100000 average archive GiB/day", stream(100000, 100000, 2, AT_REST)[2])
    print("fraction minimum target")
    for f in (0.8, 0.6, 0.5, 0.3, 0.1):
        print(f, round(1.2 / f, 3), round(1.2 / (0.8 * f), 3))
    assert isclose(GIB * 8 / 86400 / 1000, 99.420539, abs_tol=0.001)
    assert grant(0, 4000, 3, 10000, 250000, 100000, 1) == 4000
    assert grant(9000, 4000, 3, 0, 250000, 100000, 1) == 0
    for authors in (100, 1000):
        down = stream(100000, authors, 2, 512)[2] * GIB / 86400
        # Evenly spread demand. No voluntary base. Half of users help.
        cap = grant(down, 0, 3, 1e6, 250000, GIB / 86400, 1)
        enough = 0.5 * cap * 0.8 >= 1.2 * down
        assert enough == (authors == 100)
        print("authors/eligible-Bps/enough", authors, round(cap, 3), enough)
    # Three eligible nodes, one opted out. Off-topic volunteers may help.
    assigned, deficit = fair_share([100, 200, 300, 0], 480)
    assert assigned == [80, 160, 240, 0] and deficit == 0
    assert fair_share([0, 0], 480)[1] == 480
    assert fair_share([100, 200, 0, 0], 480)[1] == 180
    print("replay prefixes/states/transitions", 6, *check_replay(6))
    print("design checks passed")


if __name__ == "__main__":
    main()
