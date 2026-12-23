use super::*;
use db::group_attachments::{Change, Copy, State};
use kilogram_protocol::{
    group_files_v1::{self as file, GroupFileDescriptor, LeafIdentity, PartRequest, Verified},
    groups_v1 as group,
};

struct Plan {
    copy: Copy,
    descriptor: GroupFileDescriptor,
    request: PartRequest,
    next: Next,
    signals: Signals,
}

enum Next {
    Part,
    Verify,
    Report(group::Signed<Verified>),
}

struct Signals {
    group: Arc<AtomicBool>,
    copy: Arc<AtomicBool>,
}

impl Signals {
    fn cancelled(&self) -> bool {
        self.group.load(Ordering::Acquire) || self.copy.load(Ordering::Acquire)
    }

    fn check(&self) -> Result<()> {
        ensure!(!self.cancelled(), "Group file permit ended");
        Ok(())
    }
}

pub(super) async fn serve(
    handle: &Handle2,
    link: &Link2,
    send: &mut SendStream,
    request: PartRequest,
) -> Result<()> {
    let _permit = handle.file_serve.acquire().await?;
    let started = Instant::now();
    let owned = link.clone();
    let Some((io, copy, descriptor, signals, reader)) = handle
        .call_file(move |owner| owner.serve_group_part(&owned, request))
        .await?
    else {
        return write_frame(send, link, Header::GroupUnavailable(request), &[]).await;
    };
    let object = copy.object;
    let io_signal = signals.group.clone();
    let io_copy = signals.copy.clone();
    let io_reader = reader.clone();
    let part = io
        .submit(move |store, stop| {
            let _reader = io_reader;
            ensure!(
                !stop.load(Ordering::Acquire)
                    && !io_signal.load(Ordering::Acquire)
                    && !io_copy.load(Ordering::Acquire),
                "Group file permit ended"
            );
            if let Some(index) = request.part {
                let manifest = store.read_open_manifest(object, &descriptor)?;
                Ok(store.read_chunk(object, &manifest, usize::from(index))?)
            } else {
                Ok(store.read_manifest(object, &descriptor)?)
            }
        })?
        .await?;
    hooks::hold_file_read(&object, "room").await?;
    let owned = link.clone();
    handle
        .call_file(move |owner| {
            owner.authorize_group_part(&owned, request, true)?;
            ensure!(
                owner.group_copy(request.scope.group, object)?.revision == copy.revision,
                "Group source changed"
            );
            Ok(())
        })
        .await?;
    signals.check()?;
    let Ok(bytes) = part else {
        return write_frame_checked(send, link, Header::GroupUnavailable(request), &[], || {
            signals.check()
        })
        .await;
    };
    write_frame_checked(
        send,
        link,
        Header::GroupPart {
            request,
            length: bytes.len(),
        },
        &bytes,
        || signals.check(),
    )
    .await?;
    pace(started, bytes.len()).await;
    drop(reader);
    Ok(())
}

pub(super) async fn pull_one(
    handle: &Handle2,
    connection: &Connection,
    link: &Link2,
    previous: &mut Option<Id>,
) -> Result<Option<bool>> {
    let owned = link.clone();
    let cursor = *previous;
    let Some((io, plan)) = handle
        .call_file(move |owner| owner.next_group_part(&owned, cursor))
        .await?
    else {
        return Ok(None);
    };
    *previous = Some(plan.copy.object);
    let permit = tokio::time::timeout_at(deadline(link), handle.file_pull.acquire()).await??;
    let result =
        tokio::time::timeout_at(deadline(link), run_pull(handle, connection, link, io, plan)).await;
    drop(permit);
    match &result {
        Ok(Err(error)) => super::super::timing::link_branch_error(link, 10, error),
        Err(_) => super::super::timing::event(super::super::timing::Event::LinkBranchError, link.c, 10 << 8 | 1 << 2),
        Ok(Ok(())) => (),
    }
    Ok(Some(matches!(result, Ok(Ok(())))))
}

async fn run_pull(
    handle: &Handle2,
    connection: &Connection,
    link: &Link2,
    io: super::super::attachments::FileIo,
    plan: Plan,
) -> Result<()> {
    let started = Instant::now();
    let Plan {
        copy,
        descriptor,
        request,
        next,
        signals,
    } = plan;
    let (object, revision) = (copy.object, copy.revision);
    signals.check()?;
    check_result(handle, link, &copy, request, None).await?;
    let (change, bytes) = match next {
        Next::Report(ack) => {
            let (mut send, mut receive) = connection.open_bi().await?;
            write_frame_checked(&mut send, link, Header::GroupVerified(ack), &[], || {
                signals.check()
            })
            .await?;
            ensure!(
                matches!(read_frame(&mut receive, false).await?.0, Header::GroupAckStored(echo) if echo == request),
                "Group file verification reply scope"
            );
            (
                Change::Reported {
                    object,
                    revision,
                    head: request.current,
                },
                0,
            )
        }
        Next::Verify => {
            let result = io
                .submit(move |store, stop| {
                    Ok(store.verify(object, &descriptor, || {
                        stop.load(Ordering::Acquire) || signals.cancelled()
                    })?)
                })?
                .await?;
            let change = match result {
                Ok(()) => Change::Verified {
                    object,
                    revision,
                    deadline: now()?.saturating_add(group::DELIVERY_TTL),
                },
                Err(error) => Change::Block {
                    object,
                    revision,
                    reason: io_problem(error)?,
                },
            };
            (change, 0)
        }
        Next::Part => {
            let (mut send, mut receive) = connection.open_bi().await?;
            write_frame_checked(&mut send, link, Header::GroupPull(request), &[], || {
                signals.check()
            })
            .await?;
            let (header, bytes) = read_frame(&mut receive, false).await?;
            match header {
                Header::GroupUnavailable(echo) if request == echo => (
                    Change::Block {
                        object,
                        revision,
                        reason: db::DownloadProblem::Unavailable,
                    },
                    0,
                ),
                Header::GroupPart { request: echo, .. } if request == echo => {
                    signals.check()?;
                    check_result(handle, link, &copy, request, None).await?;
                    let length = bytes.len();
                    let result = io
                        .submit(move |store, stop| {
                            ensure!(!stop.load(Ordering::Acquire), "File worker stopped");
                            signals.check()?;
                            store.reopen_download(object)?;
                            if let Some(index) = request.part {
                                let manifest = store.read_open_manifest(object, &descriptor)?;
                                store.store_uncommitted_chunk(
                                    object,
                                    &descriptor,
                                    &manifest,
                                    index.into(),
                                    &bytes,
                                )?;
                            } else {
                                store.store_uncommitted_manifest(object, &descriptor, &bytes)?;
                            }
                            Ok(())
                        })?
                        .await?;
                    let change = match result {
                        Ok(()) => Change::Part {
                            object,
                            revision,
                            index: request.part,
                        },
                        Err(error) => Change::Block {
                            object,
                            revision,
                            reason: io_problem(error)?,
                        },
                    };
                    (change, length)
                }
                _ => anyhow::bail!("Group attachment part reply scope"),
            }
        }
    };
    check_result(handle, link, &copy, request, Some(change)).await?;
    pace(started, bytes).await;
    Ok(())
}

async fn check_result(
    handle: &Handle2,
    link: &Link2,
    copy: &Copy,
    request: PartRequest,
    change: Option<Change>,
) -> Result<()> {
    let owned = link.clone();
    let (object, revision) = (copy.object, copy.revision);
    handle
        .call_file(move |owner| {
            owner.authorize_group_part(&owned, request, false)?;
            ensure!(
                owner.group_copy(request.scope.group, object)?.revision == revision,
                "Group download changed"
            );
            if let Some(change) = change {
                owner.change_group_file(change)?;
            }
            Ok(())
        })
        .await
}

fn io_problem(error: anyhow::Error) -> Result<db::DownloadProblem> {
    use db::{DownloadProblem, attachment_store::AttachmentIoError};
    match error.downcast_ref::<AttachmentIoError>() {
        Some(AttachmentIoError::Io(_)) => Ok(DownloadProblem::Storage),
        Some(AttachmentIoError::PartCleanup { .. }) => Ok(DownloadProblem::Cleanup),
        Some(
            AttachmentIoError::ContentMismatch
            | AttachmentIoError::InvalidObject
            | AttachmentIoError::Cipher(_)
            | AttachmentIoError::Metadata(_),
        ) => Ok(DownloadProblem::Integrity),
        _ => Err(error),
    }
}

impl Owner2 {
    fn authorize_group_part(
        &mut self,
        link: &Link2,
        request: PartRequest,
        serve: bool,
    ) -> Result<(db::group_attachments::FileRecord, GroupFileDescriptor)> {
        let (snapshot, policy) = self.file_link(link)?;
        self.check_group_file_policy(link, &snapshot, &policy)?;
        request.payload_limit()?;
        ensure!(request.binding == link.binding, "Group part link changed");
        let local = usize::from(snapshot.head.role);
        let identity = |credential: &wire::RootVerifiedCredential| group::Peer {
            account: *credential.certificate().account_id().as_bytes(),
            device: *credential.certificate().device_id().as_bytes(),
            certificate: credential.cert_ref(),
        };
        let direct_peer = identity(&policy.peers[1 - local]);
        let record = self
            .repository
            .group_record(request.scope.group)?
            .context("Group part scope")?;
        ensure!(
            record.phase == db::groups::Phase::Active && record.head == request.current,
            "Group part head changed"
        );
        let owner = self.group_self_for(&record)?;
        let remote = self.room_peer_on(&record, link.c, direct_peer)?.context("Missing confirmed file carrier")?;
        let (author, receiver) = if serve {
            (owner, remote)
        } else {
            (remote, owner)
        };
        let is_channel = record.kind()? == kilogram_protocol::channels_v1::Kind::Channel;
        ensure!(
            if is_channel {
                request.scope.is_channel() && author == record.creator()
                    && self.leases[context_index(link.c)].as_ref().is_some_and(|lease| {
                        super::super::group_transfer::supports_channels(&lease.connection)
                    })
            } else {
                !request.scope.is_channel()
            },
            "File conversation mode or publisher"
        );
        if is_channel {
            self.check_channel_link(link)?;
        }
        let current_leaf = |wanted| -> Result<LeafIdentity> {
            let leaf = record
                .roster
                .iter()
                .find(|leaf| leaf.data.peer == wanted)
                .context("Group file participant changed")?;
            Ok(LeafIdentity::from_leaf(leaf)?)
        };
        ensure!(
            current_leaf(author)? == request.scope.author
                && current_leaf(receiver)? == request.receiver,
            "Group file leaf changed"
        );
        let row = self
            .repository
            .group_event(record.id(), request.event)?
            .context("Group file history")?;
        let db::groups::Application::File(event) = row.event else {
            anyhow::bail!("Group file message type");
        };
        let (file, descriptor) = self.group_file_descriptor(record.id(), request.event)?;
        ensure!(
            !row.waiting
                && descriptor.scope == request.scope
                && if is_channel {
                    event.data.scope.origin.epoch <= request.current.epoch
                        && file::FileEvent::verify_channel(
                            &event, event.data.scope.origin, request.scope, &descriptor,
                        ).is_ok()
                } else {
                    event.data.scope == request.scope
                }
                && event.data.request == request.original
                && event.data.descriptor == request.descriptor
                && descriptor.digest()? == request.descriptor
                && descriptor.attachment_id == request.attachment
                && file.audience.contains(&request.receiver),
            "Group file original binding"
        );
        if let Some(index) = request.part {
            descriptor.binding().chunk_len(index.into())?;
        }
        Ok((file, descriptor))
    }

    fn serve_group_part(
        &mut self,
        link: &Link2,
        request: PartRequest,
    ) -> Result<
        Option<(
            super::super::attachments::FileIo,
            Copy,
            GroupFileDescriptor,
            Signals,
            Arc<()>,
        )>,
    > {
        let (_, descriptor) = self.authorize_group_part(link, request, true)?;
        let Some(copy) = self
            .repository
            .group_file_copies()?
            .into_iter()
            .find(|copy| copy.scope == request.scope && copy.state == State::Sent(request.event))
        else {
            return Ok(None);
        };
        let signals = Signals {
            group: self.group_part_signal(copy.scope.group)?,
            copy: self.copy_cancellation(copy.object)?,
        };
        let reader = self.file_read_lease(copy.object)?;
        Ok(Some((self.file_io()?, copy, descriptor, signals, reader)))
    }

    pub(super) fn receive_group_file_ack(
        &mut self,
        link: &Link2,
        ack: group::Signed<Verified>,
    ) -> Result<()> {
        let request = ack.data.request;
        let (info, descriptor) = self.authorize_group_part(link, request, true)?;
        ensure!(
            request.part.is_none()
                && ack.data.size == descriptor.metadata.size()
                && ack.data.plaintext == descriptor.plaintext_digest,
            "Group verification content mismatch"
        );
        file::Verified::verify(&ack)?;
        if !info.verified.contains(&request.receiver) {
            self.change_group_file(Change::PeerVerified {
                group: request.scope.group,
                event: request.event,
                leaf: request.receiver,
            })?;
        }
        Ok(())
    }

    fn next_group_part(
        &mut self,
        link: &Link2,
        previous: Option<Id>,
    ) -> Result<Option<(super::super::attachments::FileIo, Plan)>> {
        let Ok(claims) = self.group_file_lease_claims(link) else {
            return Ok(None);
        };
        let mut copies = self.repository.group_file_copies()?;
        copies.sort_unstable_by_key(|copy| copy.object);
        if let Some(previous) = previous {
            let offset = copies.partition_point(|copy| copy.object <= previous);
            copies.rotate_left(offset);
        }
        for copy in copies {
            let (event, part) = match &copy.state {
                State::Download(row) if !row.paused && row.problem.is_none() => (
                    row.event,
                    if row.manifest {
                        row.next_chunk(copy.size).map(|part| part as u16)
                    } else {
                        None
                    },
                ),
                State::Verified {
                    event, deadline, ..
                } if now()? < *deadline => (*event, None),
                _ => continue,
            };
            let Some(record) = self.repository.group_record(copy.scope.group)? else {
                continue;
            };
            let Some(local) = &record.local else {
                continue;
            };
            if record.phase != db::groups::Phase::Active
                || matches!(&copy.state, State::Verified { reported, .. } if *reported == Some(record.head))
            {
                continue;
            }
            let Some(row) = self.repository.group_event(record.id(), event)? else {
                continue;
            };
            let db::groups::Application::File(signed) = row.event else {
                continue;
            };
            // A channel descriptor carries a membership revision, while
            // its signed publication carries the actual origin Head.
            if !record.scoped_at(signed.data.scope.origin)?
                && !claims.certificates.contains(&copy.scope.author.peer.certificate)
            {
                continue;
            }
            let request = PartRequest {
                binding: link.binding,
                round: shared_admin::random()?,
                scope: copy.scope,
                current: record.head,
                receiver: LeafIdentity::from_leaf(local)?,
                event,
                attachment: copy.attachment,
                descriptor: signed.data.descriptor,
                original: signed.data.request,
                part,
            };
            let Ok((_, descriptor)) = self.authorize_group_part(link, request, false) else {
                continue;
            };
            let next = match &copy.state {
                State::Download(row) if row.manifest && part.is_none() => Next::Verify,
                State::Download(_) => Next::Part,
                _ => Next::Report(
                    Verified {
                        request,
                        size: copy.size,
                        plaintext: descriptor.plaintext_digest,
                    }
                    .sign(&self.group_signer(copy.scope.group)?)?,
                ),
            };
            let signals = Signals {
                group: self.group_part_signal(copy.scope.group)?,
                copy: self.copy_cancellation(copy.object)?,
            };
            return Ok(Some((
                self.file_io()?,
                Plan {
                    copy,
                    descriptor,
                    request,
                    next,
                    signals,
                },
            )));
        }
        Ok(None)
    }
}
