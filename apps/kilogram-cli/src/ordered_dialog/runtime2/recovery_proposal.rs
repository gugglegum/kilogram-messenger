//! Contact rediscovery may choose a candidate endpoint. Only this verified
//! exchange can publish the exact local proposal for human confirmation.
use super::{recovery_readout::StreamTurn, runtime::Handle2, *};
use iroh::endpoint::{Connection, RecvStream, SendStream};
use kilogram_protocol::recovery_direct_v1 as direct;
use kilogram_transport_iroh::recovery_stream::{read_direct, send_direct, session};
use serde::{Deserialize, Serialize};

#[derive(Deserialize, Serialize)]
struct Challenge {
    challenges: [Id; 2],
    holder: direct::ProposalHolder,
    offered: Option<kilogram_protocol::groups_v1::Signed<direct::RehearsalVote>>,
}

#[derive(Deserialize, Serialize)]
struct PartnerProof {
    holder: direct::ProposalHolder,
    rehearsal: Option<db::VotedRecoveryDirection>,
}

#[derive(Deserialize, Serialize)]
struct Retained {
    request: [u8; 16],
    proposal: Id,
    rehearsal: Option<db::VotedRecoveryDirection>,
}

fn shared_window(own: &db::VotedRecoveryDirection, peer: direct::RehearsalVote) -> (u64, u64) {
    let own = own.signed.data;
    (
        own.not_before.max(peer.not_before),
        own.expires.min(peer.expires),
    )
}

fn check_send_window(window: Option<(u64, u64)>) -> Result<()> {
    if let Some((start, end)) = window {
        ensure!(
            (start..end).contains(&now()?),
            "Срок подготовки сеансов изменился"
        );
    }
    Ok(())
}

pub(super) async fn serve_proposal(
    handle: &Handle2,
    connection: &Connection,
    mut send: SendStream,
    mut receive: RecvStream,
    hello: direct::ProposeHello,
    own_endpoint: Id,
    turn: &StreamTurn,
) -> Result<()> {
    let remote_endpoint = *connection.remote_id().as_bytes();
    let authorization = handle
        .call({
            let turn = turn.clone();
            move |owner| owner.admit_restored_proposal(hello, own_endpoint, remote_endpoint, &turn)
        })
        .await?;
    let mut challenges = [hello.challenge; 2];
    challenges[authorization.role().index()] = shared_admin::random()?;
    let claim = session(
        connection,
        own_endpoint,
        authorization.subject()?,
        direct::Action::Propose,
        challenges,
    )?;
    let (holder, offered) = handle
        .call({
            let turn = turn.clone();
            let local = claim.clone();
            let authorization = authorization.clone();
            move |owner| {
                let holder = owner.prove_restored_proposal(&authorization, local.clone(), &turn)?;
                let offered = owner.recovery_review_vote(&authorization, &local, &turn)?;
                Ok((holder, offered))
            }
        })
        .await?;
    send_direct(
        &mut send,
        &Challenge {
            challenges,
            holder,
            offered: offered.clone(),
        },
        || {
            turn.check()?;
            authorization.check()
        },
    )
    .await?;
    let peer: PartnerProof = read_direct(&mut receive).await?;
    let peer_vote = peer
        .rehearsal
        .as_ref()
        .map(|direction| direction.signed.data);
    ensure!(
        receive.read_to_end(0).await?.is_empty(),
        "Trailing proposal data"
    );
    let (proposal, rehearsal) = handle
        .call({
            let turn = turn.clone();
            let authorization = authorization.clone();
            move |owner| {
                let proposal = owner.retain_restored_proposal(
                    &authorization,
                    claim.clone(),
                    peer.holder,
                    &turn,
                )?;
                let rehearsal = match (offered, peer.rehearsal) {
                    (Some(vote), Some(remote)) => Some(owner.retain_recovery_direction(
                        &authorization,
                        &claim,
                        &vote,
                        remote,
                        &turn,
                    )?),
                    (None, Some(_)) => anyhow::bail!("Recovery preparation was not authorized"),
                    (_, None) => None,
                };
                Ok((proposal, rehearsal))
            }
        })
        .await?;
    let window = rehearsal
        .as_ref()
        .zip(peer_vote)
        .map(|(own, peer)| shared_window(own, peer));
    send_direct(
        &mut send,
        &Retained {
            request: hello.request,
            proposal,
            rehearsal,
        },
        || {
            turn.check()?;
            check_send_window(window)?;
            authorization.check()
        },
    )
    .await?;
    send.finish()?;
    send.stopped().await?;
    Ok(())
}

pub(super) async fn send_proposal(
    handle: &Handle2,
    connection: &Connection,
    scope: db::RecoveryScope,
    settings_generation: u64,
    own_endpoint: Id,
    turn: &StreamTurn,
) -> Result<()> {
    let challenge = shared_admin::random()?;
    let remote_endpoint = *connection.remote_id().as_bytes();
    let (hello, authorization) = handle
        .call({
            let turn = turn.clone();
            move |owner| {
                owner.begin_restored_proposal_stream(
                    scope,
                    settings_generation,
                    own_endpoint,
                    remote_endpoint,
                    challenge,
                    &turn,
                )
            }
        })
        .await?;
    let (mut send, mut receive) = connection.open_bi().await?;
    send_direct(&mut send, &direct::ControlHello::Propose(hello), || {
        turn.check()?;
        authorization.check()
    })
    .await?;
    let challenge: Challenge = read_direct(&mut receive).await?;
    ensure!(challenge.challenges[hello.role.index()] == hello.challenge);
    let local = session(
        connection,
        own_endpoint,
        authorization.subject()?,
        direct::Action::Propose,
        challenge.challenges,
    )?;
    // The prospective peer is authenticated before disclosing the
    // successor grant. The address candidate cannot prove ownership.
    let (proof, expected, direction) = handle
        .call({
            let turn = turn.clone();
            let authorization = authorization.clone();
            let local = local.clone();
            let offered = challenge.offered.clone();
            move |owner| {
                let (proof, expected) = owner.confirm_proposal_peer(
                    &authorization,
                    local.clone(),
                    challenge.holder,
                    &turn,
                )?;
                let direction = offered
                    .as_ref()
                    .map(|vote| {
                        owner.recovery_direction_to_send(&authorization, &local, vote, &turn)
                    })
                    .transpose()?
                    .flatten();
                Ok((proof, expected, direction))
            }
        })
        .await?;
    let sent_vote = direction.as_ref().map(|value| value.signed.clone());
    let window = direction
        .as_ref()
        .zip(challenge.offered.as_ref())
        .map(|(own, peer)| shared_window(own, peer.data));
    send_direct(
        &mut send,
        &PartnerProof {
            holder: proof,
            rehearsal: direction,
        },
        || {
            turn.check()?;
            check_send_window(window)?;
            authorization.check()
        },
    )
    .await?;
    send.finish()?;
    let receipt: Retained = read_direct(&mut receive).await?;
    ensure!(
        receive.read_to_end(0).await?.is_empty(),
        "Trailing proposal data"
    );
    ensure!(
        receipt.request == hello.request && receipt.proposal == expected,
        "Peer retained a different proposal"
    );
    if let Some(rehearsal) = receipt.rehearsal {
        let sent_vote = sent_vote.context("Recovery preparation was not authorized")?;
        ensure!(
            challenge.offered.as_ref() == Some(&rehearsal.signed),
            "Recovery vote changed during exchange"
        );
        let turn = turn.clone();
        handle
            .call(move |owner| {
                owner.retain_recovery_direction(
                    &authorization,
                    &local,
                    &sent_vote,
                    rehearsal,
                    &turn,
                )?;
                Ok(())
            })
            .await?;
    }
    Ok(())
}
