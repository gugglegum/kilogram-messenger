use super::*;
use crate::ordered2::{RouteConfig2, bind_account_revisions};
use kilogram_protocol::recovery_direct_v1::Role;
use std::time::Duration;

async fn endpoint() -> Result<iroh::Endpoint> {
    let route = FreshRoute2::new(
        RouteConfig2 {
            policy: RoutePolicy::DirectOnly,
            bind: Some("127.0.0.1:0".parse()?),
            relay: None,
        },
        None,
    )?;
    let endpoint = bind_account_revisions(&route, false, false, false, false).await?;
    endpoint.set_alpns(vec![direct::ALPN.to_vec()]);
    Ok(endpoint)
}

async fn capture(subjects: [Subject; 2], action: Action, challenges: [Id; 2]) -> Result<Session> {
    let a = endpoint().await?;
    let b = endpoint().await?;
    let exchange = tokio::time::timeout(Duration::from_secs(8), async {
        let target = b.addr();
        let sender = async {
            let connection = a.connect(target, direct::ALPN).await?;
            let actual = session(
                &connection,
                *a.id().as_bytes(),
                subjects[0],
                action,
                challenges,
            )?;
            let (mut send, mut receive) = connection.open_bi().await?;
            send_direct(&mut send, &actual, || Ok(())).await?;
            send.finish()?;
            let response: Session = read_direct(&mut receive).await?;
            assert!(
                response
                    == (Session {
                        subject: subjects[1],
                        ..actual.clone()
                    })
            );
            // Receive stream end before allowing either endpoint to close.
            assert!(receive.read_to_end(0).await?.is_empty());
            Ok(actual)
        };
        let receiver = async {
            let connection = b
                .accept()
                .await
                .ok_or_else(|| anyhow::anyhow!("accept closed"))?
                .await?;
            let local = session(
                &connection,
                *b.id().as_bytes(),
                subjects[1],
                action,
                challenges,
            )?;
            let (mut send, mut receive) = connection.accept_bi().await?;
            let incoming: Session = read_direct(&mut receive).await?;
            assert!(
                incoming
                    == (Session {
                        subject: subjects[0],
                        ..local.clone()
                    })
            );
            assert!(receive.read_to_end(0).await?.is_empty());
            send_direct(&mut send, &local, || Ok(())).await?;
            send.finish()?;
            send.stopped().await?;
            Ok::<_, anyhow::Error>(())
        };
        tokio::try_join!(sender, receiver).map(|(value, ())| value)
    })
    .await;
    tokio::join!(a.close(), b.close());
    exchange?
}

#[tokio::test(flavor = "current_thread")]
async fn recovery_stream_readback_has_new_exporter_after_endpoint_reopen() -> Result<()> {
    let coordinator = Subject {
        request: [7; 16],
        intent: [18; 32],
        generation: 1,
        role: Role::Coordinator,
    };
    let subjects = [
        coordinator,
        Subject {
            role: Role::Partner,
            ..coordinator
        },
    ];
    let first = capture(subjects, Action::ReadOutcome, [[51; 32], [52; 32]]).await?;
    let second = capture(subjects, Action::ReadOutcome, [[51; 32], [52; 32]]).await?;
    assert!(first.subject == second.subject);
    assert_ne!(first.endpoints[0], second.endpoints[0]);
    assert_ne!(first.endpoints[1], second.endpoints[1]);
    assert_ne!(first.exporter, second.exporter);
    Ok(())
}
