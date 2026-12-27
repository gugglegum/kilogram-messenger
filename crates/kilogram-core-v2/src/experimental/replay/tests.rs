//! Small, deterministic tests at the authenticated replay boundary.
//! The bytes stand for records already checked by the live protocol.
//! No file, device identity, session setup, real network or clock.

use super::*;
use anyhow::bail;

fn outgoing(id: u8) -> Outgoing {
    Outgoing {
        request: [id; 16],
        text: id.to_string(),
        signature: vec![id; 64],
        kind: 1,
        copied: 0,
        bytes: vec![id; 3],
    }
}

fn proof(number: u64) -> SavedProof {
    SavedProof::Hot {
        number,
        signature: vec![7; 64],
    }
}

#[test]
fn outgoing_replay_rejects_duplicate_and_unavailable_prefix() -> Result<()> {
    let mut h = History::default();
    h.insert_sent(outgoing(1))?;
    let first = h.prefix();
    let mut next = outgoing(2);
    next.copied = 4;
    assert!(h.insert_sent(next.clone()).is_err());
    assert!(h.insert_sent(outgoing(1)).is_err());
    assert!(h.prefix() == first);
    assert_eq!(h.requests.len(), 1);
    next.copied = 2;
    h.insert_sent(next)?;
    let sent = h.hot_sent(2)?;
    assert_eq!(sent.record.original.row.previous, first.sent.event);
    let Delivery::Waiting(wire) = &sent.delivery else {
        bail!("missing replay envelope");
    };
    assert_eq!(wire.bytes, [1, 1, 2, 2, 2]);
    assert_eq!(h.requests.get(&[2; 16]), Some(&1));
    Ok(())
}

#[test]
fn incoming_replay_requires_contiguous_originals() -> Result<()> {
    let mut h = History::default();
    let mut saved = StoredIncoming {
        request: [1; 16],
        text: "local".into(),
        signature: vec![1; 64],
        wire: [3; 32],
    };
    assert!(saved.clone().expand(0, None).is_err());
    h.insert_received(saved.clone().expand(1, None)?)?;
    let first = h.prefix();
    saved.request = [2; 16];
    for (n, previous) in [(1, None), (3, first.received.event), (2, Some([4; 32]))] {
        assert!(
            h.insert_received(saved.clone().expand(n, previous)?)
                .is_err()
        );
        assert!(h.prefix() == first);
    }
    h.insert_received(saved.clone().expand(2, first.received.event)?)?;
    assert_eq!(h.prefix().received.number, 2);
    saved.signature.pop();
    assert!(saved.expand(3, h.prefix().received.event).is_err());
    Ok(())
}

#[test]
fn replay_proof_discharges_only_one_matching_debt() -> Result<()> {
    let mut h = History::default();
    h.insert_sent(outgoing(1))?;
    h.insert_sent(outgoing(2))?;
    let before = h.prefix();
    let second = &h.hot_sent(2)?.record;
    let wrong = Receipt {
        number: 1,
        event: second.event,
        envelope: second.wire,
        signature: vec![7; 64],
        range: None,
    };
    assert!(SavedProof::Full(wrong).apply(&mut h).is_err());
    assert!(proof(3).apply(&mut h).is_err());
    assert!(h.prefix() == before);
    proof(2).apply(&mut h)?;
    assert!(proof(2).apply(&mut h).is_err());
    assert_eq!(h.outstanding, BTreeSet::from([1]));
    assert_eq!(h.highest_proven, 2);
    proof(1).apply(&mut h)?;
    assert_eq!(h.prefix().outstanding, 0);
    assert_eq!(h.highest_proven, 2);
    Ok(())
}

#[test]
fn rebase_keeps_late_proof_and_reindexes_suffix() -> Result<()> {
    let mut h = History::default();
    h.insert_sent(outgoing(1))?;
    let frozen = h.prefix();
    h.insert_sent(outgoing(2))?;
    proof(1).apply(&mut h)?;
    let Delivery::Done(ack) = h.hot_sent(1)?.delivery.clone() else {
        bail!("missing accepted proof");
    };
    let tip = h.prefix();
    h.rebase(frozen, HashMap::from([(1, ack.clone())]))?;
    assert!(h.prefix() == tip);
    assert_eq!(h.late.get(&1), Some(&ack));
    assert!(h.finish(ack).is_err());
    assert_eq!(h.requests, HashMap::from([([2; 16], 0)]));
    assert_eq!(h.outstanding, BTreeSet::from([2]));
    assert_eq!(
        h.hot_sent(2)?.record.original.row.previous,
        frozen.sent.event
    );
    Ok(())
}
