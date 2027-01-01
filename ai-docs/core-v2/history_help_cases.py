"""Policy examples for requested community and two-party history. No network or cryptography.

Inputs stand for decisions already verified for a particular request, including
an exact current view of revisions and withdrawals. Model IDs are symbolic.
"""
from dataclasses import dataclass, replace

from assistance_cases import Budget, Cache, Helper, KIB, MIB, PC, PHONE, Replica

PC_CACHE = 2048 * MIB
PHONE_CACHE = 128 * MIB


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
        self.cap = (PHONE_CACHE if mobile else PC_CACHE) if cap is None else cap
        self.helper = Helper("relay", mobile=mobile)
        self.enabled = enabled
        self.pending = None

    def stage(self, request, size, now, free):
        # free already excludes personal data, fresh reserve and promises.
        if (request.audience != "public" or not self.enabled or not self.helper.eligible()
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
        if not self.helper.eligible() or not self.budget.spend(now, 0, self.pending[1]):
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


@dataclass(frozen=True)
class Row:
    chat: str
    generation: int
    event: str
    author: str
    version: str
    file: str | None = None  # verified file descriptor, not file contents


@dataclass(frozen=True)
class Restored:
    # Only the current source is authenticated. The old author is a claim.
    row: Row
    source: str
    received_at: int


def merge_restored(archive, item, live, cleared):
    """Local archive projection only. Never apply the row as a live event."""
    row = item.row
    key = (row.chat, row.generation, row.event)
    if key in cleared:
        return "cleared"
    if key in live:
        return "already live" if live[key] == row else "conflict"
    if key in archive:
        return "duplicate" if archive[key].row == row else "conflict"
    archive[key] = item
    return "restored"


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
            and r.version and r.version == row.version == view.current.get(row.event)
            and row.event not in cleared):
        return None
    if file is None:
        return Restored(row, link.holder, now) if budget.spend(now, 0, KIB) else None
    # One requested chunk, after rechecking the same row and recipient.
    if row.file == file and (row, file) in verified:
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
    restored = recover(r, link, view, row, 1, budget)
    incoming = recover(replace(r, event="2", version="v1"), link, view, other, 1, budget)
    assert restored == Restored(row, "B", 1) and incoming == Restored(other, "B", 1)
    key = ("AB", 7, "1")
    archive = {}
    assert merge_restored(archive, restored, {}, {key}) == "cleared"
    assert merge_restored(archive, restored, {key: row}, set()) == "already live"
    assert merge_restored(archive, restored, {key: replace(row, author="B")}, set()) == "conflict"
    assert not archive
    assert merge_restored(archive, restored, {}, set()) == "restored"
    retry = replace(restored, received_at=2)
    assert merge_restored(archive, retry, {}, set()) == "duplicate"
    changed = replace(restored, row=replace(row, version="v4"))
    assert merge_restored(archive, changed, {}, set()) == "conflict"
    assert archive == {key: restored}
    assert merge_restored(archive, incoming, {}, set()) == "restored"
    for invalid in (dict(file="photo"), dict(file="other", verified=verified)):
        assert recover(r, link, view, row, 2, budget, **invalid) is None
    for changed in (replace(link, current=False), replace(link, sharing=False)):
        assert recover(r, changed, view, row, 2, budget, file="photo", verified=verified) is None
    assert budget.used == [2 * KIB] * 3
    assert recover(r, link, view, row, 3, budget, file="photo", verified=verified) == "photo"
    assert budget.used == [66 * KIB] * 3


@dataclass(frozen=True)
class Card:
    row: Row
    parts: int  # from the verified descriptor, each part costs 1 KiB in this example


def plan(page, saved, active, *, all_files=False):
    """One bounded page within a fixed selection. saved holds durable prefixes."""
    if not all_files:
        return []
    return [(card, saved.get(card, 0)) for card in dict.fromkeys(page)
            if card not in active and saved.get(card, 0) < card.parts]


def accept(saved, expected, received, *, allowed, persisted, whole_valid):
    # Symbolic outcomes of the current rights, per-part integrity, final file
    # check and durable commit. A failed operation cannot advance the prefix.
    card, pos = expected
    if (not allowed or received != expected or not persisted
            or not 0 <= pos < card.parts or saved.get(card, 0) != pos
            or (pos + 1 == card.parts and not whole_valid)):
        return False
    saved[card] = pos + 1
    return True


def bulk_examples():
    cards = [Card(Row("AB", 7, str(i), "B", "v1", "f" + str(i)), 1) for i in range(500)]
    cards[0] = replace(cards[0], parts=2)
    saved = {cards[-1]: 1}  # already downloaded individually
    ok = dict(allowed=True, persisted=True, whole_valid=True)
    assert not plan(cards[:16], saved, set())
    first = plan(cards[:16], saved, set(), all_files=True)[0]
    assert plan([cards[0], cards[0]], saved, set(), all_files=True) == [first]
    assert first not in plan(cards[:16], saved, {cards[0]}, all_files=True)
    assert not accept(saved, first, first, **dict(ok, persisted=False))
    assert accept(saved, first, first, **ok)
    saved = saved.copy()  # simulated restart with only the recorded prefix
    assert not accept(saved, first, first, **ok)
    second = plan(cards[:16], saved, set(), all_files=True)[0]
    assert second == (cards[0], 1)
    for wrong in (replace(cards[0].row, version="v2"), replace(cards[0].row, chat="AC"),
                  replace(cards[0].row, generation=8), replace(cards[0].row, file="other")):
        assert not accept(saved, second, (Card(wrong, 2), 1), **ok)
    assert not accept(saved, second, second, **dict(ok, allowed=False))
    assert not accept(saved, second, second, **dict(ok, whole_valid=False))
    assert saved[cards[0]] == 1

    # One action covers all pages. Three unavailable objects do not block
    # others. A later source can supply just the remaining parts.
    missing = {cards[0], cards[17], cards[455]}
    budget = Budget(PC)

    def pending():
        for start in range(0, len(cards), 16):
            yield from plan(cards[start:start + 16], saved, set(), all_files=True)

    for request in pending():
        if request[0] not in missing:
            assert budget.spend(0, 0, KIB)
            assert accept(saved, request, request, **ok)
    assert sum(saved.get(c) == c.parts for c in cards) == 497
    assert budget.used == [496 * KIB] * 3
    retry = list(pending())
    assert retry == [second, (cards[17], 0), (cards[455], 0)]
    assert budget.spend(0, 0, budget.available(0))
    assert not budget.spend(0, 0, KIB)
    assert list(pending()) == retry
    for request in retry:
        assert budget.spend(30, 0, KIB)
        assert accept(saved, request, request, **ok)
    assert not list(pending())
    assert all(saved[c] == c.parts for c in cards)
    print("bulk restore: 497/500, resume 3 missing parts, 500/500, no duplicates")

    # Idealized single helper at saturation, including all three windows.
    # Sample once per virtual minute, plus the second before the lower bound.
    limit = 10 * 3600 + 54 * 60
    helper = Budget(PC)
    remaining = 500 * MIB
    for now in range(0, limit, 60):
        quota = helper.available(now)
        assert 0 < quota < remaining and helper.spend(now, 0, quota)
        remaining -= quota
    assert helper.available(limit - 1) < remaining
    assert helper.spend(limit, 0, remaining)
    print("single PC, 500 MiB: idealized traffic budget allows completion at", limit, "s")


def cache_examples(public, private):
    for mobile, budget, cap in ((False, PC, 2 * 1024**3), (True, PHONE, 128 * 1024**2)):
        relay = Transit(Budget(budget), mobile=mobile)
        assert relay.cap == cap
        # Bytes are counted symbolically, including all reservations and metadata.
        cache = Cache(relay.cap)
        assert not cache.items
        assert not cache.admit(0, Replica("too big", cap + 1, 60))
        assert cache.admit(0, Replica("first", cap - 1, 60))
        assert cache.admit(0, Replica("last", 1, 60))
        assert sum(entry.size for entry in cache.items.values()) == cap
        assert cache.admit(0, Replica("fresh", 2, 60))
        assert set(cache.items) == {"last", "fresh"}
        assert not Transit(Budget(budget), cap=0, mobile=mobile).stage(public, KIB, 0, KIB)
        assert not relay.stage(private, KIB, 0, KIB)
        # Disk capacity does not override the instantaneous traffic budget.
        assert not relay.stage(public, budget.burst + 1, 0, cap)
        assert relay.budget.used == [0] * 3

    phone = Transit(Budget(PHONE))
    ready = phone.helper
    phone.helper = replace(ready, charging=False)
    assert not phone.stage(public, KIB, 0, KIB)
    phone.helper = ready
    assert phone.stage(public, KIB, 1, KIB)
    phone.helper = replace(ready, wifi=False)
    assert not phone.release(public, True, 2) and phone.pending == (public, KIB)
    assert phone.budget.used == [KIB] * 3
    phone.helper = ready
    assert phone.release(public, True, 3) and phone.budget.used == [2 * KIB] * 3
    assert phone.stage(public, KIB, 4, KIB)
    assert not phone.release(public, True, public.expires) and phone.pending is None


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
    assert not relay.stage(req, size, 0, size)  # private = live only
    assert not authorized(req, replace(sharing, requester_active=False), 1)
    assert not authorized(req, replace(sharing, allowed=frozenset()), 1)
    public = replace(req, room="open", audience="public")
    viewer = replace(sharing, room="open", audience="public", allowed=frozenset(),
                     requester_active=False)
    assert not offer(replace(public, room="room"), replace(viewer, room="room"),
                     archive, 1, source, size)
    assert not source_relay.stage(public, size, 1, size)
    cache_examples(public, req)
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
    bulk_examples()
    print("history help: defaults, restore source, duplicates, conflicts, files, scope, revocation and budgets passed")


if __name__ == "__main__":
    main()
