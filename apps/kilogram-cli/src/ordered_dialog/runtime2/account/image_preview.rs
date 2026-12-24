//! Only Begin and Seal enter Owner. Encoded portions never use its mailbox.
use super::*;
use db::forwarding::{Selection, Source as HistoricalSource};
use kilogram_runtime_ipc::account3::preview::{
    ENCODED_LIMIT, LIFETIME, Nonce, PART_LIMIT, Refusal, Reply, Request, Source, Target, Ticket,
    encode_reply,
};
use std::{
    sync::{Arc, atomic::AtomicBool},
    time::Instant,
};
use tokio::sync::oneshot;
use zeroize::Zeroizing;

type Encoded = Zeroizing<Vec<u8>>;

pub(super) struct Slot {
    instance: Id,
    active: Option<Active>,
}

struct Active {
    ticket: Ticket,
    source: Source,
    deadline: Instant,
    cancel: Arc<AtomicBool>,
    identity: (Id, u64, Id),
    phase: Phase,
}

enum Phase {
    Loading(oneshot::Receiver<Result<Encoded>>),
    Ready { bytes: Encoded, next: usize },
    ReadComplete,
    Failed,
}

impl Drop for Active {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Release);
    }
}

impl Slot {
    pub(super) fn new(instance: Id) -> Self {
        Self {
            instance,
            active: None,
        }
    }

    /// Only a live ticket can wake IPC. A cancelled read still holds its slot
    /// until the worker has released its lease. Do not retry an elapsed timer.
    pub(super) async fn maintain_when_ready(&mut self) {
        let Some(active) = self.active.as_mut() else {
            return std::future::pending().await;
        };
        let deadline = tokio::time::Instant::from_std(active.deadline);
        if let Phase::Loading(receiver) = &mut active.phase {
            tokio::select! {
                result = receiver => {
                    active.phase = match result {
                        Ok(Ok(bytes)) => Phase::Ready { bytes, next: 0 },
                        _ => Phase::Failed,
                    };
                }
                _ = tokio::time::sleep_until(deadline), if !active.cancel.load(Ordering::Acquire) => {}
            }
        } else {
            tokio::time::sleep_until(deadline).await;
        }
        self.maintain();
    }

    pub(super) fn maintain(&mut self) {
        let Some(active) = &mut self.active else {
            return;
        };
        if Instant::now() >= active.deadline {
            active.cancel.store(true, Ordering::Release);
        }
        if let Phase::Loading(receiver) = &mut active.phase {
            use oneshot::error::TryRecvError;
            match receiver.try_recv() {
                Ok(Ok(bytes)) => active.phase = Phase::Ready { bytes, next: 0 },
                Ok(Err(_)) | Err(TryRecvError::Closed) => active.phase = Phase::Failed,
                Err(TryRecvError::Empty) => (),
            }
        }
        // A cancelled read still owns its permit until the worker has released
        // the reader and returned (even when no client comes back to poll).
        if active.cancel.load(Ordering::Acquire) && !matches!(active.phase, Phase::Loading(_)) {
            self.active = None;
        }
    }

    pub(super) async fn dispatch(&mut self, handle: &Handle2, request: Request) -> Result<Vec<u8>> {
        self.maintain();
        let reply = match request {
            Request::Begin { nonce, source } => self.begin(handle, nonce, source).await?,
            Request::Read { ticket, offset } => self.read(ticket, offset),
            Request::Seal { ticket } => self.seal(handle, ticket).await?,
            Request::Cancel { nonce } => {
                if let Some(active) = self.active.as_ref().filter(|job| job.ticket.nonce == nonce) {
                    active.cancel.store(true, Ordering::Release);
                }
                self.maintain();
                Reply::Cancelled
            }
        };
        encode_reply(&reply)
    }

    async fn begin(&mut self, handle: &Handle2, nonce: Nonce, source: Source) -> Result<Reply> {
        if self.active.is_some() {
            return Ok(Reply::Refused(Refusal::Busy));
        }
        ensure!(nonce != [0; 16], "Preview nonce");
        let ticket = Ticket {
            instance: self.instance,
            nonce,
        };
        let deadline = Instant::now() + LIFETIME;
        let cancel = Arc::new(AtomicBool::new(false));
        let worker_cancel = cancel.clone();
        let read = handle
            .call_file(move |owner| Ok(begin_read(owner, source, worker_cancel, deadline)))
            .await?;
        let (identity, reader) = match read {
            Ok(value) => value,
            Err(reason) => return Ok(Reply::Refused(reason)),
        };
        self.active = Some(Active {
            ticket,
            source,
            deadline,
            cancel,
            identity,
            phase: Phase::Loading(reader),
        });
        Ok(Reply::Begun {
            ticket,
            total: identity.1 as u32,
            digest: identity.2,
        })
    }

    fn read(&mut self, ticket: Ticket, offset: u32) -> Reply {
        let Some(active) = self
            .active
            .as_mut()
            .filter(|job| job.ticket == ticket && !job.cancel.load(Ordering::Acquire))
        else {
            return Reply::Refused(Refusal::Expired);
        };
        match &mut active.phase {
            Phase::Loading(_) if offset == 0 => Reply::Loading,
            Phase::Ready { bytes, next } if *next == offset as usize => {
                let end = (*next + PART_LIMIT).min(bytes.len());
                let encoded = bytes[*next..end].to_vec();
                *next = end;
                if end == bytes.len() {
                    active.phase = Phase::ReadComplete;
                }
                Reply::Part {
                    ticket,
                    offset,
                    encoded,
                }
            }
            Phase::Failed => {
                self.active = None;
                Reply::Refused(Refusal::Integrity)
            }
            _ => Reply::Refused(Refusal::Expired),
        }
    }

    async fn seal(&mut self, handle: &Handle2, ticket: Ticket) -> Result<Reply> {
        let Some(active) = self
            .active
            .as_ref()
            .filter(|job| job.ticket == ticket && matches!(job.phase, Phase::ReadComplete))
        else {
            return Ok(Reply::Refused(Refusal::Expired));
        };
        let (source, identity, deadline) = (active.source, active.identity, active.deadline);
        let current = handle
            .call_file(move |owner| {
                Ok(Instant::now() < deadline
                    && resolve(owner, source).is_ok_and(|file| file.image_identity() == identity))
            })
            .await;
        self.active = None;
        Ok(if current? && Instant::now() < deadline {
            Reply::Sealed(ticket)
        } else {
            Reply::Refused(Refusal::SourceChanged)
        })
    }
}

fn resolve(
    owner: &mut owner::Owner2,
    source: Source,
) -> Result<super::super::attachments::ForwardSourceFile> {
    ensure!(
        !owner.stop.load(Ordering::Acquire) && !owner.needs_reopen,
        "Local profile unavailable"
    );
    let target = match source.target {
        Target::Direct {
            relationship,
            context,
        } => db::reading::Target::Direct(db::contacts::ContextRef {
            relationship,
            context,
        }),
        Target::Room { group, head } => {
            let record = owner.group_record_exact(group, head)?;
            ensure!(
                !matches!(record.phase, db::groups::Phase::Retiring),
                "Room is being removed"
            );
            db::reading::Target::Room(group)
        }
    };
    let file = owner.forward_source_file(HistoricalSource {
        target,
        event: source.event,
        selection: Selection::File {
            object: source.object,
            revision: source.revision,
        },
    })?;
    ensure!(
        file.image_identity().0 == source.attachment,
        "Attachment changed"
    );
    Ok(file)
}

type ReadJob = ((Id, u64, Id), oneshot::Receiver<Result<Encoded>>);

fn begin_read(
    owner: &mut owner::Owner2,
    source: Source,
    cancel: Arc<AtomicBool>,
    deadline: Instant,
) -> std::result::Result<ReadJob, Refusal> {
    if Instant::now() >= deadline {
        return Err(Refusal::Expired);
    }
    let file = resolve(owner, source).map_err(|_| Refusal::SourceChanged)?;
    let identity = file.image_identity();
    if !(1..=ENCODED_LIMIT as u64).contains(&identity.1) {
        return Err(Refusal::TooLarge);
    }
    let lease = owner
        .file_read_lease(source.object)
        .map_err(|_| Refusal::Busy)?;
    let copy_cancel = owner
        .copy_cancellation(source.object)
        .map_err(|_| Refusal::Busy)?;
    let file_io = owner.file_io().map_err(|_| Refusal::Busy)?;
    let reader = file_io
        .submit(move |store, stop| {
            let _lease = lease;
            file.read_image_source(store, ENCODED_LIMIT, || {
                stop.load(Ordering::Acquire)
                    || cancel.load(Ordering::Acquire)
                    || copy_cancel.load(Ordering::Acquire)
                    || Instant::now() >= deadline
            })
        })
        .map_err(|_| Refusal::Busy)?;
    Ok((identity, reader))
}

#[cfg(test)]
mod idle_tests {
    use super::*;

    #[tokio::test]
    async fn cancellation_waits_for_worker_without_expired_timer_loop() {
        let mut slot = Slot::new([1; 32]);
        let (sender, receiver) = oneshot::channel();
        let cancel = Arc::new(AtomicBool::new(false));
        slot.active = Some(Active {
            ticket: Ticket { instance: slot.instance, nonce: [1; 16] },
            source: Source {
                target: Target::Direct { relationship: [2; 32], context: [3; 32] },
                event: [4; 32], object: [5; 32], attachment: [6; 32], revision: 1,
            },
            deadline: Instant::now(),
            cancel: cancel.clone(),
            identity: ([7; 32], 1, [8; 32]),
            phase: Phase::Loading(receiver),
        });
        slot.maintain_when_ready().await;
        assert!(cancel.load(Ordering::Acquire) && slot.active.is_some());
        // A cancelled read must wait for the worker even with a past deadline.
        let mut waiting = Box::pin(slot.maintain_when_ready());
        let mut cx = std::task::Context::from_waker(std::task::Waker::noop());
        assert!(waiting.as_mut().poll(&mut cx).is_pending());
        drop(sender);
        waiting.await;
        assert!(slot.active.is_none());
        assert!(Box::pin(slot.maintain_when_ready()).as_mut().poll(&mut cx).is_pending());
    }
}
