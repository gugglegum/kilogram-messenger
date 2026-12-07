use super::*;
use crate::ordered_dialog::runtime2::account::ImagePreviewFixture as Slot;
use kilogram_runtime_ipc::account3::preview::{Refusal, Reply, Request, Source, Target, Ticket};

async fn request(slot: &mut Slot, owner: &Handle2, value: Request) -> Result<Reply> {
    let response = slot.dispatch(owner, value).await?;
    let packet = kilo_protocol_frame(&response)?;
    Ok(postcard::from_bytes(&packet)?)
}

fn kilo_protocol_frame(response: &[u8]) -> Result<Vec<u8>> {
    ensure!(response.len() <= 48 * 1024);
    let value = kilogram_protocol::ordered_dialog_v2::decode(response, 48 * 1024)?;
    let fields = value.fields(3)?;
    ensure!(fields[0].uint()? == 3 && fields[1].uint()? == 5);
    Ok(fields[2].bytes()?.to_vec())
}

async fn parts(slot: &mut Slot, owner: &Handle2, ticket: Ticket, size: usize) -> Result<Vec<u8>> {
    let mut buffer = Vec::new();
    while buffer.len() < size {
        let offset = buffer.len() as u32;
        let mut part = None;
        ready("preview wire portion", async || {
            let reply = request(slot, owner, Request::Read { ticket, offset }).await?;
            match &reply {
                Reply::Loading => Ok(false),
                Reply::Part {
                    ticket: returned,
                    offset: returned_offset,
                    encoded,
                } if *returned == ticket && *returned_offset == offset => {
                    ensure!(!encoded.is_empty() && encoded.len() <= 32 * 1024);
                    part = Some(encoded.clone());
                    Ok(true)
                }
                _ => anyhow::bail!("Missing exact preview bytes"),
            }
        })
        .await?;
        buffer.extend(part.context("Preview part")?);
    }
    ensure!(buffer.len() == size);
    Ok(buffer)
}

async fn exercise(actors: &Accounts, slots: &[Vec<u8>]) -> Result<()> {
    let sender = &actors.handles[0];
    let receiver = &actors.handles[2];
    let target = slots[2][0];
    let origin = slots[0][2];
    actors.wait(2, target, 2).await?;
    scoped_direct_file(actors, origin, target).await?;
    // Close the helper's two settled Save As operations through the same Owner
    // API as the UI before testing removal. Open exports fence removal as well.
    receiver
        .call(move |owner| {
            for id in [[63; 32], [65; 32]] {
                ensure!(owner.file_export_status(target, id)?.0 == "saved");
                owner
                    .acknowledge_file_export(target, id, false)
                    .context("Close the exact completed fixture export")?;
            }
            Ok(())
        })
        .await?;
    let event = sender
        .call(move |owner| {
            owner
                .repository
                .request_body(origin, [63; 16])?
                .and_then(|(outcome, _)| outcome.event)
                .context("File original")
        })
        .await?;
    let (source, generation) = receiver
        .call(move |owner| {
            let target = owner
                .snapshot(target)?
                .context_ref
                .context("Scoped context")?;
            let slot = owner.repository.resolve_context(target)?.ordinal();
            let copy = owner
                .copy_for_event(slot, event)?
                .context("Verified copy")?;
            ensure!(matches!(copy.state, db::AttachmentState::Verified { .. }));
            Ok((
                Source {
                    target: Target::Direct {
                        relationship: target.relationship,
                        context: target.context,
                    },
                    event,
                    object: copy.object,
                    attachment: copy.attachment,
                    revision: copy.revision,
                },
                owner.repository.generation(),
            ))
        })
        .await?;

    let (release, hold) = std::sync::mpsc::channel();
    let barrier = receiver
        .call(move |owner| {
            owner.file_io()?.submit(move |_, _| {
                hold.recv_timeout(std::time::Duration::from_secs(8))?;
                Ok(())
            })
        })
        .await?;

    let mut slot = Slot::new([181; 32]);
    let lost = [182; 16];
    let rejected = Source {
        revision: source.revision + 1,
        ..source
    };
    ensure!(matches!(
        request(
            &mut slot,
            receiver,
            Request::Begin {
                nonce: [183; 16],
                source: rejected
            }
        )
        .await?,
        Reply::Refused(Refusal::SourceChanged)
    ));
    let _lost_begin = slot
        .dispatch(
            receiver,
            Request::Begin {
                nonce: lost,
                source,
            },
        )
        .await?;
    receiver
        .call(move |owner| {
            ensure!(owner.file_has_reader(source.object));
            ensure!(
                owner
                    .retire_file(target, source.object, source.revision)
                    .is_err()
            );
            Ok(())
        })
        .await?;
    ensure!(matches!(
        request(&mut slot, receiver, Request::Cancel { nonce: lost }).await?,
        Reply::Cancelled
    ));
    let next = [184; 16];
    ensure!(matches!(
        request(
            &mut slot,
            receiver,
            Request::Begin {
                nonce: next,
                source
            }
        )
        .await?,
        Reply::Refused(Refusal::Busy)
    ));
    release.send(())?;
    barrier.await??;

    let mut begun = None;
    ready("cancelled reader drains before next preview", async || {
        let reply = request(
            &mut slot,
            receiver,
            Request::Begin {
                nonce: next,
                source,
            },
        )
        .await?;
        match reply {
            Reply::Refused(Refusal::Busy) => Ok(false),
            Reply::Begun {
                ticket,
                total,
                digest,
            } => {
                begun = Some((ticket, total, digest));
                Ok(true)
            }
            _ => anyhow::bail!("Preview refused after read lease cleanup"),
        }
    })
    .await?;
    let (ticket, total, digest) = begun.context("Verified preview")?;
    let wrong = Ticket {
        instance: [185; 32],
        ..ticket
    };
    ensure!(matches!(
        request(
            &mut slot,
            receiver,
            Request::Read {
                ticket: wrong,
                offset: 0
            }
        )
        .await?,
        Reply::Refused(Refusal::Expired)
    ));
    let bytes = parts(&mut slot, receiver, ticket, total as usize).await?;
    let expected = std::fs::read(actors._dir.path().join("scoped-source.bin"))?;
    ensure!(bytes == expected && *blake3::hash(&expected).as_bytes() == digest);
    ensure!(
        matches!(request(&mut slot, receiver, Request::Seal { ticket }).await?, Reply::Sealed(returned) if returned == ticket)
    );
    receiver
        .call(move |owner| {
            ensure!(owner.repository.generation() == generation);
            ensure!(!owner.file_has_reader(source.object));
            Ok(())
        })
        .await?;

    let Reply::Begun {
        ticket: abandoned, ..
    } = request(
        &mut slot,
        receiver,
        Request::Begin {
            nonce: [188; 16],
            source,
        },
    )
    .await?
    else {
        anyhow::bail!("Missing abandoned preview attempt");
    };
    let until = std::time::Instant::now() + std::time::Duration::from_secs(31);
    let mut unrelated = 0;
    while std::time::Instant::now() < until {
        receiver
            .call(move |owner| Ok(owner.file_view(target)?))
            .await?;
        slot.maintain();
        unrelated += 1;
        tokio::time::sleep(std::time::Duration::from_millis(60)).await;
    }
    ensure!(
        unrelated > 100
            && matches!(
                request(
                    &mut slot,
                    receiver,
                    Request::Read {
                        ticket: abandoned,
                        offset: 0
                    }
                )
                .await?,
                Reply::Refused(Refusal::Expired)
            )
    );
    println!("IMAGE_READ_EXPIRY actual_slot_seconds=31 unrelated_owner_reads={unrelated}");

    let chunk = actors
        ._dir
        .path()
        .join("c/attachments-v1")
        .join(hex(&source.object))
        .join("000");
    let good = std::fs::read(&chunk).context("Read the fixture's committed encrypted part")?;
    std::fs::write(&chunk, &good[..good.len() - 1])?;
    let Reply::Begun { ticket, .. } = request(
        &mut slot,
        receiver,
        Request::Begin {
            nonce: [187; 16],
            source,
        },
    )
    .await?
    else {
        anyhow::bail!("Missing controlled integrity attempt");
    };
    ready(
        "verified storage fails before any preview bytes",
        async || match request(&mut slot, receiver, Request::Read { ticket, offset: 0 }).await? {
            Reply::Loading => Ok(false),
            Reply::Refused(Refusal::Integrity) => Ok(true),
            _ => anyhow::bail!("Corrupted local storage exposed preview bytes"),
        },
    )
    .await?;
    std::fs::write(chunk, good)?;
    receiver
        .call(move |owner| {
            ensure!(owner.repository.generation() == generation);
            ensure!(!owner.file_has_reader(source.object));
            Ok(())
        })
        .await?;

    let nonce = [186; 16];
    let Reply::Begun { ticket, total, .. } =
        request(&mut slot, receiver, Request::Begin { nonce, source }).await?
    else {
        anyhow::bail!("Unable to open exact verified copy again");
    };
    ensure!(parts(&mut slot, receiver, ticket, total as usize).await? == expected);
    receiver
        .call(move |owner| {
            owner
                .retire_file(target, source.object, source.revision)
                .context(
                    "Retire the exact fixture copy after the read lease and exports have closed",
                )
        })
        .await?;
    ensure!(matches!(
        request(&mut slot, receiver, Request::Seal { ticket }).await?,
        Reply::Refused(Refusal::SourceChanged)
    ));
    ready("retirement after verified read", async || {
        receiver
            .call(move |owner| Ok(owner.file_copy(target, source.object).is_err()))
            .await
    })
    .await?;
    println!(
        "IMAGE_READ_BOUNDARIES event={} encoded_bytes={} digest={} cancelled_before_read=true verified_unchanged=true integrity_refused_without_bytes=true retired_before_seal=true",
        hex(&event),
        expected.len(),
        hex(&digest)
    );
    Ok(())
}

#[test]
fn verified_image_preview_owner_boundaries() -> Result<()> {
    std::thread::Builder::new()
        .name("verified-image-preview".into())
        .stack_size(8 * 1024 * 1024)
        .spawn(|| {
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()?
                .block_on(async {
                    let OnlineScoped {
                        mut actors, slots, ..
                    } = online_scoped_accounts(false).await?;
                    let result = exercise(&actors, &slots).await;
                    let cleanup = actors.close().await;
                    if cleanup.is_ok() {
                        println!("IMAGE_READ_CLEAN actors=3");
                    }
                    result.and(cleanup)
                })
        })?
        .join()
        .map_err(|_| anyhow::anyhow!("Preview fixture panicked"))?
}
