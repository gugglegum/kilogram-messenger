"""Policy examples for requested community history. No network or cryptography.

Inputs stand for decisions already verified for a particular request, including
an exact current view of revisions and withdrawals. Model IDs are symbolic.
"""
from dataclasses import dataclass, replace

from assistance_cases import Budget, KIB, PHONE


@dataclass(frozen=True)
class Request:
    room: str
    audience: str
    recipient: str
    event: str
    version: str
    expires: int


@dataclass(frozen=True)
class View:
    room: str
    audience: str
    recipient: str
    current: dict[str, str]  # absent if withdrawn or no verified current version
    allowed: frozenset[str]  # historical access, separate from current membership
    requester_active: bool = True
    authority_current: bool = True
    serving_allowed: bool = True
    sharing: bool = False   # source opt-in for this room, independent of forwarding


def authorized(r, view, now):
    if (now >= r.expires or not view.authority_current or not view.serving_allowed
            or (r.room, r.audience, r.recipient) != (view.room, view.audience, view.recipient)
            or not r.version or view.current.get(r.event) != r.version):
        return False
    if r.audience == "public":
        return True
    return (r.audience == "private" and view.requester_active and r.event in view.allowed)


def offer(r, view, archive, now, budget, size):
    # archive indexes only verified, externally shareable community records.
    # No lending a mutable archive handle to a requester or a helper.
    return (view.sharing and authorized(r, view, now)
            and (r.room, r.audience, r.event, r.version) in archive
            and budget.spend(now, 0, size))


class Transit:
    """One bounded, dispensable slot. No new right to read an old message."""

    def __init__(self, budget, cap, *, enabled=True, disk=False):
        self.budget = budget
        self.cap = cap
        self.enabled = enabled
        self.disk = disk
        self.pending = None

    def stage(self, request, size, now, free):
        # free already excludes personal data, fresh reserve and promises.
        if (request.audience != "public" or not self.enabled or not self.disk
                or self.pending is not None
                or now >= request.expires or not 0 < size <= min(self.cap, free)):
            return False
        if not self.budget.spend(now, size, 0):
            return False
        self.pending = (request, size)
        return True

    def release(self, request, permission, now):
        # permission represents a fresh external authorization decision.
        # The relay does not receive a room roster or the source's archive.
        if not self.pending or self.pending[0] != request:
            return False
        if not self.enabled or not self.disk or not permission or now >= request.expires:
            self.pending = None
            return False
        if not self.budget.spend(now, 0, self.pending[1]):
            return False
        self.pending = None
        return True


def main():
    if not __debug__:
        raise RuntimeError("Run without -O so the checks are active")
    size = 64 * KIB
    req = Request("room", "private", "reader", "old", "v2", 60)
    view = View("room", "private", "reader", {"old": "v2"}, frozenset({"old"}))
    archive = frozenset({("room", "private", "old", "v1"),
                         ("room", "private", "old", "v2"),
                         ("open", "public", "old", "v2")})
    source = Budget(PHONE)
    assert not offer(req, view, archive, 0, source, size)
    sharing = replace(view, sharing=True)
    for invalid in (replace(sharing, allowed=frozenset()),
                    replace(sharing, requester_active=False),
                    replace(sharing, serving_allowed=False),
                    replace(sharing, authority_current=False),
                    replace(sharing, current={}),
                    replace(sharing, audience="public"),
                    replace(sharing, room="other"),
                    replace(sharing, recipient="other")):
        assert not offer(req, invalid, archive, 0, source, size)
    assert not offer(replace(req, version="v1"), sharing, archive, 0, source, size)
    assert not offer(replace(req, audience="direct"), replace(sharing, audience="direct"),
                     archive, 0, source, size)
    assert not offer(req, sharing, frozenset(), 0, source, size)
    assert source.used == [0] * 3

    # Archive source does not volunteer to relay anyone else's traffic.
    source_relay = Transit(source, size, enabled=False, disk=True)
    assert offer(req, sharing, archive, 0, source, size)
    relay = Transit(Budget(PHONE), size)
    assert not relay.stage(req, size, 0, size)
    relay.disk = True
    assert not relay.stage(req, size, 0, size)  # private = live only
    assert not authorized(req, replace(sharing, requester_active=False), 1)
    assert not authorized(req, replace(sharing, allowed=frozenset()), 1)
    public = replace(req, room="open", audience="public")
    viewer = replace(sharing, room="open", audience="public", allowed=frozenset(),
                     requester_active=False)
    assert not offer(replace(public, room="room"), replace(viewer, room="room"),
                     archive, 1, source, size)
    assert not source_relay.stage(public, size, 1, size)
    assert not Transit(Budget(PHONE), size).stage(public, size, 1, size)
    assert offer(public, viewer, archive, 1, source, size)
    assert not relay.stage(public, size, 1, size - 1)
    assert relay.stage(public, size, 1, size)
    assert not relay.release(replace(public, recipient="other"), True, 1)
    assert relay.release(public, authorized(public, viewer, 2), 2)
    assert not relay.release(public, True, 3)
    assert source.used == [2 * size] * 3 and relay.budget.used == [2 * size] * 3

    # A cached copy is not authority. Recheck before release.
    for later, now in ((replace(viewer, serving_allowed=False), 2),
                       (replace(viewer, current={"old": "v3"}), 2),
                       (replace(viewer, current={}), 2), (viewer, 60)):
        relay = Transit(Budget(PHONE), size, disk=True)
        assert relay.stage(public, size, 1, size)
        assert not relay.release(public, authorized(public, later, now), now)
        assert relay.pending is None

    assert not offer(public, viewer, archive, 1, source, PHONE.burst)
    assert not offer(public, replace(viewer, sharing=False), archive, 1, source, size)
    assert not offer(public, viewer, archive, 60, source, size)
    print("history help: consent, scope, revision, request, expiry, revocation and budgets passed")


if __name__ == "__main__":
    main()
