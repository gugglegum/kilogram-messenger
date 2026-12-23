//! Controlled replacement credential and display, with actual Owner, Vault
//! and MLS transitions. Peer routing is qualified separately.
use super::*;
use crate::ordered_dialog::runtime2::{
    groups::recovery_holder::{RoomHolderApproval, RoomHolderIntent},
    groups_mls::WorkingMls,
    owner_scoped::LocalScopedDevice,
    recovery_readout::StreamTurn,
};
use kilogram_protocol::{channels_v1::Kind, recovery_room_v1 as room};

const REQUEST: [u8; 16] = [226; 16];

#[test]
fn scoped_room_recovery_holder_stages_and_commits_same_room() -> Result<()> {
    std::thread::Builder::new()
        .name("scoped-room-recovery-holder".into())
        .stack_size(12 * 1024 * 1024)
        .spawn(|| {
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()?
                .block_on(async {
                    for kind in [Kind::Group, Kind::Channel] {
                        let OnlineScoped {
                            mut actors, slots, ..
                        } = online_scoped_accounts_features(false, false, true, true, true).await?;
                        let result = exercise(&mut actors, &slots, kind).await;
                        let cleanup = actors.close().await;
                        result.and(cleanup)?;
                    }
                    Ok(())
                })
        })?
        .join()
        .map_err(|_| anyhow::anyhow!("Controlled holder fixture panicked"))?
}

async fn exercise(actors: &mut Accounts, slots: &[Vec<u8>], kind: Kind) -> Result<()> {
    let source = actors.handles[0].clone();
    let holder = actors.handles[1].clone();
    let root_path = actors._dir.path().join("a/root");
    let room_id = source
        .call({
            let root_path = root_path.clone();
            move |owner| {
                owner.create_scoped_room(&root_path, [224; 16], "Recovery holder test".into(), kind)
            }
        })
        .await?;
    let reader = add_scoped_member(actors, room_id, slots[0][0], 1, 1).await?;
    let head = reader.head;
    let b_leaf = reader
        .local
        .context("Continuing holder leaf absent")?
        .data
        .id;
    let original = source
        .call(move |owner| {
            let body = "Retained original from the old creator".into();
            if kind == Kind::Group {
                owner.send_group(room_id, head, [225; 16], body)
            } else {
                let view = owner.group_view()?;
                let row = view["groups"]
                    .as_array()
                    .context("Channel cards")?
                    .iter()
                    .find(|row| row["id"] == hex(&room_id))
                    .context("Channel audience")?;
                owner.publish_channel_text(
                    room_id,
                    serde_json::from_value(row["channel_audience"].clone())?,
                    [225; 16],
                    [113; 32],
                    body,
                )
            }
        })
        .await?;
    wait_room_message(&holder, room_id, original).await?;
    for actor in [&source, &holder] {
        actor.call(migrate).await?;
    }
    let policy = source
        .call(move |owner| owner.propose_room_recovery_policy(room_id, head, 1, b_leaf, false))
        .await?;
    let mut votes = Vec::new();
    for actor in [&source, &holder] {
        let policy = policy.clone();
        votes.push(
            actor
                .call(move |owner| {
                    let displayed = owner.room_recovery_policy_display(&policy)?;
                    owner.approve_room_recovery_policy(displayed, &policy, shared_admin::random()?)
                })
                .await?,
        );
    }
    let proof = db::groups::RecoveryPolicyProof {
        policy: policy.clone(),
        receipts: group::Limited::new(votes)?,
    };
    for actor in [&source, &holder] {
        let proof = proof.clone();
        actor
            .call(move |owner| {
                owner.save_room_recovery_policy_exact(proof, shared_admin::random()?)
            })
            .await?;
    }
    prepare_room_route(&source, &holder, &proof).await?;
    let to_candidate = proof.clone();
    let (candidate, signer, candidate_workspace) = source
        .call(move |owner| {
            let record = owner
                .repository
                .group_record(room_id)?
                .context("Old exact room")?;
            let identity = owner.scoped_room_for(&record)?.context("Old scoped room")?;
            let descriptor = identity.recovery_descriptor(&record)?;
            let current = &policy.data;
            let old = current
                .members
                .iter()
                .find(|row| row.leaf == current.creator)
                .context("Old creator floor")?;
            let root = kilogram_identity::AccountRootState::load(&root_path)?;
            let cert = DeviceCertificate::decode_and_verify(
                &owner.repository.account_profile()?.enrollment.certificate,
            )?;
            let scoped = LocalScopedDevice::recover_from_descriptor(
                &root,
                &cert,
                &descriptor,
                old.floor,
                old.floor,
            )?;
            let grant = scoped.grant();
            let signer = scoped.room_keys()?.signer();
            let workspace = WorkingMls::empty(room_id);
            let leaf = workspace.create_leaf_in(
                &signer,
                group::scoped::peer(grant)?,
                room::successor_leaf_id(grant)?,
                [0; 32],
                kind.leaf(true),
            )?;
            let package = workspace.key_package(&leaf)?;
            let policy_key = room::Policy::verify(
                &to_candidate.policy,
                &to_candidate.receipts,
                &current.members,
                current.creator,
                current.roster,
            )?
            .digest();
            let intent = room::Intent {
                request: REQUEST,
                room: room_id,
                genesis: current.genesis,
                parent: head,
                roster: current.roster,
                policy: policy_key,
                old_leaf: old.leaf,
                new_leaf: room::Membership {
                    leaf: leaf.data.id,
                    device: leaf.data.peer.device,
                    floor: grant.floor(),
                },
                key_package: group::digest(b"kg/room-recovery/key-package/v1", &package),
                next_routes: [[110; 32], [111; 32]],
            }
            .sign(&signer)?;
            let successor = room::SuccessorLeafProof::from_grant(leaf, grant)?;
            Ok((
                RoomHolderIntent {
                    intent,
                    successor,
                    key_package: group::Limited::new(package)?,
                },
                signer,
                workspace.storage_snapshot()?,
            ))
        })
        .await?;

    // The test supplies an already verified local decision to the holder.
    // The original device is still actually shut down before the staged turn.
    source.stop.store(true, Ordering::Release);
    actors.stops[0].send_replace(true);
    actors.endpoints[0].close().await;
    tokio::time::timeout(std::time::Duration::from_secs(8), async {
        while let Some(joined) = actors.tasks[0].join_next().await {
            joined?;
        }
        Ok::<(), anyhow::Error>(())
    })
    .await??;
    actors
        .threads
        .remove(0)
        .join()
        .map_err(|_| anyhow::anyhow!("Old room Owner panicked"))?;

    let intent = candidate.intent.clone();
    let successor = candidate.successor.clone();
    let scope = db::RecoveryScope::Room {
        room: room_id,
        leaf: b_leaf,
        revision: 1,
    };
    let (checked_stage, approval, before, previous_history) = holder
        .call(move |owner| {
            let view = owner.discovery_settings_view()?;
            let permitted = owner.set_recovery_network(
                view.generation,
                true,
                Some(scope),
                shared_admin::random()?,
            )?;
            let enabled = owner.set_recovery_network(
                permitted.generation,
                true,
                None,
                shared_admin::random()?,
            )?;
            let record = owner
                .repository
                .group_record(room_id)?
                .context("Holder record")?;
            let old = owner
                .repository
                .group_secrets(room_id)?
                .context("Holder MLS")?;
            let history = owner.repository.group_history(room_id, &[original])?;
            ensure!(history.len() == 1);
            let known = owner
                .repository
                .room_recovery_current_policy(room_id)?
                .context("Holder policy")?;
            let policy_data = &known.policy.data;
            let checked = room::Policy::verify(
                &known.policy,
                &known.receipts,
                &policy_data.members,
                policy_data.creator,
                policy_data.roster,
            )?
            .check_creator_successor(
                &candidate.intent,
                &candidate.successor,
                record.head,
                policy_data.roster,
                candidate.intent.data.key_package,
            )?;
            let approval = RoomHolderApproval {
                scope,
                settings_generation: enabled.generation,
                endpoint: *owner
                    .endpoint
                    .as_ref()
                    .context("Held endpoint")?
                    .1
                    .id
                    .as_bytes(),
                displayed: checked.digest(),
                expires: now()?.checked_add(120).context("Bounded holder approval")?,
            };
            let guard = StreamTurn::bounded();
            let stage = owner.stage_room_creator_exact(
                &approval,
                candidate,
                shared_admin::random()?,
                &guard.0,
            )?;
            ensure!(
                owner
                    .repository
                    .group_secrets(room_id)?
                    .is_some_and(|bytes| bytes == old)
                    && owner
                        .repository
                        .group_record(room_id)?
                        .is_some_and(|new| new.head == record.head && new.roster == record.roster)
            );
            owner.recover()?;
            let retained = owner
                .repository
                .room_recovery_holder_stage(room_id, REQUEST)?
                .context("Stored room stage")?;
            ensure!(retained.stage == stage);
            Ok((
                stage,
                approval,
                record,
                group::encode(&history[0].0, group::MAX_CONTROL)?,
            ))
        })
        .await?;
    let policy_data = &proof.policy.data;
    let checked = room::Policy::verify(
        &proof.policy,
        &proof.receipts,
        &policy_data.members,
        policy_data.creator,
        policy_data.roster,
    )?
    .check_creator_successor(
        &intent,
        &successor,
        before.head,
        policy_data.roster,
        intent.data.key_package,
    )?;
    let consent = checked.sign_stage(&signer, checked_stage.data.clone(), false)?;
    let accepted_child = checked_stage.data.head;
    let candidate_peer = successor.leaf().data.peer;
    let (outcome, saved_roster) = holder
        .call(move |owner| {
            let stale_turn = StreamTurn::bounded();
            let stale = stale_turn.0.clone();
            drop(stale_turn);
            ensure!(
                owner
                    .commit_room_creator_exact(
                        &approval,
                        REQUEST,
                        consent.clone(),
                        shared_admin::random()?,
                        &stale
                    )
                    .is_err()
            );
            ensure!(
                owner
                    .repository
                    .group_record(room_id)?
                    .is_some_and(|new| new.head == before.head)
            );
            let current = StreamTurn::bounded();
            owner.commit_room_creator_exact(
                &approval,
                REQUEST,
                consent,
                shared_admin::random()?,
                &current.0,
            )?;
            owner.recover()?;
            let after = owner
                .repository
                .group_record(room_id)?
                .context("Recovered room after reopen")?;
            ensure!(
                after.head == accepted_child
                    && after.local == before.local
                    && after.origin == before.origin
                    && after.creator() == candidate_peer
                    && after.roster.len() == before.roster.len()
            );
            ensure!(owner.group_self_for(&after)? == before.local.context("Old holder")?.data.peer);
            let history = owner.repository.group_history(room_id, &[original])?;
            ensure!(
                history.len() == 1
                    && group::encode(&history[0].0, group::MAX_CONTROL)? == previous_history
            );
            ensure!(
                owner
                    .repository
                    .room_recovery_holder_stage(room_id, REQUEST)?
                    .is_none()
            );
            let first = owner
                .repository
                .room_recovery_commit_record(room_id, REQUEST)?
                .context("Durable room result")?;
            let second = owner
                .repository
                .room_recovery_commit_record(room_id, REQUEST)?
                .context("Exact room readback")?;
            ensure!(
                first.decision == second.decision
                    && first.commit == second.commit
                    && first.welcome == second.welcome
            );
            Ok((first, after.roster))
        })
        .await?;
    let candidate = WorkingMls::restore(room_id, &candidate_workspace)?;
    let holder_peer = saved_roster
        .iter()
        .find(|leaf| leaf.data.id == b_leaf)
        .context("Holder peer retained")?
        .data
        .peer;
    candidate.welcome(
        &outcome.welcome,
        holder_peer,
        successor.leaf(),
        accepted_child,
        &saved_roster,
    )?;
    println!(
        "RECOVERY_ROOM_OWNER kind={kind:?} controlled_auth=true staged_unchanged=true stale_turn_refused=true exact_old_history=true committed_reopen=true same_room=true candidate_welcome=true"
    );
    Ok(())
}

async fn prepare_room_route(
    source: &Handle2,
    holder: &Handle2,
    proof: &db::groups::RecoveryPolicyProof,
) -> Result<()> {
    use crate::ordered_dialog::runtime2::groups::recovery_routes::{
        RoomPreparationTurn,
    };
    use kilogram_state::{RecoveryCardState, RecoveryCatalogue, RecoveryRoom, RecoveryRoomRole, ScopedRecoveryCompanion};

    let current = &proof.policy.data;
    let scope = room::Policy::verify(
        &proof.policy, &proof.receipts, &current.members, current.creator, current.roster,
    )?.digest();
    let room_id = current.room;
    let creator = current.creator;
    let holder_leaf = current.holder;
    let expires = now()?.checked_add(120).context("Fixture room route window")?;
    let admission = |endpoint, local, peer| RoomPreparationTurn {
        room: room_id, expected_policy: scope, local, peer, endpoint, expires,
    };
    let mut leaves = [creator, holder_leaf];
    leaves.sort_unstable();
    let mut subject = room::RoomRoute {
        request: [227; 16],
        room: room_id,
        genesis: current.genesis,
        policy: scope,
        revision: current.revision,
        head: current.head,
        leaves,
        routes: [[0; 32]; 2],
    };
    let mut prepared = std::collections::BTreeMap::new();
    for (actor, local, peer) in [(source, creator, holder_leaf), (holder, holder_leaf, creator)] {
        let proposal = subject.clone();
        let (endpoint, key) = actor.call(move |owner| {
            let endpoint = *owner.endpoint.as_ref().context("Current account endpoint")?.1.id.as_bytes();
            let allowed = RoomPreparationTurn { room: room_id, expected_policy: scope, local, peer, endpoint, expires };
            let turn = StreamTurn::bounded();
            let first = owner.prepare_room_route_direction(&allowed, &proposal, &turn.0)?;
            owner.recover()?;
            let restored = owner.prepare_room_route_direction(&allowed, &proposal, &turn.0)?;
            ensure!(first == restored, "Replayed room direction changed");
            let different = room::RoomRoute { request: [228; 16], ..proposal };
            ensure!(owner.prepare_room_route_direction(&allowed, &different, &turn.0).is_err());
            Ok((endpoint, restored))
        }).await?;
        prepared.insert(local, (endpoint, key));
    }
    let directions = leaves.map(|leaf| prepared[&leaf].1.clone());
    subject.routes = [directions[0].commitment()?, directions[1].commitment()?];
    let mut votes = Vec::new();
    for local in leaves {
        let (actor, peer) = if local == creator { (source, holder_leaf) } else { (holder, creator) };
        let allowed = admission(prepared[&local].0, local, peer);
        let value = subject.clone();
        votes.push(actor.call(move |owner| {
            let turn = StreamTurn::bounded();
            owner.sign_room_preparation_route(&allowed, &value, &turn.0)
        }).await?);
    }
    let pair: [_; 2] = votes.try_into().map_err(|_| anyhow::anyhow!("Two route votes"))?;
    let mut ready = std::collections::BTreeMap::new();
    for (actor, local, peer) in [(source, creator, holder_leaf), (holder, holder_leaf, creator)] {
        let selected = admission(prepared[&local].0, local, peer);
        let pair = pair.clone();
        let directions = directions.clone();
        ready.insert(local, actor.call(move |owner| {
            let turn = StreamTurn::bounded();
            owner.save_room_preparation_directions(&selected, pair, directions, shared_admin::random()?, &turn.0)
        }).await?);
    }
    let (room, descriptor) = source.call(move |owner| {
        let record = owner.repository.group_record(room_id)?.context("Room before route confirmation")?;
        let identity = owner.scoped_room_for(&record)?.context("Scoped room")?;
        let descriptor = identity.recovery_descriptor(&record)?;
        let channel = record.kind()? == Kind::Channel;
        let saved = RecoveryRoom {
            room: room_id, genesis_digest: record.genesis_digest()?,
            head: record.head, title: record.title().to_owned(), channel,
            leaf: Some(creator),
            role: Some(if channel { RecoveryRoomRole::Publisher } else { RecoveryRoomRole::Creator }),
            scoped: Some(descriptor.scope),
            state: RecoveryCardState::Active,
        };
        ensure!(owner.repository.exportable_room_preparation(&saved)?.is_none());
        Ok((saved, descriptor))
    }).await?;
    for (actor, local, peer) in [(source, creator, holder_leaf), (holder, holder_leaf, creator)] {
        let selected = admission(prepared[&local].0, local, peer);
        let own = ready[&local].clone();
        let actual = ready[&peer].clone();
        actor.call(move |owner| {
            let turn = StreamTurn::bounded();
            ensure!(owner.record_room_preparation_ready(&selected, own, shared_admin::random()?, &turn.0).is_err());
            owner.record_room_preparation_ready(&selected, actual, shared_admin::random()?, &turn.0)
        }).await?;
    }
    let expected_key = prepared[&holder_leaf].1.clone();
    let local_publication = prepared[&creator].1.clone();
    source.call(move |owner| {
        owner.recover()?;
        let prepared = owner.repository.exportable_room_preparation(&room)?.context("Durable room route")?;
        let [route] = prepared.routes() else { anyhow::bail!("One exact room route"); };
        ensure!(route.peer()? == holder_leaf && route.peer_read_key() == &expected_key
            && !route.peer_read_key().shares_material(&local_publication));
        let catalogue = RecoveryCatalogue::new(Vec::new(), vec![room])?.with_prepared_rooms(vec![prepared])?;
        let companion = ScopedRecoveryCompanion::new(1, vec![descriptor])?.with_catalogue(catalogue)?;
        let package = [229; 32];
        let passphrase = b"synthetic room route qualification";
        let sealed = companion.seal(package, passphrase)?;
        let opened = ScopedRecoveryCompanion::open(&sealed, package, 1, passphrase)?;
        ensure!(opened == companion);
        Ok(())
    }).await?;
    println!("ROOM_PREPARATION_STORED local_direction_reopen=true different_request_refused=true both_exact_routes=true peer_read_only=true reopen=true encrypted_readback=true");
    Ok(())
}
