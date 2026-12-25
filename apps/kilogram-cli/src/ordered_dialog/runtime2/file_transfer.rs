use super::{admission::Link2, owner::Owner2, runtime::Handle2, *};
use db::{AttachmentChange as Change, AttachmentCopy, AttachmentState as State};
use iroh::endpoint::{Connection, ReadError, ReadExactError, RecvStream, SendStream};
use kilogram_protocol::attachments_v1::{
    CHUNK_SIZE, FeatureKind, FileDescriptor1, FileFeatureProof1, FileFrameHeader as Header, MAX_FRAME,
    MAX_FRAME_HEADER, Part, PartRequest, PeerVerifiedAck1,
};
use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};
use tokio::{sync::mpsc, task::JoinSet};

mod group_parts;

const FILE_LANE: u8 = 1;
const CHUNK_ROUND: Duration = Duration::from_secs(15);
const TRANSFER_RATE: usize = 1024 * 1024;
const WRITE_SEGMENT: usize = 16 * 1024;

pub(super) type Stream = (SendStream, RecvStream);

async fn read_frame(receive: &mut RecvStream, already_routed: bool) -> Result<(Header, Vec<u8>)> {
    if !already_routed {
        let mut lane = [0];
        receive.read_exact(&mut lane).await?;
        ensure!(lane == [FILE_LANE], "File reply lane");
    }
    let mut length = [0; 2];
    receive.read_exact(&mut length).await?;
    let length = usize::from(u16::from_be_bytes(length));
    ensure!(
        (1..=MAX_FRAME_HEADER).contains(&length),
        "File frame header bound"
    );
    let mut raw = vec![0; length];
    receive.read_exact(&mut raw).await?;
    let header = Header::decode(&raw)?;
    ensure!(
        3 + length + header.payload_len() <= MAX_FRAME,
        "File frame bound"
    );
    let mut payload = vec![0; header.payload_len()];
    receive.read_exact(&mut payload).await?;
    let mut trailing = [0];
    ensure!(
        receive.read(&mut trailing).await?.is_none(),
        "Trailing file bytes"
    );
    Ok((header, payload))
}

async fn write_frame(
    send: &mut SendStream,
    link: &Link2,
    header: Header,
    payload: &[u8],
) -> Result<()> {
    write_frame_checked(send, link, header, payload, || Ok(())).await
}

async fn write_frame_checked(
    send: &mut SendStream, link: &Link2, header: Header, payload: &[u8],
    current: impl Fn() -> Result<()>,
) -> Result<()> {
    let check = || -> Result<()> {
        ensure!(
            link.valid.load(Ordering::Acquire) && Instant::now() < link.deadline,
            "File stream lease expired"
        );
        current()
    };
    check()?;
    let raw = header.encode()?;
    ensure!(
        header.payload_len() == payload.len() && 3 + raw.len() + payload.len() <= MAX_FRAME,
        "File frame length"
    );
    send.set_priority(-1)?;
    send.write_all(&[FILE_LANE]).await?;
    send.write_all(&(raw.len() as u16).to_be_bytes()).await?;
    send.write_all(&raw).await?;
    for segment in payload.chunks(WRITE_SEGMENT) {
        check()?;
        send.write_all(segment).await?;
    }
    check()?;
    send.finish()?;
    Ok(())
}

fn deadline(link: &Link2) -> tokio::time::Instant {
    tokio::time::Instant::from_std(link.deadline.min(Instant::now() + CHUNK_ROUND))
}

pub(super) async fn negotiate(
    handle: &Handle2,
    connection: &Connection,
    link: &Link2,
) -> Result<()> {
    if link.c % 2 == 1 && super::group_transfer::supports_reactions(connection)
        && negotiate_secondary(handle, connection, link).await?
    {
        return Ok(());
    }
    let channels = link.c % 2 == 0 && super::group_transfer::supports_channels(connection);
    if super::group_transfer::supports_revisions(connection) {
        if let Err(error) = negotiate_feature(handle, connection, link, FeatureKind::Revision).await {
            eprintln!("revision_not_ready context={} {error:#}", link.c);
        }
    }
    if super::group_transfer::supports_replies(connection) {
        if let Err(error) = negotiate_feature(handle, connection, link, FeatureKind::Reply).await {
            eprintln!("reply_not_ready context={} {error:#}", link.c);
        }
    }
    if super::group_transfer::supports_reactions(connection) {
        if let Err(error) = negotiate_feature(handle, connection, link, FeatureKind::Reaction).await {
            eprintln!("reaction_not_ready context={} {error:#}", link.c);
        }
    }
    if channels {
        negotiate_feature(handle, connection, link, FeatureKind::Channel).await?;
    }
    let direct = negotiate_feature(handle, connection, link, FeatureKind::Direct).await;
    if channels && direct.is_err() {
        // Channel and direct text use the admitted carrier even when a file
        // worker is unavailable. File turns still require their own proofs.
        return Ok(());
    }
    direct?;
    if link.c % 2 == 0 && super::group_transfer::supports_group_files(connection) {
        let files = negotiate_feature(handle, connection, link, FeatureKind::Group).await;
        if !channels {
            files?;
        }
    }
    Ok(())
}

// There is only one incoming file worker per link. A bounded request on
// one stream avoids parallel offers being discarded by that worker.
async fn negotiate_secondary(
    handle: &Handle2,
    connection: &Connection,
    link: &Link2,
) -> Result<bool> {
    #[cfg(all(test, feature = "verification-scoped-fixture"))]
    let start = Instant::now();
    let owned = link.clone();
    let Some(offer) = handle.call(move |owner| owner.offer_secondary(&owned)).await? else {
        return Ok(false);
    };
    #[cfg(all(test, feature = "verification-scoped-fixture"))]
    let offered = start.elapsed().as_micros();
    let response = tokio::time::timeout_at(deadline(link), async {
        let (mut send, mut receive) = connection.open_bi().await?;
        write_frame(&mut send, link, Header::DirectFeatures(offer.encode()?), &[]).await?;
        read_frame(&mut receive, false).await
    }).await??;
    #[cfg(all(test, feature = "verification-scoped-fixture"))]
    let replied = start.elapsed().as_micros();
    let raw = match response {
        (Header::DirectFeatures(raw), _) => raw,
        (Header::DirectFeaturesUnavailable, _) => return Ok(false),
        _ => anyhow::bail!("Expected secondary feature set"),
    };
    let owned = link.clone();
    handle.call(move |owner| {
        owner.finish_secondary(&owned, &raw, Some(&offer))?.context("Lost secondary offer")?;
        Ok(())
    }).await?;
    handle.stored.send_replace(());
    #[cfg(all(test, feature = "verification-scoped-fixture"))]
    eprintln!("feature_cost c={} kind=secondary-set offer_us={offered} reply_us={} accept_us={}",
        link.c, replied - offered, start.elapsed().as_micros() - replied);
    Ok(true)
}

async fn negotiate_feature(
    handle: &Handle2, connection: &Connection, link: &Link2, kind: FeatureKind,
) -> Result<()> {
    #[cfg(all(test, feature = "verification-scoped-fixture"))]
    let feature = match kind {
        FeatureKind::Direct => "direct-file",
        FeatureKind::Group => "group-file",
        FeatureKind::Channel => "channel",
        FeatureKind::Revision => "revision",
        FeatureKind::Reply => "reply",
        FeatureKind::Reaction => "reaction",
    };
    #[cfg(all(test, feature = "verification-scoped-fixture"))]
    eprintln!("feature_negotiate_begin c={} kind={feature}", link.c);
    #[cfg(all(test, feature = "verification-scoped-fixture"))]
    let start = Instant::now();
    let owned = link.clone();
    let offer = handle.call(move |owner| match kind {
        FeatureKind::Channel => owner.offer_channel(&owned),
        FeatureKind::Revision => owner.offer_revision_support(&owned),
        FeatureKind::Reply => owner.offer_reply_support(&owned),
        FeatureKind::Reaction => owner.offer_reaction_support(&owned),
        _ => owner.offer_files(&owned, kind == FeatureKind::Group),
    }).await?;
    #[cfg(all(test, feature = "verification-scoped-fixture"))]
    let offered = start.elapsed().as_micros();
    let response = tokio::time::timeout_at(deadline(link), async {
        let (mut send, mut receive) = connection.open_bi().await?;
        let raw = offer.encode()?;
        let header = feature_header(raw, kind);
        write_frame(&mut send, link, header, &[]).await?;
        read_frame(&mut receive, false).await
    })
    .await??;
    #[cfg(all(test, feature = "verification-scoped-fixture"))]
    let replied = start.elapsed().as_micros();
    let raw = match response {
        (Header::Feature(raw), _) if kind == FeatureKind::Direct => raw,
        (Header::GroupFeature(raw), _) if kind == FeatureKind::Group => raw,
        (Header::ChannelFeature(raw), _) if kind == FeatureKind::Channel => raw,
        (Header::RevisionFeature(raw), _) if kind == FeatureKind::Revision => raw,
        (Header::ReplyFeature(raw), _) if kind == FeatureKind::Reply => raw,
        (Header::ReactionFeature(raw), _) if kind == FeatureKind::Reaction => raw,
        _ => anyhow::bail!("File support reply"),
    };
    let owned = link.clone();
    handle
        .call(move |owner| accept_feature(owner, &owned, &raw, kind, Some(&offer)))
        .await?;
    handle.stored.send_replace(());
    #[cfg(all(test, feature = "verification-scoped-fixture"))]
    {
        eprintln!("feature_cost c={} kind={feature} offer_us={offered} reply_us={} accept_us={}",
            link.c, replied-offered, start.elapsed().as_micros()-replied);
        eprintln!("feature_negotiate_end c={} kind={feature}", link.c);
    }
    Ok(())
}

fn feature_header(raw: Vec<u8>, kind: FeatureKind) -> Header {
    match kind {
        FeatureKind::Direct => Header::Feature(raw),
        FeatureKind::Group => Header::GroupFeature(raw),
        FeatureKind::Channel => Header::ChannelFeature(raw),
        FeatureKind::Revision => Header::RevisionFeature(raw),
        FeatureKind::Reply => Header::ReplyFeature(raw),
        FeatureKind::Reaction => Header::ReactionFeature(raw),
    }
}

fn accept_feature(
    owner: &mut Owner2,
    link: &Link2,
    raw: &[u8],
    kind: FeatureKind,
    offer: Option<&FileFeatureProof1>,
) -> Result<FileFeatureProof1> {
    let proof = FileFeatureProof1::decode_kind(raw, kind)?;
    if let Some(sent) = offer {
        proof.check_response_to(sent)?;
    }
    match kind {
        FeatureKind::Channel => owner.finish_channel_offer(link, proof),
        FeatureKind::Revision => owner.finish_revision_support(link, proof),
        FeatureKind::Reply => owner.finish_reply_support(link, proof),
        FeatureKind::Reaction => owner.finish_reaction_support(link, proof),
        _ => owner.finish_file_offer(link, proof, kind == FeatureKind::Group),
    }
}

pub(super) async fn route(
    handle: &Handle2,
    connection: &Connection,
    link: &Link2,
    data: Option<mpsc::Sender<Stream>>,
) -> Result<()> {
    let mut jobs = JoinSet::new();
    let mut groups = JoinSet::new();
    loop {
        tokio::select! {
            stream = connection.accept_bi() => {
                let (send, mut receive) = stream?;
                let mut lane = [0];
                match tokio::time::timeout(Duration::from_secs(1), receive.read_exact(&mut lane)).await {
                    Ok(Ok(())) => (),
                    // Closing a stream before its lane byte leaves no frame to
                    // dispatch. Drop that stream and keep the admitted link.
                    Ok(Err(ReadExactError::FinishedEarly(0) | ReadExactError::ReadError(ReadError::Reset(_))))
                    | Err(_) => continue,
                    Ok(Err(error)) => return Err(error.into()),
                }
                match lane[0] {
                    0 => {
                        send.set_priority(0)?;
                        data.as_ref().context("Unexpected inbound data lane")?.try_send((send, receive))?;
                    }
                    FILE_LANE if jobs.is_empty() => {
                        let handle = handle.clone();
                        let link = link.clone();
                        jobs.spawn(async move {
                            let observed = tokio::time::timeout_at(deadline(&link), serve(&handle, &link, send, receive)).await;
                            match &observed {
                                Ok(Err(error)) => super::timing::link_branch_error(&link, 11, error),
                                Err(_) => super::timing::event(super::timing::Event::LinkBranchError, link.c, 11 << 8 | 1 << 2),
                                Ok(Ok(())) => (),
                            }
                        });
                    }
                    FILE_LANE => drop((send, receive)),
                    super::group_transfer::LANE if super::group_transfer::supports_groups(connection) => {
                        if groups.is_empty() {
                            let handle = handle.clone();
                            let link = link.clone();
                            groups.spawn(async move {
                                if let Err(error) = super::group_transfer::serve(&handle, &link, send, receive).await
                                    && handle.diagnostics.enabled()
                                {
                                    eprintln!("group_serve_refused {error}");
                                }
                            });
                        }
                    }
                    _ => anyhow::bail!("Unknown stream lane"),
                }
            }
            item = jobs.join_next(), if !jobs.is_empty() => { item.transpose()?; }
            item = groups.join_next(), if !groups.is_empty() => { item.transpose()?; }
        }
    }
}

async fn serve(
    handle: &Handle2,
    link: &Link2,
    mut send: SendStream,
    mut receive: RecvStream,
) -> Result<()> {
    let (header, _) = read_frame(&mut receive, true).await?;
    match header {
        feature @ (Header::Feature(_) | Header::GroupFeature(_) | Header::ChannelFeature(_) | Header::RevisionFeature(_) | Header::ReplyFeature(_) | Header::ReactionFeature(_)) => {
            let (raw, kind) = match feature {
                Header::Feature(raw) => (raw, FeatureKind::Direct),
                Header::GroupFeature(raw) => (raw, FeatureKind::Group),
                Header::ChannelFeature(raw) => (raw, FeatureKind::Channel),
                Header::RevisionFeature(raw) => (raw, FeatureKind::Revision),
                Header::ReplyFeature(raw) => (raw, FeatureKind::Reply),
                Header::ReactionFeature(raw) => (raw, FeatureKind::Reaction),
                _ => unreachable!(),
            };
            let owned = link.clone();
            let proof = handle
                .call(move |owner| accept_feature(owner, &owned, &raw, kind, None))
                .await?;
            handle.stored.send_replace(());
            let raw = proof.encode()?;
            let header = feature_header(raw, kind);
            write_frame(&mut send, link, header, &[]).await
        }
        Header::DirectFeatures(raw) => {
            ensure!(link.c % 2 == 1, "Secondary features on primary link");
            let owned = link.clone();
            let response = handle.call(move |owner| owner.finish_secondary(&owned, &raw, None)).await?;
            let reply = if let Some(proofs) = response {
                handle.stored.send_replace(());
                Header::DirectFeatures(proofs)
            } else {
                Header::DirectFeaturesUnavailable
            };
            write_frame(&mut send, link, reply, &[]).await
        }
        Header::Pull(request) => {
            let _permit = handle.file_serve.acquire().await?;
            let started = Instant::now();
            let owned = link.clone();
            let Some(((io, object, descriptor, cancelled), reader)) = handle
                .call_file(move |owner| {
                    let Some(source) = owner.serve_file(&owned, request)? else { return Ok(None) };
                    let reader = owner.file_read_lease(source.1)?;
                    Ok(Some((source, reader)))
                })
                .await?
            else {
                return write_frame(&mut send, link, Header::Unavailable(request), &[]).await;
            };
            let io_cancelled = cancelled.clone();
            let io_reader = reader.clone();
            let part = io
                .submit(move |store, _| {
                    let _reader = io_reader;
                    ensure!(!io_cancelled.load(Ordering::Acquire), "File copy removed");
                    match request.part {
                        Part::Manifest => Ok(store.read_manifest(object, &descriptor)?),
                        Part::Chunk(index) => {
                            let manifest = store.read_open_manifest(object, &descriptor)?;
                            Ok(store.read_chunk(object, &manifest, index)?)
                        }
                    }
                })?
                .await??;
            hooks::hold_file_read(&object, "direct").await?;
            let owned = link.clone();
            handle
                .call_file(move |owner| owner.file_link(&owned).map(|_| ()))
                .await?;
            ensure!(!cancelled.load(Ordering::Acquire), "File copy removed");
            write_frame(
                &mut send,
                link,
                Header::Part {
                    request,
                    length: part.len(),
                },
                &part,
            )
            .await?;
            pace(started, part.len()).await;
            drop(reader);
            Ok(())
        }
        Header::Verified(ack) => {
            let request = ack.request;
            let owned = link.clone();
            handle
                .call(move |owner| owner.receive_file_ack(&owned, ack))
                .await?;
            if hooks::file_fixture("withhold-file-verification", &request.event, "direct")? {
                return Ok(());
            }
            write_frame(&mut send, link, Header::AckStored(request), &[]).await
        }
        Header::GroupPull(request) => group_parts::serve(handle, link, &mut send, request).await,
        Header::GroupVerified(ack) => {
            let request = ack.data.request;
            let owned = link.clone();
            handle.call(move |owner| owner.receive_group_file_ack(&owned, ack)).await?;
            if hooks::file_fixture("withhold-file-verification", &request.event, "room")? {
                return Ok(());
            }
            write_frame(&mut send, link, Header::GroupAckStored(request), &[]).await
        }
        _ => anyhow::bail!("Unexpected incoming attachment frame"),
    }
}

async fn pace(started: Instant, bytes: usize) {
    let period = Duration::from_micros((bytes * 1_000_000 / TRANSFER_RATE) as u64);
    if let Some(remaining) = period.checked_sub(started.elapsed()) {
        tokio::time::sleep(remaining).await;
    }
}

enum Next {
    Pull(PartRequest),
    Verify,
    Report(PeerVerifiedAck1),
}

struct Transfer {
    copy: AttachmentCopy,
    descriptor: FileDescriptor1,
    next: Next,
    cancelled: Arc<AtomicBool>,
}

async fn download_io_result<T>(
    handle: &Handle2,
    link: &Link2,
    object: Id,
    revision: u64,
    result: Result<T>,
) -> Result<Option<T>> {
    use db::{DownloadProblem, attachment_store::AttachmentIoError};
    let Err(error) = result else {
        return result.map(Some);
    };
    let reason = match error.downcast_ref::<AttachmentIoError>() {
        Some(AttachmentIoError::Io(_)) => DownloadProblem::Storage,
        Some(AttachmentIoError::PartCleanup { .. }) => DownloadProblem::Cleanup,
        Some(
            AttachmentIoError::ContentMismatch
            | AttachmentIoError::InvalidObject
            | AttachmentIoError::Cipher(_)
            | AttachmentIoError::Metadata(_),
        ) => DownloadProblem::Integrity,
        _ => return Err(error),
    };
    let link = link.clone();
    handle
        .call_file(move |owner| {
            owner.file_link(&link)?;
            owner.note_file_problem(link.c, object, revision, reason)
        })
        .await?;
    Ok(None)
}

pub(super) async fn pull(handle: &Handle2, connection: &Connection, link: &Link2) -> Result<()> {
    let mut previous = None;
    let mut previous_group = None;
    let groups = super::group_transfer::supports_group_files(connection);
    let mut changes = handle.stored.subscribe();
    let mut direct_ready = true;
    let mut group_ready = groups;
    let mut group_turn = false;
    let mut pace_next = false;
    loop {
        if !direct_ready && !group_ready {
            tokio::select! {
                _ = connection.closed() => anyhow::bail!("File connection ended"),
                _ = tokio::time::sleep_until(link.deadline.into()) => anyhow::bail!("File lease expired"),
                result = changes.changed() => result.context("File owner stopped")?,
            }
            direct_ready = true;
            group_ready = groups;
        }
        // Keep the transfer pacing only after actual work. Subscribe before
        // inspecting either source, including the final empty scan.
        if pace_next {
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        pace_next = false;
        if changes.has_changed()? {
            changes.borrow_and_update();
            direct_ready = true;
            group_ready = groups;
        }
        ensure!(
            Instant::now() < link.deadline && link.valid.load(Ordering::Acquire),
            "File pull lease expired"
        );
        group_turn = !group_turn;
        if group_ready && (group_turn || !direct_ready) {
            match group_parts::pull_one(handle, connection, link, &mut previous_group).await? {
                Some(true) => {
                    pace_next = true;
                    continue;
                }
                Some(false) => pace_next = true,
                None => group_ready = false,
            }
        }
        if !direct_ready {
            continue;
        }
        let owned = link.clone();
        let Some((io, transfer)) = handle
            .call_file(move |owner| owner.next_file_pull(&owned, previous))
            .await?
        else {
            direct_ready = false;
            continue;
        };
        pace_next = true;
        previous = Some(transfer.copy.object);
        let _permit = tokio::time::timeout_at(deadline(link), handle.file_pull.acquire()).await??;
        let started = Instant::now();
        let result = tokio::time::timeout_at(deadline(link), async {
            let object = transfer.copy.object;
            let revision = transfer.copy.revision;
            let descriptor = transfer.descriptor;
            let cancelled = transfer.cancelled;
            let owned = link.clone();
            handle
                .call_file(move |owner| {
                    owner.file_link(&owned)?;
                    ensure!(
                        owner.file_copy(owned.c, object)?.revision == revision,
                        "File download changed"
                    );
                    Ok(())
                })
                .await?;
            let (change, bytes) = match transfer.next {
                Next::Report(ack) => {
                    let request = ack.request;
                    let (mut send, mut receive) = connection.open_bi().await?;
                    write_frame(&mut send, link, Header::Verified(ack), &[]).await?;
                    let response = read_frame(&mut receive, false).await?;
                    ensure!(
                        matches!(response.0, Header::AckStored(echo) if echo == request),
                        "File verification reply scope"
                    );
                    (Change::VerificationReported { object, revision }, 0)
                }
                Next::Verify => {
                    let result = io
                        .submit(move |store, stop| {
                            Ok(store.verify(object, &descriptor, || {
                                stop.load(Ordering::Acquire) || cancelled.load(Ordering::Acquire)
                            })?)
                        })?
                        .await?;
                    if download_io_result(handle, link, object, revision, result)
                        .await?
                        .is_none()
                    {
                        return Ok(());
                    }
                    (Change::Verified { object, revision }, 0)
                }
                Next::Pull(request) => {
                    let (mut send, mut receive) = connection.open_bi().await?;
                    write_frame(&mut send, link, Header::Pull(request), &[]).await?;
                    let (header, bytes) = read_frame(&mut receive, false).await?;
                    if matches!(header, Header::Unavailable(echo) if echo == request) {
                        let owned = link.clone();
                        handle
                            .call_file(move |owner| {
                                owner.file_link(&owned)?;
                                owner.note_file_problem(
                                    owned.c,
                                    object,
                                    revision,
                                    db::DownloadProblem::Unavailable,
                                )
                            })
                            .await?;
                        return Ok(());
                    }
                    let Header::Part {
                        request: returned, ..
                    } = header
                    else {
                        anyhow::bail!("Attachment part unavailable")
                    };
                    ensure!(request == returned, "Attachment part reply scope");
                    let length = bytes.len();
                    let result = io
                        .submit(move |store, _| {
                            ensure!(!cancelled.load(Ordering::Acquire), "File download removed");
                            store.reopen_download(object)?;
                            match request.part {
                                Part::Manifest => {
                                    store.store_uncommitted_manifest(
                                        object,
                                        &descriptor,
                                        &bytes,
                                    )?;
                                    Ok(Change::ManifestStored { object, revision })
                                }
                                Part::Chunk(index) => {
                                    let manifest = store.read_open_manifest(object, &descriptor)?;
                                    store.store_uncommitted_chunk(
                                        object,
                                        &descriptor,
                                        &manifest,
                                        index,
                                        &bytes,
                                    )?;
                                    Ok(Change::ChunkStored {
                                        object,
                                        revision,
                                        index,
                                    })
                                }
                            }
                        })?
                        .await?;
                    let Some(change) =
                        download_io_result(handle, link, object, revision, result).await?
                    else {
                        return Ok(());
                    };
                    (change, length)
                }
            };
            let owned = link.clone();
            handle
                .call_file(move |owner| {
                    owner.file_link(&owned)?;
                    owner.change_file(change)
                })
                .await?;
            pace(started, bytes).await;
            Ok::<_, anyhow::Error>(())
        })
        .await;
        if !matches!(result, Ok(Ok(()))) {
            drop(_permit);
            tokio::time::sleep(Duration::from_secs(1)).await;
        }
    }
}

impl Owner2 {
    fn receive_file_ack(&mut self, link: &Link2, ack: PeerVerifiedAck1) -> Result<()> {
        let (_, _, descriptor, _) = self
            .serve_file(link, ack.request)?
            .context("Missing outgoing attachment")?;
        let (snapshot, current) = self.file_link(link)?;
        ensure!(
            ack.size == descriptor.metadata.size() && ack.digest == descriptor.plaintext_digest,
            "File verification content mismatch"
        );
        ack.verify(
            current.peers[usize::from(1 - snapshot.head.role)]
                .certificate()
                .device_id(),
        )?;
        let copy = self
            .copy_for_event(link.c, ack.request.event)?
            .context("Outgoing attachment retired")?;
        if copy.verified_peer.is_none() {
            self.change_file(Change::PeerVerified {
                object: copy.object,
                revision: copy.revision,
                proof: Header::Verified(ack).encode()?,
            })?;
        }
        Ok(())
    }

    fn serve_file(
        &mut self,
        link: &Link2,
        request: PartRequest,
    ) -> Result<
        Option<(
            super::attachments::FileIo,
            Id,
            FileDescriptor1,
            Arc<AtomicBool>,
        )>,
    > {
        let (snapshot, current) = self.file_link(link)?;
        self.current_file_feature(&snapshot, &current)?;
        ensure!(
            request.binding == link.binding && request.context == snapshot.head.context,
            "Attachment request lease/scope"
        );
        let Some(copy) = self.copy_for_event(link.c, request.event)? else {
            return Ok(None);
        };
        let State::Outgoing { request: original } = copy.state else {
            return Ok(None);
        };
        let file = self
            .repository
            .history_file(link.c, request.event)?
            .context("Attachment request history")?
            .event(request.context)?;
        let descriptor = file.descriptor;
        ensure!(
            original == request.original
                && descriptor.attachment_id == request.attachment
                && descriptor.digest()? == request.descriptor,
            "Attachment request identity"
        );
        Ok(Some((
            self.file_io()?,
            copy.object,
            descriptor,
            self.copy_cancellation(copy.object)?,
        )))
    }

    fn next_file_pull(
        &mut self,
        link: &Link2,
        previous: Option<Id>,
    ) -> Result<Option<(super::attachments::FileIo, Transfer)>> {
        let mut copies = self.repository.attachment_copies()?;
        copies.sort_unstable_by_key(|copy| {
            (previous.is_some_and(|id| copy.object <= id), copy.object)
        });
        for copy in copies {
            if copy.context != link.c {
                continue;
            }
            let (event, part, report) = match copy.state {
                State::Downloading {
                    event,
                    manifest,
                    chunks,
                    paused: false,
                } => {
                    let part = if manifest {
                        (0..copy.size.div_ceil(CHUNK_SIZE as u64) as usize)
                            .find(|index| chunks[index / 64] & (1 << (index % 64)) == 0)
                            .map(Part::Chunk)
                    } else {
                        Some(Part::Manifest)
                    };
                    (event, part, false)
                }
                State::Verified { event } if !copy.verification_reported => {
                    (event, Some(Part::Manifest), true)
                }
                _ => continue,
            };
            // Idle links need no policy or signature verification on each poll.
            // A selected operation still validates the current lease and proof.
            let (snapshot, current) = self.file_link(link)?;
            if self.current_file_feature(&snapshot, &current).is_err() {
                return Ok(None);
            }
            let row = self
                .repository
                .history_point(link.c, event)?
                .context("Missing download history")?;
            let descriptor = self
                .repository
                .history_file(link.c, event)?
                .context("Missing download descriptor")?
                .event(snapshot.head.context)?
                .descriptor;
            let next = match part {
                Some(part) => {
                    let request = PartRequest {
                        binding: link.binding,
                        context: snapshot.head.context,
                        event,
                        attachment: descriptor.attachment_id,
                        descriptor: descriptor.digest()?,
                        original: row.request,
                        part,
                    };
                    if report {
                        Next::Report(PeerVerifiedAck1::sign(
                            request,
                            descriptor.plaintext_digest,
                            descriptor.metadata.size(),
                            self.context_device(link.c)?,
                        )?)
                    } else {
                        Next::Pull(request)
                    }
                }
                None => Next::Verify,
            };
            return Ok(Some((
                self.file_io()?,
                Transfer {
                    cancelled: self.copy_cancellation(copy.object)?,
                    copy,
                    descriptor,
                    next,
                },
            )));
        }
        Ok(None)
    }
}
