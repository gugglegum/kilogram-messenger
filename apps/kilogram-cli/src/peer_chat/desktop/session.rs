use super::*;

#[cfg(test)]
#[path = "session_tests.rs"]
mod tests;
#[cfg(test)]
pub(crate) use tests::{assert_delayed_files_replies, assert_delayed_reply_response, assert_delayed_search_replies};

/// One shell and one joined account worker. A view/token never owns the lease.
pub struct AppHandle {
    pub(super) port: Arc<Port>,
    ingress: decision::Ingress,
    pub(super) ui: Ui,
    worker: Option<JoinHandle<Result<()>>>,
    job: ShellJob,
    joined: Option<Result<()>>,
    drain_started: Option<std::time::Instant>,
    finished: bool,
    final_report: Option<CloseReport>,
    panicked: bool,
}
struct ShellJob {
    #[cfg(windows)]
    job: win32job::Job,
    released: bool,
}
struct CompletionNotice(Arc<Port>);

#[cfg(any(test, all(debug_assertions, feature = "verification-scoped-fixture")))]
impl AppHandle {
    pub(super) fn fixture_with_repaint(repaint: Arc<dyn Fn() + Send + Sync>) -> Result<Self> {
        let port = Arc::new(Port::new(repaint));
        let (mut ui, ingress) = Ui::channel(false);
        ui.desktop = Some(port.clone());
        ui.prompts.defer_presentation();
        Ok(Self {
            port,
            ingress,
            ui,
            worker: None,
            // The test Job has no child process.
            job: ShellJob {
                #[cfg(windows)]
                job: win32job::Job::create()?,
                released: true,
            },
            joined: Some(Ok(())),
            drain_started: None,
            finished: false,
            final_report: None,
            panicked: false,
        })
    }
}
#[cfg(debug_assertions)]
pub(crate) fn qualification_home(home: &Path) -> Result<()> {
    let base = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../.tmp/usable-peer-chat")
        .canonicalize()?;
    ensure!(
        home.is_absolute() && home.file_name().is_some_and(|p| p == "profile"),
        "Explicit disposable GUI profile required"
    );
    let parent = home
        .parent()
        .context("Disposable profile parent")?
        .canonicalize()?;
    let relative = parent
        .strip_prefix(base)
        .context("Qualification cannot use personal profiles")?;
    ensure!(
        relative
            .components()
            .next()
            .is_some_and(|p| p.as_os_str().to_string_lossy().starts_with("gui-public-")),
        "Only own GUI-public cases may use availability fixtures"
    );
    Ok(())
}
impl Drop for CompletionNotice {
    fn drop(&mut self) {
        (self.0.repaint)();
    }
}
impl ShellJob {
    fn new() -> Result<Self> {
        #[cfg(windows)]
        {
            let mut limits = win32job::ExtendedLimitInfo::new();
            limits.limit_kill_on_job_close();
            let job = win32job::Job::create_with_limit_info(&limits)?;
            job.assign_current_process()?;
            Ok(Self {
                job,
                released: false,
            })
        }
        #[cfg(not(windows))]
        {
            bail!("Desktop accounts require ordinary Windows user context")
        }
    }
    fn release_if_empty(&mut self) -> Result<bool> {
        if self.released {
            return Ok(true);
        }
        #[cfg(windows)]
        {
            if self
                .job
                .query_process_id_list()?
                .into_iter()
                .any(|id| id != std::process::id() as usize)
            {
                return Ok(false);
            }
            self.job
                .set_extended_limit_info(&win32job::ExtendedLimitInfo::new())?;
            self.released = true;
            Ok(true)
        }
        #[cfg(not(windows))]
        {
            Ok(false)
        }
    }
}
impl AppHandle {
    pub fn open(options: OpenOptions, repaint: Arc<dyn Fn() + Send + Sync>) -> Result<Self> {
        ensure!(
            options.home.is_absolute() && options.helper_directory.is_absolute(),
            "Absolute profile/helper paths required"
        );
        let mut job = ShellJob::new()?;
        let port = Arc::new(Port::new(repaint));
        let (mut ui, ingress) = Ui::channel(false);
        ui.desktop = Some(port.clone());
        ui.prompts.defer_presentation();
        let worker_ui = ui.clone();
        let completion_port = port.clone();
        let worker=std::thread::Builder::new().name("kilogram-account".into()).stack_size(4*1024*1024).spawn(move||->Result<()> {
            let _completion=CompletionNotice(completion_port);
            let runtime=tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build()?;
            let result=runtime.block_on(async move {
                let mut ui=worker_ui;
                #[cfg(debug_assertions)]
                if options.qualification {qualification_home(&options.home)?;ui.qualification=true;}
                ui.tools=Some(crate::peer_app::ToolPaths::from_directory(&options.helper_directory)?);
                let port=ui.desktop.as_ref().context("Desktop port")?.clone();
                let setup_path=options.home.join("setup.json");
                #[cfg(windows)]
                let recovery_pending=crate::account_recovery::has_interrupted_recovery(&options.home)?;
                #[cfg(not(windows))]
                let recovery_pending=false;
                let exists=setup_path.try_exists()? && !recovery_pending;
                if !exists {
                    ensure!(recovery_pending || !options.home.try_exists()? || std::fs::read_dir(&options.home)?.next().is_none(),"Непустая папка без известного профиля; данные сохранены");
                    port.update(|s|{s.view.lifecycle=Lifecycle::Welcome;s.view.recovery_pending=recovery_pending;s.view.notice="Ваши сообщения хранятся на ваших устройствах".into();});
                    let mut create=port.create.0.lock().map_err(|_|anyhow::anyhow!("Creation input"))?;
                    while !*create && !ui.stop.load(Ordering::Acquire) {
                        create=port.create.1.wait_timeout(create,Duration::from_millis(100)).map_err(|_|anyhow::anyhow!("Creation wait"))?.0;
                    }
                    if ui.stop.load(Ordering::Acquire){return Ok(())}
                    drop(create);
                }
                let upgraded=if exists {
                    let record:Value=serde_json::from_slice(&model::read(&setup_path,256*1024)?)?;
                    match record["version"].as_u64() {
                        Some(version) if kilogram_first_dialog::account::Profile::supports_header_version(version)=>None,
                        Some(1)=>{
                            let selected=Setup::open_terminal(&options.home).map_err(|e|anyhow::anyhow!("Прежний профиль недоступен: {e:?}"))?;
                            let state=PeerNetwork::from_legacy(&NetworkState::load(&options.home)?);
                            crate::ordered_dialog::runtime2::account::legacy_preflight(&selected)?;
                            ui.confirm("Открыть прежний аккаунт в новом интерфейсе, сохранив ключи и переписку?","/upgrade")?;
                            Some((account::convert(selected,state).await?,String::new()))
                        }
                        _=>bail!("Неизвестный формат профиля; данные сохранены"),
                    }
                }else{None};
                Box::pin(account::run(options.home,None,options.relay,false,ui,upgraded)).await
            });
            drop(runtime);
            result
            });
        let worker = match worker {
            Ok(worker) => worker,
            Err(e) => {
                job.release_if_empty()?;
                return Err(e.into());
            }
        };
        Ok(Self {
            port,
            ingress,
            ui,
            worker: Some(worker),
            job,
            joined: None,
            drain_started: None,
            finished: false,
            final_report: None,
            panicked: false,
        })
    }
    pub fn view(&self) -> Option<AccountView> {
        let mut view = {
            let state = self.port.state.try_lock().ok()?;
            let mut view = state.view.clone();
            view.focused_contact = state.preferred_contact.clone();
            view
        };
        if let Some(offer) = &view.selected {
            // An inconclusive read is not a new observation of no recipient.
            // Presentation/admission still use their original fail-closed locks.
            let observed = self.ui.prompts.selection.try_offered().ok()?;
            if observed.is_none_or(|t| !Arc::ptr_eq(&t, &offer.target)) {
                view.selected = None;
            }
        }
        if let Some(decision) = &view.decision {
            let observed = self.ui.prompts.try_offer().ok()?;
            if observed.is_none_or(|t| !Arc::ptr_eq(&t, &decision.offer.ticket)) {
                view.decision = None;
            }
        }
        Some(view)
    }
    pub fn create_account(&self) -> Result<()> {
        ensure!(!self.ui.stop.load(Ordering::Acquire), UserClosed);
        let mut state = self
            .port
            .state
            .try_lock()
            .map_err(|_| anyhow::anyhow!("Creation busy"))?;
        ensure!(
            state.view.lifecycle == Lifecycle::Welcome && !state.view.recovery_pending,
            "Account creation is not offered"
        );
        let revision = state
            .view
            .revision
            .checked_add(1)
            .context("View generation exhausted")?;
        *self
            .port
            .create
            .0
            .try_lock()
            .map_err(|_| anyhow::anyhow!("Creation busy"))? = true;
        state.view.lifecycle = Lifecycle::Creating;
        state.view.notice = "Создаю защищённый аккаунт…".into();
        state.view.revision = revision;
        drop(state);
        (self.port.repaint)();
        self.port.create.1.notify_one();
        Ok(())
    }
    pub fn take_recovery_words(&self) -> Option<RecoveryWords> {
        self.port.secret.try_lock().ok()?.take()
    }
    pub(super) fn scope(&self, scope: &Arc<()>) -> Result<()> {
        ensure!(
            Arc::ptr_eq(scope, &self.port.scope) && !self.ui.stop.load(Ordering::Acquire),
            "Окно или аккаунт изменился"
        );
        Ok(())
    }
    pub(super) fn frame(&self, frame: u64) -> Result<()> {
        let mut state = self
            .port
            .state
            .try_lock()
            .map_err(|_| anyhow::anyhow!("Presentation busy"))?;
        ensure!(
            frame != 0 && frame >= state.presented_frame,
            "Expired GUI frame"
        );
        state.presented_frame = frame;
        Ok(())
    }
    pub fn present_target(&self, offer: &TargetOffer, frame: u64) -> Result<PresentedTarget> {
        self.scope(&offer.scope)?;
        self.frame(frame)?;
        self.ui.prompts.selection.present(&offer.target)?;
        Ok(PresentedTarget {
            offer: offer.clone(),
            frame,
        })
    }
    pub fn present_decision(&self, offer: &DecisionOffer, frame: u64) -> Result<PresentedDecision> {
        self.scope(&offer.scope)?;
        self.frame(frame)?;
        self.ui.prompts.present(&offer.ticket)?;
        Ok(PresentedDecision {
            offer: offer.clone(),
            frame,
        })
    }
    fn current_cancel(&self, offer: &CancelOffer) -> Result<()> {
        self.scope(&offer.scope)?;
        let state = self
            .port
            .state
            .try_lock()
            .map_err(|_| anyhow::anyhow!("Cancel presentation busy"))?;
        ensure!(
            state
                .view
                .contacts
                .iter()
                .filter_map(|c| c.cancel.as_ref())
                .any(|current| current.relationship == offer.relationship
                    && current.metadata == offer.metadata
                    && current.generation == offer.generation),
            "Приглашение изменилось; требуется новое действие"
        );
        Ok(())
    }
    pub fn present_cancel(&self, offer: &CancelOffer, frame: u64) -> Result<PresentedCancel> {
        self.current_cancel(offer)?;
        self.frame(frame)?;
        Ok(PresentedCancel {
            offer: offer.clone(),
            frame,
        })
    }
    pub fn cancel_unresolved(&self, shown: &PresentedCancel) -> Result<u64> {
        ensure!(shown.frame != 0, "Cancel not displayed");
        self.current_cancel(&shown.offer)?;
        self.ui.prompts.clear();
        self.submit(
            decision::Intent::CancelAdd {
                relationship: shown.offer.relationship.clone(),
                metadata: shown.offer.metadata.clone(),
                operation: artifact::id()?,
            },
            None,
            String::new(),
        )
    }
    pub fn choose(&self, choice: &ChoiceRef) -> Result<()> {
        self.revoke_views()?;
        self.scope(&choice.scope)?;
        self.port.try_update(|s| {
            s.preferred_contact = Some(choice.relationship_key());
            s.preferred_context = Some(choice.key());
            s.explicit_unbound = false;
        })?;
        // The atomic barrier precedes locks and queue admission, including failure.
        let change = self
            .ui
            .prompts
            .selection
            .begin_choice(&choice.choice, || self.ui.prompts.clear())?;
        self.ingress.submit(decision::Input {
            text: String::new(),
            ticket: None,
            target: None,
            selection: Some(change),
            intent: decision::Intent::Select,
            action: None,
        })
    }
    pub fn revoke_views(&self) -> Result<()> {
        self.port.clear_group_selection()?;
        self.ui.prompts.clear();
        self.ui.prompts.selection.suspend()?;
        self.port.try_update(|s| {
            s.view.selected = None;
            s.view.decision = None;
        })
    }
    pub fn hide_decision(&self) {
        self.ui.prompts.clear();
        let _ = self.port.try_update(|s| s.view.decision = None);
    }
    pub fn focus_contact(&self, contact: &ContactRef) -> Result<()> {
        self.revoke_views()?;
        self.scope(&contact.scope)?;
        let mut state = self
            .port
            .state
            .try_lock()
            .map_err(|_| anyhow::anyhow!("Contact presentation busy"))?;
        ensure!(
            state
                .view
                .contacts
                .iter()
                .any(|c| c.relationship == contact.relationship),
            "Saved contact changed"
        );
        let revision = state
            .view
            .revision
            .checked_add(1)
            .context("View generation exhausted")?;
        state.preferred_contact = Some(contact.relationship.clone());
        state.preferred_context = None;
        state.explicit_unbound = false;
        state.view.revision = revision;
        drop(state);
        (self.port.repaint)();
        Ok(())
    }
    pub fn add(&self, label: Option<String>, invitation: Option<Zeroizing<String>>) -> Result<u64> {
        if let Some(label) = &label {
            ensure!(
                !label.is_empty()
                    && label.len() <= 120
                    && label.chars().count() <= 64
                    && !label.contains('/')
                    && !label.chars().any(char::is_control),
                "Имя: до64 символов/120 байт, без управляющих символов и /"
            );
        }
        if let Some(link) = &invitation {
            Invitation::decode(link.as_str())?;
        }
        self.submit(
            decision::Intent::Add {
                label,
                invitation: invitation.map(|s| s.as_str().to_owned()),
            },
            None,
            String::new(),
        )
    }
    fn submit(
        &self,
        intent: decision::Intent,
        target: Option<Arc<decision::selection::Target>>,
        text: String,
    ) -> Result<u64> {
        let input = decision::Input {
            text,
            ticket: None,
            target,
            selection: None,
            intent,
            action: None,
        };
        self.port.admit(&self.ingress, input, None, false)
    }
    pub fn send(
        &self,
        target: &PresentedTarget,
        draft_revision: u64,
        text: Zeroizing<String>,
    ) -> Result<SendRef> {
        self.send_value(target, draft_revision, text, None)
    }

    pub fn send_value(&self, target: &PresentedTarget, draft_revision: u64, text: Zeroizing<String>,
        reply: Option<kilogram_protocol::replies_v1::CapturedTarget>) -> Result<SendRef> {
        self.scope(&target.offer.scope)?;
        ensure!(
            target.frame != 0 && self.ui.prompts.selection.is_current(&target.offer.target),
            "Переписка не показана; текст остался в черновике"
        );
        ensure!(
            kilogram_first_dialog::send_intent::valid_text(&text),
            "Пустое сообщение или больше4096 байт"
        );
        if let Some(reply) = reply {
            ensure!(!text.trim().is_empty() && text.len() <= kilogram_protocol::replies_v1::MAX_TEXT,
                "Ответ пустой или больше3840 байт");
            reply.reference().check()?;
        }
        // A live account always installs its composer before Ready. The
        // test-only in-memory Port has no account/IO service and remains a
        // scoped presenter model, never a production protection fallback.
        let capture = if self
            .port
            .composers
            .try_lock()
            .map_err(|_| anyhow::anyhow!("Draft ownership busy"))?
            .is_some()
        {
            Some(self.capture_draft(&target.offer.target.binding, draft_revision, &text, reply)?)
        } else {
            ensure!(reply.is_none(), "Хранилище исходного ответа недоступно");
            None
        };
        let mut request = [0; 16];
        getrandom::fill(&mut request).map_err(|e| anyhow::anyhow!("Request ID: {e}"))?;
        let original_text = Arc::new(text);
        let input = decision::Input {
            text: original_text.as_str().to_owned(),
            ticket: None,
            target: Some(target.offer.target.clone()),
            selection: None,
            intent: decision::Intent::Message { request },
            action: None,
        };
        let action = self.port.admit(
            &self.ingress,
            input,
            Some((draft_revision, capture.clone())),
            false,
        )?;
        Ok(SendRef {
            scope: self.port.scope.clone(),
            target: target.offer.target.clone(),
            request,
            action,
            draft_revision,
            original_text,
            capture,
        })
    }
    pub fn decide(&self, shown: &PresentedDecision, decision: Decision) -> Result<u64> {
        self.scope(&shown.offer.scope)?;
        ensure!(shown.frame != 0, "Decision not displayed");
        let intent = match (&shown.offer.ticket.subject, decision) {
            (decision::Subject::Renewal(_), Decision::Accept) => decision::Intent::RenewAccept,
            (decision::Subject::Renewal(_), Decision::Decline) => decision::Intent::RenewDecline,
            (decision::Subject::Confirmation { command, .. }, Decision::Accept)
                if command == "/saved" =>
            {
                decision::Intent::Saved
            }
            (decision::Subject::Confirmation { .. }, Decision::Accept) => decision::Intent::Accept,
            (_, Decision::Decline) => decision::Intent::Decline,
        };
        let input = self.ui.prompts.captured(
            &shown.offer.ticket,
            intent,
            self.ui.prompts.selection.capture(),
            0,
        )?;
        self.port.admit(
            &self.ingress,
            input,
            None,
            self.port.confirming.load(Ordering::Acquire),
        )
    }
    pub fn renew(&self, target: &PresentedTarget) -> Result<u64> {
        self.scope(&target.offer.scope)?;
        ensure!(
            self.ui.prompts.selection.is_current(&target.offer.target),
            "Переписка изменилась"
        );
        self.submit(
            decision::Intent::Renew,
            Some(target.offer.target.clone()),
            String::new(),
        )
    }

    pub fn scoped_upgrade(&self, target: &PresentedTarget, action: ScopedUpgradeAction) -> Result<u64> {
        self.scope(&target.offer.scope)?;
        ensure!(self.ui.prompts.selection.is_current(&target.offer.target), "Переписка изменилась");
        self.submit(decision::Intent::ScopedUpgrade(action), Some(target.offer.target.clone()), String::new())
    }

    pub fn scoped_invite(&self, action: ScopedInviteAction) -> Result<u64> {
        ensure!(self.view().is_some_and(|view| view.lifecycle == Lifecycle::Ready && view.scoped_available),
            "Контекстные приглашения ещё недоступны");
        self.submit(decision::Intent::ScopedInvite(action), None, String::new())
    }

    pub fn scoped_advance(&self, target: &PresentedTarget, action: ScopedAdvanceAction) -> Result<u64> {
        self.scope(&target.offer.scope)?;
        ensure!(self.ui.prompts.selection.is_current(&target.offer.target), "Переписка изменилась");
        self.submit(decision::Intent::ScopedAdvance(action), Some(target.offer.target.clone()), String::new())
    }

    pub fn scoped_recovery(&self, operation: crate::peer_app::ScopedRecoveryOperation, passphrase: Zeroizing<String>) -> Result<u64> {
        ensure!(self.view().is_some_and(|view| view.lifecycle == Lifecycle::Ready && view.scoped_available),
            "Контекстная идентичность ещё недоступна");
        self.submit(decision::Intent::ScopedRecovery(operation, passphrase), None, String::new())
    }

    pub fn recovery_discovery(&self, expected: u64, enabled: bool) -> Result<u64> {
        self.set_recovery_discovery(expected, enabled, None)
    }

    pub fn recovery_propose(
        &self, scope: kilogram_state::indexed_dialog::RecoveryScope, expected: u64,
    ) -> Result<u64> {
        ensure!(self.view().is_some_and(|view| view.lifecycle == Lifecycle::Ready
            && view.recovery_discovery.is_some_and(|current| current.generation == expected
                && current.contacts.iter().any(|entry| entry.scope == scope && entry.may_propose))),
            "Подготовленная связь изменилась");
        self.submit(decision::Intent::RecoveryPropose { scope, expected }, None, String::new())
    }

    pub fn recovery_refuse(&self, scope: kilogram_state::indexed_dialog::RecoveryScope, expected: u64, displayed: String) -> Result<u64> {
        self.scope(&self.port.scope)?;
        self.submit(decision::Intent::RecoveryRefuse { scope, expected, displayed }, None, String::new())
    }

    pub fn recovery_review(
        &self, scope: kilogram_state::indexed_dialog::RecoveryScope, expected: u64, displayed: String,
    ) -> Result<u64> {
        ensure!(self.view().is_some_and(|view| view.lifecycle == Lifecycle::Ready
            && view.recovery_discovery.is_some_and(|current| current.generation == expected
                && current.contacts.iter().any(|entry| entry.scope == scope && entry.propose_review.as_ref() == Some(&displayed)))),
            "Показанная смена устройства изменилась");
        self.submit(decision::Intent::RecoveryReview { scope, expected, displayed }, None, String::new())
    }

    pub fn recovery_final(
        &self,
        scope: kilogram_state::indexed_dialog::RecoveryScope,
        expected: u64,
        displayed: String,
    ) -> Result<u64> {
        self.submit(decision::Intent::RecoveryFinal { scope, expected, displayed }, None, String::new())
    }

    pub fn recovery_prepare(
        &self,
        target: kilogram_runtime_ipc::account3::ContextRef3,
        request: kilogram_runtime_ipc::account3::RecoveryPrepareAction,
    ) -> Result<u64> {
        use kilogram_runtime_ipc::account3::RecoveryPrepareAction as Prepare;
        ensure!(self.view().is_some_and(|view| view.lifecycle == Lifecycle::Ready
            && view.recovery_discovery.is_some_and(|current| current.preparations.iter().any(|entry| {
                entry.target == target && match &request {
                    Prepare::Allow { previous } => !entry.ready
                        && &entry.permission == previous
                        && (previous.is_none() || entry.expired || entry.renew_after_replacement),
                    Prepare::Approve { displayed } => entry.displayed.as_ref() == Some(displayed),
                    Prepare::Cancel { permission } => entry.can_cancel
                        && entry.permission.as_ref() == Some(permission),
                }
            }))), "Подготовка для этой переписки изменилась");
        self.submit(decision::Intent::RecoveryPrepare { target, request }, None, String::new())
    }

    pub fn recovery_replace_room(
        &self, expected: u64, scope: kilogram_state::indexed_dialog::RecoveryScope,
        request: crate::peer_app::RoomReplacementChoice,
    ) -> Result<u64> {
        ensure!(self.view().is_some_and(|view| view.lifecycle == Lifecycle::Ready
            && view.recovery_discovery.is_some_and(|current| current.generation == expected
                && current.room_replacements.iter().any(|entry| entry.scope == scope && entry.choice.as_ref() == Some(&request)))),
            "Выбранное восстановление комнаты изменилось");
        self.submit(decision::Intent::RecoveryReplaceRoom { scope, expected, request }, None, String::new())
    }

    pub fn recovery_prepare_room(&self, room: String, request: crate::peer_app::RoomPreparationAction) -> Result<u64> {
        use crate::peer_app::RoomPreparationAction as Choice;
        ensure!(self.view().is_some_and(|view| view.lifecycle == Lifecycle::Ready
            && view.recovery_discovery.is_some_and(|current| current.rooms.iter().any(|entry| {
                entry.room == room && match &request {
                    Choice::Listen { head, previous, .. } => entry.legacy.is_none()
                        && &entry.head == head && &entry.listener == previous,
                    Choice::Prepare { head, holder, .. } => entry.creator && entry.policy.is_none()
                        && &entry.head == head && entry.holders.iter().any(|choice| &choice.leaf == holder),
                    Choice::Approve { displayed } => entry.listener.is_some()
                        && entry.policy.as_ref().and_then(|policy| policy.displayed.as_ref()) == Some(displayed),
                    Choice::Legacy { head, generation, selected } => current.generation == *generation
                        && entry.head == *head
                        && entry.legacy.as_ref().is_some_and(|legacy| legacy.actions.contains(selected)),
                }
            }))), "Подготовка для этой комнаты изменилась");
        self.submit(decision::Intent::RecoveryPrepareRoom { room, request }, None, String::new())
    }

    pub fn recovery_contact_permission(
        &self, expected: u64, enabled: bool, scope: kilogram_state::indexed_dialog::RecoveryScope,
    ) -> Result<u64> {
        self.set_recovery_discovery(expected, enabled, Some(scope))
    }

    fn set_recovery_discovery(
        &self, expected: u64, enabled: bool, scope: Option<kilogram_state::indexed_dialog::RecoveryScope>,
    ) -> Result<u64> {
        ensure!(self.view().is_some_and(|view| view.lifecycle == Lifecycle::Ready
            && view.recovery_discovery.is_some_and(|current| current.generation == expected
                && scope.is_none_or(|target| current.contacts.iter().any(|entry| entry.scope == target)
                    || current.rooms.iter().any(|entry| entry.policy.as_ref().is_some_and(|policy| policy.scope == Some(target)))
                    || current.room_replacements.iter().any(|entry| entry.scope == target && entry.show_permission)))),
            "Настройка сетевого поиска изменилась");
        self.submit(decision::Intent::RecoveryDiscovery { expected, enabled, scope }, None, String::new())
    }

    pub fn disclosure_choices(&self) -> Result<Vec<ScopedDisclosureChoice>> {
        use crate::ordered_dialog::runtime2::scoped_disclosure::Selector;
        let view = self.view().context("Контакты обновляются")?;
        let mut choices = Vec::new();
        for contact in view.contacts {
            let Some(current) = contact.conversations.first()
                .filter(|entry| entry.scoped && entry.queue_ready && !entry.previous)
            else { continue; };
            choices.push(ScopedDisclosureChoice {
                label: contact.label,
                id: current.choice.key(),
                scope: self.port.scope.clone(),
                selector: Selector::Direct { target: current.choice.choice.binding.context },
            });
        }
        if let Some(rooms) = self.groups() {
            for room in rooms.groups.into_iter().filter(|entry| entry.scoped && entry.phase == GroupPhase::Active) {
                let Some(member) = room.members.iter().find(|member| member.local) else { continue; };
                choices.push(ScopedDisclosureChoice {
                    label: room.title,
                    id: room.id.clone(),
                    scope: self.port.scope.clone(),
                    selector: Selector::Room { room: kilogram_runtime_ipc::ordered2::id(&room.id)?,
                        head: room.head, leaf: kilogram_runtime_ipc::ordered2::id(&member.id)? },
                });
            }
        }
        Ok(choices)
    }

    pub fn disclose_identity(&self, target: &PresentedTarget, action: ScopedDisclosureAction) -> Result<u64> {
        self.scope(&target.offer.scope)?;
        ensure!(self.ui.prompts.selection.is_current(&target.offer.target), "Переписка изменилась");
        if let ScopedDisclosureAction::Preview(choices) | ScopedDisclosureAction::Send { choices, .. } = &action {
            ensure!(choices[0].id != choices[1].id, "Выберите два разных удостоверения");
            let current = self.disclosure_choices()?;
            for choice in choices {
                self.scope(&choice.scope)?;
                ensure!(current.iter().any(|entry| entry.selector == choice.selector), "Выбранное удостоверение изменилось");
            }
        }
        self.submit(decision::Intent::ScopedDisclosure(action), Some(target.offer.target.clone()), String::new())
    }
    pub fn inspect_send(&self, original: &SendRef, retry: bool) -> Result<u64> {
        self.scope(&original.scope)?;
        let input = decision::Input {
            text: original.original_text().to_owned(),
            ticket: None,
            target: Some(original.target.clone()),
            selection: None,
            intent: decision::Intent::Request {
                request: original.request,
                retry,
            },
            action: None,
        };
        self.port.admit(
            &self.ingress,
            input,
            Some((original.draft_revision, original.capture.clone())),
            false,
        )
    }
    pub fn history(&self, choice: &ChoiceRef, more: Option<&PageRef>) -> Result<()> {
        self.scope(&choice.scope)?;
        let context = choice.key();
        let cursor = if let Some(page) = more {
            self.scope(&page.scope)?;
            ensure!(page.context == context, "Страница другой переписки");
            Some(page.cursor.clone())
        } else {
            None
        };
        let sender = self
            .port
            .reads
            .try_lock()
            .map_err(|_| anyhow::anyhow!("History lane busy"))?
            .as_ref()
            .context("История ещё открывается")?
            .clone();
        let mut s = self
            .port
            .state
            .try_lock()
            .map_err(|_| anyhow::anyhow!("History lane busy"))?;
        ensure!(
            !s.queries.contains_key(&context) && s.queries.len() < 8,
            "История ещё загружается"
        );
        let id = Port::allocate(&mut s)?;
        s.queries.insert(context.clone(), id);
        let result = sender
            .try_send(Read {
                id,
                target: choice.choice.binding.clone(),
                task: ReadTask::History { cursor },
            })
            .map_err(|e| anyhow::anyhow!("History not queued: {e}"));
        if result.is_err() {
            s.queries.remove(&context);
        }
        result
    }
    /// False leaves the exact batch available for acknowledgment on the next frame.
    pub fn acknowledge_history(&self, batch: &HistoryBatch) -> Result<bool> {
        ensure!(
            Arc::ptr_eq(&batch.scope, &self.port.scope),
            "History window mismatch"
        );
        self.port.try_update_view(|s| {
            if s.view
                .history
                .iter()
                .any(|b| b.id == batch.id && b.context == batch.context)
            {
                s.view.history.retain(|b| b.id != batch.id);
                if batch.background {
                    s.applied
                        .insert(batch.context.clone(), batch.fingerprint.clone());
                } else {
                    s.queries.remove(&batch.context);
                }
            }
        })
    }
    /// False leaves the exact receipt available for acknowledgment on the next frame.
    pub fn acknowledge_receipt(&self, receipt: &ActionReceipt) -> Result<bool> {
        ensure!(
            Arc::ptr_eq(&receipt.scope, &self.port.scope),
            "Receipt belongs to another window"
        );
        let id = receipt.id;
        self.port.try_update_view(|s| {
            if s.view.receipts.iter().any(|r| r.id == id && r.completed) {
                s.view.receipts.retain(|r| r.id != id);
                s.send_refs.remove(&id);
            }
        })
    }
    pub fn begin_close(&self) {
        self.ingress.stop_out_of_band();
        self.port.create.1.notify_all();
        if let Ok(mut secret) = self.port.secret.try_lock() {
            secret.take();
        }
        let _ = self.port.try_update(|s| {
            s.view.lifecycle = Lifecycle::Closing;
            s.view.selected = None;
            s.view.decision = None;
        });
    }
    /// Caller has shown and received the explicit unsaved-close choice. Normal
    /// close, EOF and qualification Close never select this policy implicitly.
    pub fn begin_close_without_draft_guarantee(&self) {
        self.port
            .abandon_unsaved_drafts
            .store(true, Ordering::Release);
        self.begin_close();
    }
    pub fn poll_closed(&mut self) -> Option<CloseReport> {
        if self.finished {
            return self.final_report.clone();
        }
        if self.joined.is_none() && self.worker.as_ref().is_some_and(JoinHandle::is_finished) {
            if let Some(worker) = self.worker.take() {
                self.joined = Some(match worker.join() {
                    Ok(result) => result,
                    Err(_) => {
                        self.panicked = true;
                        Err(anyhow::anyhow!("Account worker panicked"))
                    }
                });
                self.drain_started = Some(std::time::Instant::now());
            }
        }
        self.joined.as_ref()?;
        let empty = self.job.release_if_empty();
        if matches!(empty, Ok(false))
            && self
                .drain_started
                .is_some_and(|t| t.elapsed() < Duration::from_secs(2))
        {
            return None;
        }
        let empty_ok = matches!(empty, Ok(true));
        let mut report = self
            .port
            .state
            .try_lock()
            .ok()?
            .view
            .close
            .clone()
            .unwrap_or(CloseReport {
                owner_started: false,
                primary: None,
                cleanup: None,
                graceful: false,
                forced: false,
                reaped: false,
                eof: false,
                empty_owned_job: false,
                worker_joined: false,
                lease_released: false,
                helper_cleanup_confirmed: false,
            });
        report.primary = self
            .joined
            .as_ref()
            .and_then(|r| r.as_ref().err())
            .map(|e| format!("{e:#}"));
        let cancelled = self
            .joined
            .as_ref()
            .and_then(|r| r.as_ref().err())
            .is_some_and(|e| {
                e.is::<UserClosed>()
                    || e.downcast_ref::<helper::HelperError>()
                        == Some(&helper::HelperError::Cancelled)
            });
        if cancelled
            && empty_ok
            && (!report.owner_started
                || report.graceful
                    && !report.forced
                    && report.reaped
                    && report.eof
                    && report.helper_cleanup_confirmed)
        {
            report.primary = None;
        }
        if !empty_ok {
            report.cleanup = Some("Закрытие собственных дочерних процессов не подтверждено".into());
        }
        if report.owner_started
            && (!report.graceful
                || report.forced
                || !report.reaped
                || !report.eof
                || !report.helper_cleanup_confirmed)
        {
            report.cleanup = Some("Завершение runtime не подтверждено как обычное".into());
        }
        report.empty_owned_job = empty_ok;
        report.worker_joined = true;
        report.lease_released = empty_ok && !self.panicked;
        if self.panicked {
            report.cleanup =
                Some("После ошибки worker освобождение всех ссылок владения не доказано".into());
        }
        self.finished = true;
        self.final_report = Some(report.clone());
        let _ = self.port.try_update(|s| {
            s.view.lifecycle = if report.clean() {
                Lifecycle::Closed
            } else {
                Lifecycle::Failed
            };
            s.view.problem = report.primary.clone().or_else(|| report.cleanup.clone());
            s.view.close = Some(report.clone());
        });
        Some(report)
    }
}
impl Drop for AppHandle {
    fn drop(&mut self) {
        if !self.finished {
            self.begin_close();
        } /* No UI-thread join/kill. Shell Job remains armed for abnormal process exit. */
    }
}
