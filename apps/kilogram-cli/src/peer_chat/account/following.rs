//! Read-only per-context display positions on the single retained IPC owner.
//! No current permission or connection is required to read verified history.
use super::*;
use kilogram_runtime_ipc::ordered2::HistoryCursor2;

#[derive(Default)]
struct Position {
    cursor: Option<String>,
    failed: bool,
    role: Option<u64>,
    pending: Option<(String, Vec<Value>)>,
}
pub(super) fn run(host: Arc<Host>) -> Result<()> {
    let mut positions = BTreeMap::<String, Position>::new();
    let mut next_status = std::time::Instant::now();
    while !host.ui.stop.load(Ordering::Acquire) {
        if std::time::Instant::now() >= next_status {
            let refresh = (|| -> Result<()> {
                let mut value = host.catalogue()?;
                super::composers::register(&host, &value)?;
                let mut samples = BTreeMap::new();
                for (id, pair) in host.snapshot()? {
                    let mut statuses = Vec::new();
                    for slot in 0..2 {
                        let target = host.target(&id, slot, &pair)?;
                        statuses.push(
                            host.client
                                .blocking(json!({"op":"context-status","target":target}))?,
                        );
                        samples.insert(pair.contexts[slot].clone(), std::time::Instant::now());
                    }
                    if let Some(entry) = value["pairs"]
                        .as_array_mut()
                        .and_then(|v| v.iter_mut().find(|r| r["relationship"] == id))
                    {
                        entry["status"] = json!(statuses);
                    }
                }
                value["observed_at"] = json!(consent::now()?);
                value["control_network_ready"] = json!(
                    host.endpoint
                        .lock()
                        .map_err(|_| anyhow::anyhow!("Endpoint"))?
                        .is_some()
                );
                if let Some(port) = &host.ui.desktop {
                    port.observed_catalogue(&host.ui, &value, samples);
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
        positions.retain(|context, _| pairs.iter().any(|(_, p)| p.contexts.contains(context)));
        for (id, pair) in pairs {
            let (contexts, home) = (pair.contexts.clone(), pair.home.clone());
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
                    messenger.refresh();
                    if let Some(port) = &host.ui.desktop {
                        port.pending(&host.ui, &id, messenger.projection());
                    }
                }
            }
            for context in contexts {
                let path = home.join(format!("peer-history-{context}.cursor"));
                let position=positions.entry(context.clone()).or_insert_with(|| {
                    if path.exists(){match model::read(&path,367).and_then(|b|Ok(HistoryCursor2::from_checkpoint(std::str::from_utf8(&b)?)?)){
                        Ok(cursor)=>Position{cursor:Some(cursor.checkpoint()),..Position::default()},
                        Err(_)=>{host.ui.emit("history_gap","Позиция показа повреждена. История сохранена; /history — проверить её.",json!({"relationship":id,"context":context}));Position{failed:true,..Position::default()}}
                    }}else{Position::default()}
                });
                if position.failed || host.ui.stop.load(Ordering::Acquire) {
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
                            position.role.context("History role")?,
                        )? {
                            return Ok(());
                        }
                        atomic(&path, cursor.as_bytes())?;
                        position.cursor = Some(cursor.clone());
                        position.pending = None;
                        port.observer_checkpointed(&context);
                    }
                    if position.role.is_none() {
                        let s = host
                            .client
                            .blocking(json!({"op":"context-status","target":target}))?;
                        if s["installed"] != true {
                            return Ok(());
                        }
                        position.role = s["role"].as_u64();
                        ensure!(position.role.is_some(), "History role");
                    }
                    if let Some(cursor) = &position.cursor {
                        let completed = HistoryCursor2::from_checkpoint(cursor)?;
                        if completed.completed() {
                            let next = host.client.blocking(
                                json!({"op":"history-position","target":target,"completed":cursor}),
                            )?;
                            if next["next"] == next["frontiers"] {
                                return Ok(());
                            }
                            position.cursor = Some(
                                next["cursor"]
                                    .as_str()
                                    .context("History position cursor")?
                                    .into(),
                            );
                        }
                    }
                    // A fixed page per context per turn; C cannot consume all
                    // display work ahead of B's newly arrived messages.
                    let page = host.client.blocking(
                        json!({"op":"history","target":target,"cursor":position.cursor,"limit":8,"projected":host.ui.desktop.is_some()}),
                    )?;
                    let cursor = page["cursor"].as_str().context("History checkpoint")?;
                    let _checked = HistoryCursor2::from_checkpoint(cursor)?;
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
                            position.role.context("History role")?,
                        )? {
                            position.pending = Some((cursor.into(), rows));
                            return Ok(());
                        }
                    } else {
                        for row in page["items"].as_array().context("History page")? {
                            if host.ui.stop.load(Ordering::Acquire) {
                                return Ok(());
                            }
                            if row["role"].as_u64() != position.role && row["kind"] != "revision" {
                                let mut projection = row.clone();
                                projection["relationship"] = json!(id);
                                projection["label"] = json!(pair.label);
                                projection["context"] = json!(context);
                                ensure!(host.ui.emitted("message", &format!("{}: {}", pair.label, display::history_text(row)), projection), "History output unconfirmed");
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
                        position.failed = true;
                        host.ui.emit("history_gap","История сохранена, но позиция не прошла проверку. /history — прочитать отдельно.",json!({"relationship":id,"context":context}));
                    }
                }
            }
        }
        for _ in 0..10 {
            if host.ui.stop.load(Ordering::Acquire) {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }
    // Drain only GUI-applied batches, using their already verified exact cursor.
    // Enqueued/unapplied batches deliberately replay after a future reopen.
    if let Some(port) = &host.ui.desktop {
        for (_, pair) in host.snapshot()? {
            for context in &pair.contexts {
                if let Some(position) = positions.get(context)
                    && let Some((cursor, rows)) = &position.pending
                    && port.observer_applied(context, rows, cursor)
                {
                    atomic(
                        &pair.home.join(format!("peer-history-{context}.cursor")),
                        cursor.as_bytes(),
                    )?;
                    port.observer_checkpointed(context);
                }
            }
        }
    }
    Ok(())
}
