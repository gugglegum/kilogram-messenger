//! Readback on a fresh recovery connection. The endpoint supplies routing;
//! the Owner verifies the exact durable selection and both scoped roles.
use super::runtime::Handle2;
use super::*;
use iroh::endpoint::Connection;
use kilogram_protocol::{
    groups_v1::Signed,
    recovery_direct_v1::{
        Action, ControlHello, ReadOutcomeChallenge, ReadOutcomeHello, ReadOutcomeReply, Session,
        Subject,
    },
};
use kilogram_transport_iroh::recovery_stream::{read_direct, send_direct, session};
use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

const READOUT_DEADLINE: Duration = Duration::from_secs(15);

/// A cancelled Tokio task may already have enqueued an Owner job.
/// The cloned capability inside that job cannot extend the stream deadline.
#[derive(Clone)]
pub(super) struct StreamTurn {
    live: Arc<AtomicBool>,
    carrier: Option<Arc<AtomicBool>>,
    deadline: Instant,
}

pub(super) struct EndTurn(pub(super) StreamTurn);

impl Drop for EndTurn {
    fn drop(&mut self) {
        self.0.live.store(false, Ordering::Release);
    }
}

impl StreamTurn {
    pub(super) fn bounded() -> EndTurn {
        EndTurn(Self {
            live: Arc::new(AtomicBool::new(true)),
            carrier: None,
            deadline: Instant::now() + READOUT_DEADLINE,
        })
    }

    pub(super) fn for_link(link: &super::admission::Link2) -> EndTurn {
        EndTurn(Self {
            live: Arc::new(AtomicBool::new(true)),
            carrier: Some(link.valid.clone()),
            deadline: link.deadline.min(Instant::now() + READOUT_DEADLINE),
        })
    }

    pub(super) fn check(&self) -> Result<()> {
        ensure!(
            self.live.load(Ordering::Acquire) && Instant::now() < self.deadline
                && self.carrier.as_ref().is_none_or(|live| live.load(Ordering::Acquire)),
            "Recovery stream ended"
        );
        Ok(())
    }

    pub(super) fn same_turn(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.live, &other.live)
    }

    pub(super) fn deadline(&self) -> tokio::time::Instant {
        tokio::time::Instant::from_std(self.deadline)
    }
}

pub(super) fn challenge() -> Result<Id> {
    let mut challenge = [0; 32];
    getrandom::fill(&mut challenge)
        .map_err(|_| anyhow::anyhow!("Recovery challenge unavailable"))?;
    ensure!(challenge != [0; 32], "Recovery challenge unavailable");
    Ok(challenge)
}

pub(super) fn check_stop(handle: &Handle2) -> Result<()> {
    ensure!(!handle.stop.load(Ordering::Acquire), "Recovery stopped");
    Ok(())
}

/// One bidirectional stream, with a single absolute deadline covering the
/// Owner operations too. Never pass an unverified hello to ordinary admission.
pub(super) async fn serve(
    handle: &Handle2,
    connection: &Connection,
    local_endpoint: Id,
) -> Result<()> {
    let turn = StreamTurn::bounded();
    tokio::time::timeout_at(turn.0.deadline(), async {
        check_stop(handle)?;
        let (mut send, mut receive) = connection.accept_bi().await?;
        let (hello, action) = match read_direct(&mut receive).await? {
            ControlHello::ProbeLostRoomHolder(hello) => {
                return super::room_member_issuer_probe_stream::serve_holder(handle, connection, send, receive, hello, local_endpoint, &turn.0).await;
            }
            ControlHello::ReadReturnedRoomMember(hello) => {
                return super::room_member_result_stream::serve(handle, connection, send, receive, hello, local_endpoint, &turn.0).await;
            }
            ControlHello::AskLostRoomIssuerAddress(hello) => {
                return super::room_member_issuer_address_stream::serve(handle, connection, send, receive, hello, local_endpoint, &turn.0).await;
            }
            ControlHello::ProbeLostRoomIssuer(hello) => {
                return super::room_member_issuer_probe_stream::serve(handle, connection, send, receive, hello, local_endpoint, &turn.0).await;
            }
            ControlHello::ReadOutcome(hello) => (hello, Action::ReadOutcome),
            ControlHello::CoordinateRoomPolicy(hello) => {
                return super::room_policy_coordination_stream::serve(handle, connection, send, receive, hello, local_endpoint, &turn.0).await;
            }
            ControlHello::CoordinateRoomResume(hello) => {
                return super::room_resume_stream::serve(handle, connection, send, receive, hello, local_endpoint, &turn.0).await;
            }
            ControlHello::CoordinateRoomCut(hello) => {
                return super::room_cut_stream::serve(handle, connection, send, receive, hello, local_endpoint, &turn.0).await;
            }
            ControlHello::ReadRoomReader(hello) => {
                return super::room_reader_stream::serve(handle, connection, send, receive, hello, local_endpoint, &turn.0).await;
            }
            ControlHello::ReadRoomCreator(hello) => {
                return super::room_creator_readback_stream::serve(handle, connection, send, receive, hello, false, local_endpoint, &turn.0).await;
            }
            ControlHello::ConfirmRoomCreatorRenewal(hello) => {
                return super::room_creator_readback_stream::serve(handle, connection, send, receive, hello, true, local_endpoint, &turn.0).await;
            }
            ControlHello::OfferRoomCreator(hello) => {
                return super::room_candidate_proposal_stream::serve(handle, connection, send, receive, hello, local_endpoint, &turn.0).await;
            }
            ControlHello::EstablishRoomRoute(hello) => {
                return super::room_preparation_stream::serve(handle, connection, send, receive, hello, local_endpoint, &turn.0).await;
            }
            ControlHello::ReconcileOutcome(hello) => (hello, Action::ReconcileOutcome),
            ControlHello::BindOrdinaryRoute(hello) => {
                return super::recovery_bind::serve(handle, connection, send, receive, hello, local_endpoint, &turn.0).await;
            }
            ControlHello::Rehearse(hello) => {
                return super::recovery_rehearsal::serve(handle, connection, send, receive, hello, local_endpoint, &turn.0).await;
            }
            ControlHello::Prepare(hello) => {
                return super::recovery_preparation::serve_preparation(
                    handle,
                    connection,
                    send,
                    receive,
                    hello,
                    local_endpoint,
                    &turn.0,
                )
                .await;
            }
            ControlHello::Propose(hello) => {
                return super::recovery_proposal::serve_proposal(
                    handle,
                    connection,
                    send,
                    receive,
                    hello,
                    local_endpoint,
                    &turn.0,
                )
                .await;
            }
        };
        let authorized = handle
            .call({
                let check = turn.0.clone();
                move |owner| {
                    check.check()?;
                    owner.admit_recovery_readout(hello)
                }
            })
            .await?;
        let local = authorized.subject;
        let mut challenges = [hello.challenge; 2];
        challenges[local.role.index()] = challenge()?;
        let reply = ReadOutcomeChallenge {
            subject: local,
            challenges,
        };
        let current = || {
            turn.0.check()?;
            check_stop(handle)
        };
        send_direct(&mut send, &reply, current).await?;
        let signed: Signed<Session> = read_direct(&mut receive).await?;
        let reciprocal = action == Action::ReconcileOutcome;
        if !reciprocal {
            ensure!(
                receive.read_to_end(0).await?.is_empty(),
                "Trailing recovery data"
            );
        }
        let expected = session(connection, local_endpoint, local, action, challenges)?;
        let outcome = handle
            .call({
                let check = turn.0.clone();
                let expected = expected.clone();
                move |owner| {
                    check.check()?;
                    owner.complete_recovery_readout(authorized, expected, signed)
                }
            })
            .await?;
        send_direct(&mut send, &outcome.reply, || {
            current()?;
            outcome.check()
        })
        .await?;
        if reciprocal {
            let peer: ReadOutcomeReply = read_direct(&mut receive).await?;
            ensure!(
                receive.read_to_end(0).await?.is_empty(),
                "Trailing recovery data"
            );
            handle
                .call({
                    let check = turn.0.clone();
                    let expected = Session {
                        subject: hello.subject,
                        ..expected
                    };
                    move |owner| owner.accept_recovery_readout(authorized, expected, peer, &check)
                })
                .await?;
        }
        // A reciprocal peer waits for this FIN after sending its own proof.
        // A stream closed before the receiver's Owner turn is ambiguous.
        send.finish()?;
        send.stopped().await?;
        Ok(())
    })
    .await
    .context("Recovery readback deadline")?
}

pub(super) async fn read(
    handle: &Handle2,
    connection: &Connection,
    local_endpoint: Id,
    slot: u8,
    pair: Id,
    local: Subject,
    action: Action,
) -> Result<()> {
    ensure!(action.carries_outcome(), "Recovery outcome action required");
    let reciprocal = action == Action::ReconcileOutcome;
    let turn = StreamTurn::bounded();
    tokio::time::timeout_at(turn.0.deadline(), async {
        let current = || {
            turn.0.check()?;
            check_stop(handle)
        };
        current()?;
        let (mut send, mut receive) = connection.open_bi().await?;
        let hello = ReadOutcomeHello {
            subject: local,
            slot: pair,
            challenge: challenge()?,
        };
        let first = if reciprocal {
            ControlHello::ReconcileOutcome(hello)
        } else {
            ControlHello::ReadOutcome(hello)
        };
        send_direct(&mut send, &first, current).await?;
        let reply: ReadOutcomeChallenge = read_direct(&mut receive).await?;
        ensure!(
            reply.challenges[local.role.index()] == hello.challenge,
            "Recovery challenge changed"
        );
        let expected = session(
            connection,
            local_endpoint,
            local,
            action,
            reply.challenges,
        )?;
        let signed_session = expected.clone();
        let (authorized, signed) = handle
            .call({
                let check = turn.0.clone();
                move |owner| {
                    check.check()?;
                    owner.sign_recovery_readout(slot, pair, signed_session, reply.subject)
                }
            })
            .await?;
        send_direct(&mut send, &signed, current).await?;
        if !reciprocal {
            send.finish()?;
        }
        let outcome: ReadOutcomeReply = read_direct(&mut receive).await?;
        if !reciprocal {
            ensure!(
                receive.read_to_end(0).await?.is_empty(),
                "Trailing recovery data"
            );
        }
        let response = handle
            .call({
                let check = turn.0.clone();
                move |owner| {
                    check.check()?;
                    let proof = reciprocal.then(|| outcome.session.clone());
                    let peer = Session {
                        subject: reply.subject,
                        ..expected.clone()
                    };
                    owner.accept_recovery_readout(authorized, peer, outcome, &check)?;
                    proof.map(|proof| owner.complete_recovery_readout(authorized, expected, proof))
                        .transpose()
                }
            })
            .await?;
        if let Some(response) = response {
            send_direct(&mut send, &response.reply, || {
                current()?;
                response.check()
            })
            .await?;
            send.finish()?;
            ensure!(
                receive.read_to_end(0).await?.is_empty(),
                "Trailing recovery data"
            );
            send.stopped().await?;
        }
        Ok(())
    })
    .await
    .context("Recovery readback deadline")?
}
