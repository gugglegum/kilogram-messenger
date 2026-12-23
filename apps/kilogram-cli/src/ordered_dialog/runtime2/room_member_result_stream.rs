//! Commit or read back one exact member replacement over a fresh connection.
use super::{groups::lost_member_result_authority::LostMemberResultTurn,
    recovery_readout::StreamTurn, runtime::Handle2, *};
use iroh::endpoint::{Connection, RecvStream, SendStream};
use kilogram_protocol::{groups_v1::Signed, recovery_direct_v1::ControlHello, recovery_room_v1 as room};
use kilogram_transport_iroh::recovery_stream::{read_direct, read_room_control, room_session, send_direct, send_room_control};
use serde::{Deserialize, Serialize};

#[derive(Serialize, Deserialize)]
struct Challenge {
    challenges: [Id; 2],
    proof: Signed<room::SessionProof>,
}

#[derive(Serialize, Deserialize)]
struct Approval {
    proof: Signed<room::SessionProof>,
    stage: Signed<room::LostMemberStage>,
}

async fn admit(
    handle: &Handle2, connection: &Connection, hello: room::LostMemberReadbackHello,
    side: room::Side, expected: Option<db::RecoveryScope>, endpoint: Id, turn: &StreamTurn,
) -> Result<LostMemberResultTurn> {
    let remote = *connection.remote_id().as_bytes();
    let guard = turn.clone();
    handle.call(move |owner| owner.admit_lost_member_result_turn(hello, side, expected, endpoint, remote, &guard)).await
}

pub(super) async fn serve(
    handle: &Handle2, connection: &Connection, mut send: SendStream, mut receive: RecvStream,
    hello: room::LostMemberReadbackHello, endpoint: Id, turn: &StreamTurn,
) -> Result<()> {
    let side = room::Side::Holder;
    let current = || { turn.check()?; super::recovery_readout::check_stop(handle) };
    let exact = admit(handle, connection, hello, side, None, endpoint, turn).await?;
    let challenges = [super::recovery_readout::challenge()?, hello.challenge];
    let own = room_session(connection, endpoint, exact.selected, side, challenges)?;
    let proof = handle.call({
        let exact = exact.clone();
        let end = turn.clone();
        move |owner| owner.sign_lost_member_result_turn(&exact, own, &end)
    }).await?;
    send_direct(&mut send, &Challenge { challenges, proof }, current).await?;
    let member: Approval = read_room_control(&mut receive).await?;
    let other = room::SessionProof { side: room::Side::Other, ..own };
    let remote = member.proof.clone();
    let (result, permit) = handle.call({
        let end = turn.clone();
        let exact = exact.clone();
        move |owner| {
            let result = owner.commit_exact_lost_room_member(&exact, other, &member.proof, member.stage, &end)?;
            owner.current_lost_member_result_turn(&exact, &end)?;
            let permit = owner.recovery_proposal_permits.entry(exact.scope)
                .or_insert_with(|| std::sync::Arc::new(std::sync::atomic::AtomicBool::new(true))).clone();
            Ok((result, permit))
        }
    }).await?;
    let allowed = || {
        current()?;
        ensure!(permit.load(std::sync::atomic::Ordering::Acquire), "Полномочия комнаты изменились");
        Ok(())
    };
    #[cfg(test)]
    if test_observer::withhold(hello.room, &result) {
        allowed()?;
        return Ok(());
    }
    send_room_control(&mut send, &result, allowed).await?;
    if matches!(result, room::LostMemberReadback::Committed(_)) {
        let receipt: Signed<room::LostMemberActivated> = read_room_control(&mut receive).await?;
        receive.read_to_end(0).await?;
        handle.call({
            let end = turn.clone();
            let receipt = receipt.clone();
            move |owner| owner.acknowledge_member_activation(&exact, other, &remote, receipt, &end)
        }).await?;
        send_direct(&mut send, &receipt.data, allowed).await?;
    } else {
        receive.read_to_end(0).await?;
    }
    send.finish()?;
    send.stopped().await?;
    Ok(())
}

pub(super) async fn start(
    handle: &Handle2, connection: &Connection, scope: db::RecoveryScope, generation: u64,
    endpoint: Id, turn: &StreamTurn,
) -> Result<()> {
    let side = room::Side::Other;
    let current = || { turn.check()?; super::recovery_readout::check_stop(handle) };
    let hello = handle.call({
        let end = turn.clone();
        move |owner| owner.outgoing_lost_member_result(scope, generation, endpoint, &end)
    }).await?;
    let exact = admit(handle, connection, hello, side, Some(scope), endpoint, turn).await?;
    ensure!(exact.generation == generation);
    let (mut send, mut receive) = connection.open_bi().await?;
    send_direct(&mut send, &ControlHello::ReadReturnedRoomMember(hello), current).await?;
    let Challenge { challenges, proof } = read_direct(&mut receive).await?;
    ensure!(challenges[side.index()] == hello.challenge);
    let own = room_session(connection, endpoint, exact.selected, side, challenges)?;
    let issuer = room::SessionProof { side: room::Side::Holder, ..own };
    let approval = handle.call({
        let exact = exact.clone();
        let issuer_proof = proof.clone();
        let end = turn.clone();
        move |owner| {
            let stage = owner.proof_for_lost_member_result(&exact, issuer, &issuer_proof, &end)?;
            let proof = owner.sign_lost_member_result_turn(&exact, own, &end)?;
            Ok(Approval { proof, stage })
        }
    }).await?;
    send_room_control(&mut send, &approval, current).await?;
    let answer: room::LostMemberReadback = read_room_control(&mut receive).await?;
    match answer {
        room::LostMemberReadback::Committed(transition) => {
            let receipt = handle.call({
                let end = turn.clone();
                let exact = exact.clone();
                let proof = proof.clone();
                move |owner| owner.activate_confirmed_lost_member(&exact, issuer, &proof, *transition, &end)
            }).await?;
            send_room_control(&mut send, &receipt, current).await?;
            send.finish()?;
            let answer: room::LostMemberActivated = read_direct(&mut receive).await?;
            receive.read_to_end(0).await?;
            ensure!(answer == receipt.data, "Ответ относится к другому установленному участию");
            handle.call({
                let end = turn.clone();
                move |owner| owner.accept_member_activation_notice(&exact, issuer, &proof, receipt, &end)
            }).await
        }
        room::LostMemberReadback::AwaitingRenewal { request, stage } => {
            ensure!(request == exact.selected.request && stage == exact.selected.selected);
            send.finish()?;
            receive.read_to_end(0).await?;
            Ok(())
        }
    }
}

#[cfg(test)]
mod test_observer {
    use super::*;

    static HELD: std::sync::Mutex<Option<Id>> = std::sync::Mutex::new(None);

    pub(in crate::ordered_dialog::runtime2) struct HoldMemberResult(Id);

    pub(in crate::ordered_dialog::runtime2) fn hold_member_result(room: Id) -> Result<HoldMemberResult> {
        let mut current = HELD.lock().map_err(|_| anyhow::anyhow!("Poisoned member result fixture"))?;
        ensure!(current.is_none(), "Member result fixture already active");
        *current = Some(room);
        Ok(HoldMemberResult(room))
    }

    pub(super) fn withhold(room: Id, answer: &room::LostMemberReadback) -> bool {
        matches!(answer, room::LostMemberReadback::Committed(_))
            && HELD.lock().is_ok_and(|current| *current == Some(room))
    }

    impl Drop for HoldMemberResult {
        fn drop(&mut self) {
            if let Ok(mut current) = HELD.lock() {
                if *current == Some(self.0) { *current = None; }
            }
        }
    }
}

#[cfg(test)]
pub(in crate::ordered_dialog::runtime2) use test_observer::hold_member_result;
