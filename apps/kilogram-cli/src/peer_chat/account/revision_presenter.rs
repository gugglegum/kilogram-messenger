use super::*;
use crate::peer_chat::desktop::{RevisionAction, RevisionCommand, RevisionSelection, VersionPage};
use kilogram_first_dialog::composer::{
    EditAddress, EditSlot, OriginalRevision, RevisionResolution,
};

pub(super) async fn run(host: Arc<Host>, port: Arc<Port>) -> Result<()> {
    let mut unsaved = BTreeSet::new();
    loop {
        let closing = host.ui.stop.load(Ordering::Acquire);
        let Some(command) = port.revision_work() else {
            if closing {
                break;
            }
            tokio::time::sleep(Duration::from_millis(28)).await;
            continue;
        };
        let RevisionCommand { selected, action } = command;
        let save = match &action {
            RevisionAction::Save { key, .. } => Some(key.clone()),
            _ => None,
        };
        if closing && !matches!(&action, RevisionAction::Save { .. }) {
            continue;
        }
        let result = apply(&host, &port, &selected, action).await;
        if let Some(key) = save {
            if result.is_ok() {
                unsaved.remove(&key);
            } else {
                unsaved.insert(key);
            }
        }
        port.revision_report(&selected, result);
    }
    ensure!(
        unsaved.is_empty() || port.abandons_unsaved_drafts(),
        "Не подтверждено сохранение текста редактора при закрытии"
    );
    Ok(())
}

async fn apply(
    host: &Host,
    port: &Port,
    selected: &RevisionSelection,
    action: RevisionAction,
) -> Result<Option<VersionPage>> {
    let composer = host.composer()?;
    let address = selected.address();
    match action {
        RevisionAction::Save { key, stamp, text } => {
            // Text already typed while that editor was shown belongs to its
            // original slot even if selection changes before protected IO.
            tokio::task::spawn_blocking(move || composer.save_edit(key, stamp, text)).await??;
        }
        action => {
            ensure!(
                port.revision_authorized(&host.ui, selected),
                "Показанная переписка изменилась"
            );
            match action {
                RevisionAction::Begin { target, text } => {
                    tokio::task::spawn_blocking(move || composer.open_edit(address, target, text))
                        .await??;
                }
                RevisionAction::Continue { expected, target } => {
                    ensure!(expected.can_continue_to(&address, &target), "Исходную редакцию ещё нельзя заменить");
                    ensure!(composer.snapshot().is_some_and(|snapshot| snapshot.available && snapshot.revisions.contains(&expected)),
                        "Черновик или исходная редакция изменились");
                    check_target(host, &address, &target).await?;
                    if let Some(original) = expected.pending.as_ref()
                        && original.state == RevisionResolution::Absent
                    {
                        // Resolve the exact old intent before freeing even a
                        // locally known refusal. A channel can hold a bound
                        // prepublication intent that must be canceled first.
                        ensure!(lookup(host, &expected.address, original).await? == RevisionResolution::Absent,
                            "Исходная редакция изменилась. Проверьте её ещё раз.");
                        ensure!(port.revision_authorized(&host.ui, selected), "Показанная переписка изменилась");
                        if let EditAddress::Group { id, .. } = &expected.address {
                            host.client.command(json!({"op":"group-revision-cancel","group":id,"revision":original.intent})).await?;
                        }
                        check_target(host, &address, &target).await?;
                    }
                    ensure!(port.revision_authorized(&host.ui, selected), "Показанная переписка изменилась");
                    tokio::task::spawn_blocking(move || composer.continue_edit(expected, address, target)).await??;
                }
                RevisionAction::History {
                    event,
                    offset,
                    cursor,
                } => {
                    let mut raw =
                        command(&address, "direct-version-history", "group-version-history");
                    raw["event"] = json!(event);
                    raw["offset"] = json!(offset);
                    raw["cursor"] = json!(cursor);
                    return Ok(Some(serde_json::from_value(
                        host.client.command(raw).await?,
                    )?));
                }
                RevisionAction::Close { key, stamp } => {
                    let snapshot = composer
                        .snapshot()
                        .context("Сохранённые редакции недоступны")?;
                    if let Some(slot) = snapshot
                        .revisions
                        .iter()
                        .find(|slot| slot.key() == key && slot.stamp == stamp)
                        && let EditAddress::Group { id, .. } = &slot.address
                        && let Some(original) = slot
                            .pending
                            .as_ref()
                            .filter(|original| original.state == RevisionResolution::Absent)
                    {
                        host.client.command(json!({"op":"group-revision-cancel","group":id,"revision":original.intent})).await?;
                    }
                    tokio::task::spawn_blocking(move || composer.close_edit(key, stamp)).await??;
                }
                RevisionAction::Submit { slot, operation } => {
                    ensure!(
                        address == slot.address && slot.pending.is_none(),
                        "Исходная редакция уже существует"
                    );
                    if operation == kilogram_protocol::revisions_v1::Operation::Retract {
                        check_target(host, &address, &slot.target).await?;
                        ensure!(port.revision_authorized(&host.ui, selected), "Показанная переписка изменилась");
                    }
                    let mut request = [0; 16];
                    getrandom::fill(&mut request)
                        .map_err(|_| anyhow::anyhow!("Идентификатор редакции недоступен"))?;
                    let intent = slot.target.bind(slot.stamp, request, operation);
                    intent.check()?;
                    let original = OriginalRevision {
                        stamp: slot.stamp,
                        intent,
                        state: RevisionResolution::Unknown,
                    };
                    submit(host, port, selected, &slot, original).await?;
                }
                RevisionAction::Inspect(slot) => {
                    ensure!(selected.matches(&slot.address), "Редактор другой переписки");
                    let original = slot
                        .pending
                        .clone()
                        .context("Исходный запрос редакции недоступен")?;
                    let resolution = lookup(host, &slot.address, &original).await?;
                    let key = slot.key();
                    tokio::task::spawn_blocking(move || {
                        composer.finish_edit(key, original, resolution)
                    })
                    .await??;
                }
                RevisionAction::Retry(slot) => {
                    ensure!(selected.matches(&slot.address), "Редактор другой переписки");
                    let mut original = slot
                        .pending
                        .clone()
                        .context("Исходный запрос редакции недоступен")?;
                    ensure!(
                        original.state == RevisionResolution::Absent,
                        "Сначала проверьте исходную редакцию"
                    );
                    original.state = RevisionResolution::Unknown;
                    submit(host, port, selected, &slot, original).await?;
                }
                RevisionAction::Save { .. } => unreachable!(),
            }
        }
    }
    Ok(None)
}

fn command(address: &EditAddress, direct: &str, group: &str) -> Value {
    match address {
        EditAddress::Direct(binding) => {
            json!({"op":direct,"target":{"relationship":binding.relationship,"context":binding.context}})
        }
        EditAddress::Group { id, .. } => json!({"op":group,"group":id}),
    }
}

async fn check_target(host: &Host, address: &EditAddress, target: &kilogram_first_dialog::composer::EditTarget) -> Result<()> {
    let mut raw = command(address, "direct-revision-target", "group-revision-target");
    raw["event"] = json!(artifact::hex(&target.original.event));
    if let EditAddress::Group { head, .. } = address {
        raw["head"] = json!(head);
    }
    let current: Option<kilogram_first_dialog::composer::EditTarget> = serde_json::from_value(host.client.command(raw).await?)?;
    ensure!(current.as_ref() == Some(target), "Версия или аудитория изменилась. Выберите строку заново.");
    Ok(())
}

async fn lookup(
    host: &Host,
    address: &EditAddress,
    original: &OriginalRevision,
) -> Result<RevisionResolution> {
    let mut raw = command(address, "direct-revision-status", "group-revision-status");
    raw["revision"] = json!(original.intent);
    decode_reply(host.client.command(raw).await?)
}

async fn submit(
    host: &Host,
    port: &Port,
    selected: &RevisionSelection,
    slot: &EditSlot,
    original: OriginalRevision,
) -> Result<()> {
    let composer = host.composer()?;
    let (writer, key, captured) = (composer.clone(), slot.key(), original.clone());
    tokio::task::spawn_blocking(move || writer.prepare_edit(key, captured)).await??;
    ensure!(
        port.revision_authorized(&host.ui, selected),
        "Выбор изменился; исходный запрос редакции сохранён для проверки"
    );
    let mut raw = command(&slot.address, "direct-revision", "group-revision");
    if let EditAddress::Group { head, .. } = &slot.address {
        raw["head"] = json!(head);
    }
    raw["revision"] = json!(original.intent);
    let response = host.client.command(raw).await.and_then(decode_reply);
    if crate::ordered_dialog::runtime2::group_presenter_barrier(
        "revision-after-runtime-reply",
        &host.ui.stop,
    )
    .await?
    {
        return Ok(());
    }
    let resolution = match response {
        Ok(resolution) => resolution,
        Err(error) => {
            if let Ok(resolution) = lookup(host, &slot.address, &original).await {
                let key = slot.key();
                tokio::task::spawn_blocking(move || {
                    composer.finish_edit(key, original, resolution)
                })
                .await??;
            }
            return Err(error);
        }
    };
    let key = slot.key();
    tokio::task::spawn_blocking(move || composer.finish_edit(key, original, resolution)).await??;
    Ok(())
}

fn decode_reply(value: Value) -> Result<RevisionResolution> {
    Ok(match value["state"].as_str() {
        Some("event") => RevisionResolution::Event(kilogram_runtime_ipc::ordered2::id(
            value["event"].as_str().context("Нет EventId редакции")?,
        )?),
        Some("queued") => RevisionResolution::Queued,
        Some("absent") => RevisionResolution::Absent,
        Some("terminal") => RevisionResolution::Terminal,
        _ => anyhow::bail!("Ответ по исходной редакции недоступен"),
    })
}
