//! One authenticated recovery turn on an existing holder route. Routing,
//! durable decisions and TLS challenges have separate identities.
use super::{groups::recovery_resume::RoomResumeAuthority, recovery_readout::StreamTurn, runtime::Handle2, *};
use iroh::endpoint::{Connection, RecvStream, SendStream};
use kilogram_protocol::{groups_v1::Signed, recovery_direct_v1::ControlHello, recovery_room_v1 as room};
use kilogram_transport_iroh::recovery_stream::{read_direct, read_resume_control, room_session, send_direct, send_resume_control};
use serde::{Deserialize, Serialize};
use std::sync::atomic::{AtomicBool, Ordering};

#[derive(Serialize, Deserialize)]
struct Challenge { challenges: [Id; 2], proof: Signed<room::SessionProof> }

#[derive(Clone, Serialize, Deserialize)]
pub(super) enum Request {
    Reader(room::ReaderResumeControl),
    Broker(room::ResumeBrokerControl),
}

#[derive(Clone, Serialize, Deserialize)]
pub(super) enum Response {
    Reader(room::ResumeReaderReadback),
    Broker(room::ResumeBrokerReadback),
}

impl Request {
    pub(super) fn check(&self, hello: &room::ResumeHello) -> Result<()> {
        match self { Self::Reader(value) => value.check_hello(hello)?, Self::Broker(value) => value.check_hello(hello)? };
        Ok(())
    }
}

async fn admit(handle: &Handle2, hello: &room::ResumeHello, expected: Option<db::RecoveryScope>, side: room::Side,
    endpoint: Id, peer: Id, turn: &StreamTurn) -> Result<RoomResumeAuthority> {
    let hello = hello.clone();
    let guard = turn.clone();
    handle.call(move |owner| owner.admit_room_resume(&hello, side, expected, endpoint, peer, &guard)).await
}

fn wire_current(handle: &Handle2, turn: &StreamTurn, permit: &AtomicBool) -> Result<()> {
    turn.check()?;
    super::recovery_readout::check_stop(handle)?;
    ensure!(permit.load(Ordering::Acquire), "Разрешение вернуть участие читателя изменилось");
    Ok(())
}

pub(super) async fn serve(handle: &Handle2, connection: &Connection, mut send: SendStream, mut receive: RecvStream,
    hello: room::ResumeHello, endpoint: Id, turn: &StreamTurn) -> Result<()> {
    let side = room::Side::Holder;
    let peer = *connection.remote_id().as_bytes();
    let known = admit(handle, &hello, None, side, endpoint, peer, turn).await?;
    let challenges = [super::recovery_readout::challenge()?, hello.challenge()];
    let local = room_session(connection, endpoint, known.selected, side, challenges)?;
    let (own, starts) = handle.call({
        let hello = hello.clone();
        let known = known.clone();
        let guard = turn.clone();
        move |owner| owner.sign_room_resume(&hello, &known, local, &guard)
    }).await?;
    send_direct(&mut send, &Challenge { challenges, proof: own }, || wire_current(handle, turn, &starts)).await?;
    let proof: Signed<room::SessionProof> = read_direct(&mut receive).await?;
    let other = room::SessionProof { side: room::Side::Other, ..local };
    handle.call({
        let hello = hello.clone();
        let known = known.clone();
        let proof = proof.clone();
        let guard = turn.clone();
        move |owner| owner.verify_room_resume(&hello, &known, other, &proof, &guard).map(|_| ())
    }).await?;
    let request: Request = read_resume_control(&mut receive).await?;
    receive.read_to_end(0).await?;
    request.check(&hello)?;
    let (result, permit) = handle.call({
        let guard = turn.clone();
        move |owner| owner.handle_room_resume(&hello, &known, other, &proof, request, &guard)
    }).await?;
    send_resume_control(&mut send, &result, || wire_current(handle, turn, &permit)).await?;
    send.finish()?;
    send.stopped().await?;
    Ok(())
}

pub(super) async fn start(handle: &Handle2, connection: &Connection, scope: db::RecoveryScope,
    generation: u64, for_creator: bool, endpoint: Id, turn: &StreamTurn) -> Result<()> {
    let Some((hello, request)) = handle.call(move |owner| owner.outgoing_room_resume(scope, generation, for_creator)).await? else { return Ok(()); };
    request.check(&hello)?;
    let side = room::Side::Other;
    let known = admit(handle, &hello, Some(scope), side, endpoint, *connection.remote_id().as_bytes(), turn).await?;
    ensure!(known.generation == generation, "Разрешение вернуть участие изменилось");
    let (mut send, mut receive) = connection.open_bi().await?;
    send_direct(&mut send, &ControlHello::CoordinateRoomResume(hello.clone()), || {
        turn.check()?;
        super::recovery_readout::check_stop(handle)
    }).await?;
    let Challenge { challenges, proof } = read_direct(&mut receive).await?;
    ensure!(challenges[side.index()] == hello.challenge(), "Подтверждение маршрута изменилось");
    let local = room_session(connection, endpoint, known.selected, side, challenges)?;
    let other = room::SessionProof { side: room::Side::Holder, ..local };
    let (own, permit) = handle.call({
        let hello = hello.clone();
        let known = known.clone();
        let guard = turn.clone();
        move |owner| {
            owner.verify_room_resume(&hello, &known, other, &proof, &guard)?;
            owner.sign_room_resume(&hello, &known, local, &guard)
        }
    }).await?;
    send_direct(&mut send, &own, || wire_current(handle, turn, &permit)).await?;
    send_resume_control(&mut send, &request, || wire_current(handle, turn, &permit)).await?;
    send.finish()?;
    let reply = read_resume_control(&mut receive).await?;
    receive.read_to_end(0).await?;
    handle.call({
        let guard = turn.clone();
        move |owner| owner.accept_room_resume_readback(&hello, &known, request, reply, &guard)
    }).await
}
