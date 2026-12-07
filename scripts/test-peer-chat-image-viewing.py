"""Open exact verified file cards through the disposable offscreen desktop."""

import argparse
import hashlib
from pathlib import Path
import random
import runpy
import time

from PIL import Image, __version__ as pillow_version


FORWARD = runpy.run_path(str(Path(__file__).with_name("test-peer-chat-message-forwarding.py")))
FILES, ROOM_FILES, ROOMS, SCOPED, SEARCH, REPLIES, WORKSPACE = (
    FORWARD[name] for name in ("FILES", "ROOM_FILES", "ROOMS", "SCOPED", "SEARCH", "REPLIES", "WORKSPACE")
)
COLORS = ((222, 29, 42), (23, 205, 51), (41, 79, 223), (228, 213, 36))


def pattern(window, name, orientation=1):
    path = FILES.fixture(window, name)
    image = Image.new("RGB", (120, 80))
    for (x, y), color in zip(((0, 0), (60, 0), (0, 40), (60, 40)), COLORS):
        image.paste(color, (x, y, x + 60, y + 40))
    if path.suffix == ".jpg":
        exif = image.getexif()
        exif[274] = orientation
        image.save(path, quality=95, subsampling=0, exif=exif)
    else:
        image.convert("RGBA").save(path)
    return path


def large_pattern(window):
    path = FILES.fixture(window, "изображение-предел.png")
    width, height, detailed_rows = 3072, 1365, 416
    noise = random.Random(9385).randbytes(width * detailed_rows * 3)
    image = Image.new("RGB", (width, height), COLORS[1])
    image.paste(Image.frombytes("RGB", (width, detailed_rows), noise), (0, 0))
    image.save(path, compress_level=1)
    assert 3_900_000 <= path.stat().st_size <= 4 * 1024 * 1024
    return path


def read_pixels(window, tag="image-pixels", colors=None, rotated=False):
    capture = WORKSPACE["snap"](window, [tag, "image-caption", "image-back"])
    render = capture["render"]
    path = window.directory / render["file"]
    pixels = Image.open(path).convert("RGB")
    assert list(pixels.size) == render["size"]
    x0, y0, x1, y1 = capture["widgets"][tag]["rect"]
    samples = [pixels.getpixel((round(x0 + (x1 - x0) * x), round(y0 + (y1 - y0) * y)))
               for x, y in ((.25, .25), (.75, .25), (.25, .75), (.75, .75))]
    if colors is not None:
        tolerance = 12 if rotated else 2
        expected = [colors[i] for i in ((2, 0, 3, 1) if rotated else (0, 1, 2, 3))]
        assert all(max(abs(a - b) for a, b in zip(actual, desired)) <= tolerance
                   for actual, desired in zip(samples, expected)), (samples, expected)
        assert (y1 - y0 > x1 - x0) == rotated
    return dict(capture=capture, corners=samples, capture_sha256=hashlib.sha256(path.read_bytes()).hexdigest())


def open_image(window, event, room=False):
    tag = "image-open:" + event
    if room:
        ROOM_FILES.show_history_control(window, tag)
    else:
        REPLIES["reveal"](window, tag)
    return window.click(tag)


def inspect_image(window, event, *, room=False, rotated=False, zoom=False, escape=False):
    open_image(window, event, room)
    window.ready_widget("image-pixels", 35)
    result = read_pixels(window, colors=COLORS, rotated=rotated)
    if zoom:
        before = result["capture"]["widgets"]["image-pixels"]["rect"]
        window.click("image-larger")
        after = window.ready_widget("image-pixels")["rect"]
        assert (after[2] - after[0]) > (before[2] - before[0]), (before, after)
        window.click("image-fit")
    if escape:
        SEARCH["command"](window, "escape")
    else:
        window.click("image-back")
    window.wait(lambda _: window.widget("image-caption") is None, 15)
    return result


def state(window):
    reading = window.inspect()["reading"]["selected"]
    return {key: reading[key] for key in ("target", "binding", "anchor", "anchor_revision", "exact_count", "overflow")}


def verified_direct(window, row):
    # Keep the ACK-driven copy revision update out of a stable positive gesture.
    # Viewing itself admits verified offline copies without this ACK.
    event = row["event_id"]
    window.wait(lambda view: any(copy["event"] == event and copy["state"] == "verified"
                                 and copy["verification_reported"] for copy in view["files"]), 100)


def receive_file(sender, reader, path):
    row = FILES.receive(sender, reader, FILES.sent_file(sender, path), [], download=False)
    tag = "file-download:" + row["event_id"]
    REPLIES["reveal"](reader, tag)
    reader.click(tag)
    return row


def narrow_reader(fixture, name):
    directory = fixture.out / "B"
    directory.mkdir(exist_ok=True)
    window = ROOMS.DESKTOP.Window(fixture.options.exe, fixture.out, name, fixture.deadline,
                                 directory=directory, extra_env={"KILOGRAM_TEST_IMAGE_NARROW": "1"}, background=True)
    fixture.windows.append(window)
    window.create()
    return window


def exercise(fixture):
    a, b = fixture.start("A-first"), narrow_reader(fixture, "B-first")
    SCOPED["fresh_pair"](a, b, "B", "A")
    a.select("B")
    context = b.select("A")["selected"]
    source = pattern(a, "цветная-карточка.png")
    row = FILES.receive(a, b, FILES.sent_file(a, source), [], download=False)
    event = row["event_id"]
    assert b.widget("image-open:" + event) is None
    assert b.ready_widget("file-download:" + event)
    author = inspect_image(a, event, zoom=True)
    b.click("file-download:" + event)
    verified_direct(b, row)
    b.text("composer", "Черновик сохранён рядом с просмотром")
    before = REPLIES["saved"](b, context, "Черновик сохранён рядом с просмотром", None)
    reading = state(b)
    reader = inspect_image(b, event)
    assert reader["capture"]["render"]["size"][0] < author["capture"]["render"]["size"][0]
    assert REPLIES["saved"](b, context, before["text"], None) == before
    assert state(b) == reading
    result_page = REPLIES["open_search_row"](b, event, source.name)
    search = inspect_image(b, event, escape=True)
    assert b.inspect()["search"]["opened"] == event
    b.click("search-back")
    assert SEARCH["wait_page"](b, "complete") == result_page
    b.click("search-cancel")

    REPLIES["choose"](a, event)
    a_context = a.inspect()["selected"]
    reply_body = "Ответ на цветную карточку"
    a.text("composer", reply_body)
    REPLIES["saved"](a, a_context, reply_body, event)
    a.click("send")
    reply = SCOPED["text_row"](b, reply_body)
    reply_result = []
    REPLIES["open_target"](b, reply["event_id"], event, source.name, "FileCard",
                           on_card=lambda window: reply_result.append(inspect_image(window, event)), settle_position=True)
    assert len(reply_result) == 1 and REPLIES["saved"](b, context, before["text"], None) == before
    destination = FILES.fixture(b, "сохранённое-изображение.png")
    destination.write_bytes(b"previous destination")
    REPLIES["reveal"](b, "file-save:" + event)
    FILES.export(b, row, destination.name)
    b.wait(lambda view: view["file_action"] == "conflict", 35)
    assert destination.read_bytes() == b"previous destination"
    assert b.widget("image-open:" + event) is None
    b.click("file-replace")
    b.wait(lambda view: view["file_action"] == "saved", 60)
    assert inspect_image(b, event)
    fixture.results["direct"] = dict(original=row, author=author, reader=reader, search=search, reply=reply_result[0],
                                     before=before, reading=reading, export=FILES.same_file(source, destination))
    fixture.checkpoint()

    for channel in (False, True):
        room = fixture.create_room(a, b, channel=channel)
        ROOMS.open_group(a, room)
        ROOMS.open_group(b, room)
        source = pattern(a, "поворот-канала.jpg" if channel else "цвета-группы.png", orientation=6)
        sent = ROOM_FILES.send(a, room, ROOM_FILES.ready(a, room, source))
        remote = ROOM_FILES.matching(b, room, sent, "available")
        assert b.widget("image-open:" + sent["id"]) is None
        first = inspect_image(a, sent["id"], room=True, rotated=channel)
        ROOM_FILES.download(b, remote)
        verified = ROOM_FILES.matching(b, room, remote, "verified", 120)
        b.wait(lambda view: (row := ROOM_FILES.file_row(view, room, source.name, sent["id"]))
               and row["file"]["verification_reported"], 105)
        second = inspect_image(b, sent["id"], room=True, rotated=channel)
        fixture.results["rooms"]["channel" if channel else "group"] = dict(sent=sent, receiver=verified,
            sender_pixels=first, receiver_pixels=second, file_sha256=hashlib.sha256(source.read_bytes()).hexdigest())
        fixture.checkpoint()
    a.select("B")
    b.select("A")
    damaged = FILES.fixture(a, "оборванное-изображение.png")
    damaged.write_bytes(b"\x89PNG\r\n\x1a\n")
    problem = receive_file(a, b, damaged)
    verified_direct(b, problem)
    open_image(b, problem["event_id"])
    b.ready_widget("image-error", 35)
    assert b.widget("image-pixels") is None
    error = WORKSPACE["snap"](b, ["image-error", "image-back"])
    b.click("image-back")
    dest = FILES.fixture(b, "обычные-байты.png")
    REPLIES["reveal"](b, "file-save:" + problem["event_id"])
    FILES.export(b, problem, dest.name)
    b.wait(lambda view: view["file_action"] == "saved", 60)
    fixture.results["damaged"] = dict(event=problem["event_id"], error=error, ordinary_export=FILES.same_file(damaged, dest))
    fixture.checkpoint()
    a.close()
    b.close()
    b = narrow_reader(fixture, "B-reopen")
    b.select("A")
    fixture.results["offline"] = inspect_image(b, event)


def load(fixture, browse=None):
    a, b, c, d = (fixture.start(name) for name in ("A-first", "B-first", "C-first", "D-first"))
    SCOPED["fresh_pair"](a, b, "B", "A")
    SCOPED["fresh_pair"](c, d, "D отдельно", "C отдельно для D")
    a.select("B")
    b.select("A")
    c.select("D отдельно")
    d.select("C отдельно для D")
    group = fixture.create_room(a, b, channel=False)
    channel = fixture.create_room(a, b, channel=True)
    a.select("B")
    b.select("A")
    source = large_pattern(b)
    row = receive_file(b, a, source)
    verified_direct(a, row)
    original = row["event_id"]
    tag = "image-open:" + original
    files = SCOPED["load_driver"]("group-files")
    previews = []

    def show_latest_recipient_history(sample):
        if sample != 0:
            return
        # Settle the ordinary reading position after the room-to-Direct
        # switch, before counting any Send. A visible old window alone does
        # not establish that the next original will be displayed.
        reading = b.wait(lambda view: view["selected"] and view["reading"]["selected"]
                         and not view["reading"]["pending"], 35)["reading"]["selected"]
        if reading["exact_count"]:
            b.click("reading-mark")
        b.wait(lambda view: (shown := view["reading"]["selected"]) and shown["exact_count"] == 0
               and not view["reading"]["pending"], 35)
        if b.widget("history-return-latest"):
            b.click("history-return-latest")
        text = "Открываю конец переписки перед замерами просмотра"
        ROOMS.stage_load_message(a, text, fixture.out / "seed-input-retries.jsonl")
        button = SCOPED["ready_scope_send"](a, a.inspect()["selected"], text)
        pointer = a.command("click", widget="send", id=button["id"])
        a.until(lambda event: event["kind"] == "frame" and event["seq"] == pointer)
        tail = SCOPED["text_row"](b, text)
        b.wait(lambda view: (shown := view["reading"]["selected"]) and shown["exact_count"] == 1
               and bytes(shown["exact"][0][1]).hex() == tail["event_id"], 40)
        b.click("reading-open")
        shown = SEARCH["UNREAD"]["shown"]
        b.wait(lambda view: shown(view, tail["event_id"]) and not view["reading"]["pending"], 35)
        b.click("reading-mark")
        b.wait(lambda view: (reading := view["reading"]["selected"]) and reading["exact_count"] == 0
               and not view["reading"]["pending"] and shown(view, tail["event_id"]), 35)
        fixture.results["measured_tail"] = tail

    def preview_after_send(sample, send_tick, frame, copies):
        if sample not in range(4):
            return
        view = frame["view"]
        assert any(w["tag"] == "send" and w["clicked"] for w in frame["widgets"])
        assert not any(w["tag"] == "image-caption" for w in frame["widgets"])
        context = view["selected"]
        accepted = next(entry for entry in view["send_states"] if entry["context"] == context)
        card = next(file for file in view["files"] if file["event"] == original)
        assert card["state"] == "verified" and card["verification_reported"]
        before = [files.local_parts(b, copy) for copy in copies]
        if browse is None:
            open_button = next(w for w in frame["widgets"] if w["tag"] == tag)
        else:
            browser = browse(a, original)
            assert browser["owner"] == view["owner"]
            open_button = a.ready_widget(tag)
        assert open_button["enabled"] and open_button["eligible_center"]
        start, wall = time.perf_counter(), time.time_ns()
        pointer = a.command("click", widget=tag, id=open_button["id"])
        previews.append(dict(sample=sample, send_frame=frame["seq"], send_tick=send_tick,
                             request=accepted["request_id"], context=context, owner=view["owner"],
                             account=view["account"], device=view["device"], desktop_pid=a.process.pid,
                             scope=a.scope, role=a.name, card=card, copies=copies, before=before,
                             start=start, unix_start=wall, pointer=pointer))
        if browse is not None:
            previews[-1]["browser"] = browser

    def observe_preview(timing):
        sample = timing["sample"]
        if sample not in range(4):
            return
        preview = previews[-1]
        assert preview["sample"] == sample and timing["sender_seq"] == preview["send_frame"]
        _, opened = a.until(lambda e: e["kind"] == "frame" and e["seq"] == preview["pointer"])
        assert any(w["tag"] == tag and w["clicked"] for w in opened["widgets"])
        assert opened["view"]["owner"] == preview["owner"]
        a.ready_widget("image-pixels", 35)
        ready, unix_ready = time.perf_counter(), time.time_ns()
        capture = read_pixels(a)
        assert all(max(abs(a - b) for a, b in zip(color, COLORS[1])) <= 2
                   for color in capture["corners"][2:]), capture["corners"]
        after = [files.local_parts(b, copy) for copy in preview["copies"]]
        assert all(0 < before <= at_render <= end < 512
                   for before, at_render, end in zip(preview["before"], timing["parts"], after))
        preview.update(ready=ready, unix_ready=unix_ready, capture=capture, after=after)
        a.click("image-back")
        if browse is not None:
            a.click("conversation-files-back")
            a.click("conversation-files-back")
        a.wait(lambda view: a.widget("image-caption") is None
               and view["selected"] == preview["context"] and view["owner"] == preview["owner"], 15)

    fixture.results["load"] = SCOPED["scope_load"](
        a, b, c, d, group, channel, fixture.out, before_sample=show_latest_recipient_history,
        after_send=preview_after_send,
        after_sample=observe_preview,
    )
    fixture.results["previews"] = previews
    fixture.results["preview_source"] = dict(event=original, sender=b.name, reader=a.name,
                                               bytes=source.stat().st_size,
                                               sha256=hashlib.sha256(source.read_bytes()).hexdigest())
    metrics = fixture.results["load"]
    assert len(previews) == 4 and all("capture" in item for item in previews)
    assert metrics["samples"] == 62 and metrics["p95_ms"] < 500 and metrics["max_ms"] <= 2000, metrics


def mixed(fixture, previous):
    a = ROOMS.DESKTOP.Window(previous, fixture.out, "A-old", fixture.deadline, background=True)
    fixture.windows.append(a)
    a.create()
    b = fixture.start("B-current")
    ROOMS.DESKTOP.pair(a, b, "B", right_label="A")
    a.select("B")
    b.select("A")
    source = pattern(a, "прежний-клиент.png")
    received = receive_file(a, b, source)
    verified_direct(b, received)
    exact = inspect_image(b, received["event_id"])
    other = pattern(b, "новый-клиент.png")
    reverse = receive_file(b, a, other)
    verified_direct(a, reverse)
    assert a.widget("image-open:" + reverse["event_id"]) is None
    name = "обычный-экспорт.png"
    FILES.export(a, reverse, name)
    a.wait(lambda view: view["file_action"] == "saved", 60)
    fixture.results["mixed"] = dict(legacy_incoming=received, actual_gpu=exact, reverse=reverse,
                                    prior_client_export=FILES.same_file(other, FILES.fixture(a, name)))


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--exe", type=Path, required=True)
    parser.add_argument("--evidence", type=Path, required=True)
    parser.add_argument("--seconds", type=int, required=True)
    parser.add_argument("--background", action="store_true", required=True)
    options = parser.add_mutually_exclusive_group()
    options.add_argument("--load", action="store_true")
    options.add_argument("--previous", type=Path)
    fixture = SEARCH["Fixture"](parser.parse_args())
    fixture.report = "image-viewing-result.json"
    fixture.results["fixture_pillow"] = pillow_version
    primary = None
    try:
        if fixture.options.previous:
            mixed(fixture, fixture.options.previous)
        else:
            (load if fixture.options.load else exercise)(fixture)
    except BaseException as error:
        primary = error
        fixture.results["primary"] = repr(error)
        raise
    finally:
        cleanup = []
        for window in reversed(fixture.windows):
            if not window.closed:
                try:
                    window.close()
                except Exception as error:
                    cleanup.append((window.name, repr(error)))
        fixture.results["closures"] = {window.name: window.closure for window in fixture.windows}
        fixture.results["window_directories"] = {window.name: str(window.directory.relative_to(fixture.out)) for window in fixture.windows}
        fixture.results["cleanup_errors"] = cleanup
        fixture.results["passed"] = primary is None and not cleanup
        fixture.checkpoint()
        if primary is None:
            assert not cleanup, cleanup


if __name__ == "__main__":
    main()
