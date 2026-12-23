//! Move one exact signed cut between roles that have already proved their
//! authority on the selected room route.
use super::{groups::recovery_reader::RoomCutAuthority, recovery_readout::StreamTurn, runtime::Handle2, *};
use iroh::endpoint::{Connection, RecvStream, SendStream};
use kilogram_protocol::{groups_v1::Signed, recovery_direct_v1::ControlHello, recovery_room_v1 as room};
use kilogram_transport_iroh::recovery_stream::{read_direct, room_session, send_direct};
use serde::{Deserialize, Serialize};
use std::sync::atomic::Ordering;

#[derive(Serialize, Deserialize)]
struct Challenge { challenges: [Id; 2], proof: Signed<room::SessionProof> }

async fn admit(handle: &Handle2, hello: &room::CutHello, scope: Option<db::RecoveryScope>, side: room::Side,
    endpoint: Id, remote: Id, turn: &StreamTurn) -> Result<RoomCutAuthority> {
    let hello = hello.clone();
    let guard = turn.clone();
    handle.call(move |owner| owner.admit_room_cut(&hello, side, scope, endpoint, remote, &guard)).await
}

pub(super) async fn serve(handle: &Handle2, connection: &Connection, mut send: SendStream, mut receive: RecvStream,
    hello: room::CutHello, endpoint: Id, turn: &StreamTurn) -> Result<()> {
    let side = room::Side::Holder;
    let current = || { turn.check()?; super::recovery_readout::check_stop(handle) };
    let known = admit(handle, &hello, None, side, endpoint, *connection.remote_id().as_bytes(), turn).await?;
    let challenges = [super::recovery_readout::challenge()?, hello.challenge()];
    let local = room_session(connection, endpoint, known.selected, side, challenges)?;
    let proof = handle.call({
        let known = known.clone();
        let hello = hello.clone();
        let guard = turn.clone();
        move |owner| owner.sign_room_cut_session(&hello, &known, local, &guard)
    }).await?;
    send_direct(&mut send, &Challenge { challenges, proof }, current).await?;
    let proof: Signed<room::SessionProof> = read_direct(&mut receive).await?;
    let peer = room::SessionProof { side: room::Side::Other, ..local };
    handle.call({
        let hello = hello.clone();
        let known = known.clone();
        let proof = proof.clone();
        let guard = turn.clone();
        move |owner| owner.verify_room_cut_session(&hello, &known, peer, &proof, &guard)
    }).await?;
    let value = read_direct(&mut receive).await?;
    receive.read_to_end(0).await?;
    let (answer, permit) = handle.call({
        let guard = turn.clone();
        move |owner| owner.read_or_store_room_cut(&hello, &known, peer, &proof, value, &guard)
    }).await?;
    send_direct(&mut send, &answer, || {
        current()?;
        ensure!(permit.load(Ordering::Acquire), "Разрешение сверки границы изменилось");
        Ok(())
    }).await?;
    send.finish()?;
    send.stopped().await?;
    Ok(())
}

pub(super) async fn start(handle: &Handle2, connection: &Connection, scope: db::RecoveryScope,
    generation: u64, for_creator: bool, endpoint: Id, turn: &StreamTurn) -> Result<()> {
    let side = room::Side::Other;
    let current = || { turn.check()?; super::recovery_readout::check_stop(handle) };
    let Some((hello, offer)) = handle.call(move |owner| owner.outgoing_room_cut(scope, generation, for_creator)).await? else { return Ok(()); };
    let known = admit(handle, &hello, Some(scope), side, endpoint, *connection.remote_id().as_bytes(), turn).await?;
    ensure!(known.generation == generation, "Выбранное разрешение изменилось");
    let (mut send, mut receive) = connection.open_bi().await?;
    send_direct(&mut send, &ControlHello::CoordinateRoomCut(hello.clone()), current).await?;
    let Challenge { challenges, proof } = read_direct(&mut receive).await?;
    ensure!(hello.challenge() == challenges[side.index()], "Подтверждение границы изменилось");
    let local = room_session(connection, endpoint, known.selected, side, challenges)?;
    let other = room::SessionProof { side: room::Side::Holder, ..local };
    let (own, permit) = handle.call({
        let hello = hello.clone();
        let known = known.clone();
        let guard = turn.clone();
        move |owner| {
            let permit = owner.verify_room_cut_session(&hello, &known, other, &proof, &guard)?;
            Ok((owner.sign_room_cut_session(&hello, &known, local, &guard)?, permit))
        }
    }).await?;
    let current = || {
        current()?;
        ensure!(permit.load(Ordering::Acquire), "Разрешение для границы изменилось");
        Ok(())
    };
    send_direct(&mut send, &own, current).await?;
    send_direct(&mut send, &offer, current).await?;
    send.finish()?;
    let answer = read_direct(&mut receive).await?;
    receive.read_to_end(0).await?;
    handle.call({
        let guard = turn.clone();
        move |owner| owner.accept_room_cut_readback(&hello, &known, answer, &guard)
    }).await
}
