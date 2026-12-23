//! Read-only per-context display positions on the single retained IPC owner.
//! No current permission or connection is required to read verified history.
use super::*;
use kilogram_runtime_ipc::ordered2::HistoryCursor2;

#[derive(Clone, Copy)]
struct ObserverHistory {
    segment: u64,
    view: [u8; 32],
    role: u64,
}

impl ObserverHistory {
    fn from_status(status: &Value) -> Result<Self> {
        Ok(Self {
            segment: status["history_segment"].as_u64().context("History segment")?,
            view: kilogram_runtime_ipc::ordered2::id(status["history_view"].as_str().context("History view")?)?,
            role: status["role"].as_u64().context("History role")?,
        })
    }

    fn checkpoint_path(self, home: &std::path::Path, context: &str) -> PathBuf {
        if self.segment == 0 {
            home.join(format!("peer-history-{context}.cursor"))
        } else {
            home.join(format!("peer-history-{context}-recovery-{}.cursor", self.segment))
        }
    }
}

#[derive(Default)]
struct Position {
    segment: u64,
    cursor: Option<String>,
    failed: bool,
    pending: Option<(String, Vec<Value>)>,
    path: Option<PathBuf>,
    idle_probe_after: Option<std::time::Instant>,
}
pub(super) fn run(host: Arc<Host>) -> Result<()> {
    // The account runs this reader on its blocking worker. Reuse its runtime
    // for IPC instead of creating a thread and runtime for each history poll.
    let runtime = tokio::runtime::Handle::current();
    let command = |request| runtime.block_on(host.client.command(request));
    let mut positions = BTreeMap::<String, Position>::new();
    let mut observer_histories = BTreeMap::new();
    let mut scoped = Vec::new();
    let mut next_status = std::time::Instant::now();
    while !host.ui.stop.load(Ordering::Acquire) {
        if std::time::Instant::now() >= next_status {
            let refresh = (|| -> Result<()> {
                let mut value = host.catalogue_for_display()?;
                scoped = super::display::scoped_contacts(&value)?;
                super::composers::register(&host, &value)?;
                let pairs = host.snapshot()?;
                let targets = pairs.iter().map(|(id, pair)| (id, &pair.contexts))
                    .chain(scoped.iter().map(|contact| (&contact.relationship, &contact.contexts)))
                    .flat_map(|(id, contexts)| contexts.iter().map(|context| ContextRef3 {
                        relationship: id.clone(), context: context.clone(),
                    })).collect::<Vec<_>>();
                let sampled_at = std::time::Instant::now();
                let mut statuses = BTreeMap::new();
                for targets in targets.chunks(4) {
                    let reply = command(json!({"op":"context-statuses","targets":targets}))?;
                    let rows = reply.as_array().context("Context status batch")?;
                    ensure!(rows.len() == targets.len(), "Context status batch length");
                    for (target, row) in targets.iter().zip(rows) {
                        ensure!(row["installed"] == false || row["context"] == target.context,
                            "Context status batch target");
                        statuses.insert(target.context.clone(), row.clone());
                    }
                }
                let samples = statuses.keys().map(|key| (key.clone(), sampled_at)).collect();
                observer_histories = statuses.iter()
                    .filter(|(_, row)| row["history_ready"] == true)
                    .map(|(key, row)| Ok((key.clone(), ObserverHistory::from_status(row)?)))
                    .collect::<Result<_>>()?;
                let mut upgrades = Vec::new();
                let scoped_available = host.scoped_enabled.load(Ordering::Acquire);
                for (id, pair) in pairs {
                    if scoped_available && let Ok(Some(upgrade)) = super::scoped_upgrade::project(&host, &id, &pair) {
                        upgrades.push(upgrade);
                    }
                    if let Some(entry) = value["pairs"]
                        .as_array_mut()
                        .and_then(|v| v.iter_mut().find(|r| r["relationship"] == id))
                    {
                        entry["status"] = json!(pair.contexts.each_ref().map(|c| &statuses[c]));
                    }
                }
                for contact in &scoped {
                    if let Some(entry) = value["scoped_pairs"].as_array_mut()
                        .and_then(|rows| rows.iter_mut().find(|row| row["relationship"] == contact.relationship))
                    {
                        entry["status"] = json!(contact.contexts.each_ref().map(|c| &statuses[c]));
                    }
                }
                value["observed_at"] = json!(consent::now()?);
                value["scoped_available"] = json!(scoped_available);
                value["scoped_upgrades"] = json!(upgrades);
                value["control_network_ready"] = json!(
                    host.endpoint
                        .lock()
                        .map_err(|_| anyhow::anyhow!("Endpoint"))?
                        .is_some()
                );
                if let Some(port) = &host.ui.desktop {
                    port.observed_catalogue(&host.ui, &value, samples);
                    if let Ok(advance) = super::scoped_advance::project(&host) {
                        port.scoped_advance(advance.map(|record| super::super::desktop::ScopedAdvanceView {
                            relationship: record.target.relationship, context: record.target.context,
                            confirmation: record.confirmation, former: record.former, successor: record.successor,
                            status: record.status, can_start: record.can_start, link: record.link,
                            renew_permission: record.renew_permission,
                        }));
                    }
                }
                *host
                    .ui
                    .account_status
                    .lock()
                    .map_err(|_| anyhow::anyhow!("Status presentation"))? = Some(value);
                Ok(())
            })();
            // A stale snapshot is explicitly time-stamped; never manufacture
            // a fresh/healthy observation after a failed authenticated read.
            if refresh.is_err() && host.ui.stop.load(Ordering::Acquire) {
                break;
            }
            next_status = std::time::Instant::now() + Duration::from_secs(1);
        }
        let pairs = host.snapshot()?;
        let mut streams = Vec::new();
        let mut legacy_pending = std::collections::BTreeSet::new();
        for (id, pair) in &pairs {
            if let Ok(mut messenger) = pair.messenger.try_lock() {
                if messenger.is_none()
                    && let Ok(l) = pair.local.try_lock()
                    && let Some(setup) = l.setup.as_ref().filter(|s| s.record.peer.is_some())
                {
                    *messenger = Some(AccountMessenger::new(
                        setup,
                        &id,
                        &host.doc,
                        host.client.clone(),
                        host.composer()?,
                    )?);
                }
                if let Some(messenger) = messenger.as_mut() {
                    messenger.refresh_for_display();
                    if let Some(port) = &host.ui.desktop {
                        let projection = messenger.projection();
                        if projection.item.is_some() {
                            legacy_pending.insert(id.as_str());
                        }
                        port.pending(&host.ui, id, projection);
                    }
                }
            }
            streams.push((id.clone(), pair.contexts.clone(), pair.home.clone(), pair.label.clone()));
        }
        for contact in &scoped {
            let id = &contact.relationship;
            let slot = host.scoped_messenger_slot(id)?;
            if let Ok(mut state) = slot.try_lock()
                && let Ok(messenger) = host.scoped_messenger_for(&mut state, contact)
            {
                messenger.refresh_for_display();
                if let Some(port) = &host.ui.desktop && !legacy_pending.contains(id.as_str()) {
                    port.pending(&host.ui, id, messenger.projection());
                }
            }
            let label = pairs.iter().find(|(rel,_)| rel == id).map_or_else(
                || format!("Контакт {}", &contact.peer_authority[..8]),
                |(_, pair)| pair.label.clone(),
            );
            streams.push((id.clone(), contact.contexts.clone(), host.doc.home.clone(), label));
        }
        positions.retain(|context, _| streams.iter().any(|(_, contexts, _, _)| contexts.contains(context)));
        let foreground = host.ui.prompts.selection.capture()
            .map(|target| artifact::hex(&target.binding.context.context));
        if !scoped.is_empty() && let Some(active) = &foreground {
            streams.sort_by_key(|(_, contexts, _, _)| !contexts.contains(active));
            if let Some((_, contexts, _, _)) = streams.first_mut()
                && &contexts[1] == active
            {
                contexts.swap(0, 1);
            }
        }
        for (id, contexts, home, label) in streams {
            for context in contexts {
                let Some(&history) = observer_histories.get(&context) else { continue; };
                let path = history.checkpoint_path(&home, &context);
                let position = positions.entry(context.clone()).or_default();
                if history.segment < position.segment { continue; }
                if position.path.is_none() || history.segment > position.segment {
                    *position = Position { segment: history.segment, path: Some(path.clone()), ..Position::default() };
                    if path.exists() {
                        match model::read(&path, 367).and_then(|raw| {
                            Ok(HistoryCursor2::from_checkpoint(std::str::from_utf8(&raw)?)?)
                        }) {
                            Ok(cursor) => position.cursor = Some(cursor.checkpoint()),
                            Err(_) => {
                                position.failed = true;
                                host.ui.emit("history_gap", "Позиция показа повреждена. История сохранена; /history — проверить её.", json!({"relationship":id,"context":context}));
                            }
                        }
                    }
                }
                if position.failed || host.ui.stop.load(Ordering::Acquire) {
                    continue;
                }
                let background = !scoped.is_empty() && foreground.as_ref().is_some_and(|active| active != &context);
                if background && position.pending.is_none()
                    && position.idle_probe_after.is_some_and(|after| std::time::Instant::now() < after)
                {
                    continue;
                }
                let target = ContextRef3 {
                    relationship: id.clone(),
                    context: context.clone(),
                };
                let step = (|| -> Result<()> {
                    if let Some((cursor, rows)) = &position.pending {
                        let port = host
                            .ui
                            .desktop
                            .as_ref()
                            .context("Pending GUI history port")?;
                        if !port.observer_page(
                            &context,
                            rows,
                            cursor,
                            history.role,
                        )? {
                            return Ok(());
                        }
                        atomic(&path, cursor.as_bytes())?;
                        position.cursor = Some(cursor.clone());
                        position.pending = None;
                        port.observer_checkpointed(&context);
                    }
                    // A fixed page per context per turn; C cannot consume all
                    // display work ahead of B's newly arrived messages.
                    let completed = position.cursor.as_deref().map(HistoryCursor2::from_checkpoint)
                        .transpose()?.is_some_and(|cursor| cursor.completed());
                    let projected = host.ui.desktop.is_some();
                    let page = command(if completed {
                        json!({"op":"history-follow","target":target,"completed":position.cursor,"projected":projected})
                    } else {
                        json!({"op":"history","target":target,"cursor":position.cursor,"limit":8,"projected":projected})
                    })?;
                    if completed && page.is_null() {
                        position.idle_probe_after = Some(std::time::Instant::now() + Duration::from_millis(300));
                        return Ok(());
                    }
                    position.idle_probe_after = None;
                    let cursor = page["cursor"].as_str().context("History checkpoint")?;
                    let checked = HistoryCursor2::from_checkpoint(cursor)?;
                    if checked.view_id() != history.view {
                        next_status = std::time::Instant::now();
                        return Ok(());
                    }
                    ensure!(
                        page["target"] == serde_json::to_value(&target)?,
                        "History checkpoint target"
                    );
                    if let Some(port) = &host.ui.desktop {
                        let rows = page["items"].as_array().context("History page")?.clone();
                        if !port.observer_page(
                            &context,
                            &rows,
                            cursor,
                            history.role,
                        )? {
                            position.pending = Some((cursor.into(), rows));
                            return Ok(());
                        }
                    } else {
                        for row in page["items"].as_array().context("History page")? {
                            if host.ui.stop.load(Ordering::Acquire) {
                                return Ok(());
                            }
                            if row["role"].as_u64() != Some(history.role) && row["kind"] != "revision" {
                                let mut projection = row.clone();
                                projection["relationship"] = json!(id);
                                projection["label"] = json!(label);
                                projection["context"] = json!(context);
                                ensure!(host.ui.emitted("message", &format!("{}: {}", label, display::history_text(row)), projection), "History output unconfirmed");
                            }
                        }
                    }
                    atomic(&path, cursor.as_bytes())?;
                    position.cursor = Some(cursor.into());
                    Ok(())
                })();
                if let Err(error) = step {
                    // A failed IPC does not advance output or checkpoint. Bad
                    // authenticated cursors remain visibly blocked, not reset.
                    if format!("{error:#}").contains("InvalidCursor") {
                        let latest = command(json!({"op":"context-status","target":target}));
                        if latest.is_ok_and(|status| status["history_segment"].as_u64() == Some(history.segment)) {
                            position.failed = true;
                            host.ui.emit("history_gap","История сохранена, но позиция не прошла проверку. /history — прочитать отдельно.",json!({"relationship":id,"context":context}));
                        } else {
                            next_status = std::time::Instant::now();
                        }
                    }
                }
            }
        }
        // The displayed conversation can use a shorter read interval. The
        // per-context idle deadline still limits polls of caught-up background lanes.
        let pause_ticks = if !scoped.is_empty() && foreground.is_some() { 5 } else { 10 };
        for _ in 0..pause_ticks {
            if host.ui.stop.load(Ordering::Acquire) {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }
    // Drain only GUI-applied batches, using their already verified exact cursor.
    // Enqueued/unapplied batches deliberately replay after a future reopen.
    if let Some(port) = &host.ui.desktop {
        for (context, position) in &positions {
            if let Some((cursor, rows)) = &position.pending
                && let Some(path) = &position.path
                && port.observer_applied(context, rows, cursor)
            {
                atomic(path, cursor.as_bytes())?;
                port.observer_checkpointed(context);
            }
        }
    }
    Ok(())
}
