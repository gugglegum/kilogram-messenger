//! Cross-image test for the native Olm v1 state used by the Kilogram wrapper.
//! Each phase is built with its own locked vodozemac version.
use std::{
    env, fs,
    fs::OpenOptions,
    io::{BufWriter, Write},
    path::Path,
};

use kilogram_ratchet::ordered::{OrderedAccount, OrderedSession, Packet};
use serde::{Deserialize, Serialize};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

// These keys encrypt only test-generated native state, never a desktop profile.
const ACCOUNT_KEY: [u8; 32] = [31; 32];
const SESSION_KEY: [u8; 32] = [47; 32];
const OLD_HELD: &[u8] = b"old original retained before the reader advances";
const NEW_HELD: &[u8] = b"new original retained for the isolated old reader";

#[derive(Serialize, Deserialize)]
struct Snapshot {
    accounts: [Vec<u8>; 2],
    sessions: [Vec<u8>; 2],
    identities: [[u8; 32]; 2],
    session_id: String,
    session_keys: [[u8; 32]; 3],
    held_kind: u8,
    held_bytes: Vec<u8>,
}

fn transfer(sender: &mut OrderedSession, receiver: &mut OrderedSession, body: &[u8]) -> Result<()> {
    let packet = sender.encrypt(body)?;
    assert!(receiver.decrypt(&packet)? == body, "Olm v1 wire continuity");
    Ok(())
}

fn checkpoint(
    accounts: &[OrderedAccount; 2],
    sessions: &[OrderedSession; 2],
    packet: Packet,
) -> Snapshot {
    Snapshot {
        accounts: accounts
            .each_ref()
            .map(|account| account.snapshot(&ACCOUNT_KEY)),
        sessions: sessions
            .each_ref()
            .map(|session| session.snapshot(&SESSION_KEY)),
        identities: accounts.each_ref().map(OrderedAccount::curve_key),
        session_id: sessions[0].sid(),
        session_keys: sessions[0].keys(),
        held_kind: packet.kind,
        held_bytes: packet.bytes,
    }
}

fn save_new(path: &Path, snapshot: &Snapshot) -> Result<()> {
    let file = OpenOptions::new().write(true).create_new(true).open(path)?;
    let mut buffer = BufWriter::new(file);
    buffer.write_all(&postcard::to_allocvec(snapshot)?)?;
    buffer.flush()?;
    println!(
        "session={} held_bytes={}",
        snapshot.session_id,
        snapshot.held_bytes.len()
    );
    Ok(())
}

fn seed(directory: &Path) -> Result<()> {
    let (a, _) = OrderedAccount::fresh(false);
    let (mut b, one_time_key) = OrderedAccount::fresh(true);
    let mut left = a.outbound(b.curve_key(), one_time_key.ok_or("test OTK")?)?;
    let opening = left.encrypt(b"v1 prekey on the old build")?;
    let (mut right, opened) = b.inbound(a.curve_key(), &opening)?;
    assert!(
        opened == b"v1 prekey on the old build",
        "old Olm prekey body"
    );
    transfer(&mut right, &mut left, b"old reply")?;
    transfer(&mut left, &mut right, b"old forward")?;
    transfer(&mut right, &mut left, b"old next chain")?;
    let packet = left.encrypt(OLD_HELD)?;
    save_new(
        &directory.join("old.bin"),
        &checkpoint(&[a, b], &[left, right], packet),
    )
}

fn reopen(directory: &Path, current: bool) -> Result<()> {
    let input = if current { "old.bin" } else { "new.bin" };
    let expected_body = if current { OLD_HELD } else { NEW_HELD };
    let snapshot: Snapshot = postcard::from_bytes(&fs::read(directory.join(input))?)?;
    let accounts = [
        OrderedAccount::restore(&snapshot.accounts[0], &ACCOUNT_KEY)?,
        OrderedAccount::restore(&snapshot.accounts[1], &ACCOUNT_KEY)?,
    ];
    let mut left = OrderedSession::restore(&snapshot.sessions[0], &SESSION_KEY)?;
    let mut right = OrderedSession::restore(&snapshot.sessions[1], &SESSION_KEY)?;
    assert!(
        accounts.each_ref().map(OrderedAccount::curve_key) == snapshot.identities,
        "account identity changed"
    );
    for session in [&left, &right] {
        assert!(
            session.sid() == snapshot.session_id && session.keys() == snapshot.session_keys,
            "session identity changed"
        );
    }
    let held = Packet {
        kind: snapshot.held_kind,
        bytes: snapshot.held_bytes,
    };
    assert!(
        right.decrypt(&held)? == expected_body,
        "preexisting wire ciphertext changed"
    );
    assert!(right.decrypt(&held).is_err(), "native replay accepted");
    transfer(&mut right, &mut left, b"reply after pickle read")?;
    transfer(&mut left, &mut right, b"forward after pickle read")?;
    let packet = left.encrypt(NEW_HELD)?;
    let written = checkpoint(&accounts, &[left, right], packet);
    assert!(
        snapshot.session_id == written.session_id && snapshot.session_keys == written.session_keys,
        "round changed session"
    );
    let output = if current {
        "new.bin"
    } else {
        "old-reopened.bin"
    };
    save_new(&directory.join(output), &written)
}

fn main() -> Result<()> {
    let mut args = env::args();
    args.next();
    let command = args.next().ok_or("fixture phase")?;
    let root = fs::canonicalize(Path::new(".tmp/usable-peer-chat/olm-dependency-update-01"))?;
    let path = fs::canonicalize(args.next().ok_or("fixture directory")?)?;
    assert!(
        path.starts_with(&root) && path.ends_with("pickles") && args.next().is_none(),
        "dedicated disposable pickle fixture required"
    );
    match command.as_str() {
        "seed-old" => seed(&path),
        "advance-new" => reopen(&path, true),
        "reopen-old" => reopen(&path, false),
        _ => Err("unknown fixture phase".into()),
    }
}
