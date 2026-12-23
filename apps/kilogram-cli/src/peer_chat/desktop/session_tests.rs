//! Production typed ingress/receipts. No account, OS desktop, network or keys.
use super::*;
use crate::ordered_dialog::runtime2::search::SearchPage;
use decision::selection::{Binding, Choice};
use kilogram_state::indexed_dialog::contacts::ContextRef;

fn fixture() -> Result<AppHandle> {
    fixture_with_repaint(Arc::new(|| {}))
}

fn fixture_with_repaint(repaint: Arc<dyn Fn() + Send + Sync>) -> Result<AppHandle> {
    AppHandle::fixture_with_repaint(repaint)
}

pub(crate) fn assert_delayed_reply_response(
    target: kilogram_state::indexed_dialog::reading::Target,
    summary: kilogram_state::indexed_dialog::reading::Summary,
    event: [u8; 32],
    value: &Value,
) -> Result<()> {
    let handle = fixture()?;
    let first = ReadingSelection { target, generation: 1 };
    let returned = ReadingSelection { target, generation: 3 };
    let action = ReplyAction::Preview { event: artifact::hex(&event) };
    let projection = value["projection"].as_u64().context("Actual Owner reply projection")?;
    let token = value["token"].as_str().context("Actual Owner reply token")?.to_owned();
    let response = ReplyResult::Preview(Some((ReplyCard {
        text: Zeroizing::new(value["text"].as_str().context("Actual Owner preview")?.to_owned()),
        file: value["file"] == true,
        version: serde_json::from_value(value["version"].clone())?,
    }, token.clone())));
    handle.reading_select(Some(first));
    handle.reply_select(Some(first));
    handle.port.reading_overview(vec![target], Some(first), vec![Some(summary.clone())], Some(projection));
    let retained = handle.reply_submit(first, summary.binding, action.clone())?;
    ensure!(handle.port.reply_work().is_some_and(|job| job.0 == retained));
    handle.reading_select(None);
    handle.reply_select(None);
    handle.reading_select(Some(returned));
    handle.reply_select(Some(returned));
    handle.port.reading_overview(vec![target], Some(returned), vec![Some(summary.clone())], Some(projection));
    let requested = handle.reply_submit(returned, summary.binding, action)?;
    handle.port.reply_finish(retained, first, Ok((projection, response.clone())));
    ensure!(handle.reply_result(requested, returned).is_none());
    ensure!(handle.port.reply_work().is_some_and(|job| job.0 == requested));
    handle.port.reply_finish(requested, returned, Ok((projection, response)));
    ensure!(matches!(handle.reply_result(requested, returned), Some((Some(epoch), ReplyResult::Preview(Some((_, issued)))))
        if epoch == projection && issued == token));
    Ok(())
}

pub(crate) fn assert_delayed_search_replies(
    target: kilogram_state::indexed_dialog::reading::Target,
    binding: u64,
    (old_begin, old): (SearchPage, SearchPage),
    (current_begin, current): (SearchPage, SearchPage),
    original: [u8; 32],
    owner_open: Value,
) -> Result<()> {
    use kilogram_state::indexed_dialog::reading::{Point, Target};
    use std::{
        sync::atomic::AtomicUsize,
        time::{Duration, Instant},
    };

    let count = Arc::new(AtomicUsize::new(0));
    let repaint = Arc::clone(&count);
    let handle = fixture_with_repaint(Arc::new(move || {
        repaint.fetch_add(1, Ordering::Relaxed);
    }))?;
    let first = ReadingSelection { target, generation: 1 };
    let other = ReadingSelection { target: Target::Room([71; 32]), generation: 2 };
    let returned = ReadingSelection { target, generation: 3 };
    let point: Point = serde_json::from_value(owner_open["search_point"].clone())?;
    let view: GroupPage = serde_json::from_value(owner_open)?;
    let event = artifact::hex(&original);
    ensure!(point.event() == original && view.rows.iter().any(|row| row.id == event));
    ensure!(old.token != current.token && current.hits.iter().any(|hit| hit.event == event));
    ensure!(old_begin.token == old.token && old_begin.step == 0 && old.step == 1 && !old.hits.is_empty());
    ensure!(current_begin.token == current.token && current_begin.step == 0 && current.step == 1);
    handle.reading_select(Some(first));
    handle.search_select(Some(first));
    handle.search_query(first, Some("original".into()))?;
    let (old_generation, job) = handle.port.search_work(Instant::now()).context("old Begin")?;
    ensure!(matches!(&job, SearchJob::Begin { query, .. } if query == "original"));
    handle.port.search_finish(old_generation, &job, Ok(SearchReply::Page(old_begin)));
    let (held_generation, old_job) = handle.port.search_work(Instant::now() + Duration::from_millis(200)).context("retained Step")?;
    ensure!(held_generation == old_generation && matches!(&old_job, SearchJob::Step { token, step: 1, next_page: false } if token == &old.token));
    handle.search_query(first, Some("earlier arrival".into()))?;
    let before = count.load(Ordering::Relaxed);
    handle.port.search_finish(held_generation, &old_job, Ok(SearchReply::Page(old.clone())));
    let interim = handle.search_view(first).context("replacement pending")?;
    ensure!(interim.pending && interim.page.is_none() && interim.preview.is_none() && !interim.fresh());
    ensure!(count.load(Ordering::Relaxed) == before);
    let (current_generation, job) = handle.port.search_work(Instant::now()).context("replacement Begin")?;
    ensure!(matches!(&job, SearchJob::Begin { query, .. } if query == "earlier arrival"));
    handle.port.search_finish(current_generation, &job, Ok(SearchReply::Page(current_begin)));
    let (step_generation, step_job) = handle.port.search_work(Instant::now() + Duration::from_millis(200)).context("replacement Step")?;
    ensure!(current_generation == step_generation && matches!(&step_job, SearchJob::Step { token, step: 1, next_page: false } if token == &current.token));
    handle.port.search_finish(step_generation, &step_job, Ok(SearchReply::Page(current.clone())));
    handle.search_open(first, &current.token, current.page, &event, binding)?;
    let (open_generation, open_job) = handle.port.search_work(Instant::now()).context("retained Open")?;
    ensure!(matches!(&open_job, SearchJob::Open { event: shown, .. } if shown == &event));
    handle.search_query(first, None)?;
    for selection in [other, returned] {
        handle.reading_select(Some(selection));
        handle.search_select(Some(selection));
    }
    let before = count.load(Ordering::Relaxed);
    handle.port.search_finish(open_generation, &open_job, Ok(SearchReply::View(point, ReadingPage::Room(view), binding)));
    let shown = handle.search_view(returned).context("returned generation")?;
    let reading = handle.reading_view().context("ordinary reading")?;
    ensure!(!shown.pending && shown.page.is_none() && shown.preview.is_none() && !shown.fresh());
    ensure!(handle.search_view(first).is_none() && reading.selection == Some(returned) && reading.page.is_none());
    ensure!(count.load(Ordering::Relaxed) == before);
    println!("LOCAL_SEARCH_RETAINED_REPLY old={} current={} event={event} replace_kept=true cancel_aba=true ordinary_unchanged=true stale_repaints=0",
        old.token, current.token);
    Ok(())
}
pub(crate) fn assert_delayed_files_replies(
    target: kilogram_state::indexed_dialog::reading::Target,
    event: [u8; 32],
    instance: [u8; 32],
    mut owner: impl FnMut(crate::ordered_dialog::runtime2::conversation_files::Work) -> Result<Value>,
) -> Result<()> {
    use crate::ordered_dialog::runtime2::conversation_files::{Action, Progress};
    use kilogram_state::indexed_dialog::reading::Target;
    use std::{sync::atomic::AtomicUsize, time::{Duration, Instant}};

    let count = Arc::new(AtomicUsize::new(0));
    let repaint = Arc::clone(&count);
    let handle = fixture_with_repaint(Arc::new(move || {
        repaint.fetch_add(1, Ordering::Relaxed);
    }))?;
    let first = ReadingSelection { target, generation: 1 };
    let other = ReadingSelection { target: Target::Room([71; 32]), generation: 2 };
    let returned = ReadingSelection { target, generation: 3 };
    let port = &handle.port;
    let work = || port.conversation_files_work(Instant::now() + Duration::from_secs(1))
        .context("Expected one browser job");
    let deliver = |serial, job: &ConversationFilesJob, value| {
        port.conversation_files_finish(serial, job, value);
    };
    handle.reading_select(Some(first));
    handle.conversation_files_select(Some(first), true);
    handle.conversation_files_begin(first, "original".into())?;
    let (serial, begin) = work()?;
    deliver(serial, &begin, begin.reply(owner(begin.work(instance))?));
    let (serial, step) = work()?;
    let result = step.reply(owner(step.work(instance))?)?;
    let ConversationFilesReply::Page(old) = &result else {
        anyhow::bail!("Expected a real Owner page");
    };
    ensure!(old.progress == Progress::Complete && old.rows.len() == 1);
    let old = old.clone();
    let original = old.rows[0].reference();
    let event = artifact::hex(&event);
    ensure!(original.event == event);

    {
        let _busy = port.conversation_files.lock().map_err(|_| anyhow::anyhow!("Browser Port poisoned"))?;
        let error = handle.conversation_files_begin(first, "another filter".into()).unwrap_err();
        ensure!(error.to_string().contains("занята"));
    }
    let pending = handle.conversation_files_view(first).context("Held step")?;
    ensure!(pending.pending && pending.page.is_some_and(|page| page.rows.is_empty()));
    handle.conversation_files_begin(first, "no-such-file".into())?;
    let before = count.load(Ordering::Relaxed);
    deliver(serial, &step, Ok(result));
    let replacement = handle.conversation_files_view(first).context("Replacement pending")?;
    ensure!(replacement.pending && replacement.page.is_none() && replacement.card.is_none());
    ensure!(count.load(Ordering::Relaxed) == before);
    let (serial, cancel) = work()?;
    ensure!(matches!(&cancel, ConversationFilesJob::Cancel(_)));
    deliver(serial, &cancel, cancel.reply(owner(cancel.work(instance))?));
    let (serial, begin) = work()?;
    let held_begin = begin.reply(owner(begin.work(instance))?)?;

    handle.conversation_files_select(None, false);
    for scope in [other, returned] {
        handle.reading_select(Some(scope));
        handle.conversation_files_select(Some(scope), true);
    }
    handle.conversation_files_begin(returned, "original.bin".into())?;
    let before = count.load(Ordering::Relaxed);
    deliver(serial, &begin, Ok(held_begin));
    let pending = handle.conversation_files_view(returned).context("ABA generation")?;
    ensure!(pending.pending && pending.page.is_none() && pending.card.is_none());
    ensure!(count.load(Ordering::Relaxed) == before);
    ensure!(handle.conversation_files_view(first).is_none());
    ensure!(handle.conversation_files_open(returned, &old.cursor, original.clone(), None).is_err());
    let (serial, cancel) = work()?;
    ensure!(matches!(&cancel, ConversationFilesJob::Cancel(_)));
    deliver(serial, &cancel, cancel.reply(owner(cancel.work(instance))?));
    let (serial, begin) = work()?;
    deliver(serial, &begin, begin.reply(owner(begin.work(instance))?));
    let (serial, step) = work()?;
    deliver(serial, &step, step.reply(owner(step.work(instance))?));

    let latest = handle.conversation_files_view(returned)
        .and_then(|view| view.page).context("Current authentic page")?;
    ensure!(latest.cursor.token != old.cursor.token && latest.cursor.selection == returned.generation);
    ensure!(latest.rows.len() == 1 && latest.rows[0].reference() == original);
    handle.conversation_files_open(returned, &latest.cursor, original.clone(), None)?;
    let (serial, open) = work()?;
    deliver(serial, &open, open.reply(owner(open.work(instance))?));
    let card = handle.conversation_files_view(returned).and_then(|view| view.card)
        .context("Exact ordinary card")?;
    ensure!(card.original.reference() == original);
    ensure!(handle.conversation_files_action(returned, &old.cursor, original.clone(), card.copy,
        Action::Download { paused: false }).is_err());

    handle.conversation_files_open(returned, &latest.cursor, original, Some(u64::MAX))?;
    let (serial, open) = work()?;
    let refusal = owner(open.work(instance)).and_then(|value| open.reply(value));
    ensure!(refusal.is_err());
    deliver(serial, &open, refusal);
    let view = handle.conversation_files_view(returned).context("Card after invalid reading binding")?;
    ensure!(view.problem.is_some() && view.card.is_some_and(|shown| Arc::ptr_eq(&shown, &card)));
    let reading = handle.reading_view().context("Ordinary reading unchanged")?;
    ensure!(reading.selection == Some(returned) && reading.page.is_none());
    println!("CONVERSATION_FILES_PORT event={event} actual_owner_replies=true filter_step=true cancel_aba_begin=true busy_refused=true stale_action_refused=true bound_message_refused_card_retained=true");
    Ok(())
}

fn choices(handle: &AppHandle) -> Result<Vec<Choice>> {
    let binding = |n| Binding {
        account: [1; 32],
        incarnation: [2; 32],
        context: ContextRef {
            relationship: [n; 32],
            context: [n + 2; 32],
        },
        peer_account: [8; 32],
        peer_device: [9; 32],
        peer_certificate: [10; 32],
    };
    handle.ui.prompts.selection.choices(BTreeMap::from([
        ("B".into(), binding(3)),
        ("C".into(), binding(4)),
    ]))?;
    let listed = handle.ui.prompts.selection.listed();
    let catalogue = json!({"pairs":listed.iter().map(|c|json!({"relationship":artifact::hex(&c.binding.context.relationship),"label":c.label,"contexts":[artifact::hex(&c.binding.context.context)],"active":true,"approved":true,"status":[{"installed":true,"active":true,"phase":3,"history_ready":true,"permission_current":true}]})).collect::<Vec<_>>()});
    handle.port.catalogue(&handle.ui, &catalogue, false);
    Ok(listed)
}
fn target(handle: &AppHandle, choice: &Choice, frame: u64) -> Result<PresentedTarget> {
    let change = handle
        .ui
        .prompts
        .selection
        .begin_choice(choice, || handle.ui.prompts.clear())?;
    let target = handle.ui.prompts.selection.publish(&change, |_| true)?;
    handle.port.selected(target.clone());
    handle.present_target(
        &TargetOffer {
            scope: handle.port.scope.clone(),
            target,
        },
        frame,
    )
}
fn decision(handle: &AppHandle, subject: &str, frame: u64) -> Result<PresentedDecision> {
    handle
        .ui
        .prompts
        .publish_confirmation("/accept", subject, || true)?;
    let ticket = handle.ui.prompts.offer().context("offered")?;
    handle.present_decision(
        &DecisionOffer {
            scope: handle.port.scope.clone(),
            ticket,
        },
        frame,
    )
}

#[test]
fn contact_flow_facade_retirement_is_exact_and_busy_observation_is_not_absence() -> Result<()> {
    let h = fixture()?;
    let listed = choices(&h)?;
    let selected = target(&h, &listed[0], 1)?;
    let relationship = artifact::hex(&listed[0].binding.context.relationship);
    let other = artifact::hex(&listed[1].binding.context.relationship);
    let old = decision(&h, "X", 2)?;
    h.port.emit(&h.ui, "confirm", "controlled X", json!({"command":"/accept","relationship":relationship}));
    h.port.contact_setup(&h.ui, &relationship, Some("X"), ContactSetup::Approval);
    ensure!(h.view().context("View")?.decision.as_ref().is_some_and(|d| d.offer.generation() == old.generation()));
    h.ui.prompts.while_observation_locked(|| -> Result<()> {
        h.port.contact_setup(&h.ui, &relationship, None, ContactSetup::PeerReply);
        ensure!(h.port.fixture_view().decision.is_some(), "Busy observation erased the visual card");
        ensure!(h.view().is_none(), "Busy prompt lock manufactured absence");
        Ok(())
    })??;
    ensure!(h.view().context("After busy")?.decision.is_some());
    h.port.contact_setup(&h.ui, &relationship, None, ContactSetup::PeerReply);
    ensure!(h.view().context("Retired")?.decision.is_none());
    ensure!(h.decide(&old, Decision::Accept).is_err());
    let successor = decision(&h, "Y", 3)?;
    h.port.emit(&h.ui, "confirm", "controlled Y", json!({"command":"/accept","relationship":other}));
    h.port.contact_setup(&h.ui, &relationship, None, ContactSetup::LocalReady);
    ensure!(h.view().context("Unrelated contact")?.decision.as_ref().is_some_and(|d| d.offer.generation() == successor.generation()));
    ensure!(h.ui.prompts.retire_initial(&old.offer.ticket)?);
    ensure!(h.ui.prompts.offer().as_ref().is_some_and(|t| Arc::ptr_eq(t,&successor.offer.ticket)), "Old retirement revoked a successor");
    h.port.contact_setup(&h.ui, &other, Some("Y"), ContactSetup::Approval);
    ensure!(h.ui.prompts.offer().as_ref().is_some_and(|t| Arc::ptr_eq(t,&successor.offer.ticket)), "Same subject lost its ticket");
    h.port.contact_setup(&h.ui, &other, Some("Z"), ContactSetup::Approval);
    ensure!(h.view().context("Replacement")?.decision.is_none());
    ensure!(h.decide(&successor, Decision::Accept).is_err());
    let fresh = decision(&h, "Z", 4)?;
    h.decide(&fresh, Decision::Accept)?;
    let queued = h.ui.input.lock().map_err(|_|anyhow::anyhow!("Input"))?.try_recv()?;
    ensure!(queued.ticket.as_ref().is_some_and(|t| Arc::ptr_eq(t,&fresh.offer.ticket)));
    ensure!(h.view().context("Selection retained")?.selected.as_ref().is_some_and(|s| s.key() == selected.key()));
    Ok(())
}

#[test]
fn contact_flow_reserved_preview_and_readonly_views_do_not_retire_or_approve() -> Result<()> {
    let h = fixture()?;
    let listed = choices(&h)?;
    let relationship = artifact::hex(&listed[0].binding.context.relationship);
    h.ui.prompts.reserve_confirmation("/accept", "modal")?;
    h.ui.prompts.publish_confirmation("/accept", "modal", || h.port.emit(&h.ui,"confirm","controlled modal",json!({"command":"/accept"})))?;
    let ticket = h.ui.prompts.offer().context("Reserved offer")?;
    ensure!(!h.ui.prompts.retire_initial(&ticket)?);
    h.port.contact_setup(&h.ui, &relationship, None, ContactSetup::PeerReply);
    for _ in 0..3 { ensure!(h.view().context("Read-only view")?.decision.is_some()); }
    ensure!(h.ui.prompts.offer().as_ref().is_some_and(|t| Arc::ptr_eq(t,&ticket)));
    ensure!(h.ui.input.lock().map_err(|_|anyhow::anyhow!("Input"))?.try_recv().is_err());
    h.ui.prompts.release_confirmation("/accept", "modal");
    Ok(())
}

#[test]
fn contact_flow_status_distinguishes_initial_setup_local_queue_and_actual_route() -> Result<()> {
    let h = fixture()?;
    let _listed = choices(&h)?;
    let mut contact = h.port.fixture_view().contacts.into_iter().next().context("Contact")?;
    contact.setup = ContactSetup::Approval;
    ensure!(contact.setup_label(false).contains("ваше решение"));
    contact.setup = ContactSetup::PeerReply;
    contact.conversations[0].installed = false;
    ensure!(contact.setup_label(false).contains("Жду ответ"));
    contact.setup = ContactSetup::Exchange;
    ensure!(contact.setup_label(false).contains("защищённый обмен"));
    contact.setup = ContactSetup::LocalReady;
    let context = &mut contact.conversations[0];
    context.installed = true;
    context.observed_at = Some(std::time::Instant::now());
    context.permission_current = true;
    context.permission_expires = None;
    context.queue_ready = false;
    context.connected = false;
    context.route = Some("direct".into());
    ensure!(contact.setup_label(false).contains("локальную переписку"));
    contact.conversations[0].queue_ready = true;
    ensure!(contact.setup_label(false).contains("в очередь") && !contact.setup_label(false).contains("Напрямую"));
    contact.conversations[0].connected = true;
    contact.conversations[0].route = Some("relay".into());
    ensure!(contact.setup_label(false).contains("ретранслятор"));
    contact.conversations[0].route = Some("direct".into());
    ensure!(contact.setup_label(false).contains("Напрямую"));
    contact.conversations[0].observed_at = Some(std::time::Instant::now()-Duration::from_secs(3));
    ensure!(contact.setup_label(false).starts_with("Проверяю"));
    contact.conversations[0].observed_at = Some(std::time::Instant::now());
    contact.conversations[0].permission_expires = Some(1);
    ensure!(contact.setup_label(false).contains("истекло"));
    ensure!(!contact.setup_label(false).contains("черновик сохран"));
    contact.conversations[0].permission_expires = None;
    ensure!(!contact.setup_label(true).starts_with("Можно"));
    Ok(())
}

#[test]
fn desktop_busy_observation_is_not_absence_and_never_grants_an_action() -> Result<()> {
    let h = fixture()?;
    let listed = choices(&h)?;
    let catalogue = json!({"pairs":listed.iter().map(|c|json!({"relationship":artifact::hex(&c.binding.context.relationship),"label":c.label,"active":true,"approved":true,"status":[{"installed":true,"active":true,"phase":3,"history_ready":true,"permission_current":true}]})).collect::<Vec<_>>()});
    h.port.catalogue(&h.ui, &catalogue, false);
    ensure!(
        h.port
            .fixture_view()
            .contacts
            .iter()
            .map(|c| c.conversations.len())
            .sum::<usize>()
            == listed.len()
    );
    let shown = target(&h, &listed[0], 1)?;
    ensure!(h.view().context("initial view")?.selected.is_some());
    h.ui.prompts
        .selection
        .while_observation_locked(|| -> Result<()> {
            // The original view implementation conflated this with no selection.
            ensure!(h.ui.prompts.selection.offered().is_none());
            ensure!(h.ui.prompts.selection.listed().is_empty());
            let before = h.port.fixture_view().revision;
            h.port.catalogue(&h.ui, &catalogue, false);
            let after = h.port.fixture_view();
            ensure!(
                after.revision == before
                    && after
                        .contacts
                        .iter()
                        .map(|c| c.conversations.len())
                        .sum::<usize>()
                        == listed.len(),
                "Busy choice list must not publish zero conversations"
            );
            ensure!(
                h.view().is_none(),
                "Busy snapshot must be skipped, not publish selected=None"
            );
            ensure!(
                h.send(&shown, 7, Zeroizing::new("busy must not admit".into()))
                    .is_err()
            );
            ensure!(
                h.ui.input
                    .lock()
                    .map_err(|_| anyhow::anyhow!("input"))?
                    .try_recv()
                    .is_err()
            );
            Ok(())
        })??;
    let observed = h
        .view()
        .context("after selection contention")?
        .selected
        .context("same selected")?;
    ensure!(Arc::ptr_eq(&observed.target, &shown.offer.target));
    h.send(&shown, 8, Zeroizing::new("normal exact B".into()))?;
    let queued =
        h.ui.input
            .lock()
            .map_err(|_| anyhow::anyhow!("input"))?
            .try_recv()?;
    ensure!(
        queued
            .target
            .as_ref()
            .is_some_and(|t| Arc::ptr_eq(t, &shown.offer.target))
    );
    let pending = decision(&h, "X", 1)?;
    ensure!(h.port.emit(
        &h.ui,
        "confirm",
        "controlled X",
        json!({"command":"/accept"})
    ));
    h.ui.prompts.while_observation_locked(|| -> Result<()> {
        ensure!(h.ui.prompts.offer().is_none());
        ensure!(h.view().is_none(), "Busy decision must not look finished");
        ensure!(h.decide(&pending, Decision::Accept).is_err());
        ensure!(
            h.ui.input
                .lock()
                .map_err(|_| anyhow::anyhow!("input"))?
                .try_recv()
                .is_err()
        );
        Ok(())
    })??;
    ensure!(Arc::ptr_eq(
        &h.view()
            .context("after prompt contention")?
            .decision
            .context("same prompt")?
            .offer
            .ticket,
        &pending.offer.ticket
    ));
    h.decide(&pending, Decision::Accept)?;
    let accepted =
        h.ui.input
            .lock()
            .map_err(|_| anyhow::anyhow!("input"))?
            .try_recv()?;
    ensure!(
        accepted
            .ticket
            .as_ref()
            .is_some_and(|t| Arc::ptr_eq(t, &pending.offer.ticket))
    );
    h.ui.prompts.clear();
    ensure!(
        h.view()
            .context("actual decision revocation")?
            .decision
            .is_none()
    );
    ensure!(h.decide(&pending, Decision::Accept).is_err());
    h.ui.prompts.selection.suspend()?;
    ensure!(
        h.view()
            .context("actual selection revocation")?
            .selected
            .is_none()
    );
    let replacement = target(&h, &listed[0], 2)?;
    let stale = PresentedTarget {
        offer: shown.offer.clone(),
        frame: 2,
    };
    h.port
        .try_update(|s| s.view.selected = Some(shown.offer.clone()))?;
    ensure!(h.view().context("ABA stale snapshot")?.selected.is_none());
    ensure!(
        h.send(&stale, 9, Zeroizing::new("ABA must not admit".into()))
            .is_err()
    );
    h.port.selected(replacement.offer.target.clone());
    ensure!(h.view().context("fresh ABA snapshot")?.selected.is_some());
    println!(
        "DESKTOP_BUSY_OBSERVATION selection_and_decision_snapshots_skipped=true busy_actions_refused=true exact_after_unlock=true genuine_revocation_and_ABA_refused=true"
    );
    Ok(())
}
#[test]
fn desktop_cancel_requires_exact_displayed_subject_and_never_uses_replacement_metadata()
-> Result<()> {
    let h = fixture()?;
    let catalogue = |generation, metadata: &str| json!({"generation":generation,"pairs":[{"relationship":"pending","label":"C","metadata_hash":metadata,"active":false,"irreversible":false,"retired":false,"approved":false}]});
    h.port
        .catalogue(&h.ui, &catalogue(1, &"a".repeat(64)), false);
    let first = h.view().context("View")?.contacts[0]
        .cancel
        .clone()
        .context("Cancel offer")?;
    ensure!(h.present_cancel(&first, 0).is_err());
    let shown = h.present_cancel(&first, 1)?;
    h.cancel_unresolved(&shown)?;
    let queued =
        h.ui.input
            .lock()
            .map_err(|_| anyhow::anyhow!("Input"))?
            .try_recv()?;
    h.port
        .catalogue(&h.ui, &catalogue(2, &"b".repeat(64)), false);
    ensure!(
        h.cancel_unresolved(&shown).is_err(),
        "Old gesture transferred to a replacement"
    );
    ensure!(
        matches!(queued.intent,decision::Intent::CancelAdd{metadata,..} if metadata=="a".repeat(64)),
        "Queued cancellation was retargeted"
    );
    h.port
        .catalogue(&h.ui, &catalogue(3, &"a".repeat(64)), false);
    ensure!(
        h.cancel_unresolved(&shown).is_err(),
        "ABA inherited the old presentation"
    );
    let fresh = h.view().context("View")?.contacts[0]
        .cancel
        .clone()
        .context("Fresh offer")?;
    h.cancel_unresolved(&h.present_cancel(&fresh, 3)?)?;
    let other = fixture()?;
    ensure!(
        other.present_cancel(&fresh, 3).is_err(),
        "Cross-window cancel"
    );
    Ok(())
}

#[test]
fn desktop_exact_decision_requires_presentation_and_never_transfers_to_replacement() -> Result<()> {
    let h = fixture()?;
    h.ui.prompts.publish_confirmation("/accept", "X", || true)?;
    let offer = DecisionOffer {
        scope: h.port.scope.clone(),
        ticket: h.ui.prompts.offer().context("offer")?,
    };
    let unseen = PresentedDecision {
        offer: offer.clone(),
        frame: 1,
    };
    ensure!(h.decide(&unseen, Decision::Accept).is_err());
    let shown = h.present_decision(&offer, 1)?;
    h.decide(&shown, Decision::Accept)?;
    let queued =
        h.ui.input
            .lock()
            .map_err(|_| anyhow::anyhow!("input"))?
            .try_recv()?;
    let replacement = decision(&h, "Y", 2)?;
    let applied = AtomicBool::new(false);
    ensure!(
        h.ui.prompts
            .apply_confirmation(&queued, "/accept", "Y", &h.ui.stop, || {
                applied.store(true, Ordering::Release);
                Ok(())
            })
            .is_err()
    );
    ensure!(!applied.load(Ordering::Acquire));
    ensure!(h.decide(&shown, Decision::Accept).is_err());
    h.decide(&replacement, Decision::Accept)?;
    let fresh =
        h.ui.input
            .lock()
            .map_err(|_| anyhow::anyhow!("input"))?
            .try_recv()?;
    h.ui.prompts
        .apply_confirmation(&fresh, "/accept", "Y", &h.ui.stop, || {
            applied.store(true, Ordering::Release);
            Ok(())
        })?;
    ensure!(applied.load(Ordering::Acquire));
    // Same subject reopened is another generation, including ABA.
    let reopened = decision(&h, "X", 3)?;
    ensure!(h.decide(&shown, Decision::Decline).is_err());
    h.decide(&reopened, Decision::Decline)?;
    Ok(())
}

#[test]
fn desktop_selection_full_queue_revokes_before_failure_and_literal_slash_stays_message()
-> Result<()> {
    let h = fixture()?;
    let listed = choices(&h)?;
    let shown = target(&h, &listed[0], 1)?;
    let request = h.send(&shown, 7, Zeroizing::new("/accept".into()))?;
    let captured =
        h.ui.input
            .lock()
            .map_err(|_| anyhow::anyhow!("input"))?
            .try_recv()?;
    ensure!(
        matches!(captured.intent, decision::Intent::Message { .. }) && captured.text == "/accept"
    );
    ensure!(
        captured
            .target
            .as_ref()
            .is_some_and(|t| t.binding == listed[0].binding)
    );
    ensure!(request.context_key() == artifact::hex(&listed[0].binding.context.context));
    let mut admitted = 0;
    loop {
        let input = decision::Input {
            text: String::new(),
            ticket: None,
            target: None,
            selection: None,
            intent: decision::Intent::Terminal,
            action: None,
        };
        if h.ingress.submit(input).is_err() {
            break;
        }
        admitted += 1;
        ensure!(admitted <= 64, "bounded input channel");
    }
    ensure!(admitted > 0);
    ensure!(
        h.choose(&ChoiceRef {
            scope: h.port.scope.clone(),
            choice: listed[1].clone()
        })
        .is_err()
    );
    ensure!(h.ui.prompts.selection.capture().is_none());
    ensure!(
        h.send(&shown, 8, Zeroizing::new("must remain draft".into()))
            .is_err()
    );
    {
        let input = h.ui.input.lock().map_err(|_| anyhow::anyhow!("input"))?;
        while input.try_recv().is_ok() {}
    }
    h.ingress.line("following unbound text".into())?;
    let following =
        h.ui.input
            .lock()
            .map_err(|_| anyhow::anyhow!("input"))?
            .try_recv()?;
    ensure!(following.target.is_none());
    let c = target(&h, &listed[1], 2)?;
    h.send(&c, 9, Zeroizing::new("C only".into()))?;
    let fresh =
        h.ui.input
            .lock()
            .map_err(|_| anyhow::anyhow!("input"))?
            .try_recv()?;
    ensure!(fresh.target.is_some_and(|t| t.binding == listed[1].binding));
    // The earlier accepted operation retains its B binding across navigation.
    ensure!(
        captured
            .target
            .is_some_and(|t| t.binding == listed[0].binding)
    );
    Ok(())
}

#[test]
fn desktop_recovery_history_generation_survives_late_catalogue_and_page_replies() -> Result<()> {
    let handle = fixture()?;
    let list = choices(&handle)?;
    let first = &list[0];
    let other = &list[1];
    let first_context = artifact::hex(&first.binding.context.context);
    let other_context = artifact::hex(&other.binding.context.context);
    let catalogue = |segment, ready| {
        let pair = |choice: &Choice, segment, ready| json!({
            "relationship": artifact::hex(&choice.binding.context.relationship),
            "label": &choice.label,
            "active": true,
            "approved": true,
            "contexts": [artifact::hex(&choice.binding.context.context)],
            "status": [{"installed":true,"active":true,"phase":3,"history_ready":true,"permission_current":ready,
                "counts":{"sources":1},"history_segment":segment}]
        });
        json!({"pairs":[pair(first, segment, ready),pair(other, 0, true)]})
    };
    let viewer = |snapshot: &AccountView| -> Result<_> {
        let contact = snapshot.contacts.iter().find(|row| row.label == first.label)
            .context("Exact retained contact")?;
        let lane = contact.conversations.first().context("Exact retained lane")?;
        Ok((lane.history_segment, lane.permission_current))
    };
    let old = catalogue(0, false);
    handle.port.catalogue(&handle.ui, &old, false);
    ensure!(viewer(&handle.view().context("prior catalogue")?)? == (0, false));
    let rows = vec![
        json!({"event_id":"11".repeat(32),"request_id":"22".repeat(16),"role":1,"ordinal":1,"text":"retained text"}),
    ];
    let (writer, reader) = std::sync::mpsc::sync_channel(2);
    handle.port.install_reads(writer)?;
    let presented = handle.view().context("prior visible conversation")?;
    let old_choice = presented.contacts.iter().find(|row| row.label == first.label)
        .and_then(|row| row.conversations.first()).context("old visible action")?.choice.clone();
    target(&handle, first, 1)?;
    handle.history(&old_choice, None)?;
    let old_read = reader.try_recv()?;
    ensure!(!handle.port.observer_page(&first_context, &rows, "previous checkpoint", 0)?);
    ensure!(!handle.port.observer_page(&other_context, &rows, "neighbor checkpoint", 0)?);

    handle.port.catalogue(&handle.ui, &catalogue(1, true), false);
    let active = handle.view().context("new catalogue")?;
    ensure!(viewer(&active)? == (1, true));
    ensure!(active.history.len() == 1 && active.history[0].context == other_context);
    handle.port.read_result(old_read.id, &first_context, Err(anyhow::anyhow!("old reply")));
    ensure!(!handle.port.observer_page(&first_context, &rows, "successor checkpoint", 0)?);

    handle.port.catalogue(&handle.ui, &old, false);
    let after = handle.view().context("catalogue after delayed reply")?;
    ensure!(viewer(&after)? == (1, true));
    ensure!(after.history.len() == 2 && after.history.iter().all(|batch| batch.background && batch.problem.is_none()));
    Ok(())
}

#[test]
fn desktop_history_enqueue_repaints_but_checkpoint_waits_for_exact_applied_ack() -> Result<()> {
    let h = fixture()?;
    let rows = vec![
        json!({"event_id":"11".repeat(32),"request_id":"22".repeat(16),"role":1,"ordinal":1,"text":"visible"}),
    ];
    let before = h.view().context("view")?.revision;
    ensure!(!h.port.observer_page("context", &rows, "cursor", 0)?);
    let offered = h.view().context("view")?;
    ensure!(offered.revision > before && offered.history.len() == 1);
    ensure!(!h.port.observer_applied("context", &rows, "cursor"));
    ensure!(!h.port.observer_page("context", &rows, "cursor", 0)?);
    ensure!(h.view().context("view")?.history.len() == 1);
    let other = fixture()?;
    ensure!(other.acknowledge_history(&offered.history[0]).is_err());
    let locked = h.port.state.lock().map_err(|_| anyhow::anyhow!("view"))?;
    ensure!(!h.acknowledge_history(&offered.history[0])?);
    ensure!(locked.view.history.len() == 1 && locked.applied.is_empty());
    drop(locked);
    ensure!(h.acknowledge_history(&offered.history[0])?);
    ensure!(h.port.observer_page("context", &rows, "cursor", 0)?);
    ensure!(h.port.observer_applied("context", &rows, "cursor"));
    h.port.observer_checkpointed("context");
    ensure!(!h.port.observer_applied("context", &rows, "cursor"));
    Ok(())
}

#[test]
fn desktop_receipts_stay_until_ack_and_close_bypasses_locked_full_presentation() -> Result<()> {
    let h = fixture()?;
    for _ in 0..16 {
        h.add(None, None)?;
    }
    ensure!(h.add(None, None).is_err());
    let receipts = h.view().context("view")?.receipts;
    ensure!(receipts.len() == 16);
    h.acknowledge_receipt(&receipts[0])?;
    ensure!(
        h.view().context("view")?.receipts.len() == 16,
        "uncompleted receipt retained"
    );
    h.port.complete(Some(receipts[0].id), None);
    let done = h.view().context("view")?.receipts[0].clone();
    ensure!(fixture()?.acknowledge_receipt(&done).is_err());
    let locked = h.port.state.lock().map_err(|_| anyhow::anyhow!("view"))?;
    ensure!(!h.acknowledge_receipt(&done)?);
    ensure!(locked.view.receipts.len() == 16);
    drop(locked);
    ensure!(h.acknowledge_receipt(&done)?);
    ensure!(h.view().context("view")?.receipts.len() == 15);
    let state = h.port.state.lock().map_err(|_| anyhow::anyhow!("view"))?;
    let started = std::time::Instant::now();
    h.begin_close();
    ensure!(started.elapsed() < Duration::from_millis(100));
    ensure!(h.ui.stop.load(Ordering::Acquire));
    drop(state);
    ensure!(h.add(None, None).is_err());
    Ok(())
}

fn send_result(h: &AppHandle, original: &SendRef, state: &str) {
    h.port.emit(
        &h.ui,
        "result",
        "fixture authoritative request evidence",
        json!({
            "request_id":original.request_id(), "context":original.context_key(),
            "relationship":artifact::hex(&original.target.binding.context.relationship),
            "state":state,"protected":true,"event_id":"aa".repeat(32)
        }),
    );
}
#[test]
fn desktop_queue_proof_without_captured_clear_keeps_original_guard_through_inquiry_refusal()
-> Result<()> {
    let h = fixture()?;
    let listed = choices(&h)?;
    let target = target(&h, &listed[0], 1)?;
    let original = h.send(&target, 7, Zeroizing::new("immutable X".into()))?;
    let mut shown = SendPresentation::new(original.clone(), SendState::Checking);
    h.port.emit(&h.ui,"result","actual queue proof/modelled pending clear",json!({"request_id":original.request_id(),"context":original.context_key(),"relationship":artifact::hex(&original.target.binding.context.relationship),"state":"materialized","protected":true,"event_id":"aa".repeat(32),"draft_clear_pending":true}));
    let receipt = h.view().context("View")?.receipts[0]
        .send
        .clone()
        .context("Receipt")?;
    ensure!(
        shown.observe(&receipt).is_none()
            && shown.blocks_new_message()
            && shown.draft_clear_pending()
    );
    ensure!(
        h.send(&target, 8, Zeroizing::new("newer Y".into()))
            .is_err(),
        "Queue proof incorrectly released clear guard"
    );
    let inquiry = h.inspect_send(&original, false)?;
    h.port.send_problem(
        Some(inquiry),
        false,
        "Controlled busy inquiry refusal".into(),
    );
    let refused = h
        .view()
        .context("View")?
        .receipts
        .into_iter()
        .find(|r| r.id == inquiry)
        .context("Inquiry")?;
    ensure!(refused.send.is_none() && refused.problem.is_some() && shown.blocks_new_message());
    ensure!(
        h.send(&target, 8, Zeroizing::new("newer Y".into()))
            .is_err()
    );
    send_result(&h, &original, "materialized");
    let cleared = h.view().context("View")?.receipts[0]
        .send
        .clone()
        .context("Clear receipt")?;
    ensure!(shown.observe(&cleared) == Some(7) && !shown.blocks_new_message());
    ensure!(h.send(&target, 8, Zeroizing::new("newer Y".into())).is_ok());
    Ok(())
}
#[test]
fn desktop_first_send_waits_for_local_init_but_offline_send_and_same_original_resume_work()
-> Result<()> {
    let h = fixture()?;
    let listed = choices(&h)?;
    let b = target(&h, &listed[0], 1)?;
    h.port.try_update(|s| {
        let c = &mut s.view.contacts[0].conversations[0];
        c.history_ready = false;
        c.queue_ready = false;
        c.connected = false;
    })?;
    ensure!(h.send(&b, 7, Zeroizing::new("Привет".into())).is_err());
    ensure!(h.view().context("view")?.receipts.is_empty());
    ensure!(
        h.ui.input
            .lock()
            .map_err(|_| anyhow::anyhow!("input"))?
            .try_recv()
            .is_err()
    );
    // The local handshake/index becomes ready, while the peer remains offline.
    h.port.try_update(|s| {
        let c = &mut s.view.contacts[0].conversations[0];
        c.history_ready = true;
        c.queue_ready = true;
    })?;
    let original = h.send(&b, 7, Zeroizing::new("Привет".into()))?;
    let admitted =
        h.ui.input
            .lock()
            .map_err(|_| anyhow::anyhow!("input"))?
            .try_recv()?;
    ensure!(
        matches!(admitted.intent,decision::Intent::Message{request} if request==original.request)
    );
    h.port.send_problem(
        Some(original.action),
        false,
        "controlled lookup unavailable before preparation".into(),
    );
    let receipt = h.view().context("view")?.receipts[0].clone();
    h.acknowledge_receipt(&receipt)?;
    let mut shown = SendPresentation::new(original.clone(), SendState::Unconfirmed);
    let inquiry = h.inspect_send(&original, false)?;
    let input =
        h.ui.input
            .lock()
            .map_err(|_| anyhow::anyhow!("input"))?
            .try_recv()?;
    ensure!(
        matches!(input.intent,decision::Intent::Request{request,retry:false} if request==original.request)
    );
    h.port.emit(&h.ui,"result","read-only miss",json!({"request_id":original.request_id(),"context":original.context_key(),"relationship":artifact::hex(&original.target.binding.context.relationship),"state":"unknown","protected":null}));
    let receipt = h
        .view()
        .context("view")?
        .receipts
        .into_iter()
        .find(|r| r.id == inquiry)
        .context("inquiry")?;
    let miss = receipt.send.as_ref().context("unknown result")?;
    ensure!(
        miss.state == SendState::NotFound
            && shown.observe(miss).is_none()
            && shown.state().blocks_new_message()
    );
    h.acknowledge_receipt(&receipt)?;
    // An edited composer cannot become the body of this earlier operation.
    ensure!(
        h.send(&b, 8, Zeroizing::new("другой черновик".into()))
            .is_err()
    );
    h.inspect_send(&original, true)?;
    let resumed =
        h.ui.input
            .lock()
            .map_err(|_| anyhow::anyhow!("input"))?
            .try_recv()?;
    ensure!(resumed.text == "Привет" && original.original_text() == "Привет");
    ensure!(
        matches!(resumed.intent,decision::Intent::Request{request,retry:true} if request==original.request)
    );
    ensure!(
        resumed
            .target
            .as_ref()
            .is_some_and(|t| t.binding == original.target.binding)
    );
    // Protection alone never silently clears an unadmitted original draft.
    ensure!(
        shown
            .observe(&SendUpdate {
                reference: original.clone(),
                state: SendState::Unconfirmed,
                protected: Some(true),
                draft_clear_pending: false,
                event_id: None
            })
            .is_none()
    );
    println!(
        "FIRST_SEND_INGRESS_PASS early_no_admission=true offline_allowed=true status_read_only=true retry_same_ID_body=true unadmitted_draft_retained=true"
    );
    Ok(())
}
#[test]
fn desktop_saved_original_is_not_downgraded_by_late_uncertain_reply() -> Result<()> {
    let h = fixture()?;
    let listed = choices(&h)?;
    let b = target(&h, &listed[0], 1)?;
    let original = h.send(&b, 1, Zeroizing::new("saved".into()))?;
    let mut shown = SendPresentation::new(original.clone(), SendState::Checking);
    projection(
        &h,
        &original,
        kilogram_first_dialog::send_recovery::Progress::Materialized,
    );
    let pending = h.view().context("view")?.pending[0].clone();
    ensure!(
        shown.observe(&SendUpdate {
            reference: pending.reference,
            state: pending.state,
            protected: None,
            draft_clear_pending: false,
            event_id: pending.event_id
        }) == Some(1)
    );
    h.port.send_problem(
        Some(original.action),
        false,
        "late lost reply after matched durable projection".into(),
    );
    let uncertain = h.view().context("view")?.receipts[0]
        .send
        .clone()
        .context("reply")?;
    ensure!(shown.observe(&uncertain).is_none() && shown.state().is_saved());
    ensure!(
        h.send(&b, 2, Zeroizing::new("next independent".into()))
            .is_ok(),
        "Port and GUI disagreed after same-ID saved evidence"
    );
    Ok(())
}
fn projection(
    h: &AppHandle,
    original: &SendRef,
    progress: kilogram_first_dialog::send_recovery::Progress,
) {
    use kilogram_first_dialog::send_recovery::{Projection, Submitted};
    h.port.pending(
        &h.ui,
        &artifact::hex(&original.target.binding.context.relationship),
        Projection {
            busy: false,
            draft_clear_pending: false,
            progress,
            event: Some([0xaa; 32]),
            item: Some(Arc::new(Submitted {
                slot: 0,
                context: original.target.binding.context.context,
                request: original.request,
                capture: None,
                text: Zeroizing::new("stored predecessor".into()),
            })),
        },
    );
}
#[test]
fn desktop_send_current_request_survives_old_projection_late_receipt_and_failed_inquiry()
-> Result<()> {
    use kilogram_first_dialog::send_recovery::Progress;
    let h = fixture()?;
    let listed = choices(&h)?;
    let b = target(&h, &listed[0], 1)?;
    let first = h.send(&b, 7, Zeroizing::new("M1".into()))?;
    send_result(&h, &first, "delivered");
    let late = h.view().context("view")?.receipts[0]
        .send
        .clone()
        .context("M1 reply")?;
    projection(&h, &first, Progress::Delivered);
    let second = h.send(&b, 8, Zeroizing::new("M2".into()))?;
    let mut shown = SendPresentation::new(second.clone(), SendState::Checking);
    // This is the SAME value reducer used by GUI receive and its Send guard.
    // The full typed facade/ingress is real, while response timing is controlled.
    let old = &h.view().context("view")?.pending[0];
    ensure!(
        shown
            .observe(&SendUpdate {
                reference: old.reference.clone(),
                state: old.state.clone(),
                protected: None,
                draft_clear_pending: false,
                event_id: old.event_id.clone()
            })
            .is_none()
    );
    ensure!(shown.observe(&late).is_none());
    ensure!(shown.reference().same_request(&second) && shown.state().blocks_new_message());
    ensure!(
        h.send(&b, 8, Zeroizing::new("M2 duplicate".into()))
            .is_err()
    );
    // Model a lost business reply. ACKing the incomplete-result diagnostic
    // must not remove the original request's separate admission guard.
    h.port
        .send_problem(Some(second.action), false, "modelled lost reply".into());
    let reply = h
        .view()
        .context("view")?
        .receipts
        .into_iter()
        .find(|r| r.id == second.action)
        .context("M2")?;
    ensure!(
        shown
            .observe(reply.send.as_ref().context("uncertain")?)
            .is_none()
    );
    h.acknowledge_receipt(&reply)?;
    for (retry, reason) in [(false, "busy"), (true, "stale binding")] {
        let action = h.inspect_send(&second, retry)?;
        h.port.send_problem(Some(action), true, reason.into());
        let rejected = h
            .view()
            .context("view")?
            .receipts
            .into_iter()
            .find(|r| r.id == action)
            .context("inquiry")?;
        ensure!(
            rejected.completed && rejected.problem.is_some() && rejected.send.is_none(),
            "Inquiry claimed original Refused"
        );
        h.acknowledge_receipt(&rejected)?;
        ensure!(
            h.send(&b, 8, Zeroizing::new("new request forbidden".into()))
                .is_err()
        );
        ensure!(
            h.port
                .state
                .lock()
                .map_err(|_| anyhow::anyhow!("state"))?
                .sends[&second.context_key()]
                .state
                == SendState::Unconfirmed
        );
    }
    // Contact switching keeps B uncertain, while C has its own independent slot.
    let c = target(&h, &listed[1], 2)?;
    let third = h.send(&c, 9, Zeroizing::new("C".into()))?;
    h.port.send_problem(
        Some(third.action),
        true,
        "positively refused new message".into(),
    );
    ensure!(h.view().context("view")?.receipts.iter().any(|r| {
        r.id == third.action
            && r.send
                .as_ref()
                .is_some_and(|s| s.state == SendState::Refused && s.protected == Some(false))
    }));
    let b = target(&h, &listed[0], 3)?;
    ensure!(
        h.send(&b, 8, Zeroizing::new("B duplicate after navigation".into()))
            .is_err()
    );
    // Authoritative SAME-ID status resolves M2; late M1 still cannot clear M2
    // or a newly edited draft. A subsequent independent message is usable.
    let status = h.inspect_send(&second, false)?;
    send_result(&h, &second, "materialized");
    let receipt = h
        .view()
        .context("view")?
        .receipts
        .into_iter()
        .find(|r| r.id == status)
        .context("status")?;
    ensure!(shown.observe(receipt.send.as_ref().context("M2 proof")?) == Some(8));
    ensure!(shown.observe(&late).is_none());
    ensure!(!shown.state().blocks_new_message());
    h.acknowledge_receipt(&receipt)?;
    projection(&h, &second, Progress::Materialized);
    let delivery = h.inspect_send(&second, false)?;
    send_result(&h, &second, "delivered");
    let view = h.view().context("same original observations")?;
    let verified = view
        .receipts
        .iter()
        .find(|row| row.id == delivery)
        .and_then(|row| row.send.as_ref())
        .context("delivery readback")?;
    ensure!(shown.observe(verified) == Some(8));
    let stale = view
        .pending
        .iter()
        .find(|row| row.reference.same_request(&second))
        .context("earlier projection remains visible in the same frame")?;
    ensure!(stale.state == SendState::Materialized);
    ensure!(
        shown
            .observe(&SendUpdate {
                reference: stale.reference.clone(),
                state: stale.state.clone(),
                event_id: stale.event_id.clone(),
                protected: None,
                draft_clear_pending: stale.draft_clear_pending,
            })
            .is_none()
    );
    ensure!(*shown.state() == SendState::Delivered);
    projection(&h, &second, Progress::Queued);
    ensure!(
        h.port
            .state
            .lock()
            .map_err(|_| anyhow::anyhow!("send state"))?
            .sends[&second.context_key()]
            .state
            == SendState::Delivered
    );
    let next = h.send(&b, 10, Zeroizing::new("independent M3".into()))?;
    ensure!(!next.same_request(&second));
    // Reopen adoption is explicit and bounded, with a window-local reference.
    let reopened = fixture()?;
    let _ = choices(&reopened)?;
    let restored = SendRef {
        scope: reopened.port.scope.clone(),
        ..second.clone()
    };
    projection(&reopened, &restored, Progress::RetryAvailable);
    ensure!(
        reopened
            .port
            .state
            .lock()
            .map_err(|_| anyhow::anyhow!("state"))?
            .sends[&restored.context_key()]
            .state
            .blocks_new_message()
    );
    ensure!(reopened.inspect_send(&second, false).is_err());
    ensure!(reopened.inspect_send(&restored, true).is_ok());
    println!(
        "SEND_LIFECYCLE_PASS real_ingress=true production_GUI_reducer=true predecessor_ignored=true inquiry_is_not_original_refusal=true unresolved_after_ACK=true consecutive_and_reopen=true response_timing=modelled"
    );
    Ok(())
}

#[test]
fn desktop_history_full_lane_bad_cursor_and_late_error_remain_bound_to_original_query() -> Result<()>
{
    let h = fixture()?;
    let listed = choices(&h)?;
    let b = ChoiceRef {
        scope: h.port.scope.clone(),
        choice: listed[0].clone(),
    };
    let c = ChoiceRef {
        scope: h.port.scope.clone(),
        choice: listed[1].clone(),
    };
    let (sender, reads) = mpsc::sync_channel(1);
    h.port.install_reads(sender)?;
    h.history(&b, None)?;
    ensure!(
        h.history(&c, None).is_err(),
        "full lane refuses, no orphan query"
    );
    ensure!(
        !h.port
            .state
            .lock()
            .map_err(|_| anyhow::anyhow!("state"))?
            .queries
            .contains_key(&c.key())
    );
    let pending_b = reads.try_recv()?;
    let _c_target = target(&h, &listed[1], 3)?;
    h.history(&c, None)?;
    let pending_c = reads.try_recv()?;
    ensure!(pending_b.target == listed[0].binding && pending_c.target == listed[1].binding);
    // Controlled malformed backend result exercises the actual production
    // parser. It is an error page for B after the user has selected C.
    h.port.read_result(
        pending_b.id,
        &b.key(),
        Ok((json!({"items":[],"cursor":"bad","finished":false}), 0)),
    );
    let late = h
        .view()
        .context("view")?
        .history
        .into_iter()
        .find(|p| p.id == pending_b.id)
        .context("late B result")?;
    ensure!(
        late.context == b.key()
            && late.rows.is_empty()
            && late.continuation.is_none()
            && late.problem.is_some()
    );
    ensure!(
        h.view()
            .context("view")?
            .selected
            .context("selected")?
            .key()
            == c.key()
    );
    ensure!(
        h.history(&b, None).is_err(),
        "unapplied error remains outstanding"
    );
    h.acknowledge_history(&late)?;
    let wrong = PageRef {
        scope: h.port.scope.clone(),
        context: b.key(),
        cursor: "not sent to IO".into(),
    };
    ensure!(h.history(&c, Some(&wrong)).is_err());
    let other = fixture()?;
    let foreign = PageRef {
        scope: other.port.scope.clone(),
        context: b.key(),
        cursor: "not sent to IO".into(),
    };
    ensure!(h.history(&b, Some(&foreign)).is_err());
    ensure!(
        reads.try_recv().is_err(),
        "invalid continuation never reaches reader"
    );
    // A reply for an unknown/retired query cannot replace C's outstanding work.
    h.port
        .read_result(pending_b.id, &c.key(), Err(anyhow::anyhow!("retired")));
    ensure!(h.view().context("view")?.history.is_empty());
    h.port.read_result(
        pending_c.id,
        &c.key(),
        Err(anyhow::anyhow!("controlled read failure")),
    );
    let page = h
        .view()
        .context("view")?
        .history
        .into_iter()
        .next()
        .context("C error")?;
    ensure!(page.context == c.key() && page.problem.is_some());
    h.acknowledge_history(&page)?;
    h.history(&b, None)?;
    h.begin_close();
    ensure!(
        h.ui.stop.load(Ordering::Acquire),
        "close bypasses a full read lane"
    );
    Ok(())
}

#[test]
fn desktop_recovery_is_one_consumer_and_false_cleanup_never_becomes_clean() -> Result<()> {
    let mut h = fixture()?;
    ensure!(h.ui.emitted("recovery", "disposable words", Value::Null));
    let view = h.view().context("view")?;
    ensure!(view.lifecycle == Lifecycle::SavingRecovery && view.notice != "disposable words");
    ensure!(h.take_recovery_words().is_some() && h.take_recovery_words().is_none());
    h.panicked = true;
    let failed = h.poll_closed().context("closed report")?;
    ensure!(!failed.clean() && !failed.lease_released && failed.cleanup.is_some());
    let report = CloseReport {
        owner_started: true,
        primary: None,
        cleanup: None,
        graceful: true,
        forced: false,
        reaped: true,
        eof: true,
        empty_owned_job: true,
        worker_joined: true,
        lease_released: true,
        helper_cleanup_confirmed: true,
    };
    ensure!(report.clean());
    let mut bad = report.clone();
    bad.forced = true;
    ensure!(!bad.clean());
    bad = report.clone();
    bad.eof = false;
    ensure!(!bad.clean());
    bad = report.clone();
    bad.reaped = false;
    ensure!(!bad.clean());
    bad = report.clone();
    bad.empty_owned_job = false;
    ensure!(!bad.clean());
    bad = report.clone();
    bad.worker_joined = false;
    ensure!(!bad.clean());
    bad = report;
    bad.helper_cleanup_confirmed = false;
    ensure!(!bad.clean());
    Ok(())
}

#[cfg(windows)]
#[test]
fn desktop_owned_job_fixture_child() {
    if std::env::var("KILOGRAM_GUI_NATIVE_OWNED_CHILD").is_ok_and(|v| v == "1") {
        std::thread::sleep(Duration::from_secs(10));
    }
}

#[cfg(windows)]
#[test]
fn desktop_actual_nonempty_job_keeps_failed_close_after_own_child_cleanup() -> Result<()> {
    use std::os::windows::{io::AsRawHandle, process::CommandExt};
    struct OwnChild(std::process::Child);
    impl Drop for OwnChild {
        fn drop(&mut self) {
            if self.0.try_wait().ok().flatten().is_none() {
                let _ = self.0.kill();
            }
            let _ = self.0.wait();
        }
    }
    let exe = std::env::current_exe()?;
    let mut child = OwnChild(
        std::process::Command::new(&exe)
            .args([
                "--exact",
                "peer_chat::desktop::session::tests::desktop_owned_job_fixture_child",
            ])
            .env("KILOGRAM_GUI_NATIVE_OWNED_CHILD", "1")
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .creation_flags(0x0800_0000)
            .spawn()?,
    );
    let mut limits = win32job::ExtendedLimitInfo::new();
    limits.limit_kill_on_job_close();
    let job = win32job::Job::create_with_limit_info(&limits)?;
    job.assign_process(child.0.as_raw_handle() as isize)?;
    let mut h = fixture()?;
    // This inner fixture Job owns only its new retained child, never the
    // harness/current process or an installed actor. The real close boundary
    // observes it after actually joining a worker and its two-second drain.
    h.job = ShellJob {
        job,
        released: false,
    };
    h.joined = None;
    h.worker = Some(std::thread::spawn(|| Ok(())));
    let start = std::time::Instant::now();
    let report = loop {
        if let Some(report) = h.poll_closed() {
            break report;
        }
        ensure!(
            start.elapsed() < Duration::from_secs(4),
            "bounded native close observation"
        );
        std::thread::sleep(Duration::from_millis(10));
    };
    ensure!(start.elapsed() >= Duration::from_secs(2));
    ensure!(
        report.worker_joined
            && !report.empty_owned_job
            && !report.lease_released
            && report.cleanup.is_some()
            && !report.clean()
    );
    ensure!(
        child.0.try_wait()?.is_none(),
        "actual descendant remains live"
    );
    let first = h.job.job.query_process_id_list()?;
    ensure!(first.contains(&(child.0.id() as usize)));
    child.0.kill()?;
    child.0.wait()?;
    let drain = std::time::Instant::now();
    while !h.job.release_if_empty()? {
        ensure!(
            drain.elapsed() < Duration::from_secs(2),
            "owned fixture child closure"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
    ensure!(!h.poll_closed().context("immutable failed verdict")?.clean());
    println!(
        "GUI_NATIVE_SCOPE_NEGATIVE child={} nonempty_failed=true worker_joined=true lease_unproven=true retained_handle_fixture_cleanup=true final_job_empty=true failed_verdict_preserved=true",
        child.0.id()
    );
    Ok(())
}

#[test]
fn desktop_invitation_copy_slot_follows_canonical_pending_relationship() -> Result<()> {
    let h = fixture()?;
    h.port.update(|s| {
        s.invitation_contact = Some("pending".into());
        s.view.invitation = Some(Zeroizing::new("disposable link".into()));
    });
    h.port.catalogue(
        &h.ui,
        &json!({"pairs":[{"relationship":"pending","peer":null}]}),
        false,
    );
    ensure!(h.view().context("view")?.invitation.is_some());
    h.port.catalogue(&h.ui, &json!({"pairs":[]}), false);
    ensure!(h.view().context("view")?.invitation.is_none());
    Ok(())
}

#[cfg(debug_assertions)]
#[test]
fn desktop_availability_fixture_requires_own_disposable_profile() -> Result<()> {
    let base = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../.tmp/usable-peer-chat")
        .canonicalize()?;
    let own = tempfile::Builder::new()
        .prefix("gui-public-validation-")
        .tempdir_in(&base)?;
    let actor = own.path().join("A");
    std::fs::create_dir(&actor)?;
    qualification_home(&actor.join("profile"))?;
    ensure!(qualification_home(&base.join("manual-pilot-pc/profile")).is_err());
    ensure!(qualification_home(Path::new("relative/profile")).is_err());
    Ok(())
}

#[test]
fn desktop_typed_control_outage_is_not_lost_when_local_ready_arrives_later() -> Result<()> {
    let h = fixture()?;
    ensure!(h.ui.emitted(
        "network_unavailable",
        "Typed control bind unavailable",
        json!({"boundary":"control-bind"})
    ));
    ensure!(h.ui.emitted("ready", "ready", json!({"account":"test","device":"test"})));
    ensure!(
        h.view().context("view")?.network_issue.as_deref()
            == Some("Typed control bind unavailable")
    );
    ensure!(h.ui.emitted(
        "network_ready",
        "restored",
        json!({"boundary":"control-bind"})
    ));
    ensure!(h.view().context("view")?.network_issue.is_none());
    Ok(())
}

#[test]
fn desktop_actual_owner_resumes_same_original_after_modelled_pre_dispatch_loss() -> Result<()> {
    use kilogram_runtime_ipc::{
        RuntimeIpcDescriptor,
        account3::{Client3, ContextRef3, Profile3Document},
    };
    let Some(home) = std::env::var_os("KILOGRAM_FIRST_SEND_RECOVERY_PROFILE") else {
        println!(
            "NOT_EXERCISED actual owner resume requires an explicitly closed disposable GUI profile"
        );
        return Ok(());
    };
    let allowed = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../.tmp/usable-peer-chat")
        .canonicalize()?;
    let home = PathBuf::from(home).canonicalize()?;
    let relative = home.strip_prefix(&allowed)?;
    ensure!(
        home.file_name().is_some_and(|p| p == "profile")
            && relative
                .components()
                .next()
                .is_some_and(|p| p.as_os_str().to_string_lossy().starts_with("gui-public-")),
        "Own disposable profile only"
    );
    let helpers =
        PathBuf::from(std::env::var_os("KILOGRAM_CS_TEST_IMAGE_ROOT").context("Stable helpers")?)
            .canonicalize()?;
    ensure!(
        helpers == allowed.join("gui-bin").canonicalize()?,
        "Stable own helper directory"
    );
    let before_public: Value = serde_json::from_slice(&std::fs::read(home.join("setup.json"))?)?;
    let mut h = AppHandle::open(
        OpenOptions {
            home: home.clone(),
            helper_directory: helpers,
            relay: None,
            qualification: false,
        },
        Arc::new(|| {}),
    )?;
    fn wait(h: &AppHandle, ready: impl Fn(&AccountView) -> bool) -> Result<AccountView> {
        let until = std::time::Instant::now() + Duration::from_secs(60);
        loop {
            if let Some(v) = h.view() {
                if ready(&v) {
                    return Ok(v);
                };
                ensure!(
                    v.lifecycle != Lifecycle::Failed,
                    "Actual account failed: {:?}",
                    v.problem
                );
            }
            ensure!(
                std::time::Instant::now() < until,
                "Actual owner resume observation deadline"
            );
            std::thread::sleep(Duration::from_millis(20));
        }
    }
    let result = (|| -> Result<()> {
        let v = wait(&h, |v| {
            v.contacts
                .iter()
                .flat_map(|c| &c.conversations)
                .any(|c| c.queue_ready && c.permission_is_current())
        })?;
        let choice = v.contacts[0].conversations[0].choice.clone();
        h.choose(&choice)?;
        let v = wait(&h, |v| {
            v.selected.as_ref().is_some_and(|t| t.key() == choice.key())
        })?;
        let target = h.present_target(v.selected.as_ref().context("shown target")?, 1)?;
        // Let ordinary initial continuity jobs finish before controlling ingress.
        std::thread::sleep(Duration::from_millis(1500));
        let text = format!("actual-resume-{}", artifact::id()?);
        let rx =
            h.ui.input
                .lock()
                .map_err(|_| anyhow::anyhow!("own ingress"))?;
        let original = h.send(&target, 41, Zeroizing::new(text.clone()))?;
        let not_dispatched = rx.recv_timeout(Duration::from_secs(1))?;
        ensure!(
            matches!(not_dispatched.intent,decision::Intent::Message{request} if request==original.request)
        );
        ensure!(not_dispatched.text == text);
        drop(rx);
        // Model ONLY the lost worker dispatch before any business request. All
        // subsequent inquiry, DPAPI, queue, history and close use real paths.
        h.port.send_problem(
            Some(original.action),
            false,
            "modelled pre-dispatch loss".into(),
        );
        let failed = h
            .view()
            .context("view")?
            .receipts
            .into_iter()
            .find(|r| r.id == original.action)
            .context("original receipt")?;
        h.acknowledge_receipt(&failed)?;
        let doc: Profile3Document = serde_json::from_slice(&std::fs::read(
            home.join("account-connection/profile.json"),
        )?)?;
        doc.validate()?;
        let client = Client3::new(
            RuntimeIpcDescriptor::load(&doc.ipc_file)?,
            doc.public.account_id,
            doc.public.device_id,
        )?;
        let target = ContextRef3 {
            relationship: choice.relationship_key(),
            context: original.context_key(),
        };
        let before = client
            .blocking(json!({"op":"request","target":target,"request":original.request_id()}))?;
        ensure!(before["accepted"] == false);
        let inquiry = h.inspect_send(&original, false)?;
        let v = wait(&h, |v| {
            v.receipts.iter().any(|r| r.id == inquiry && r.completed)
        })?;
        let r = v
            .receipts
            .iter()
            .find(|r| r.id == inquiry)
            .context("actual inquiry")?;
        ensure!(
            r.problem.is_none()
                && r.send
                    .as_ref()
                    .is_some_and(|s| s.state == SendState::NotFound)
        );
        h.acknowledge_receipt(r)?;
        let readonly = client
            .blocking(json!({"op":"request","target":target,"request":original.request_id()}))?;
        ensure!(
            readonly["accepted"] == false,
            "Status created an original send"
        );
        ensure!(
            h.send(
                &h.present_target(
                    h.view()
                        .context("view")?
                        .selected
                        .as_ref()
                        .context("selection")?,
                    2
                )?,
                42,
                Zeroizing::new("replacement forbidden".into())
            )
            .is_err()
        );
        let retry = h.inspect_send(&original, true)?;
        let v = wait(&h, |v| {
            v.receipts.iter().any(|r| r.id == retry && r.completed)
        })?;
        let r = v
            .receipts
            .iter()
            .find(|r| r.id == retry)
            .context("actual resume")?;
        ensure!(
            r.problem.is_none()
                && r.send
                    .as_ref()
                    .is_some_and(|s| s.reference.same_request(&original) && s.state.is_saved())
        );
        h.acknowledge_receipt(r)?;
        let until = std::time::Instant::now() + Duration::from_secs(30);
        let first = loop {
            let status = client.blocking(
                json!({"op":"request","target":target,"request":original.request_id()}),
            )?;
            if status["event_id"].is_string() {
                break status;
            }
            ensure!(
                std::time::Instant::now() < until,
                "Original materialization deadline"
            );
            std::thread::sleep(Duration::from_millis(20));
        };
        let retry = h.inspect_send(&original, true)?;
        let v = wait(&h, |v| {
            v.receipts.iter().any(|r| r.id == retry && r.completed)
        })?;
        let r = v
            .receipts
            .iter()
            .find(|r| r.id == retry)
            .context("cached original")?;
        ensure!(r.problem.is_none());
        h.acknowledge_receipt(r)?;
        let after = client
            .blocking(json!({"op":"request","target":target,"request":original.request_id()}))?;
        ensure!(
            first["queue_sequence"] == after["queue_sequence"]
                && first["event_id"] == after["event_id"]
        );
        let page =
            client.blocking(json!({"op":"history","target":target,"cursor":null,"limit":8}))?;
        let rows = page["items"].as_array().context("history")?;
        ensure!(
            rows.iter()
                .filter(|r| r["request_id"] == original.request_id())
                .count()
                == 1
        );
        ensure!(
            rows.iter()
                .any(|r| r["request_id"] == original.request_id() && r["text"] == text)
        );
        let after_public: Value = serde_json::from_slice(&std::fs::read(home.join("setup.json"))?)?;
        ensure!(before_public["public"] == after_public["public"]);
        println!(
            "ACTUAL_ORIGINAL_RESUME_PASS {}",
            json!({"request_id":original.request_id(),"context":original.context_key(),"queue_sequence":after["queue_sequence"],"event_id":after["event_id"],"original_text_equal":true,"actual_owner_IPC":true,"Status_read_only":true,"same_original_twice_one_history_row":true,"same_public_identity":true,"loss_before_dispatch_modelled":true,"no_GUI_or_physical_network_claim":true})
        );
        Ok(())
    })();
    h.begin_close();
    let until = std::time::Instant::now() + Duration::from_secs(60);
    let cleanup = loop {
        if let Some(close) = h.poll_closed() {
            println!(
                "ACTUAL_ORIGINAL_CLOSE {}",
                json!({"clean":close.clean(),"owner_started":close.owner_started,"worker_joined":close.worker_joined,"lease_released":close.lease_released,"empty_owned_job":close.empty_owned_job,"forced":close.forced})
            );
            break if close.clean() {
                Ok(())
            } else {
                Err(anyhow::anyhow!("Actual original fixture close incomplete"))
            };
        }
        if std::time::Instant::now() >= until {
            break Err(anyhow::anyhow!("Actual original fixture close deadline"));
        };
        std::thread::sleep(Duration::from_millis(20));
    };
    if let Err(e) = &result {
        eprintln!("Primary actual original fixture: {e:#}");
    }
    if let Err(e) = &cleanup {
        eprintln!("Separate actual original cleanup: {e:#}");
    }
    result?;
    cleanup
}

#[test]
fn desktop_archived_page_answer_stays_bound_to_the_exact_archive_request() -> Result<()> {
    let handle = fixture()?;
    let rows = choices(&handle)?;
    let a = ChoiceRef { scope: handle.port.scope.clone(), choice: rows[0].clone() };
    let b = ChoiceRef { scope: handle.port.scope.clone(), choice: rows[1].clone() };
    let (writer, reader) = std::sync::mpsc::sync_channel(2);
    handle.port.install_reads(writer)?;
    let deliver = |request: Read, result| match request.task {
        ReadTask::Archive(task) => handle.port.archive_result(request.id, request.target, task, Ok(result)),
        _ => panic!("Worker expected a protected archive request"),
    };

    let old = handle.archive_generations(&a)?;
    let held_a = reader.try_recv()?;
    assert!(handle.port.archive_is_current(old, &held_a.target));
    handle.archive_cancel(old);
    assert!(!handle.port.archive_is_current(old, &held_a.target));
    let other = handle.archive_generations(&b)?;
    let held_b = reader.try_recv()?;
    assert_ne!(other, old);
    assert_ne!(held_b.target, held_a.target);
    handle.archive_cancel(other);
    let expected = handle.archive_generations(&a)?;
    let later_a = reader.try_recv()?;
    assert_ne!(expected, old);
    assert_eq!(later_a.target, held_a.target);
    deliver(held_a, json!({"generations":[2,1,0]}));
    deliver(held_b, json!({"generations":[1,0]}));
    assert!(handle.archive_status(&a, expected).is_none());
    deliver(later_a, json!({"generations":[0]}));
    assert!(matches!(handle.archive_status(&a, expected).as_deref().map(|row| &row.content),
        Some(Ok(ArchiveContent::Generations(list))) if list == &[0]));
    assert!(handle.archive_status(&b, expected).is_none());
    assert!(handle.archive_first(&b, expected, 0).is_err());
    assert!(handle.archive_first(&a, expected, 1).is_err());
    assert!(reader.try_recv().is_err());
    let page = handle.archive_first(&a, expected, 0)?;
    let exact = reader.try_recv()?;
    let original = [56; 32];
    deliver(exact, json!({"generation":0,"page":{"continuation":null,"originals":[
        {"id":original,"incoming":true,"text":"retained synthetic archive row","file":null,
            "version":null,"retracted":false,"conflict":false}
    ]}}));
    assert!(matches!(handle.archive_status(&a, page).as_deref().map(|row| &row.content),
        Some(Ok(ArchiveContent::Page { generation: 0, page })) if page.originals[0].id == original));
    handle.archive_cancel(page);
    assert!(handle.archive_status(&a, page).is_none());
    Ok(())
}
