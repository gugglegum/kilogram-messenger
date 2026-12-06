"""Exercise bounded local unread navigation through the disposable background desktop."""

import argparse
import hashlib
import json
from pathlib import Path
import runpy


HERE = Path(__file__).resolve().parent
WORKSPACE = runpy.run_path(str(HERE / "test-peer-chat-conversation-workspace.py"))
FILES, ROOMS, SCOPED = (WORKSPACE[name] for name in ("FILES", "ROOMS", "SCOPED"))
Fixture = WORKSPACE["RECOVERY"]["Fixture"]


def known(view, address):
    for target, summary in view.get("reading", {}).get("summaries", []):
        candidate = target["Room"] if "Room" in target else target["Direct"]["context"]
        if bytes(candidate).hex() == address:
            return summary
    return None


def exact(window, address, count, cut, *, expanded=False):
    def matching(view):
        value = known(view, address)
        return (value is not None and value["exact_count"] == count and value["cut"] == cut
                and (not expanded or view["reading"]["selected"] == value))
    return known(window.wait(matching, 50), address)


def shown(view, event):
    for point in view.get("reading", {}).get("visible", []):
        if any(bytes(location["event"]).hex() == event for location in point.values()):
            return True
    return False


def visible_events(view):
    return {bytes(position["event"]).hex() for point in view.get("reading", {}).get("visible", [])
            for position in point.values()}


def modeled_observation(window, enabled):
    seq = window.command("reading-observation", enabled=enabled)
    _, frame = window.until(lambda event: event.get("kind") == "frame" and event.get("seq") == seq)
    assert frame["view"]["native_focused"] is False
    assert frame["view"]["modeled_reading_observation"] is enabled


def exercise(fixture):
    results = fixture.results
    screens = results["screens"] = {}
    a, b = (fixture.start(name) for name in ("A-first", "B-first"))
    SCOPED["fresh_pair"](a, b, "Борис", "Анна")
    context_b = b.select("Анна")["selected"]
    # The pair fixture sends one real onboarding text before this scenario.
    setup_cut = exact(b, context_b, 1, 1)["cut"]
    b.click("reading-mark")
    exact(b, context_b, 0, setup_cut)
    group = WORKSPACE["create_room"](a, b, "Команда", False)
    channel = WORKSPACE["create_room"](a, b, "Канал команды", True)
    ROOMS.open_group(b, group)
    context_a = a.select("Борис")["selected"]

    originals = []
    for text in ("Первое личное непрочитанное.", "Второе личное непрочитанное."):
        _, admitted = a.send(text, settle_draft=True)
        originals.append(SCOPED["sent_original"](a, admitted))
    exact(a, context_a, 0, 0)
    before_open = exact(b, context_b, 2, setup_cut + 2)
    assert b.inspect()["group_selection"] == group
    results["direct"] = dict(originals=originals, before_open=before_open)
    fixture.checkpoint()

    b.select("Анна")
    first, second = (row["event_id"] for row in originals)
    b.wait(lambda v: shown(v, first) and not shown(v, second), 35)
    exact(b, context_b, 2, setup_cut + 2)
    assert b.inspect()["modeled_reading_observation"] is False
    screens["first_direct"] = WORKSPACE["snap"](b, ["reading-open", "composer"])
    modeled_observation(b, True)
    partial = exact(b, context_b, 1, setup_cut + 2, expanded=True)
    assert [(sequence, bytes(event).hex()) for sequence, event in partial["exact"]] == [(setup_cut + 2, second)]
    partial = known(b.wait(lambda view: (saved := known(view, context_b)) and saved["anchor"]
                          and bytes(saved["anchor"]["Direct"]["event"]).hex() == first, 30), context_b)
    modeled_observation(b, False)
    results["direct"]["partial"] = partial

    for kind, room in (("group", group), ("channel", channel)):
        ROOMS.open_group(a, room)
        _, sent = ROOMS.group_send(a, room, "Новое сообщение вне экрана: " + kind)
        summary = exact(b, room, 1, 1)
        assert b.inspect()["selected"] == context_b
        results["rooms"][kind] = dict(room=room, outgoing=sent, counts=summary)

    draft_text = "Личный черновик при переключении переписок"
    b.text("composer", draft_text)
    saved = WORKSPACE["saved_direct"]
    draft = saved(b.wait(lambda view: saved(view, context_b, draft_text), 40), context_b, draft_text)
    ROOMS.open_group(b, group)
    exact(b, group, 1, 1)
    assert b.select("Анна")["selected"] == context_b
    assert exact(b, context_b, 1, setup_cut + 2, expanded=True)["exact"] == partial["exact"]
    assert saved(b.inspect(), context_b, draft_text) == draft
    results["direct"]["draft_after_switch"] = draft

    a.select("Борис")
    source = fixture.file(a, "вложение-без-скачивания.bin", 24)
    descriptor = FILES.sent_file(a, source)
    file_row = FILES.receive(a, b, descriptor, [], download=False)
    assert exact(b, context_b, 2, setup_cut + 3)["exact_count"] == 2
    assert all(state["event"] != file_row["event_id"] or state["state"] not in ("verified", "downloading")
               for state in b.inspect().get("files", []))
    results["file_original"] = WORKSPACE["RECOVERY"]["original"](file_row)

    b.close()
    b = fixture.start("B-reopen")
    assert b.select("Анна")["selected"] == context_b
    reopened = exact(b, context_b, 2, setup_cut + 3, expanded=True)
    assert reopened["anchor"] == partial["anchor"]
    assert saved(b.wait(lambda view: saved(view, context_b, draft_text), 40), context_b, draft_text) == draft
    b.wait(lambda view: shown(view, first), 35)
    results["direct"]["after_reopen"] = reopened
    b.click("reading-next")
    b.wait(lambda v: shown(v, second), 35)
    b.click("file-download:" + file_row["event_id"])
    FILES.wait_save(b, file_row)
    destination = FILES.fixture(b, "проверенная-копия.bin")
    FILES.export(b, file_row, destination.name)
    b.wait(lambda view: view.get("file_action") == "saved", 60)
    created = FILES.same_file(source, destination)
    old_contents = b"Previous file kept until confirmed replacement."
    destination.write_bytes(old_contents)
    FILES.wait_save(b, file_row)
    FILES.export(b, file_row, destination.name)
    b.wait(lambda view: view.get("file_action") == "conflict", 45)
    assert destination.read_bytes() == old_contents
    b.click("file-replace")
    b.wait(lambda view: view.get("file_action") == "saved", 60)
    assert FILES.same_file(source, destination) == created
    results["file_export"] = created
    b.click("reading-mark")
    exact(b, context_b, 0, setup_cut + 3)
    for kind, room in (("group", group), ("channel", channel)):
        ROOMS.open_group(b, room)
        summary = exact(b, room, 1, 1, expanded=True)
        sent = results["rooms"][kind]["outgoing"]
        assert bytes(summary["first"]["Room"]["event"]).hex() == sent["id"]
        b.wait(lambda view: shown(view, sent["id"]), 35)
        screens[kind] = WORKSPACE["snap"](b, ["reading-open", "group-row:" + sent["id"]])
        b.click("reading-mark")
        assert exact(b, room, 0, 1)["exact_count"] == 0
    ROOMS.open_group(b, group)
    prior_leaf = next(row for row in ROOMS.group(b.inspect(), group)["members"] if row["local"])
    ROOMS.open_group(a, group)
    ROOMS.remove_member(a, group, prior_leaf["peer"]["account"])
    ROOMS.wait_group(b, group, "Removed")
    retained = ROOMS.group(a.inspect(), group)
    SCOPED["join_scoped_room"](a, b, "Борис", retained)
    rejoined = ROOMS.wait_group(b, group, count=2)
    next_leaf = next(row for row in rejoined["members"] if row["local"])
    assert next_leaf["id"] != prior_leaf["id"] and next_leaf["peer"]["device"] != prior_leaf["peer"]["device"]
    original_slot = exact(b, group, 0, 1)
    ROOMS.open_group(b, channel)
    ROOMS.open_group(a, group)
    historical = []
    for number in range(3):
        text = f"Страница {number}. " + ("Длинная строка для устойчивой позиции истории. " * 11)
        historical.append(ROOMS.group_send(a, group, text)[1]["id"])
    assert exact(b, group, 3, 4)["binding"] == original_slot["binding"]
    ROOMS.open_group(b, group)
    parked = b.wait(lambda view: shown(view, historical[0]) and not shown(view, historical[-1]), 40)
    _, newest = ROOMS.group_send(a, group, "Новый оригинал за пределами открытой страницы.")
    exact(b, group, 4, 5)
    stable = b.inspect()
    assert shown(stable, historical[0]) and not shown(stable, newest["id"])
    assert stable["reading"]["position"] == parked["reading"]["position"]
    b.click("reading-next")
    b.wait(lambda view: shown(view, newest["id"]), 40)
    results["rejoin_and_older_view"] = dict(prior=prior_leaf["id"], current=next_leaf["id"], room=group,
                                          binding=original_slot["binding"], kept=historical[0], newest=newest["id"])
    a.select("Борис")
    ROOMS.open_group(b, channel)
    _, admitted = a.send("Новое сообщение после явной отметки.", settle_draft=True)
    later = SCOPED["sent_original"](a, admitted)["event_id"]
    assert exact(b, context_b, 1, setup_cut + 4)["exact_count"] == 1
    b.select("Анна")
    selected = exact(b, context_b, 1, setup_cut + 4, expanded=True)
    assert bytes(selected["exact"][0][1]).hex() == later
    seq = b.command("narrow-workspace")
    b.until(lambda event: event.get("kind") == "frame" and event.get("seq") == seq)
    screens["narrow"] = WORKSPACE["snap"](b, ["composer", "conversation-details", "reading-open"])
    assert screens["narrow"]["render"]["size"] == [680, 520]
    fixture.checkpoint()

    ROOMS.open_group(a, group)
    a.click("group-leave")
    a.click("group-confirm")
    ROOMS.wait_group(a, group, "Closed")
    ROOMS.wait_group(b, group, "Closed")
    closed_slot = exact(b, group, 4, 5)

    # A scoped room retains terminal identity state. Use an ordinary private
    # room to reach the existing archive/reclaim path without discarding it.
    retired = ROOMS.create_group(b, "Личная тестовая группа")
    ROOMS.open_group(b, retired)
    disposed_slot = exact(b, retired, 0, 0)
    b.click("group-leave")
    b.click("group-confirm")
    ROOMS.wait_group(b, retired, "Closed")
    ROOMS.open_group(b, retired)
    ROOMS.archive(b, retired)
    b.wait(lambda view: all(not ("Room" in target and bytes(target["Room"]).hex() == retired)
                            for target, _ in view["reading"]["summaries"]), 35)
    replacement = ROOMS.create_group(b, "Новая команда после архива")
    newer_slot = exact(b, replacement, 0, 0)
    assert replacement != retired and newer_slot["binding"] != disposed_slot["binding"]
    assert all(newer_slot[key] is None for key in ("anchor", "first", "overflow_last"))
    assert exact(b, group, 4, 5)["binding"] == closed_slot["binding"]
    results["archive"] = dict(archived=retired, old_binding=disposed_slot["binding"],
                              new_room=replacement, new_binding=newer_slot["binding"],
                              retained_room=group, retained_binding=closed_slot["binding"])

    def lane(view):
        return next(item for item in SCOPED["contact"](view, "Анна")["contexts"] if item["context"] == context_b)

    b.select("Анна")
    former = lane(b.inspect())
    assert former["permission_current"] and former["expires"]
    b.close()
    ROOMS.schedule(b.directory / "file-schedule.json", clock=former["expires"] + 1)
    b = fixture.start("B-expired")
    contact = b.wait(lambda view: lane(view) if any(
        item["label"] == "Анна" and any(row["context"] == context_b for row in item["contexts"])
        for item in view["contacts"]) else None, 45)
    relationship = SCOPED["contact"](contact, "Анна")["relationship"]
    b.click("contact:" + relationship)
    summary = exact(b, context_b, 1, setup_cut + 4, expanded=True)
    saved_position = bytes(summary["anchor"]["Direct"]["event"]).hex()
    b.wait(lambda view: view["selected"] == context_b and not lane(view)["permission_current"]
           and not view["reading"]["pending"] and view["reading"]["position"] is not None
           and shown(view, saved_position), 45)
    b.click("reading-open")
    b.wait(lambda view: shown(view, later), 35)
    send = b.widget("send")
    assert send is None or not send["enabled"]
    b.click("reading-mark")
    exact(b, context_b, 0, setup_cut + 4)
    results["expired_permission"] = dict(context=context_b, original=later, saved_position=saved_position,
                                         controlled_clock=former["expires"] + 1)


def migrate_v9(fixture, previous):
    def open_window(executable, name, directory=None, boundary=None):
        extra = {"KILOGRAM_TEST_READING_INIT_STOP": boundary} if boundary else None
        window = ROOMS.DESKTOP.Window(executable, fixture.out, name, fixture.deadline,
                                      directory=directory, extra_env=extra, background=True)
        fixture.windows.append(window)
        return window

    a = open_window(previous, "VA-old")
    b = open_window(previous, "VB-old")
    for window in (a, b):
        window.create()
        assert json.loads((window.home / "setup.json").read_bytes())["version"] == 9
    SCOPED["fresh_pair"](a, b, "Борис", "Анна")
    old = WORKSPACE["original_pair"](a, b, "Исходное сообщение профиля девятой версии.")
    context = b.inspect()["selected"]
    source = fixture.file(a, "сохранённая-карточка-v9.bin", 11)
    descriptor = FILES.sent_file(a, source)
    card = FILES.receive(a, b, descriptor, [], download=False)
    draft_text = "Черновик перед миграцией локальных отметок"
    b.text("composer", draft_text)
    saved = WORKSPACE["saved_direct"]
    draft = saved(b.wait(lambda view: saved(view, context, draft_text), 40), context, draft_text)
    b.close()
    _, admission = a.send("Оригинал в ожидании первого получения после активации.", settle_draft=True)
    pending = SCOPED["sent_original"](a, admission)
    checkpoints = []
    for boundary in ("profile-written", "vault-written"):
        interrupted = open_window(fixture.options.exe, "VB-" + boundary, b.directory, boundary)
        failed = interrupted.wait(lambda view: view["lifecycle"] == "Failed", 60)
        assert "Controlled reading initialization interruption: " + boundary in failed["problem"]
        interrupted.close(expected_failure=True, expected_owner_started=True)
        raw = (b.home / "setup.json").read_bytes()
        header = json.loads(raw)
        assert header["version"] == 10 and header["reading"]["ready"] is False
        checkpoints.append(dict(boundary=boundary, pending_sha=hashlib.sha256(raw).hexdigest(),
                                closure=interrupted.closure))
        if boundary == "vault-written":
            checkpoints[-1]["old_writer_refusal"] = SCOPED["predecessor_refusal"](
                previous, fixture.out, fixture.deadline, b.directory, fixture.windows, "VB-old-refusal")
    assert checkpoints[0]["pending_sha"] == checkpoints[1]["pending_sha"]

    reopened = open_window(fixture.options.exe, "VB-ready", b.directory)
    reopened.create()
    ready = json.loads((b.home / "setup.json").read_bytes())
    assert ready["version"] == 10 and ready["reading"]["ready"] is True
    assert ready["reading"]["token"] == header["reading"]["token"]
    assert reopened.select("Анна")["selected"] == context
    incoming = SCOPED["text_row"](reopened, pending["text"])
    assert incoming["event_id"] == pending["event_id"]
    confirmed = exact(reopened, context, 1, 1, expanded=True)
    assert confirmed["untracked_history"] and bytes(confirmed["first"]["Direct"]["event"]).hex() == pending["event_id"]
    after = {row["event_id"]: row for row in reopened.history()}
    assert after[old["event_id"]]["text"] == old["text"]
    assert after[card["event_id"]]["attachment"]["id"] == card["attachment"]["id"]
    assert saved(reopened.inspect(), context, draft_text) == draft
    fixture.results["migration"] = dict(checkpoints=checkpoints, old=old, card=card, pending=pending,
                                        incoming=incoming, summary=confirmed, draft=draft)


def overflow(fixture):
    a, b = (fixture.start(name) for name in ("A-overflow", "B-overflow"))
    SCOPED["fresh_pair"](a, b, "Борис", "Анна")
    context = b.inspect()["selected"]
    start = exact(b, context, 1, 1)["cut"]
    b.click("reading-mark")
    exact(b, context, 0, start)
    originals = []
    for number in range(1, 66):
        _, admitted = a.send(f"Проверка учёта {number:02d}", settle_draft=True)
        originals.append(SCOPED["sent_original"](a, admitted)["event_id"])
        if number in (63, 64, 65):
            state = exact(b, context, min(number, 64), start + number)
            assert state["overflow"] is (number == 65)
    assert len(set(originals)) == 65
    b.click("reading-open")
    b.wait(lambda view: shown(view, originals[0]), 40)
    modeled_observation(b, True)
    seen = set()
    desired = set(originals)
    for _ in range(33):
        current = b.inspect()
        this_page = visible_events(current) & desired
        assert this_page - seen, current["reading"]
        seen.update(this_page)
        exact(b, context, 64 - len(seen - {originals[-1]}), start + 65)
        if seen == desired:
            break
        position = current["reading"]["position"]
        b.click("reading-next")
        b.wait(lambda view: view["reading"]["position"] != position
               and bool(visible_events(view) & (desired - seen)), 40)
    assert seen == desired
    unresolved = exact(b, context, 0, start + 65, expanded=True)
    assert unresolved["overflow"] and bytes(unresolved["overflow_last"]["Direct"]["event"]).hex() == originals[-1]
    modeled_observation(b, False)
    fixture.results["overflow_before_reopen"] = dict(originals=originals, visible=sorted(seen), summary=unresolved)
    fixture.checkpoint()
    b.close()
    b = fixture.start("B-overflow-reopen")
    assert b.select("Анна")["selected"] == context
    reopened = exact(b, context, 0, start + 65, expanded=True)
    assert reopened["overflow_last"] == unresolved["overflow_last"]
    b.click("reading-open")
    b.wait(lambda view: shown(view, originals[-1]), 35)
    capture = WORKSPACE["snap"](b, ["reading-open", "reading-mark", "composer"])
    b.click("reading-mark")
    b.wait(lambda view: (saved := known(view, context)) is not None and saved["cut"] == start + 65
           and saved["exact_count"] == 0 and not saved["overflow"] and not view["reading"]["pending"], 35)
    _, admitted = a.send("Приход после явной отметки", settle_draft=True)
    after_cut = SCOPED["sent_original"](a, admitted)["event_id"]
    final = exact(b, context, 1, start + 66, expanded=True)
    assert [(sequence, bytes(event).hex()) for sequence, event in final["exact"]] == [(start + 66, after_cut)]
    fixture.results["overflow"] = dict(context=context, originals=originals, visible=sorted(seen),
                                       cutoff=start + 65, reopen=reopened, next_original=after_cut, final=final,
                                       screen=capture)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--exe", type=Path, required=True)
    parser.add_argument("--evidence", type=Path, required=True)
    parser.add_argument("--seconds", type=int, required=True)
    parser.add_argument("--background", action="store_true", required=True)
    case = parser.add_mutually_exclusive_group()
    case.add_argument("--previous", type=Path)
    case.add_argument("--overflow", action="store_true")
    fixture = Fixture(parser.parse_args())
    fixture.report = "unread-navigation-result.json"
    primary = None
    try:
        if fixture.options.previous:
            migrate_v9(fixture, fixture.options.previous)
        elif fixture.options.overflow:
            overflow(fixture)
        else:
            exercise(fixture)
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
                    cleanup.append([window.name, repr(error)])
        fixture.results["closures"] = {w.name: w.closure for w in fixture.windows}
        fixture.results["cleanup_errors"] = cleanup
        fixture.results["passed"] = primary is None and not cleanup
        fixture.checkpoint()
        if primary is None:
            assert not cleanup, cleanup


if __name__ == "__main__":
    main()
