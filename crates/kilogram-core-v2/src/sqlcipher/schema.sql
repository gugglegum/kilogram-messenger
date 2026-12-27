-- Version 3. Ordinals are unsigned 64-bit big-endian keys. No signed casts.
PRAGMA application_id = 1262965298;
PRAGMA user_version = 3;

CREATE TABLE profile (
    id INTEGER PRIMARY KEY CHECK(id=1),
    device BLOB NOT NULL,
    schema_digest BLOB NOT NULL CHECK(length(schema_digest)=32)
) STRICT;

-- Short list projection. Never read a ratchet or history to list conversations.
CREATE TABLE dialogs (
    id INTEGER PRIMARY KEY,
    scope BLOB NOT NULL UNIQUE CHECK(length(scope)=32),
    peer BLOB NOT NULL,
    revision INTEGER NOT NULL CHECK(revision>=0),
    prefix BLOB NOT NULL,
    read_through BLOB NOT NULL CHECK(length(read_through)=8)
) STRICT;

CREATE TABLE sessions (
    dialog INTEGER PRIMARY KEY REFERENCES dialogs(id),
    state BLOB NOT NULL,
    binding BLOB NOT NULL CHECK(length(binding)=16)
) STRICT;

-- A range proof is shared by the newly discharged subset only.
CREATE TABLE proofs (
    id INTEGER PRIMARY KEY,
    dialog INTEGER NOT NULL REFERENCES dialogs(id),
    proof BLOB NOT NULL
) STRICT;

-- The outgoing request index is also the command result ledger. Local deletion
-- clears only the payload, retaining the identities needed for replay and ACK.
CREATE TABLE messages (
    dialog INTEGER NOT NULL REFERENCES dialogs(id),
    outgoing INTEGER NOT NULL CHECK(outgoing IN (0,1)),
    n BLOB NOT NULL CHECK(length(n)=8),
    request BLOB NOT NULL CHECK(length(request)=16),
    event BLOB NOT NULL CHECK(length(event)=32),
    wire BLOB NOT NULL CHECK(length(wire)=32),
    pos BLOB NOT NULL CHECK(length(pos)=8),
    stamp INTEGER NOT NULL,
    payload BLOB,
    binding BLOB NOT NULL CHECK(length(binding)=16),
    proof INTEGER REFERENCES proofs(id) CHECK(proof IS NULL OR outgoing=1),
    PRIMARY KEY(dialog,outgoing,n)
) STRICT, WITHOUT ROWID;
CREATE UNIQUE INDEX local_order ON messages(dialog,pos);
CREATE UNIQUE INDEX command_results ON messages(dialog,request) WHERE outgoing=1;

CREATE TABLE outbox (
    dialog INTEGER NOT NULL,
    outgoing INTEGER NOT NULL DEFAULT 1 CHECK(outgoing=1),
    n BLOB NOT NULL,
    envelope BLOB NOT NULL,
    PRIMARY KEY(dialog,n),
    FOREIGN KEY(dialog,outgoing,n) REFERENCES messages(dialog,outgoing,n)
) STRICT, WITHOUT ROWID;

-- Only a locally confirmed transcript can be staged. Promotion into dialogs
-- and removal of the provisional Olm state share one transaction.
CREATE TABLE contacts (
    scope BLOB PRIMARY KEY CHECK(length(scope)=32),
    peer BLOB NOT NULL UNIQUE,
    endpoint BLOB NOT NULL UNIQUE CHECK(length(endpoint)=32),
    ip BLOB NOT NULL CHECK(length(ip)=4),
    port INTEGER NOT NULL CHECK(port BETWEEN 1 AND 65535),
    transcript BLOB NOT NULL CHECK(length(transcript)=32),
    pending BLOB,
    alias TEXT NOT NULL DEFAULT '',
    pinned INTEGER NOT NULL DEFAULT 0 CHECK(pinned IN (0,1)),
    anchor BLOB,
    draft TEXT NOT NULL DEFAULT ''
) STRICT, WITHOUT ROWID;
