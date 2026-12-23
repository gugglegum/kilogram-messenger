//! Owner/Vault and OpenMLS on disposable profiles. This test orders the
//! already authenticated turns. Actual carrier admission is a separate case.
use super::*;
use crate::ordered_dialog::runtime2::groups::legacy_conversion::SelectedConversionTurn;
use kilogram_protocol::legacy_room_conversion_v1 as conversion;

#[test]
fn legacy_group_conversion_keeps_the_same_room_after_reopen() -> Result<()> {
    convert_room(Kind::Group)
}

#[test]
fn legacy_channel_conversion_keeps_one_publisher_after_reopen() -> Result<()> {
    convert_room(Kind::Channel)
}

fn initialize_conversion_layout(owner: &mut Owner2) -> Result<()> {
    revision_layout(owner)?;
    reading_room_layout(owner)?;
    for (marker, layout, operation) in [
        (242, db::RuntimeRepository::replies_layout as fn(&db::RuntimeRepository) -> db::Result<store::Layout>,
            db::AccountOperation::InitializeReplies as fn(store::GroupsUpgrade) -> db::AccountOperation),
        (243, db::RuntimeRepository::reactions_layout, db::AccountOperation::InitializeReactions),
        (244, db::RuntimeRepository::forwarding_layout, db::AccountOperation::InitializeForwarding),
        (245, db::RuntimeRepository::notifications_layout, db::AccountOperation::InitializeNotifications),
        (246, db::RuntimeRepository::recovery_continuity_layout, db::AccountOperation::InitializeRecoveryContinuity),
    ] {
        let before = layout(&owner.repository)?;
        let token = [marker; 32];
        owner.repository.account_commit(before.generation, token, operation(store::GroupsUpgrade {
            source_generation: before.generation, source_digest: before.digest, token,
        }), &mut || Ok(()))?;
    }
    owner.recover()
}

fn convert_room(kind: Kind) -> Result<()> {
    let disposable = disposable()?;
    let path = disposable.path();
    let a = Member::new(path, "conversion-creator-root", 71)?;
    let b = Member::new(path, "conversion-holder-root", 72)?;
    let homes = [path.join("conversion-creator"), path.join("conversion-holder")];
    let roots = [path.join("conversion-creator-root"), path.join("conversion-holder-root")];
    let mut creator = a.owner(&homes[0], true)?;
    let mut holder = b.owner(&homes[1], true)?;
    for (owner, root) in [(&mut creator, &roots[0]), (&mut holder, &roots[1])] {
        initialize_conversion_layout(owner)?;
        owner.recovery_root_dir = Some(root.clone());
    }
    let id = [210; 32];
    let alice = peer(&a.credential()?);
    let bob = peer(&b.credential()?);
    let genesis = Signed::new(&a.device, kind.genesis(false),
        group::Genesis { group: id, title: "Disposable Legacy recovery room".into(), creator: alice }, 1024)?;
    let first = WorkingMls::empty(id);
    let second = WorkingMls::empty(id);
    let old_a = first.create_leaf_in(&a.device, alice, [8; 32], [0; 32], kind.leaf(true))?;
    let old_b = second.create_leaf_in(&b.device, bob, [9; 32], [13; 32], kind.leaf(false))?;
    first.create(&old_a)?;
    let (parent, _, welcome) = first.add(&old_a, &old_b, &second.key_package(&old_b)?)?;
    let roster = group::Roster::new(vec![old_a.clone(), old_b.clone()])?;
    second.welcome(&welcome, alice, &old_b, parent, &roster)?;
    for (owner, leaf, provider) in [(&mut creator, &old_a, &first), (&mut holder, &old_b, &second)] {
        if kind == Kind::Group {
            install(owner, &genesis, parent, leaf.clone(), roster.clone(), provider)?;
        } else {
            install_channel(owner, &genesis, parent, &roster, leaf.clone(), provider)?;
        }
    }
    let old_event = if kind == Kind::Group {
        let (id, frame) = queue_original(&mut creator, bob, id, [99; 16], "Old authenticated original")?;
        let ack = holder.group_ingest_from(alice, frame)?.context("Old original receipt")?;
        creator.group_ingest_from(bob, ack)?;
        Some(id)
    } else {
        None
    };
    let holder_leaf = old_b.data.id;
    let shown = group::digest(b"kg/legacy-room-conversion/choose-current-holder/v1",
        &postcard::to_allocvec(&(id, parent, alice, holder_leaf))?);
    creator.begin_legacy_room_conversion(id, parent, holder_leaf, shown, shared_admin::random()?)
        .context("Prepare the old creator and its replacement seat")?;
    let a_seat = creator.repository.legacy_room_local_seat(id)?.context("Creator seat")?;
    assert_eq!(a_seat.offer.data.seat.scoped.leaf().data.invitation, [0; 32]);
    let chosen = Owner2::legacy_room_choice(&record(&holder, id)?, &a_seat.request)?;
    holder.select_legacy_room_seat(id, parent, a_seat.request.clone(), chosen, shared_admin::random()?)
        .context("Prepare the current holder seat")?;
    let b_seat = holder.repository.legacy_room_local_seat(id)?.context("Holder seat")?;
    assert_ne!(b_seat.offer.data.seat.scoped.leaf().data.invitation, [0; 32]);
    let request = conversion::ConversionRequest::verify(&a_seat.request, &genesis, parent, &roster)?;
    let mut offers = vec![a_seat.offer.clone(), b_seat.offer.clone()];
    offers.sort_unstable_by_key(|row| row.data.seat.old);
    let plan = request.plan(&offers)?;
    let mut votes = Vec::new();
    for (owner, old) in [(&mut creator, &old_a), (&mut holder, &old_b)] {
        let generation = owner.repository.recovery_settings()?.generation;
        let shown = db::groups::LegacyConversionVote::display(&a_seat.request, &plan, old.data.id, generation)?;
        owner.approve_legacy_conversion_plan(id, parent, plan.clone(), shown, shared_admin::random()?)
            .context("Retain the selected plan and reserve the detached stage")?;
        votes.push(owner.repository.legacy_conversion_vote(id)?.context("Durable local approval")?.approval);
        let locked = record(owner, id)?;
        let next = Change::edit(locked.clone())?;
        assert!(owner.save_group(next).is_err());
        assert_eq!(record(owner, id)?, locked);
    }
    let checked = plan.check(&genesis, parent, &roster)?;
    let prefix = if kind == Kind::Channel {
        let ae = creator.repository.channel_epoch(id, parent)?;
        let prefix = checked.legacy_channel_prefix(ae.positions, &a.device)?;
        let vote = holder.repository.legacy_conversion_vote(id)?.context("Reader approval after confirmed plan")?;
        let displayed = db::groups::LegacyConversionVote::display(&a_seat.request, &plan, old_b.data.id, vote.generation)?;
        assert!(holder.legacy_prefix_receipt(id, displayed)?.is_none());
        let received = holder.confirm_legacy_conversion_prefix(id, displayed, &prefix)?;
        let mut stale = displayed;
        stale[0] ^= 1;
        assert!(holder.legacy_prefix_receipt(id, stale)?.is_none());
        let receipt = holder.legacy_prefix_receipt(id, displayed)?.context("Replay the reader receipt in a later ordinary turn")?;
        assert!(receipt == received);
        holder.invalidate();
        assert!(holder.legacy_prefix_receipt(id, displayed)?.is_none());
        assert!(holder.confirm_legacy_conversion_prefix(id, displayed, &prefix)? == receipt);
        assert!(holder.legacy_prefix_receipt(id, displayed)?.is_some_and(|again| again == receipt));
        Some(conversion::LegacyChannelConversionPrefix { prefix, readers: group::Limited::new(vec![receipt])? })
    } else { None };
    votes.sort_unstable_by_key(|row| row.old.data.old);
    let approvals = group::Limited::new(votes)?;
    for owner in [&mut creator, &mut holder] {
        owner.start_legacy_conversion_stage(id, plan.clone(), approvals.clone(), prefix.clone(), shared_admin::random()?)
            .context("Create the protected detached stage")?;
    }
    let stage = |owner: &Owner2| -> Result<_> {
        owner.repository.legacy_conversion_stage(id)?.context("Durable transition state")
    };
    let holder_start = stage(&holder)?.stamp()?;
    assert!(stage(&holder)?.turn.prepared.is_empty());
    drop(holder);
    let mut holder = b.owner(&homes[1], false)?;
    holder.recovery_root_dir = Some(roots[1].clone());
    assert_eq!(stage(&holder)?.stamp()?, holder_start);
    let first = holder.fixture_resume_legacy_holder_start(id, alice, a_seat.offer.data.package.clone())
        .context("Reopened holder requests the exact approved start")?;
    let incoming = SelectedConversionTurn::Receive { stage: Box::new(first.clone()) };
    creator.step_legacy_conversion(id, stage(&creator)?.stamp()?, incoming, shared_admin::random()?)
        .context("Creator retains its exact replacement turn")?;
    let first_committed = stage(&creator)?.stamp()?;
    drop(creator);
    let mut creator = a.owner(&homes[0], false)?;
    creator.recovery_root_dir = Some(roots[0].clone());
    assert_eq!(stage(&creator)?.stamp()?, first_committed);
    assert_eq!(record(&creator, id)?.head, parent);
    let next = creator.step_legacy_conversion(id, first_committed,
        SelectedConversionTurn::Prepare { package: b_seat.offer.data.package.to_vec() }, shared_admin::random()?)
        .context("New creator prepares the exact holder replacement")?;
    holder.step_legacy_conversion(id, stage(&holder)?.stamp()?,
        SelectedConversionTurn::Receive { stage: Box::new(next.clone()) }, shared_admin::random()?)
        .context("Holder retains its replacement turn")?;
    let anchor = creator.sign_legacy_conversion_anchor(id, stage(&creator)?.stamp()?)?;
    let receipt_a = creator.legacy_conversion_installed(id)?;
    let receipt_b = holder.legacy_conversion_installed(id)?;
    let mut receipts = vec![receipt_a.clone(), receipt_b.clone()];
    receipts.sort_unstable_by_key(|row| plan.seats.iter().find(|seat| seat.scoped.leaf().data.id == row.data.leaf).map(|seat| seat.old));
    let last = stage(&creator)?.stamp()?;
    let before = record(&creator, id)?;
    let generation = creator.repository.generation();
    assert!(creator.finish_legacy_conversion(id, last, group::Limited::new(vec![receipt_b])?,
        anchor.clone(), shared_admin::random()?).is_err());
    assert_eq!(creator.repository.generation(), generation);
    assert_eq!(record(&creator, id)?, before);
    assert_eq!(stage(&creator)?.stamp()?, last);
    creator.finish_legacy_conversion(id, last, group::Limited::new(receipts)?, anchor.clone(), shared_admin::random()?)
        .context("Commit the fully approved original room")?;
    let notice = creator.repository.legacy_conversion_readback(id)?.context("Retained final result")?.notice().clone();
    assert_eq!(notice.anchor, anchor);
    let old_holder = record(&holder, id)?;
    assert_eq!(old_holder.head, parent);
    let mut different = notice.clone();
    different.request[0] ^= 1;
    let turn = crate::ordered_dialog::runtime2::recovery_readout::StreamTurn::bounded();
    let generation = holder.repository.generation();
    assert!(holder.accept_legacy_conversion_notice(&old_holder, different, &turn.0).is_err());
    assert_eq!(holder.repository.generation(), generation);
    holder.accept_legacy_conversion_notice(&old_holder, notice.clone(), &turn.0)
        .context("Apply the exact final notice or read it back")?;
    let generation = holder.repository.generation();
    holder.accept_legacy_conversion_notice(&old_holder, notice.clone(), &turn.0)
        .context("Apply the exact final notice or read it back")?;
    assert_eq!(holder.repository.generation(), generation);
    for owner in [&creator, &holder] {
        let converted = record(owner, id)?;
        assert!(converted.current_scoped()? && !converted.scoped_at(parent)?);
        assert_eq!(converted.opening()?, &genesis);
        assert_eq!(converted.id(), id);
        assert!(owner.repository.legacy_conversion_readback(id)?.is_some_and(|saved| saved.notice() == &notice));
        assert_eq!(converted.head, next.stage.data.child);
        assert_eq!(converted.roster, next.after);
        assert_eq!(converted.creator_at(parent), alice);
        assert_eq!(converted.creator(), a_seat.offer.data.seat.scoped.leaf().data.peer);
        if let Some(event) = old_event {
            assert!(owner.repository.group_event(id, event)?.is_some());
        } else {
            assert_eq!(owner.repository.channel_epoch(id, parent)?.prefix, prefix.as_ref().map(|p| p.prefix.clone()));
        }
    }
    drop((creator, holder));
    for (member, home) in [(&a, &homes[0]), (&b, &homes[1])] {
        let reopened = member.owner(home, false)?;
        let converted = record(&reopened, id)?;
        assert_eq!(converted.head, next.stage.data.child);
        assert!(converted.current_scoped()? && reopened.group_protect(id)?.scoped_identity().is_some());
        assert!(reopened.repository.legacy_conversion_stage(id)?.is_none());
    }
    println!("LEGACY_ROOM_CONVERSION same_room=true checked_group_or_channel=true durable_stage_reopen=true");
    Ok(())
}
