//! A live authorized Holder obtains a short signed address for one member
//! request. Neither peer gives the request to another room or authorizes MLS.
use super::{groups::lost_member_issuer_address::{RoomIssuerLookup, RoomIssuerLookupBinding},
    recovery_readout::StreamTurn, runtime::Handle2, *};
use iroh::endpoint::{Connection, RecvStream, SendStream};
use kilogram_protocol::{groups_v1::Signed, recovery_direct_v1::ControlHello, recovery_room_v1 as room};
use kilogram_transport_iroh::recovery_stream::{read_direct, read_room_control, room_session, send_direct, send_room_control};
use serde::{Deserialize, Serialize};
use super::room_member_issuer_probe_stream::trace_member_turn;
use std::sync::atomic::Ordering;

#[derive(Serialize, Deserialize)]
struct Challenge {
    challenges: [Id; 2],
    proof: Signed<room::SessionProof>,
}

#[derive(Serialize, Deserialize)]
struct Claim {
    member: Signed<room::LostMemberClaim>,
    holder: Signed<room::SessionProof>,
}

async fn admit(
    handle: &Handle2, hello: RoomIssuerLookup, side: room::Side, expected: Option<db::RecoveryScope>,
    endpoint: Id, peer: Id, turn: &StreamTurn,
) -> Result<RoomIssuerLookupBinding> {
    let guard = turn.clone();
    handle.call(move |owner| owner.bind_room_issuer_lookup(hello, side, expected, endpoint, peer, &guard)).await
}

pub(super) async fn serve(
    handle: &Handle2, connection: &Connection, mut send: SendStream, mut receive: RecvStream,
    hello: RoomIssuerLookup, endpoint: Id, turn: &StreamTurn,
) -> Result<()> {
    let side = room::Side::Other;
    let current = || { turn.check()?; super::recovery_readout::check_stop(handle) };
    let authority = trace_member_turn!(admit(handle, hello, side, None, endpoint, *connection.remote_id().as_bytes(), turn).await, "issuer_address_bind")?;
    let challenges = [hello.challenge, super::recovery_readout::challenge()?];
    let own = room_session(connection, endpoint, authority.selected, side, challenges)?;
    let proof = handle.call({
        let current = authority.clone();
        let guard = turn.clone();
        move |owner| trace_member_turn!(owner.sign_room_issuer_lookup(hello, &current, own, &guard), "issuer_address_sign")
    }).await?;
    send_direct(&mut send, &Challenge { challenges, proof }, current).await?;
    let request: Claim = read_room_control(&mut receive).await?;
    receive.read_to_end(0).await?;
    let other = room::SessionProof { side: room::Side::Holder, ..own };
    let (address, permit) = handle.call({
        let guard = turn.clone();
        move |owner| trace_member_turn!(owner.issue_member_address_after_lookup(hello, &authority, other, &request.holder, &request.member, &guard), "issuer_address_issue")
    }).await?;
    send_room_control(&mut send, &address, || {
        current()?;
        ensure!(permit.load(Ordering::Acquire), "Полномочия комнаты изменились");
        Ok(())
    }).await?;
    send.finish()?;
    send.stopped().await?;
    Ok(())
}

pub(super) async fn start(
    handle: &Handle2, connection: &Connection, scope: db::RecoveryScope, generation: u64,
    endpoint: Id, turn: &StreamTurn,
) -> Result<()> {
    let side = room::Side::Holder;
    let current = || { turn.check()?; super::recovery_readout::check_stop(handle) };
    let (hello, pending) = handle.call({
        let guard = turn.clone();
        move |owner| trace_member_turn!(owner.start_room_issuer_lookup(scope, generation, endpoint, &guard), "holder_address_start")
    }).await?;
    let authority = trace_member_turn!(admit(handle, hello, side, Some(scope), endpoint, *connection.remote_id().as_bytes(), turn).await, "holder_address_bind")?;
    ensure!(authority.generation == generation);
    let (mut send, mut receive) = connection.open_bi().await?;
    send_direct(&mut send, &ControlHello::AskLostRoomIssuerAddress(hello), current).await?;
    let Challenge { challenges, proof } = read_direct(&mut receive).await?;
    ensure!(challenges[side.index()] == hello.challenge);
    let own = room_session(connection, endpoint, authority.selected, side, challenges)?;
    let other = room::SessionProof { side: room::Side::Other, ..own };
    let holder = handle.call({
        let guard = turn.clone();
        let requested = pending.clone();
        move |owner| {
            trace_member_turn!(owner.claim_for_room_issuer_lookup(hello, &authority, &requested, other, &proof, &guard), "holder_address_verify")?;
            owner.sign_room_issuer_lookup(hello, &authority, own, &guard)
        }
    }).await?;
    send_room_control(&mut send, &Claim { member: pending.claim.clone(), holder }, current).await?;
    send.finish()?;
    let address = read_room_control(&mut receive).await?;
    receive.read_to_end(0).await?;
    handle.call({
        let guard = turn.clone();
        move |owner| trace_member_turn!(owner.retain_member_issuer_introduction(&pending, address, endpoint, &guard), "holder_address_retain")
    }).await
}
