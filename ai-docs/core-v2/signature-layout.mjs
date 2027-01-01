// Model row lengths only. No user database, crypto, outbox, WAL or disk writes.
// Run with Node.js supporting node:sqlite and dbstat.
import { strict as assert } from 'node:assert';
import { readFileSync } from 'node:fs';
import { DatabaseSync } from 'node:sqlite';

const schema = readFileSync(new URL(
    '../../crates/kilogram-core-v2/src/sqlcipher/schema.sql', import.meta.url
), 'utf8');

function u64(n) {
    const blob = Buffer.alloc(8);
    blob.writeBigUInt64BE(BigInt(n));
    return blob;
}

function layout(signatureBytes) {
    const db = new DatabaseSync(':memory:');
    try {
        db.exec('PRAGMA page_size=4096; PRAGMA temp_store=MEMORY;');
        db.exec(schema);
        db.exec(`INSERT INTO dialogs(id,scope,peer,revision,prefix,read_through)
                 VALUES(1,zeroblob(32),zeroblob(32),0,zeroblob(1),zeroblob(8))`);
        const put = db.prepare(`INSERT INTO messages
            (dialog,outgoing,n,request,event,wire,payload,binding,pos,stamp)
            VALUES(1,1,?,?,zeroblob(32),zeroblob(32),zeroblob(?),zeroblob(16),?,1798689661)`);
        db.exec('BEGIN');
        for (let n = 1; n <= 38; n++) {
            // sqlcipher/write.rs uses postcard for (Option<Id>, text, signature).
            // Option tag, optional predecessor, then two length-prefixed fields.
            const previous = 1 + (n === 1 ? 0 : 32);
            // Zero models a new record format without a signature field.
            const signatureLength = signatureBytes === 0 ? 0 : (signatureBytes === 64 ? 1 : 2);
            const payload = previous + 1 + 17 + signatureLength + signatureBytes;
            put.run(u64(n), Buffer.concat([u64(n), u64(n)]), payload, u64(n));
        }
        db.exec('COMMIT');
        const row = db.prepare(`SELECT sqlite_version() AS version,
            count(*) AS pages, sum(pagetype='overflow') AS overflow,
            sum(pgsize) AS bytes, sum(ncell) AS records
            FROM dbstat WHERE name='messages'`).get();
        assert.equal(row.records, 38);
        assert.equal(row.bytes, row.pages * 4096);
        return { signatureBytes, ...row };
    } finally {
        db.close();
    }
}

const current = layout(64);
const hypothetical = layout(3309);
const sessionOnly = layout(0);
assert.equal(current.overflow, 0);
assert.equal(hypothetical.overflow, 38);
assert.equal(sessionOnly.overflow, 0);
console.table([current, hypothetical, sessionOnly]);
