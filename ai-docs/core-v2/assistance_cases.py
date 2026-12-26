"""Executable design checks, not a network, clock or persistent implementation."""
from collections import deque
from dataclasses import dataclass

KIB = 1024
MIB = KIB * KIB
HOUR = 3600
DAY = HOUR * 24
WEEK = DAY * 7
WINDOWS = (HOUR, DAY, WEEK)


@dataclass(frozen=True)
class Limits:
    caps: tuple[int, int, int]
    burst: int


PC = Limits((64 * MIB, 1024 * MIB, 6144 * MIB), 2 * MIB)
PHONE = Limits((8 * MIB, 64 * MIB, 384 * MIB), 256 * KIB)


class Budget:
    """Exact windows on immediate charges at monotonic times in seconds.

    Outstanding reservations, persistence and transport overhead are outside
    this oracle. A product counter must retain reservations until settled.
    """

    def __init__(self, limits, smooth=True):
        # The model expects three strictly increasing, effective caps.
        if not 0 < limits.burst < limits.caps[0] < limits.caps[1] < limits.caps[2]:
            raise ValueError("invalid limits")
        self.limits = limits
        self.windows = [deque() for _ in WINDOWS]
        self.used = [0] * len(WINDOWS)
        self.time = 0
        # Each bucket protects a different time scale. Set aside burst room:
        # burst + replenishment over the whole window must not exceed its cap.
        self.bursts = (limits.burst, *limits.caps[:2]) if smooth else ()
        self.credit = [b * w for b, w in zip(self.bursts, WINDOWS)]

    def available(self, now):
        if now < self.time:
            raise ValueError("clock moved backwards")
        for i, burst in enumerate(self.bursts):
            rate = self.limits.caps[i] - burst
            self.credit[i] = min(burst * WINDOWS[i], self.credit[i] + (now - self.time) * rate)
        self.time = now
        for i, (q, width) in enumerate(zip(self.windows, WINDOWS)):
            while q and q[0][0] <= now - width:
                self.used[i] -= q.popleft()[1]
        left = [cap - cost for cost, cap in zip(self.used, self.limits.caps)]
        left.extend(c // w for c, w in zip(self.credit, WINDOWS))
        return min(left)

    def spend(self, now, incoming, outgoing):
        size = incoming + outgoing
        if min(incoming, outgoing) < 0 or size <= 0 or size > self.available(now):
            return False
        for i, q in enumerate(self.windows):
            q.append((now, size))
            self.used[i] += size
        for i in range(len(self.credit)):
            self.credit[i] -= size * WINDOWS[i]
        return True


@dataclass(frozen=True)
class Helper:
    name: str
    mobile: bool = False
    enabled: bool = True
    unmetered: bool = True
    wifi: bool = True
    charging: bool = True
    can_run: bool = True
    cool: bool = True
    spare: int = 1

    def eligible(self):
        # spare includes route, rate, volume and local load checks
        return (self.enabled and self.unmetered and self.can_run and self.cool
                and self.spare > 0 and (not self.mobile or (self.wifi and self.charging)))


def select(nodes):
    # For equivalent reachable routes. No need to solicit a phone if a PC fits.
    return min((x for x in nodes if x.eligible()),
               key=lambda x: (x.mobile, -x.spare), default=None)


@dataclass(frozen=True)
class Replica:
    key: str
    size: int
    expires: int
    promised: bool = False


class Cache:
    """Local admission order, one quota, no device's personal archive here."""

    def __init__(self, capacity):
        self.capacity = capacity
        self.items = {}

    def admit(self, now, new):
        if not 0 < new.size <= self.capacity or new.expires <= now:
            return False
        live = {k: v for k, v in self.items.items() if v.expires > now}
        if new.key in live:
            return live[new.key] == new  # never refresh age on duplicate
        needed = new.size + sum(x.size for x in live.values()) - self.capacity
        for key in list(live):
            if needed <= 0:
                break
            if not live[key].promised:
                needed -= live.pop(key).size
        if needed > 0:
            return False  # leave all live copies intact if the plan cannot fit
        live[new.key] = new
        self.items = live
        return True


def missing(source, target, *, linked, allowed):
    # Already verified synthetic event IDs for one scope, no real authorization.
    # An explicit local deletion wins over an older copy from the sibling.
    if not linked or not allowed:
        raise PermissionError
    return [key for key in source if key not in target]


def transfer_one(source, target, via, budget, now, *, linked, allowed):
    # Model one durable batch over a relay. Caller already excluded a direct
    # path. Each example row counts as 64 KiB in and 64 KiB out at the relay.
    delta = missing(source, target, linked=linked, allowed=allowed)
    if not delta or select(via) is None:
        return None
    if not budget.spend(now, 64 * KIB, 64 * KIB):
        return None
    target[delta[0]] = "saved"
    return delta[0]


def check_budget(limits):
    # Isolate each cap under sustained demand, including exact release times.
    quota = Budget(limits)
    assert not quota.spend(0, limits.burst, 1)
    assert quota.spend(0, limits.burst // 2, limits.burst // 2)
    assert not quota.spend(0, 0, 1)
    assert quota.available(30) == (limits.caps[0] - limits.burst) // 120
    assert quota.spend(30, 0, quota.available(30))
    try:
        quota.available(0)
    except ValueError:
        pass
    else:
        raise AssertionError("clock rollback accepted")

    # No extra allowance across a calendar day or hour boundary.
    rollover = Budget(limits, smooth=False)
    assert rollover.spend(DAY - 1, 0, limits.caps[0])
    assert not rollover.spend(DAY, 1, 0)
    assert not rollover.spend(DAY + HOUR - 2, 1, 0)
    assert rollover.spend(DAY + HOUR - 1, 1, 0)

    # Hard stops even if pacing is disabled. Drive one charge per hour.
    quota = Budget(limits, smooth=False)
    totals = []
    for t in range(0, WEEK, HOUR):
        grant = quota.available(t)
        if grant:
            assert quota.spend(t, 0, grant)
        assert all(0 <= n <= c for n, c in zip(quota.used, limits.caps))
        if t + HOUR in WINDOWS:
            totals.append(quota.used[WINDOWS.index(t + HOUR)])
    assert tuple(totals) == limits.caps
    assert not quota.spend(WEEK - 1, 0, 1)
    assert quota.available(WEEK) == limits.caps[0]
    assert quota.spend(WEEK, limits.caps[0], 0)
    return [n // MIB for n in totals]


def daily(limits, smooth):
    quota = Budget(limits, smooth=smooth)
    # Simulated demand every minute, no real timer or background loop.
    days = [0] * 7
    for t in range(0, WEEK, 60):
        grant = quota.available(t)
        if grant:
            assert quota.spend(t, 0, grant)
            days[t // DAY] += grant
        assert all(0 <= n <= c for n, c in zip(quota.used, limits.caps))
    return days


def main():
    if not __debug__:
        raise RuntimeError("Run without -O so the checks are active")
    from dataclasses import replace

    print("rolling hour/day/week MiB", check_budget(PC), check_budget(PHONE))
    for limits in (PC, PHONE):
        hard = daily(limits, False)
        paced = daily(limits, True)
        assert not hard[-1] and min(paced) > 0
        assert sum(paced) <= limits.caps[-1]
        print("paced MiB/day", [round(n / MIB, 2) for n in paced])
    phone = Helper("phone", mobile=True, spare=10)
    pc = Helper("pc")
    assert select([phone, pc]) == pc
    assert select([replace(pc, spare=0), phone]) == phone
    for condition in ("enabled", "unmetered", "wifi", "charging", "cool", "can_run"):
        assert select([replace(phone, **{condition: False})]) is None

    cache = Cache(10 * MIB)
    lease = Replica("promised", 4 * MIB, 30, True)
    old = Replica("old", 3 * MIB, 60)
    recent = Replica("recent", 3 * MIB, 60)
    for t, item in enumerate((lease, old, recent)):
        assert cache.admit(t, item)
    assert cache.admit(3, old)
    assert not cache.admit(4, replace(old, expires=90))
    assert not cache.admit(4, Replica('oversized', 11 * MIB, 60))
    assert not cache.admit(5, Replica("too-big", 7 * MIB, 40))
    assert list(cache.items) == ["promised", "old", "recent"]
    assert cache.admit(6, Replica("new", 3 * MIB, 60))
    assert list(cache.items) == ["promised", "recent", "new"]
    assert cache.admit(30, Replica("fresh", 4 * MIB, 60))
    assert list(cache.items) == ["recent", "new", "fresh"]

    # Both owners decline helping strangers. They can still use a third relay.
    a, b = replace(pc, enabled=False), replace(phone, enabled=False)
    assert select([a, b]) is None
    relay = Helper("volunteer")
    assert select([a, b, relay]) == relay
    archive = ("old", "locally-deleted", "fresh")
    target = {"locally-deleted": "tombstone"}
    assert "old" not in cache.items
    delta = missing(archive, target, linked=True, allowed=True)
    assert delta == ["old", "fresh"]
    budget = Budget(PC)
    def step(via, now, linked=True, allowed=True):
        return transfer_one(archive, target, via, budget, now, linked=linked, allowed=allowed)

    assert step([a, b], 0) is None
    assert step([relay], 1) == "old"
    assert step([replace(relay, enabled=False)], 2) is None
    assert budget.used == [128 * KIB] * 3
    for linked, allowed in ((False, True), (True, False)):
        try:
            step([relay], 3, linked, allowed)
        except PermissionError:
            pass
        else:
            raise AssertionError("unauthorized sync")
    assert missing(archive, target, linked=True, allowed=True) == ["fresh"]
    assert step([relay], 4) == "fresh"
    assert step([relay], 5) is None
    assert budget.used == [256 * KIB] * 3
    assert not missing(archive, target, linked=True, allowed=True)
    assert target["locally-deleted"] == "tombstone"
    print("eligibility, retention, private sync plan and restart examples passed")


if __name__ == "__main__":
    main()
