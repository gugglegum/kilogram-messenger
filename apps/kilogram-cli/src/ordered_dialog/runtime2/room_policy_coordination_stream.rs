//! Prepares room policy through current creator-to-member carriers. The
//! actual B-to-C direction keys are subsequently exchanged on their stream.
use super::{groups::recovery_policy::{RoomCoordinationAuthority, RoomCoordinationDial}, recovery_readout::StreamTurn, runtime::Handle2, *};
use iroh::endpoint::{Connection, RecvStream, SendStream};
use kilogram_protocol::{groups_v1::Signed, recovery_direct_v1::ControlHello, recovery_room_v1 as room};
use kilogram_transport_iroh::recovery_stream::{read_direct, room_session, send_direct};
use serde::{Deserialize, Serialize};

#[derive(Serialize, Deserialize)]
struct Challenge {
    challenges: [Id; 2],
    proof: Signed<room::SessionProof>,
}

async fn admit(
    handle: &Handle2,
    hello: &room::RoomCoordinationHello,
    local: room::Side,
    endpoint: Id,
    remote: Id,
    turn: &StreamTurn,
) -> Result<RoomCoordinationAuthority> {
    let value = hello.clone();
    let guard = turn.clone();
    handle.call(move |owner| owner.admit_room_coordination(&value, local, endpoint, remote, &guard)).await
}

pub(super) async fn serve(
    handle: &Handle2,
    connection: &Connection,
    mut send: SendStream,
    mut receive: RecvStream,
    hello: room::RoomCoordinationHello,
    endpoint: Id,
    turn: &StreamTurn,
) -> Result<()> {
    let side = room::Side::Other;
    let accepted = admit(handle, &hello, side, endpoint, *connection.remote_id().as_bytes(), turn).await?;
    let current = || { turn.check()?; super::recovery_readout::check_stop(handle)?; accepted.check() };
    let challenges = [hello.challenge, super::recovery_readout::challenge()?];
    let claim = room_session(connection, endpoint, accepted.selected, side, challenges)?;
    let proof = handle.call({
        let accepted = accepted.clone();
        let value = hello.clone();
        let guard = turn.clone();
        move |owner| owner.sign_room_coordination(&value, &accepted, claim, &guard)
    }).await?;
    send_direct(&mut send, &Challenge { challenges, proof }, current).await?;
    let peer = read_direct(&mut receive).await?;
    ensure!(receive.read_to_end(0).await?.is_empty(), "Лишние данные подготовки комнаты");
    let peer_claim = room::SessionProof { side: room::Side::Holder, ..claim };
    let result = handle.call({
        let guard = turn.clone();
        let accepted = accepted.clone();
        move |owner| owner.respond_to_room_coordination(hello, &accepted, peer_claim, &peer, &guard)
    }).await?;
    send_direct(&mut send, &result, current).await?;
    send.finish()?;
    send.stopped().await?;
    Ok(())
}

pub(super) async fn start(
    handle: &Handle2,
    connection: &Connection,
    dial: RoomCoordinationDial,
    endpoint: Id,
    turn: &StreamTurn,
) -> Result<()> {
    let side = room::Side::Holder;
    let accepted = admit(handle, &dial.hello, side, endpoint, *connection.remote_id().as_bytes(), turn).await?;
    let current = || {
        turn.check()?;
        super::recovery_readout::check_stop(handle)?;
        ensure!(now()? < dial.expires, "Соединение с участником истекло");
        accepted.check()
    };
    let (mut send, mut receive) = connection.open_bi().await?;
    send_direct(&mut send, &ControlHello::CoordinateRoomPolicy(dial.hello.clone()), current).await?;
    let Challenge { challenges, proof } = read_direct(&mut receive).await?;
    ensure!(challenges[side.index()] == dial.hello.challenge, "Подтверждение участника изменилось");
    let claim = room_session(connection, endpoint, accepted.selected, side, challenges)?;
    let peer_claim = room::SessionProof { side: room::Side::Other, ..claim };
    let local_proof = handle.call({
        let accepted = accepted.clone();
        let value = dial.hello.clone();
        let peer = proof.clone();
        let guard = turn.clone();
        move |owner| {
            owner.verify_room_coordination(&value, &accepted, peer_claim, &peer, &guard)?;
            owner.sign_room_coordination(&value, &accepted, claim, &guard)
        }
    }).await?;
    send_direct(&mut send, &local_proof, current).await?;
    send.finish()?;
    let response: room::CoordinationReply = read_direct(&mut receive).await?;
    ensure!(receive.read_to_end(0).await?.is_empty(), "Лишние данные подтверждения комнаты");
    handle.call({
        let hello = dial.hello;
        let guard = turn.clone();
        move |owner| owner.accept_room_coordination_response(hello, &accepted, peer_claim, &proof, response, &guard)
    }).await
}
