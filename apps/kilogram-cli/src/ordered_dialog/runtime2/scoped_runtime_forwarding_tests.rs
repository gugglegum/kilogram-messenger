use super::*;
use db::forwarding::{Phase, Selection, Source};
use db::reading::Target;
use kilogram_protocol::replies_v1::Version;

#[path = "scoped_runtime_forwarding_room_tests.rs"]
mod rooms;

const BODY: &str = "Пересылка · точный исходный текст";

async fn run(actors: &Accounts, slots: &[Vec<u8>]) -> Result<()> {
    let a_b = slots[0][0];
    let a_c = slots[0][2];
    let c_a = slots[2][0];
    let sender = &actors.handles[0];
    let recipient = &actors.handles[2];
    let first = [152; 16];
    let old = sender
        .call(move |owner| {
            let layout = owner.repository.forwarding_layout()?;
            let token = [151; 32];
            let upgrade = db::groups::GroupsUpgrade {
                source_generation: layout.generation,
                source_digest: layout.digest,
                token,
            };
            let operation = db::AccountOperation::InitializeForwarding(upgrade.clone());
            ensure!(
                owner
                    .repository
                    .account_commit(layout.generation, token, operation.clone(), &mut || Err(
                        db::Error::PolicyRejected("withhold forwarding upgrade")
                    ))
                    .is_err()
            );
            ensure!(owner.repository.forwarding_layout()? == layout);
            ensure!(owner.repository.forwarding_slot().is_err());
            let applied = owner.repository.account_commit(
                layout.generation,
                token,
                operation.clone(),
                &mut || Ok(()),
            )?;
            let retry = owner.repository.account_commit(
                layout.generation,
                token,
                operation,
                &mut || Ok(()),
            )?;
            ensure!(retry.duplicate && applied.generation == retry.generation);
            owner.queue_with_binding(a_b, first, BODY.into(), None)?;
            Ok(())
        })
        .await;
    old?;
    let mut origin = None;
    ready("the source original is materialized", async || {
        origin = sender
            .call(move |owner| {
                Ok(owner
                    .repository
                    .request_body(a_b, first)?
                    .and_then(|(outcome, _)| outcome.event))
            })
            .await?;
        Ok(origin.is_some())
    })
    .await?;
    let origin = origin.context("Forward source")?;
    let capture = [153; 32];
    let (revision, request) = sender
        .call(move |owner| {
            let from = owner.snapshot(a_b)?.context_ref.context("source scope")?;
            let to = owner
                .snapshot(a_c)?
                .context_ref
                .context("destination scope")?;
            let destination = owner.capture_forward_destination(Target::Direct(to))?;
            let source = Source {
                target: Target::Direct(from),
                event: origin,
                selection: Selection::Current(Version::OriginalText),
            };
            let initial = owner.repository.forwarding_slot()?.revision;
            // The caller records neither the Prepare answer nor its RequestId.
            let _lost = owner.prepare_forward(initial, capture, source, destination)?;
            owner.recover()?;
            let prepared = owner.repository.forwarding_slot()?;
            let Phase::Prepared(intent) = &prepared.phase else {
                anyhow::bail!("missing durable preparation")
            };
            ensure!(
                intent.source == source
                    && intent.destination == destination
                    && intent.capture == capture
            );
            let request = intent.request;
            ensure!(
                request != first
                    && owner
                        .prepare_forward(initial, [154; 32], source, destination)
                        .is_err()
            );
            ensure!(
                owner.prepare_forward(initial, capture, source, destination)?["request"]
                    == hex(&request)
            );
            ensure!(owner.send_forward(initial, capture).is_err());
            let snapshot = owner.snapshot(a_c)?;
            let root = owner.repository.generation();
            owner.test_reaction_authority_read_failure = Some((a_c, "Queue"));
            let refused = owner.send_forward(prepared.revision, capture);
            owner.test_reaction_authority_read_failure = None;
            ensure!(
                refused
                    .unwrap_err()
                    .to_string()
                    .contains("AuthorityReadFailure")
            );
            let after = owner.snapshot(a_c)?;
            ensure!(
                owner.repository.generation() == root
                    && owner.repository.forwarding_slot()? == prepared
                    && owner.repository.request_body(a_c, request)?.is_none()
                    && after.head.native_hash == snapshot.head.native_hash
                    && after.profile.next_author_sequence == snapshot.profile.next_author_sequence
            );
            let _lost = owner.send_forward(prepared.revision, capture)?;
            owner.recover()?;
            let result = owner.send_forward(prepared.revision, capture)?;
            ensure!(result["state"] == "accepted" && result["request"] == hex(&request));
            Ok((prepared.revision, request))
        })
        .await?;
    let mut event = None;
    ready(
        "the new recipient has the original and the sender has its durable ACK",
        async || {
            event = sender
                .call(move |owner| {
                    let result = owner.send_forward(revision, capture)?;
                    if owner.repository.request_delivery(a_c, request)? != Some(2) {
                        return Ok(None);
                    }
                    ensure!(owner.repository.debt_page(a_c, 1, 16)?.is_empty());
                    Ok(result["event"].as_str().map(parse_id).transpose()?)
                })
                .await?;
            let Some(id) = event else { return Ok(false) };
            recipient
                .call(move |owner| {
                    let row = owner.repository.history_point(c_a, id)?;
                    Ok(row.is_some_and(|row| {
                        row.text == BODY
                            && row.reply.is_none()
                            && row.request == request
                            && row.attachment.is_none()
                    }))
                })
                .await
        },
    )
    .await?;
    let event = event.context("Forward event")?;
    ensure!(event != origin);
    sender
        .call(move |owner| {
            let slot = owner.repository.forwarding_slot()?;
            ensure!(owner.dismiss_forward(slot.revision, capture)?["state"] == "empty");
            ensure!(owner.send_forward(revision, capture).is_err());
            ensure!(
                owner
                    .repository
                    .history_point(a_b, origin)?
                    .is_some_and(|row| row.text == BODY)
            );
            Ok(())
        })
        .await?;
    println!(
        "FORWARD_SCOPED origin={} request={} event={} receiver_text_exact=true receive_ack=true debt=0 prepare_and_send_readback=true authority_no_write=true",
        hex(&origin),
        hex(&request),
        hex(&event)
    );
    Ok(())
}

#[test]
fn message_forwarding_scoped_new_audience_and_exact_readback() -> Result<()> {
    std::thread::Builder::new()
        .name("kilogram-forwarding-fixture".into())
        .stack_size(8 * 1024 * 1024)
        .spawn(|| {
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()?
                .block_on(async {
                    let OnlineScoped {
                        mut actors, slots, ..
                    } = online_scoped_accounts_features(false, true, true, true, true).await?;
                    let result = async {
                        for (node, context) in
                            [(0, slots[0][0]), (0, slots[0][2]), (2, slots[2][0])]
                        {
                            actors.wait(node, context, 2).await?;
                            ready("exact Direct context is active", async || {
                                actors.handles[node]
                                    .call(move |owner| Ok(owner.snapshot(context)?.head.active))
                                    .await
                            })
                            .await?;
                        }
                        run(&actors, &slots).await
                    }
                    .await;
                    let closed = actors.close().await;
                    if closed.is_ok() {
                        println!("FORWARD_SCOPED_CLEAN actors=3");
                    }
                    result.and(closed)
                })
        })?
        .join()
        .map_err(|_| anyhow::anyhow!("Forwarding fixture panicked"))?
}
