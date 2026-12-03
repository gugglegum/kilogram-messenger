//! Actual disposable owner/IPC/queue + production Recovery/composer. Transport
//! reply loss is deliberately modeled; queue and sharing-refusal IO are real.
use super::*;
use crate::composer::{Capture, ContextBinding, Service};
use std::{fs, io::Write, path::PathBuf, sync::atomic::AtomicBool};

fn record(value: Value) -> Result<()> {
    let dir = PathBuf::from(
        std::env::var_os("KILOGRAM_DRAFT_TEST_EVIDENCE").context("Explicit evidence")?,
    )
    .canonicalize()?;
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../.tmp/usable-peer-chat")
        .canonicalize()?;
    ensure!(dir.starts_with(root), "Own runtime evidence scope");
    let path = dir.join("actual-runtime-sequence.jsonl");
    ensure!(
        !path.exists() || fs::metadata(&path)?.len() < 64 * 1024,
        "Bounded runtime evidence"
    );
    let mut file = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)?;
    writeln!(file, "{value}")?;
    file.sync_all()?;
    Ok(())
}
fn ready(runtime: &ScopedRuntime) -> Result<()> {
    let end = std::time::Instant::now() + std::time::Duration::from_secs(30);
    loop {
        let status = runtime
            .client
            .blocking(json!({"op":"context-status","target":runtime.targets[0]}))?;
        if status["history_ready"] == true
            && status["installed"] == true
            && status["active"] == true
            && status["phase"] == 3
            && status["permission_current"] == true
        {
            return Ok(());
        }
        ensure!(
            std::time::Instant::now() < end,
            "Actual local context initialization deadline"
        );
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
}

fn reopen_after_expected_crash(
    session: &mut crate::connection::account::AccountSession,
    service: &mut Option<Service>,
    profile: &mut crate::account::Profile,
    doc: &Profile3Document,
    images: &std::path::Path,
    context: &ContextBinding,
) -> Result<(crate::composer::Handle, ScopedRuntime, Value)> {
    if let Some(mut writer) = service.take() {
        writer.finish()?;
        ensure!(writer.joined, "Old composer joined before reopening");
    }
    let old_pid = session.pid();
    let stop = session.crash_disposable_draft_runtime()?;
    record(
        json!({"kind":"expected-owned-runtime-crash","pid":old_pid,"exit":stop.exit,"graceful":stop.graceful,"forced_cleanup":stop.forced,"reaped":stop.reaped,"eof":stop.eof}),
    )?;
    *session = crate::connection::account::AccountSession::start(
        doc.clone(),
        &images.join("kilogram-cli.exe"),
        Arc::new(AtomicBool::new(false)),
    )?;
    let client = session.client.clone().context("New IPC")?;
    let catalogue = client.blocking(json!({"op":"catalogue"}))?;
    ensure!(
        catalogue["incarnation"] == context.incarnation,
        "Replacement repository binding"
    );
    let pairs: Vec<crate::account::PairRecord> = catalogue["pairs"]
        .as_array()
        .context("Catalogue")?
        .iter()
        .map(|p| -> Result<_> {
            Ok(serde_json::from_slice(&client.blocking_pair(
                p["relationship"].as_str().context("Relationship")?,
            )?)?)
        })
        .collect::<Result<_>>()?;
    let pair = pairs
        .iter()
        .find(|p| p.relationship == context.relationship)
        .context("Same retained relationship")?;
    let targets = pair.record.contexts.each_ref().map(|c| ContextRef3 {
        relationship: context.relationship.clone(),
        context: c.clone(),
    });
    let input = profile.prepare_composer(context.incarnation.clone(), &pairs);
    *service = Some(Service::start(
        input,
        profile.ownership.clone(),
        Arc::new(|| {}),
    )?);
    let handle = service.as_ref().context("New composer")?.handle.clone();
    handle.register(vec![context.clone()])?;
    client.blocking(json!({"op":"network-start"}))?;
    let runtime = ScopedRuntime { client, targets };
    ready(&runtime)?;
    Ok((
        handle,
        runtime,
        json!({"old_pid":old_pid,"new_pid":session.pid(),"expected_crash":true,"old_graceful":stop.graceful,"old_forced_cleanup":stop.forced,"old_exit":stop.exit,"old_reaped":stop.reaped,"old_eof":stop.eof,"new_same_profile":true,"old_composer_joined":true}),
    ))
}

struct Boundary {
    runtime: ScopedRuntime,
    lose_reply: bool,
    before_ipc: bool,
    sends: usize,
    actual: Vec<SendReceipt2>,
    block_clear: Option<PathBuf>,
    lock: Option<fs::File>,
    lookup_unavailable: bool,
}
impl SendRuntime for Boundary {
    fn check_send(&mut self, slot: u8) -> std::result::Result<(), MessageError2> {
        self.runtime.check_send(slot)
    }
    fn lookup(
        &mut self,
        slot: u8,
        request: [u8; 16],
    ) -> std::result::Result<Option<RequestStatus2>, MessageError2> {
        if self.lookup_unavailable {
            return Err(MessageError2::Unavailable);
        }
        self.runtime.lookup(slot, request)
    }
    fn send(
        &mut self,
        slot: u8,
        request: [u8; 16],
        text: &str,
    ) -> std::result::Result<SendReceipt2, MessageError2> {
        if self.before_ipc {
            self.before_ipc = false;
            return Err(MessageError2::Unavailable);
        }
        self.sends += 1;
        let receipt = self.runtime.send(slot, request, text)?;
        self.actual.push(receipt);
        record(json!({"kind":"actual-runtime-queue-ack","request":artifact::hex(&request),"queue_sequence":receipt.queue_sequence,"event_id":receipt.event.map(|e|artifact::hex(&e))})).map_err(|_|MessageError2::Unavailable)?;
        if let Some(path) = self.block_clear.take() {
            use std::os::windows::fs::OpenOptionsExt;
            self.lock = Some(
                fs::OpenOptions::new()
                    .read(true)
                    .write(true)
                    .share_mode(0)
                    .open(path)
                    .map_err(|_| MessageError2::Unavailable)?,
            );
        }
        if self.lose_reply {
            self.lose_reply = false;
            Err(MessageError2::Unavailable)
        } else {
            Ok(receipt)
        }
    }
}
fn materialized(runtime: &mut Boundary, request: [u8; 16]) -> Result<RequestStatus2> {
    let end = std::time::Instant::now() + std::time::Duration::from_secs(30);
    loop {
        if let Some(status) = runtime.lookup(0, request)?
            && status.delivery != Delivery2::Queued
        {
            return Ok(status);
        }
        ensure!(
            std::time::Instant::now() < end,
            "Actual original materialization deadline"
        );
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
}

#[test]
fn protected_draft_real_runtime_original_lookup_clear_fault_and_explicit_same_id_resume()
-> Result<()> {
    use crate::{
        account::{Profile, RuntimePairStore},
        connection::account::AccountSession,
        send_recovery::{Progress, RequestState},
    };
    let home = PathBuf::from(
        std::env::var_os("KILOGRAM_DRAFT_RUNTIME_PROFILE")
            .context("Explicit completed disposable GUI profile required")?,
    )
    .canonicalize()?;
    let own = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../.tmp/usable-peer-chat")
        .canonicalize()?;
    let relative = home.strip_prefix(own)?;
    ensure!(
        relative
            .components()
            .next()
            .is_some_and(|c| c.as_os_str().to_string_lossy().starts_with("gui-public-"))
            && home.file_name().is_some_and(|n| n == "profile"),
        "Own closed public profile only"
    );
    let images = PathBuf::from(
        std::env::var_os("KILOGRAM_CS_TEST_IMAGE_ROOT").context("Explicit stable images")?,
    );
    let mut profile = Profile::acquire(&home)?;
    let doc: Profile3Document =
        serde_json::from_slice(&fs::read(home.join("account-connection/profile.json"))?)?;
    ensure!(
        doc.home == home && doc.public == profile.ready()?,
        "Exact public runtime profile"
    );
    let mut session = AccountSession::start(
        doc.clone(),
        &images.join("kilogram-cli.exe"),
        Arc::new(AtomicBool::new(false)),
    )?;
    let mut service: Option<Service> = None;
    let result = (|| -> Result<()> {
        let client = session.client.clone().context("IPC")?;
        client.blocking(json!({"op":"network-start"}))?;
        let catalogue = client.blocking(json!({"op":"catalogue"}))?;
        let entries = catalogue["pairs"].as_array().context("Catalogue")?;
        let pairs: Vec<crate::account::PairRecord> = entries
            .iter()
            .map(|p| -> Result<_> {
                Ok(serde_json::from_slice(&client.blocking_pair(
                    p["relationship"].as_str().context("Relationship")?,
                )?)?)
            })
            .collect::<Result<_>>()?;
        ensure!(pairs.len() >= 2, "A-B-C fixture required");
        let pair = pairs.first().context("Pair")?.clone();
        let projected = entries
            .iter()
            .find(|p| p["relationship"] == pair.relationship)
            .context("Projection")?;
        let context = ContextBinding {
            account: doc.public.account_id.to_string(),
            incarnation: catalogue["incarnation"]
                .as_str()
                .context("Incarnation")?
                .into(),
            relationship: pair.relationship.clone(),
            context: pair.record.contexts[0].clone(),
            peer_account: projected["peer"]["account"]
                .as_str()
                .context("Peer")?
                .into(),
            peer_device: projected["peer"]["device"]
                .as_str()
                .context("Peer device")?
                .into(),
            peer_certificate: projected["peer"]["certificate"]
                .as_str()
                .context("Peer certificate")?
                .into(),
        };
        let input = profile.prepare_composer(context.incarnation.clone(), &pairs);
        service = Some(Service::start(
            input,
            profile.ownership.clone(),
            Arc::new(|| {}),
        )?);
        let mut h = service.as_ref().context("Service")?.handle.clone();
        h.register(vec![context.clone()])?;
        let store = RuntimePairStore::new(client.clone(), doc.clone(), pair.relationship.clone())?;
        let setup = Setup::scoped(
            pair.home.clone(),
            pair.record.clone(),
            &profile.ownership,
            store,
        )?;
        let messenger =
            AccountMessenger::new(&setup, &pair.relationship, &doc, client.clone(), h.clone())?;
        let AccountMessenger {
            runtime,
            recovery: _,
        } = messenger;
        let mut view = crate::composer::AccountIntentView {
            handle: h.clone(),
            relationship: pair.relationship.clone(),
            binding: crate::send_intent::Binding::from_record(&pair.record)?,
        };
        let mut runtime = Boundary {
            runtime,
            lose_reply: true,
            before_ipc: false,
            sends: 0,
            actual: vec![],
            block_clear: None,
            lock: None,
            lookup_unavailable: false,
        };
        ready(&runtime.runtime)?;
        // Existing authenticated local contexts can queue while peers/network are
        // absent. A composer save is not permission or admission authority.
        let mut recovery = Recovery::account(Ok(view.clone()));
        recovery.refresh(&mut runtime);
        ensure!(
            recovery.projection().item.is_none(),
            "Fixture original must be resolved first"
        );
        let mut stamp = h
            .snapshot()
            .and_then(|s| s.slot(&context.context).map(|d| d.stamp))
            .context("Draft")?;
        stamp.revision = stamp.revision.checked_add(1).context("Counter")?;
        let body = format!("actual protected original {}", artifact::id()?);
        h.save(Some(context.clone()), stamp, Zeroizing::new(body.clone()))?;
        h.flush()?;
        let capture = Capture {
            binding: context.clone(),
            stamp,
        };
        let request = crate::composer::token()?;
        let lost = recovery
            .request_captured(
                &mut runtime,
                0,
                request,
                RequestOperation::Send(Zeroizing::new(body.clone())),
                Some(capture.clone()),
            )
            .map_err(anyhow::Error::msg)?;
        ensure!(
            lost.state == RequestState::Unconfirmed
                && runtime.sends == 1
                && runtime.actual.len() == 1,
            "Actual commit/modelled lost reply"
        );
        let receipt = runtime
            .lookup(0, request)?
            .context("Actual queue receipt")?;
        ensure!(
            receipt.receipt.queue_sequence == runtime.actual[0].queue_sequence
                && runtime.actual[0]
                    .event
                    .is_none_or(|e| receipt.receipt.event == Some(e)),
            "Exact original queue receipt"
        );
        let original = h
            .load_intent(&view.relationship)?
            .context("Protected original before crash")?;
        ensure!(
            original.request == request
                && original.text == body
                && original.capture.as_ref() == Some(&capture),
            "Protected before crash"
        );
        record(
            json!({"kind":"protected-original-before-ack-crash","request":artifact::hex(&request),"body":body,"capture":capture}),
        )?;
        let (replacement, scope, after_ack_crash) = reopen_after_expected_crash(
            &mut session,
            &mut service,
            &mut profile,
            &doc,
            &images,
            &context,
        )?;
        h = replacement;
        view.handle = h.clone();
        runtime.runtime = scope;
        let restored = h
            .load_intent(&view.relationship)?
            .context("Restored original")?;
        ensure!(
            restored.request == request
                && restored.text == body
                && restored.capture.as_ref() == Some(&capture),
            "Exact original after restart"
        );
        record(
            json!({"kind":"protected-original-after-ack-restart","request":artifact::hex(&request),"body":restored.text,"capture":restored.capture}),
        )?;
        materialized(&mut runtime, request)?;
        let newer = crate::composer::Stamp {
            revision: stamp.revision.checked_add(1).context("Counter")?,
            ..stamp
        };
        // Equal retyped body is a distinct revision. Reconstructed Recovery must
        // use the persisted original, never infer a clear from body equality.
        h.save(Some(context.clone()), newer, Zeroizing::new(body.clone()))?;
        h.flush()?;
        let mut reopened = Recovery::account(Ok(view.clone()));
        reopened.refresh(&mut runtime);
        ensure!(
            runtime.sends == 1
                && h.snapshot().is_some_and(|s| s
                    .slot(&context.context)
                    .is_some_and(|d| d.stamp == newer && d.text == body)),
            "Late original ACK erased newer equal text"
        );
        // Real runtime queue ACK followed by an actual Windows sharing refusal
        // on the composer file: queued must remain guarded, not become Refused.
        reopened.refresh(&mut runtime);
        let second = crate::composer::token()?;
        runtime.block_clear = Some(home.join("composer/state.dpapi"));
        let queued = reopened
            .request_captured(
                &mut runtime,
                0,
                second,
                RequestOperation::Send(Zeroizing::new(body.clone())),
                Some(Capture {
                    binding: context.clone(),
                    stamp: newer,
                }),
            )
            .map_err(anyhow::Error::msg)?;
        ensure!(
            queued.draft_clear_pending
                && queued.protected == Some(true)
                && matches!(
                    queued.state,
                    RequestState::Queued | RequestState::Materialized
                ),
            "Queue outcome lost on clear refusal"
        );
        ensure!(runtime.lookup(0, second)?.is_some() && runtime.sends == 2);
        let readonly = reopened
            .request_captured(&mut runtime, 0, second, RequestOperation::Status, None)
            .map_err(anyhow::Error::msg)?;
        ensure!(
            readonly.draft_clear_pending
                && matches!(
                    readonly.state,
                    RequestState::Queued | RequestState::Materialized | RequestState::Delivered
                )
                && runtime.sends == 2,
            "Unavailable composer prevented read-only original lookup or released its guard"
        );
        runtime.lock.take();
        materialized(&mut runtime, second)?;
        h.reconcile()?;
        reopened.refresh(&mut runtime);
        ensure!(
            h.snapshot().is_some_and(|s| s
                .slot(&context.context)
                .is_some_and(
                    |d| d.text.is_empty() && d.clear.as_ref().is_some_and(|c| c.request == second)
                )),
            "Exact clear did not reconcile"
        );
        reopened.refresh(&mut runtime);
        let mut third_stamp = newer;
        third_stamp.revision = third_stamp.revision.checked_add(1).context("Counter")?;
        h.save(
            Some(context.clone()),
            third_stamp,
            Zeroizing::new("explicit same-ID only".into()),
        )?;
        h.flush()?;
        runtime.before_ipc = true;
        let third = crate::composer::token()?;
        let first = reopened
            .request_captured(
                &mut runtime,
                0,
                third,
                RequestOperation::Send(Zeroizing::new("explicit same-ID only".into())),
                Some(Capture {
                    binding: context.clone(),
                    stamp: third_stamp,
                }),
            )
            .map_err(anyhow::Error::msg)?;
        ensure!(first.state == RequestState::Unconfirmed && runtime.sends == 2);
        let prepared = h
            .load_intent(&view.relationship)?
            .context("Prepared before IPC")?;
        ensure!(
            prepared.request == third && prepared.text == "explicit same-ID only",
            "Exact pre-IPC original"
        );
        record(
            json!({"kind":"prepared-before-ipc-crash","request":artifact::hex(&third),"body":prepared.text,"capture":prepared.capture}),
        )?;
        let (replacement, scope, after_prepare_crash) = reopen_after_expected_crash(
            &mut session,
            &mut service,
            &mut profile,
            &doc,
            &images,
            &context,
        )?;
        h = replacement;
        view.handle = h.clone();
        runtime.runtime = scope;
        let mut reloaded = Recovery::account(Ok(view));
        runtime.lookup_unavailable = true;
        reloaded.refresh(&mut runtime);
        ensure!(
            reloaded.projection().progress == Progress::Unconfirmed && runtime.sends == 2,
            "Unavailable inquiry authorized retry"
        );
        runtime.lookup_unavailable = false;
        reloaded.refresh(&mut runtime);
        ensure!(
            reloaded.projection().progress == Progress::RetryAvailable && runtime.sends == 2,
            "Read-only reopen auto-sent"
        );
        ensure!(
            reloaded
                .resume_captured(
                    &mut runtime,
                    0,
                    third,
                    Zeroizing::new("wrong replacement body".into()),
                    Some(Capture {
                        binding: context.clone(),
                        stamp: third_stamp
                    })
                )
                .is_err()
                && runtime.sends == 2,
            "Original body replaced during resume"
        );
        reloaded
            .resume_captured(
                &mut runtime,
                0,
                third,
                Zeroizing::new("explicit same-ID only".into()),
                Some(Capture {
                    binding: context.clone(),
                    stamp: third_stamp,
                }),
            )
            .map_err(anyhow::Error::msg)?;
        ensure!(
            runtime.sends == 3 && runtime.lookup(0, third)?.is_some(),
            "Explicit original resume"
        );
        materialized(&mut runtime, third)?;
        let mut rows = Vec::new();
        let mut cursor = Value::Null;
        for _ in 0..32 {
            let page=runtime.runtime.client.blocking(json!({"op":"history","target":runtime.runtime.targets[0],"cursor":cursor,"limit":8}))?;
            rows.extend(
                page["items"]
                    .as_array()
                    .context("Actual history")?
                    .iter()
                    .cloned(),
            );
            if page["finished"] == true {
                break;
            }
            cursor = page["cursor"].clone();
            ensure!(rows.len() < 256, "Bounded fixture history");
        }
        let role = runtime
            .runtime
            .client
            .blocking(json!({"op":"context-status","target":runtime.runtime.targets[0]}))?["role"]
            .clone();
        for (request, text) in [
            (request, body.as_str()),
            (second, body.as_str()),
            (third, "explicit same-ID only"),
        ] {
            ensure!(
                rows.iter()
                    .filter(|r| r["request_id"] == artifact::hex(&request)
                        && r["text"] == text
                        && r["role"] == role)
                    .count()
                    == 1,
                "Actual original history not unique/exact"
            );
        }
        record(json!({"kind":"actual-native-final-history","rows":rows}))?;
        ensure!(
            h.snapshot()
                .is_some_and(|s| s.slot(&context.context).is_some_and(|d| d.text.is_empty())),
            "Resumed captured draft clear"
        );
        let report = json!({"passed":true,"actual_owner_pid":session.pid(),"crashes":[after_ack_crash,after_prepare_crash],"actual_queue_receipts":runtime.actual.iter().map(|r|json!({"queue_sequence":r.queue_sequence,"event_id":r.event.map(|e|artifact::hex(&e))})).collect::<Vec<_>>(),"requests":[artifact::hex(&request),artifact::hex(&second),artifact::hex(&third)],"modelled_transport_reply_loss":true,"actual_windows_sharing_clear_refusal":true,"automatic_send_on_reload":false,"send_calls":runtime.sends,"newer_equal_revision_survived":true});
        let evidence = PathBuf::from(
            std::env::var_os("KILOGRAM_DRAFT_TEST_EVIDENCE").context("Explicit evidence")?,
        );
        fs::write(
            evidence.join("actual-runtime-draft.json"),
            serde_json::to_vec_pretty(&report)?,
        )?;
        Ok(())
    })();
    let composer = service.as_mut().map_or(Ok(()), Service::finish);
    let stop = session.finish();
    println!("PROTECTED_DRAFT_RUNTIME_STOP {stop:?}");
    result?;
    composer?;
    ensure!(
        stop.graceful && !stop.forced && stop.reaped && stop.eof,
        "Ordinary owned runtime closure"
    );
    Ok(())
}
