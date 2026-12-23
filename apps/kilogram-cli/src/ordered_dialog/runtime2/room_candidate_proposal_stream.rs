//! A bounded creator candidate offer over an authenticated Room recovery turn.
//! An offer receipt preserves the request. It cannot change active membership.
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
    hello: &room::CandidateHello,
    scope: Option<db::RecoveryScope>,
    side: room::Side,
    endpoint: Id,
    remote: Id,
    turn: &StreamTurn,
) -> Result<CandidateAuthority> {
    let hello = hello.clone();
    let guard = turn.clone();
    handle.call(move |owner| owner.admit_room_candidate(&hello, side, scope, endpoint, remote, &guard)).await
}

fn offer_id(offer: &room::CandidateOffer) -> Result<Id> {
    use kilogram_protocol::groups_v1 as wire;
    Ok(wire::digest(b"kg/room-recovery/offer-readback/v1", &wire::encode(&offer.intent, wire::MAX_CONTROL)?))
}

pub(super) async fn serve(
    handle: &Handle2,
    connection: &Connection,
    mut send: SendStream,
    mut receive: RecvStream,
    hello: room::CandidateHello,
    endpoint: Id,
    turn: &StreamTurn,
) -> Result<()> {
    let side = room::Side::Holder;
    let current = || { turn.check()?; super::recovery_readout::check_stop(handle) };
    let accepted = admit(handle, &hello, None, side, endpoint, *connection.remote_id().as_bytes(), turn).await?;
    let challenges = [super::recovery_readout::challenge()?, hello.challenge];
    let claim = room_session(connection, endpoint, accepted.selected, side, challenges)?;
    let proof = handle.call({
        let accepted = accepted.clone();
        let hello = hello.clone();
        let guard = turn.clone();
        move |owner| owner.sign_room_candidate_session(&hello, &accepted, claim, &guard)
    }).await?;
    send_direct(&mut send, &Challenge { challenges, proof }, current).await?;
    let proof = read_direct(&mut receive).await?;
    let other = room::SessionProof { side: room::Side::Other, ..claim };
    let (verified, direction, permit) = handle.call({
        let guard = turn.clone();
        move |owner| {
            let verified = owner.verify_room_candidate_session(&hello, &accepted, other, &proof, &guard)?;
            let direction = owner.share_room_holder_direction(&verified, &guard)?;
            let permit = owner.room_candidate_send_permit(&verified, &guard)?;
            Ok((verified, direction, permit))
        }
    }).await?;
    let current = || {
        current()?;
        ensure!(permit.load(Ordering::Acquire), "Разрешение хранителя изменилось");
        Ok(())
    };
    send_direct(&mut send, &direction, current).await?;
    let offer: room::CandidateOffer = read_room_control(&mut receive).await?;
    let receipt = offer_id(&offer)?;
    let stage = handle.call({
        let guard = turn.clone();
        let verified = verified.clone();
        move |owner| {
            owner.observe_room_candidate_offer(&verified, offer, &guard)?;
            owner.room_holder_stage_for_candidate(&verified, &guard)
        }
    }).await?;
    send_direct(&mut send, &receipt, current).await?;
    let staged = stage.is_some();
    send_room_control(&mut send, &stage, current).await?;
    let confirmed: Option<Signed<room::Stage>> = read_direct(&mut receive).await?;
    receive.read_to_end(0).await?;
    if let Some(confirmed) = confirmed {
        ensure!(staged, "Хранитель не предлагал смену создателя в этом сеансе");
        handle.call({
            let guard = turn.clone();
            move |owner| owner.record_room_holder_confirmation(&verified, confirmed, &guard)
        }).await?;
    }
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
    let hello = handle.call(move |owner| owner.room_candidate_hello(scope, settings_generation)).await?;
    let side = room::Side::Other;
    let current = || { turn.check()?; super::recovery_readout::check_stop(handle) };
    let accepted = admit(handle, &hello, Some(scope), side, endpoint, *connection.remote_id().as_bytes(), turn).await?;
    ensure!(accepted.settings_generation == settings_generation, "Выбранное разрешение изменилось");
    let (mut send, mut receive) = connection.open_bi().await?;
    send_direct(&mut send, &ControlHello::OfferRoomCreator(hello.clone()), current).await?;
    let Challenge { challenges, proof } = read_direct(&mut receive).await?;
    ensure!(challenges[side.index()] == hello.challenge, "Подтверждение создателя изменилось");
    let claim = room_session(connection, endpoint, accepted.selected, side, challenges)?;
    let other = room::SessionProof { side: room::Side::Holder, ..claim };
    let (verified, own, permit) = handle.call({
        let guard = turn.clone();
        move |owner| {
            let verified = owner.verify_room_candidate_session(&hello, &accepted, other, &proof, &guard)?;
            let own = owner.sign_room_candidate_session(&hello, &accepted, claim, &guard)?;
            let permit = owner.room_candidate_send_permit(&verified, &guard)?;
            Ok((verified, own, permit))
        }
    }).await?;
    let current = || {
        current()?;
        ensure!(permit.load(Ordering::Acquire), "Разрешение создателя изменилось");
        Ok(())
    };
    send_direct(&mut send, &own, current).await?;
    let holder = read_direct(&mut receive).await?;
    let offer = handle.call({
        let guard = turn.clone();
        let verified = verified.clone();
        move |owner| owner.prepare_room_candidate_offer(&verified, holder, &guard)
    }).await?;
    let receipt = offer_id(&offer)?;
    send_room_control(&mut send, &offer, current).await?;
    ensure!(read_direct::<Id>(&mut receive).await? == receipt, "Хранитель подтвердил другое предложение");
    let stage: Option<room::CreatorStageEnvelope> = read_room_control(&mut receive).await?;
    let confirmed = if let Some(stage) = stage {
        let guard = turn.clone();
        handle.call(move |owner| owner.staged_room_candidate_confirmation(&verified, stage, &guard)).await?
    } else { None };
    send_direct(&mut send, &confirmed, current).await?;
    send.finish()?;
    receive.read_to_end(0).await?;
    Ok(())
}
