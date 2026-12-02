//! Paused permission UI; the retained Setup owns local history and renewal work.
use super::*;
use kilogram_first_dialog::renewal;

#[derive(Clone)]
pub(super) struct Report {
    pub current: bool,
    pub interval: (u64, u64),
    pub prompt: Option<Prompt>,
    pub error: Option<String>,
    pub replaced: bool,
}
#[derive(Clone)]
pub(super) struct Prompt {
    id: String,
    peer: String,
    nb: u64,
    end: u64,
    approved: bool,
    subject: renewal::DecisionSubject,
}
// Gregorian UTC conversion, bounded by the signed u64 timestamp range used by
// this UI. Formatting grants no time/permission and changes no system clock.
fn utc(seconds: u64) -> String {
    let days = (seconds / 86400).min(3652425) as i64 + 719468;
    let era = days / 146097;
    let day = days - era * 146097;
    let year = (day - day / 1460 + day / 36524 - day / 146096) / 365;
    let doy = day - (365 * year + year / 4 - year / 100);
    let month = (5 * doy + 2) / 153;
    let date = doy - (153 * month + 2) / 5 + 1;
    let m = month + if month < 10 { 3 } else { -9 };
    let y = year + era * 400 + i64::from(m <= 2);
    format!(
        "{y:04}-{m:02}-{date:02} {:02}:{:02}:{:02} UTC",
        seconds % 86400 / 3600,
        seconds % 3600 / 60,
        seconds % 60
    )
}
async fn step(
    local: &Arc<Mutex<Local>>,
    ui: &Ui,
    action: Option<decision::Input>,
    initial: bool,
) -> Result<Report> {
    let local = local.clone();
    let ui = ui.clone();
    tokio::task::spawn_blocking(move || -> Result<Report> {
        let mut l = local
            .lock()
            .map_err(|_| anyhow::anyhow!("Account unavailable"))?;
        step_locked(
            &mut l,
            &ui,
            action.as_ref(),
            initial,
            &ui.cli_exe()?,
        )
    })
    .await?
}
// The same lock covers receive, decision validation and any persistence/signing.
pub(super) fn step_locked(
    l: &mut Local,
    ui: &Ui,
    action: Option<&decision::Input>,
    initial: bool,
    exe: &Path,
) -> Result<Report> {
    let cancel = ui.stop.clone();
    let command = action.map(decision::Input::as_str);
    let own_requested = std::mem::take(&mut l.renew_requested);
    let reconsider = own_requested || command == Some("/renew");
    let deferred = l
        .setup
        .as_ref()
        .and_then(|s| s.record.renewal.as_ref())
        .is_some_and(|s| s.declined.is_some())
        && !reconsider;
    let incoming = if deferred {
        None
    } else {
        l.incoming_renewal.take()
    };
    let setup = l
        .setup
        .as_mut()
        .context("Administrative ownership unavailable")?;
    let previous = setup
        .record
        .renewal
        .as_ref()
        .and_then(|s| s.pending.as_ref())
        .map(|p| p.packet.body.id.clone());
    let mut dirty = initial;
    let mut error = None;
    if reconsider {
        renewal::reconsider(setup)?;
    }
    if let Some(packet) = incoming {
        match renewal::receive(setup, exe, packet, cancel.clone()) {
            Ok(changed) => dirty |= changed,
            Err(e) => error = Some(format!("Запрос продления отклонён: {e}")),
        }
    }
    let acted = if own_requested || command == Some("/renew") {
        dirty = true;
        renewal::propose(setup, exe, cancel.clone())
    } else if let Some(input) =
        action.filter(|i| matches!(i.as_str(), "/renew-accept" | "/renew-decline"))
    {
        dirty = command == Some("/renew-accept");
        renewal::decision_subject(setup).and_then(|current| {
            ui.prompts.apply(input, &current, &cancel, |expected| {
                if command == Some("/renew-accept") {
                    renewal::approve(setup, expected)
                } else {
                    renewal::decline(setup, exe, expected, cancel.clone())
                }
            })
        })
    } else {
        Ok(())
    };
    if let Err(e) = acted {
        dirty = false;
        error = Some(format!(
            "Действие не выполнено: {e}. История и прежнее разрешение сохранены."
        ));
    }
    if dirty {
        if let Err(e) = renewal::progress(setup, exe, cancel.clone()) {
            error = Some(format!(
                "Продление пока не завершено: {e}. История и подписанные данные сохранены. /renew — повторить ту же операцию."
            ));
        }
    }
    let (nb, end) = consent::period(setup)?;
    let wall = consent::now()?;
    let current = nb <= wall && wall < end;
    let prompt = setup
        .record
        .renewal
        .as_ref()
        .and_then(|s| s.pending.as_ref())
        .map(|p| -> Result<Prompt> {
            Ok(Prompt {
                id: p.packet.body.id.clone(),
                peer: setup
                    .record
                    .peer
                    .as_ref()
                    .map(|p| p.account.to_string())
                    .unwrap_or_default(),
                nb: p.packet.body.not_before,
                end: p.packet.body.expires,
                approved: p.approved,
                subject: renewal::decision_subject(setup)?,
            })
        })
        .transpose()?;
    let replaced = previous
        .as_ref()
        .is_some_and(|old| prompt.as_ref().is_some_and(|p| &p.id != old));
    let outgoing = renewal::outgoing(setup);
    if l.public.renewal != outgoing {
        l.public.renewal = outgoing;
        l.changes.notify_one();
    }
    Ok(Report {
        current,
        interval: (nb, end),
        prompt,
        error,
        replaced,
    })
}

pub(super) fn show_prompt(
    local: &Arc<Mutex<Local>>,
    ui: &Ui,
    prompt: &Prompt,
    shown: &mut String,
) -> Result<()> {
    if ui.desktop.as_ref().is_some_and(|p|p.confirming.load(Ordering::Acquire)){return Ok(())}
    // Publish only while this is still the exact state whose terms are emitted.
    let l = local
        .lock()
        .map_err(|_| anyhow::anyhow!("Account unavailable"))?;
    let setup = l.setup.as_ref().context("Setup ownership")?;
    if renewal::decision_subject(setup)? != prompt.subject {
        return Ok(());
    }
    let pending = setup
        .record
        .renewal
        .as_ref()
        .and_then(|s| s.pending.as_ref())
        .context("Pending prompt")?;
    let (nb,end)=consent::period(setup)?;
    let wall=consent::now()?;
    ui.permission(nb<=wall && wall<end,nb,end);
    if pending.approved != prompt.approved {
        return Ok(());
    }
    let Prompt {
        id,
        peer,
        nb,
        end,
        approved,
        subject,
    } = prompt;
    let valid = consent::valid_interval(*nb, *end, wall).is_ok();
    if !*approved && valid {
        ui.phase_silent(presentation::Phase::RenewalApproval);
        ui.prompts.publish(subject.clone(),||ui.emitted("renewal",&format!("Восстановить разрешение на переписку с аккаунтом {peer}? С {} до {}. /renew-accept — подтвердить, /renew-decline — отказаться; /history и /quit доступны.",utc(*nb),utc(*end)),json!({"id":id,"peer":peer,"not_before":nb,"expires":end,"command":"/renew-accept"})))?;
    } else {
        ui.prompts.clear_background();
        let window=if wall<*nb{"not-yet-current"}else if wall>=*end{"expired"}else{"current"};
        let key = format!("{id}:{approved}:{window}");
        if *shown != key {
            if !valid && wall<*nb {
                ui.phase_silent(presentation::Phase::RenewalWaiting);
                ui.emit("renewal_waiting","Показанный запрос продления ещё не действует. Проверьте указанные даты; решение пока недоступно. /status /history /quit доступны.",json!({"id":id,"not_before":nb,"expires":end}));
            } else if !valid {
                ui.phase_silent(presentation::Phase::RenewalExpired);
                ui.emit("renewal_expired","Срок показанного запроса истёк. /renew — посмотреть новые условия; прежнее подтверждение к ним не переносится. /history и /quit доступны.",json!({"id":id,"expires":end}));
            } else {
                ui.phase_silent(presentation::Phase::RenewalPending);
                ui.emit("renewal_pending","Ваше подтверждение сохранено. Ожидаю собеседника и завершение технического обмена. Можно выйти; история и операция сохранятся.",json!({"id":id,"expires":end}));
            }
            *shown = key;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    #[test]
    fn continuity_interval_is_human_readable_utc() {
        assert_eq!(super::utc(0), "1970-01-01 00:00:00 UTC");
        assert_eq!(super::utc(1700000000), "2023-11-14 22:13:20 UTC");
        assert_eq!(super::utc(951782400), "2000-02-29 00:00:00 UTC");
    }
}
#[cfg(test)]
#[path = "decision_tests.rs"]
mod decision_tests;

pub(super) async fn wait_current(local: &Arc<Mutex<Local>>, ui: &Ui) -> Result<bool> {
    let _decisions = decision::Scope::new(ui.prompts.clone());
    let mut shown = String::new();
    let mut initial = true;
    let mut ready = false;
    let mut action = None;
    let mut cached: Option<Report> = None;
    let mut cursor: [Option<String>; 2] = [None, None];
    let mut slot = 0usize;
    loop {
        if ui.stop.load(Ordering::Acquire) {
            return Ok(false);
        }
        let incoming = local.try_lock().is_ok_and(|l| {
            l.incoming_renewal.is_some()
                && !l
                    .setup
                    .as_ref()
                    .and_then(|s| s.record.renewal.as_ref())
                    .is_some_and(|s| s.declined.is_some())
        });
        let mut report = if initial || action.is_some() || incoming {
            step(local, ui, action.take(), initial).await?
        } else {
            cached.clone().context("Permission UI snapshot")?
        };
        initial = false;
        let wall = consent::now()?;
        report.current = report.interval.0 <= wall && wall < report.interval.1;
        ui.permission(report.current,report.interval.0,report.interval.1);
        cached = Some(Report {
            error: None,
            replaced: false,
            ..report.clone()
        });
        if !report.current && !ready {
            ui.emit(
                "ready",
                "Прежняя переписка открыта для чтения. Отправка ждёт действующего разрешения.",
                json!({"permission":if wall>=report.interval.1{"expired"}else{"not-current"}}),
            );
            ready = true;
        }
        if let Some(error) = report.error {
            ui.emit("renewal_error", &error, Value::Null);
        }
        if report.replaced {
            ui.emit("renewal_changed","Выбран другой запрос продления. Прежнее подтверждение к нему не относится; проверьте и подтвердите новые условия отдельно.",Value::Null);
        }
        if let Some(prompt) = &report.prompt {
            show_prompt(local, ui, prompt, &mut shown)?;
        } else if report.current {
            ui.phase_silent(presentation::Phase::Connecting);
            ui.prompts.clear();
            ui.emit(
                "permission",
                "Разрешение действует. Возобновляю защищённое подключение.",
                json!({"state":"current"}),
            );
            return Ok(true);
        } else if shown != "permission-unavailable" {
            let expired=wall>=report.interval.1;
            ui.phase_silent(if expired{presentation::Phase::Expired}else{presentation::Phase::PermissionWaiting});
            ui.prompts.clear();
            ui.emit("permission",if expired{"Срок разрешения на отправку истёк. Это прежний аккаунт и прежняя история. /history — читать; /renew — восстановить разрешение с собеседником; /quit — выход."}else{"Разрешение на отправку сейчас не действует. Проверьте показанные даты. /history — читать; /status — состояние; /quit — выход."},json!({"state":if expired{"expired"}else{"not-current"}}));
            shown = "permission-unavailable".into();
        }
        let line = ui
            .input
            .try_lock()
            .ok()
            .and_then(|input| input.try_recv().ok());
        if let Some(line) = line {
            match line.as_str(){
                "/quit"=>return Ok(false),
                command if command=="/add"||command.starts_with("/add ")=>{*ui.upgrade.lock().map_err(|_|anyhow::anyhow!("Account handoff"))?=Some(command.into());return Ok(false)},
                "/renew"|"/renew-accept"|"/renew-decline"=>action=Some(line),
                "/use 1"=>slot=0,"/use 2"=>slot=1,
                "/history"|"/history more"=>{
                    if line.as_str()=="/history" {cursor[slot]=None;}else if cursor[slot].is_none(){ui.emit("notice","Продолжения истории нет.",Value::Null);continue}
                    let local=local.clone();let cancel=ui.stop.clone();let old=cursor[slot].clone();
                    let page=tokio::task::spawn_blocking(move ||->Result<Value>{let mut l=local.lock().map_err(|_|anyhow::anyhow!("Account unavailable"))?;renewal::history(l.setup.as_mut().context("Setup ownership")?,&std::env::current_exe()?,slot as u8,old.as_deref(),cancel)}).await?;
                    match page {Ok(page)=>{cursor[slot]=page["cursor"].as_str().map(str::to_owned);for row in page["items"].as_array().into_iter().flatten(){ui.emit("history",row["text"].as_str().unwrap_or_default(),row.clone());}ui.emit("history_page","История прочитана.",json!({"has_more":cursor[slot].is_some()}));},Err(e)=>ui.emit("history_gap",&format!("Историю не удалось проверить: {e}"),Value::Null)}
                }
                _=>{let(text,value)=presentation::paused_message(report.current);ui.emit("operation_error",text,value);},
            }
        }
        tokio::select! {_=tokio::time::sleep(Duration::from_millis(100))=>{},_=tokio::signal::ctrl_c()=>{ui.stop.store(true,Ordering::Release);return Ok(false)}}
    }
}
