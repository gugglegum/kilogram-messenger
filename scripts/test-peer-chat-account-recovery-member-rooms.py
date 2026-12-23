"""Return the former group member and channel reader through the real windows."""
import secrets


def run(driver, exe, out, open_window, result):
    groups = driver.load("groups")
    old_home = out / "ReturnMember" / "profile"
    words = driver.seed(exe, old_home)
    password = secrets.token_urlsafe(27)
    old_member = open_window("ReturnMember")
    author, holder = (open_window(name) for name in ("ReturnIssuer", "ReturnHolder"))
    assert old_member.home == old_home.resolve()
    assert len({window.home for window in (old_member, author, holder)}) == 3
    old_member.wait(lambda view: view["lifecycle"] == "Ready", 150)
    author.create()
    holder.create()
    holder_pair = driver.CONTEXT.fresh_pair(author, holder, "Хранитель", "Действующий создатель")
    holder_card = holder_pair["current"][1]["relationship"]
    previous = driver.CONTEXT.fresh_pair(author, old_member, "Вернувшийся читатель", "Прежний собеседник")
    previous_cards = tuple(row["relationship"] for row in previous["current"])
    driver.prepare_pair(((author, previous_cards[0]), (old_member, previous_cards[1])))
    rooms = [driver.build_recovery_room(author, holder, old_member, channel,
                                       qualify_holder_permission=not channel)
             for channel in (False, True)]
    assert len(holder.inspect()["contacts"]) == len(old_member.inspect()["contacts"]) == 1

    package, witness = out / "member-original.bundle", out / "member-independent.proof"
    before = driver.export(old_member, package, witness, password)
    surviving = {window.name: dict(pid=window.process.pid, owner=window.inspect()["owner"])
                 for window in (author, holder)}
    old_member.close()
    assert old_member.process.poll() == 0
    assert all(window.process.poll() is None for window in (author, holder))
    result["surviving_owners"] = surviving

    target = open_window("Returned")
    target.wait(lambda view: view["lifecycle"] == "Welcome", 90)
    driver.recovery_click(target, "account-restore-open")
    for widget, value in (("package", str(package)), ("witness", str(witness)), ("words", words), ("password", password)):
        driver.recovery_text(target, f"account-restore-{widget}", value)
    driver.recovery_click(target, "account-restore-inspect")
    target.ready_widget("account-restore-replace", 75)
    catalogue = target.screenshot()
    for widget in ("old-closed", "known", "replace", "next"):
        driver.recovery_click(target, f"account-restore-{widget}")
    driver.recovery_text(target, "account-restore-words", words)
    driver.recovery_text(target, "account-restore-password", password)
    driver.recovery_click(target, "account-restore-confirm")
    target.ready_widget("account-restore-close", 180)
    target.close()
    assert target.closure["reports"][0]["owner_started"] is False

    member = open_window("Returned-normal", target, dht_slot=0)
    issuer, helper = author, holder
    for window in (issuer, helper):
        assert window.process.poll() is None and window.process.pid == surviving[window.name]["pid"]
        assert window.inspect()["owner"] == surviving[window.name]["owner"]
    for window in (member, issuer, helper):
        window.wait(lambda view: view["lifecycle"] == "Ready", 120)
        driver.recovery_click(window, "scope-recovery-open")
    readback = []
    result["returned_rooms"] = readback
    for old_room in rooms:
        room = old_room["room"]
        assert groups.group(member.inspect(), room) is None
        driver.allow_room_recovery(issuer, room)
        driver.allow_room_recovery(helper, room)
        driver.allow_room_recovery(member, room, restored=True)
        stages = [driver.choose_room_action(member, room, "return-member"),
                  driver.choose_room_action(issuer, room, "stage-member"),
                  driver.choose_room_action(member, room, "confirm-member")]
        joined = groups.wait_group(member, room, count=3)
        current = joined["head"]
        new_leaf = next(leaf["id"] for leaf in joined["members"] if leaf["local"])
        assert new_leaf != old_room["reader_leaf"] and current != old_room["parent"] and not joined["is_creator"]
        readback.append(dict(room=room, current=current, previous=old_room["reader_leaf"], leaf=new_leaf, stages=stages))
        for survivor in (issuer, helper):
            survivor.wait(lambda view: (shown := groups.group(view, room)) and shown["head"] == current, 75)
            assert survivor.inspect()["owner"] == surviving[survivor.name]["owner"]
    # Before Direct cutover the imported relationship is a recovery entry.
    # The operational contact list only gains it after both commits.
    before_direct = member.inspect()
    imported = driver.discovery_contact(before_direct, previous_cards[1])
    assert imported, "the exact former Direct relationship is missing from recovery"
    assert {row["relationship"] for row in before_direct["contacts"]} <= {previous_cards[1]}, "unexpected live Direct on the restored member"
    assert {row["relationship"] for row in helper.inspect()["contacts"]} == {holder_card}, "holder gained an unexpected Direct"
    result["room_member_before_direct"] = dict(imported=previous_cards[1], ordinary_count=len(before_direct["contacts"]),
                                               holder_direct_count=1)
    driver.restore_room_carrier(member, issuer, previous_cards[::-1])
    for window in (member, issuer, helper):
        driver.recovery_click(window, "scope-recovery-close")
    driver.CONTEXT.active_scope(member, "Прежний собеседник", previous_cards[1])
    driver.CONTEXT.active_scope(issuer, "Вернувшийся читатель", previous_cards[0])
    assert {row["relationship"] for row in member.inspect()["contacts"]} == {previous_cards[1]}, "wrong restored Direct"
    assert {row["relationship"] for row in helper.inspect()["contacts"]} == {holder_card}, "holder gained a Direct during restoration"
    for old_room, recovered in zip(rooms, readback, strict=True):
        room = recovered["room"]
        driver.bind_room_carrier(issuer, member, room, recovered["leaf"], previous_cards, recovered["current"])
        for window in (issuer, helper, member):
            groups.open_group(window, room)
        groups.expect_group(helper, room, old_room["original"])
        assert groups.row(member.inspect(), room, old_room["original"]["text"]) is None
        if old_room["channel"]:
            assert not member.widget("group-send") or not member.widget("group-send")["enabled"]
        _, exact = groups.group_send(issuer, room, f"Новый оригинал после возвращения · {old_room['title']}")
        actual = [groups.expect_group(window, room, exact) for window in (helper, member)]
        sent = issuer.wait(lambda view: (row := groups.row(view, room, exact["text"]))
                           and row["id"] == exact["id"] and len(row["delivery"]) == 2
                           and all(item["state"] == "Stored" and item["wire"] is None
                                   for item in row["delivery"]), 75)
        recovered.update(ordinary=exact, sender=groups.row(sent, room, exact["text"]),
                         observed=actual, capture=member.screenshot())
    pid = member.process.pid
    member.close()
    reopened = open_window("Returned-reopened", member, dht_slot=0)
    assert reopened.process.pid != pid
    reopened.wait(lambda view: view["lifecycle"] == "Ready", 120)
    for recovered in readback:
        groups.open_group(reopened, recovered["room"])
        current = groups.group(reopened.inspect(), recovered["room"])
        assert current["head"] == recovered["current"]
        assert any(row["local"] and row["id"] == recovered["leaf"] for row in current["members"])
        recovered["reopened"] = groups.expect_group(reopened, recovered["room"], recovered["ordinary"])
    result.update(prior=before, catalogue_capture=catalogue, old_rooms=rooms, returned_rooms=readback)
