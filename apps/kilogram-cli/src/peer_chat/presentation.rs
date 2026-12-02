//! Presentation facts only. This state never grants permission or owns a decision ticket.
use super::*;
use std::time::Instant;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Phase {
    Opening,
    Choice,
    Preparing,
    PreparingLink,
    CheckingInvitation,
    WaitingPeer,
    Connecting,
    LocalOnly,
    Offline,
    Reconnecting,
    Direct,
    Relay,
    Mixed,
    ConnectedUnknown,
    Checking,
    Expired,
    PermissionWaiting,
    RenewalApproval,
    RenewalPending,
    RenewalExpired,
    RenewalWaiting,
    Closing,
}
impl Phase {
    fn code(self) -> &'static str {
        match self {
            Self::Opening => "opening",
            Self::Choice => "invitation-choice",
            Self::Preparing => "preparing-account",
            Self::PreparingLink => "preparing-invitation",
            Self::CheckingInvitation => "checking-invitation",
            Self::WaitingPeer => "waiting-peer",
            Self::Connecting => "connecting",
            Self::LocalOnly => "local-history-network-unavailable",
            Self::Offline => "offline",
            Self::Reconnecting => "reconnecting",
            Self::Direct => "connected-direct",
            Self::Relay => "connected-relay",
            Self::Mixed => "connected-mixed",
            Self::ConnectedUnknown => "connected-route-unknown",
            Self::Checking => "checking-connection",
            Self::Expired => "permission-expired",
            Self::PermissionWaiting => "permission-not-current",
            Self::RenewalApproval => "renewal-approval",
            Self::RenewalPending => "renewal-pending",
            Self::RenewalExpired => "renewal-request-expired",
            Self::RenewalWaiting => "renewal-not-yet-current",
            Self::Closing => "closing",
        }
    }
    pub(super) fn text(self) -> &'static str {
        match self {
            Self::Opening => {
                "Открываю локальный аккаунт. /status — состояние, /help — подсказка, /quit — выход."
            }
            Self::Choice => {
                "Ожидаю приглашение или Enter для новой переписки. /help — подсказка, /quit — выход."
            }
            Self::Preparing => {
                "Подготавливаю защищённый локальный аккаунт. /status и /quit доступны."
            }
            Self::PreparingLink => {
                "Подготавливаю приглашение и возможность подключения. /status /help /quit доступны."
            }
            Self::CheckingInvitation => {
                "Проверяю приглашение и связь с его отправителем. Решение о переписке будет запрошено отдельно. /status /help /quit доступны."
            }
            Self::WaitingPeer => {
                "Ожидаю собеседника и его подтверждение. Передайте ему показанное приглашение. /status /help /quit доступны."
            }
            Self::Connecting => {
                "Устанавливаю защищённое подключение. /status — состояние, /quit — выход."
            }
            Self::LocalOnly => {
                "Локальная история доступна. Сетевой запуск пока не удался; повторяю автоматически. Новые сообщения пока не принимаются и не сохраняются. /history /status /help /quit доступны."
            }
            Self::Offline => {
                "Защищённое соединение с собеседником пока не подтверждено. Сообщения сохраняются локально; доставка выполняется автоматически."
            }
            Self::Reconnecting => {
                "Соединение прервалось; переподключаюсь автоматически. Сообщения сохраняются локально; повторять их не нужно."
            }
            Self::Direct => "Защищённое соединение установлено напрямую.",
            Self::Relay => {
                "Защищённое соединение установлено через relay. Сквозное шифрование сохранено."
            }
            Self::Mixed => {
                "Защищённое соединение использует прямой и relay пути. Сквозное шифрование сохранено."
            }
            Self::ConnectedUnknown => {
                "Защищённое соединение подтверждено; текущий путь ещё проверяется."
            }
            Self::Checking => {
                "Текущее состояние подключения уточняется. Последний маршрут пока не подтверждён; сохранённые сообщения остаются локально."
            }
            Self::Expired => {
                "Срок разрешения на отправку истёк. История доступна: /history. /renew — восстановить разрешение с собеседником."
            }
            Self::PermissionWaiting => {
                "Разрешение на отправку сейчас не действует. Проверьте показанные даты; история доступна. /status /help /quit доступны."
            }
            Self::RenewalApproval => {
                "Ожидаю ваше решение по показанным условиям продления. /renew-accept — подтвердить, /renew-decline — отказаться. /status и /help ничего не подтверждают."
            }
            Self::RenewalPending => {
                "Ваше решение сохранено. Ожидаю собеседника и завершение обмена. История доступна; можно выйти и продолжить позже."
            }
            Self::RenewalExpired => {
                "Срок запроса продления истёк. /renew — посмотреть новые условия; прежнее подтверждение на них не переносится."
            }
            Self::RenewalWaiting => {
                "Показанный запрос продления ещё не действует. Проверьте указанные даты; решение пока недоступно. /status /history /quit доступны."
            }
            Self::Closing => "Завершаю работу и закрываю подключение. Дождитесь закрытия окна.",
        }
    }
}

pub(super) struct Progress {
    phase: Phase,
    shown: Option<Phase>,
    armed: bool,
    human: Option<(u64, String)>,
    next_human: u64,
    runtime: Option<(Instant, Value)>,
    ever_live: bool,
    permission: Option<(bool, u64, u64)>,
    closing: bool,
}
impl Progress {
    pub fn new(jsonl: bool) -> Self {
        Self {
            phase: Phase::Opening,
            shown: None,
            armed: !jsonl,
            human: None,
            next_human: 0,
            runtime: None,
            ever_live: false,
            permission: None,
            closing: false,
        }
    }
    fn current_permission(&self) -> Option<bool> {
        self.permission.map(|(current, begin, end)| {
            current && consent::now().is_ok_and(|now| begin <= now && now < end)
        })
    }
    fn permission_state(&self) -> &'static str {
        if self.current_permission() == Some(true) {
            "current"
        } else if self
            .permission
            .is_some_and(|(_, _, end)| consent::now().is_ok_and(|now| now >= end))
        {
            "expired"
        } else {
            "not-current"
        }
    }
    fn phase(&self, now: Instant) -> Phase {
        if self.closing {
            return Phase::Closing;
        }
        if matches!(
            self.phase,
            Phase::RenewalApproval
                | Phase::RenewalPending
                | Phase::RenewalExpired
                | Phase::RenewalWaiting
        ) {
            return self.phase;
        }
        if self.current_permission() == Some(false) {
            return if self.permission_state() == "expired" {
                Phase::Expired
            } else {
                Phase::PermissionWaiting
            };
        }
        if let Some((at, value)) = &self.runtime {
            if now.saturating_duration_since(*at) >= Duration::from_secs(2) {
                return Phase::Checking;
            }
            return runtime_phase(value, self.ever_live);
        }
        self.phase
    }
    fn response(&self, now: Instant) -> (&'static str, String, Value) {
        if self.closing {
            return (
                "lifecycle",
                Phase::Closing.text().into(),
                json!({"phase":"closing"}),
            );
        }
        if let Some((_, command)) = &self.human {
            let (phase, text) = if command == "/saved" {
                (
                    "waiting-recovery-saved",
                    "Ожидаю подтверждение, что recovery words сохранены. /saved — подтвердить; /status и /help ничего не подтверждают.",
                )
            } else {
                (
                    "waiting-local-approval",
                    "Ожидаю ваше решение по показанному приглашению. /accept — подтвердить; /status и /help ничего не подтверждают.",
                )
            };
            return (
                "lifecycle",
                text.into(),
                json!({"phase":phase,"decision_required":true}),
            );
        }
        let phase = self.phase(now);
        if matches!(
            phase,
            Phase::Expired
                | Phase::PermissionWaiting
                | Phase::RenewalApproval
                | Phase::RenewalPending
                | Phase::RenewalExpired
                | Phase::RenewalWaiting
        ) {
            return (
                "permission",
                phase.text().into(),
                json!({"state":self.permission_state(),"phase":phase.code()}),
            );
        }
        if let Some((at, value)) = &self.runtime
            && now.saturating_duration_since(*at) < Duration::from_secs(2)
        {
            return ("result", phase.text().into(), value.clone());
        }
        (
            "lifecycle",
            phase.text().into(),
            json!({"phase":phase.code()}),
        )
    }
    fn help(&self) -> String {
        let choices = if let Some((_, command)) = &self.human {
            format!(
                "Только {command} подтверждает показанное решение. /status и /help его не принимают. "
            )
        } else {
            String::new()
        };
        let actions = if self.human.is_some() {
            "Решение ожидается отдельно; время на чтение подсказки его не заменяет. "
        } else {
            match if self.phase == Phase::LocalOnly { Phase::LocalOnly } else { self.phase(Instant::now()) } {
                Phase::Choice => {
                    "Enter — создать приглашение; или вставьте приглашение собеседника. "
                }
                Phase::LocalOnly => {
                    "/history — проверенная локальная история; /history more — продолжение; /use 1 или /use 2 — чат. Сеть запускается автоматически; отправка и продление пока недоступны, ввод не сохраняется. "
                }
                Phase::Expired
                | Phase::PermissionWaiting
                | Phase::RenewalApproval
                | Phase::RenewalPending
                | Phase::RenewalExpired
                | Phase::RenewalWaiting => {
                    "/history — сохранённая история; /history more — продолжение; /renew — условия продления. Решение принимается отдельно. "
                }
                Phase::Direct
                | Phase::Relay
                | Phase::Mixed
                | Phase::ConnectedUnknown
                | Phase::Offline
                | Phase::Reconnecting
                | Phase::Checking => {
                    "Пишите сообщение; /history — история; /history more — продолжение; /resync — повторно показать сохранённое; /renew — условия продления. При неясном результате отправки проверьте историю, не создавайте повтор. "
                }
                _ => {
                    "Ожидание продолжается автоматически. Новые сообщения можно будет вводить после открытия переписки. "
                }
            }
        };
        format!("{choices}{actions}/status — состояние; /help — подсказка; /quit — штатный выход.")
    }
}

pub(super) fn runtime_phase(value: &Value, was_live: bool) -> Phase {
    if value["status"]["live_admitted"] != true {
        return if was_live {
            Phase::Reconnecting
        } else {
            Phase::Offline
        };
    }
    match value["status"]["selected_routes"].as_array() {
        Some(routes) if routes.len() == 2 && routes.iter().all(|r| r == "direct") => Phase::Direct,
        Some(routes) if routes.len() == 2 && routes.iter().all(|r| r == "relay") => Phase::Relay,
        Some(routes)
            if routes.len() == 2 && routes.iter().all(|r| r == "direct" || r == "relay") =>
        {
            Phase::Mixed
        }
        _ => Phase::ConnectedUnknown,
    }
}

pub(super) struct HumanWait {
    progress: Arc<Mutex<Progress>>,
    id: u64,
}
impl Drop for HumanWait {
    fn drop(&mut self) {
        if let Ok(mut p) = self.progress.lock()
            && p.human.as_ref().is_some_and(|(id, _)| *id == self.id)
        {
            p.human = None;
        }
    }
}
impl Ui {
    pub(super) fn phase(&self, phase: Phase) {
        self.phase_with_notice(phase, true);
    }
    pub(super) fn phase_silent(&self, phase: Phase) {
        self.phase_with_notice(phase, false);
    }
    fn phase_with_notice(&self, phase: Phase, notice: bool) {
        if let Ok(mut p) = self.progress.lock() {
            if p.closing {
                return;
            }
            p.phase = phase;
            // A silent state is presented by its existing welcome/confirmation/
            // permission notice; it still separates two automatic transitions.
            if !notice {
                p.shown = Some(phase);
            }
            if matches!(
                phase,
                Phase::Opening | Phase::Connecting | Phase::LocalOnly | Phase::Expired | Phase::PermissionWaiting
            ) {
                p.runtime = None;
            }
            if phase == Phase::Closing {
                p.closing = true;
                p.runtime = None;
            }
            if notice && p.armed && p.human.is_none() && p.shown != Some(phase) {
                p.shown = Some(phase);
                self.emit("lifecycle", phase.text(), json!({"phase":phase.code()}));
            }
        }
    }
    pub(super) fn arm_progress(&self) {
        if let Ok(mut p) = self.progress.lock() {
            p.armed = true;
        }
    }
    pub(super) fn permission(&self, current: bool, begin: u64, end: u64) {
        if let Ok(mut p) = self.progress.lock() {
            p.permission = Some((current, begin, end));
            if !current {
                p.runtime = None;
            }
        }
    }
    pub(super) fn human_wait(&self, command: &str) -> Result<HumanWait> {
        let mut p = self
            .progress
            .lock()
            .map_err(|_| anyhow::anyhow!("Presentation unavailable"))?;
        p.next_human = p
            .next_human
            .checked_add(1)
            .context("Presentation generation exhausted")?;
        let id = p.next_human;
        p.human = Some((id, command.into()));
        Ok(HumanWait {
            progress: self.progress.clone(),
            id,
        })
    }
    pub(super) fn runtime_status(&self, value: &Value) -> &'static str {
        if let Ok(mut p) = self.progress.lock() {
            if p.closing {
                return Phase::Closing.text();
            }
            let phase = runtime_phase(value, p.ever_live);
            p.ever_live |= value["status"]["live_admitted"] == true;
            p.runtime = Some((Instant::now(), value.clone()));
            p.phase = phase;
            let displayed = p.phase(Instant::now());
            p.shown = Some(displayed);
            displayed.text()
        } else {
            Phase::Checking.text()
        }
    }
    pub(super) fn readonly(&self, line: &str) -> bool {
        if !matches!(line, "/status" | "/help") {
            return false;
        }
        if let Some(value)=self.account_status.lock().ok().and_then(|s|s.clone()) {
            if line=="/help" {self.emit("help","/add [имя] [приглашение] — добавить; /cancel-add имя — отменить неподписанное приглашение; /chats — список; /chat имя — выбрать; /chat имя/2 — вторая переписка; /history [more] — история; /pending — сохранённая отправка; /renew — условия продления; /status — состояние; /quit — выход.",Value::Null);}
            else {
                let details=value["pairs"].as_array().into_iter().flatten().map(|p|{
                    let statuses=p["status"].as_array();
                    let state=if statuses.is_some_and(|s|s.iter().all(|s|s["connected"]==true)){"защищённая связь"}
                        else if statuses.is_some_and(|s|s.iter().any(|s|s["installed"]==true&&s["permission_current"]==false)){"отправка недоступна, /renew"}
                        else if p["active"]==true{"ожидаю связь"}else{"ожидаю завершение обмена"};
                    format!("{}: {state}",p["label"].as_str().unwrap_or("Контакт"))
                }).collect::<Vec<_>>().join("; ");
                self.emit("status",&format!("Аккаунт открыт локально. Последнее наблюдение: {}. /chats — выбрать; /history — читать.",if details.is_empty(){"контактов пока нет"}else{&details}),value);
            }
            return true;
        }
        let response = self.progress.lock().ok().map(|p| {
            if line == "/help" {
                ("help", p.help(), Value::Null)
            } else {
                p.response(Instant::now())
            }
        });
        if let Some((kind, text, value)) = response {
            self.emit(kind, &text, value)
        }
        true
    }
}

pub(super) fn normal_notice<'a>(kind: &str, text: &'a str, value: &Value) -> &'a str {
    match kind {
        "operation_error" if value["accepted"] == false && value["queue_admission"] == false && value["code"] == "network_unavailable" => {
            "Операция не принята; текст и подтверждение не сохранены. Сетевой запуск ещё не завершён, повторяю его автоматически. /history — читать локально."
        }
        "operation_error" if value["accepted"] == false && value["queue_admission"] == false && value["code"] == "permission_required" => {
            "Сообщение не принято и не сохранено: разрешение сейчас не действует. /history — читать; после восстановления сети /renew — посмотреть условия продления."
        }
        "operation_error" if value["reason"] == "decision_pending" => {
            "Сообщение не отправлено и не сохранено: переписка ожидает завершения показанного решения. /status — состояние; /history — читать."
        }
        "operation_error" if value["code"] == "permission_required" => {
            "Сообщение не отправлено и не сохранено: нужно действующее разрешение. /renew — восстановить, /history — читать."
        }
        "operation_error" => {
            "Подтверждение операции не получено. Если отправляли сообщение, проверьте /history и не создавайте повтор. /status — состояние подключения."
        }
        "renewal_error" => {
            "Продление не завершено. /status — состояние; /renew — повторить ту же операцию; /history — читать. Новое согласие без вашего решения не выдаётся."
        }
        "history_gap" => {
            "Не удалось проверить отображение истории. /history — прочитать сохранённое; /resync — повторно показать проверенные сообщения. Не удаляйте профиль."
        }
        "diagnostic" => {
            "Завершение служебной операции не подтверждено. Дождитесь закрытия окна; не удаляйте профиль. Если ошибка повторится, сохраните диагностику."
        }
        "connection_paused" => {
            "Подключение не завершено, срок разрешения истёк. История доступна: /history. /renew — восстановить разрешение."
        }
        _ => text,
    }
}

pub(super) fn paused_message(current: bool) -> (&'static str, Value) {
    let reason = if current {
        "decision_pending"
    } else {
        "permission_not_current"
    };
    let text = if current {
        "Сообщение не отправлено и не сохранено: сначала завершите показанное решение о продлении. /status — состояние; /history — читать."
    } else {
        "Сообщение не отправлено и не сохранено. Для переписки нужно действующее разрешение; /status — состояние, /renew — условия, /history — читать."
    };
    (text, json!({"code":"permission_required","reason":reason}))
}

#[derive(Debug)]
pub(super) enum PublicError {
    Locked,
    Opening,
    Invitation,
    InvitationExchange,
}
impl std::fmt::Display for PublicError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Locked => "Existing profile is locked",
            Self::Opening => "Existing profile could not be opened",
            Self::Invitation => "Invitation could not be read",
            Self::InvitationExchange => "Initial invitation exchange did not complete",
        })
    }
}
pub(super) fn human_failure(error: anyhow::Error) -> anyhow::Error {
    let text = match error.downcast_ref::<PublicError>() {
        Some(PublicError::Locked) => {
            "Этот аккаунт уже открыт в другом окне. Закройте то окно и запустите снова; не создавайте новый профиль."
        }
        Some(PublicError::Opening) => {
            "Сохранённый аккаунт не удалось открыть. Не удаляйте профиль. Открывайте его прежним обычным пользователем Windows; если ошибка повторится, сохраните диагностику."
        }
        Some(PublicError::Invitation) => {
            "Приглашение не удалось прочитать. Получите у собеседника полную строку kilogram://peer/ по доверенному каналу и попробуйте снова."
        }
        Some(PublicError::InvitationExchange) => {
            "Не удалось проверить приглашение и установить связь с его отправителем. Убедитесь, что у собеседника открыт Kilogram, и повторите позже с полной строкой приглашения. Не создавайте новый профиль взамен сохранённого."
        }
        None => {
            "Операцию не удалось завершить. Дождитесь закрытия окна и проверьте состояние при следующем запуске. Не удаляйте профиль и не повторяйте сообщение, если результат его отправки неясен. Если ошибка повторится, сохраните диагностику."
        }
    };
    anyhow::anyhow!(text)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn usable_peer_availability_refusal_and_expired_local_help_are_explicit() {
        let value=json!({"code":"network_unavailable","accepted":false,"queue_admission":false});
        let notice=normal_notice("operation_error","private low-level diagnostic",&value);
        assert!(notice.contains("не принята") && notice.contains("не сохранены"));
        assert!(!notice.contains("Подтверждение операции не получено") && !notice.contains("private"));
        let mut p=Progress::new(true);p.phase=Phase::LocalOnly;
        p.permission=Some((false,1,2));
        assert_eq!(p.phase(Instant::now()),Phase::Expired);
        assert!(p.help().contains("отправка и продление пока недоступны"));
    }

    #[test]
    fn clarity_readonly_ingress_keeps_existing_input_and_human_wait() -> Result<()> {
        let (ui, ingress) = Ui::channel(true);
        ingress.line("ordinary queued input".into())?;
        let waiting = ui.human_wait("/saved")?;
        let generation = ui.progress.lock().unwrap().human.clone();
        for line in ["/status", "/help", "/status"] {
            ingress.line(line.into())?;
        }
        ensure!(ui.progress.lock().unwrap().human == generation);
        let receiver = ui.input.lock().unwrap();
        ensure!(receiver.try_recv()?.as_str() == "ordinary queued input");
        ensure!(matches!(
            receiver.try_recv(),
            Err(mpsc::TryRecvError::Empty)
        ));
        drop(receiver);
        drop(waiting);
        ensure!(ui.progress.lock().unwrap().human.is_none());
        for command in ["/saved", "/accept"] {
            let prompt = ui.clone();
            let command = command.to_owned();
            let (done, result) = mpsc::channel();
            let worker = std::thread::spawn(move || {
                let _ = done.send(prompt.confirm("Displayed exact decision", &command));
            });
            let until = Instant::now() + Duration::from_secs(2);
            while ui.progress.lock().unwrap().human.is_none() {
                ensure!(Instant::now() < until, "Human wait not entered");
                std::thread::sleep(Duration::from_millis(1));
            }
            ingress.line("/help".into())?;
            ingress.line("/status".into())?;
            ensure!(
                matches!(result.try_recv(), Err(mpsc::TryRecvError::Empty)),
                "Read-only command confirmed a decision"
            );
            ingress.line(
                ui.progress
                    .lock()
                    .unwrap()
                    .human
                    .as_ref()
                    .unwrap()
                    .1
                    .clone(),
            )?;
            result.recv_timeout(Duration::from_secs(2))??;
            worker
                .join()
                .map_err(|_| anyhow::anyhow!("Confirmation worker failed"))?;
        }
        // A live stdin sender must not prevent a root cancellation reaching the
        // per-runtime clone, whose local stop flag has a separate lifetime.
        let scoped = Ui {
            stop: Arc::new(AtomicBool::new(false)),
            ..ui.clone()
        };
        let (done, result) = mpsc::channel();
        let worker = std::thread::spawn(move || {
            let _ = done.send(scoped.confirm("Scoped exact decision", "/accept"));
        });
        let until = Instant::now() + Duration::from_secs(2);
        while ui.progress.lock().unwrap().human.is_none() {
            ensure!(Instant::now() < until, "Scoped wait not entered");
            std::thread::sleep(Duration::from_millis(1));
        }
        ui.shutdown.store(true, Ordering::Release);
        ensure!(result.recv_timeout(Duration::from_secs(2))?.is_err());
        worker
            .join()
            .map_err(|_| anyhow::anyhow!("Scoped confirmation worker failed"))?;
        Ok(())
    }

    #[test]
    fn clarity_runtime_facts_expiry_freshness_and_route_certainty() -> Result<()> {
        let (ui, _) = Ui::channel(true);
        let status =
            |live, routes| json!({"status":{"live_admitted":live,"selected_routes":routes}});
        let direct = status(true, json!(["direct", "direct"]));
        ensure!(
            runtime_phase(&status(true, json!([null, "relay"])), false) == Phase::ConnectedUnknown
        );
        ensure!(runtime_phase(&status(true, json!(["direct", "relay"])), false) == Phase::Mixed);
        ensure!(runtime_phase(&status(true, json!(["relay", "relay"])), false) == Phase::Relay);
        ensure!(
            runtime_phase(&status(false, json!(["direct", "direct"])), false) == Phase::Offline
        );
        ui.runtime_status(&direct);
        let (kind, _, value) = ui.progress.lock().unwrap().response(Instant::now());
        ensure!(
            kind == "result" && value == direct,
            "Connected JSONL status changed"
        );
        ui.progress.lock().unwrap().runtime.as_mut().unwrap().0 =
            Instant::now() - Duration::from_secs(3);
        let (kind, _, value) = ui.progress.lock().unwrap().response(Instant::now());
        ensure!(
            kind == "lifecycle"
                && value["phase"] == "checking-connection"
                && value.get("status").is_none()
        );
        ui.runtime_status(&status(false, json!([null, null])));
        ensure!(ui.progress.lock().unwrap().phase(Instant::now()) == Phase::Reconnecting);
        ui.permission(false, 0, consent::now()?);
        ensure!(ui.runtime_status(&direct) == Phase::Expired.text()); // A last old-scope observation cannot override expiry.
        let (kind, _, value) = ui.progress.lock().unwrap().response(Instant::now());
        ensure!(kind == "permission" && value["state"] == "expired");
        let wall = consent::now()?;
        ui.permission(true, wall + 600, wall + 1200);
        let (kind, _, value) = ui.progress.lock().unwrap().response(Instant::now());
        ensure!(
            kind == "permission"
                && value["state"] == "not-current"
                && value.get("status").is_none()
        );
        ui.permission(true, 0, consent::now()? + 600);
        ui.phase_silent(Phase::Connecting);
        ensure!(ui.progress.lock().unwrap().runtime.is_none());
        Ok(())
    }

    #[test]
    fn clarity_public_errors_and_notices_do_not_dump_private_details() {
        for current in [false, true] {
            let (text, value) = paused_message(current);
            assert!(value["code"] == "permission_required");
            assert_eq!(value["reason"] == "decision_pending", current);
            assert!(text.contains("не сохранено") && !text.contains("истёк"));
        }
        let canary = "PRIVATE-CAPABILITY recovery-words C:\\secret-profile phase37";
        for kind in [
            "operation_error",
            "renewal_error",
            "history_gap",
            "diagnostic",
            "connection_paused",
        ] {
            let rendered = normal_notice(kind, canary, &Value::Null);
            assert!(
                !rendered.contains("PRIVATE")
                    && !rendered.contains("secret-profile")
                    && !rendered.contains("phase37")
            );
        }
        let locked = anyhow::anyhow!(canary).context(PublicError::Locked);
        let rendered = human_failure(locked).to_string();
        assert!(rendered.contains("другом окне") && !rendered.contains(canary));
        let network =
            human_failure(anyhow::anyhow!(canary).context(PublicError::InvitationExchange))
                .to_string();
        assert!(
            network.contains("у собеседника открыт")
                && !network.contains(canary)
                && !network.contains("брандмауэр")
        );
        assert!(
            !human_failure(anyhow::anyhow!(canary))
                .to_string()
                .contains(canary)
        );
    }
}
