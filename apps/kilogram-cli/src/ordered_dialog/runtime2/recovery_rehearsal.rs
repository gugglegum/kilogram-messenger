//! Authenticate fresh scoped holders before any native preparation frame.
//! An opened transcript is an exact durable rehearsal, never ordinary Send.
use super::{
    recovery_readout::{StreamTurn, challenge, check_stop},
    runtime::Handle2,
    *,
};
use crate::ordered_dialog::runtime2::owner_recovery_proposal::rehearsal::{FinalChoice, NativeAuthority};
use crate::ordered_dialog::runtime2::owner_scoped::advance::{AdvanceApproval, LaneContribution};
use iroh::endpoint::{Connection, RecvStream, SendStream};
use kilogram_protocol::{groups_v1::Signed, recovery_direct_v1 as direct};
use kilogram_transport_iroh::recovery_stream::{read_direct, send_direct, session};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use zeroize::Zeroizing;

#[derive(Serialize, Deserialize)]
struct Challenge {
    value: direct::RehearsalChallenge,
    status: Signed<direct::RehearsalStatus>,
}

#[derive(Serialize, Deserialize)]
struct Proceed {
    status: Signed<direct::RehearsalStatus>,
    opening: direct::NativeOpening,
    opened: Signed<direct::Opened>,
}

const PIECE: usize = 6 * 1024;
const REHEARSAL_BODY: usize = 24 * 1024;

#[derive(Serialize, Deserialize)]
struct Piece {
    total: u16,
    offset: u16,
    value: kilogram_protocol::groups_v1::Limited<u8, PIECE>,
}

async fn send_rehearsal<T: Serialize>(
    send: &mut SendStream,
    value: &T,
    current: impl Fn() -> Result<()>,
) -> Result<()> {
    use kilogram_protocol::groups_v1 as wire;
    let bytes = Zeroizing::new(wire::encode(value, REHEARSAL_BODY)?);
    ensure!(!bytes.is_empty(), "Empty rehearsal frame");
    for (index, piece) in bytes.chunks(PIECE).enumerate() {
        send_direct(
            send,
            &Piece {
                total: bytes.len() as u16,
                offset: (index * PIECE) as u16,
                value: wire::Limited::new(piece.to_vec())?,
            },
            &current,
        )
        .await?;
    }
    Ok(())
}

async fn read_rehearsal<T: DeserializeOwned + Serialize>(
    receive: &mut RecvStream,
    current: impl Fn() -> Result<()>,
) -> Result<T> {
    let mut bytes = Zeroizing::new(Vec::new());
    let mut total = 0;
    for index in 0..REHEARSAL_BODY.div_ceil(PIECE) {
        current()?;
        let piece: Piece = read_direct(receive).await?;
        current()?;
        if index == 0 {
            total = usize::from(piece.total);
            ensure!(
                (1..=REHEARSAL_BODY).contains(&total),
                "Rehearsal frame size changed"
            );
            bytes.reserve(total);
        }
        ensure!(
            usize::from(piece.total) == total
                && usize::from(piece.offset) == bytes.len()
                && piece.value.len() == (total - bytes.len()).min(PIECE),
            "Rehearsal frame sequence changed"
        );
        bytes.extend_from_slice(&piece.value);
        if bytes.len() == total {
            return Ok(kilogram_protocol::groups_v1::decode(
                &bytes,
                REHEARSAL_BODY,
            )?);
        }
    }
    anyhow::bail!("Rehearsal frame count changed")
}

pub(super) async fn serve(
    handle: &Handle2,
    connection: &Connection,
    mut send: SendStream,
    mut receive: RecvStream,
    hello: direct::RehearsalHello,
    local_endpoint: Id,
    turn: &StreamTurn,
) -> Result<()> {
    let remote_endpoint = *connection.remote_id().as_bytes();
    let auth = handle
        .call({
            let turn = turn.clone();
            move |owner| owner.admit_native_rehearsal(hello, local_endpoint, remote_endpoint, &turn)
        })
        .await?;
    let local = auth.subject()?;
    let mut challenges = [hello.challenge; 2];
    challenges[local.role.index()] = challenge()?;
    let current = session(
        connection,
        local_endpoint,
        local,
        direct::Action::Continue,
        challenges,
    )?;
    let status = handle
        .call({
            let auth = auth.clone();
            let current = current.clone();
            let turn = turn.clone();
            move |owner| owner.native_rehearsal_status(&auth, current, &turn)
        })
        .await?;
    let alive = || {
        turn.check()?;
        check_stop(handle)?;
        auth.check()
    };
    send_direct(
        &mut send,
        &Challenge {
            value: direct::RehearsalChallenge {
                subject: local,
                challenges,
            },
            status: status.clone(),
        },
        alive,
    )
    .await?;
    let proceed: Proceed = read_direct(&mut receive).await?;
    let (own, opening) = handle
        .call({
            let auth = auth.clone();
            let current = current.clone();
            let turn = turn.clone();
            move |owner| {
                owner.retain_native_opening(
                    &auth,
                    current,
                    status,
                    proceed.status,
                    proceed.opening,
                    proceed.opened,
                    &turn,
                )
            }
        })
        .await?;
    send_direct(&mut send, &own, alive).await?;
    // Both signatures now live at this Owner. The initiating half must
    // retain the same exact proof before it releases the first lane frame.
    exchange_native_lanes(handle, auth, current, opening, send, receive, turn).await
}

pub(super) async fn start(
    handle: &Handle2,
    connection: &Connection,
    scope: db::RecoveryScope,
    expected: u64,
    local_endpoint: Id,
    turn: &StreamTurn,
) -> Result<()> {
    let remote = *connection.remote_id().as_bytes();
    let fresh = challenge()?;
    let (hello, auth) = handle
        .call({
            let turn = turn.clone();
            move |owner| {
                owner.begin_native_rehearsal(scope, expected, local_endpoint, remote, fresh, &turn)
            }
        })
        .await?;
    let (mut send, mut receive) = connection.open_bi().await?;
    let alive = || {
        turn.check()?;
        check_stop(handle)?;
        auth.check()
    };
    send_direct(&mut send, &direct::ControlHello::Rehearse(hello), alive).await?;
    let challenger: Challenge = read_direct(&mut receive).await?;
    ensure!(
        challenger.value.challenges[hello.subject.role.index()] == fresh,
        "Recovery challenge changed"
    );
    let current = session(
        connection,
        local_endpoint,
        hello.subject,
        direct::Action::Continue,
        challenger.value.challenges,
    )?;
    let (status, opening, opened) = handle
        .call({
            let auth = auth.clone();
            let current = current.clone();
            let turn = turn.clone();
            move |owner| owner.propose_native_opening(&auth, current, challenger.status, &turn)
        })
        .await?;
    send_direct(
        &mut send,
        &Proceed {
            status,
            opening: opening.clone(),
            opened,
        },
        alive,
    )
    .await?;
    let peer = read_direct(&mut receive).await?;
    handle
        .call({
            let auth = auth.clone();
            let current = current.clone();
            let opening = opening.clone();
            let turn = turn.clone();
            move |owner| owner.confirm_native_opening(&auth, current, opening, peer, &turn)
        })
        .await?;
    exchange_native_lanes(handle, auth, current, opening, send, receive, turn).await
}

async fn exchange_native_lanes(
    handle: &Handle2,
    auth: NativeAuthority,
    session: direct::Session,
    opening: direct::NativeOpening,
    mut send: SendStream,
    mut receive: RecvStream,
    turn: &StreamTurn,
) -> Result<()> {
    let active = || {
        turn.check()?;
        check_stop(handle)?;
        auth.check()
    };
    let own = handle
        .call({
            let auth = auth.clone();
            let session = session.clone();
            let opening = opening.clone();
            let turn = turn.clone();
            move |owner| owner.native_rehearsal_offer(&auth, &session, &opening, &turn)
        })
        .await?;
    let (_, peer_offer) = tokio::try_join!(
        send_rehearsal(&mut send, &own, active),
        read_rehearsal(&mut receive, active)
    )?;
    let approval = handle
        .call({
            let auth = auth.clone();
            let session = session.clone();
            let opening = opening.clone();
            let turn = turn.clone();
            move |owner| {
                owner.native_rehearsal_approve_lanes(&auth, &session, &opening, peer_offer, &turn)
            }
        })
        .await?;
    let (_, peer_approval): (_, AdvanceApproval) = tokio::try_join!(
        send_rehearsal(&mut send, &approval, active),
        read_rehearsal(&mut receive, active)
    )?;
    let mut incoming = None;
    let mut ready = None;
    for _ in 0..5 {
        let (output, completed) = handle
            .call({
                let auth = auth.clone();
                let session = session.clone();
                let opening = opening.clone();
                let peer_approval = peer_approval.clone();
                let turn = turn.clone();
                move |owner| {
                    owner.native_rehearsal_step(
                        &auth,
                        &session,
                        &opening,
                        &peer_approval,
                        incoming,
                        &turn,
                    )
                }
            })
            .await?;
        let (_, first): (_, LaneContribution) = tokio::try_join!(
            send_rehearsal(&mut send, &output[0], active),
            read_rehearsal(&mut receive, active)
        )?;
        let (_, second): (_, LaneContribution) = tokio::try_join!(
            send_rehearsal(&mut send, &output[1], active),
            read_rehearsal(&mut receive, active)
        )?;
        incoming = Some([first, second]);
        let (_, remote): (_, Option<[Id; 2]>) = tokio::try_join!(
            send_direct(&mut send, &completed, active),
            read_direct(&mut receive)
        )?;
        if let (Some(local), Some(remote)) = (completed, remote) {
            ensure!(local == remote, "Подготовлены разные новые эпохи");
            ready = Some(local);
            break;
        }
    }
    let ready = ready.context("Обе новые эпохи ещё не согласованы")?;
    handle
        .call({
            let auth = auth.clone();
            let session = session.clone();
            let opening = opening.clone();
            let turn = turn.clone();
            move |owner| {
                owner.finish_native_rehearsal(
                    &auth,
                    &session,
                    &opening,
                    &peer_approval,
                    incoming.context("Не получен последний шаг")?,
                    ready,
                    &turn,
                )
            }
        })
        .await?;
    let archive = handle
        .call({
            let auth = auth.clone();
            let session = session.clone();
            let opening = opening.clone();
            let turn = turn.clone();
            move |owner| owner.native_archive_vote(&auth, &session, &opening, &turn)
        })
        .await?;
    let (_, peer_archive): (_, Signed<direct::ArchiveVote>) = tokio::try_join!(
        send_direct(&mut send, &archive, active),
        read_direct(&mut receive)
    )?;
    handle
        .call({
            let auth = auth.clone();
            let session = session.clone();
            let opening = opening.clone();
            let turn = turn.clone();
            move |owner| {
                owner.retain_native_archive_vote(
                    &auth,
                    &session,
                    &opening,
                    archive,
                    peer_archive,
                    &turn,
                )
            }
        })
        .await?;
    let own = handle.call({
        let auth = auth.clone();
        let session = session.clone();
        let opening = opening.clone();
        let turn = turn.clone();
        move |owner| owner.outgoing_native_final_choice(&auth, &session, &opening, &turn)
    }).await?;
    let (_, incoming): (_, Option<FinalChoice>) = tokio::try_join!(
        send_direct(&mut send, &own, active), read_direct(&mut receive)
    )?;
    let retained = handle.call({
        let auth = auth.clone();
        let session = session.clone();
        let opening = opening.clone();
        let turn = turn.clone();
        move |owner| owner.retain_native_final_choice(&auth, &session, &opening, incoming, &turn)
    }).await?;
    let (_, received): (_, Option<Signed<direct::FinalChoicesRetained>>) = tokio::try_join!(
        send_direct(&mut send, &retained, active), read_direct(&mut receive)
    )?;
    if let (Some(_), Some(proof)) = (retained, received) {
        handle.call({
            let auth = auth.clone();
            let turn = turn.clone();
            move |owner| owner.promote_native_final_choice(&auth, &session, &opening, proof, &turn)
        }).await?;
    }
    send.finish()?;
    ensure!(
        receive.read_to_end(0).await?.is_empty(),
        "Trailing native rehearsal data"
    );
    send.stopped().await?;
    Ok(())
}
