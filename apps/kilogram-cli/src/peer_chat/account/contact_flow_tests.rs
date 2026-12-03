//! Real owner/CAS and the production initial-decision producer. Presentation
//! and the scheduling of a previously accepted joiner preview are controlled.
use super::*;

#[tokio::test]
async fn contact_flow_joiner_preview_completion_retires_an_unconsumed_initial_offer() -> Result<()>
{
    let evidence = PathBuf::from(
        std::env::var_os("KILOGRAM_DRAFT_TEST_EVIDENCE")
            .context("Explicit contact-flow evidence")?,
    )
    .canonicalize()?;
    let root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../.tmp/usable-peer-chat")
        .canonicalize()?;
    ensure!(evidence.starts_with(&root), "Own contact fixture only");
    let dir = tempfile::Builder::new()
        .prefix("contact-flow-")
        .tempdir_in(&evidence)?
        .keep();
    let own = create(&dir.join("A/profile")).await?;
    let remote = create(&dir.join("B/profile")).await?;
    let mut fixture = Fixture::open(own, false).await?;
    let port = Arc::new(super::super::super::desktop::Port::fixture());
    {
        let host = Arc::get_mut(&mut fixture.host).context("Unique pre-dispatch fixture host")?;
        host.ui.desktop = Some(port.clone());
        host.ui.prompts.defer_presentation();
    }
    let result = async {
        let host = fixture.host.clone();
        let record = pair_record(&host, &remote, true, SecretKey::generate().public())?;
        let relationship = record.relationship.clone();
        let before = host.catalogue()?;
        let pair = display::persist_pair(&host, record, before["generation"].as_u64().context("Generation")?).await?;
        let catalogue = host.catalogue()?;
        host.ui.prompts.selection.choices(display::choices(&catalogue)?)?;
        port.catalogue(&host.ui, &catalogue, false);
        // A producer turn in the real Register-before-approve interval. No
        // fabricated signature or alternate invitation is supplied.
        display::show_initial_for(&host, Some(&relationship))?;
        let ticket = host.ui.prompts.offer().context("Actual pending initial offer")?;
        host.ui.prompts.present(&ticket)?;
        fixture.ingress.submit(host.ui.prompts.captured(&ticket, decision::Intent::Accept, None, 1)?)?;
        let acquired = take(&host)?;
        fixture.ingress.submit(host.ui.prompts.captured(&ticket, decision::Intent::Accept, None, 2)?)?;
        ensure!(port.fixture_view().decision.is_some(), "Producer did not publish the interval card");
        {
            let _busy = pair.local.lock().map_err(|_| anyhow::anyhow!("Busy Local"))?;
            display::show_initial_for(&host, Some(&relationship))?;
            ensure!(host.ui.prompts.offer().as_ref().is_some_and(|t| Arc::ptr_eq(t,&ticket)), "Busy observation revoked a still-valid choice");
        }
        display::show_initial_for(&host, Some(&relationship))?;
        ensure!(host.ui.prompts.offer().as_ref().is_some_and(|t| Arc::ptr_eq(t,&ticket)), "Same subject observation replaced the choice");
        {
            // Same actual durable approval and Local completion as the
            // already-accepted joiner-preview branch in add_contact. The
            // human preview itself is MODELLED, not bypassed in the product.
            let _signer = host.signer.lock().map_err(|_| anyhow::anyhow!("Signer"))?;
            let mut local = pair.local.lock().map_err(|_| anyhow::anyhow!("Local"))?;
            local.account_store.as_ref().context("Real pair store")?
                .approve(&local.setup.as_ref().context("Scoped Setup")?.record)?;
            local.account_approved = Some(true);
            local.approval = None;
        }
        display::show_initial_for(&host, Some(&relationship))?;
        let after = port.fixture_view();
        println!("CONTACT_FLOW_AFTER_PREVIEW card={} offered={} local_pending=false actual_durable_approved=true", after.decision.is_some(), host.ui.prompts.offer().is_some());
        ensure!(after.decision.is_none() && host.ui.prompts.offer().is_none(), "Completed joiner preview left its unconsumed initial card available");
        ensure!(desktop::apply_initial(&host, &pair, &acquired).is_err(), "Acquired obsolete gesture applied after completion");
        let queued = take(&host)?;
        ensure!(desktop::apply_initial(&host, &pair, &queued).is_err(), "Queued obsolete gesture applied after completion");
        let actual: PairRecord = serde_json::from_slice(&host.client.pair_bytes(&relationship).await?)?;
        ensure!(actual.approved && actual.record.consent.is_none(), "Obsolete action signed/installed consent");
        atomic(&evidence.join("actual-contact-flow.json"), &serde_json::to_vec_pretty(&json!({"passed":true,"actual_owner_CAS":true,"actual_producer":true,
            "controlled_register_before_approve_interleaving":true,"human_preview_modelled":true,"busy_and_same_subject_preserved":true,
            "obsolete_offer_retired":true,"queued_old_action_refused":true,"approved":actual.approved,"consent_still_none":true}))?)?;
        Ok::<_,anyhow::Error>(())
    }.await;
    let cleanup = fixture.close().await;
    match (result, cleanup) {
        (Err(primary), Err(cleanup)) => {
            Err(primary.context(format!("Separate fixture cleanup: {cleanup:#}")))
        }
        (Err(primary), Ok(())) => Err(primary),
        (Ok(()), cleanup) => cleanup,
    }
}

#[tokio::test]
async fn contact_flow_cancelled_subject_and_same_label_replacement_require_a_fresh_action()
-> Result<()> {
    let evidence = PathBuf::from(
        std::env::var_os("KILOGRAM_DRAFT_TEST_EVIDENCE").context("Explicit evidence")?,
    )
    .canonicalize()?;
    let own_root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../.tmp/usable-peer-chat")
        .canonicalize()?;
    ensure!(evidence.starts_with(own_root), "Own replacement fixture");
    let dir = tempfile::Builder::new()
        .prefix("contact-replace-")
        .tempdir_in(&evidence)?
        .keep();
    let profile = create(&dir.join("A/profile")).await?;
    let remote = create(&dir.join("B/profile")).await?;
    let mut fixture = Fixture::open(profile, false).await?;
    let port = Arc::new(super::super::super::desktop::Port::fixture());
    {
        let host = Arc::get_mut(&mut fixture.host).context("Unique host")?;
        host.ui.desktop = Some(port.clone());
        host.ui.prompts.defer_presentation();
    }
    let result = async {
        let host = fixture.host.clone();
        let first = pair_record(&host, &remote, true, SecretKey::generate().public())?;
        let old_id = first.relationship.clone();
        let generation = host.catalogue()?["generation"].as_u64().context("Generation")?;
        let old_pair = display::persist_pair(&host, first, generation).await?;
        display::show_initial_for(&host, Some(&old_id))?;
        let old_ticket = host.ui.prompts.offer().context("Old offer")?;
        host.ui.prompts.present(&old_ticket)?;
        fixture.ingress.submit(host.ui.prompts.captured(&old_ticket, decision::Intent::Accept, None, 1)?)?;
        let raw = host.client.pair_bytes(&old_id).await?;
        display::cancel_bound(&host, &old_pair, &old_id, &hash(&raw), &artifact::id()?)?;
        display::show_initial_for(&host, Some(&old_id))?;
        ensure!(host.ui.prompts.offer().is_none() && port.fixture_view().decision.is_none(), "Cancelled subject remained offered");
        let replacement = pair_record(&host, &remote, true, SecretKey::generate().public())?;
        let new_id = replacement.relationship.clone();
        let new_contexts = replacement.record.contexts.clone();
        ensure!(new_id != old_id, "Fresh relationship required");
        let generation = host.catalogue()?["generation"].as_u64().context("Generation")?;
        let new_pair = display::persist_pair(&host, replacement, generation).await?;
        display::show_initial_for(&host, Some(&new_id))?;
        let fresh = host.ui.prompts.offer().context("Replacement offer")?;
        ensure!(fresh.generation > old_ticket.generation, "Replacement reused GUI generation");
        let stale = take(&host)?;
        let reached = Arc::new(AtomicBool::new(false));
        let marker = reached.clone();
        ensure!(display::approve_action(&host, &stale, move || { marker.store(true, Ordering::Release); Ok(()) }).is_err()
            && !reached.load(Ordering::Acquire), "Old queued choice reached approval persistence");
        let unchanged: PairRecord = serde_json::from_slice(&host.client.pair_bytes(&new_id).await?)?;
        ensure!(!unchanged.approved && unchanged.record.consent.is_none(), "Replacement implicitly approved/signed");
        host.ui.prompts.present(&fresh)?;
        fixture.ingress.submit(host.ui.prompts.captured(&fresh, decision::Intent::Accept, None, 2)?)?;
        let current = take(&host)?;
        desktop::apply_initial(&host, &new_pair, &current)?;
        display::show_initial_for(&host, Some(&new_id))?;
        let approved: PairRecord = serde_json::from_slice(&host.client.pair_bytes(&new_id).await?)?;
        ensure!(approved.approved && approved.record.contexts == new_contexts && approved.record.consent.is_none(), "Fresh exact approval failed");
        ensure!(host.ui.prompts.offer().is_none() && port.fixture_view().decision.is_none(), "Consumed ordinary offer retained");
        atomic(&evidence.join("actual-contact-replacement.json"), &serde_json::to_vec_pretty(&json!({"passed":true,"actual_owner_CAS":true,
            "same_label_different_relationship":true,"cancelled_offer_retired":true,"stale_queued_choice_refused":true,
            "fresh_exact_choice_approved":true,"no_consent_signature_or_install":true}))?)?;
        Ok::<_,anyhow::Error>(())
    }.await;
    let cleanup = fixture.close().await;
    match (result, cleanup) {
        (Err(primary), Err(cleanup)) => {
            Err(primary.context(format!("Separate fixture cleanup: {cleanup:#}")))
        }
        (Err(primary), Ok(())) => Err(primary),
        (Ok(()), cleanup) => cleanup,
    }
}
