"""Policy examples for requested community and two-party history. No network or cryptography.

Inputs stand for decisions already verified for a particular request, including
an exact current view of revisions and withdrawals. Model IDs are symbolic.
"""
from dataclasses import dataclass, replace

from assistance_cases import Budget, KIB, MIB, PC, PHONE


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
    sharing: bool = True   # effective policy, including any opt-out for this chat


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

    def __init__(self, budget, cap=None, *, enabled=True, mobile=True):
        self.budget = budget
        self.cap = (0 if mobile else 64 * MIB) if cap is None else cap
        self.enabled = enabled
        self.pending = None

    def stage(self, request, size, now, free):
        # free already excludes personal data, fresh reserve and promises.
        if (request.audience != "public" or not self.enabled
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
        if not self.enabled or self.cap <= 0 or not permission or now >= request.expires:
            self.pending = None
            return False
        if not self.budget.spend(now, 0, self.pending[1]):
            return False
        self.pending = None
        return True


@dataclass(frozen=True)
class Link:
    chat: str
    prior: int
    original_peer: str
    holder: str
    archived_pair: tuple[str, str]
    successor: str
    both_committed: bool
    current: bool
    sharing: bool = True
    files: bool = True


@dataclass(frozen=True)
class Row:
    chat: str
    generation: int
    event: str
    author: str
    version: str
    file: str | None = None  # verified file descriptor, not file contents


def recover(r, link, view, row, now, budget, *, cleared=(), file=None, verified=()):
    # This route is distinct from a community request. The caller supplies
    # a verified predecessor link and the current set of exportable rows.
    if not (link.both_committed and link.current and link.sharing and view.sharing
            and link.archived_pair == (link.original_peer, link.holder)
            and view.authority_current and view.serving_allowed and view.requester_active
            and now < r.expires and r.audience == view.audience == "direct"
            and r.room == link.chat == view.room == row.chat
            and r.recipient == link.successor == view.recipient
            and row.generation == link.prior and row.author in (link.original_peer, link.holder)
            and r.event == row.event and row.event in view.allowed
            and r.version == row.version == view.current.get(row.event)
            and row.event not in cleared):
        return None
    if file is None:
        return row if budget.spend(now, 0, KIB) else None
    # One requested chunk, after rechecking the same row and recipient.
    if link.files and row.file == file and (row, file) in verified:
        return file if budget.spend(now, 0, 64 * KIB) else None
    return None


def direct_examples():
    link = Link("AB", 7, "A", "B", ("A", "B"), "A-new", True, True)
    row = Row("AB", 7, "1", "A", "v3", "photo")
    other = Row("AB", 7, "2", "B", "v1")
    view = View("AB", "direct", "A-new", {"1": "v3", "2": "v1"}, frozenset({"1", "2"}))
    r = Request("AB", "direct", "A-new", "1", "v3", 60)
    verified = {(row, "photo")}
    budget = Budget(PC)
    assert not Transit(Budget(PC), mobile=False).stage(r, KIB, 0, KIB)
    assert not offer(r, view, {("AB", "direct", "1", "v3")}, 0, budget, KIB)
    for wrong in (replace(link, chat="another"), replace(link, prior=8),
                  replace(link, both_committed=False), replace(link, current=False),
                  replace(link, archived_pair=("A", "C")),
                  replace(link, successor="A-old"), replace(link, sharing=False)):
        assert recover(r, wrong, view, row, 0, budget) is None
    assert recover(replace(r, recipient="C"), link, view, row, 0, budget) is None
    assert recover(r, link, replace(view, current={}), row, 0, budget) is None
    assert recover(r, link, view, row, r.expires, budget) is None
    assert recover(r, link, replace(view, requester_active=False), row, 0, budget) is None
    assert recover(r, link, view, row, 0, budget, cleared={"1"}) is None
    assert recover(r, link, view, replace(row, author="C"), 0, budget) is None
    assert budget.used == [0] * 3

    # Both original directions are retained. The card needs no local file.
    assert recover(r, replace(link, files=False), view, row, 1, budget) == row
    assert recover(replace(r, event="2", version="v1"), link, view, other, 1, budget) == other
    for invalid in (dict(file="photo"), dict(file="other", verified=verified)):
        assert recover(r, link, view, row, 2, budget, **invalid) is None
    for changed in (replace(link, current=False), replace(link, files=False)):
        assert recover(r, changed, view, row, 2, budget, file="photo", verified=verified) is None
    assert budget.used == [2 * KIB] * 3
    assert recover(r, link, view, row, 3, budget, file="photo", verified=verified) == "photo"
    assert budget.used == [66 * KIB] * 3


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
    assert view.sharing
    assert not offer(req, replace(view, sharing=False), archive, 0, source, size)
    sharing = view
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
    source_relay = Transit(source, size, enabled=False)
    assert offer(req, sharing, archive, 0, source, size)
    relay = Transit(Budget(PC), mobile=False)
    assert relay.cap == 64 * MIB and Transit(Budget(PHONE)).cap == 0
    assert not relay.stage(req, size, 0, size)  # private = live only
    assert not authorized(req, replace(sharing, requester_active=False), 1)
    assert not authorized(req, replace(sharing, allowed=frozenset()), 1)
    public = replace(req, room="open", audience="public")
    viewer = replace(sharing, room="open", audience="public", allowed=frozenset(),
                     requester_active=False)
    assert not offer(replace(public, room="room"), replace(viewer, room="room"),
                     archive, 1, source, size)
    assert not source_relay.stage(public, size, 1, size)
    assert not Transit(Budget(PHONE)).stage(public, size, 1, size)
    assert not Transit(Budget(PC), cap=0, mobile=False).stage(public, size, 1, size)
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
        relay = Transit(Budget(PHONE), size)
        assert relay.stage(public, size, 1, size)
        assert not relay.release(public, authorized(public, later, now), now)
        assert relay.pending is None

    assert not offer(public, viewer, archive, 1, source, PHONE.burst)
    assert not offer(public, replace(viewer, sharing=False), archive, 1, source, size)
    assert not offer(public, viewer, archive, 60, source, size)
    direct_examples()
    print("history help: defaults, direct restore, file cards, scope, revocation and budgets passed")


if __name__ == "__main__":
    main()
