//! Read one immutable Room cutover outcome on the successor route.
//! The holder never changes state in this operation.
use super::{groups::recovery_candidate::CandidateAuthority, recovery_readout::StreamTurn, runtime::Handle2, *};
use iroh::endpoint::{Connection, RecvStream, SendStream};
use kilogram_protocol::{groups_v1::Signed, recovery_direct_v1::ControlHello, recovery_room_v1 as room};
use kilogram_transport_iroh::recovery_stream::{read_direct, read_room_control, room_session, send_direct, send_room_control};
use serde::{Deserialize, Serialize};
use std::sync::atomic::Ordering;

#[derive(Serialize, Deserialize)]
struct Challenge {
    challenges: [Id; 2],
    proof: Signed<room::SessionProof>,
}

async fn admit(
    handle: &Handle2,
    hello: &room::CreatorReadHello,
    scope: Option<db::RecoveryScope>,
    renewal: bool,
    side: room::Side,
    endpoint: Id,
    remote: Id,
    turn: &StreamTurn,
) -> Result<CandidateAuthority> {
    let hello = hello.clone();
    let guard = turn.clone();
    handle.call(move |owner| owner.admit_room_creator_read(&hello, side, scope, renewal, endpoint, remote, &guard)).await
}

pub(super) async fn serve(
    handle: &Handle2,
    connection: &Connection,
    mut send: SendStream,
    mut receive: RecvStream,
    hello: room::CreatorReadHello,
    renewal: bool,
    endpoint: Id,
    turn: &StreamTurn,
) -> Result<()> {
    let side = room::Side::Holder;
    let current = || { turn.check()?; super::recovery_readout::check_stop(handle) };
    let known = admit(handle, &hello, None, renewal, side, endpoint, *connection.remote_id().as_bytes(), turn).await?;
    let challenges = [super::recovery_readout::challenge()?, hello.candidate.challenge];
    let claim = room_session(connection, endpoint, known.selected, side, challenges)?;
    let proof = handle.call({
        let known = known.clone();
        let hello = hello.clone();
        let guard = turn.clone();
        move |owner| owner.sign_room_creator_read(&hello, &known, claim, &guard)
    }).await?;
    send_direct(&mut send, &Challenge { challenges, proof }, current).await?;
    let proof = read_direct(&mut receive).await?;
    let vote = if renewal { Some(read_direct(&mut receive).await?) } else { None };
    receive.read_to_end(0).await?;
    let other = room::SessionProof { side: room::Side::Other, ..claim };
    let (result, permit) = handle.call({
        let guard = turn.clone();
        move |owner| {
            if let Some(vote) = vote {
                owner.verify_room_creator_read(&hello, &known, other, &proof, &guard)?;
                owner.accept_room_renewal_vote(&hello, &known, vote, &guard)?;
            }
            owner.room_creator_read_result(&hello, &known, other, &proof, &guard)
        }
    }).await?;
    send_room_control(&mut send, &result, || {
        current()?;
        ensure!(permit.load(Ordering::Acquire), "Разрешение для сверки комнаты изменилось");
        Ok(())
    }).await?;
    send.finish()?;
    send.stopped().await?;
    Ok(())
}

pub(super) async fn start(
    handle: &Handle2,
    connection: &Connection,
    scope: db::RecoveryScope,
    settings_generation: u64,
    endpoint: Id,
    turn: &StreamTurn,
) -> Result<()> {
    let side = room::Side::Other;
    let current = || { turn.check()?; super::recovery_readout::check_stop(handle) };
    let hello = handle.call(move |owner| owner.room_creator_read_hello(scope, settings_generation)).await?;
    let vote = handle.call(move |owner| owner.room_renewal_for_rendezvous(scope, settings_generation)).await?;
    let known = admit(handle, &hello, Some(scope), vote.is_some(), side, endpoint, *connection.remote_id().as_bytes(), turn).await?;
    ensure!(known.settings_generation == settings_generation, "Выбранное разрешение изменилось");
    let (mut send, mut receive) = connection.open_bi().await?;
    let command = if vote.is_some() { ControlHello::ConfirmRoomCreatorRenewal(hello.clone()) }
        else { ControlHello::ReadRoomCreator(hello.clone()) };
    send_direct(&mut send, &command, current).await?;
    let Challenge { challenges, proof } = read_direct(&mut receive).await?;
    ensure!(challenges[side.index()] == hello.candidate.challenge, "Подтверждение создателя изменилось");
    let claim = room_session(connection, endpoint, known.selected, side, challenges)?;
    let other = room::SessionProof { side: room::Side::Holder, ..claim };
    let own = handle.call({
        let guard = turn.clone();
        let hello = hello.clone();
        let known = known.clone();
        move |owner| {
            owner.verify_room_creator_read(&hello, &known, other, &proof, &guard)?;
            owner.sign_room_creator_read(&hello, &known, claim, &guard)
        }
    }).await?;
    send_direct(&mut send, &own, current).await?;
    if let Some(vote) = vote { send_direct(&mut send, &vote, current).await?; }
    send.finish()?;
    let outcome = read_room_control(&mut receive).await?;
    receive.read_to_end(0).await?;
    match outcome {
        room::CreatorReadback::RenewalOffer { envelope, holder } => {
            handle.call({
                let guard = turn.clone();
                move |owner| owner.observe_room_stage_renewal(&hello, &known, *envelope, holder, &guard)
            }).await?;
        }
        room::CreatorReadback::Committed(certificate) => {
            ensure!(certificate.intent.data.request == hello.candidate.request && certificate.holder_stage.data.intent == hello.intent);
            handle.call({
                let guard = turn.clone();
                move |owner| owner.activate_room_creator_after_readback(scope, settings_generation, *certificate, &guard)
            }).await?;
        }
        room::CreatorReadback::Observed { request } | room::CreatorReadback::Staged { request, .. }
            | room::CreatorReadback::Confirmed { request, .. } => ensure!(request == hello.candidate.request),
    }
    Ok(())
}
