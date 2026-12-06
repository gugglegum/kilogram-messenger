use super::*;
use db::reading::Target;
use kilogram_protocol::{channels_v1::Kind, replies_v1 as wire};

pub(super) fn initialize(repository: &mut db::RuntimeRepository, marker: u8) -> Result<()> {
    let before = repository.replies_layout()?;
    let token = [marker; 32];
    let migration = db::groups::GroupsUpgrade {
        source_generation: before.generation,
        source_digest: before.digest,
        token,
    };
    let operation = db::AccountOperation::InitializeReplies(migration.clone());
    ensure!(
        repository
            .account_commit(before.generation, token, operation.clone(), &mut || Err(
                db::Error::PolicyRejected("disposable writer gate")
            ))
            .is_err()
    );
    ensure!(repository.replies_layout()? == before);
    let receipt =
        repository.account_commit(before.generation, token, operation.clone(), &mut || Ok(()))?;
    ensure!(repository.replies_layout()?.upgrade == Some(migration));
    let replay = repository.account_commit(before.generation, token, operation, &mut || Ok(()))?;
    ensure!(replay.duplicate && replay.generation == receipt.generation);
    Ok(())
}

pub(super) fn direct_scope(owner: &mut Owner2, lane: u8) -> Result<Target> {
    Ok(Target::Direct(
        owner
            .snapshot(lane)?
            .context_ref
            .context("Direct fixture context")?,
    ))
}

pub(super) async fn support(actors: &Accounts, node: usize, lane: u8) -> Result<()> {
    ready("exact lane and current signed reply feature", async || {
        actors.handles[node]
            .call(move |owner| {
                let snapshot = owner.snapshot(lane)?;
                if !snapshot.head.active {
                    return Ok(false);
                }
                let Target::Direct(context) = direct_scope(owner, lane)? else {
                    unreachable!()
                };
                ensure!(owner.repository.resolve_context(context)?.ordinal() == lane);
                let (_, current) = owner.require(lane, false)?;
                Ok(owner.current_reply_support(&snapshot, &current).is_ok())
            })
            .await
    })
    .await
    .with_context(|| format!("Reply readiness node={node} lane={lane}"))
}

fn captured(
    owner: &mut Owner2,
    scope: Target,
    event: Id,
    version: wire::Version,
) -> Result<wire::CapturedTarget> {
    let value = owner.capture_reply_target(scope, event, version)?;
    Ok(serde_json::from_value(value["target"].clone())?)
}

pub(super) async fn direct(actors: &Accounts, sender: u8, receiver: u8, other: u8, terminal_only: bool) -> Result<()> {
    support(actors, 0, sender).await?;
    support(actors, 1, receiver).await?;
    let root_request = [225; 16];
    let request = [226; 16];
    let mut original = None;
    actors.handles[0]
        .call(move |owner| {
            owner.queue(sender, root_request, "Исправный оригинал".into())?;
            Ok(())
        })
        .await?;
    ready("Direct target durably acknowledged", async || {
        original = actors.handles[0]
            .call(move |owner| {
                if owner.repository.request_delivery(sender, root_request)? != Some(2) {
                    return Ok(None);
                }
                Ok(owner
                    .repository
                    .request(sender, root_request)?
                    .and_then(|(receipt, _)| receipt.event))
            })
            .await?;
        Ok(original.is_some())
    })
    .await?;
    let original = original.context("Original")?;
    let body = "Равный текст — é e\u{301}";
    let target = actors.handles[1]
        .call(move |owner| {
            let scope = direct_scope(owner, receiver)?;
            let target = captured(owner, scope, original, wire::Version::OriginalText)?;
            ensure!(
                owner
                    .capture_reply_target(scope, original, wire::Version::FileCard)
                    .is_err()
            );
            let wrong_scope = owner.queue_direct_reply(other, [227; 16], target, body.into());
            ensure!(wrong_scope.is_err() || wrong_scope?["state"] == "refused");
            ensure!(owner.repository.request(other, [227; 16])?.is_none());
            let readback = owner.queue_direct_reply(receiver, request, target, body.into())?;
            ensure!(readback["state"] == "queued" && readback["event"].is_null());
            let unchanged = owner.queue_direct_reply(receiver, request, target, body.into())?;
            ensure!(readback == unchanged);
            ensure!(
                owner
                    .queue_direct_reply(receiver, request, target, "Иное тело".into())
                    .is_err()
            );
            ensure!(owner.queue(receiver, request, body.into()).is_err());
            Ok(target)
        })
        .await?;
    let mut event = None;
    ready(
        "Reply materialized with its captured reference",
        async || {
            event = actors.handles[1]
                .call(move |owner| {
                    let text = wire::Text {
                        target: target.reference(),
                        body: body.into(),
                    };
                    let readback = owner.direct_reply_status(receiver, request, &text)?;
                    readback["event"].as_str().map(parse_id).transpose()
                })
                .await?;
            Ok(event.is_some())
        },
    )
    .await?;
    let event = event.context("Reply original")?;
    ready(
        "Reply and its exact receiver receipt became durable",
        async || {
            actors.handles[0]
                .call(move |owner| {
                    let Some(row) = owner.repository.history_point(sender, event)? else {
                        return Ok(false);
                    };
                    ensure!(
                        row.text == body
                            && row.reply == Some(target.reference())
                            && row.request == request
                    );
                    let raw = owner
                        .repository
                        .receipt(sender, row.role, row.ordinal)?
                        .context("Durable reply receiver receipt")?;
                    let receipt = kilogram_protocol::ordered_dialog_v2::ParsedReceipt2::parse(&raw)?;
                    ensure!(receipt.fields().event == event);
                    println!(
                        "REPLY_RECEIVER_STORE event={} receipt={}",
                        hex(&event),
                        hex(&receipt.id())
                    );
                    Ok(true)
                })
                .await
        },
    )
    .await?;
    ready(
        "Reply sender durably acknowledged and released its debt",
        async || {
            actors.handles[1]
                .call(move |owner| {
                    Ok(
                        owner.repository.request_delivery(receiver, request)? == Some(2)
                            && owner.repository.counts(receiver)?.debt == 0,
                    )
                })
                .await
        },
    )
    .await?;
    actors.handles[0].call(move |owner| {
        let scope = direct_scope(owner, sender)?;
        let row = owner.repository.history_point(sender, event)?.context("Readable reply")?;
        ensure!(row.text == body && row.reply == Some(target.reference()) && row.request == request);
        let before = owner.repository.reading_summaries(&[scope], Some(scope))?.pop().flatten().context("Reply reading")?;
        let view = owner.preview_reply(scope, before.binding, event)?;
        ensure!(view["text"] == "Исправный оригинал"
            && view["version"] == serde_json::to_value(wire::Version::OriginalText)?);
        let token = parse_id(view["token"].as_str().context("Reply Open token")?)?;
        let point = owner.reply_preview_point(scope, before.binding, token)?;
        ensure!(point.event() == original);
        ensure!(owner.reply_preview_point(scope, before.binding, token).is_err());
        ensure!(owner.repository.reading_summaries(&[scope], Some(scope))?.pop().flatten() == Some(before));
        let summary = owner.repository.reading_summaries(&[scope], Some(scope))?.pop().flatten().context("Reply reading")?;
        crate::peer_chat::desktop::assert_delayed_reply_response(scope, summary, event, &view)?;
        let reply_target = captured(owner, scope, event, wire::Version::OriginalText)?;
        ensure!(reply_target.reference().event == event);
        println!("REPLY_DIRECT original={} reply={} request={} exact_version=true typed_readback=true durable_ack=true preview_unread_unchanged=true",
            hex(&original), hex(&event), hex(&request));
        Ok(())
    }).await?;
    #[cfg(feature = "verification-revision-fixture")]
    if terminal_only {
        terminal_and_quota(actors, sender, receiver, target).await?;
    }
    actors.handles[1]
        .call(move |owner| {
            let text = wire::Text {
                target: target.reference(),
                body: body.into(),
            };
            let before = owner.direct_reply_status(receiver, request, &text)?;
            ensure!(before["state"] == "event" && before["event"] == hex(&event));
            if !terminal_only {
                owner.recover()?;
            }
            ensure!(owner.direct_reply_status(receiver, request, &text)? == before);
            ensure!(owner.repository.request_delivery(receiver, request)? == Some(2));
            ensure!(owner.repository.counts(receiver)?.debt == 0);
            println!(
                "REPLY_SENDER_REOPEN request={} event={} delivery=2 debt=0",
                hex(&request),
                hex(&event)
            );
            Ok(())
        })
        .await?;
    Ok(())
}

#[cfg(feature = "verification-revision-fixture")]
async fn terminal_and_quota(
    actors: &Accounts,
    reader: u8,
    lane: u8,
    target: wire::CapturedTarget,
) -> Result<()> {
    let request = [231; 16];
    let later = [232; 16];
    let later_text = "Обычный текст после закрытия очереди ответа";
    actors.handles[1].call(move |owner| {
        let body = wire::Text { target: target.reference(), body: "Намерение до смены эпохи".into() };
        let baseline = owner.repository.counts(lane)?;
        let frontier = owner.repository.frontiers(lane)?;
        let credits = owner.repository.verification_reply_reserved(lane)?;
        owner.repository.verification_scoped_quota(lane, true)?;
        let generation = owner.repository.generation();
        let refused = owner.queue_direct_reply(lane, request, target, body.body.clone());
        ensure!(matches!(refused.err().as_ref().and_then(|error| error.downcast_ref::<db::Error>()),
            Some(db::Error::Quota)), "Expected shared quota refusal");
        ensure!(owner.repository.generation() == generation);
        ensure!(owner.direct_reply_status(lane, request, &body)?["state"] == "absent");
        owner.repository.verification_scoped_quota(lane, false)?;

        let queued = owner.queue_direct_reply(lane, request, target, body.body.clone())?;
        ensure!(queued["state"] == "queued" && queued["event"].is_null());
        ensure!(owner.repository.counts(lane)?.queued == baseline.queued + 1);
        ensure!(owner.repository.verification_reply_reserved(lane)? == credits + db::FRAME_CREDIT);

        let before = owner.repository.generation();
        let watermark = owner.clock_high_water.swap(now()? + 300, Ordering::AcqRel);
        let transient = owner.materialize(lane);
        owner.clock_high_water.store(watermark, Ordering::Release);
        ensure!(transient.is_err() && owner.repository.generation() == before);
        ensure!(owner.direct_reply_status(lane, request, &body)? == queued);

        let epoch = owner.snapshot(lane)?.head.epoch.context("Current reply epoch")?;
        let successor = kilogram_protocol::groups_v1::digest(b"reply retirement fixture", &epoch);
        owner.repository.verification_revision_epoch(lane, epoch, successor)?;
        let retired = owner.materialize(lane);
        owner.repository.verification_revision_epoch(lane, successor, epoch)?;
        ensure!(retired?);
        let terminal = owner.direct_reply_status(lane, request, &body)?;
        ensure!(terminal["state"] == "terminal" && terminal["event"].is_null());
        ensure!(terminal["queue_sequence"] == queued["queue_sequence"]);
        ensure!(owner.repository.counts(lane)?.queued == baseline.queued);
        ensure!(owner.repository.verification_reply_reserved(lane)? == credits);
        let after = owner.repository.frontiers(lane)?;
        ensure!(after.next == frontier.next && after.tails == frontier.tails);
        owner.recover()?;
        ensure!(owner.queue_direct_reply(lane, request, target, body.body)? == terminal);
        println!("REPLY_TERMINAL_STATE request={} quota_rollback=true transient_retained=true credit_released=true no_ordinal_spent=true terminal_reopen=true", hex(&request));
        Ok(())
    }).await?;
    ready("Both Direct endpoints re-established the exact current lease after reply retirement", async || {
        for (actor, context) in [(0, reader), (1, lane)] {
            let live = actors.handles[actor].call(move |owner| {
                let snapshot = owner.snapshot(context)?;
                Ok(owner.live_lease(context, &snapshot).is_ok())
            }).await?;
            if !live {
                return Ok(false);
            }
        }
        Ok(true)
    }).await?;
    actors.handles[1].call(move |owner| {
        owner.queue(lane, later, later_text.into())?;
        Ok(())
    }).await?;
    let mut event = None;
    ready("Ordinary original materialized after typed reply retirement", async || {
        event = actors.handles[1].call(move |owner| {
            Ok(owner.repository.request(lane, later)?.and_then(|(receipt, _)| receipt.event))
        }).await?;
        Ok(event.is_some())
    }).await?;
    let event = event.context("Ordinary successor original")?;
    ready("Receiver stored the ordinary successor and its exact receipt", async || {
        actors.handles[0].call(move |owner| {
            let Some(row) = owner.repository.history_point(reader, event)? else { return Ok(false); };
            ensure!(row.request == later && row.text == later_text && row.reply.is_none());
            let raw = owner.repository.receipt(reader, row.role, row.ordinal)?.context("Ordinary successor receipt")?;
            let receipt = kilogram_protocol::ordered_dialog_v2::ParsedReceipt2::parse(&raw)?;
            ensure!(receipt.fields().event == event);
            println!("REPLY_TERMINAL_NEXT_RECEIPT request={} event={} receipt={}", hex(&later), hex(&event), hex(&receipt.id()));
            Ok(true)
        }).await
    }).await?;
    ready("Sender acknowledged the stored ordinary successor and released its debt", async || {
        actors.handles[1].call(move |owner| {
            Ok(owner.repository.request_delivery(lane, later)? == Some(2) && owner.repository.counts(lane)?.debt == 0)
        }).await
    }).await?;
    println!("REPLY_TERMINAL request={} next={} quota_rollback=true transient_retained=true credit_released=true no_ordinal_spent=true terminal_reopen=true ordinary_ack=true", hex(&request), hex(&event));
    Ok(())
}

async fn rooms(actors: &Accounts, slots: &[Vec<u8>]) -> Result<()> {
    for (node, lane) in [(0, slots[0][0]), (1, slots[1][0])] {
        support(actors, node, lane).await?;
    }
    for (index, kind) in [Kind::Group, Kind::Channel].into_iter().enumerate() {
        let root = actors._dir.path().join("a/root");
        let room = actors.handles[0]
            .call(move |owner| {
                owner.create_scoped_room(
                    &root,
                    [210 + index as u8; 16],
                    format!("Reply fixture {kind:?}"),
                    kind,
                )
            })
            .await?;
        let member = add_scoped_member(actors, room, slots[0][0], 1, 1).await?;
        let head = member.head;
        let request = [216 + index as u8; 16];
        let original = actors.handles[0]
            .call(move |owner| {
                let record = owner.group_record_exact(room, head)?;
                if kind == Kind::Channel {
                    let audience = owner
                        .repository
                        .revision_roster(room, head)?
                        .context("Channel membership")?
                        .audience;
                    owner.publish_channel_text(
                        room,
                        audience,
                        request,
                        [218; 32],
                        "Room original".into(),
                    )
                } else {
                    owner.send_group(record.id(), head, request, "Room original".into())
                }
            })
            .await?;
        wait_room_message(&actors.handles[1], room, original).await?;
        if kind == Kind::Channel {
            actors.handles[1]
                .call(move |owner| {
                    ensure!(
                        owner
                            .capture_reply_target(
                                Target::Room(room),
                                original,
                                wire::Version::OriginalText
                            )
                            .is_err()
                    );
                    Ok(())
                })
                .await?;
        }
        let (sender, receiver) = if kind == Kind::Channel {
            (0, 1)
        } else {
            (1, 0)
        };
        let request = [221 + index as u8; 16];
        let reply = actors.handles[sender]
            .call(move |owner| {
                let target = captured(
                    owner,
                    Target::Room(room),
                    original,
                    wire::Version::OriginalText,
                )?;
                let wire::CapturedTarget::Room {
                    reference,
                    audience,
                    ..
                } = target
                else {
                    unreachable!()
                };
                let body = wire::Text {
                    target: reference,
                    body: "Same room reply".into(),
                };
                let reply = if kind == Kind::Channel {
                    owner.publish_channel_reply(room, audience, request, [219; 32], body.clone())?
                } else {
                    owner.send_group_reply(room, head, request, body.clone())?
                };
                owner.recover()?;
                let found = if kind == Kind::Channel {
                    owner.channel_reply_request(room, audience, request, [219; 32], &body)?
                } else {
                    owner.group_reply_status(room, head, request, body)?
                };
                ensure!(found == Some(reply));
                Ok(reply)
            })
            .await?;
        wait_room_message(&actors.handles[receiver], room, reply).await?;
        actors.handles[receiver]
            .call(move |owner| {
                let scope = Target::Room(room);
                let before = owner
                    .repository
                    .reading_summaries(&[scope], Some(scope))?
                    .pop()
                    .flatten()
                    .context("Room summary")?;
                let view = owner.preview_reply(scope, before.binding, reply)?;
                ensure!(view["text"] == "Room original");
                let token = parse_id(view["token"].as_str().context("Room reply token")?)?;
                ensure!(
                    owner
                        .reply_preview_point(scope, before.binding, token)?
                        .event()
                        == original
                );
                println!(
                    "REPLY_ROOM kind={kind:?} room={} original={} reply={} request={}",
                    hex(&room),
                    hex(&original),
                    hex(&reply),
                    hex(&request)
                );
                Ok(())
            })
            .await?;
    }
    Ok(())
}

fn run_fixture(terminal_only: bool) -> Result<()> {
    std::thread::Builder::new()
        .name("kilogram-reply-fixture".into())
        .stack_size(8 * 1024 * 1024)
        .spawn(move || {
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()?
                .block_on(async {
                    let OnlineScoped {
                        mut actors, slots, ..
                    } = online_scoped_accounts_features(false, false, true, true, false).await?;
                    let result = async {
                        direct(&actors, slots[0][0], slots[1][0], slots[1][1], terminal_only).await?;
                        if !terminal_only {
                            rooms(&actors, &slots).await?;
                        }
                        Ok(())
                    }
                    .await;
                    let cleanup = actors.close().await;
                    if cleanup.is_ok() {
                        println!("REPLY_CLEAN actors=3");
                    }
                    result.and(cleanup)
                })
        })?
        .join()
        .map_err(|_| anyhow::anyhow!("Reply fixture panicked"))?
}

#[test]
fn message_replies_scoped_direct_group_channel() -> Result<()> {
    run_fixture(false)
}

#[cfg(feature = "verification-revision-fixture")]
#[test]
fn message_replies_scoped_quota_retirement_and_ack() -> Result<()> {
    run_fixture(true)
}
