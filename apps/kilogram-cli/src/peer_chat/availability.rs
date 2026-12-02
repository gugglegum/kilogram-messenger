//! The actual control-endpoint boundary. Local account verification stays outside it.
use super::*;

fn builder(
    state: &NetworkState,
    policy: RoutePolicy,
    jsonl: bool,
) -> Result<iroh::endpoint::Builder> {
    builder_for(&state.key,&state.relay,policy,jsonl)
}
pub(super) fn builder_for(key: &str, relay: &str, policy: RoutePolicy, jsonl: bool) -> Result<iroh::endpoint::Builder> {
    let mut builder =
        kilogram_transport_iroh::endpoint_builder_with_relay(policy, Some(relay.parse()?))
            .secret_key(SecretKey::from_bytes(&kilogram_runtime_ipc::ordered2::id(
                key,
            )?))
            .alpns(vec![ALPN.to_vec()]);
    if let Some(raw) = std::env::var_os("KILOGRAM_TEST_PEER_NO_EXTERNAL_LOOKUP") {
        ensure!(jsonl && policy == RoutePolicy::Auto && raw == "1", "External-lookup fixture requires JSONL/Auto and exact1");
        builder = builder.clear_address_lookup();
    }
    // Explicit disposable-fixture input, never a saved route or a fallback.
    // An owned exclusive UDP socket lets a test cause a REAL Iroh bind error,
    // then release it without changing Windows/network policy or this process.
    if let Some(raw) = std::env::var_os("KILOGRAM_TEST_PEER_BIND_ADDRESS") {
        ensure!(
            jsonl && policy == RoutePolicy::Auto,
            "Test bind requires explicit JSONL/Auto disposable profile"
        );
        let address: std::net::SocketAddr = raw.to_str().context("Test bind encoding")?.parse()?;
        ensure!(
            address.ip().is_loopback() && address.port() != 0,
            "Test bind must be loopback/nonzero"
        );
        builder = builder.clear_ip_transports().bind_addr(address)?;
    }
    Ok(builder)
}

pub(super) fn retryable(error: &anyhow::Error) -> bool {
    matches!(error.downcast_ref::<iroh::endpoint::BindError>(),
        Some(iroh::endpoint::BindError::Sockets { source, .. }) if matches!(source.kind(),
            io::ErrorKind::AddrInUse | io::ErrorKind::AddrNotAvailable |
            io::ErrorKind::NetworkUnreachable | io::ErrorKind::NotConnected))
}
fn established(setup: &Setup) -> bool {
    setup.record.peer.is_some()
        && setup.record.consent.as_ref().is_some_and(|s| {
            s.final_artifact.is_some()
                && s.slots
                    .iter()
                    .all(|s| s.importing == consent::Outcome::Accepted)
        })
}
async fn history(
    setup: &mut Option<Setup>,
    ui: &Ui,
    slot: u8,
    cursor: Option<String>,
) -> Result<Value> {
    let mut owner = setup.take().context("Local Setup ownership missing")?;
    let cancel = ui.stop.clone();
    let (owner, result) = tokio::task::spawn_blocking(move || {
        let result = std::env::current_exe()
            .map_err(anyhow::Error::from)
            .and_then(|exe| {
                kilogram_first_dialog::renewal::history(
                    &mut owner,
                    &exe,
                    slot,
                    cursor.as_deref(),
                    cancel,
                )
            });
        (owner, result)
    })
    .await?;
    *setup = Some(owner);
    result
}
// Only control socket availability is retried here. No runtime owner has been
// created, so no old worker/descriptor can be adopted or hidden by this path.
// History uses the SAME Setup and the existing verifying local maintenance API.
pub(super) async fn bind(
    state: &NetworkState,
    policy: RoutePolicy,
    jsonl: bool,
    setup: &mut Option<Setup>,
    ui: &Ui,
) -> Result<Endpoint> {
    let first = match ui
        .network(async { Ok(builder(state, policy, jsonl)?.bind().await?) })
        .await
    {
        Ok(endpoint) => return observed(endpoint, ui),
        Err(error) if retryable(&error) && setup.as_ref().is_some_and(established) => error,
        Err(error) => return Err(error),
    };
    // Permission/repository corruption and unconfirmed helper cleanup remain
    // real failures, BEFORE any usable-local/offline verdict is announced.
    for slot in 0..2 {
        history(setup, ui, slot, None).await.map_err(|error| {
            error.context(format!(
                "Local verification failed after control bind error: {first:#}"
            ))
        })?;
    }
    let interval = consent::period(setup.as_ref().context("Local Setup")?)?;
    let mut last_permission = None;
    ui.phase_silent(presentation::Phase::LocalOnly);
    ui.emit("network_unavailable",presentation::Phase::LocalOnly.text(),
        json!({"boundary":"control-bind","primary_error":format!("{first:#}"),"queue_admission":false,"retry_seconds":1}));
    ui.emit("ready","Прежняя переписка открыта локально; сетевой запуск ожидается. /history /status /help /quit доступны.",
        json!({"local_only":true,"queue_admission":false}));
    let mut retry_at = tokio::time::Instant::now() + Duration::from_secs(1);
    let mut attempts = 1u64;
    let mut slot = 0usize;
    let mut cursors: [Option<String>; 2] = [None, None];
    loop {
        ui.check_open()?;
        let wall = consent::now()?;
        let current = interval.0 <= wall && wall < interval.1;
        ui.permission(current, interval.0, interval.1);
        if last_permission != Some(current) {
            if !current {
                ui.emit("permission",if wall>=interval.1 {presentation::Phase::Expired.text()}else{presentation::Phase::PermissionWaiting.text()},
                    json!({"state":if wall>=interval.1{"expired"}else{"not-current"},"local_only":true}));
            }
            last_permission = Some(current);
        }
        let input = ui
            .input
            .try_lock()
            .ok()
            .and_then(|input| input.try_recv().ok());
        if let Some(line) = input {
            match line.as_str() {
                "/quit" => bail!(UserClosed),
                "/use 1" => slot = 0,
                "/use 2" => slot = 1,
                "/history" | "/history more" => {
                    if line.as_str() == "/history more" && cursors[slot].is_none() {
                        ui.emit("notice", "Продолжения истории нет.", Value::Null);
                        continue;
                    }
                    let cursor = if line.as_str() == "/history" {
                        None
                    } else {
                        cursors[slot].clone()
                    };
                    let page = history(setup, ui, slot as u8, cursor).await?;
                    cursors[slot] = page["cursor"].as_str().map(str::to_owned);
                    for row in page["items"].as_array().into_iter().flatten() {
                        ui.emit(
                            "history",
                            row["text"].as_str().unwrap_or_default(),
                            row.clone(),
                        );
                    }
                    ui.emit(
                        "history_page",
                        "Локальная история проверена.",
                        json!({"has_more":cursors[slot].is_some()}),
                    );
                }
                "/renew" | "/renew-accept" | "/renew-decline" => {
                    ui.emit("operation_error","Продление пока недоступно: сетевой запуск не завершён. Решение не сохранено и ничего не подписано; после восстановления используйте /renew.",
                        json!({"code":"network_unavailable","accepted":false,"queue_admission":false,"operation":"renew"}));
                }
                _ => {
                    ui.emit("operation_error",if current{"Текст не принят и не сохранён: сетевой запуск ещё не завершён. История доступна; подключение повторяется автоматически."}else{"Текст не принят и не сохранён: разрешение на отправку сейчас не действует. История доступна; после восстановления сети используйте /renew."},
                        json!({"code":if current{"network_unavailable"}else{"permission_required"},"accepted":false,"queue_admission":false}));
                }
            }
        }
        if tokio::time::Instant::now() >= retry_at {
            attempts = attempts.saturating_add(1);
            match ui
                .network(async { Ok(builder(state, policy, jsonl)?.bind().await?) })
                .await
            {
                Ok(endpoint) => {
                    ui.phase_silent(presentation::Phase::Connecting);
                    ui.emit("network_restored","Сетевой endpoint запущен. Возобновляю прежнюю переписку и доставку сохранённых сообщений.",json!({"boundary":"control-bind","attempts":attempts}));
                    return observed(endpoint, ui);
                }
                Err(error) if retryable(&error) => {}
                Err(error) => {
                    return Err(error.context(format!("Earlier control bind failure: {first:#}")));
                }
            }
            retry_at = tokio::time::Instant::now() + Duration::from_secs(1);
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

fn observed(endpoint: Endpoint, ui: &Ui) -> Result<Endpoint> {
    if std::env::var_os("KILOGRAM_TEST_PEER_NO_EXTERNAL_LOOKUP").is_some() {
        ui.emit("control_endpoint","Тестовый control endpoint: внешние address lookup отключены.",
            json!({"endpoint_id":endpoint.id().to_string(),"addresses":endpoint.addr().ip_addrs().map(ToString::to_string).collect::<Vec<_>>(),"external_lookup":false}));
    }
    Ok(endpoint)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn usable_peer_availability_only_retries_real_socket_availability() -> Result<()> {
        let socket = std::net::UdpSocket::bind("127.0.0.1:0")?;
        let address = socket.local_addr()?;
        let error = iroh::Endpoint::builder(iroh::endpoint::presets::Minimal)
            .clear_ip_transports()
            .bind_addr(address)?
            .bind()
            .await
            .err()
            .context("Expected real occupied socket")?;
        ensure!(retryable(&error.into()));
        ensure!(!retryable(&anyhow::anyhow!(
            "Owned runtime exited during startup"
        )));
        ensure!(!retryable(&anyhow::anyhow!("Failed to bind sockets")));
        ensure!(!retryable(&helper::HelperError::CleanupUnconfirmed.into()));
        drop(socket);
        let endpoint = iroh::Endpoint::builder(iroh::endpoint::presets::Minimal)
            .clear_ip_transports()
            .bind_addr(address)?
            .bind()
            .await?;
        endpoint.close().await;
        Ok(())
    }
}
