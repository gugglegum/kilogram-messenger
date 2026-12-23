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
    text_in(work, identity, leaf, head, request, group::EVENT)
}

fn text_in(
    work: &WorkingMls,
    identity: &DeviceIdentity,
    leaf: &group::Signed<group::Leaf>,
    head: group::Head,
    request: u8,
    domain: &[u8],
) -> Result<(group::Signed<group::Event>, Vec<u8>)> {
    let event = group::Signed::new(
        identity,
        domain,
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

#[test]
fn recovery_mls_replacement_preserves_room_and_reader() -> Result<()> {
    use super::recovery::Replacement;
    use kilogram_identity::{AccountRootState, DeviceCapability, DeviceEncryptionIdentity,
        ScopedAuthorityNonce, ScopedIdentityScope, ScopedPurpose};
    use kilogram_protocol::{channels_v1 as channel, recovery_room_v1 as recover};

    for (number, publisher_label, member_label, event_domain) in [
        (81, group::LEAF, group::LEAF, group::EVENT),
        (82, channel::PUBLISHER, channel::READER, channel::PUBLICATION),
    ] {
        let room = [number; 32];
        let [creator, holder, reader, successor] = [
            DeviceIdentity::generate()?, DeviceIdentity::generate()?,
            DeviceIdentity::generate()?, DeviceIdentity::generate()?,
        ];
        let [a, b, c, next] = std::array::from_fn(|_| WorkingMls::empty(room));
        let roots = tempfile::tempdir()?;
        let kind = if event_domain == channel::PUBLICATION { channel::Kind::Channel } else { channel::Kind::Group };
        let purpose = if kind == channel::Kind::Channel { ScopedPurpose::Channel } else { ScopedPurpose::Group };
        let prepare = |index: u8, current: &DeviceIdentity, successor: Option<&DeviceIdentity>| -> Result<_> {
            let root = AccountRootState::create(&roots.path().join(index.to_string()))?;
            let local = DeviceIdentity::generate()?;
            let primary = root.issue_device_certificate(local.device_id(),
                DeviceEncryptionIdentity::generate()?.public_key(), &DeviceCapability::MESSAGING)?;
            let nonce = ScopedAuthorityNonce::generate()?;
            let scope = ScopedIdentityScope { purpose, id: room, incarnation: [index; 32] };
            let make_grant = |revision, signer: &DeviceIdentity| -> Result<_> {
                Ok(root.prepare_scoped_grant(&primary, scope, &nonce, revision,
                    Some((signer.device_id(), DeviceEncryptionIdentity::generate()?.public_key())))?)
            };
            let initial = make_grant(1, current)?;
            let revised = successor.map(|signer| make_grant(2, signer)).transpose()?;
            Ok((initial, revised))
        };
        let (creator_grant, next_grant) = prepare(1, &creator, Some(&successor))?;
        let holder_grant = prepare(2, &holder, None)?.0;
        let reader_grant = prepare(3, &reader, None)?.0;
        let next_grant = next_grant.context("Synthetic successor grant missing")?;
        let a_leaf = a.create_leaf_in(&creator, group::scoped::peer(&creator_grant)?, [1; 32], [0; 32], publisher_label)?;
        let b_leaf = b.create_leaf_in(&holder, group::scoped::peer(&holder_grant)?, [2; 32], [10; 32], member_label)?;
        let c_leaf = c.create_leaf_in(&reader, group::scoped::peer(&reader_grant)?, [3; 32], [11; 32], member_label)?;
        let next_peer = group::scoped::peer(&next_grant)?;
        let next_leaf = next.create_leaf_in(&successor, next_peer, recover::successor_leaf_id(&next_grant)?, [0; 32], publisher_label)?;
        assert!(group::scoped::ScopedLeafProof::from_grant(kind, next_peer, next_leaf.clone(), &next_grant).is_err());
        let successor_proof = recover::SuccessorLeafProof::from_grant(next_leaf.clone(), &next_grant)?;
        let next_package = next.key_package(&next_leaf)?;
        let package_id = group::digest(b"kg/room-recovery/key-package/v1", &next_package);
        let successor_seed = next.snapshot()?;
        a.create(&a_leaf)?;
        let (pair_head, _, welcome) = a.add(&a_leaf, &b_leaf, &b.key_package(&b_leaf)?)?;
        let pair = group::Roster::new(vec![a_leaf.clone(), b_leaf.clone()])?;
        b.welcome(&welcome, a_leaf.data.peer, &b_leaf, pair_head, &pair)?;
        let (parent, commit, welcome) = a.add(&a_leaf, &c_leaf, &c.key_package(&c_leaf)?)?;
        let before = group::Roster::new(vec![a_leaf.clone(), b_leaf.clone(), c_leaf.clone()])?;
        b.advance(a_leaf.data.peer, &group::Transition {
            group: room, parent: pair_head, head: parent, previous_roster: pair,
            roster: before.clone(), commit: group::Limited::new(commit)?,
            change: group::Change::Add { invitation: c_leaf.data.invitation, member: c_leaf.data.id },
        })?;
        c.welcome(&welcome, a_leaf.data.peer, &c_leaf, parent, &before)?;
        let (old_event, old_ciphertext) = text_in(&a, &creator, &a_leaf, parent, 40, event_domain)?;
        assert_eq!(c.decrypt_in(&a_leaf, parent, &old_ciphertext, event_domain)?, old_event);
        let roster_id = group::digest(b"kg/room-recovery/roster/v1", &group::encode(&before, group::MAX_CONTROL)?);
        let members = before.iter().zip([&creator_grant, &holder_grant, &reader_grant]).map(|(leaf, grant)| recover::Membership {
            leaf: leaf.data.id, device: leaf.data.peer.device, floor: grant.floor(),
        }).collect::<Vec<_>>();
        let grants = [&creator_grant, &holder_grant, &reader_grant].iter().map(|grant| {
            Ok(group::Limited::new(grant.encode()?)?)
        }).collect::<Result<Vec<_>>>()?;
        let opening = kilogram_protocol::scoped_room_admission_v2::AdmissionOrigin {
            room, genesis_digest: [61; 32], kind: kind.into(), title: "Synthetic recovery room".into(),
            head: parent, creator: a_leaf.data.peer, roster: before.clone(), grants: group::Limited::new(grants)?,
        }.sign_anchor(&creator)?;
        let policy = recover::Policy {
            room, genesis: [61; 32], opening: Box::new(opening),
            kind: if kind == channel::Kind::Channel { recover::Kind::Channel } else { recover::Kind::Group },
            revision: 1, head: parent, roster: roster_id, members: group::Limited::new(members.clone())?,
            creator: a_leaf.data.id, holder: b_leaf.data.id, allow_cut: kind == channel::Kind::Channel,
        }.propose(&creator)?;
        let votes = [&creator, &holder, &reader].into_iter().zip(&members).map(|(signer, member)| {
            recover::Policy::approve(&policy, signer, member.leaf, parent, roster_id)
        }).collect::<group::Result<Vec<_>>>()?;
        let policy = recover::Policy::verify(&policy, &votes, &members, a_leaf.data.id, roster_id)?;
        let intent_proof = recover::Intent {
            request: [91; 16], room, genesis: [61; 32], parent, roster: roster_id, policy: policy.digest(), old_leaf: a_leaf.data.id,
            new_leaf: recover::Membership { leaf: next_leaf.data.id, device: next_leaf.data.peer.device, floor: next_grant.floor() },
            key_package: package_id, next_routes: [[62; 32], [63; 32]],
        }.sign(&successor)?;
        let checked = policy.check_creator_successor(&intent_proof, &successor_proof, parent, roster_id, package_id)?;
        assert!(policy.check_creator_successor(&intent_proof, &successor_proof, parent, roster_id, [1; 32]).is_err());
        assert!(group::scoped::ScopedLeafProof::from_grant(kind, a_leaf.data.peer, b_leaf.clone(), &holder_grant).is_ok());
        drop((a, creator));

        let after = group::Roster::new(vec![next_leaf.clone(), b_leaf.clone(), c_leaf.clone()])?;
        let intent = Replacement { parent, before: &before, after: &after,
            holder: &b_leaf, removed: a_leaf.data.id, added: &next_leaf, added_package: package_id };
        let holder_snapshot = b.snapshot()?;
        let wrong = Replacement { parent, before: &before, after: &after,
            holder: &c_leaf, removed: a_leaf.data.id, added: &next_leaf, added_package: package_id };
        assert!(b.replace_leaf(&wrong, &next_package).is_err());
        let wrong_package = Replacement { added_package: [0; 32], ..intent };
        assert!(b.replace_leaf(&wrong_package, &next_package).is_err());
        assert_eq!(&*b.snapshot()?, &*holder_snapshot);
        let stage = b.replace_leaf(&intent, &next_package).with_context(|| format!("MLS replacement case {number}"))?;
        let wire_stage = recover::Stage {
            intent: checked.digest(), head: stage.head,
            roster: group::digest(b"kg/room-recovery/roster/v1", &group::encode(&after, group::MAX_CONTROL)?),
            commit: group::digest(b"kg/room-recovery/commit/v1", &stage.commit),
            welcome: group::digest(b"kg/room-recovery/welcome/v1", &stage.welcome),
        };
        let holder_stage = checked.sign_stage(&holder, wire_stage.clone(), true)?;
        let candidate_stage = checked.sign_stage(&successor, wire_stage, false)?;
        let decision = checked.decide(&holder, &holder_stage, &candidate_stage)?;
        let result = checked.check_decision(&holder_stage.data, &decision)?;
        let proof = recover::ConfirmedCreatorLeaf { proof: successor_proof, intent: intent_proof,
            holder_stage, candidate_stage, decision };
        assert!(proof.check(&policy, parent, roster_id, stage.head, [0; 32]).is_err());
        assert_eq!(proof.check(&policy, parent, roster_id, stage.head, result)?.floor(), next_grant.floor());
        let reader_snapshot = c.snapshot()?;
        assert!(WorkingMls::restore(room, &reader_snapshot)?
            .advance_replacement(&wrong_package, stage.head, &stage.commit).is_err());
        assert!(WorkingMls::restore(room, &reader_snapshot)?
            .advance_replacement(&wrong, stage.head, &stage.commit).is_err());
        let wrong_sender = WorkingMls::restore(room, &successor_seed)?;
        assert!(wrong_sender.welcome(&stage.welcome, a_leaf.data.peer, &next_leaf, stage.head, &after).is_err());

        let next = WorkingMls::restore(room, &successor_seed)?;
        next.welcome(&stage.welcome, b_leaf.data.peer, &next_leaf, stage.head, &after)?;
        let c = WorkingMls::restore(room, &reader_snapshot)?;
        c.advance_replacement(&intent, stage.head, &stage.commit)?;
        let c = WorkingMls::restore(room, &c.snapshot()?)?;
        let b = WorkingMls::restore(room, &b.snapshot()?)?;
        let next = WorkingMls::restore(room, &next.snapshot()?)?;
        let (sent, ciphertext) = text_in(&next, &successor, &next_leaf, stage.head, 41, event_domain)?;
        assert_eq!(b.decrypt_in(&next_leaf, stage.head, &ciphertext, event_domain)?, sent);
        assert_eq!(c.decrypt_in(&next_leaf, stage.head, &ciphertext, event_domain)?, sent);
        assert!(c.decrypt_in(&a_leaf, stage.head, &old_ciphertext, event_domain).is_err());
        println!("RECOVERY_ROOM_MLS synthetic_case={number} signed_policy=true exact_package=true creator_leaf_changed=true retained_reader=true");
    }
    Ok(())
}
