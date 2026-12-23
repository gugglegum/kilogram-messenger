//! Prove both room-scoped sides before releasing the issuer checkpoint.
//! Consent, protected staging and activation are separate turns.
use super::{recovery_readout::StreamTurn, runtime::Handle2, *};
use iroh::endpoint::{Connection, RecvStream, SendStream};
use kilogram_protocol::{groups_v1::Signed, recovery_direct_v1::ControlHello, recovery_room_v1 as room};
use kilogram_transport_iroh::recovery_stream::{read_direct, read_room_control, send_direct, send_room_control};
use serde::{Deserialize, Serialize};


// Stable markers for synthetic fixture phases. They contain no packet data
// or underlying error text and have no build or runtime effect in the client.
macro_rules! trace_member_turn {
    ($result:expr, $phase:literal) => {{
        let result = $result;
        #[cfg(test)]
        println!("RETURNED_ROOM_MEMBER phase={} accepted={}", $phase, result.is_ok());
        result
    }};
}
pub(super) use trace_member_turn;

const EXPORTER: &[u8] = b"kilogram-room-recovery/1/lost-ordinary-member";

#[derive(Serialize, Deserialize)]
struct Challenge {
    nonce: Id,
    proof: Signed<room::LostMemberAdmission>,
}

#[derive(Serialize, Deserialize)]
struct PendingOffer {
    request: kilogram_protocol::groups_v1::RequestId,
    checkpoint: Id,
}

#[derive(Serialize, Deserialize)]
enum OfferReply {
    Pending(PendingOffer),
    Staged {
        exact: PendingOffer,
        origin: Box<kilogram_protocol::scoped_room_recovery_origin_v1::ScopedRoomRecoveryOrigin>,
        header: Box<room::LostMemberWelcomeHeader>,
    },
}

fn issuer_turn(
    connection: &Connection, local: Id, candidate: bool,
    hello: &room::LostMemberProbe, nonce: Id,
) -> Result<room::LostMemberAdmission> {
    let remote = *connection.remote_id().as_bytes();
    let endpoints = if candidate { [local, remote] } else { [remote, local] };
    let context = hello.exporter_context(endpoints, nonce)?;
    let mut raw = zeroize::Zeroizing::new([0; 32]);
    connection.export_keying_material(&mut *raw, EXPORTER, &context)
        .map_err(|_| anyhow::anyhow!("Не удалось подтвердить сеанс восстановления комнаты"))?;
    Ok(hello.admission(endpoints, nonce, raw)?)
}

pub(super) async fn serve(
    handle: &Handle2, connection: &Connection, mut send: SendStream, mut receive: RecvStream,
    hello: room::LostMemberProbe, endpoint: Id, turn: &StreamTurn,
) -> Result<()> {
    let current = || { turn.check()?; super::recovery_readout::check_stop(handle) };
    ensure!(hello.peer == room::LostMemberProbePeer::Issuer);
    let nonce = super::recovery_readout::challenge()?;
    let subject = issuer_turn(connection, endpoint, false, &hello, nonce)?;
    let proof = handle.call({
        let hello = hello.clone();
        let subject = subject.clone();
        let end = turn.clone();
        move |owner| trace_member_turn!(owner.sign_lost_member_probe(&hello, subject.endpoints, subject, &end), "issuer_sign")
    }).await?;
    send_direct(&mut send, &Challenge { nonce, proof }, current).await?;
    let claim: Signed<room::LostMemberClaim> = read_room_control(&mut receive).await?;
    let value = handle.call({
        let end = turn.clone();
        let hello = hello.clone();
        let subject = subject.clone();
        let claim = claim.clone();
        move |owner| trace_member_turn!(owner.issue_lost_member_checkpoint(&hello, subject.endpoints, &subject, &claim, &end), "issuer_checkpoint")
    }).await?;
    // The returned capability is revoked by the same settings/Stop fence
    // as all other recovery replies during every bounded write.
    send_room_control(&mut send, &value.checkpoint, || { current()?; value.check() }).await?;
    let candidate: room::LostMemberCandidate = read_room_control(&mut receive).await?;
    receive.read_to_end(0).await?;
    let exact = PendingOffer { request: candidate.intent.data.request, checkpoint: candidate.intent.data.checkpoint };
    let response = handle.call({
        let end = turn.clone();
        let checkpoint = value.checkpoint.clone();
        move |owner| trace_member_turn!(owner.observe_proven_lost_member_offer(&hello, &subject, &claim, checkpoint, candidate, &end), "issuer_observe")
    }).await?;
    let allowed = || { current()?; value.check()?; response.check() };
    if let Some(staged) = &response.staged {
        send_room_control(&mut send, &OfferReply::Staged { exact, origin: Box::new(staged.origin.clone()),
            header: Box::new(staged.stage.transfer_header()) }, allowed).await?;
        send_room_control(&mut send, &staged.stage.commit, allowed).await?;
        send_room_control(&mut send, &staged.stage.welcome, allowed).await?;
    } else {
        send_room_control(&mut send, &OfferReply::Pending(exact), allowed).await?;
    }
    send.finish()?;
    send.stopped().await?;
    Ok(())
}

pub(super) async fn propose_on_issuer(
    handle: &Handle2, connection: &Connection, scope: db::RecoveryScope, generation: u64,
    endpoint: Id, turn: &StreamTurn,
) -> Result<()> {
    let current = || { turn.check()?; super::recovery_readout::check_stop(handle) };
    let hello = handle.call({
        let end = turn.clone();
        move |owner| trace_member_turn!(owner.outgoing_lost_member_probe(scope, generation, endpoint, room::LostMemberProbePeer::Issuer, &end), "candidate_issuer_start")
    }).await?;
    let (mut send, mut receive) = connection.open_bi().await?;
    send_direct(&mut send, &ControlHello::ProbeLostRoomIssuer(hello.clone()), current).await?;
    let Challenge { nonce, proof } = read_direct(&mut receive).await?;
    let subject = issuer_turn(connection, endpoint, true, &hello, nonce)?;
    let claim = handle.call({
        let end = turn.clone();
        let subject = subject.clone();
        let hello = hello.clone();
        move |owner| trace_member_turn!(owner.verify_lost_member_probe_reply(scope, generation, &hello, subject.endpoints, subject, &proof, &end), "candidate_issuer_verify")
    }).await?;
    send_room_control(&mut send, &claim, current).await?;
    let checkpoint = read_room_control(&mut receive).await?;
    let candidate = handle.call({
        let end = turn.clone();
        move |owner| {
            let verified = trace_member_turn!(owner.check_lost_member_issuer_checkpoint(scope, generation, &hello, &subject, checkpoint, &end), "candidate_checkpoint_verify")?;
            trace_member_turn!(owner.store_lost_member_issuer_checkpoint(verified, endpoint, shared_admin::random()?, &end), "candidate_checkpoint_commit")
        }
    }).await?;
    let request = candidate.intent.data.request;
    let checkpoint = candidate.intent.data.checkpoint;
    send_room_control(&mut send, &candidate, current).await?;
    send.finish()?;
    let answer: OfferReply = read_room_control(&mut receive).await?;
    let exact = match &answer { OfferReply::Pending(exact) | OfferReply::Staged { exact, .. } => exact };
    ensure!(exact.request == request && exact.checkpoint == checkpoint, "Ответ относится к другому запросу участия");
    if let OfferReply::Staged { origin, header, .. } = answer {
        handle.call({
            let end = turn.clone();
            let origin = origin.clone();
            let header = header.clone();
            move |owner| owner.check_lost_member_welcome_header(scope, generation, endpoint, &origin, &header, &end)
        }).await?;
        let commit = read_room_control(&mut receive).await?;
        let welcome = read_room_control(&mut receive).await?;
        receive.read_to_end(0).await?;
        handle.call({
            let end = turn.clone();
            move |owner| owner.store_lost_member_welcome_parts(scope, generation, endpoint, *origin, *header, commit, welcome, &end)
        }).await?;
    } else {
        receive.read_to_end(0).await?;
    }
    Ok(())
}

pub(super) async fn serve_holder(
    handle: &Handle2, connection: &Connection, mut send: SendStream, mut receive: RecvStream,
    hello: room::LostMemberProbe, endpoint: Id, turn: &StreamTurn,
) -> Result<()> {
    let current = || { turn.check()?; super::recovery_readout::check_stop(handle) };
    ensure!(hello.peer == room::LostMemberProbePeer::Holder);
    let nonce = super::recovery_readout::challenge()?;
    let subject = issuer_turn(connection, endpoint, false, &hello, nonce)?;
    let proof = handle.call({
        let hello = hello.clone();
        let subject = subject.clone();
        let end = turn.clone();
        move |owner| trace_member_turn!(owner.sign_lost_member_probe(&hello, subject.endpoints, subject, &end), "holder_sign")
    }).await?;
    send_direct(&mut send, &Challenge { nonce, proof }, current).await?;
    let claim: Signed<room::LostMemberClaim> = read_room_control(&mut receive).await?;
    receive.read_to_end(0).await?;
    let reply = handle.call({
        let end = turn.clone();
        move |owner| trace_member_turn!(owner.observe_member_introduction_claim(&hello, &subject, claim, subject.endpoints, &end), "holder_observe")
    }).await?;
    send_room_control(&mut send, &reply.introduction, || { current()?; reply.check() }).await?;
    send.finish()?;
    send.stopped().await?;
    Ok(())
}

pub(super) async fn read_introduction(
    handle: &Handle2, connection: &Connection, scope: db::RecoveryScope, generation: u64,
    endpoint: Id, turn: &StreamTurn,
) -> Result<Option<iroh::EndpointAddr>> {
    let current = || { turn.check()?; super::recovery_readout::check_stop(handle) };
    let hello = handle.call({
        let end = turn.clone();
        move |owner| trace_member_turn!(owner.outgoing_lost_member_probe(scope, generation, endpoint, room::LostMemberProbePeer::Holder, &end), "candidate_holder_start")
    }).await?;
    let (mut send, mut receive) = connection.open_bi().await?;
    send_direct(&mut send, &ControlHello::ProbeLostRoomHolder(hello.clone()), current).await?;
    let Challenge { nonce, proof } = read_direct(&mut receive).await?;
    let subject = issuer_turn(connection, endpoint, true, &hello, nonce)?;
    let claim = handle.call({
        let end = turn.clone();
        let hello = hello.clone();
        move |owner| trace_member_turn!(owner.verify_lost_member_probe_reply(scope, generation, &hello, subject.endpoints, subject, &proof, &end), "candidate_holder_verify")
    }).await?;
    send_room_control(&mut send, &claim, current).await?;
    send.finish()?;
    let introduction: Option<room::LostMemberIssuerIntroduction> = read_room_control(&mut receive).await?;
    receive.read_to_end(0).await?;
    let Some(introduction) = introduction else { return Ok(None); };
    handle.call({
        let end = turn.clone();
        move |owner| trace_member_turn!(owner.resolve_member_issuer_introduction(scope, generation, &hello, endpoint, &claim, &introduction, &end), "candidate_introduction_verify")
    }).await.map(Some)
}
