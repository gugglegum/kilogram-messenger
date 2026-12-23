//! Return only verified current ordinary locators after recovery convergence.
//! Fresh recovery session authorization remains separate from the locator.
use super::{
    recovery_readout::{StreamTurn, challenge, check_stop},
    runtime::{CloseOnFailure, Handle2},
    *,
};
use iroh::{
    Endpoint, EndpointAddr,
    endpoint::{Connection, ReadError, ReadExactError, ReadToEndError, RecvStream, SendStream},
};
use kilogram_protocol::{
    groups_v1::Signed,
    recovery_direct_v1::{
        ALPN, Action, BindLocator, ControlHello, ReadOutcomeChallenge, ReadOutcomeHello, Session,
        Subject,
    },
};
use kilogram_transport_iroh::recovery_stream::{read_direct, send_direct, session};
use std::time::Duration;

pub(super) async fn serve(
    handle: &Handle2,
    connection: &Connection,
    mut send: SendStream,
    mut receive: RecvStream,
    hello: ReadOutcomeHello,
    local_endpoint: Id,
    turn: &StreamTurn,
) -> Result<()> {
    let auth = handle
        .call({
            let turn = turn.clone();
            move |owner| {
                turn.check()?;
                owner.admit_recovery_readout(hello)
            }
        })
        .await?;
    let local = auth.subject;
    let mut challenges = [hello.challenge; 2];
    challenges[local.role.index()] = challenge()?;
    send_direct(
        &mut send,
        &ReadOutcomeChallenge {
            subject: local,
            challenges,
        },
        || {
            turn.check()?;
            check_stop(handle)
        },
    )
    .await?;
    let proof: Signed<Session> = read_direct(&mut receive).await?;
    let session = session(
        connection,
        local_endpoint,
        local,
        Action::BindOrdinaryRoute,
        challenges,
    )?;
    let peer = Session {
        subject: hello.subject,
        ..session.clone()
    };
    let response = handle
        .call({
            let turn = turn.clone();
            let proof = proof.clone();
            move |owner| owner.authorize_recovery_bind_routes(auth, session, proof, &turn)
        })
        .await?;
    let current = || {
        turn.check()?;
        check_stop(handle)?;
        response.check()
    };
    send_direct(&mut send, &response.signed, current).await?;
    let locators: [BindLocator; 2] = [
        read_direct(&mut receive).await?,
        read_direct(&mut receive).await?,
    ];
    ensure!(
        receive.read_to_end(0).await?.is_empty(),
        "Trailing route-binding data"
    );
    // Publishing the reply locators confirms the responder accepted both
    // ordinary peer routes on this exact authenticated recovery turn.
    handle
        .call({
            let turn = turn.clone();
            move |owner| owner.accept_recovery_bind(auth, peer, proof, locators, &turn)
        })
        .await?;
    #[cfg(test)]
    if handle
        .call(|owner| Ok(std::mem::take(&mut owner.recovery_drop_ordinary_route_reply)))
        .await?
    {
        println!("RECOVERY_BIND_REPLY_WITHHELD after_peer_locators=true");
        return Ok(());
    }
    for locator in &response.locators {
        send_direct(&mut send, locator, current).await?;
    }
    send.finish()?;
    send.stopped().await?;
    Ok(())
}

pub(super) async fn read_with_retry(
    handle: &Handle2,
    endpoint: &Endpoint,
    first: CloseOnFailure,
    slot: u8,
    pair: Id,
    local: Subject,
    recheck: impl AsyncFnOnce() -> Result<Option<EndpointAddr>>,
) -> Result<()> {
    let turn = StreamTurn::bounded();
    let local_endpoint = *endpoint.id().as_bytes();
    // Leave the periodic DHT schedule in place. Only a transport interruption
    // while awaiting an authenticated reply can use one fresh connection
    // within the original deadline, after reselecting the exact current route.
    tokio::time::timeout_at(turn.0.deadline(), async {
        if read(handle, &first.0, local_endpoint, slot, pair, local, &turn.0).await? {
            return Ok(());
        }
        drop(first);
        let address = recheck()
            .await?
            .context("Recovery route no longer needs a retry")?;
        turn.0.check()?;
        check_stop(handle)?;
        let connection = tokio::time::timeout(Duration::from_secs(8), endpoint.connect(address, ALPN)).await??;
        let retry = CloseOnFailure(connection, true);
        ensure!(
            read(handle, &retry.0, local_endpoint, slot, pair, local, &turn.0).await?,
            "Recovery route reply interrupted again"
        );
        #[cfg(test)]
        println!("RECOVERY_BIND_RETRY fresh_connection=true current_route=true accepted=true");
        Ok(())
    })
    .await
    .context("Recovery route binding deadline")?
}

/// False means an interrupted reply after verification of the signed peer
/// session and transmission of our own two current locators.
async fn read(
    handle: &Handle2,
    connection: &Connection,
    local_endpoint: Id,
    slot: u8,
    pair: Id,
    local: Subject,
    turn: &StreamTurn,
) -> Result<bool> {
    let current = || {
        turn.check()?;
        check_stop(handle)
    };
    current()?;
    let (mut send, mut receive) = connection.open_bi().await?;
    let hello = ReadOutcomeHello {
        subject: local,
        slot: pair,
        challenge: challenge()?,
    };
    send_direct(&mut send, &ControlHello::BindOrdinaryRoute(hello), current).await?;
    let challenge: ReadOutcomeChallenge = read_direct(&mut receive).await?;
    ensure!(
        challenge.challenges[local.role.index()] == hello.challenge,
        "Recovery challenge changed"
    );
    let expected = session(
        connection,
        local_endpoint,
        local,
        Action::BindOrdinaryRoute,
        challenge.challenges,
    )?;
    let (authorization, signed) = handle
        .call({
            let turn = turn.clone();
            let local = expected.clone();
            move |owner| owner.sign_recovery_bind(slot, pair, local, challenge.subject, &turn)
        })
        .await?;
    send_direct(&mut send, &signed, current).await?;
    let proof: Signed<Session> = read_direct(&mut receive).await?;
    let response = handle
        .call({
            let turn = turn.clone();
            let local = expected.clone();
            let proof = proof.clone();
            move |owner| owner.authorize_recovery_bind_routes(authorization, local, proof, &turn)
        })
        .await?;
    for locator in &response.locators {
        send_direct(&mut send, locator, || {
            current()?;
            response.check()
        }).await?;
    }
    send.finish()?;
    let Some(locators) = receive_reply(&mut receive).await? else {
        return Ok(false);
    };
    let peer = Session {
        subject: challenge.subject,
        ..expected
    };
    let check = turn.clone();
    handle
        .call(move |owner| {
            owner.accept_recovery_bind(authorization, peer, proof, locators, &check)
        })
        .await?;
    Ok(true)
}

async fn receive_reply(receive: &mut RecvStream) -> Result<Option<[BindLocator; 2]>> {
    let reply: Result<[BindLocator; 2]> = async {
        let locators = [read_direct(receive).await?, read_direct(receive).await?];
        ensure!(receive.read_to_end(0).await?.is_empty(), "Trailing route-binding data");
        Ok(locators)
    }.await;
    match reply {
        Ok(locators) => Ok(Some(locators)),
        Err(error) if matches!(error.downcast_ref::<ReadExactError>(),
            Some(ReadExactError::FinishedEarly(_) | ReadExactError::ReadError(ReadError::ConnectionLost(_) | ReadError::Reset(_))))
            || matches!(error.downcast_ref::<ReadToEndError>(),
                Some(ReadToEndError::Read(ReadError::ConnectionLost(_) | ReadError::Reset(_)))) => Ok(None),
        Err(error) => Err(error),
    }
}
