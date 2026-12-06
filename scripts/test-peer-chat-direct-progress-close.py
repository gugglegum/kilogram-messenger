"""Exercise Direct send and ordinary close on disposable background profiles."""

import argparse
from pathlib import Path
import runpy


HERE = Path(__file__).resolve().parent
RECOVERY = runpy.run_path(str(HERE / "test-peer-chat-file-recovery.py"))
Fixture, SCOPED, ROOMS = (RECOVERY[key] for key in ("Fixture", "SCOPED", "ROOMS"))


def join(a, b):
    a.select("B")
    b.select("A")
    a.live("B")
    b.live("A")


def send_rows(author, recipient, series, count, evidence, *, wait_receiver, replace_first=False):
    rows = []
    context = author.inspect()["selected"]
    for index in range(count):
        text = f"Сообщение {series} {index:03d}"
        if index == 0 and replace_first:
            author.click("composer")
            editor = author.ready_widget("composer")
            sequence = author.command("text", widget="composer", id=editor["id"], text=text, replace=True)
            author.until(lambda event: event["kind"] == "frame" and event["seq"] == sequence)
        else:
            ROOMS.stage_load_message(author, text, evidence / "input-retries.jsonl")
        button = SCOPED["ready_scope_send"](author, context, text)
        pointer = author.command("click", widget="send", id=button["id"])
        author.until(lambda event: event["kind"] == "frame" and event["seq"] == pointer)
        if wait_receiver:
            incoming = SCOPED["text_row"](recipient, text)
            admission = {**incoming, "context": context}
        else:
            def readback(view):
                queued = next((item for item in view["pending"] if item["text"] == text
                               and item["state"] in ("Queued", "Materialized", "Delivered")), None)
                if queued:
                    return queued
                canonical = next((item for item in view["history"] if not item["incoming"]
                                  and item["text"] == text), None)
                return {**canonical, "context": context} if canonical else None
            admission = readback(author.wait(readback, 40))
        row = SCOPED["sent_original"](author, admission)
        rows.append(dict(pointer=pointer, event=row["event_id"], request=row["request_id"],
                         ordinal=row["ordinal"], text=row["text"]))
    assert len({row["event"] for row in rows}) == len({row["request"] for row in rows}) == count
    assert all(next_row["ordinal"] == row["ordinal"] + 1 for row, next_row in zip(rows, rows[1:]))
    return rows


def history_pair(sender, receiver, sent):
    for window, incoming in ((sender, False), (receiver, True)):
        wanted = {row["event"] for row in sent}
        # After reopen the GUI can hold only an initial page. Read normal
        # history pages to the sealed end before deciding a row is absent.
        actual = [row for row in window.history() if row["event_id"] in wanted]
        by_id = {row["event_id"]: row for row in actual}
        assert len(actual) == len(by_id) == len(sent)
        for expected in sent:
            row = by_id[expected["event"]]
            assert (row["request_id"], row["ordinal"], row["text"], row["incoming"]) == (
                expected["request"], expected["ordinal"], expected["text"], incoming)


def run(fixture):
    a, b = (fixture.start(name) for name in ("A-first", "B-first"))
    SCOPED["fresh_pair"](a, b, "B", "A")
    join(a, b)
    stress_close = fixture.options.close_stage
    outbound = send_rows(a, b, "A", 56 if stress_close else 160, fixture.out, wait_receiver=False)
    assert outbound[0]["ordinal"] < 126
    if not stress_close:
        assert outbound[-1]["ordinal"] > 126
    history_pair(a, b, outbound)
    fixture.results["outbound"] = outbound
    fixture.checkpoint()
    if stress_close:
        a.close()
        b.close()
        a, b = (fixture.start(name) for name in ("A-second", "B-second"))
        join(a, b)
    a_context, b_context = a.inspect()["selected"], b.inspect()["selected"]
    stored = lambda view, context, text: next((draft for draft in view["drafts"]
        if draft["context"] == context and draft["text"] == text and draft["saved"]), None)
    a_draft = "Сохранённый черновик A при закрытии"
    a.text("composer", a_draft)
    a.wait(lambda v: stored(v, a_context, a_draft), 40)
    reverse = send_rows(b, a, "B", 57 if stress_close else 4, fixture.out, wait_receiver=True)
    fixture.results["reverse"] = reverse
    # Save the other draft while its peer and the normal send presenter
    # are still live. Close A first, then B, through their ordinary actions.
    b_draft = "Сохранённый черновик B при закрытии"
    b.text("composer", b_draft)
    b.wait(lambda v: stored(v, b_context, b_draft), 40)
    fixture.checkpoint()
    a.close()
    b.close()
    a, b = (fixture.start(name) for name in ("A-reopened", "B-reopened"))
    join(a, b)
    assert a.inspect()["selected"] == a_context and b.inspect()["selected"] == b_context
    history_pair(a, b, outbound)
    history_pair(b, a, reverse)
    fixture.results["drafts"] = [stored(w.wait(lambda v: stored(v, context, text), 40), context, text)
                                 for w, context, text in ((a, a_context, a_draft), (b, b_context, b_draft))]
    # Keep both draft witnesses. A new original from the same lane follows
    # an explicit change of the saved text, then the normal Send gesture.
    successor = send_rows(a, b, "после переоткрытия", 1, fixture.out, wait_receiver=True, replace_first=True)
    assert successor[0]["ordinal"] == outbound[-1]["ordinal"] + 1
    history_pair(a, b, successor)
    assert stored(b.inspect(), b_context, b_draft) == fixture.results["drafts"][1]
    fixture.results["successor"] = successor
    fixture.results["readback"] = dict(outgoing=len(outbound), reverse=len(reverse), exact_both=True)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--exe", type=Path, required=True)
    parser.add_argument("--evidence", type=Path, required=True)
    parser.add_argument("--seconds", type=int, required=True)
    parser.add_argument("--background", action="store_true", required=True)
    parser.add_argument("--close-stage", action="store_true")
    fixture = Fixture(parser.parse_args())
    fixture.report = "direct-progress-close-result.json"
    primary = None
    try:
        run(fixture)
    except BaseException as error:
        primary = repr(error)
        raise
    finally:
        cleanup = []
        for window in reversed(fixture.windows):
            if not window.closed:
                try:
                    window.close()
                except Exception as error:
                    cleanup.append((window.name, repr(error)))
        fixture.results.update(primary=primary, cleanup_errors=cleanup,
            closures={window.name: window.closure for window in fixture.windows}, passed=primary is None and not cleanup)
        fixture.checkpoint()
        if primary is None:
            assert not cleanup, cleanup


if __name__ == "__main__":
    main()
