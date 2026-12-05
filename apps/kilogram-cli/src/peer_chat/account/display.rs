use super::super::decision::selection::{Binding, Target};
use super::*;
use kilogram_first_dialog::account::ScopedDirectContact;
use kilogram_first_dialog::send_recovery::RequestOperation;

fn id(s: &str) -> Result<[u8; 32]> {
    kilogram_runtime_ipc::ordered2::id(s)
}
fn error(ui: &Ui, code: &str, text: &str) {
    ui.emit(
        "operation_error",
        text,
        json!({"code":code,"accepted":false,"queue_admission":false}),
    );
}
fn help(ui: &Ui) {
    ui.readonly("/help");
}
fn endpoint(host: &Host) -> Result<Endpoint> {
    host.endpoint
        .lock()
        .map_err(|_| anyhow::anyhow!("Account endpoint"))?
        .clone()
        .context("Сетевой запуск ещё не завершён; повторите /add после восстановления сети")
}

pub(super) fn emit_invitation(host: &Host, id: &str, pair: &Pair, ep: &Endpoint) -> Result<()> {
    let l = pair.local.lock().map_err(|_| anyhow::anyhow!("Contact"))?;
    // Reopening an unresolved invitation uses the same durable capability and
    // signed subject. Only the current transport address is refreshed.
    if l.state.peer.is_some() || l.state.initiator {
        return Ok(());
    }
    let link = Invitation {
        version: 1,
        address: ep.addr(),
        token: l.state.token.clone(),
        digest: pair.invitation_digest.clone(),
        relay: l.state.relay.clone(),
    }
    .encode()?;
    host.ui.emit(
        "invitation",
        &link,
        json!({"invitation":link,"label":pair.label,"relationship":id}),
    );
    Ok(())
}

fn parse_add(command: &str) -> Result<(Option<String>, Option<String>)> {
    let tail = command.strip_prefix("/add").context("Add command")?.trim();
    let mut parts = tail.split_whitespace();
    let first = parts.next();
    let second = parts.next();
    ensure!(parts.next().is_none(), "/add [имя] [приглашение]");
    match (first, second) {
        (None, None) => Ok((None, None)),
        (Some(link), None) if link.starts_with("kilogram://") => Ok((None, Some(link.into()))),
        (Some(label), link) => {
            ensure!(
                !label.contains('/')
                    && label.len() <= 120
                    && label.chars().count() <= 64
                    && !label.chars().any(char::is_control),
                "Имя контакта: одно слово без /, до64 символов и120 байт"
            );
            Ok((Some(label.into()), link.map(str::to_owned)))
        }
        _ => bail!("/add [имя] [приглашение]"),
    }
}
async fn add(host: &Arc<Host>, command: &str) -> Result<()> {
    let (label, link) = parse_add(command)?;
    add_contact(host, label, link).await
}
pub(super) async fn add_contact(
    host: &Arc<Host>,
    label: Option<String>,
    link: Option<String>,
) -> Result<()> {
    if let Some(label) = &label {
        ensure!(
            !label.is_empty()
                && label.len() <= 120
                && label.chars().count() <= 64
                && !label.contains('/')
                && !label.chars().any(char::is_control),
            "Invalid contact label"
        );
    }
    let invite = link.as_deref().map(Invitation::decode).transpose()?;
    if let Some(invite) = &invite {
        for (_, pair) in host.snapshot()? {
            let l = pair
                .local
                .lock()
                .map_err(|_| anyhow::anyhow!("Contact unavailable"))?;
            ensure!(
                !same_token(&invite.token, &l.state.token),
                "Приглашение повторяет capability сохранённого контакта"
            );
        }
    }
    let relay = host.doc.route.relay.as_deref().context("Account relay")?;
    ensure!(
        invite.as_ref().is_none_or(|i| i.relay == relay),
        "Приглашение использует другой relay. Контакт не добавлен"
    );
    let catalogue = host.client.command(json!({"op":"catalogue"})).await?;
    let pairs = catalogue["pairs"].as_array().context("Catalogue")?;
    ensure!(
        pairs.len() < 4,
        "Сохранено четыре контакта — предел этой версии"
    );
    ensure!(
        !pairs
            .iter()
            .any(|p| p["active"] == false && p["irreversible"] == false),
        "Сначала завершите или отмените текущее приглашение"
    );
    let label = label.unwrap_or_else(|| format!("Контакт{}", pairs.len() + 1));
    ensure!(
        !pairs.iter().any(|p| p["label"] == label),
        "Такое имя уже есть; выберите другое"
    );
    let ep = endpoint(host)?;
    let artifact = if let Some(invite) = &invite {
        trace("invitation-exchange-begin");
        let permit = host
            .ui
            .network(async { host.permits.outgoing().await })
            .await?;
        let h = host.clone();
        let ep = ep.clone();
        let address = invite.address.clone();
        let token = invite.token.clone();
        let public = tokio::spawn(async move {
            let _permit = permit;
            h.ui.network(exchange(&ep, address, token, None, h.policy, &h.ui))
                .await
        })
        .await??;
        trace("invitation-exchange-complete");
        let artifact = public.artifact;
        let digest = invite.digest.clone();
        let artifact = tokio::task::spawn_blocking(move || -> Result<Artifact> {
            ensure!(
                artifact.kind == Kind::Invite && hash(&artifact.encode()?) == digest,
                "Приглашение изменилось или уже использовано"
            );
            artifact.validate()?;
            Ok(artifact)
        })
        .await??;
        trace("invitation-artifact-verified");
        let ui = host.ui.clone();
        let account = artifact.sender.account;
        tokio::task::spawn_blocking(move || {
            ui.confirm(
                &format!("Добавить аккаунт {account}? Сверьте собеседника по доверенному каналу."),
                "/accept",
            )
        })
        .await??;
        Some(artifact)
    } else {
        None
    };
    host.ui.check_open()?;
    let (invitation, contexts, peer, joined) = if let Some(artifact) = &artifact {
        (
            artifact.invitation.clone(),
            artifact.contexts.clone(),
            Some(artifact.sender.clone()),
            true,
        )
    } else {
        (
            artifact::id()?,
            [artifact::id()?, artifact::id()?],
            None,
            false,
        )
    };
    let relationship = kilogram_first_dialog::account::relationship(&invitation, &contexts)?;
    let home = host.doc.home.join("contacts").join(&relationship);
    kilogram_first_dialog::account::public_path(&host.doc.home, &host.doc.public, &home)?;
    let record = model::Record {
        version: 1,
        local_id: host.doc.public.claim.clone(),
        invitation,
        contexts: contexts.clone(),
        workspace: host.doc.public.workspace_dir.clone(),
        peer,
        joined,
        acknowledged: true,
        public: Some(host.doc.public.pair(contexts.clone())?),
        consent: None,
        renewal: None,
        connection: None,
    };
    let state = PeerNetwork {
        version: 2,
        initiator: invite.is_some(),
        token: invite
            .as_ref()
            .map_or_else(artifact::id, |i| Ok(i.token.clone()))?,
        relay: relay.into(),
        peer: invite.as_ref().map(|i| i.address.id.to_string()),
        peer_address: invite.as_ref().map(|i| i.address.clone()),
        diagnostic_relay_only: host.policy == RoutePolicy::RelayOnly,
    };
    let pair = PairRecord {
        version: 1,
        relationship: relationship.clone(),
        label: label.clone(),
        home: home.clone(),
        record,
        approved: false,
        sealed_network: account_network::seal_pair(
            &host.doc.public,
            &relationship,
            &contexts,
            &state,
        )?,
    };
    trace("pair-validation-begin");
    let checking = pair.clone();
    let doc = host.doc.clone();
    tokio::task::spawn_blocking(move || checking.validate(&doc.home, &doc.public)).await??;
    trace("pair-validation-complete");
    let pair = persist_pair(
        host,
        pair,
        catalogue["generation"]
            .as_u64()
            .context("Catalogue generation")?,
    )
    .await?;
    if joined {
        // The just displayed exact invitation was explicitly accepted above.
        // A failure here leaves this durable, unapproved pair visible; reopen
        // restores its exact subject with a NEW explicit decision ticket.
        let p = pair.clone();
        let h = host.clone();
        tokio::task::spawn_blocking(move || -> Result<()> {
            let _signer = h.signer.lock().map_err(|_| anyhow::anyhow!("Signer"))?;
            let mut l = p.local.lock().map_err(|_| anyhow::anyhow!("Contact"))?;
            l.account_store
                .as_ref()
                .context("Scoped store")?
                .approve(&l.setup.as_ref().context("Setup")?.record)?;
            l.account_approved = Some(true);
            l.approval = None;
            Ok(())
        })
        .await??;
    }
    if !joined {
        emit_invitation(host, &relationship, &pair, &ep)?;
    }
    host.ui.emit("contact_added",&format!("{label}: контакт добавлен. Ожидаю завершение защищённого обмена."),json!({"relationship":relationship,"label":label,"account":host.doc.public.account_id.to_string(),"device":host.doc.public.device_id.to_string(),"new_identity":false}));
    Ok(())
}

pub(super) async fn persist_pair(
    host: &Arc<Host>,
    pair: PairRecord,
    generation: u64,
) -> Result<Arc<Pair>> {
    let relationship = pair.relationship.clone();
    let home = pair.home.clone();
    // Reserve in the canonical DB before creating local public ceremony files.
    let client = host.client.clone();
    register_pair_with(host, &pair, generation, move |command| {
        let client = client.clone();
        async move { client.command(command).await }
    })
    .await?;
    trace("pair-registered");
    std::fs::create_dir_all(&home)?;
    kilogram_first_dialog::account::public_path(&host.doc.home, &host.doc.public, &home)?;
    let work = host.clone();
    let rel = relationship.clone();
    let pair = tokio::task::spawn_blocking(move || work.load_pair(&rel)).await??;
    trace("pair-loaded");
    host.pairs
        .lock()
        .map_err(|_| anyhow::anyhow!("Catalogue"))?
        .insert(relationship.clone(), pair.clone());
    host.changes.notify_one();
    Ok(pair)
}
/// Only an exact authenticated no-commit StaleGeneration refusal permits a
/// bounded CAS retry. The logical operation, pair, token and contexts stay fixed.
/// Unknown replies can succeed only by exact full-pair readback, never retry.
pub(super) async fn register_pair_with<F, Fut>(
    host: &Arc<Host>,
    pair: &PairRecord,
    mut generation: u64,
    mut send: F,
) -> Result<()>
where
    F: FnMut(Value) -> Fut,
    Fut: std::future::Future<Output = Result<Value>>,
{
    let operation = artifact::id()?;
    let initial = host.client.command(json!({"op":"catalogue"})).await?;
    let incarnation = initial["incarnation"]
        .as_str()
        .context("Registration incarnation")?
        .to_owned();
    let deadline = std::time::Instant::now() + Duration::from_secs(2);
    for attempt in 0..3 {
        host.ui.check_open()?;
        ensure!(
            std::time::Instant::now() < deadline,
            "Registration retry deadline; preserve operation"
        );
        let result=send(json!({"op":"register","operation":operation,"expected_generation":generation,"pair":pair})).await;
        let Err(primary) = result else {
            return Ok(());
        };
        if host
            .client
            .pair_bytes(&pair.relationship)
            .await
            .is_ok_and(|raw| {
                serde_json::from_slice::<PairRecord>(&raw).is_ok_and(|actual| actual == *pair)
            })
        {
            return Ok(());
        }
        let known_stale = primary
            .downcast_ref::<kilogram_runtime_ipc::account3::AccountCommandRefusal>()
            .is_some_and(|r| r.stale_generation());
        if !known_stale || attempt == 2 || std::time::Instant::now() >= deadline {
            return Err(primary.context(
                "Контакт не сохранён или исход не подтверждён; исходная операция не заменена",
            ));
        }
        let fresh = host.client.command(json!({"op":"catalogue"})).await?;
        let pairs = fresh["pairs"]
            .as_array()
            .context("Registration catalogue")?;
        let next = fresh["generation"]
            .as_u64()
            .context("Registration generation")?;
        ensure!(
            fresh["account"] == host.doc.public.account_id.to_string()
                && fresh["device"] == host.doc.public.device_id.to_string()
                && fresh["incarnation"] == incarnation
                && next > generation,
            "Registration owner/generation changed unexpectedly; preserve operation"
        );
        ensure!(
            pairs.len() < 4
                && !pairs.iter().any(|p| p["relationship"] == pair.relationship
                    || p["label"] == pair.label
                    || p["active"] == false && p["irreversible"] == false),
            "Каталог изменился; сначала проверьте текущее приглашение. Исходная операция не заменена"
        );
        generation = next;
    }
    anyhow::bail!("Registration attempt bound")
}
async fn cancel_add(host: &Arc<Host>, label: &str) -> Result<()> {
    let pairs = host.snapshot()?;
    let (id, pair) = pairs
        .iter()
        .find(|(_, p)| p.label == label)
        .context("Нет такого незавершённого контакта")?;
    let h = host.clone();
    let id = id.clone();
    let pair = pair.clone();
    tokio::task::spawn_blocking(move ||->Result<()> {
        let _signer=h.signer.lock().map_err(|_|anyhow::anyhow!("Signer"))?;
        let l=pair.local.lock().map_err(|_|anyhow::anyhow!("Contact"))?;
        h.helper_outcome(&l)?;
        let raw=h.client.blocking_pair(&id)?;
        h.client.blocking(json!({"op":"cancel","relationship":id,"expected_hash":hash(&raw),"operation":artifact::id()?}))?;
        h.pairs.lock().map_err(|_|anyhow::anyhow!("Catalogue"))?.remove(&id);
        Ok(())
    }).await??;
    host.ui.emit(
        "contact_cancelled",
        "Неподписанное приглашение отменено. Аккаунт и прежние переписки сохранены.",
        Value::Null,
    );
    Ok(())
}
pub(super) fn cancel_bound(
    host: &Host,
    pair: &Pair,
    relationship: &str,
    metadata: &str,
    operation: &str,
) -> Result<()> {
    let _signer = host.signer.lock().map_err(|_| anyhow::anyhow!("Signer"))?;
    let l = pair.local.lock().map_err(|_| anyhow::anyhow!("Contact"))?;
    host.ui.check_open()?;
    host.helper_outcome(&l)?;
    ensure!(
        l.account_approved == Some(false),
        "Подтверждённый контакт не отменяется этой кнопкой"
    );
    let raw = host.client.blocking_pair(relationship)?;
    ensure!(
        hash(&raw) == metadata,
        "Приглашение изменилось; требуется новое действие"
    );
    host.ui.check_open()?;
    host.client.blocking(json!({"op":"cancel","relationship":relationship,"expected_hash":metadata,"operation":operation}))?;
    host.pairs
        .lock()
        .map_err(|_| anyhow::anyhow!("Catalogue"))?
        .remove(relationship);
    host.changes.notify_one();
    host.ui.emit(
        "contact_cancelled",
        "Неподписанное приглашение отменено. Прежние переписки сохранены.",
        Value::Null,
    );
    Ok(())
}

pub(super) fn choices(catalogue: &Value) -> Result<BTreeMap<String, Binding>> {
    let account = id(catalogue["account"].as_str().context("Account")?)?;
    let incarnation = id(catalogue["incarnation"].as_str().context("Incarnation")?)?;
    let mut choices = BTreeMap::new();
    let pairs = catalogue["pairs"].as_array().context("Catalogue")?;
    let scoped = scoped_contacts(catalogue)?;
    for pair in pairs {
        if pair["peer"].is_null() {
            continue;
        }
        let peer = &pair["peer"];
        let label = pair["label"].as_str().context("Label")?;
        let relationship = pair["relationship"].as_str().context("Relationship")?;
        let rel = id(relationship)?;
        let label = if scoped.iter().any(|contact| contact.relationship == relationship) {
            format!("{label}/прежняя")
        } else {
            label.to_owned()
        };
        for (slot, ctx) in pair["contexts"]
            .as_array()
            .context("Contexts")?
            .iter()
            .enumerate()
        {
            let binding = Binding {
                account,
                incarnation,
                context: kilogram_state::indexed_dialog::contacts::ContextRef {
                    relationship: rel,
                    context: id(ctx.as_str().context("Context")?)?,
                },
                peer_account: id(peer["account"].as_str().context("Peer")?)?,
                peer_device: id(peer["device"].as_str().context("Peer device")?)?,
                peer_certificate: id(peer["certificate"].as_str().context("Peer certificate")?)?,
            };
            let name = if slot == 0 {
                label.clone()
            } else {
                format!("{label}/2")
            };
            ensure!(
                choices.insert(name, binding).is_none(),
                "Ambiguous conversation label"
            );
        }
    }
    for contact in scoped {
        let fallback = format!("Контакт {}", &contact.peer_authority[..8]);
        let label = pairs.iter().find(|pair| pair["relationship"] == contact.relationship)
            .and_then(|pair| pair["label"].as_str())
            .or_else(|| catalogue["scoped_pairs"].as_array()?.iter().find(|pair| pair["relationship"] == contact.relationship)?["label"].as_str())
            .unwrap_or(&fallback);
        for (slot, context) in contact.contexts.iter().enumerate() {
            let binding = Binding {
                account, incarnation,
                context: kilogram_state::indexed_dialog::contacts::ContextRef {
                    relationship: id(&contact.relationship)?, context: id(context)?,
                },
                peer_account: id(&contact.peer_authority)?, peer_device: id(&contact.peer_device)?,
                peer_certificate: id(&contact.peer_certificate)?,
            };
            let name = if slot == 0 { label.to_owned() } else { format!("{label}/2") };
            ensure!(choices.insert(name, binding).is_none(), "Ambiguous scoped conversation label");
        }
    }
    Ok(choices)
}

pub(super) fn scoped_contacts(catalogue: &Value) -> Result<Vec<ScopedDirectContact>> {
    let Some(rows) = catalogue["scoped_pairs"].as_array() else { return Ok(Vec::new()); };
    rows.iter().filter(|row| row["ready"] == true).map(|row| {
        let field = |key| -> Result<String> {
            let value = row[key].as_str().context("Scoped contact address")?;
            id(value)?;
            Ok(value.to_owned())
        };
        let contexts: [String; 2] = serde_json::from_value(row["contexts"].clone())?;
        ensure!(contexts[0] != contexts[1], "Scoped contact contexts");
        id(&contexts[0])?;
        id(&contexts[1])?;
        Ok(ScopedDirectContact {
            relationship: field("relationship")?, scope: field("scope")?,
            incarnation: field("incarnation")?, contexts, peer_authority: field("peer")?,
            peer_device: field("peer_device")?, peer_certificate: field("peer_certificate")?,
        })
    }).collect()
}

pub(super) fn scoped_selection(
    host: &Host, target: Option<&Arc<Target>>,
) -> Result<Option<(ScopedDirectContact, usize)>> {
    if !host.scoped_enabled.load(Ordering::Acquire) {
        return Ok(None);
    }
    let Some(target) = target else { return Ok(None); };
    let catalogue = host.catalogue()?;
    scoped_target(host, target, &catalogue)
}

pub(super) fn observed_scoped_send(
    host: &Host, target: Option<&Arc<Target>>,
) -> Result<Option<(ScopedDirectContact, usize)>> {
    let Some(target) = target else { return Ok(None); };
    let status = host.ui.account_status.lock().map_err(|_| anyhow::anyhow!("Account status"))?;
    let Some(catalogue) = status.as_ref() else { return Ok(None); };
    // The view locates the captured conversation. The Owner compares its
    // exact peer certificate at queue admission and enforces current policy.
    scoped_target(host, target, catalogue)
}

fn scoped_target(host: &Host, target: &Arc<Target>, catalogue: &Value) -> Result<Option<(ScopedDirectContact, usize)>> {
    let binding = &target.binding;
    for contact in scoped_contacts(catalogue)? {
        if id(&contact.relationship)? != binding.context.relationship {
            continue;
        }
        let Some(slot) = contact.contexts.iter().position(|context| id(context).ok() == Some(binding.context.context)) else { continue; };
        ensure!(host.ui.prompts.selection.is_current(target)
            && id(&contact.peer_authority)? == binding.peer_account
            && id(&contact.peer_device)? == binding.peer_device
            && id(&contact.peer_certificate)? == binding.peer_certificate,
            "Контекстная переписка изменилась");
        return Ok(Some((contact, slot)));
    }
    Ok(None)
}
pub(super) fn publish(
    host: &Host,
    change: &decision::selection::Change,
    known: &BTreeMap<String, Binding>,
) -> Result<()> {
    let target=host.ui.prompts.selection.publish(change,|binding|{
        let label=known.iter().find(|(_,b)|*b==binding).map(|(name,_)|name.as_str()).unwrap_or("Переписка");
        host.ui.emitted("selected",&format!("Выбрана переписка: {label}."),json!({"label":label,"relationship":artifact::hex(&binding.context.relationship),"context":artifact::hex(&binding.context.context)}))
    })?;
    if let Some(port) = &host.ui.desktop {
        port.selected(target);
    }
    Ok(())
}
pub(super) fn bound(
    host: &Host,
    target: Option<&Arc<Target>>,
    known: &BTreeMap<String, Binding>,
) -> Result<(String, Arc<Pair>, usize)> {
    let binding = &target
        .context("Переписка ещё не выбрана. /chat имя; прежний текст не отправлен")?
        .binding;
    ensure!(
        known.values().any(|b| b == binding),
        "Адресат изменился; текст не отправлен"
    );
    let rel = artifact::hex(&binding.context.relationship);
    let pair = host
        .pairs
        .lock()
        .map_err(|_| anyhow::anyhow!("Catalogue"))?
        .get(&rel)
        .cloned()
        .context("Saved contact")?;
    let l = pair.local.lock().map_err(|_| anyhow::anyhow!("Contact"))?;
    let slot = l
        .public
        .artifact
        .contexts
        .iter()
        .position(|c| id(c).is_ok_and(|c| c == binding.context.context))
        .context("Selected context")?;
    drop(l);
    Ok((rel, pair, slot))
}

pub(super) fn initial_prompt(
    host: &Host,
) -> Result<Option<(Arc<Pair>, EndpointId, Artifact, String)>> {
    initial_matching(host, None, None)
}
fn initial_matching(
    host: &Host,
    relationship: Option<&str>,
    expected: Option<&str>,
) -> Result<Option<(Arc<Pair>, EndpointId, Artifact, String)>> {
    for (id, pair) in host.snapshot()? {
        if relationship.is_some_and(|wanted| wanted != id) {
            continue;
        }
        let Ok(l) = pair.local.try_lock() else {
            continue;
        };
        if let Some((peer, artifact)) = &l.approval {
            let subject = hash(&serde_json::to_vec(&(peer.to_string(), artifact))?);
            if expected.is_some_and(|wanted| wanted != subject) {
                continue;
            }
            return Ok(Some((pair.clone(), *peer, artifact.clone(), subject)));
        }
    }
    Ok(None)
}
pub(super) fn initial_for_input(
    host: &Host,
    input: &decision::Input,
) -> Result<Option<(Arc<Pair>, EndpointId, Artifact, String)>> {
    let subject = input.ticket.as_ref().and_then(|t| match &t.subject {
        decision::Subject::Confirmation { command, subject } if command == "/accept" => {
            Some(subject.as_str())
        }
        _ => None,
    });
    if let Some(subject) = subject {
        initial_matching(host, None, Some(subject))
    } else {
        Ok(None)
    }
}
pub(super) fn show_initial(host: &Host) -> Result<()> {
    show_initial_for(host, None)
}
pub(super) fn show_initial_for(host: &Host, relationship: Option<&str>) -> Result<()> {
    if host
        .ui
        .desktop
        .as_ref()
        .is_some_and(|p| p.confirming.load(Ordering::Acquire))
    {
        return Ok(());
    }
    // Missing membership is conclusive only while the roster is actually read.
    // An old snapshot must not withdraw a successor reinserted under that ID.
    if let Some(port) = &host.ui.desktop
        && let Some(id) = port.initial_relationship()
        && let Ok(pairs) = host.pairs.try_lock()
        && !pairs.contains_key(&id)
    {
        port.contact_setup(&host.ui, &id, None, super::super::desktop::ContactSetup::Unknown);
    }
    let mut published = false;
    for (id, pair) in host.snapshot()? {
        let Ok(local) = pair.local.try_lock() else { continue };
        let Ok(pairs) = host.pairs.try_lock() else { continue };
        if !pairs.get(&id).is_some_and(|current| Arc::ptr_eq(current, &pair)) { continue; }
        // Keep Local held through observation/publication, as apply_initial
        // does. A same-subject technical leg preserves the original ticket;
        // a completed/replaced choice retires only that exact visual offer.
        let subject = local.approval.as_ref().map(|(peer, artifact)|
            serde_json::to_vec(&(peer.to_string(), artifact)).map(|raw| hash(&raw))).transpose()?;
        if let Some(port) = &host.ui.desktop {
            use super::super::desktop::ContactSetup;
            let phase = if subject.is_some() { ContactSetup::Approval }
                else if local.account_approved != Some(true) { ContactSetup::Invitation }
                else if local.ready { ContactSetup::LocalReady }
                else if local.setup.as_ref().and_then(|s| s.record.consent.as_ref())
                    .is_some_and(|s| s.proposal.is_some() || s.final_artifact.is_some()) { ContactSetup::Exchange }
                else { ContactSetup::PeerReply };
            port.contact_setup(&host.ui, &id, subject.as_deref(), phase);
        }
        if !published && relationship.is_none_or(|wanted| wanted == id)
            && let (Some((_, artifact)), Some(subject)) = (&local.approval, subject)
        {
            host.ui.prompts.publish_confirmation("/accept",&subject,||host.ui.emitted("confirm",
                &format!("{}: разрешить переписку с аккаунтом {}? Сверьте identity. /accept — подтвердить.",pair.label,artifact.sender.account),json!({"command":"/accept","label":pair.label,"relationship":id})))?;
            published = true;
        }
    }
    Ok(())
}
pub(super) fn approve(host: &Host, input: &decision::Input) -> Result<()> {
    approve_action(host, input, || Ok(()))
}
pub(super) fn approve_action(
    host: &Host,
    input: &decision::Input,
    after_save: impl FnOnce() -> Result<()>,
) -> Result<()> {
    let (pair, _, _, _) =
        initial_for_input(host, input)?.context("Сейчас нет показанного запроса")?;
    approve_bound(host, input, &pair, after_save)
}
// The GUI resolves the exact pair before scheduling its blocking action. A
// second try_lock-based catalogue search could mistake ordinary contention for
// a missing decision. Wait on that same pair, then revalidate the ticket and
// current subject under the existing Local/signer boundary before any CAS.
pub(super) fn approve_bound(
    host: &Host,
    input: &decision::Input,
    pair: &Arc<Pair>,
    after_save: impl FnOnce() -> Result<()>,
) -> Result<()> {
    let expected = input
        .ticket
        .as_ref()
        .and_then(|t| match &t.subject {
            decision::Subject::Confirmation { command, subject } if command == "/accept" => {
                Some(subject)
            }
            _ => None,
        })
        .context("No exact initial decision ticket")?;
    let _signer = host.signer.lock().map_err(|_| anyhow::anyhow!("Signer"))?;
    let mut l = pair.local.lock().map_err(|_| anyhow::anyhow!("Contact"))?;
    let (peer, artifact) = l
        .approval
        .clone()
        .context("Initial decision changed before application")?;
    let subject = hash(&serde_json::to_vec(&(peer.to_string(), &artifact))?);
    ensure!(
        &subject == expected,
        "Initial decision changed before application"
    );
    host.ui
        .prompts
        .apply_confirmation(input, "/accept", &subject, &host.ui.stop, || {
            l.approve_after_save(peer, &artifact, after_save)
        })?;
    host.helper_outcome(&l)?;
    host.changes.notify_one();
    Ok(())
}

pub(super) fn continuity(
    host: &Host,
    pair: &Pair,
    action: Option<&decision::Input>,
    initial: bool,
) -> Result<continuity::Report> {
    let _signer = host.signer.lock().map_err(|_| anyhow::anyhow!("Signer"))?;
    let mut l = pair.local.lock().map_err(|_| anyhow::anyhow!("Contact"))?;
    let result = super::super::continuity::step_locked(
        &mut l,
        &host.ui,
        action,
        initial,
        &host.ui.cli_exe()?,
    );
    host.helper_outcome(&l)?;
    result
}

/// Shared terminal/GUI operation. The request is generated once at admission,
/// retained on uncertainty, and never replaced inside the retry loop.
pub(super) async fn send_message(
    host: &Arc<Host>,
    rel: String,
    pair: Arc<Pair>,
    slot: usize,
    text: &str,
    original: Option<[u8; 16]>,
    operation: Option<RequestOperation>,
    action: Option<u64>,
) -> Result<()> {
    let target = host.target(&rel, slot, &pair)?;
    send_to(host, target, MessageEndpoint::Legacy(pair), slot, text, original, operation, action).await
}

enum MessageEndpoint {
    Legacy(Arc<Pair>),
    Scoped(ScopedDirectContact),
}

pub(super) async fn send_scoped_message(
    host: &Arc<Host>, contact: ScopedDirectContact, slot: usize,
    text: &str, request: [u8; 16], operation: Option<RequestOperation>, action: Option<u64>,
) -> Result<()> {
    let target = ContextRef3 {
        relationship: contact.relationship.clone(),
        context: contact.contexts.get(slot).context("Scoped conversation slot")?.clone(),
    };
    send_to(host, target, MessageEndpoint::Scoped(contact), slot, text, Some(request), operation, action).await
}

async fn send_to(
    host: &Arc<Host>, target: ContextRef3, endpoint: MessageEndpoint, slot: usize,
    text: &str, original: Option<[u8; 16]>, operation: Option<RequestOperation>, action: Option<u64>,
) -> Result<()> {
    let rel = target.relationship.clone();
    let request = if let Some(request) = original {
        request
    } else {
        id(&artifact::id()?)?[..16]
            .try_into()
            .map_err(|_| anyhow::anyhow!("Request ID"))?
    };
    let new_message = operation.is_none();
    let captured_draft = if let Some(port) = &host.ui.desktop {
        port.action_capture(action)?
    } else {
        None
    };
    let operation =
        operation.unwrap_or_else(|| RequestOperation::Send(Zeroizing::new(text.to_owned())));
    let h = host.clone();
    let relationship = rel.clone();
    let resume_text = (!text.is_empty()).then(|| Zeroizing::new(text.to_owned()));
    let report = tokio::task::spawn_blocking(move || -> Result<_> {
        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        loop {
            let send = |m: &mut AccountMessenger| {
                let operation = match &operation {
                    RequestOperation::Send(text) => RequestOperation::Send(text.clone()),
                    RequestOperation::Status => RequestOperation::Status,
                    RequestOperation::Retry => RequestOperation::Retry,
                };
                Ok(
                    if matches!(operation, RequestOperation::Retry) && resume_text.is_some() {
                        m.resume_captured(
                            slot as u8,
                            request,
                            resume_text.clone().context("Captured original")?,
                            captured_draft.clone(),
                        )
                    } else {
                        m.request_captured(slot as u8, request, operation, captured_draft.clone())
                    },
                )
            };
            let result = match &endpoint {
                MessageEndpoint::Legacy(pair) => pair.with_messenger(&h, &relationship, send)?,
                MessageEndpoint::Scoped(contact) => h.with_scoped_messenger(contact, send)?,
            };
            if matches!(result, Err("pending_request")) && std::time::Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(20));
                continue;
            }
            return Ok(result);
        }
    })
    .await??;
    match report {
        Ok(report) => {
            let mut value = serde_json::to_value(report)?;
            value["relationship"] = json!(rel);
            value["context"] = json!(target.context);
            value["request_id"] = json!(artifact::hex(&request));
            host.ui
                .emit("result", super::super::terminal::send_notice(&value), value);
        }
        Err(code)
            if matches!(
                code,
                "send_unavailable"
                    | "pending_request"
                    | "invalid_text"
                    | "invalid_context"
                    | "context_conflict"
            ) =>
        {
            let notice = if new_message {
                "Сообщение не принято; черновик сохранён. Проверьте прежнюю отправку и разрешение."
            } else {
                "Проверка исходной отправки не выполнена. Её результат не изменён; проверьте позже."
            };
            error(&host.ui, code, notice);
            if let Some(port) = &host.ui.desktop {
                port.send_problem(action, new_message, notice.into());
            }
        }
        Err(code) => {
            host.ui.emit("operation_error","Исход отправки не подтверждён. Исходная операция сохранена, если запись успела завершиться; /pending и /history — проверить. Не создавайте новое сообщение вместо неё.",json!({"code":code,"state":"unconfirmed","accepted":null,"queue_admission":null,"request_id":artifact::hex(&request),"relationship":rel,"context":target.context}));
            if let Some(port) = &host.ui.desktop {
                port.send_problem(
                    action,
                    false,
                    "Проверяю исходную отправку; повтор новым сообщением не создан.".into(),
                );
            }
        }
    }
    Ok(())
}

pub(super) async fn run(
    host: Arc<Host>,
    join: Option<String>,
    first: Option<String>,
) -> Result<()> {
    let mut auto_selected = false;
    let mut next_refresh = tokio::time::Instant::now();
    let mut next_prompt = tokio::time::Instant::now();
    let mut cursors = BTreeMap::<String, String>::new();
    let mut renew_shown = BTreeMap::<String, String>::new();
    let mut renewal_initialized = std::collections::BTreeSet::new();
    let mut connections = BTreeMap::<String, Value>::new();
    let mut pending = first.or_else(|| join.map(|s| format!("/add {s}")));
    let initial = host.client.command(json!({"op":"catalogue"})).await?;
    let mut known = choices(&initial)?;
    host.ui.prompts.selection.choices(known.clone())?;
    if let Some(label) = known.keys().find(|s| !s.ends_with("/2")) {
        if let Some(change) = host.ui.prompts.selection.begin(&format!("/chat {label}"))? {
            publish(&host, &change, &known)?;
            auto_selected = true;
        }
    }
    *host
        .ui
        .account_status
        .lock()
        .map_err(|_| anyhow::anyhow!("Account presentation"))? = Some(initial);
    host.ui.emit("ready","Аккаунт открыт. /chats — список; /chat имя — выбрать; /add — добавить; /help — команды.",json!({"account":host.doc.public.account_id.to_string(),"device":host.doc.public.device_id.to_string(),"local_ready":true,"single_owner":true}));
    if pending.is_none() && host.snapshot()?.is_empty() {
        host.ui.emit("welcome","Enter — создать приглашение первому собеседнику, или вставьте его приглашение. /quit — выход.",Value::Null);
        loop {
            host.ui.check_open()?;
            let input = host
                .ui
                .input
                .try_lock()
                .ok()
                .and_then(|r| r.try_recv().ok());
            if let Some(input) = input {
                pending = Some(if input.text.is_empty() {
                    "/add".into()
                } else if input.text.starts_with("kilogram://") {
                    format!("/add {}", input.text)
                } else {
                    input.text
                });
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }
    loop {
        if host.ui.stop.load(Ordering::Acquire) {
            return Ok(());
        }
        if let Some(command) = pending.take() {
            // Startup may become locally ready before the independent bind.
            if host
                .endpoint
                .lock()
                .map_err(|_| anyhow::anyhow!("Endpoint"))?
                .is_none()
            {
                pending = Some(command);
            } else if let Err(e) = add(&host, &command).await {
                error(
                    &host.ui,
                    "contact_incomplete",
                    &format!(
                        "Добавление не завершено: {e}. /chats — сохранённое состояние; не создавайте дубликат приглашения."
                    ),
                );
            }
        }
        if tokio::time::Instant::now() >= next_refresh {
            let mut catalogue = host.client.command(json!({"op":"catalogue"})).await?;
            let updated = choices(&catalogue)?;
            if updated != known {
                host.ui.prompts.selection.choices(updated.clone())?;
                known = updated;
                host.ui.emit("conversations_changed","Список переписок изменился. /chats — список; /chat имя — выбрать перед вводом текста.",json!({"labels":known.keys().collect::<Vec<_>>()}));
                if !auto_selected && let Some(label) = known.keys().find(|s| !s.ends_with("/2")) {
                    if let Some(change) =
                        host.ui.prompts.selection.begin(&format!("/chat {label}"))?
                    {
                        publish(&host, &change, &known)?;
                        auto_selected = true;
                    }
                }
            }
            for (id, pair) in host.snapshot()? {
                let ready = pair.local.try_lock().is_ok_and(|l| l.ready);
                if ready {
                    let mut statuses = Vec::new();
                    for slot in 0..2 {
                        let target = host.target(&id, slot, &pair)?;
                        statuses.push(
                            host.client
                                .command(json!({"op":"context-status","target":target}))
                                .await?,
                        );
                    }
                    if let Some(entry) = catalogue["pairs"]
                        .as_array_mut()
                        .and_then(|p| p.iter_mut().find(|p| p["relationship"] == id))
                    {
                        entry["status"] = json!(statuses);
                    }
                    let observed = json!(
                        statuses
                            .iter()
                            .map(|s| json!([
                                s["connected"],
                                s["permission_current"],
                                s["phase"],
                                s["selected_route"]
                            ]))
                            .collect::<Vec<_>>()
                    );
                    if connections.get(&id) != Some(&observed) {
                        let current = statuses.iter().all(|s| s["permission_current"] == true);
                        let connected = statuses.iter().all(|s| s["connected"] == true);
                        let text = if connected {
                            format!("{}: защищённая связь установлена.", pair.label)
                        } else if current {
                            format!(
                                "{}: связь пока не установлена; доставка сохранённых сообщений возобновится автоматически.",
                                pair.label
                            )
                        } else {
                            format!(
                                "{}: разрешение на отправку сейчас недоступно; /history — читать, /renew — посмотреть условия.",
                                pair.label
                            )
                        };
                        host.ui.emit("connection",&text,json!({"relationship":id,"label":pair.label,"status":{"live_admitted":connected,"contexts":statuses}}));
                        connections.insert(id.clone(), observed);
                    }
                    let incoming = pair
                        .local
                        .try_lock()
                        .is_ok_and(|l| l.incoming_renewal.is_some());
                    let first = renewal_initialized.insert(id.clone());
                    if incoming || first {
                        let h = host.clone();
                        let p = pair.clone();
                        let report =
                            tokio::task::spawn_blocking(move || continuity(&h, &p, None, first))
                                .await?;
                        if let Err(e) = report {
                            host.ui.emit(
                                "renewal_error",
                                &format!("{}: {e}", pair.label),
                                json!({"relationship":id}),
                            );
                        }
                    }
                }
            }
            next_refresh = tokio::time::Instant::now() + Duration::from_secs(1);
        }
        show_initial(&host)?;
        // Only the displayed pair may publish a renewal decision ticket. Other
        // pairs still receive/verify/progress technical control in the background.
        if initial_prompt(&host)?.is_none() && tokio::time::Instant::now() >= next_prompt {
            if let Some(target) = host.ui.prompts.selection.capture() {
                if let Ok((rel, pair, _)) = bound(&host, Some(&target), &known) {
                    let pending =
                        pair.local.try_lock().ok().and_then(|l| {
                            l.setup.as_ref()?.record.renewal.as_ref()?.pending.clone()
                        });
                    if pending.is_some() {
                        let h = host.clone();
                        let p = pair.clone();
                        let report =
                            tokio::task::spawn_blocking(move || continuity(&h, &p, None, false))
                                .await??;
                        if let Some(prompt) = &report.prompt {
                            let local = pair.local.clone();
                            let ui = host.ui.clone();
                            let prompt = prompt.clone();
                            let mut shown = renew_shown.remove(&rel).unwrap_or_default();
                            shown = tokio::task::spawn_blocking(move || -> Result<String> {
                                super::super::continuity::show_prompt(
                                    &local, &ui, &prompt, &mut shown,
                                )?;
                                Ok(shown)
                            })
                            .await??;
                            renew_shown.insert(rel, shown);
                        }
                    }
                }
            }
            next_prompt = tokio::time::Instant::now() + Duration::from_secs(1);
        }
        let input = host
            .ui
            .input
            .try_lock()
            .ok()
            .and_then(|r| r.try_recv().ok());
        let Some(input) = input else {
            tokio::time::sleep(Duration::from_millis(20)).await;
            continue;
        };
        let command = input.as_str();
        if command == "/chats" {
            let catalogue = host.client.command(json!({"op":"catalogue"})).await?;
            let names = catalogue["pairs"]
                .as_array()
                .context("Catalogue")?
                .iter()
                .map(|p| {
                    format!(
                        "/chat {}{}",
                        p["label"].as_str().unwrap_or("?"),
                        if p["active"] == true {
                            ""
                        } else {
                            " (обмен не завершён)"
                        }
                    )
                })
                .collect::<Vec<_>>();
            host.ui.emit(
                "chats",
                &format!(
                    "Собеседники: {}. Вторая переписка: /chat имя/2.",
                    if names.is_empty() {
                        "пока нет; /add".into()
                    } else {
                        names.join("; ")
                    }
                ),
                catalogue,
            );
            continue;
        }
        if let Some(label) = command.strip_prefix("/cancel-add ") {
            if let Err(e) = cancel_add(&host, label).await {
                error(
                    &host.ui,
                    "contact_not_cancelled",
                    &format!("Контакт не отменён: {e}"),
                );
            }
            continue;
        }
        if command == "/add" || command.starts_with("/add ") {
            if let Err(e) = add(&host, command).await {
                error(
                    &host.ui,
                    "contact_incomplete",
                    &format!(
                        "Добавление не завершено: {e}. /chats — сохранённое состояние; не создавайте дубликат приглашения."
                    ),
                );
            }
            continue;
        }
        if let Some(change) = &input.selection {
            if let Err(e) = publish(&host, change, &known) {
                error(
                    &host.ui,
                    "selection_not_committed",
                    &format!("Переписка не выбрана: {e}"),
                );
            }
            continue;
        }
        if command == "/accept" {
            let h = host.clone();
            if let Err(e) = tokio::task::spawn_blocking(move || approve(&h, &input)).await? {
                error(
                    &host.ui,
                    "decision_not_applied",
                    &format!("Решение не применено: {e}"),
                );
            }
            continue;
        }
        let selected = match bound(&host, input.target.as_ref(), &known) {
            Ok(v) => v,
            Err(e) => {
                error(&host.ui, "unbound_input", &e.to_string());
                continue;
            }
        };
        let (rel, pair, slot) = selected;
        let target = host.target(&rel, slot, &pair)?;
        if matches!(command, "/renew" | "/renew-accept" | "/renew-decline") {
            let h = host.clone();
            let p = pair.clone();
            let result =
                tokio::task::spawn_blocking(move || continuity(&h, &p, Some(&input), true)).await?;
            if let Err(e) = result {
                error(
                    &host.ui,
                    "decision_not_applied",
                    &format!("Продление не завершено: {e}"),
                );
            }
            continue;
        }
        if command == "/history" || command == "/history more" {
            let cursor = if command.ends_with(" more") {
                cursors.get(&target.context).cloned()
            } else {
                None
            };
            let page = host
                .client
                .command(json!({"op":"history","target":target,"cursor":cursor,"limit":8}))
                .await?;
            if let Some(t) = &input.target
                && host.ui.prompts.selection.is_current(t)
            {
                for row in page["items"].as_array().context("History")? {
                    let mut row = row.clone();
                    row["relationship"] = json!(rel);
                    row["context"] = json!(target.context);
                    host.ui.emit(
                        "history",
                        &format!(
                            "{}: {}",
                            pair.label,
                            history_text(&row)
                        ),
                        row.clone(),
                    );
                }
                if page["finished"] == false {
                    cursors.insert(
                        target.context.clone(),
                        page["cursor"].as_str().context("Cursor")?.into(),
                    );
                } else {
                    cursors.remove(&target.context);
                }
                host.ui.emit("history_page","Локальная история проверена.",json!({"has_more":page["finished"]==false,"relationship":rel,"context":target.context}));
            }
            continue;
        }
        if command == "/pending" {
            let pair = pair.clone();
            let h = host.clone();
            let relationship = rel.clone();
            let value=tokio::task::spawn_blocking(move ||pair.with_messenger(&h,&relationship,|m|{
                m.refresh();let p=m.projection();
                Ok(json!({"busy":p.busy,"state":p.progress.notice(),"event_id":p.event.map(|e|artifact::hex(&e)),"request_id":p.item.as_ref().map(|i|artifact::hex(&i.request)),"context":p.item.as_ref().map(|i|artifact::hex(&i.context))}))
            })).await??;
            host.ui.emit("pending",if value["request_id"].is_null(){"Незавершённой защищённой отправки нет; сохранённые сообщения доступны в /history."}else{"Есть сохранённая отправка. Её исходное состояние проверяется автоматически; не создавайте повтор. /history — сообщения, /status — связь."},json!({"relationship":rel,"value":value}));
            continue;
        }
        if command.starts_with('/') && !command.starts_with("/send ") {
            help(&host.ui);
            continue;
        }
        let text = command.strip_prefix("/send ").unwrap_or(command);
        if !kilogram_first_dialog::send_intent::valid_text(text) {
            error(
                &host.ui,
                "invalid_text",
                "Текст не отправлен: пустое или слишком длинное сообщение.",
            );
            continue;
        }
        send_message(&host, rel, pair, slot, text, None, None, None).await?;
    }
}

pub(super) fn history_text(row: &Value) -> String {
    if row["kind"] == "file" {
        let name = row["attachment"]["name"].as_str().unwrap_or_default();
        let size = row["attachment"]["size"].as_u64().unwrap_or(0);
        return format!("Файл «{name}» ({size} Б)");
    }
    row["text"].as_str().unwrap_or_default().into()
}
