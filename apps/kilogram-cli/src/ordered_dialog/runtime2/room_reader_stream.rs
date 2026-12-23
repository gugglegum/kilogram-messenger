//! Read back one exact former publisher transition over the independent pair.
use super::{groups::recovery_reader::RoomReaderAuthority, recovery_readout::StreamTurn, runtime::Handle2, *};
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

async fn admit(handle: &Handle2, hello: &room::ReaderHello, scope: Option<db::RecoveryScope>, side: room::Side,
    endpoint: Id, remote: Id, turn: &StreamTurn) -> Result<RoomReaderAuthority> {
    let hello = hello.clone();
    let guard = turn.clone();
    handle.call(move |owner| owner.admit_room_reader(&hello, side, scope, endpoint, remote, &guard)).await
}

pub(super) async fn serve(handle: &Handle2, connection: &Connection, mut send: SendStream, mut receive: RecvStream,
    hello: room::ReaderHello, endpoint: Id, turn: &StreamTurn) -> Result<()> {
    let side = room::Side::Holder;
    let current = || { turn.check()?; super::recovery_readout::check_stop(handle) };
    let known = admit(handle, &hello, None, side, endpoint, *connection.remote_id().as_bytes(), turn).await?;
    let challenges = [super::recovery_readout::challenge()?, hello.challenge];
    let claim = room_session(connection, endpoint, known.selected, side, challenges)?;
    let proof = handle.call({
        let known = known.clone();
        let hello = hello.clone();
        let guard = turn.clone();
        move |owner| owner.sign_room_reader(&hello, &known, claim, &guard)
    }).await?;
    send_direct(&mut send, &Challenge { challenges, proof }, current).await?;
    let proof = read_direct(&mut receive).await?;
    receive.read_to_end(0).await?;
    let other = room::SessionProof { side: room::Side::Other, ..claim };
    let (result, permit) = handle.call({
        let guard = turn.clone();
        move |owner| owner.room_reader_result(&hello, &known, other, &proof, &guard)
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

pub(super) async fn start(handle: &Handle2, connection: &Connection, scope: db::RecoveryScope,
    generation: u64, endpoint: Id, turn: &StreamTurn) -> Result<()> {
    let side = room::Side::Other;
    let current = || { turn.check()?; super::recovery_readout::check_stop(handle) };
    let hello = handle.call(move |owner| owner.room_reader_hello(scope, generation)).await?;
    let known = admit(handle, &hello, Some(scope), side, endpoint, *connection.remote_id().as_bytes(), turn).await?;
    ensure!(known.generation == generation, "Выбранное разрешение изменилось");
    let (mut send, mut receive) = connection.open_bi().await?;
    send_direct(&mut send, &ControlHello::ReadRoomReader(hello.clone()), current).await?;
    let Challenge { challenges, proof } = read_direct(&mut receive).await?;
    ensure!(challenges[side.index()] == hello.challenge, "Подтверждение читателя изменилось");
    let claim = room_session(connection, endpoint, known.selected, side, challenges)?;
    let other = room::SessionProof { side: room::Side::Holder, ..claim };
    let own = handle.call({
        let hello = hello.clone();
        let known = known.clone();
        let guard = turn.clone();
        move |owner| {
            owner.verify_room_reader(&hello, &known, other, &proof, &guard)?;
            owner.sign_room_reader(&hello, &known, claim, &guard)
        }
    }).await?;
    send_direct(&mut send, &own, current).await?;
    send.finish()?;
    let result: Option<room::ReaderDecision> = read_room_control(&mut receive).await?;
    receive.read_to_end(0).await?;
    if let Some(result) = result {
        let guard = turn.clone();
        handle.call(move |owner| owner.observe_room_reader_result(&hello, &known, result, &guard)).await?;
    }
    Ok(())
}
