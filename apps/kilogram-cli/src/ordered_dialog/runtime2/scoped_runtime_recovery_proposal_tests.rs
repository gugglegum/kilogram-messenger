//! Actual preparation and restored Owner proposal over the isolated DHT.
//! The initial ordinary scoped pair uses the shared synthetic fixture.
use super::*;
use crate::account_recovery::{self, Files, RestoreStatus, Secrets};
use crate::ordered_dialog::runtime2::{account_rendezvous, runtime::{DialBudget, spawn_manual}};
use kilogram_bootstrap_contract::{ACCOUNT_BOOTSTRAP_MODE, AccountBootstrapPublic};
use kilogram_first_dialog::account::Profile;
use kilogram_runtime_ipc::{
    account3::Profile3Document,
    ordered2::{ProfileRoute2, ProfileRoutePolicy2},
};
use kilogram_state::ScopedRecoveryFiles;

#[test]
fn scoped_recovery_restored_owner_finds_previous_card_without_old_endpoint() -> Result<()> {
    run(FinalTurn::Immediate)
}

#[test]
fn scoped_recovery_reads_single_prepared_after_lost_promotion_reply() -> Result<()> {
    run(FinalTurn::HeldReply)
}

#[test]
fn legacy_recovery_restores_the_same_card_without_external_invitation() -> Result<()> {
    std::thread::Builder::new().name("legacy-recovery-restored-proposal".into())
        .stack_size(12 * 1024 * 1024).spawn(|| {
            tokio::runtime::Builder::new_current_thread().enable_all().build()?.block_on(case_with_carrier(FinalTurn::HeldReply, true, false))
        })?.join().map_err(|_| anyhow::anyhow!("Restored Legacy proposal fixture panicked"))?
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum FinalTurn {
    Immediate,
    HeldReply,
    RefusalBeforePrepared,
}

#[test]
fn scoped_recovery_reconciles_refusal_before_local_prepared() -> Result<()> {
    run(FinalTurn::RefusalBeforePrepared)
}

fn run(finishing: FinalTurn) -> Result<()> {
    std::thread::Builder::new()
        .name("scoped-recovery-restored-proposal".into())
        .stack_size(12 * 1024 * 1024)
        .spawn(move || {
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()?
                .block_on(case_with_carrier(finishing, false, false))
        })?
        .join()
        .map_err(|_| anyhow::anyhow!("Restored proposal fixture panicked"))?
}

#[test]
fn scoped_recovery_updates_the_bundle_from_the_ordinary_successor() -> Result<()> {
    std::thread::Builder::new().name("repeat-recovery-preparation".into())
        .stack_size(12 * 1024 * 1024).spawn(|| {
            tokio::runtime::Builder::new_current_thread().enable_all().build()?.block_on(case_with_carrier(FinalTurn::HeldReply, false, true))
        })?.join().map_err(|_| anyhow::anyhow!("Repeated recovery preparation fixture panicked"))?
}

#[test]
fn legacy_reprepared_bundle_keeps_original_label_and_neighbor() -> Result<()> {
    std::thread::Builder::new().name("legacy-repeat-recovery-preparation".into())
        .stack_size(12 * 1024 * 1024).spawn(|| {
            tokio::runtime::Builder::new_current_thread().enable_all().build()?.block_on(case_with_carrier(FinalTurn::HeldReply, true, true))
        })?.join().map_err(|_| anyhow::anyhow!("Repeated Legacy preparation fixture panicked"))?
}

async fn case_with_carrier(finishing: FinalTurn, legacy: bool, reprepare: bool) -> Result<()> {
    let disposable = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../.tmp/usable-peer-chat")
        .canonicalize()?;
    let dir = tempfile::Builder::new()
        .prefix("gui-public-restored-proposal-")
        .tempdir_in(disposable)?;
    let home = dir.path().canonicalize()?.join("a");
    let workspace = home.join("account-fixture");
    std::fs::create_dir_all(&workspace)?;
    let route = transport::RouteConfig2 {
        policy: kilogram_transport_iroh::RoutePolicy::DirectOnly,
        bind: Some("127.0.0.1:0".parse()?),
        relay: None,
    };
    let root_dir = workspace.join("account-root");
    let (root, phrase) = AccountRootState::create_recoverable(&root_dir)?;
    let (mut actors, slots, account_id, certificate, protection): (_, _, _, _, String) = if legacy {
        let a = Identity::with_root(root_dir.clone(), root)?;
        let account_id = a.root.account_id();
        let certificate = a.credential.certificate().clone();
        a.root.publish_device_list(std::slice::from_ref(&certificate))?;
        let protection = a.root.key_protection().as_str().into();
        let b = Identity::new(dir.path().join("root-b"))?;
        let c = Identity::new(dir.path().join("root-c"))?;
        let actors = Accounts::with_legacy_fixture(dir, [a, b, c], workspace.join("device"), true, true).await?;
        (actors, vec![vec![0, 1, 2, 3], vec![0, 1], vec![0, 1]], account_id, certificate, protection)
    } else {
        let mut original = account_with_root(workspace.join("device"), 11, &route, root)?;
        original.owner.recovery_root_dir = Some(root_dir.clone());
        let account_id = original.root.account_id();
        let certificate = original.certificate.clone();
        original.root.publish_device_list(std::slice::from_ref(&certificate))?;
        let protection = original.root.key_protection().as_str().into();
        let OnlineScoped { actors, slots, .. } = online_scoped_fixture(dir, route.clone(), original, false, false, true, true, true).await?;
        (actors, slots, account_id, certificate, protection)
    };
    let claim_byte = if legacy { 61 } else { 11 };
    let public = AccountBootstrapPublic {
        account_id,
        device_id: certificate.device_id(),
        claim: hex(&[claim_byte; 32]),
        account_root_dir: root_dir,
        state_dir: workspace.join("device"),
        credential_file: workspace.join("public/credential.bin"),
        certificate_file: workspace.join("public/device-certificate.cert"),
        authority_file: workspace.join("public/authority.snapshot"),
        device_list_file: workspace.join("public/device-list.snapshot"),
        receipt_file: workspace.join("bootstrap-ready.json"),
        root_key_protection: protection,
        workspace_dir: workspace,
    };
    let doc = Profile3Document {
        version: 3,
        profile_mode: ACCOUNT_BOOTSTRAP_MODE.into(),
        ipc_file: home.join("account-connection/ipc.json"),
        locator_directory: home.join("account-connection/locators"),
        home,
        public,
        route: ProfileRoute2 {
            policy: ProfileRoutePolicy2::DirectOnly,
            bind: route.bind,
            relay: None,
            lan_peer_ipv4: None,
        },
    };
    doc.validate()?;
    let secrets = Secrets {
        words: Zeroizing::new(phrase.expose_secret().to_owned()),
        password: Zeroizing::new("disposable local proposal fixture password".into()),
    };
    let result = restore_and_find(&mut actors, &slots, doc, certificate, secrets, route, finishing, legacy, reprepare).await;
    let cleanup = actors.close().await;
    result.and(cleanup)
}

async fn close_original_transport(actors: &mut Accounts, node: usize) -> Result<()> {
    actors.stops[node].send_replace(true);
    actors.endpoints[node].close().await;
    tokio::time::timeout(Duration::from_secs(10), async {
        while let Some(joined) = actors.tasks[node].join_next().await {
            joined?;
        }
        Ok::<(), anyhow::Error>(())
    })
    .await??;
    Ok(())
}

/// The transport fixtures initially register an opaque one-byte label. Use
/// the verified existing ordinary account and peer for the saved PairRecord
/// before exercising the real recovery metadata exporter.
fn install_legacy_fixture_card_labels(owner: &mut Owner2, doc: &Profile3Document) -> Result<()> {
    use kilogram_first_dialog::{account::PairRecord, artifact::Identity as SavedPeer, model::Record};

    let profile = owner.repository.account_profile()?;
    for (slot, relationship) in profile.directory.relationships.iter().enumerate() {
        let metadata = profile.relationships.iter().find(|row| row.relationship == relationship.id)
            .context("Legacy directory metadata missing")?;
        let synthetic_slot = u8::try_from(slot)?;
        ensure!(metadata.metadata == [synthetic_slot] && relationship.active && relationship.irreversible);
        let snapshot = owner.snapshot(synthetic_slot * 2)?;
        let credential_raw = &snapshot.spec.credentials[1 - usize::from(snapshot.head.role)];
        let credential = wire::ParsedCredentialBundle::parse(credential_raw)?.verify_root()?;
        let peer = SavedPeer::new(credential_raw, &credential.authority().encode()?)?;
        let expected = relationship.peer.as_ref().context("Legacy peer is not bound")?;
        ensure!(peer.account.as_bytes() == &expected.account && peer.device.as_bytes() == &expected.device
            && credential.cert_ref() == expected.certificate);
        let contexts = relationship.contexts.map(|id| hex(&id));
        let pair = PairRecord {
            version: 1,
            relationship: hex(&relationship.id),
            label: ["Прежний собеседник", "Отдельный контакт"][slot].into(),
            home: doc.home.join("contacts").join(hex(&relationship.id)),
            approved: true,
            // Recovery only validates the local metadata. No route or
            // protected contact address is read from this fixture marker.
            sealed_network: "00".into(),
            record: Record {
                version: 1,
                local_id: doc.public.claim.clone(),
                invitation: hex(&relationship.invitation),
                contexts: contexts.clone(),
                workspace: doc.public.workspace_dir.clone(),
                peer: Some(peer),
                joined: true,
                acknowledged: true,
                public: Some(doc.public.pair(contexts)?),
                consent: None,
                renewal: None,
                connection: None,
            },
        };
        pair.validate(&doc.home, &doc.public)?;
        let generation = owner.repository.generation();
        owner.repository.account_commit(generation, shared_admin::random()?,
            db::AccountOperation::SaveRelationship {
                relationship: relationship.id,
                expected_metadata: *blake3::hash(&metadata.metadata).as_bytes(),
                metadata: serde_json::to_vec(&pair)?,
                transition: db::RelationshipTransition::Keep,
            }, &mut || Ok(()))?;
    }
    Ok(())
}

async fn restore_and_find(
    actors: &mut Accounts,
    slots: &[Vec<u8>],
    original: Profile3Document,
    certificate: DeviceCertificate,
    secrets: Secrets,
    route: transport::RouteConfig2,
    finishing: FinalTurn,
    legacy: bool,
    reprepare: bool,
) -> Result<()> {
    if legacy {
        let roots = [original.public.account_root_dir.clone(), actors._dir.path().join("root-b")];
        super::run_preparation_with_roots(actors, slots, roots).await?;
    } else {
        run_preparation_fixture(actors, slots).await?;
    }
    let old_context = slots[0][0];
    let retained_context = slots[1][0];
    let old_request = *b"recover-old-ref1";
    let old_text = "Original sent before the disposable old device was lost";
    actors.handles[0].call(move |owner| owner.queue(old_context, old_request, old_text.into())).await?;
    ready("old exact original acknowledged before loss", async || {
        actors.handles[0].call(move |owner| Ok(owner.repository.request_delivery(old_context, old_request)? == Some(2))).await
    }).await?;
    let old_event = actors.handles[0].call(move |owner| {
        owner.repository.request(old_context, old_request)?.context("Old request missing")?.0.event.context("Old original missing")
    }).await?;
    let (retained_ref, retained_position, parked) = actors.handles[1].call(move |owner| {
        let target = owner.snapshot(retained_context)?.context_ref.context("Old card missing")?;
        ensure!(owner.repository.direct_history_segment(retained_context)? == 0);
        let parked = if legacy { None } else {
            use db::reading::{Change, Mark, Target};
            let repo = &mut owner.repository;
            let selected = Target::Direct(target);
            let old = repo.reading_summaries(&[selected], Some(selected))?.pop().flatten().context("Prior reading scope")?;
            let point = old.first.filter(|point| point.event() == old_event).context("Verified prior original reading point")?;
            let mark = Mark { target: selected, binding: old.binding, change: Change::Park { expected: old.anchor_revision, point } };
            let generation = repo.generation();
            repo.account_commit(generation, shared_admin::random()?, db::AccountOperation::Reading(mark), &mut || Ok(()))?;
            Some((old.binding, point))
        };
        Ok((target, owner.repository.history_position(retained_context, None)?, parked))
    }).await?;
    let destination = actors._dir.path().join("restored");
    std::fs::create_dir(&destination)?;
    let home = destination.join("profile");
    let files = Files {
        package: actors._dir.path().join("sealed-recovery"),
        witness: actors._dir.path().join("independent-witness"),
        known: Vec::new(),
    };
    let metadata_doc = original.clone();
    let metadata = actors.handles[0]
        .call(move |owner| {
            if legacy {
                install_legacy_fixture_card_labels(owner, &metadata_doc).context("Install real-format synthetic Legacy card labels")?;
            }
            owner.scoped_recovery_metadata(&metadata_doc)
        })
        .await.context("Capture exact old account metadata into the V2 fixture")?;
    let catalogue = metadata.catalogue().context("missing captured catalogue")?;
    let [retained] = catalogue.prepared_direct() else {
        anyhow::bail!("expected one exported preparation");
    };
    let old_card = match retained.target() {
        PreparationTarget::Scoped(address) if !legacy => address.card,
        PreparationTarget::Legacy(address) if legacy => address.card,
        _ => anyhow::bail!("Preparation changed the type of the original card"),
    };
    let expected_card = hex(&old_card);
    let expected = db::RecoveryScope::Direct {
        slot: retained.slot(),
        pair: retained.anchor().initial.pair,
        generation: retained.anchor().initial.generation,
    };
    let root = AccountRootState::load(&original.public.account_root_dir)?;
    let kit =
        ScopedRecoveryFiles::capture(&root, &certificate, &metadata, secrets.password.as_bytes())?;
    std::fs::write(&files.package, &kit.package)?;
    std::fs::write(&files.witness, &kit.independent_witnesses)?;
    drop(root);
    drop(metadata);
    drop(kit);
    let old_endpoints = [actors.endpoints[0].id(), actors.endpoints[1].id()];
    actors.handles[0].stop.store(true, Ordering::Release);
    close_original_transport(actors, 0).await?;
    actors
        .threads
        .remove(0)
        .join()
        .map_err(|_| anyhow::anyhow!("Original Owner panic"))?;
    close_original_transport(actors, 1).await?;

    let plan = account_recovery::inspect(&home, &files, &secrets, true)
        .context("Inspect V2 kit with the disposable recovery journal")?;
    let preview = plan
        .catalogue
        .as_ref()
        .context("missing recovery catalogue")?;
    if legacy {
        ensure!(preview.contacts.len() == 2 && preview.contacts[0].label == "Прежний собеседник"
            && preview.contacts[1].label == "Отдельный контакт" && preview.contacts[1].slot == Some(1));
    } else {
        ensure!(preview.contacts.len() == 1 && preview.contacts[0].label == "Контакт 1");
    }
    ensure!(matches!(
        account_recovery::restore(&plan, &files, &secrets, true)
            .context("Restore V2 kit with the disposable recovery journal")?,
        RestoreStatus::Ready { .. }
    ));
    let profile = Profile::acquire(&home)?;
    let public = profile.ready()?;
    ensure!(
        public.account_id == original.public.account_id
            && public.device_id != original.public.device_id
    );
    let repo = db::RuntimeRepository::open(
        StateDirectoryLock::acquire(&public.state_dir)?,
        db::ExpectedOwner {
            account: *public.account_id.as_bytes(),
            claim: parse_id(&public.claim)?,
        },
        db::Config::default(),
    )?;
    ensure!(repo.context_ids()?.is_empty() && !repo.recovery_settings()?.enabled);
    let bound = fixture_loopback_route(&route)?;
    let mut restored = Owner2::new(repo, bound.clone(), Vec::new())?;
    restored.recovery_root_dir = Some(public.account_root_dir.clone());
    let (handle, thread) = owner_thread(restored)?;
    actors.handles[0] = handle;
    actors.resources[0] = actors.handles[0].resources.clone();
    actors.threads.push(thread);

    let mut scopes = Vec::new();
    let mut postponed_dials = Vec::new();
    for (node, old) in old_endpoints.into_iter().enumerate() {
        let endpoint =
            transport::bind_account_revisions(&bound, false, false, true, true)
                .await?;
        ensure!(endpoint.id() != old);
        let address = endpoint.addr();
        let expected_card = expected_card.clone();
        let scope = actors.handles[node]
            .call(move |owner| {
                ensure!(!owner.discovery_settings_view()?.enabled);
                owner.account_network_requested = true;
                owner.endpoint = Some(([155 + node as u8; 32], address));
                let view = owner.discovery_settings_view()?;
                ensure!(
                    view.contacts.len() == 1 && view.contacts[0].card == expected_card,
                    "restored proposal selected another logical card"
                );
                let scope = view.contacts[0].scope;
                ensure!(
                    scope == expected,
                    "restored proposal selected another preparation"
                );
                let view = owner.set_recovery_network(
                    view.generation,
                    true,
                    Some(scope),
                    shared_admin::random()?,
                )?;
                let view = owner.set_recovery_network(
                    view.generation,
                    true,
                    None,
                    shared_admin::random()?,
                )?;
                if node == 0 {
                    ensure!(view.contacts[0].may_propose);
                    owner.begin_recovery_proposal(
                        scope,
                        view.generation,
                        shared_admin::random()?,
                    )?;
                }
                Ok(scope)
            })
            .await
            .with_context(|| format!("Authorize exact restored proposal scope at node {node}"))?;
        scopes.push(scope);
        transport::enable_account_recovery(&endpoint, false, false, true, true, true, true, true);
        let (stop, stopping) = tokio::sync::watch::channel(false);
        let dial = start_transport(
            &mut actors.tasks[node],
            &actors.handles[node],
            &endpoint,
            None,
            &[],
            None,
            stopping,
        );
        let db::RecoveryScope::Direct { slot, .. } = scope else {
            anyhow::bail!("Expected a Direct slot");
        };
        let context = db::scoped_context_at(slot * 2).context("Missing successor context")?;
        if finishing != FinalTurn::Immediate {
            // This test isolates recovery from ordinary outbound dials to
            // the lost endpoint. Both ordinary lanes run after the cutover.
            postponed_dials.push((context, dial));
        } else {
            for lane in [context, context + 1] {
                spawn_manual(
                    &mut actors.tasks[node], &actors.handles[node], &endpoint, lane, &dial, stop.subscribe(),
                );
            }
        }
        actors.stops[node] = stop;
        actors.endpoints[node] = endpoint;
    }
    observe_isolated_proposal(actors, &scopes, finishing, postponed_dials).await?;
    if finishing == FinalTurn::RefusalBeforePrepared {
        actors.handles[1].call(move |owner| {
            owner.recover()?;
            ensure!(owner.snapshot(retained_context)?.context_ref == Some(retained_ref));
            let original = owner.repository.history_point(retained_context, old_event)?.context("Old exact recipient original missing")?;
            ensure!(original.request == old_request && original.text == old_text);
            let receipt = owner.repository.receipt(retained_context, original.role, original.ordinal)?
                .context("Old exact receipt missing")?;
            ensure!(wire::ParsedReceipt2::parse(&receipt)?.fields().event == old_event);
            Ok(())
        }).await?;
        println!("RECOVERY_PROVISIONAL_REFUSAL retained_previous_original=true old_owner_joined=true native_checkpoint_released=true no_local_prepared=true reciprocal_readback=true");
        return Ok(());
    }
    actors.handles[0].call(move |owner| {
        let db::RecoveryScope::Direct { slot, .. } = expected else { anyhow::bail!("Exact restored card"); };
        let active = db::scoped_context_at(slot * 2).context("Restored scoped lane")?;
        ensure!(owner.repository.direct_history_segment(active)? == 0);
        ensure!(owner.repository.history_position(active, None)?.context == owner.snapshot(active)?.head.context);
        println!("RECOVERY_HISTORY_SEGMENT restored=0 no_local_predecessor=true cursor_valid=true");
        Ok(())
    }).await?;
    actors.handles[1].call(move |owner| {
        owner.recover()?;
        let db::RecoveryScope::Direct { slot, .. } = expected else { anyhow::bail!("Exact Direct on the existing card"); };
        let active = db::scoped_context_at(slot * 2).context("Installed same-card scoped successor")?;
        let selected = owner.snapshot(active)?.context_ref.context("Ordinary same-card successor selection")?;
        ensure!(selected.relationship == retained_ref.relationship);
        if legacy {
            ensure!(selected.context != retained_ref.context && owner.repository.archived_direct_generations(retained_ref).is_err());
            for old in [slot * 2, slot * 2 + 1] {
                ensure!(owner.snapshot(old)?.head.context != [0; 32]);
                ensure!(!owner.repository.relationship_ready(old)?);
                let error = owner.require(old, false).err().context("Sealed Legacy lane admitted")?;
                ensure!(error.to_string() == "RelationshipNotActive");
            }
            ensure!(owner.repository.relationship_ready(active)?);
            ensure!(owner.repository.relationship_ready(active + 1)?);
            println!("RECOVERY_LEGACY_CARRIER sealed_predecessor_refused=true successor_ready=true");
        } else {
            ensure!(selected == retained_ref);
            ensure!(owner.repository.direct_history_segment(active)? == 1);
            ensure!(matches!(owner.repository.history_position(active, Some(&retained_position.cursor)),
                Err(db::Error::InvalidCursor)));
            let successor = owner.repository.history_position(active, None)?;
            ensure!(successor.context == retained_position.context && successor.view != retained_position.view);
            ensure!(owner.repository.history_position(active, Some(&successor.cursor))?.view == successor.view);
            println!("RECOVERY_HISTORY_SEGMENT previous=0 current=1 same_wire=true old_cursor_refused=true new_cursor_valid=true");
        }
        ensure!(owner.repository.archived_direct_point(selected, 0, old_event)?
            .is_some_and(|row| row.text == old_text));
        let revision = owner.repository.generation();
        ensure!(owner.repository.archived_direct_generations(selected)? == [0]);
        if let Some((previous, point)) = parked {
            let target = db::reading::Target::Direct(selected);
            let current = owner.repository.reading_summaries(&[target], Some(target))?.pop().flatten()
                .context("New active reading scope")?;
            ensure!(current.binding != previous && current.anchor.is_none());
            ensure!(owner.repository.reading_point(target, previous, point).is_err());
            let old = owner.repository.archived_direct_page(selected, 0, None, 1)?;
            let anchor = old.saved_position.as_deref().context("Sealed local reading position")?;
            let anchor = db::HistoryCursor::from_base64(anchor)?;
            let opened = owner.repository.archived_direct_page(selected, 0, Some(&anchor), 1)?;
            ensure!(opened.originals.first().is_some_and(|row| row.id == old_event && row.text == old_text));
            ensure!(matches!(owner.repository.history_position(active, Some(&anchor)), Err(db::Error::InvalidCursor)));
            println!("RECOVERY_ARCHIVE_READING exact_prior_original=true new_binding=true active_rejects_archive_cursor=true");
        }
        let mut next = None;
        let mut seen = 0;
        let mut done = false;
        for _ in 0..8 {
            let page = owner.repository.archived_direct_page(selected, 0, next.as_ref(), 1)?;
            for row in page.originals {
                if row.id == old_event {
                    ensure!(row.text == old_text && row.incoming && !row.retracted && !row.conflict);
                    seen += 1;
                }
            }
            next = page.continuation.as_deref().map(db::HistoryCursor::from_base64).transpose()?;
            if next.is_none() { done = true; break; }
        }
        ensure!(done && seen == 1, "Archive pagination must return one retained original");
        let current = owner.repository.history(active, None, 1)?;
        ensure!(owner.repository.archived_direct_page(selected, 0, Some(&current.cursor), 1).is_err());
        ensure!(owner.repository.archived_direct_page(selected, 1, None, 1).is_err());
        let wrong = db::contacts::ContextRef { relationship: [74; 32], context: selected.context };
        ensure!(owner.repository.archived_direct_generations(wrong).is_err());
        ensure!(owner.repository.generation() == revision);
        println!("RECOVERY_ARCHIVE_PAGE exact_original=true prior_scope=true current_cursor_refused=true wrong_generation_and_card_refused=true unchanged_generation=true");
        Ok(())
    }).await?;
    if reprepare {
        let db::RecoveryScope::Direct { slot, pair, generation } = expected else { anyhow::bail!("Exact retired pair"); };
        let first = db::scoped_context_at(slot * 2).context("Reused logical card")?;
        for actor in &actors.handles[..2] {
            actor.call(move |owner| {
                let settings = owner.repository.recovery_settings()?;
                let before = owner.repository.generation();
                let found = owner.snapshot(first)?.context_ref.context("Ordinary successor card")?;
                ensure!(owner.allow_recovery_preparation(found, Some([42; 32]), shared_admin::random()?).is_err());
                let old_permission = owner.repository.recovery_preparation_permission(slot)?.map(|value| value.action);
                ensure!(owner.allow_recovery_preparation(found, old_permission, shared_admin::random()?).is_err());
                let shown = owner.preparation_views()?.into_iter().find(|row| {
                    row.target.relationship == hex(&found.relationship) && row.target.context == hex(&found.context)
                }).context("Exact same-card continuation preparation")?;
                ensure!(shown.renew_after_replacement && !shown.expired && !shown.ready && shown.permission.is_some());
                ensure!(shown.permission.as_deref().map(parse_id).transpose()? != old_permission);
                ensure!(owner.repository.generation() == before);
                owner.set_recovery_network(settings.generation, false, None, shared_admin::random()?)?;
                Ok(())
            }).await?;
        }
        let retained_root = if legacy { "root-b" } else { "b/root" };
        let roots = [public.account_root_dir.clone(), actors._dir.path().join(retained_root)];
        let lanes = [vec![first, first + 1], vec![first, first + 1]];
        // successor_ordinary_messages already recorded one acknowledged
        // original in each direction on the primary lane. Keep an exact check.
        super::run_preparation_at_sources(actors, &lanes, roots, [4, 2]).await?;
        let mut next = Vec::new();
        for actor in &actors.handles[..2] {
            let newer = actor.call(move |owner| {
                owner.recover()?;
                let rows = owner.repository.exportable_direct_preparations()?;
                let [ready] = rows.as_slice() else { anyhow::bail!("Exactly one updated active preparation"); };
                let updated = &ready.proof.anchor().initial;
                ensure!(updated.generation == generation + 1 && updated.pair != pair && ready.proof.slot() == slot);
                let settings = owner.repository.recovery_settings()?;
                ensure!(!settings.enabled && !settings.permitted(expected));
                ensure!(owner.set_recovery_network(settings.generation, true, Some(expected), shared_admin::random()?).is_err());
                ensure!(owner.repository.direct_recovery_generation_floor(slot)? == updated.generation);
                ensure!(owner.repository.direct_recovery_cutover(slot)?.is_none());
                Ok(updated.clone())
            }).await?;
            next.push(newer);
        }
        ensure!(next[0] == next[1]);
        actors.handles[1].call(move |owner| {
            let selected = owner.snapshot(first)?.context_ref.context("Same active card after renewed preparation")?;
            ensure!(owner.repository.archived_direct_point(selected, 0, old_event)?.is_some_and(|row| row.text == old_text));
            Ok(())
        }).await?;
        let current = Profile3Document {
            public: public.clone(),
            home: home.clone(),
            ipc_file: home.join("account-connection/ipc.json"),
            locator_directory: home.join("account-connection/locators"),
            ..original.clone()
        };
        current.validate()?;
        let updated = actors.handles[0].call(move |owner| owner.scoped_recovery_metadata(&current)).await?;
        let captured = updated.catalogue().context("missing new recovery catalogue")?;
        let [prepared] = captured.prepared_direct() else { anyhow::bail!("one same-card updated preparation"); };
        ensure!(prepared.anchor().initial == next[0]);
        let replacement = AccountRootState::load(&public.account_root_dir)?;
        let new_certificate = DeviceCertificate::decode_and_verify(&std::fs::read(&public.certificate_file)?)?;
        let new_kit = ScopedRecoveryFiles::capture(&replacement, &new_certificate, &updated, secrets.password.as_bytes())?;
        let new_files = Files {
            package: actors._dir.path().join("updated-recovery"),
            witness: actors._dir.path().join("updated-independent-witness"),
            known: vec![crate::account_recovery::KnownFiles { witness: files.witness, package: Some(files.package) }],
        };
        std::fs::write(&new_files.package, &new_kit.package)?;
        std::fs::write(&new_files.witness, &new_kit.independent_witnesses)?;
        // The qualification journal admits only a named profile below the
        // existing disposable case. Leave that profile absent for inspection.
        let next_parent = actors._dir.path().join("future-device");
        std::fs::create_dir(&next_parent)?;
        let next_home = next_parent.join("profile");
        let next_plan = account_recovery::inspect(&next_home, &new_files, &secrets, true)?;
        ensure!(next_plan.publication > plan.publication && next_plan.account == plan.account && !next_home.exists());
        let catalog = next_plan.catalogue.as_ref().context("missing restored updated catalogue")?;
        let own = catalog.contacts.iter().find(|row| row.slot == Some(slot)).context("same-card label missing")?;
        if legacy {
            ensure!(catalog.contacts.len() == 2 && own.label == "Прежний собеседник"
                && catalog.contacts.iter().any(|row| row.slot == Some(1) && row.label == "Отдельный контакт")
                && !captured.prepared_direct().iter().any(|row| row.slot() == 1));
        } else {
            ensure!(catalog.contacts.len() == 1 && own.label == "Контакт 1");
        }
        println!("RECOVERY_REPREPARED live_successor=true exact_new_generation=true old_route_refused=true archive_preserved=true both_reopened=true new_bundle_witness_verified=true");
    }
    println!(
        "RECOVERY_RESTORED_PROPOSAL legacy_predecessor={legacy} exact_old_card=true old_owner_joined=true new_endpoints=2 independent_witness=true mutual_observation_before_final_choice=true retained_original_after_reopen=true"
    );
    Ok(())
}

async fn observe_isolated_proposal(
    actors: &mut Accounts,
    scopes: &[db::RecoveryScope],
    finishing: FinalTurn,
    postponed_dials: Vec<(u8, DialBudget)>,
) -> Result<()> {
    use kilogram_transport_iroh::recovery_discovery::Topology;
    use std::net::{Ipv4Addr, SocketAddr, UdpSocket};
    use tokio::{sync::watch, task::JoinSet};

    let reservations = (0..4)
        .map(|_| UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)))
        .collect::<std::io::Result<Vec<_>>>()?;
    let ports = reservations
        .iter()
        .map(|socket| match socket.local_addr()? {
            SocketAddr::V4(address) => Ok(address),
            _ => anyhow::bail!("DHT fixture requires IPv4"),
        })
        .collect::<Result<Vec<_>>>()?;
    drop(reservations);
    let bootstrap = (0..2)
        .map(|node| {
            mainline::Dht::builder()
                .isolated_loopback(ports[node], &[ports[1 - node]], &ports)
                .server_mode()
                .build()
        })
        .collect::<std::io::Result<Vec<_>>>()?;
    let (stop, stopping) = watch::channel(false);
    let mut workers = JoinSet::new();
    for node in 0..2 {
        let handle = actors.handles[node].clone();
        let mode = handle.call(|owner| Ok(owner.route.clone())).await?;
        workers.spawn(account_rendezvous::run_isolated(
            handle,
            mode,
            actors.endpoints[node].clone(),
            [155 + node as u8; 32],
            stopping.clone(),
            Topology::Isolated {
                bind: ports[node + 2],
                bootstrap: ports[..2].to_vec(),
                destinations: ports.clone(),
            },
        ));
    }
    let result = tokio::time::timeout(Duration::from_secs(42), async {
        let mut last = None;
        loop {
            let mut observed = Vec::new();
            let mut configured = Vec::new();
            for (node, &scope) in scopes.iter().enumerate() {
                let (seen, selected, stored) = actors.handles[node].call(move |owner| {
                    ensure!(!owner.discovery_settings_view()?.unavailable);
                    let row = owner.repository.direct_recovery_proposal_source(scope, now()?)?;
                    let stored = row.is_some();
                    let selected = row.as_ref().is_some_and(|entry| entry.outgoing.is_some());
                    Ok((row.and_then(|row| row.observed), selected, stored))
                }).await?;
                configured.push((stored, selected, seen.is_some()));
                observed.push(seen);
            }
            if last.as_ref() != Some(&configured) {
                println!("RECOVERY_INITIAL_PROPOSAL indexed_source_selected_observed={configured:?}");
                last = Some(configured);
            }
            if let [Some(a), Some(b)] = observed.as_slice() {
                ensure!(a.prior == b.prior && a.request == b.request && a.role != b.role);
                actors.handles[0]
                    .call(|owner| {
                        ensure!(owner.repository.context_ids()?.is_empty());
                        Ok(())
                    })
                    .await?;
                return Ok::<(), anyhow::Error>(());
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    })
    .await;
    let reviewed = match result {
        Ok(Ok(())) => async {
            complete_explicit_reviews(actors, scopes).await?;
            complete_native_final_choices(actors, scopes, finishing, postponed_dials).await
        }.await,
        Ok(Err(error)) => Err(error),
        Err(error) => Err(error).context("Both exact real proposal observations must appear"),
    };
    stop.send_replace(true);
    while let Some(joined) = workers.join_next().await {
        joined??;
    }
    drop(bootstrap);
    tokio::time::timeout(Duration::from_secs(10), async {
        for address in ports {
            while UdpSocket::bind(address).is_err() {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        }
    })
    .await
    .context("Isolated proposal DHT sockets did not close")?;
    reviewed?;
    Ok(())
}

async fn complete_explicit_reviews(actors: &Accounts, scopes: &[db::RecoveryScope]) -> Result<()> {
    use kilogram_protocol::recovery_direct_v1::Role;
    // Both Owners have verified the old scoped continuity and are still at
    // the same card. The protected directions are neither driver inputs nor
    // proof that an ordinary session can already send.
    for (node, &scope) in scopes.iter().enumerate() {
        actors.handles[node]
            .call(move |owner| {
                let view = owner.discovery_settings_view()?;
                let row = view
                    .contacts
                    .iter()
                    .find(|row| row.scope == scope)
                    .context("previous card disappeared")?;
                let displayed = parse_id(
                    row.propose_review
                        .as_deref()
                        .context("exact review unavailable")?,
                )?;
                let before = owner.repository.generation();
                ensure!(
                    !row.reviewed
                        && owner
                            .approve_recovery_review(
                                scope,
                                view.generation,
                                [42; 32],
                                shared_admin::random()?
                            )
                            .is_err()
                );
                ensure!(owner.repository.generation() == before);
                owner.approve_recovery_review(
                    scope,
                    view.generation,
                    displayed,
                    shared_admin::random()?,
                )?;
                let after = owner.repository.generation();
                owner.approve_recovery_review(
                    scope,
                    view.generation,
                    displayed,
                    shared_admin::random()?,
                )?;
                ensure!(
                    owner.repository.generation() == after,
                    "repeat minted another direction"
                );
                Ok(())
            })
            .await?;
    }
    let rows = tokio::time::timeout(Duration::from_secs(42), async {
        loop {
            let mut rows = Vec::new();
            for (node, &scope) in scopes.iter().enumerate() {
                let db::RecoveryScope::Direct { slot, .. } = scope else {
                    anyhow::bail!("expected a scoped Direct card");
                };
                if let Some(record) = actors.handles[node]
                    .call(move |owner| {
                        let row = owner
                            .repository
                            .direct_recovery_review(slot)?
                            .context("local approval lost")?;
                        if row.peer.is_none() {
                            return Ok(None);
                        }
                        let (review, role) = (row.review.digest()?, row.own.signed.data.role);
                        let retained = owner
                            .repository
                            .direct_recovery_review(slot)?
                            .context("review disappeared")?;
                        ensure!(
                            retained == row
                                && owner.repository.direct_recovery_cutover(slot)?.is_none()
                        );
                        let own = row.own.direction.commitment()?;
                        let peer = row
                            .peer
                            .as_ref()
                            .context("peer direction disappeared")?
                            .direction
                            .commitment()?;
                        Ok(Some((review, role, own, peer)))
                    })
                    .await?
                {
                    rows.push(record);
                }
            }
            if rows.len() == 2 {
                return Ok::<_, anyhow::Error>(rows);
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    })
    .await
    .context("Both protected new directions must be retained")??;
    ensure!(
        rows[0].0 == rows[1].0
            && rows[0].1 != rows[1].1
            && [rows[0].1, rows[1].1].contains(&Role::Coordinator)
            && rows[0].2 != rows[0].3
            && rows[0].2 == rows[1].3
            && rows[0].3 == rows[1].2
    );
    println!(
        "RECOVERY_REHEARSAL votes=2 exact_direction_pairs=2 stale_display_refused=true exact_repeat=true cutover_absent=true"
    );
    let result = tokio::time::timeout(Duration::from_secs(42), async {
        loop {
            let mut epochs = Vec::new();
            for (node, &scope) in scopes.iter().enumerate() {
                if let Some(value) = actors.handles[node].call(move |owner| {
                    let wall = now()?;
                    Ok(owner.read_native_rehearsal_epochs(scope, wall)?
                        .zip(owner.native_final_intent(scope, wall)?))
                }).await? {
                    epochs.push(value);
                }
            }
            if epochs.len() == 2 { return Ok::<_, anyhow::Error>(epochs); }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }).await.context("Two real scoped native lane preparations must converge")??;
    ensure!(
        result[0] == result[1]
            && result[0].0[0] != result[0].0[1]
            && result[0].0 == result[0].1.next_epochs
            && result[0].1.history_boundary != [0; 32]
    );
    actors.handles[0].call(|owner| {
        ensure!(owner.repository.context_ids()?.is_empty());
        Ok(())
    }).await?;
    println!("RECOVERY_NATIVE_REHEARSAL paired_epochs=2 fresh_olm_providers=true exact_archive_intent_both=true no_installed_restored_context=true");
    Ok(())
}

async fn complete_native_final_choices(
    actors: &mut Accounts,
    scopes: &[db::RecoveryScope],
    finishing: FinalTurn,
    postponed_dials: Vec<(u8, DialBudget)>,
) -> Result<()> {
    if finishing != FinalTurn::Immediate {
        actors.handles[0].call(|owner| {
            owner.recovery_hold_final_install = true;
            owner.recovery_hold_provisional_readout = true;
            Ok(())
        }).await?;
    }
    for (node, &scope) in scopes.iter().enumerate() {
        actors.handles[node].call(move |owner| {
            let displayed = owner.native_final_display(scope, now()?)?.context("No exact final choice")?;
            let settings = owner.repository.recovery_settings()?.generation;
            let generation = owner.repository.generation();
            ensure!(owner.approve_native_final(scope, settings, [42; 32], shared_admin::random()?).is_err());
            ensure!(owner.repository.generation() == generation);
            owner.approve_native_final(scope, settings, displayed, shared_admin::random()?)?;
            let approved = owner.repository.generation();
            owner.approve_native_final(scope, settings, displayed, shared_admin::random()?)?;
            ensure!(owner.repository.generation() == approved);
            Ok(())
        }).await?;
    }
    if finishing != FinalTurn::Immediate {
        let [db::RecoveryScope::Direct { slot: left, .. }, db::RecoveryScope::Direct { slot: right, .. }] = scopes else {
            anyhow::bail!("Two exact Direct scopes needed");
        };
        let left = *left;
        let right = *right;
        ready("one exact peer Prepared while local promotion is withheld", async || {
            actors.handles[1].call(move |owner| Ok(owner.repository.direct_recovery_cutover(right)?
                .is_some_and(|row| row.phase() == db::DirectRecoveryPhase::Prepared))).await
        }).await?;
        actors.handles[0].call(move |owner| {
            ensure!(owner.repository.direct_recovery_cutover(left)?.is_none() && owner.repository.context_ids()?.is_empty());
            owner.recover()?;
            ensure!(owner.repository.direct_recovery_cutover(left)?.is_none() && owner.repository.context_ids()?.is_empty());
            let (instance, address) = owner.endpoint.as_ref().context("New recovered endpoint")?;
            let (stamp, keys) = owner.recovery_network_roster(*instance, *address.id.as_bytes())?;
            ensure!(stamp.is_some() && keys.iter().any(|key| key.generation == 1 && !key.publishes)
                && !keys.iter().any(|key| key.generation == 1 && key.publishes));
            owner.recovery_hold_provisional_readout = finishing == FinalTurn::RefusalBeforePrepared;
            Ok(())
        }).await?;
        println!("RECOVERY_PREPARED_OVERLAP controlled_promotion_withheld=true durable_peer_prepared=true local_reopen=true successor_lookup_only=true");
    }
    if finishing == FinalTurn::RefusalBeforePrepared {
        return cancel_before_local_prepared(actors, scopes).await;
    }
    let roles = tokio::time::timeout(Duration::from_secs(42), async {
        loop {
            let mut roles = [None; 2];
            for (node, &scope) in scopes.iter().enumerate() {
                let db::RecoveryScope::Direct { slot, .. } = scope else {
                    anyhow::bail!("Expected Direct scope");
                };
                if let Some(role) = actors.handles[node].call(move |owner| {
                    Ok(owner.repository.direct_recovery_cutover(slot)?
                        .filter(|cutover| cutover.phase() == db::DirectRecoveryPhase::BothCommitted)
                        .map(|cutover| cutover.local_role()))
                }).await? {
                        roles[role.index()] = Some((node, slot));
                }
            }
            if let [Some(a), Some(b)] = roles { return Ok::<_, anyhow::Error>([a, b]); }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }).await.context("Two real final choices must reach BothCommitted")??;
    println!("RECOVERY_LIVE_FINAL explicit_exact_choices=2 stale_refused=true exact_repeat=true two_durable_roles=true");
    for (node, (context, dial)) in postponed_dials.into_iter().enumerate() {
        for lane in [context, context + 1] {
            spawn_manual(
                &mut actors.tasks[node], &actors.handles[node], &actors.endpoints[node], lane,
                &dial, actors.stops[node].subscribe(),
            );
        }
    }
    successor_ordinary_messages(actors, roles.map(|(node, _)| node), roles.map(|(_, slot)| slot), 155).await
}

async fn cancel_before_local_prepared(actors: &Accounts, scopes: &[db::RecoveryScope]) -> Result<()> {
    let &[left @ db::RecoveryScope::Direct { slot: left_slot, .. },
        right @ db::RecoveryScope::Direct { slot: right_slot, .. }] = scopes else {
        anyhow::bail!("Two exact Direct scopes needed");
    };
    let before_peer_refusal = actors.handles[0].call(move |owner| {
        let settings = owner.repository.recovery_settings()?.generation;
        let (displayed, status) = owner.displayed_direct_refusal(left, settings)?;
        ensure!(status.is_none());
        ensure!(owner.repository.direct_native_checkpoint(left_slot)?.is_some());
        displayed.context("Provisional final refusal choice missing")
    }).await?;
    let peer = actors.handles[1].call(move |owner| {
        let settings = owner.repository.recovery_settings()?.generation;
        let (displayed, status) = owner.displayed_direct_refusal(right, settings)?;
        ensure!(status.is_none());
        owner.refuse_staged_direct(right, settings, displayed.context("Peer refusal choice missing")?, shared_admin::random()?)?;
        let row = owner.repository.direct_recovery_cutover(right_slot)?.context("Peer refusal write missing")?;
        ensure!(row.phase() == db::DirectRecoveryPhase::Aborting && row.peer_receipt().is_none());
        ensure!(owner.repository.direct_recovery_stage(right_slot)?.is_some());
        row.abort_proof(row.local_role()).cloned().context("Peer refusal proof missing")
    }).await?;
    actors.handles[0].call(|owner| {
        owner.recovery_hold_provisional_readout = false;
        Ok(())
    }).await?;
    let incoming = peer.clone();
    ready("resolved fresh provisional route returns the exact peer refusal", async || {
        let expected = incoming.clone();
        actors.handles[0].call(move |owner| {
            let Some((_, _, observed)) = owner.repository.provisional_direct_cancellation(left)? else { return Ok(false); };
            Ok(observed.as_ref() == Some(&expected))
        }).await
    }).await?;
    let incoming = peer.clone();
    let local = actors.handles[0].call(move |owner| {
        owner.recover()?;
        let settings = owner.repository.recovery_settings()?.generation;
        let (displayed, status) = owner.displayed_direct_refusal(left, settings)?;
        ensure!(status == Some("peer-refused"));
        let displayed = displayed.context("Refusal choice after authenticated observation missing")?;
        ensure!(displayed != before_peer_refusal);
        let generation = owner.repository.generation();
        ensure!(owner.refuse_staged_direct(left, settings, before_peer_refusal, shared_admin::random()?).is_err());
        ensure!(owner.repository.generation() == generation);
        ensure!(owner.repository.direct_recovery_cutover(left_slot)?.is_none() && owner.repository.context_ids()?.is_empty());
        ensure!(owner.repository.direct_native_checkpoint(left_slot)?.is_some());
        let active = owner.repository.active_direct_recovery_routes(now()?)?;
        let mut routes = active.iter().filter(|route| route.scope == left);
        ensure!(routes.next().is_some_and(|route| route.provisional.is_some()) && routes.next().is_none());
        owner.refuse_staged_direct(left, settings, displayed, shared_admin::random()?)?;
        owner.recover()?;
        let row = owner.repository.direct_recovery_cutover(left_slot)?.context("Terminal refusal missing")?;
        ensure!(row.phase() == db::DirectRecoveryPhase::Aborted && row.prepared(row.local_role()).is_none());
        ensure!(row.abort_proof(incoming.data.subject.role) == Some(&incoming) && row.peer_receipt().is_none());
        ensure!(owner.repository.direct_native_checkpoint(left_slot)?.is_none() && owner.repository.direct_recovery_stage(left_slot)?.is_none());
        ensure!(owner.repository.context_ids()?.is_empty());
        row.abort_proof(row.local_role()).cloned().context("Local refusal proof missing")
    }).await?;
    ready("prepared peer receives the exact compact refusal by reciprocal readback", async || {
        let exact_local = local.clone();
        let exact_peer = peer.clone();
        actors.handles[1].call(move |owner| {
            let Some(row) = owner.repository.direct_recovery_cutover(right_slot)? else { return Ok(false); };
            if row.phase() != db::DirectRecoveryPhase::Aborted { return Ok(false); }
            owner.recover()?;
            let row = owner.repository.direct_recovery_cutover(right_slot)?.context("Terminal peer result missing")?;
            ensure!(row.abort_proof(exact_local.data.subject.role) == Some(&exact_local));
            ensure!(row.abort_proof(exact_peer.data.subject.role) == Some(&exact_peer));
            ensure!(row.peer_receipt().is_none() && owner.repository.direct_recovery_stage(right_slot)?.is_none());
            let active = owner.repository.active_direct_recovery_routes(now()?)?;
            let mut routes = active.iter().filter(|route| route.scope == right);
            ensure!(routes.next().is_some_and(|route| route.purpose == kilogram_protocol::recovery_route_v1::Use::ReadOutcome)
                && routes.next().is_none());
            Ok(true)
        }).await
    }).await?;
    Ok(())
}
