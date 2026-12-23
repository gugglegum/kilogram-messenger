"""Prepare two existing Legacy rooms through the standard Windows widgets."""

import secrets
from pathlib import Path


def preparation(view, room, state):
    settings = view.get("recovery_discovery") or {}
    for row in settings.get("rooms", []):
        legacy = row.get("legacy")
        if row["room"] == room and legacy and legacy["state"] == state:
            return legacy
    return None


def phase(window, room, state):
    view = window.wait(lambda observed: preparation(observed, room, state), 85)
    return preparation(view, room, state)


def local_leaf(card):
    return next(row["id"] for row in card["members"] if row["local"])


def same_room(window, groups, room, parent):
    view = window.wait(lambda observed: (card := groups.group(observed, room))
                       and card["phase"] == "Active" and card["scoped"]
                       and card["head"] != parent and len(card["members"]) == 2, 100)
    return groups.group(view, room)


def acknowledged(window, groups, room, original):
    def exact(view):
        row = groups.row(view, room, original["text"])
        return (row and row["id"] == original["id"] and len(row["delivery"]) == 1
                and row["delivery"][0]["state"] == "Stored" and row["delivery"][0]["wire"] is None)

    return groups.row(window.wait(exact, 75), room, original["text"])


def reveal_file_action(driver, window, previous, file, action):
    if window.widget(action + ":" + file["id"]):
        return
    # The model can include the file while reading is still parked on the
    # earlier original. Follow the ordinary next-page action before using it.
    visible = driver.load("unread-navigation").shown
    prior_view = window.inspect()
    assert visible(prior_view, previous["id"])
    assert not visible(prior_view, file["id"])
    window.click("reading-next")
    window.wait(lambda view: visible(view, file["id"]), 30)


def upgrade_existing_pair(driver, creator, member, cards):
    for window, label, name in ((creator, "B", "A для участника"), (member, "A", "B для создателя")):
        driver.CONTEXT.open_transition(window, label, "scope-propose")
        if window is member:
            window.wait(lambda view: any(stage["reply_needed"] for stage in view["scoped_upgrades"]), 40)
        window.text("scope-name", name)
        window.click("scope-propose")
    for window in (creator, member):
        window.ready_widget("scope-confirm", 45)
    for window in (creator, member):
        window.click("scope-confirm")
    for window in (creator, member):
        window.ready_widget("scope-seal", 60)
    for window in (creator, member):
        window.click("scope-seal")
    driver.CONTEXT.active_scope(creator, "B", cards[0])
    driver.CONTEXT.active_scope(member, "A", cards[1])


def prepare_converted_rooms(driver, groups, author, member, rooms):
    for window in (author, member):
        driver.recovery_click(window, "scope-recovery-open")
    for prior in rooms:
        room = prior["room"]
        current = groups.group(author.inspect(), room)
        holder_position = next(index for index, row in enumerate(current["members"], 1)
                               if row["id"] == prior["new_leaves"][1])
        if prior["channel"]:
            driver.recovery_click(author, f"recovery-room-allow-gap-{room}")
        driver.allow_room_preparation(member, room)
        driver.recovery_click(author, f"recovery-room-holder-list-{room}")
        driver.recovery_click(author, f"recovery-room-holder-{room}-{holder_position}")
        member.wait(lambda view: (state := driver.room_preparation(view, room)) and state["displayed"], 65)
        driver.recovery_click(member, f"recovery-room-policy-{room}")
        for window in (author, member):
            window.wait(lambda view: (state := driver.room_preparation(view, room)) and state["ready"], 120)
    for window in (author, member):
        driver.recovery_click(window, "scope-recovery-close")


def prepare_legacy_rooms(driver, groups, author, member):
    channels = driver.load("channels")
    result = []
    for channel in (False, True):
        create = channels.create_channel if channel else groups.create_group
        title = "Прежний закрытый канал" if channel else "Прежняя закрытая группа"
        room = create(author, title)
        groups.open_group(author, room)
        # Egui retains the disclosure state across the two details panels.
        # Inspect the new panel before using the shared invite helper so
        # its first click doesn't close an already expanded invite list.
        author.inspect()
        if not author.widget("conversation-details-close"):
            author.click("conversation-details")
        author.inspect()
        groups.invite(author, member, room, "B", 2, ())
        groups.open_group(member, room)
        _, original = groups.group_send(author, room, f"До перехода · {title}")
        groups.expect_group(member, room, original)
        result.append(dict(room=room, title=title, channel=channel, original=original))
    return result


def replace_author(driver, out, open_window, words, author, member, result):
    package, witness = out / "converted-original.bundle", out / "converted-independent.proof"
    password = secrets.token_urlsafe(27)
    result["catalogue_before_loss"] = driver.export(author, package, witness, password)
    author.close()
    member.close()
    assert author.process.poll() == member.process.poll() == 0
    target = open_window("ConvertRestored")
    target.wait(lambda view: view["lifecycle"] == "Welcome", 90)
    driver.recovery_click(target, "account-restore-open")
    for widget, value in (("package", str(package)), ("witness", str(witness)), ("words", words), ("password", password)):
        driver.recovery_text(target, f"account-restore-{widget}", value)
    driver.recovery_click(target, "account-restore-inspect")
    target.ready_widget("account-restore-replace", 75)
    result["catalogue_preview"] = target.screenshot()
    for widget in ("old-closed", "known", "replace", "next"):
        driver.recovery_click(target, f"account-restore-{widget}")
    driver.recovery_text(target, "account-restore-words", words)
    driver.recovery_text(target, "account-restore-password", password)
    driver.recovery_click(target, "account-restore-confirm")
    target.ready_widget("account-restore-close", 180)
    target.close()
    assert target.closure["reports"][0]["owner_started"] is False
    restored = open_window("ConvertRestored-normal", target, dht_slot=0)
    survivor = open_window("ConvertMember-survivor", member, dht_slot=1)
    for window in (restored, survivor):
        window.wait(lambda view: view["lifecycle"] == "Ready", 120)
        driver.recovery_click(window, "scope-recovery-open")
    return restored, survivor


def run(driver, exe, out, open_window, result):
    groups = driver.load("groups")
    files = driver.load("group-files")
    home = out / "ConvertAuthor" / "profile"
    words = driver.seed(exe, home)
    author, member = (open_window(name) for name in ("ConvertAuthor", "ConvertMember"))
    assert author.home == home.resolve() and author.home != member.home
    author.wait(lambda view: view["lifecycle"] == "Ready", 120)
    member.create()
    driver.DESKTOP.pair(author, member, "B")
    cards = tuple(driver.CONTEXT.contact(window.inspect(), label)["relationship"]
                  for window, label in ((author, "B"), (member, "A")))
    rooms = prepare_legacy_rooms(driver, groups, author, member)
    result["converted_rooms"] = rooms
    for index, prior in enumerate(rooms):
        room = prior["room"]
        groups.open_group(author, room)
        acknowledged(author, groups, room, prior["original"])
        if not prior["channel"]:
            source = files.FILES.fixture(author, "Проверенная копия Legacy.bin")
            files.patterned(source, 33071, 23)
            sent_file = files.send(author, room, files.ready(author, room, source))
            groups.open_group(member, room)
            available = files.matching(member, room, sent_file, "available")
            reveal_file_action(driver, member, prior["original"], sent_file, "group-download")
            files.download(member, available)
            prior["old_file"] = files.matching(member, room, sent_file, "verified")
            prior["old_file_source"] = str(source)

            def file_acknowledged(view):
                row = files.file_row(view, room, source.name, sent_file["id"], sent_file["file"]["object"])
                return (row and len(row["delivery"]) == 1 and row["delivery"][0]["state"] == "Stored"
                        and row["delivery"][0]["wire"] is None)

            author.wait(file_acknowledged, 75)
        own = groups.wait_group(author, room, count=2)
        other = groups.wait_group(member, room, count=2)
        parent = own["head"]
        assert not own["scoped"] and not other["scoped"] and other["head"] == parent
        old_leaves = local_leaf(own), local_leaf(other)
        position = next(index for index, row in enumerate(own["members"], 1) if row["id"] == old_leaves[1])
        text = f"Защищённый черновик · {prior['title']}"
        groups.replace_group_text(author, text)
        saved = groups.draft(author.wait(lambda view: (draft := groups.draft(view, room, text))
                                          and draft["pending"] is None, 30), room, text)
        for window in (author, member):
            driver.recovery_click(window, "scope-recovery-open")
        choice = phase(author, room, "ChooseHolder")
        assert len(choice["actions"]) == 1
        driver.recovery_click(author, f"recovery-legacy-room-{room}-holder-{position}")
        phase(member, room, "Invitation")
        driver.recovery_click(member, f"recovery-legacy-room-{room}-seat")
        shown = [phase(window, room, "PlanReady") for window in (author, member)]
        prior.update(parent=parent, old_leaves=old_leaves, shown=shown, saved_draft=saved)
        assert shown[0]["actions"] and shown[1]["actions"]
        driver.recovery_click(author, f"recovery-legacy-room-{room}-plan")
        phase(author, room, "AwaitingParticipants")
        if index == 0:
            # The group proves durable confirmation after a process reopen.
            # Keep the existing live carrier for the separate, nonempty old
            # channel prefix proof. Each case still waits for the exact vote.
            old_pid = member.process.pid
            member.close()
            member = open_window(f"ConvertMember-prepared-{index}", member, dht_slot=1)
            assert member.process.pid != old_pid
            member.wait(lambda observed: observed["lifecycle"] == "Ready", 120)
            driver.recovery_click(member, "scope-recovery-open")
            prior["confirmation_reopened"] = True
        else:
            assert member.process.poll() is None
            prior["confirmation_reopened"] = False
        assert phase(member, room, "PlanReady") == shown[1]
        assert groups.group(member.inspect(), room)["head"] == parent
        driver.recovery_click(member, f"recovery-legacy-room-{room}-plan")
        current = [same_room(window, groups, room, parent) for window in (author, member)]
        assert current[0]["head"] == current[1]["head"]
        assert current[0]["is_creator"] and not current[1]["is_creator"]
        new_leaves = tuple(map(local_leaf, current))
        assert all(before != after for before, after in zip(old_leaves, new_leaves, strict=True))
        prior.update(current=current[0]["head"], new_leaves=new_leaves)
        for window in (author, member):
            driver.recovery_click(window, "scope-recovery-close")
            groups.open_group(window, room)
            groups.expect_group(window, room, prior["original"])
        assert groups.draft(author.inspect(), room, text)["stamp"] == saved["stamp"]

    upgrade_existing_pair(driver, author, member, cards)
    for prior in rooms:
        room = prior["room"]
        driver.bind_room_carrier(author, member, room, prior["new_leaves"][1], cards, prior["current"], seats=2)
        if prior["channel"]:
            assert not member.widget("group-send") or not member.widget("group-send")["enabled"]
        _, exact = groups.group_send(author, room, f"Новый оригинал · {prior['title']}")
        received = groups.expect_group(member, room, exact)
        sent = acknowledged(author, groups, room, exact)
        assert exact["id"] != prior["original"]["id"]
        prior.update(new_original=received, sender=sent, capture=member.screenshot())

    old_pid = member.process.pid
    member.close()
    member = open_window("ConvertMember-reopen", member, dht_slot=1)
    assert member.process.pid != old_pid
    member.wait(lambda observed: observed["lifecycle"] == "Ready", 120)
    for prior in rooms:
        room = prior["room"]
        groups.open_group(member, room)
        assert same_room(member, groups, room, prior["parent"])["head"] == prior["current"]
        prior["reopened"] = [groups.expect_group(member, room, original)
                             for original in (prior["original"], prior["new_original"])]

    driver.prepare_pair(((author, cards[0]), (member, cards[1])))
    prepare_converted_rooms(driver, groups, author, member, rooms)
    restored, holder = replace_author(driver, out, open_window, words, author, member, result)
    for prior in rooms:
        room = prior["room"]
        assert groups.group(restored.inspect(), room) is None
        driver.allow_room_recovery(restored, room, restored=True)
        driver.allow_room_recovery(holder, room)
        actions = [driver.choose_room_action(restored, room, "find"),
                   driver.choose_room_action(holder, room, "holder"),
                   driver.choose_room_action(restored, room, "confirm")]
        current = [same_room(window, groups, room, prior["current"]) for window in (restored, holder)]
        assert current[0]["head"] == current[1]["head"] and current[0]["is_creator"] and not current[1]["is_creator"]
        assert local_leaf(current[0]) != prior["new_leaves"][0]
        assert local_leaf(current[1]) == prior["new_leaves"][1]
        prior.update(recovery_actions=actions, recovered_head=current[0]["head"], recovered_creator=local_leaf(current[0]))
    driver.restore_room_carrier(restored, holder, cards)
    for window in (restored, holder):
        driver.recovery_click(window, "scope-recovery-close")
    driver.CONTEXT.active_scope(restored, "B", cards[0])
    driver.CONTEXT.active_scope(holder, "A", cards[1])
    for prior in rooms:
        room = prior["room"]
        driver.bind_room_carrier(restored, holder, room, prior["new_leaves"][1], cards, prior["recovered_head"], seats=2)
        for original in (prior["original"], prior["new_original"]):
            groups.expect_group(holder, room, original)
            assert groups.row(restored.inspect(), room, original["text"]) is None
        if old_file := prior.get("old_file"):
            exact = files.matching(holder, room, old_file, "verified")
            assert exact["file"]["object"] == old_file["file"]["object"]
            assert not exact["file"]["can_download"]
            reveal_file_action(driver, holder, prior["original"], exact, "group-save")
            path = files.save(holder, room, exact, "Прежний файл после восстановления.bin")
            saved = files.saved(holder, room, path.name)
            request = next(row["id"] for row in groups.group(saved, room)["exports"]
                           if row["result"] == "Saved" and row["destination"].endswith(path.name))
            close = f"group-resolve-export:{request}"
            if holder.widget(close):
                holder.click(close)
            prior["recovered_file"] = files.FILES.same_file(Path(prior["old_file_source"]), path)
        if prior["channel"]:
            control = holder.widget("group-send")
            assert not control or not control["enabled"]
        _, exact = groups.group_send(restored, room, f"Оригинал после восстановления прежней комнаты · {prior['title']}")
        received = groups.expect_group(holder, room, exact)
        sent = acknowledged(restored, groups, room, exact)
        prior.update(recovery_original=received, recovery_sender=sent, recovery_capture=holder.screenshot())
    pid = restored.process.pid
    restored.close()
    reopened = open_window("ConvertRestored-reopen", restored, dht_slot=0)
    assert reopened.process.pid != pid
    reopened.wait(lambda view: view["lifecycle"] == "Ready", 120)
    for prior in rooms:
        groups.open_group(reopened, prior["room"])
        current = groups.group(reopened.inspect(), prior["room"])
        assert current["head"] == prior["recovered_head"] and local_leaf(current) == prior["recovered_creator"]
        prior["recovered_reopen"] = groups.expect_group(reopened, prior["room"], prior["recovery_original"])
    assert author.process.poll() == 0
