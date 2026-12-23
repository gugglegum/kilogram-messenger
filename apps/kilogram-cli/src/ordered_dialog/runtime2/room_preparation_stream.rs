//! Pre-loss independent room route preparation. The regular carrier can
//! deliver two introductions. The two leaves exchange directions here.
use super::{groups::recovery_routes::RoomPreparationAuthority, recovery_readout::StreamTurn, runtime::Handle2, *};
use iroh::endpoint::{Connection, RecvStream, SendStream};
use kilogram_protocol::{groups_v1::Signed, recovery_direct_v1::ControlHello, recovery_room_v1 as room, recovery_route_v1::ReadKey};
use kilogram_transport_iroh::recovery_stream::{read_direct, room_session, send_direct};
use serde::{Deserialize, Serialize};

#[derive(Deserialize, Serialize)]
struct ChallengeProof {
    challenges: [Id; 2],
    signed: Signed<room::SessionProof>,
}

fn opposite(side: room::Side) -> room::Side {
    match side { room::Side::Holder => room::Side::Other, room::Side::Other => room::Side::Holder }
}

async fn admit(
    handle: &Handle2,
    hello: room::EstablishRouteHello,
    local_endpoint: Id,
    remote_endpoint: Id,
    local_side: room::Side,
    turn: &StreamTurn,
) -> Result<RoomPreparationAuthority> {
    let guard = turn.clone();
    handle.call(move |owner| owner.admit_room_preparation(&hello, local_endpoint, remote_endpoint, local_side, &guard)).await
}

pub(super) async fn serve(
    handle: &Handle2,
    connection: &Connection,
    mut send: SendStream,
    mut recv: RecvStream,
    hello: room::EstablishRouteHello,
    endpoint: Id,
    turn: &StreamTurn,
) -> Result<()> {
    let side = opposite(hello.initiator);
    let mut challenges = [hello.challenge; 2];
    challenges[side.index()] = super::recovery_readout::challenge()?;
    let authority = admit(handle, hello, endpoint, *connection.remote_id().as_bytes(), side, turn).await?;
    let local = room_session(connection, endpoint, authority.selected, side, challenges)?;
    let signed = handle.call({
        let accepted = authority.clone();
        let guard = turn.clone();
        move |owner| owner.sign_room_preparation_session(&accepted, local, &guard)
    }).await?;
    send_direct(&mut send, &ChallengeProof { challenges, signed }, || {
        turn.check()?;
        super::recovery_readout::check_stop(handle)?;
        authority.check()
    }).await?;
    let peer = read_direct(&mut recv).await?;
    handle.call({
        let accepted = authority.clone();
        let guard = turn.clone();
        let expected = room::SessionProof { side: opposite(side), ..local };
        move |owner| owner.verify_room_preparation_session(&accepted, expected, peer, &guard)
    }).await?;
    begin_directions(handle, authority, send, recv, turn).await
}

pub(super) async fn start(
    handle: &Handle2,
    connection: &Connection,
    hello: room::EstablishRouteHello,
    endpoint: Id,
    turn: &StreamTurn,
) -> Result<()> {
    let side = hello.initiator;
    let challenge = hello.challenge;
    let authority = admit(handle, hello.clone(), endpoint, *connection.remote_id().as_bytes(), side, turn).await?;
    let (mut send, mut recv) = connection.open_bi().await?;
    send_direct(&mut send, &ControlHello::EstablishRoomRoute(hello), || {
        turn.check()?;
        super::recovery_readout::check_stop(handle)?;
        authority.check()
    }).await?;
    let response: ChallengeProof = read_direct(&mut recv).await?;
    ensure!(response.challenges[side.index()] == challenge, "Подтверждение маршрута изменилось");
    let local = room_session(connection, endpoint, authority.selected, side, response.challenges)?;
    let signed = handle.call({
        let accepted = authority.clone();
        let guard = turn.clone();
        let expected = room::SessionProof { side: opposite(side), ..local };
        move |owner| {
            owner.verify_room_preparation_session(&accepted, expected, response.signed, &guard)?;
            owner.sign_room_preparation_session(&accepted, local, &guard)
        }
    }).await?;
    send_direct(&mut send, &signed, || {
        turn.check()?;
        super::recovery_readout::check_stop(handle)?;
        authority.check()
    }).await?;
    begin_directions(handle, authority, send, recv, turn).await
}

async fn begin_directions(
    handle: &Handle2,
    authority: RoomPreparationAuthority,
    send: SendStream,
    recv: RecvStream,
    turn: &StreamTurn,
) -> Result<()> {
    let selected = authority.selected;
    let mut leaves = selected.leaves;
    leaves.sort_unstable();
    let body = room::RoomRoute {
        request: selected.request, room: selected.room, genesis: selected.genesis,
        policy: selected.policy, revision: authority.revision, head: selected.parent, leaves,
        routes: [[0; 32]; 2],
    };
    directions_and_receipts(handle, authority, send, recv, body, turn).await
}

/// Signatures and ready proofs use equal exchange order in both roles.
/// Publication seeds stay in the local Owner and never enter a frame.
async fn directions_and_receipts(
    handle: &Handle2,
    authority: RoomPreparationAuthority,
    mut send: SendStream,
    mut recv: RecvStream,
    template: room::RoomRoute,
    turn: &StreamTurn,
) -> Result<()> {
    let current = || {
        turn.check()?;
        super::recovery_readout::check_stop(handle)?;
        authority.check()
    };
    let local = handle.call({
        let guard = turn.clone();
        let authority = authority.clone();
        let template = template.clone();
        move |owner| {
            authority.check()?;
            owner.prepare_room_route_direction(&authority.admission, &template, &guard)
        }
    }).await?;
    let subject = &authority.admission;
    let local_index = template.leaves.iter().position(|leaf| leaf == &subject.local)
        .context("Выбранный маршрут комнаты изменился")?;
    send_direct(&mut send, &local, current).await?;
    let peer = read_direct::<ReadKey>(&mut recv).await?;
    ensure!(!local.shares_material(&peer), "Маршруты комнаты должны быть независимы");
    let directions = if local_index == 0 { [local, peer] } else { [peer, local] };
    let proposed = room::RoomRoute {
        routes: [directions[0].commitment()?, directions[1].commitment()?],
        ..template
    };
    let own_vote = handle.call({
        let authority = authority.clone();
        let proposed = proposed.clone();
        let guard = turn.clone();
        move |owner| {
            authority.check()?;
            owner.sign_room_preparation_route(&authority.admission, &proposed, &guard)
        }
    }).await?;
    send_direct(&mut send, &own_vote, current).await?;
    let peer_vote = read_direct::<Signed<room::RoomRoute>>(&mut recv).await?;
    let pair = if local_index == 0 { [own_vote, peer_vote] } else { [peer_vote, own_vote] };
    let ready = handle.call({
        let authority = authority.clone();
        let guard = turn.clone();
        move |owner| {
            authority.check()?;
            owner.save_room_preparation_directions(&authority.admission, pair, directions, shared_admin::random()?, &guard)
        }
    }).await?;
    send_direct(&mut send, &ready, current).await?;
    let peer = read_direct::<Signed<room::ReadyRoute>>(&mut recv).await?;
    handle.call({
        let guard = turn.clone();
        let authority = authority.clone();
        move |owner| {
            authority.check()?;
            owner.record_room_preparation_ready(&authority.admission, peer, shared_admin::random()?, &guard)
        }
    }).await?;
    send.finish()?;
    recv.read_to_end(0).await?;
    Ok(())
}
