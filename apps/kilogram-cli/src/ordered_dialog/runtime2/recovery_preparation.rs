//! The recovery listener has already bounded TLS handshakes and concurrency.
//! Preparation holds a separate exact Owner permit on the old dialogue.
use super::{recovery_readout::StreamTurn, runtime::Handle2, *};
use iroh::endpoint::{Connection, RecvStream, SendStream};
use kilogram_protocol::{groups_v1::Signed, recovery_direct_v1 as direct};
use kilogram_transport_iroh::recovery_stream::{read_direct, send_direct, session};
use serde::{Deserialize, Serialize};

#[derive(Deserialize, Serialize)]
struct ChallengeProof {
    challenges: [Id; 2],
    proof: Signed<direct::Session>,
}

pub(super) async fn serve_preparation(
    handle: &Handle2,
    connection: &Connection,
    mut send: SendStream,
    mut receive: RecvStream,
    hello: direct::PrepareHello,
    own_endpoint: Id,
    turn: &StreamTurn,
) -> Result<()> {
    ensure!(hello.challenge != [0; 32], "Подготовка не подтверждена");
    let remote = *connection.remote_id().as_bytes();
    let authorized = handle
        .call({
            let turn = turn.clone();
            move |owner| owner.admit_preparation(&hello, own_endpoint, remote, &turn)
        })
        .await?;
    let local = hello.carrier.subject(authorized.role())?;
    let mut challenges = [hello.challenge; 2];
    challenges[local.role.index()] = shared_admin::random()?;
    let claim = session(
        connection,
        own_endpoint,
        local,
        direct::Action::Prepare,
        challenges,
    )?;
    let proof = handle
        .call({
            let authorized = authorized.clone();
            let turn = turn.clone();
            let claim = claim.clone();
            move |owner| owner.sign_preparation_holder(&authorized, claim, &turn)
        })
        .await?;
    send_direct(&mut send, &ChallengeProof { challenges, proof }, || {
        turn.check()?;
        authorized.check()
    })
    .await?;
    let received: Signed<direct::Session> = read_direct(&mut receive).await?;
    let report: direct::PreparationReport = read_direct(&mut receive).await?;
    ensure!(
        receive.read_to_end(0).await?.is_empty(),
        "Лишние данные подготовки"
    );
    let release = authorized.clone();
    let outcome = handle
        .call({
            let turn = turn.clone();
            move |owner| {
                owner.merge_authenticated_preparation(authorized, claim, received, report, &turn)
            }
        })
        .await?;
    send_direct(&mut send, &outcome, || {
        turn.check()?;
        release.check()
    })
    .await?;
    send.finish()?;
    send.stopped().await?;
    Ok(())
}

pub(super) async fn prepare_on_connection(
    handle: &Handle2,
    connection: &Connection,
    selected: super::owner_recovery_preparation::PreparationAuthorization,
    own_endpoint: Id,
    turn: &StreamTurn,
) -> Result<()> {
    let (mut send, mut receive) = connection.open_bi().await?;
    let carrier = *selected.carrier();
    let role = selected.role();
    let hello = direct::PrepareHello {
        carrier,
        challenge: shared_admin::random()?,
    };
    send_direct(&mut send, &direct::ControlHello::Prepare(hello), || {
        turn.check()?;
        selected.check()
    })
    .await?;
    let reply: ChallengeProof = read_direct(&mut receive).await?;
    ensure!(
        reply.challenges[role.index()] == hello.challenge,
        "Сеанс подготовки изменился"
    );
    let local = session(
        connection,
        own_endpoint,
        carrier.subject(role)?,
        direct::Action::Prepare,
        reply.challenges,
    )?;
    let (proof, report) = handle
        .call({
            let selected = selected.clone();
            let local = local.clone();
            let turn = turn.clone();
            let reply = reply.proof.clone();
            move |owner| owner.preparation_after_peer_proof(&selected, local, reply, &turn)
        })
        .await?;
    send_direct(&mut send, &proof, || {
        turn.check()?;
        selected.check()
    })
    .await?;
    send_direct(&mut send, &report, || {
        turn.check()?;
        selected.check()
    })
    .await?;
    send.finish()?;
    let report: direct::PreparationReport = read_direct(&mut receive).await?;
    ensure!(
        receive.read_to_end(0).await?.is_empty(),
        "Лишние данные подготовки"
    );
    let turn = turn.clone();
    handle
        .call(move |owner| {
            owner
                .merge_authenticated_preparation(selected, local, reply.proof, report, &turn)
                .map(|_| ())
        })
        .await
}
