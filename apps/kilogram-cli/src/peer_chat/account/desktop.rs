//! Typed GUI presenter scheduling over the SAME Host and semantic operations.
//! No profile, writer, signer, consent engine or network endpoint is duplicated.
use super::super::decision::selection::Binding;
use super::super::decision::{Input, Intent};
use super::super::desktop::{ArchiveRead, FileIntent, FileStatus, Port, Read, ReadTask};
use super::*;
#[path = "group_presenter.rs"]
mod group_presenter;
#[path = "revision_presenter.rs"]
mod revision_presenter;
use kilogram_first_dialog::send_recovery::RequestOperation;
use std::collections::BTreeSet;

// One production rejection boundary for both new sends and inquiries. The Port
// retains the admitted operation kind; an inquiry cannot refuse its original.
pub(super) fn bound_action(
    host: &Host,
    port: &Port,
    input: &Input,
    known: &BTreeMap<String, Binding>,
    busy: &BTreeSet<String>,
) -> Option<(String, Arc<Pair>, usize)> {
    let result = display::bound(host, input.target.as_ref(), known).and_then(|bound| {
        ensure!(
            !busy.contains(&bound.0),
            "Действие этой переписки ещё выполняется"
        );
        Ok(bound)
    });
    match result {
        Ok(bound) => Some(bound),
        Err(e) => {
            port.send_problem(
                input.action,
                matches!(input.intent, Intent::Message { .. }),
                e.to_string(),
            );
            port.complete(input.action, Some(e.to_string()));
            None
        }
    }
}

fn join_readers(workers: Vec<std::thread::JoinHandle<()>>) -> Result<()> {
    let mut failed = false;
    for worker in workers {
        // Join every lane even if a preceding one panicked.
        failed |= worker.join().is_err();
    }
    ensure!(!failed, "History lane panicked");
    Ok(())
}

async fn run_scoped_recovery(
    host: &Host,
    port: &Port,
    request: String,
    operation: crate::peer_app::ScopedRecoveryOperation,
    passphrase: Zeroizing<String>,
) -> Result<()> {
    use super::super::desktop::ScopedRecoveryStatus;
    use crate::ordered_dialog::runtime2::scoped_recovery::protect_request;
    let id = kilogram_runtime_ipc::ordered2::id(&request)?;
    let seal = protect_request(&host.doc, id, &operation, passphrase)?;
    let mut result = host.client.command(json!({"op":"scoped-recovery","request":request,
        "action":operation,"sealed":artifact::hex(&seal)})).await;
    let initial_problem = result.as_ref().err().map(ToString::to_string);
    let deadline = tokio::time::Instant::now() + Duration::from_secs(90);
    port.scoped_recovery(ScopedRecoveryStatus { state: "pending".into(), revision: None, problem: None, scopes: Vec::new() });
    loop {
        if let Ok(value) = result.as_ref() {
            let status: ScopedRecoveryStatus = serde_json::from_value(value.clone())?;
            if status.state != "pending" {
                let mut status = status;
                if status.state == "unknown" && status.problem.is_none() {
                    status.problem = initial_problem;
                }
                port.scoped_recovery(status);
                return Ok(());
            }
        }
        if host.ui.stop.load(Ordering::Acquire) || tokio::time::Instant::now() >= deadline {
            port.scoped_recovery(ScopedRecoveryStatus { state: "unknown".into(), revision: None,
                problem: result.err().map(|error| error.to_string()), scopes: Vec::new() });
            return Ok(());
        }
        tokio::time::sleep(Duration::from_millis(350)).await;
        result = host.client.command(json!({"op":"scoped-recovery-status","request":request})).await;
    }
}

fn run_scoped_disclosure(
    host: &Host,
    port: &Port,
    selected: Option<std::sync::Arc<super::super::decision::selection::Target>>,
    action: super::super::desktop::ScopedDisclosureAction,
) -> Result<()> {
    use super::super::desktop::{ScopedDisclosureAction as Action, ScopedDisclosureView};
    let target = selected.as_ref().context("Выберите получателя")?;
    let (contact, slot) = display::scoped_selection(host, Some(target))?.context("Выберите контекстную переписку")?;
    ensure!(slot == 0 && host.ui.prompts.selection.is_current(target), "Показанный получатель изменился");
    let context = contact.contexts[slot].clone();
    let destination = json!({"relationship":contact.relationship,"context":context});
    let clear_preview = matches!(action, Action::Send { .. });
    let mut preview = None;
    match action {
        Action::Refresh => {}
        Action::Preview(choices) => {
            let mut request = [0; 16];
            getrandom::fill(&mut request).map_err(|_| anyhow::anyhow!("Идентификатор раскрытия недоступен"))?;
            let value = host.client.blocking(json!({"op":"scoped-disclosure-capture","target":destination,
                "choices":choices.map(|choice|choice.selector),"request":artifact::hex(&request)}))?;
            preview = Some(serde_json::from_value(value)?);
        }
        Action::Send { choices, capture } => {
            let view = port.scoped_disclosure_snapshot()
                .context("Проверьте показанные удостоверения")?;
            ensure!(view.context == context && view.generation == target.generation && view.preview.as_ref() == Some(&capture),
                "Показанные удостоверения изменились");
            host.client.blocking(json!({"op":"scoped-disclosure-send","target":destination,
                "choices":choices.map(|choice| choice.selector),"captured":capture}))?;
        }
        Action::Confirm(offer) => {
            let view = port.scoped_disclosure_snapshot().context("Показанное предложение изменилось")?;
            ensure!(view.context == context && view.generation == target.generation
                && view.received.as_ref().is_some_and(|entry| entry.id == offer && !entry.expired),
                "Показанное предложение изменилось");
            host.client.blocking(json!({"op":"scoped-disclosure-confirm","target":destination,"offer":offer}))?;
        }
    }
    let mut view: ScopedDisclosureView = serde_json::from_value(host.client.blocking(
        json!({"op":"scoped-disclosure-view","target":destination}))?)?;
    view.context = context;
    view.generation = target.generation;
    view.preview = preview;
    port.scoped_disclosure(view, clear_preview);
    Ok(())
}

fn spawn_readers(
    stop: &AtomicBool,
    mut spawn: impl FnMut(usize) -> std::io::Result<std::thread::JoinHandle<()>>,
) -> Result<Vec<std::thread::JoinHandle<()>>> {
    let mut workers = Vec::new();
    for lane in 0..2 {
        match spawn(lane) {
            Ok(worker) => workers.push(worker),
            Err(primary) => {
                stop.store(true, Ordering::Release);
                let cleanup = join_readers(workers);
                return match cleanup {
                    Ok(()) => Err(primary.into()),
                    Err(cleanup) => Err(anyhow::anyhow!(
                        "{primary}; separate history cleanup: {cleanup}"
                    )),
                };
            }
        }
    }
    Ok(workers)
}

fn readers(host: &Arc<Host>, port: &Arc<Port>) -> Result<Vec<std::thread::JoinHandle<()>>> {
    let (sender, receiver) = mpsc::sync_channel::<Read>(8);
    port.install_reads(sender)?;
    let receiver = Arc::new(Mutex::new(receiver));
    spawn_readers(&host.ui.stop, |lane| {
        let weak_host = Arc::downgrade(host);
        let port = port.clone();
        let receiver = receiver.clone();
        std::thread::Builder::new()
            .name(format!("kilogram-history-{lane}"))
            .spawn(move || {
                loop {
                    let Some(host) = weak_host.upgrade() else {
                        break;
                    };
                    if host.ui.stop.load(Ordering::Acquire) {
                        break;
                    }
                    drop(host);
                    let request = receiver
                        .lock()
                        .ok()
                        .and_then(|r| r.recv_timeout(Duration::from_millis(50)).ok());
                    let Some(request) = request else { continue };
                    let Some(host) = weak_host.upgrade() else {
                        break;
                    };
                    if matches!(&request.task, ReadTask::Archive(_))
                        && !port.archive_is_current(request.id, &request.target) { continue; }
                    let context = artifact::hex(&request.target.context.context);
                    let bound = (|| -> Result<ContextRef3> {
                        host.ui.check_open()?;
                        let choices = display::choices(&host.catalogue()?)?;
                        ensure!(choices.values().any(|b| b == &request.target), "Conversation identity changed");
                        Ok(ContextRef3 {
                            relationship: artifact::hex(&request.target.context.relationship),
                            context: context.clone(),
                        })
                    })();
                    match request.task {
                        ReadTask::History { cursor } => {
                            let result = bound.and_then(|target| {
                                let status = host.client.blocking(json!({"op":"context-status","target":target}))?;
                                let role = status["role"].as_u64().context("History author role")?;
                                let page = host.client.blocking(
                                    json!({"op":"history","target":target,"cursor":cursor,"limit":8,"projected":true}),
                                )?;
                                ensure!(page["target"] == serde_json::to_value(&target)?, "History target response mismatch");
                                Ok((page, role))
                            });
                            port.read_result(request.id, &context, result);
                        }
                        ReadTask::Archive(task) => {
                            let result = bound.and_then(|target| {
                                ensure!(port.archive_is_current(request.id, &request.target), "Archive read cancelled");
                                let request = match &task {
                                    ArchiveRead::Generations => json!({"op":"archived-direct-generations","target":target}),
                                    ArchiveRead::Page { generation, cursor } => json!({
                                        "op":"archived-direct-page","target":target,"generation":generation,"cursor":cursor,
                                    }),
                                };
                                let value = host.client.blocking(request)?;
                                ensure!(value["target"] == serde_json::to_value(&target)?, "Archived history target response mismatch");
                                Ok(value)
                            });
                            port.archive_result(request.id, request.target, task, result);
                        }
                    }
                }
            })
    })
}
pub(super) async fn run(host: Arc<Host>) -> Result<()> {
    let port = host
        .ui
        .desktop
        .as_ref()
        .context("Typed presenter port")?
        .clone();
    let readers = readers(&host, &port)?;
    port.set_image_client(host.client.clone())?;
    let files = tokio::spawn(file_presenter(host.clone(), port.clone()));
    let groups = tokio::spawn(group_presenter::run(host.clone(), port.clone()));
    let revisions = tokio::spawn(revision_presenter::run(host.clone(), port.clone()));
    let notifications = {
        let host = host.clone();
        let port = port.clone();
        tokio::spawn(async move {
            super::super::desktop::notifications::present(host.client.clone(), &port, &host.ui.stop).await;
        })
    };
    let mut jobs = tokio::task::JoinSet::<(String, Option<u64>, bool, Result<()>)>::new();
    let mut busy = BTreeSet::<String>::new();
    let mut known = BTreeMap::new();
    let mut catalogue_generation = None;
    let mut auto_selected = false;
    let mut renewal_initialized = BTreeSet::new();
    let mut next_renewal = tokio::time::Instant::now();
    let mut recovery_request = None::<String>;
    let mut next_recovery_check = tokio::time::Instant::now();
    let result:Result<()>=async {
        let for_display = host.clone();
        let initial = tokio::task::spawn_blocking(move || for_display.catalogue_for_display()).await??;
        known=display::choices(&initial)?;
        host.ui.prompts.selection.choices(known.clone())?;
        port.catalogue(&host.ui,&initial,false);
        *host.ui.account_status.lock().map_err(|_|anyhow::anyhow!("Account presentation"))?=Some(initial);
        host.ui.emit("ready","Аккаунт открыт.",json!({"account":host.doc.public.account_id.to_string(),"device":host.doc.public.device_id.to_string(),"local_ready":true,"single_owner":true}));
        loop {
            while let Some(joined)=jobs.try_join_next(){
                let (key,action,send,result)=joined.context("Joined account action")?;
                busy.remove(&key);
                if let Err(e)=result {if send{port.send_problem(action,false,format!("Исходная отправка не подтверждена: {e}"));}else{port.complete(action,Some(e.to_string()));}}
                else if !send{port.complete(action,None);}
            }
            if host.ui.stop.load(Ordering::Acquire){return Ok(())}
            const RECOVERY_KEY: &str = "scoped-recovery";
            if let Some(request) = recovery_request.as_ref()
                && tokio::time::Instant::now() >= next_recovery_check
                && busy.insert(RECOVERY_KEY.into())
            {
                next_recovery_check = tokio::time::Instant::now() + Duration::from_secs(2);
                let worker = host.clone();
                let observe = port.clone();
                let request = request.clone();
                jobs.spawn(async move {
                    use super::super::desktop::ScopedRecoveryStatus;
                    let result = worker.client.command(json!({"op":"scoped-recovery-status","request":request})).await;
                    let status = result.ok().and_then(|value| serde_json::from_value::<ScopedRecoveryStatus>(value).ok());
                    observe.refresh_scoped_recovery(status);
                    (RECOVERY_KEY.to_owned(), None, true, Ok(()))
                });
            }
            let catalogue=host.ui.account_status.lock().map_err(|_|anyhow::anyhow!("Account status"))?.clone();
            if let Some(catalogue)=catalogue {
                let updated=display::choices(&catalogue)?;
                if updated!=known || catalogue_generation!=catalogue["generation"].as_u64(){
                    host.ui.prompts.selection.choices(updated.clone())?;known=updated;
                    catalogue_generation=catalogue["generation"].as_u64();
                    port.catalogue(&host.ui,&catalogue,false);
                    let selection = &host.ui.prompts.selection;
                    let preferred = port.preferred_conversation();
                    if !auto_selected && preferred.is_none() && !port.explicit_unbound()
                        && let Some(choice) = selection.listed().into_iter().find(|c| !c.label.ends_with("/2"))
                        && let Some(change) = selection.begin_default_choice(&choice, || host.ui.prompts.clear())?
                    {
                        auto_selected = display::publish(&host, &change, &known).is_ok();
                    }
                    if let Some((relationship, context)) = preferred
                        && let Some(choice) = selection.listed().into_iter().find(|choice| {
                            artifact::hex(&choice.binding.context.relationship) == relationship
                                && context.as_ref().map_or_else(|| !choice.label.ends_with("/2"), |wanted|
                                    artifact::hex(&choice.binding.context.context) == *wanted)
                        })
                        && let Some(change) = selection.begin_default_choice(&choice, || host.ui.prompts.clear())?
                    {
                        // A newer explicit gesture can win after we capture the default.
                        let _ = display::publish(&host, &change, &known);
                    }
                }
            }
            let preferred=port.preferred_contact();
            display::show_initial_for(&host,preferred.as_deref())?;
            if tokio::time::Instant::now()>=next_renewal && !port.confirming.load(Ordering::Acquire) {
                for (id,pair) in host.snapshot()? {
                    if busy.contains(&id){continue}
                    let first=!renewal_initialized.contains(&id);
                    let needs=pair.local.try_lock().is_ok_and(|l|l.ready && (first || l.incoming_renewal.is_some() || l.renew_requested));
                    let selected=preferred.as_ref()==Some(&id) && host.ui.prompts.selection.capture().is_some_and(|t|artifact::hex(&t.binding.context.relationship)==id);
                    let pending=selected && pair.local.try_lock().is_ok_and(|l|l.setup.as_ref().and_then(|s|s.record.renewal.as_ref()).is_some_and(|s|s.pending.is_some()));
                    if !needs && !pending{continue}
                    renewal_initialized.insert(id.clone());busy.insert(id.clone());
                    let h=host.clone();
                    let selected_id=id.clone();
                    jobs.spawn(async move {
                        let result=tokio::task::spawn_blocking(move||->Result<()> {
                            let report=display::continuity(&h,&pair,None,first)?;
                            if selected && h.ui.desktop.as_ref().is_some_and(|p|p.preferred_contact().as_ref()==Some(&selected_id)) && let Some(prompt)=&report.prompt {super::super::continuity::show_prompt(&pair.local,&h.ui,prompt,&mut String::new())?;}
                            Ok(())
                        }).await.map_err(anyhow::Error::from).and_then(|r|r);
                        (id,None,false,result)
                    });
                }
                next_renewal=tokio::time::Instant::now()+Duration::from_secs(1);
            }
            let input=host.ui.input.try_lock().ok().and_then(|r|r.try_recv().ok());
            let Some(input)=input else{tokio::time::sleep(Duration::from_millis(20)).await;continue};
            if let Some(change)=&input.selection {
                let result=display::publish(&host,change,&known);
                port.complete(input.action,result.err().map(|e|e.to_string()));continue;
            }
            let action=input.action;
            if matches!(input.intent, Intent::ScopedDisclosure(_)) {
                let key = String::from("scoped-disclosure");
                if !busy.insert(key.clone()) {
                    port.complete(action, Some("Текущая проверка удостоверений ещё выполняется".into()));
                    continue;
                }
                let Intent::ScopedDisclosure(command) = input.intent else { unreachable!() };
                let worker = host.clone();
                let observe = port.clone();
                let selected = input.target;
                jobs.spawn(async move {
                    let result = tokio::task::spawn_blocking(move ||
                        run_scoped_disclosure(&worker, &observe, selected, command)
                    ).await.map_err(anyhow::Error::from).and_then(|result| result);
                    (key, action, false, result)
                });
                continue;
            }
            if let Intent::RecoveryDiscovery { expected, enabled, scope } = &input.intent {
                let key = String::from("recovery-discovery-settings");
                if !busy.insert(key.clone()) {
                    port.complete(action, Some("Настройка ещё сохраняется".into()));
                    continue;
                }
                let client = host.client.clone();
                let (expected, enabled, scope) = (*expected, *enabled, *scope);
                let request = artifact::id()?;
                jobs.spawn(async move {
                    let result = client.command(json!({"op":"recovery-discovery-settings","action":request,
                        "expected":expected,"enabled":enabled,"scope":scope})).await
                        .and_then(|value| {
                            let confirmed = if let Some(scope) = scope {
                                value["contacts"].as_array().is_some_and(|contacts| contacts.iter().any(|entry| {
                                    serde_json::from_value::<kilogram_state::indexed_dialog::RecoveryScope>(entry["scope"].clone())
                                        .is_ok_and(|reported| reported == scope)
                                        && entry["allowed"].as_bool() == Some(enabled)
                                })) || value["rooms"].as_array().is_some_and(|rooms| rooms.iter().any(|entry| {
                                    let policy = &entry["policy"];
                                    serde_json::from_value::<kilogram_state::indexed_dialog::RecoveryScope>(policy["scope"].clone())
                                        .is_ok_and(|reported| reported == scope) && policy["allowed"].as_bool() == Some(enabled)
                                })) || value["room_replacements"].as_array().is_some_and(|rooms| rooms.iter().any(|entry| {
                                    serde_json::from_value::<kilogram_state::indexed_dialog::RecoveryScope>(entry["scope"].clone())
                                        .is_ok_and(|reported| reported == scope) && entry["allowed"].as_bool() == Some(enabled)
                                }))
                            } else {
                                value["enabled"].as_bool() == Some(enabled)
                            };
                            ensure!(confirmed, "Сохранение настройки не подтверждено");
                            Ok(())
                        });
                    (key, action, false, result)
                });
                continue;
            }
            let recovery_action = match &input.intent {
                Intent::RecoveryPrepare { target, request } =>
                    Some(json!({"op":"recovery-prepare","target":target,"request":request})),
                Intent::RecoveryReplaceRoom { scope, expected, request } =>
                    Some(json!({"op":"recovery-replace-room","scope":scope,"expected":expected,"request":request})),
                Intent::RecoveryPrepareRoom { room, request } =>
                    Some(json!({"op":"recovery-prepare-room","room":room,"request":request})),
                Intent::RecoveryPropose { scope, expected } =>
                    Some(json!({"op":"recovery-propose","scope":scope,"expected":expected})),
                Intent::RecoveryRefuse { scope, expected, displayed } =>
                    Some(json!({"op":"recovery-refuse","scope":scope,"expected":expected,"displayed":displayed})),
                Intent::RecoveryReview { scope, expected, displayed } =>
                    Some(json!({"op":"recovery-review","scope":scope,"expected":expected,"displayed":displayed})),
                Intent::RecoveryFinal { scope, expected, displayed } =>
                    Some(json!({"op":"recovery-final","scope":scope,"expected":expected,"displayed":displayed})),
                _ => None,
            };
            if let Some(mut recovery_action) = recovery_action {
                let key = String::from("recovery-preparation");
                if !busy.insert(key.clone()) {
                    port.complete(action, Some("Подготовка ещё сохраняется".into()));
                    continue;
                }
                let client = host.client.clone();
                let identifier = artifact::id()?;
                recovery_action["action"] = json!(identifier);
                jobs.spawn(async move {
                    let result = client.command(recovery_action).await.and_then(|value| {
                            ensure!(value["accepted"].as_str() == Some(identifier.as_str()),
                                "Сохранение подготовки не подтверждено");
                            Ok(())
                        });
                    (key, action, false, result)
                });
                continue;
            }
            if matches!(input.intent, Intent::ScopedRecovery(..)) {
                let key = RECOVERY_KEY.to_owned();
                if !busy.insert(key.clone()) {
                    port.complete(action, Some("Текущая проверка комплекта ещё выполняется".into()));
                    continue;
                }
                let Intent::ScopedRecovery(operation, passphrase) = input.intent else { unreachable!() };
                let worker = host.clone();
                let observe = port.clone();
                let request = artifact::id()?;
                recovery_request = Some(request.clone());
                next_recovery_check = tokio::time::Instant::now() + Duration::from_secs(2);
                jobs.spawn(async move {
                    let result = run_scoped_recovery(&worker, &observe, request, operation, passphrase).await;
                    (key, action, false, result)
                });
                continue;
            }
            if matches!(input.intent, Intent::ScopedAdvance(_)) {
                let key = String::from("scoped-device-advance");
                if !busy.insert(key.clone()) {
                    port.complete(action, Some("Смена устройства уже выполняется".into()));
                    continue;
                }
                let Intent::ScopedAdvance(command) = input.intent else { unreachable!() };
                let worker = host.clone();
                let selected = input.target;
                jobs.spawn(async move {
                    use super::super::desktop::ScopedAdvanceAction as Action;
                    let result = tokio::task::spawn_blocking(move || -> Result<()> {
                        worker.ui.check_open()?;
                        let selection = selected.as_ref().context("Выберите контекстную переписку")?;
                        let (contact, slot) = display::scoped_selection(&worker, Some(selection))?
                            .context("Контекстная переписка изменилась")?;
                        ensure!(slot == 0 && worker.ui.prompts.selection.is_current(selection), "Показанная переписка изменилась");
                        let target = ContextRef3 { relationship: contact.relationship, context: contact.contexts[slot].clone() };
                        match command {
                            Action::Start { invitation } => super::scoped_advance::start(&worker, target, invitation, false),
                            Action::RenewPermission => super::scoped_advance::start(&worker, target, None, true),
                            Action::Confirm { shown } => super::scoped_advance::confirm(&worker, target, &shown),
                        }
                    }).await.map_err(anyhow::Error::from).and_then(|result| result);
                    (key, action, false, result)
                });
                continue;
            }
            if matches!(input.intent, Intent::ScopedInvite(_)) {
                if !busy.insert("add".into()) {
                    port.complete(action, Some("Текущее добавление ещё не завершено".into()));
                    continue;
                }
                let Intent::ScopedInvite(command) = input.intent else { unreachable!() };
                let receiver = host.clone();
                jobs.spawn(async move {
                    use super::super::desktop::ScopedInviteAction as Action;
                    let result = tokio::task::spawn_blocking(move || match command {
                        Action::Start { alias, displayed_name, invitation } => super::scoped_fresh::start(&receiver, alias, displayed_name, invitation),
                        Action::Confirm { card, shown, displayed_name } => super::scoped_fresh::confirm(&receiver, &card, &shown, displayed_name),
                    }).await.map_err(anyhow::Error::from).and_then(|result| result);
                    (String::from("add"), action, false, result)
                });
                continue;
            }
            if let Intent::Add{label,invitation}=&input.intent {
                if busy.contains("add") || port.confirming.load(Ordering::Acquire){port.complete(action,Some("Текущее добавление ещё не завершено".into()));continue}
                busy.insert("add".into());let h=host.clone();let label=label.clone();let invitation=invitation.clone();
                jobs.spawn(async move {let result=display::add_contact(&h,label,invitation).await;(String::from("add"),action,false,result)});continue;
            }
            if let Intent::CancelAdd{relationship,metadata,operation}=&input.intent {
                let key=relationship.clone();
                let pair=host.pairs.lock().map_err(|_|anyhow::anyhow!("Catalogue"))?.get(&key).cloned();
                let Some(pair)=pair else{port.complete(action,Some("Приглашение уже изменилось".into()));continue};
                if busy.contains(&key){port.complete(action,Some("Действие этой переписки ещё выполняется".into()));continue}
                busy.insert(key.clone());let h=host.clone();let metadata=metadata.clone();let operation=operation.clone();let rel=key.clone();
                jobs.spawn(async move {
                    let result=tokio::task::spawn_blocking(move||display::cancel_bound(&h,&pair,&rel,&metadata,&operation)).await.map_err(anyhow::Error::from).and_then(|r|r);
                    (key,action,false,result)
                });continue;
            }
            if matches!(input.intent,Intent::Accept|Intent::Decline) {
                let pair=display::initial_for_input(&host,&input)?.map(|(pair,_,_,_)|pair);
                let key=host.snapshot()?.into_iter().find(|(_,p)|pair.as_ref().is_some_and(|candidate|Arc::ptr_eq(p,candidate))).map(|(id,_)|id);
                let (Some(key),Some(pair))=(key,pair) else{port.complete(action,Some("Показанное решение изменилось; требуется новое действие".into()));continue};
                if busy.contains(&key){port.complete(action,Some("Действие этой переписки ещё выполняется".into()));continue}
                busy.insert(key.clone());let h=host.clone();
                jobs.spawn(async move {
                    let result=tokio::task::spawn_blocking(move||apply_initial(&h,&pair,&input)).await.map_err(anyhow::Error::from).and_then(|r|r);
                    (key,action,false,result)
                });continue;
            }
            if matches!(input.intent, Intent::Message{..} | Intent::Request{..})
                && host.scoped_enabled.load(Ordering::Acquire)
            {
                match display::observed_scoped_send(&host, input.target.as_ref()) {
                    Ok(Some((contact,slot))) => {
                        let id = contact.relationship.clone();
                        if !busy.insert(id.clone()) {
                            port.complete(action,Some("Действие этой переписки ещё выполняется".into()));
                            continue;
                        }
                        let (request,operation) = match input.intent {
                            Intent::Message{request} => (request,None),
                            Intent::Request{request,retry} => (request,Some(
                                if retry {RequestOperation::Retry} else {RequestOperation::Status}
                            )),
                            _ => unreachable!("checked direct request"),
                        };
                        let h = host.clone();
                        jobs.spawn(async move {
                            let result = display::send_scoped_message(
                                &h,contact,slot,&input.text,request,operation,action,
                            ).await;
                            (id,action,true,result)
                        });
                        continue;
                    }
                    Ok(None) => {}
                    Err(error) => {
                        port.send_problem(action,matches!(input.intent,Intent::Message{..}),error.to_string());
                        port.complete(action,Some(error.to_string()));
                        continue;
                    }
                }
            }
            let Some((id,pair,slot))=bound_action(&host,&port,&input,&known,&busy) else {continue};
            busy.insert(id.clone());let h=host.clone();
            let send=matches!(input.intent,Intent::Message{..}|Intent::Request{..});
            let preferred_id=id.clone();
            jobs.spawn(async move {
                let result=match &input.intent {
                    Intent::Message{request}=>display::send_message(&h,id.clone(),pair,slot,&input.text,Some(*request),None,action).await,
                    Intent::Request{request,retry}=>display::send_message(&h,id.clone(),pair,slot,&input.text,Some(*request),Some(if *retry{RequestOperation::Retry}else{RequestOperation::Status}),action).await,
                    Intent::Renew|Intent::RenewAccept|Intent::RenewDecline=>tokio::task::spawn_blocking(move||->Result<()> {
                        let report=display::continuity(&h,&pair,Some(&input),true)?;
                        if h.ui.desktop.as_ref().is_some_and(|p|p.preferred_contact().as_ref()==Some(&preferred_id)) && let Some(prompt)=&report.prompt {super::super::continuity::show_prompt(&pair.local,&h.ui,prompt,&mut String::new())?;}
                        Ok(())
                    }).await.map_err(anyhow::Error::from).and_then(|r|r),
                    Intent::ScopedUpgrade(_) => tokio::task::spawn_blocking(move || -> Result<()> {
                        use super::super::desktop::ScopedUpgradeAction as Action;
                        let Intent::ScopedUpgrade(command) = input.intent else { unreachable!() };
                        let target = input.target.as_ref().context("Выберите прежнюю переписку")?;
                        ensure!(slot == 0 && h.ui.prompts.selection.is_current(target), "Показанная переписка изменилась");
                        match command {
                            Action::Start { name } => super::scoped_upgrade::begin(&h, &preferred_id, &pair, name),
                            Action::Reply { shown, name } => super::scoped_upgrade::respond_to_offer(&h, &preferred_id, &pair, &shown, name),
                            Action::Confirm { shown } => super::scoped_upgrade::confirm(&h, &preferred_id, &pair, &shown),
                            Action::Seal { shown } => super::scoped_upgrade::seal(&h, &preferred_id, &pair, &shown),
                            Action::Decline { shown } => super::scoped_upgrade::decline(&h, &preferred_id, &pair, &shown),
                        }
                    }).await.map_err(anyhow::Error::from).and_then(|r|r),
                    _=>Err(anyhow::anyhow!("Неподдерживаемое типизированное действие")),
                };
                (id,action,send,result)
            });
        }
    }.await;
    host.ui.stop.store(true, Ordering::Release);
    let mut cleanup = None;
    if let Err(error) = files.await { cleanup = Some(anyhow::Error::from(error)); }
    match groups.await {
        Err(error) => cleanup = Some(anyhow::Error::from(error)),
        Ok(Err(error)) => cleanup = Some(error),
        Ok(Ok(())) => (),
    }
    if let Err(error) = revisions.await.map_err(anyhow::Error::from).and_then(|result|result) {
        cleanup = Some(error);
    }
    if let Err(error) = notifications.await {
        cleanup = Some(anyhow::Error::from(error));
    }
    while let Some(job) = jobs.join_next().await {
        match job {
            Ok((_, action, send, result)) => {
                if let Err(e) = result {
                    if send {
                        port.send_problem(action, false, e.to_string())
                    } else {
                        port.complete(action, Some(e.to_string()))
                    }
                }
            }
            Err(e) => cleanup = Some(anyhow::anyhow!("Joined action failed: {e}")),
        }
    }
    let joined =
        tokio::task::spawn_blocking(move || -> Result<()> { join_readers(readers) }).await?;
    if let Err(e) = joined {
        cleanup = Some(e);
    }
    match (result, cleanup) {
        (Err(primary), Some(cleanup)) => {
            Err(primary.context(format!("Separate presenter cleanup: {cleanup:#}")))
        }
        (Err(e), None) => Err(e),
        (Ok(()), Some(e)) => Err(e),
        (Ok(()), None) => Ok(()),
    }
}

async fn file_presenter(host: Arc<Host>, port: Arc<Port>) {
    let target_for = |binding: &Binding| ContextRef3 {
        relationship: artifact::hex(&binding.context.relationship),
        context: artifact::hex(&binding.context.context),
    };
    let mut actions = BTreeMap::<String, String>::new();
    let mut exports = BTreeMap::<String, String>::new();
    let mut export_acks = BTreeMap::<String, BTreeSet<String>>::new();
    let mut unknown = BTreeMap::<String, (ContextRef3, [u8; 16])>::new();
    while !host.ui.stop.load(Ordering::Acquire) {
        if let Some(input) = port.next_archive_file() {
            let reply = if input.check(&port, &host.ui.prompts.selection).is_ok() {
                host.client.command(input.request()).await
            } else {
                Ok(json!({"state":"changed"}))
            };
            port.finish_archive_file(input, reply);
        }
        if let Some(input) = port.next_file_command() {
            let target = target_for(&input.target.binding);
            let context = target.context.clone();
            let original = match &input.intent { FileIntent::Send { request, .. } => Some(*request), _ => None };
            if !host.ui.prompts.selection.is_current(&input.target) {
                if let FileIntent::Export { id, .. } = &input.intent {
                    port.reject_unstarted_export(&context, id);
                }
                port.finish_file_action(&context, original, true, "changed", None);
                continue;
            }
            let command = match input.intent {
                FileIntent::Import(path) => json!({"op":"import-file","target":target,"path":path}),
                FileIntent::Send { object, revision, request } => json!({"op":"send-file","target":target,"object":object,"revision":revision,"request":artifact::hex(&request)}),
                FileIntent::Download { event, paused } => json!({"op":"download-file","target":target,"event":event,"paused":paused}),
                FileIntent::Export { id, event, path, conflict } => {
                    let reply = host.client.command(json!({"op":"export-file","target":target,"id":id,"event":event,"destination":path,"replace":conflict.is_some(),"conflict":conflict})).await;
                    exports.insert(context.clone(), id.clone());
                    if reply.is_ok() {
                        port.finish_file_action(&context, None, true, "writing", Some(&id));
                    }
                    continue;
                }
                FileIntent::Retire { object, revision } => json!({"op":"retire-file","target":target,"object":object,"revision":revision}),
                FileIntent::CancelExport { id } => json!({"op":"cancel-file-export","target":target,"id":id}),
                FileIntent::ResolveExport { id } => json!({"op":"acknowledge-export","target":target,"id":id,"manual":true}),
                FileIntent::DeclineReplace { id } => json!({"op":"acknowledge-export","target":target,"id":id,"manual":false}),
                FileIntent::CheckExport { id, discard } => json!({"op":"check-file-export","target":target,"id":id,"discard":discard}),
            };
            match host.client.command(command).await {
                Ok(reply) => {
                    let id = reply["id"].as_str();
                    if let Some(id) = id { actions.insert(context.clone(), id.into()); }
                    port.finish_file_action(&context, original, true, reply["state"].as_str().unwrap_or("accepted"), id);
                }
                Err(_) if original.is_some() => {
                    if let Some(request) = original { unknown.insert(context.clone(), (target, request)); }
                    port.finish_file_action(&context, original, false, "unknown", None);
                }
                Err(_) => { port.finish_file_action(&context, None, true, "failed", None); }
            }
        }
        if let Some(selected) = host.ui.prompts.selection.capture() {
            let target = target_for(&selected.binding);
            let context = target.context.clone();
            if let Some((scoped, request)) = unknown.get(&context) {
                if let Ok(reply) = host.client.command(json!({"op":"file-request","target":scoped,"request":artifact::hex(request)})).await {
                    if let Some(state @ ("queued" | "absent")) = reply["state"].as_str() {
                        port.finish_file_action(&context, Some(*request), true, state, None);
                        unknown.remove(&context);
                    }
                }
            }
            if let Some(id) = actions.get(&context) {
                if let Ok(reply) = host.client.command(json!({"op":"file-action-status","id":id})).await {
                    if let Some(state @ ("ready" | "saved" | "conflict" | "failed" | "unknown" | "cancelled" | "removed" | "checked" | "remove-cleanup")) = reply["state"].as_str() {
                        port.finish_file_action(&context, None, true, state, None);
                        actions.remove(&context);
                    }
                }
            }
            if let Some(id) = exports.get(&context)
                && let Ok(reply) = host.client.command(json!({"op":"export-status","target":target,"id":id})).await
                && let Some(state) = reply["state"].as_str().filter(|state| *state != "writing")
                && (reply["acknowledge"] != true || export_acks.values().map(BTreeSet::len).sum::<usize>() < 64)
                && port.finish_file_export(&context, id, if state == "absent" { "unknown" } else { state })
            {
                if reply["acknowledge"] == true {
                    export_acks.entry(context.clone()).or_default().insert(id.clone());
                }
                exports.remove(&context);
            }
            if let Some(receipts) = export_acks.get_mut(&context) {
                if let Some(id) = receipts.first()
                    && host.client.command(json!({"op":"acknowledge-export","target":target,"id":id,"manual":false})).await.is_ok()
                {
                    receipts.pop_first();
                }
            }
            if let Ok(files) = host.client.command(json!({"op":"files","target":target})).await {
                if let Ok(view) = serde_json::from_value::<FileStatus>(files) {
                    port.publish_files(context, view);
                }
            }
        }
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
}
pub(super) fn apply_initial(host: &Host, pair: &Arc<Pair>, input: &Input) -> Result<()> {
    if matches!(input.intent, Intent::Decline) {
        decline(host, pair, input)
    } else {
        ensure!(
            matches!(input.intent, Intent::Accept),
            "Initial decision intent"
        );
        display::approve_bound(host, input, pair, || Ok(()))
    }
}
fn decline(host: &Host, pair: &Arc<Pair>, input: &Input) -> Result<()> {
    let _signer = host.signer.lock().map_err(|_| anyhow::anyhow!("Signer"))?;
    let l = pair.local.lock().map_err(|_| anyhow::anyhow!("Contact"))?;
    let (peer, artifact) = l.approval.as_ref().context("Decision changed")?;
    let subject = hash(&serde_json::to_vec(&(peer.to_string(), artifact))?);
    let store = l.account_store.as_ref().context("Scoped store")?;
    let id = store.relationship.clone();
    host.ui.prompts.apply_confirmation(input,"/accept",&subject,&host.ui.stop,||->Result<()> {
        let raw=host.client.blocking_pair(&id)?;
        host.client.blocking(json!({"op":"cancel","relationship":id,"expected_hash":hash(&raw),"operation":artifact::id()?}))?;
        host.pairs.lock().map_err(|_|anyhow::anyhow!("Catalogue"))?.remove(&id);
        Ok(())
    })?;
    host.changes.notify_one();
    Ok(())
}

#[cfg(test)]
mod lifecycle_tests {
    use super::*;
    #[test]
    fn desktop_reader_partial_spawn_failure_stops_and_joins_started_lane() -> Result<()> {
        let stop = Arc::new(AtomicBool::new(false));
        let completed = Arc::new(AtomicBool::new(false));
        let result = spawn_readers(&stop, |lane| {
            if lane == 1 {
                return Err(std::io::Error::other("controlled second-lane failure"));
            }
            let stop = stop.clone();
            let completed = completed.clone();
            std::thread::Builder::new().spawn(move || {
                while !stop.load(Ordering::Acquire) {
                    std::thread::yield_now();
                }
                completed.store(true, Ordering::Release);
            })
        });
        ensure!(
            result.is_err() && stop.load(Ordering::Acquire) && completed.load(Ordering::Acquire)
        );
        ensure!(
            result
                .err()
                .is_some_and(|e| e.to_string().contains("second-lane failure"))
        );
        Ok(())
    }
    #[test]
    fn desktop_reader_cleanup_joins_later_lane_after_first_panic() -> Result<()> {
        let done = Arc::new(AtomicBool::new(false));
        let first =
            std::thread::Builder::new().spawn(|| assert!(false, "controlled reader panic"))?;
        let completed = done.clone();
        let second = std::thread::Builder::new().spawn(move || {
            std::thread::sleep(Duration::from_millis(10));
            completed.store(true, Ordering::Release);
        })?;
        ensure!(join_readers(vec![first, second]).is_err());
        ensure!(done.load(Ordering::Acquire));
        Ok(())
    }
}
