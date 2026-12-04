use super::*;

fn peer(identity: &DeviceIdentity, id: u8) -> group::Peer {
    group::Peer {
        account: [id; 32],
        certificate: [id; 32],
        device: *identity.device_id().as_bytes(),
    }
}

fn text(
    work: &WorkingMls,
    identity: &DeviceIdentity,
    leaf: &group::Signed<group::Leaf>,
    head: group::Head,
    request: u8,
) -> Result<(group::Signed<group::Event>, Vec<u8>)> {
    let event = group::Signed::new(
        identity,
        group::EVENT,
        group::Event {
            group: leaf.data.group,
            head,
            member: leaf.data.id,
            request: [request; 16],
            sequence: 1,
            previous: None,
            parents: Default::default(),
            text: format!("Текст {request}"),
        },
        group::MAX_APPLICATION,
    )?;
    let bytes = work.encrypt(leaf, &event)?;
    Ok((event, bytes))
}

#[test]
fn group_mls_snapshot_add_remove_and_old_epochs() -> Result<()> {
    let id = [1; 32];
    let alice = DeviceIdentity::generate()?;
    let bob = DeviceIdentity::generate()?;
    let carol = DeviceIdentity::generate()?;
    let a = WorkingMls::empty(id);
    let b = WorkingMls::empty(id);
    let c = WorkingMls::empty(id);
    let ap = peer(&alice, 1);
    let al = a.create_leaf(&alice, ap, [1; 32], [0; 32])?;
    let bl = b.create_leaf(&bob, peer(&bob, 2), [2; 32], [10; 32])?;
    let cl = c.create_leaf(&carol, peer(&carol, 3), [3; 32], [11; 32])?;
    let initial = a.create(&al)?;
    let a = WorkingMls::restore(id, &a.snapshot()?)?;
    let package = b.key_package(&bl)?;
    let (ab, _, welcome) = a.add(&al, &bl, &package)?;
    assert_eq!(ab.epoch, initial.epoch + 1);
    let b = WorkingMls::restore(id, &b.snapshot()?)?;
    let pair = group::Limited::new(vec![al.clone(), bl.clone()])?;
    b.welcome(&welcome, ap, &bl, ab, &pair)?;
    let (event, ciphertext) = text(&a, &alice, &al, ab, 1)?;
    let b = WorkingMls::restore(id, &b.snapshot()?)?;
    assert_eq!(b.decrypt(&al, ab, &ciphertext)?, event);
    assert!(b.decrypt(&al, ab, &ciphertext).is_err());
    let (abc, commit, welcome) = a.add(&al, &cl, &c.key_package(&cl)?)?;
    let trio = group::Limited::new(vec![al.clone(), bl.clone(), cl.clone()])?;
    b.advance(
        ap,
        &group::Transition {
            group: id,
            parent: ab,
            head: abc,
            previous_roster: pair.clone(),
            roster: trio.clone(),
            commit: group::Limited::new(commit)?,
            change: group::Change::Add {
                invitation: cl.data.invitation,
                member: cl.data.id,
            },
        },
    )?;
    let c = WorkingMls::restore(id, &c.snapshot()?)?;
    c.welcome(&welcome, ap, &cl, abc, &trio)?;
    assert!(c.decrypt(&al, ab, &ciphertext).is_err());
    let (event, old_ciphertext) = text(&b, &bob, &bl, abc, 2)?;
    assert_eq!(a.decrypt(&bl, abc, &old_ciphertext)?, event);
    assert_eq!(c.decrypt(&bl, abc, &old_ciphertext)?, event);
    let (ac, commit) = a.remove(&al, bl.data.id)?;
    let remaining = group::Limited::new(vec![al.clone(), cl])?;
    c.advance(
        ap,
        &group::Transition {
            group: id,
            parent: abc,
            head: ac,
            previous_roster: trio,
            roster: remaining,
            commit: group::Limited::new(commit)?,
            change: group::Change::Remove { member: bl.data.id },
        },
    )?;
    let a = WorkingMls::restore(id, &a.snapshot()?)?;
    let (event, ciphertext) = text(&a, &alice, &al, ac, 3)?;
    let c = WorkingMls::restore(id, &c.snapshot()?)?;
    assert_eq!(c.decrypt(&al, ac, &ciphertext)?, event);
    assert!(b.decrypt(&al, abc, &ciphertext).is_err());
    assert!(c.decrypt(&bl, ac, &old_ciphertext).is_err());
    assert!(WorkingMls::restore([99; 32], &a.snapshot()?).is_err());
    Ok(())
}

#[test]
fn closed_channel_same_roster_rollover_uses_one_snapshot() -> Result<()> {
    use kilogram_protocol::channels_v1 as channel;
    let id = [97; 32];
    let publisher = DeviceIdentity::generate()?;
    let reader = DeviceIdentity::generate()?;
    let a = WorkingMls::empty(id);
    let b = WorkingMls::empty(id);
    let author = peer(&publisher, 1);
    let al = a.create_leaf_in(&publisher, author, [1; 32], [0; 32], channel::PUBLISHER)?;
    let bl = b.create_leaf_in(&reader, peer(&reader, 2), [2; 32], [10; 32], channel::READER)?;
    a.create(&al)?;
    let (parent, _, welcome) = a.add(&al, &bl, &b.key_package(&bl)?)?;
    let roster = group::Roster::new(vec![al.clone(), bl.clone()])?;
    b.welcome(&welcome, author, &bl, parent, &roster)?;
    let mut last = Vec::new();
    for generation in 1..=64 {
        last = text(&a, &publisher, &al, parent, generation)?.1;
    }

    let (head, commit) = a.rotate(&al, parent, &roster)?;
    assert_eq!(head.epoch, parent.epoch + 1);
    let a = WorkingMls::restore(id, &a.snapshot()?)?;
    let (event, ciphertext) = text(&a, &publisher, &al, head, 65)?;
    let b = WorkingMls::restore(id, &b.snapshot()?)?;
    assert_eq!(b.decrypt(&al, parent, &last)?.data.request, [64; 16]);
    b.advance(author, &group::Transition {
        group: id, parent, head, previous_roster: roster.clone(), roster,
        commit: group::Limited::new(commit)?, change: group::Change::ChannelRotate,
    })?;
    let b = WorkingMls::restore(id, &b.snapshot()?)?;
    assert_eq!(b.decrypt(&al, head, &ciphertext)?, event);
    assert!(b.decrypt(&al, parent, &last).is_err());
    Ok(())
}
