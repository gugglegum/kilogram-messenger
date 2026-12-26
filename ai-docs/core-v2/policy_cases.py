"""Executable examples for core v2 policy. No I/O, signatures or transport.

Keys stand for verified events in one generation. Explicit targets stand for
an exact snapshot, not an instruction to scan a whole archive in production.
"""
from dataclasses import dataclass, field
from itertools import product


@dataclass(frozen=True)
class Request:
    scope: str
    actor: str
    operation: int
    targets: tuple[str, ...]


@dataclass
class Copy:
    author: str
    text: str | None
    status: str = "visible"
    previous: list[str] = field(default_factory=list)
    edited: bool = False
    withdrawn: bool = False

    def edit(self, text, keep_versions=False):
        if self.withdrawn or self.status != "visible":
            raise ValueError("unavailable")
        if keep_versions:
            self.previous.append(self.text)
        self.text, self.edited = text, True

    def remove(self):
        self.text = None
        self.previous.clear()
        self.status = "deleted"

    def restore(self):
        if self.status != "hidden":
            raise ValueError("not hidden")
        self.status = "local"


class History:
    def __init__(self, kind, scope):
        self.kind, self.scope = kind, scope
        self.rows = {}
        self.applied = {}
        self.default = "delete"
        self.override = None

    def apply(self, request, *, peer=None, can_remove_post=False):
        # The caller binds the peer or administrator to this exact operation.
        if request.scope != self.scope or not request.targets:
            raise ValueError("wrong scope or empty selection")
        key = (request.actor, request.operation)
        if key in self.applied:
            if self.applied[key] != request:
                raise ValueError("conflicting replay")
            return
        rows = [self.rows[event] for event in request.targets]
        allowed = (
            (self.kind == "direct" and peer is not None and request.actor == peer)
            or (self.kind == "group" and all(row.author == request.actor for row in rows))
            or (self.kind == "channel" and can_remove_post)
        )
        mode = self.default if self.override is None else self.override
        if not allowed or mode not in ("delete", "hide", "keep"):
            raise ValueError("not authorized or unknown policy")
        for row in rows:
            if self.kind != "direct":
                row.withdrawn = True
            if row.status == "deleted":
                continue
            if mode == "delete":
                row.remove()
            elif mode == "hide":
                row.status = "hidden"
            else:
                row.status = "local"
        self.applied[key] = request


def reject(action):
    try:
        action()
    except ValueError:
        return
    raise AssertionError("unexpected acceptance")


def copy_rules():
    count = 0
    outcomes = {"delete": "deleted", "hide": "hidden", "keep": "local"}
    for kind, default, override in product(
            ("direct", "group", "channel"), outcomes, (None, *outcomes)):
        h = History(kind, "room")
        h.default, h.override = default, override
        row = h.rows["first"] = Copy("A", "v1")
        row.edit("v2")
        assert row.edited and not row.previous
        row.edit("v3", keep_versions=True)
        assert row.previous == ["v2"]
        actor = "A" if kind == "group" else "B"
        req = Request(h.scope, actor, 1, ("first",))
        h.apply(req, peer="B", can_remove_post=kind == "channel")
        expected = outcomes[override or default]
        assert row.status == expected and row.withdrawn == (kind != "direct")
        if expected == "deleted":
            assert row.text is None and not row.previous
        else:
            assert row.text == "v3" and row.previous == ["v2"]
        if expected == "hidden":
            row.restore()
            assert row.status == "local"
        before = (row.status, row.text, row.withdrawn)
        h.override = "delete" if expected != "deleted" else "keep"
        h.apply(req, peer="B", can_remove_post=kind == "channel")
        assert before == (row.status, row.text, row.withdrawn)
        count += 1
    return count


def boundaries():
    h = History("direct", "chat")
    h.rows["a"] = Copy("A", "mine")
    h.rows["b"] = Copy("B", "theirs")
    entire = Request(h.scope, "B", 1, tuple(h.rows))
    h.rows["c"] = Copy("B", "arrived after confirmation")
    reject(lambda: h.apply(entire, peer="X"))
    h.apply(entire, peer="B")
    assert [row.status for row in h.rows.values()] == ["deleted", "deleted", "visible"]
    reject(lambda: h.apply(Request("chat", "B", 1, ("c",)), peer="B"))
    reject(lambda: h.apply(Request("other", "B", 2, ("c",)), peer="B"))
    assert h.rows["c"].text == "arrived after confirmation"
    for kind in ("group", "channel"):
        h = History(kind, "room")
        h.rows["a"] = Copy("A", "a")
        h.rows["b"] = Copy("B", "b")
        reject(lambda: h.apply(Request("room", "A", 1, ("a", "b"))))
        assert all(row.status == "visible" for row in h.rows.values())


def volatile_case():
    # Assume cancellation has been verified at resume. No assertion here
    # about implementing a safe session transition over the skipped ordinal.
    from copy import deepcopy

    for saved in (False, True):
        for when in ("never", "before-crash", "after-crash"):
            revoked = when != "never"
            live = History("direct", "chat")
            live.override = "keep"
            disk = deepcopy(live)
            live.rows["last"] = Copy("A", "seen")
            if saved:
                disk = deepcopy(live)
            if when == "before-crash":
                live.apply(Request("chat", "A", 1, ("last",)), peer="A")
                assert live.rows["last"].text == "seen"
            # Drop live RAM. Only a source that still serves the message can
            # replace an unflushed copy. A retained local copy stays readable.
            restored = deepcopy(disk)
            if "last" not in restored.rows and not revoked:
                restored.rows["last"] = Copy("A", "seen")
            if revoked and "last" in restored.rows:
                restored.apply(Request("chat", "A", 1, ("last",)), peer="A")
            assert ("last" in restored.rows) == (saved or not revoked)
            if "last" in restored.rows:
                assert restored.rows["last"].text == "seen"


if __name__ == "__main__":
    if not __debug__:
        raise RuntimeError("Run without -O so the checks are active")
    assert copy_rules() == 36
    boundaries()
    volatile_case()
    print("36 copy policies, 6 crash cases, versions, replay, history cut and permissions passed")
