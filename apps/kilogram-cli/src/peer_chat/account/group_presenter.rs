use super::*;
use crate::ordered_dialog::runtime2::group_presenter_barrier;
use crate::ordered_dialog::state::hex;
use crate::peer_chat::desktop::{GroupAction, GroupCommand, GroupEdit, GroupFileAction, GroupsView, PresentedGroup,
    ReactionKey, ReactionWork, ReadingPage, ReadingSelection, ReadingWork, ReplyAction, ReplyCard,
    ReplyResult, ReplyTargetRow, SearchJob, SearchReply, ForwardAction, ForwardResult,
    ConversationFilesJob, ConversationFilesReply, conversation_file_types};
use kilogram_first_dialog::composer::{GroupDraft, GroupIntent};
use kilogram_state::indexed_dialog::reading::{Point as ReadingPoint, Summary as ReadingSummary, Target as ReadingTarget};

pub(super) async fn run(host: Arc<Host>, port: Arc<Port>) -> Result<()> {
    let mut refresh = tokio::time::Instant::now();
    let mut older = None::<(u64, String)>;
    let mut unsaved = BTreeMap::new();
    let mut files_instance = None;
    loop {
        group_presenter_barrier("group-before-work", &host.ui.stop).await?;
        let (edits, action) = port.group_work();
        unsaved.extend(edits);
        for (group, text) in std::mem::take(&mut unsaved) {
            if let Err(error) = save(&host, &group, text.clone()).await {
                port.group_draft_problem(&group, format!("Черновик группы не сохранён: {error}"));
                unsaved.insert(group, text);
            }
        }
        if host.ui.stop.load(Ordering::Acquire) {
            while let Some((id, selection, work)) = port.reading_work() {
                if matches!(work, ReadingWork::Mark(_)) {
                    port.reading_finish(id, selection, reading_action(&host, &port, selection, work).await);
                }
            }
            ensure!(
                unsaved.is_empty(),
                "Черновик группы остался в памяти при завершении"
            );
            return Ok(());
        }
        if let Some((id, selection, work)) = port.reading_work() {
            port.reading_finish(id, selection, reading_action(&host, &port, selection, work).await);
        }
        let mut force = false;
        if let Some(action) = action {
            let generation = match &action {
                GroupCommand::Create { generation, .. } => *generation,
                GroupCommand::Selected(shown, _) | GroupCommand::Send(shown, _) => {
                    shown.selection()
                }
            };
            let result = match action {
                GroupCommand::Create { title, request, channel, scoped, .. } => host
                    .client
                    .command(if scoped {
                        json!({"op":"scoped-room-create","title":title,"request":artifact::hex(&request),"channel":channel})
                    } else {
                        json!({"op":if channel { "channel-create" } else { "group-create" },
                            "title":title,"request":artifact::hex(&request)})
                    })
                    .await
                    .map(|_| if channel { "Канал создан" } else { "Группа создана" }.to_owned()),
                GroupCommand::Selected(shown, GroupAction::Older(cursor)) => {
                    if let Some((generation, id, _)) = port
                        .group_selection()
                        .filter(|(_, id, _)| id == &shown.card.id)
                    {
                        older = Some((generation, cursor.clone()));
                        page(&host, &port, generation, &id, Some(&cursor))
                            .await
                            .map(|_| String::new())
                    } else {
                        Err(anyhow::anyhow!("Показанная группа изменилась"))
                    }
                }
                GroupCommand::Selected(_, GroupAction::Latest) => {
                    older = None;
                    Ok(String::new())
                }
                GroupCommand::Selected(shown, GroupAction::Archive) => {
                    if unsaved.contains_key(&shown.card.id) {
                        Err(anyhow::anyhow!("Черновик группы ещё не записан"))
                    } else {
                        archive(&host, &port, &shown).await
                    }
                }
                GroupCommand::Selected(shown, action) => apply(&host, &port, &shown, action).await,
                GroupCommand::Send(shown, intent) => {
                    prepare_send(&host, &port, &shown, intent).await
                }
            };
            port.group_report(
                generation,
                match result {
                    Ok(text) if text.is_empty() => None,
                    Ok(text) => Some(text),
                    Err(error) => Some(format!("{error:#}")),
                },
            );
            force = true;
        }
        if force || tokio::time::Instant::now() >= refresh {
            if let Ok(value) = host.client.command(json!({"op":"groups"})).await
                && let Ok(catalogue) = serde_json::from_value::<GroupsView>(value)
            {
                let selection = port.group_selection();
                let revision = selection
                    .as_ref()
                    .and_then(|(_, id, _)| catalogue.groups.iter().find(|card| &card.id == id))
                    .map(|card| card.revision);
                let live_files = selection.as_ref().and_then(|(_, id, _)| {
                    catalogue.groups.iter().find(|card| &card.id == id)
                }).is_some_and(|card| card.files_ready || !card.imports.is_empty() || !card.exports.is_empty());
                port.group_refresh(Some(catalogue), None);
                if let Some((generation, id, current)) = selection
                    && older.as_ref().is_none_or(|(shown, _)| *shown != generation)
                    && (force || live_files || current.as_ref().is_some_and(|page| page.rows.iter().any(|row| row.file.is_some()))
                        || revision != current.as_ref().map(|page| page.revision))
                {
                    let _read = page(&host, &port, generation, &id, None).await;
                }
            }
            let (targets, selection) = port.reading_catalogue();
            let value = host.client.command(json!({"op":"reading-overview","targets":targets,
                "expanded":selection.map(|selection| selection.target),"with_projection":true})).await.unwrap_or_default();
            let projection = value["projection"].as_u64();
            let summaries = serde_json::from_value(value["summaries"].clone()).unwrap_or_else(|_| vec![None; targets.len()]);
            port.reading_overview(targets, selection, summaries, projection);
            if let Some(request) = port.reading_projection_work()
                && let Ok(value) = host.client.command(json!({"op":"reading-open","target":request.selection.target,
                    "binding":request.binding,"point":request.through})).await
                && let Ok(page) = serde_json::from_value::<crate::peer_chat::desktop::GroupPage>(value)
            {
                port.reading_projection_finish(request, page);
            }
            refresh = tokio::time::Instant::now()
                + if unsaved.is_empty() {
                    Duration::from_millis(650)
                } else {
                    Duration::from_secs(2)
                };
        }
        if let Some((generation, job)) = port.search_work(std::time::Instant::now()) {
            let result = search_action(&host, &port, &job).await;
            port.search_finish(generation, &job, result);
        }
        if let Some((serial, selection, binding, action)) = port.reply_work() {
            port.reply_finish(serial, selection, reply_action(&host, &port, selection, binding, action).await);
        }
        if let Some((serial, action)) = port.forward_work() {
            port.forward_finish(serial, forward_action(&host, action).await);
        }
        if let Some((serial, job)) = port.conversation_files_work(std::time::Instant::now()) {
            let result = conversation_files_action(&host, &job, &mut files_instance).await;
            port.conversation_files_finish(serial, &job, result);
        }
        if let Some(job) = port.reaction_work() {
            reaction_turn(&host, &port, job).await;
        }
        tokio::time::sleep(if unsaved.is_empty() {
            Duration::from_millis(35)
        } else {
            Duration::from_millis(250)
        })
        .await;
    }
}

async fn conversation_files_action(host: &Host, job: &ConversationFilesJob, instance: &mut Option<[u8; 32]>)
    -> Result<ConversationFilesReply>
{
    use conversation_file_types::Work;
    let command = |request| json!({"op":"conversation-files", "request": request});
    let current = if let Some(current) = *instance {
        current
    } else {
        let current = serde_json::from_value(host.client.command(command(Work::Instance)).await?)?;
        *instance = Some(current);
        current
    };
    let reply = host.client.command(command(job.work(current))).await;
    let reply = match (reply, job) {
        (Err(error), ConversationFilesJob::Begin(request))
            if error.downcast_ref::<kilogram_runtime_ipc::account3::AccountCommandRefusal>().is_none() =>
        {
            host.client.command(command(Work::Status { request: request.clone(), instance: current })).await
                .or(Err(error))
        }
        (reply, _) => reply,
    }?;
    job.reply(reply)
}

async fn forward_action(host: &Host, action: ForwardAction) -> ForwardResult {
    let read = || async {
        let value = host.client.command(json!({"op":"forward-status"})).await?;
        Ok::<_, anyhow::Error>(serde_json::from_value(value)?)
    };
    let result = async {
        let command = match action {
            ForwardAction::Status => return read().await,
            ForwardAction::Prepare { revision, source, to } => {
                let destination = host.client.command(json!({"op":"forward-destination","target":to})).await?;
                let capture = crate::ordered_dialog::admin::random::<32>()?;
                json!({"op":"forward-prepare","revision":revision,"capture":hex(&capture),"source":source,
                    "destination":destination})
            }
            ForwardAction::Send { revision, capture } => json!({"op":"forward-send","revision":revision,"capture":capture}),
            ForwardAction::Cancel { revision, capture } => json!({"op":"forward-cancel","revision":revision,"capture":capture}),
            ForwardAction::Dismiss { revision, capture } => json!({"op":"forward-dismiss","revision":revision,"capture":capture}),
        };
        Ok(serde_json::from_value(host.client.command(command).await?)?)
    }.await;
    match result {
        Ok(status) => ForwardResult { status: Some(status), problem: None },
        Err(error) => ForwardResult {
            // After a transport or Owner error, only a new observation of the exact
            // account slot enables another gesture. Never replay a mutation here.
            status: read().await.ok(),
            problem: Some(error.to_string()),
        },
    }
}

async fn reaction_summary(host: &Host, key: &ReactionKey) -> Result<kilogram_state::indexed_dialog::reactions::Summary> {
    let value = host.client.command(json!({"op":"reaction-summary","target":key.selection.target,
        "binding":key.binding,"event":key.event,"version":key.version})).await?;
    Ok(serde_json::from_value(value)?)
}

async fn reaction_turn(host: &Host, port: &Port, job: ReactionWork) {
    match job {
        ReactionWork::Summary(key) => {
            match reaction_summary(host, &key).await {
                Ok(summary) => port.reaction_finish(key, Some(summary), None, None, false),
                Err(_) => port.reaction_finish(key, None, Some("Реакции недоступны".into()), None, false),
            }
        }
        ReactionWork::Choose(key, choice) => {
            if port.reading_catalogue().1 != Some(key.selection) {
                port.reaction_finish(key, None, None, None, true);
                return;
            }
            let capture = host.client.command(json!({"op":"reaction-capture","target":key.selection.target,
                "binding":key.binding,"event":key.event,"version":key.version,"choice":choice})).await
                .and_then(|capture| {
                    let command = serde_json::from_value(capture["command"].clone())?;
                    Ok((capture, command))
                });
            let (capture, command) = match capture {
                Ok(capture) => capture,
                Err(error) => {
                    port.reaction_finish(key, None, Some(error.to_string()), None, true);
                    return;
                }
            };
            if let Err(error) = host.client.command(json!({"op":"reaction-submit", "capture":capture})).await {
                reaction_readback(host, port, key, command, Some(error.to_string())).await;
            } else {
                let summary = reaction_summary(host, &key).await.ok();
                port.reaction_finish(key, summary, None, None, true);
            }
        }
        ReactionWork::Readback(key, command) => reaction_readback(host, port, key, command, None).await,
    }
}

async fn reaction_readback(
    host: &Host, port: &Port, key: ReactionKey,
    command: kilogram_state::indexed_dialog::reactions::SetDesired, refusal: Option<String>,
) {
    match host.client.command(json!({"op":"reaction-readback", "command":command})).await {
        Ok(value) if !value.is_null() => {
            let summary = reaction_summary(host, &key).await.ok();
            port.reaction_finish(key, summary, None, None, true);
        }
        Ok(_) => port.reaction_finish(key, None, refusal.or_else(|| Some("Реакция не сохранена".into())), None, true),
        Err(_) => port.reaction_finish(key, None, Some("Проверяем сохранение реакции".into()), Some(command), true),
    }
}

async fn reply_action(host: &Host, port: &Port, selection: ReadingSelection, binding: u64, action: ReplyAction) -> Result<(u64, ReplyResult)> {
    use kilogram_protocol::replies_v1::CapturedTarget;
    let target = selection.target;
    let request = match &action {
        ReplyAction::Capture { event, version } => json!({"op":"reply-capture","target":target,"event":event,"version":version}),
        ReplyAction::Draft { target: saved } => {
            let reference = saved.reference();
            json!({"op":"reply-capture","target":target,"event":artifact::hex(&reference.event),"version":reference.version})
        }
        ReplyAction::Preview { event } => json!({"op":"reply-preview","target":target,"binding":binding,"event":event}),
        ReplyAction::Open { token } => json!({"op":"reply-open","target":target,"binding":binding,"token":token}),
        ReplyAction::RefreshRoomFile { point } => {
            ensure!(matches!((target, point), (ReadingTarget::Room(_), ReadingPoint::Room(_))), "Переписка изменилась");
            json!({"op":"reading-open","target":target,"binding":binding,"point":point,"reply_projection":true})
        }
    };
    let value = host.client.command(request).await?;
    let projection = value["projection"].as_u64().context("Версия локальной истории")?;
    let card = |text: &str, file: bool, version| -> Result<ReplyCard> {
        ensure!(text.len() <= 4096, "Граница предпросмотра ответа");
        Ok(ReplyCard { text: Zeroizing::new(text.to_owned()), file, version })
    };
    let result = match action {
        ReplyAction::Capture { event, version } => {
            let captured: CapturedTarget = serde_json::from_value(value["target"].clone())?;
            ensure!(captured.reference().version == version && artifact::hex(&captured.reference().event) == event, "Исходное сообщение изменилось");
            ReplyResult::Captured(captured, card(value["text"].as_str().context("Текст предпросмотра")?, value["file"] == true, version)?)
        }
        ReplyAction::Draft { target } => {
            ensure!(serde_json::from_value::<CapturedTarget>(value["target"].clone())? == target,
                "Состав или привязка изменились. Выберите сообщение для ответа заново.");
            ReplyResult::Draft(target, card(value["text"].as_str().context("Текст предпросмотра")?,
                value["file"] == true, target.reference().version)?)
        }
        ReplyAction::Preview { .. } if value["state"] == "unavailable" => ReplyResult::Preview(None),
        ReplyAction::Preview { .. } => {
            ensure!(value["state"] == "available", "Статус предпросмотра");
            let token = value["token"].as_str().context("Переход к сообщению")?;
            kilogram_runtime_ipc::ordered2::id(token)?;
            let version = serde_json::from_value(value["version"].clone())?;
            ReplyResult::Preview(Some((card(value["text"].as_str().context("Текст предпросмотра")?, value["file"] == true, version)?, token.to_owned())))
        }
        ReplyAction::Open { .. } | ReplyAction::RefreshRoomFile { .. } => {
            let point: ReadingPoint = if let ReplyAction::RefreshRoomFile { point } = action {
                point
            } else {
                serde_json::from_value(value["reply_point"].clone())?
            };
            ReplyResult::Open(point, reply_target_row(host, port, target, point, &action, &value).await?)
        }
    };
    Ok((projection, result))
}

async fn reply_target_row(
    host: &Host,
    port: &Port,
    target: ReadingTarget,
    point: ReadingPoint,
    action: &ReplyAction,
    value: &Value,
) -> Result<ReplyTargetRow> {
    let event = artifact::hex(&point.event());
    match (search_reading_page(host, port, target, value).await?, point) {
        (ReadingPage::Direct { rows, .. }, ReadingPoint::Direct(_)) => {
            let row = rows.into_iter().find(|row| row.event_id == event && row.reading_point == Some(point))
                .context("Исходное сообщение недоступно")?;
            ensure!(row.version.as_ref().is_none_or(|version| !version.retracted && !version.conflict),
                "Исходное сообщение недоступно");
            Ok(ReplyTargetRow::Direct(Box::new(row)))
        }
        (ReadingPage::Room(page), ReadingPoint::Room(_)) => {
            let row = page.rows.into_iter().find(|row| row.id == event && row.reading_point == Some(point) && !row.waiting)
                .context("Исходное сообщение недоступно")?;
            ensure!(row.version.as_ref().is_none_or(|version| !version.retracted && !version.conflict)
                && (!matches!(action, ReplyAction::RefreshRoomFile { .. }) || row.file.is_some()),
                "Исходное сообщение недоступно");
            Ok(ReplyTargetRow::Room(Box::new(row)))
        }
        _ => anyhow::bail!("Переписка изменилась"),
    }
}

async fn search_action(host: &Host, port: &Port, job: &SearchJob) -> Result<SearchReply> {
    match job {
        SearchJob::Begin { target, query } => {
            let value = host.client.command(json!({"op":"search-begin","target":target.target,"query":query})).await?;
            Ok(SearchReply::Page(serde_json::from_value(value)?))
        }
        SearchJob::Step { token, step, next_page } => {
            let request = json!({"op":"search-step","token":token,"step":step,"next_page":next_page});
            #[cfg(debug_assertions)]
            let request = if host.ui.qualification {
                let mut request = request;
                request["measure"] = json!(true);
                request
            } else {
                request
            };
            let value = host.client.command(request).await?;
            Ok(SearchReply::Page(serde_json::from_value(value)?))
        }
        SearchJob::Status(token) => {
            host.client.command(json!({"op":"search-status","token":token})).await?;
            Ok(SearchReply::Status)
        }
        SearchJob::Open { target, token, page, event, binding } => {
            let value = host.client.command(json!({"op":"search-open","token":token,"page":page,"event":event,"binding":binding})).await?;
            let point = serde_json::from_value(value["search_point"].clone())?;
            let page = search_reading_page(host, port, target.target, &value).await?;
            Ok(SearchReply::View(point, page, *binding))
        }
        SearchJob::Refresh { target, point, binding } => {
            let value = host.client.command(json!({"op":"reading-open","target":target.target,"binding":binding,"point":point})).await?;
            let page = search_reading_page(host, port, target.target, &value).await?;
            Ok(SearchReply::View(*point, page, *binding))
        }
        SearchJob::Cancel(token) => {
            host.client.command(json!({"op":"search-cancel","token":token})).await?;
            Ok(SearchReply::Cancelled)
        }
    }
}

async fn search_reading_page(host: &Host, port: &Port, target: ReadingTarget, value: &Value) -> Result<ReadingPage> {
    match target {
        ReadingTarget::Direct(target) => direct_reading_page(host, port, target, value).await,
        ReadingTarget::Room(room) => {
            ensure!(value["id"] == artifact::hex(&room), "Переписка изменилась");
            Ok(ReadingPage::Room(serde_json::from_value(value.clone())?))
        }
    }
}

async fn reading_action(host: &Host, port: &Port, selection: ReadingSelection, work: ReadingWork)
    -> Result<(Option<ReadingSummary>, Option<ReadingPage>, Option<ReadingPoint>)>
{
    if let ReadingWork::Mark(mark) = work {
        let value = host.client.command(json!({"op":"reading-mark","operation":artifact::id()?,"mark":mark})).await?;
        return Ok((serde_json::from_value(value)?, None, None));
    }
    let (page, point) = match work {
        ReadingWork::Open { binding, point } => {
            let value = host.client.command(json!({"op":"reading-open","target":selection.target,"binding":binding,"point":point})).await?;
            let page = match selection.target {
                ReadingTarget::Direct(target) => direct_reading_page(host, port, target, &value).await?,
                ReadingTarget::Room(_) => ReadingPage::Room(serde_json::from_value(value)?),
            };
            (page, Some(point))
        }
        ReadingWork::Next(ReadingPage::Direct { cursor, finished, rows, .. }) => {
            let ReadingTarget::Direct(target) = selection.target else { anyhow::bail!("Переписка изменилась") };
            let reference = json!({"relationship":artifact::hex(&target.relationship),"context":artifact::hex(&target.context)});
            let value = host.client.command(if finished {
                json!({"op":"history-follow","target":reference,"completed":cursor,"projected":true})
            } else {
                json!({"op":"history","target":reference,"cursor":cursor,"limit":4,"projected":true})
            }).await?;
            let page = if finished && value.is_null() {
                ReadingPage::Direct { rows, cursor, finished, at_end: true }
            } else {
                direct_reading_page(host, port, target, &value).await?
            };
            (page, None)
        }
        ReadingWork::Next(ReadingPage::Room(previous)) => {
            let ReadingTarget::Room(id) = selection.target else { anyhow::bail!("Переписка изменилась") };
            ensure!(previous.id == artifact::hex(&id), "Переписка изменилась");
            let after = previous.newer.context("Конец истории")?;
            let value = host.client.command(json!({"op":"group-history-after","group":previous.id,"after":after})).await?;
            (ReadingPage::Room(serde_json::from_value(value)?), None)
        }
        ReadingWork::Mark(_) => unreachable!("handled above"),
    };
    Ok((None, Some(page), point))
}

async fn direct_reading_page(host: &Host, port: &Port, target: kilogram_state::indexed_dialog::contacts::ContextRef,
    value: &Value) -> Result<ReadingPage>
{
    let target = json!({"relationship":artifact::hex(&target.relationship),"context":artifact::hex(&target.context)});
    ensure!(value["target"] == target, "Переписка изменилась");
    let status = host.client.command(json!({"op":"context-status","target":target})).await?;
    port.reading_direct_page(value, status["role"].as_u64().context("Роль переписки")?)
}

async fn page(
    host: &Host,
    port: &Port,
    generation: u64,
    id: &str,
    before: Option<&str>,
) -> Result<()> {
    let value = host
        .client
        .command(json!({"op":"group-history","group":id,"before":before}))
        .await?;
    port.group_refresh(None, Some((generation, serde_json::from_value(value)?)));
    Ok(())
}

fn draft(host: &Host, group: &str) -> Result<Option<GroupDraft>> {
    let snapshot = host
        .composer()?
        .snapshot()
        .filter(|snapshot| snapshot.available)
        .context("Групповые черновики недоступны")?;
    Ok(snapshot.groups.into_iter().find(|slot| slot.group == group))
}

async fn save(host: &Host, group: &str, edit: GroupEdit) -> Result<()> {
    let composer = host.composer()?;
    let group = group.to_owned();
    tokio::task::spawn_blocking(move || composer.save_group_value(group, edit.stamp, edit.text, edit.reply)).await?
}

async fn prepare_send(
    host: &Host,
    port: &Port,
    shown: &PresentedGroup,
    intent: GroupIntent,
) -> Result<String> {
    ensure!(port.group_authorized(shown), "Показанная группа изменилась");
    let id = &shown.card.id;
    let composer = host.composer()?;
    let (group, original) = (id.clone(), intent.clone());
    tokio::task::spawn_blocking(move || composer.prepare_group(group, original)).await??;
    ensure!(
        port.group_authorized(shown),
        "Выбор изменился; исходный текст сохранён для проверки"
    );
    submit(host, id, intent, SendMode::Submit).await
}

async fn apply(
    host: &Host,
    port: &Port,
    shown: &PresentedGroup,
    action: GroupAction,
) -> Result<String> {
    ensure!(port.group_authorized(shown), "Показанная группа изменилась");
    let card = &shown.card;
    let mut raw = json!({"group":card.id,"head":card.head});
    let (op, success) = match action {
        GroupAction::Invite(choice) => {
            raw["target"] =
                json!({"relationship":choice.relationship_key(),"context":choice.key()});
            ("group-invite", "Приглашение поставлено в очередь")
        }
        GroupAction::Join { accept } => {
            raw["invitation"] = json!(
                card.invitation
                    .as_ref()
                    .context("Приглашение изменилось")?
                    .id
            );
            raw["accept"] = json!(accept);
            (
                "group-join",
                if accept {
                    "Подтверждение вступления поставлено в очередь"
                } else {
                    "Приглашение отклонено"
                },
            )
        }
        GroupAction::AcceptScopedCandidate(candidate) => {
            ensure!(card.scoped && card.is_creator && card.scoped_candidate.as_ref() == Some(&candidate),
                "Ответ на приглашение изменился");
            raw["candidate"] = json!(candidate);
            ("scoped-room-accept", "Состав комнаты обновлён")
        }
        GroupAction::ProposeScopedBinding { member, target } => {
            ensure!(card.scoped && card.members.iter().any(|entry| entry.id == member && !entry.local),
                "Участник комнаты изменился");
            raw["member"] = json!(member);
            raw["target"] = json!({"relationship":target.relationship_key(),"context":target.key()});
            ("scoped-room-bind", "Запрос подтверждения отправлен")
        }
        GroupAction::ConfirmScopedBinding(request) => {
            ensure!(card.scoped_binding.as_ref().is_some_and(|pending| pending.request == request), "Предложение связи изменилось");
            raw["request"] = json!(request);
            ("scoped-room-confirm-bind", "Связь с участником подтверждена")
        }
        GroupAction::Leave => ("group-leave", "Выход сохранён"),
        GroupAction::Remove(member) => {
            ensure!(
                card.members
                    .iter()
                    .any(|entry| entry.id == member && !entry.local),
                "Состав группы изменился"
            );
            raw["member"] = json!(member);
            ("group-remove", "Участник удалён")
        }
        GroupAction::Attachment => {
            raw["op"] = json!("group-attachment");
            let outcome = host.client.command(raw).await?;
            ensure!(
                outcome["status"] == "GroupAttachmentsUnsupported",
                "Неизвестный ответ о вложении группы"
            );
            return Ok("Вложения в группах пока недоступны".into());
        }
        GroupAction::File(action) => return file_action(host, port, raw, action).await,
        GroupAction::Send(_) => anyhow::bail!("Исходный черновик не был закреплён"),
        GroupAction::Archive => anyhow::bail!("Архив не выбран"),
        GroupAction::CheckSend | GroupAction::ResumeSend | GroupAction::KeepDraft => {
            let original = draft(host, &card.id)?
                .and_then(|slot| slot.pending.clone())
                .context("Исходная отправка уже завершилась")?;
            let mode = match action {
                GroupAction::ResumeSend => {
                    ensure!(
                        original.channel_audience.map_or(
                            card.channel_audience.is_none() && original.head == card.head,
                            |audience| Some(audience) == card.channel_audience,
                        ),
                        "Состав изменился. Проверьте прежнюю отправку и подтвердите новое сообщение"
                    );
                    SendMode::Submit
                }
                GroupAction::KeepDraft => SendMode::Keep,
                _ => SendMode::Check,
            };
            return submit(host, &card.id, original, mode).await;
        }
        GroupAction::Older(_) | GroupAction::Latest => {
            anyhow::bail!("Групповая страница изменилась")
        }
    };
    raw["op"] = json!(op);
    host.client.command(raw).await?;
    Ok(success.into())
}

async fn file_action(host: &Host, port: &Port, mut raw: Value, action: GroupFileAction) -> Result<String> {
    let (op, notice) = match action {
        GroupFileAction::Import(path) => {
            raw["path"] = json!(path);
            ("group-file-import", "Подготавливаю файл…")
        }
        GroupFileAction::Forward { object, revision, target, head } => {
            raw["object"] = json!(object);
            raw["revision"] = json!(revision);
            raw["target"] = json!(target);
            raw["target_head"] = json!(head);
            ("group-file-forward", "Подготавливаю новую копию для выбранной группы…")
        }
        GroupFileAction::ForwardPersonal { object, revision, target, consent } => {
            port.check_personal_forward(&target, &consent)?;
            raw["object"] = json!(object);
            raw["revision"] = json!(revision);
            raw["target"] = json!({"relationship":target.relationship_key(),"context":target.key()});
            raw["consent"] = json!(consent);
            ("channel-file-forward-personal", "Подготавливаю новую копию для выбранного личного чата…")
        }
        GroupFileAction::Send { object, revision, request, origin } => {
            raw["object"] = json!(object);
            raw["revision"] = json!(revision);
            raw["request"] = json!(artifact::hex(&request));
            raw["head"] = json!(origin);
            raw["op"] = json!("group-file-send");
            let submitted = host.client.command(raw.clone()).await;
            raw["op"] = json!("group-file-status");
            raw["expected"] = submitted.as_ref().map_or(Value::Null, |row| row["event"].clone());
            let status = host.client.command(raw).await.context("Исходная отправка файла не подтверждена")?;
            if status["event"].is_string() {
                return Ok("Исходный файл поставлен в очередь".into());
            }
            submitted?;
            anyhow::bail!("Результат отправки файла ещё не подтверждён");
        }
        GroupFileAction::Reconcile { object, revision, request, origin, cancel } => {
            raw["object"] = json!(object);
            raw["revision"] = json!(revision);
            raw["request"] = json!(artifact::hex(&request));
            raw["head"] = json!(origin);
            if cancel {
                ("group-file-cancel-intent", "Исходное намерение отменено, локальная копия сохранена")
            } else {
                raw["op"] = json!("group-file-status");
                let status = host.client.command(raw).await?;
                return Ok(if status["event"].is_string() {
                    "Исходный файл поставлен в очередь".into()
                } else {
                    "Отправка пока не зафиксирована".into()
                });
            }
        }
        GroupFileAction::Download { event, revision, paused } => {
            raw["event"] = json!(event);
            raw["revision"] = json!(revision);
            raw["paused"] = json!(paused);
            ("group-file-download", if paused { "Скачивание приостановлено" } else { "Скачивание запрошено" })
        }
        GroupFileAction::Retire { object, revision } => {
            raw["object"] = json!(object);
            raw["revision"] = json!(revision);
            ("group-file-retire", "Удаляю локальную копию…")
        }
        GroupFileAction::Export { event, object, revision, id, path, conflict } => {
            raw["event"] = json!(event);
            raw["object"] = json!(object);
            raw["revision"] = json!(revision);
            raw["id"] = json!(id);
            raw["path"] = json!(path);
            raw["conflict"] = json!(conflict);
            ("group-file-export", "Сохраняю файл…")
        }
        GroupFileAction::ExportAcknowledge { id, manual } => {
            raw["id"] = json!(id);
            raw["manual"] = json!(manual);
            ("group-file-export-ack", "")
        }
        GroupFileAction::ExportCheck { id, discard } => {
            raw["id"] = json!(id);
            raw["discard"] = json!(discard);
            ("group-file-export-check", "Проверяю файл…")
        }
        GroupFileAction::ExportCancel { id } => {
            raw["id"] = json!(id);
            ("group-file-export-cancel", "Отменяю сохранение…")
        }
    };
    raw["op"] = json!(op);
    host.client.command(raw).await?;
    Ok(notice.into())
}

async fn archive(host: &Host, port: &Port, shown: &PresentedGroup) -> Result<String> {
    let card = &shown.card;
    ensure!(
        port.group_authorized(shown) && card.can_archive,
        "Показанный архив изменился"
    );
    let composer = host.composer()?;
    let edits = composer.snapshot().filter(|snapshot|snapshot.available).context("Редакции недоступны")?;
    ensure!(edits.revisions.iter().all(|edit| !matches!(&edit.address,
        kilogram_first_dialog::composer::EditAddress::Group { id, .. } if id == &card.id)),
        "Проверьте исходные редакции и закройте редактор перед удалением архива");
    let slot = draft(host, &card.id)?;
    ensure!(
        slot.as_ref().is_none_or(|slot| slot.pending.is_none()),
        "Сначала проверьте исходную отправку"
    );
    let state = host
        .client
        .command(json!({"op":"group-archive-start","group":card.id,
        "head":card.head,"revision":card.revision}))
        .await?;
    if state["done"] == true {
        return Ok("Архив уже удалён".into());
    }
    let id = card.id.clone();
    tokio::task::spawn_blocking(move || composer.retire_group(id, slot.map(|slot| slot.stamp)))
        .await??;
    while !host.ui.stop.load(Ordering::Acquire) {
        if host
            .client
            .command(json!({"op":"group-archive-step","group":card.id,"head":card.head}))
            .await?["done"]
            == true
        {
            return Ok("Архив удалён".into());
        }
        tokio::time::sleep(Duration::from_millis(12)).await;
    }
    Ok("Удаление архива можно продолжить после открытия профиля".into())
}

enum SendMode {
    Submit,
    Check,
    Keep,
}

async fn submit(host: &Host, group: &str, intent: GroupIntent, mode: SendMode) -> Result<String> {
    let (mut command, submit_op, request_op) = if let Some(captured) = intent.reply {
        use kilogram_protocol::groups_v1 as group_wire;
        let stamp = group_wire::digest(b"kg:reply-draft-stamp/v1", &group_wire::encode(&intent.stamp, 128)?);
        (json!({"group":group,"head":intent.head,"stamp":artifact::hex(&stamp),"request":artifact::hex(&intent.request),
            "captured":captured,"text":intent.text,"send":false}), "room-reply", "room-reply")
    } else if let Some(audience) = intent.channel_audience {
        use kilogram_protocol::groups_v1 as group_wire;
        let stamp = group_wire::digest(b"channels/1/draft-stamp", &group_wire::encode(&intent.stamp, 128)?);
        (json!({"group":group,"audience":audience,"stamp":artifact::hex(&stamp),
            "request":artifact::hex(&intent.request),"text":intent.text}), "channel-publish", "channel-request")
    } else {
        (json!({"group":group,"head":intent.head,"request":artifact::hex(&intent.request),
            "text":intent.text}), "group-send", "group-request")
    };
    let submitted = if matches!(mode, SendMode::Submit) {
        command["op"] = json!(submit_op);
        if intent.reply.is_some() { command["send"] = json!(true); }
        Some(host.client.command(command.clone()).await)
    } else {
        None
    };
    command["op"] = json!(request_op);
    if intent.reply.is_some() { command["send"] = json!(false); }
    if intent.channel_audience.is_some() && matches!(mode, SendMode::Keep) {
        command["cancel"] = json!(true);
    }
    let outcome = host
        .client
        .command(command)
        .await
        .context("Исходная отправка не подтверждена")?;
    let event = outcome["event"]
        .as_str()
        .map(|id| artifact::unhex(id, 32))
        .transpose()?
        .map(|bytes| <[u8; 32]>::try_from(bytes.as_slice()))
        .transpose()?;
    if let Some(Ok(stored)) = &submitted {
        ensure!(
            stored["event"] == outcome["event"] && event.is_some(),
            "Групповая квитанция расходится"
        );
    }
    if event.is_none() && !matches!(mode, SendMode::Keep) {
        if let Some(Err(error)) = submitted {
            return Err(error.context("Отправка отсутствует. Черновик сохранён"));
        }
        return Ok("Отправка отсутствует. Черновик сохранён".into());
    }
    if group_presenter_barrier("group-before-receipt", &host.ui.stop).await? {
        return Ok("Исходная отправка сохранена для проверки после открытия профиля".into());
    }
    let composer = host.composer()?;
    let group = group.to_owned();
    tokio::task::spawn_blocking(move || composer.finish_group(group, intent, event)).await??;
    Ok(if event.is_some() {
        "Сообщение сохранено в очереди"
    } else {
        "Черновик сохранён для новой отправки"
    }
    .into())
}
