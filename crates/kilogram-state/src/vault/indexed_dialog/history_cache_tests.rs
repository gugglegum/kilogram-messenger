use super::tests::{TestResult, fixture, id};
use super::*;

#[test]
fn encoded_plan_counts_both_sides_and_rejects_one_excess_byte() -> TestResult {
    // Check framing against the canonical calculation after every intermediate
    // change. An empty value has a length field, unlike a deleted row.
    for original in [None, Some(&b""[..]), Some(&b"old"[..])] {
        let mut size = OverlaySize::default();
        let mut previous = None;
        let mut reads = 0;
        for value in [Some(&b"abc"[..]), None, None, Some(&b""[..]), Some(&b"longer"[..])] {
            size.replace(previous.as_ref(), value, || {
                reads += 1;
                Ok(original.map(<[u8]>::len))
            })?;
            previous = Some(value.map(<[u8]>::to_vec));
            let mut reference = 0;
            plan_entry(&mut reference, 1, &[1; 32], original, value)?;
            let mut exact = MAX_PLAN - reference;
            size.add_to(&mut exact)?;
            assert_eq!(exact, MAX_PLAN);
            let mut excess = MAX_PLAN - reference + 1;
            assert!(size.add_to(&mut excess).is_err());
            assert_eq!(reads, 1);
        }
    }
    let mut size = 0;
    plan_entry(&mut size, 1, &[1; 32], None, Some(&[1; 3]))?;
    assert_eq!(size, 1 + 2 + 32 + 2 + 8 + 3);
    let entry = 1 + 2 + 32 + 2 + 8 + 3 + 8 + 2;
    size = MAX_PLAN - entry;
    plan_entry(&mut size, 2, &[1; 32], Some(&[1; 3]), Some(&[2; 2]))?;
    assert_eq!(size, MAX_PLAN);
    size = MAX_PLAN - entry + 1;
    assert!(matches!(
        plan_entry(&mut size, 2, &[1; 32], Some(&[1; 3]), Some(&[2; 2])),
        Err(Error::Bound("encoded old/new plan"))
    ));
    Ok(())
}

#[test]
fn history_verified_cache_mutable_updates_negative_entries_and_stale_versions() -> TestResult {
    let (_dir, store) = fixture()?;
    let tx = store.vault.database.begin_read()?;
    let nodes = tx.open_table(NODES)?;
    let values = tx.open_table(VALUES)?;
    let mut w = Work::new(&nodes, &values, &store.crypto, store.root.clone());
    for key in [
        Key::hash(0, Namespace::Native, [0; 32])?,
        Key::hash(0, Namespace::Current, id(1))?,
        Key::request(0, [1; 16])?,
    ] {
        assert!(w.get(key)?.is_none());
        let absent = std::mem::take(&mut w.verified_values);
        w.put(key, b"one", 0, false)?;
        w.verified_values = absent;
        assert_eq!(w.get(key)?, Some(b"one".to_vec()));
        let stale = std::mem::take(&mut w.verified_values);
        w.put(key, b"two", 0, false)?;
        w.verified_values = stale;
        assert_eq!(w.get(key)?, Some(b"two".to_vec()));
        w.put(key, b"two", 17, true)?;
        assert_eq!(
            w.verified_values
                .stamp(key.slot()? as u16, key.bytes)
                .and_then(|(_, v)| v)
                .map(|v| v.reserved),
            Some(17)
        );
        w.remove(key)?;
        assert!(w.get(key)?.is_none());
        w.put(key, b"new", 0, false)?;
        assert_eq!(w.get(key)?, Some(b"new".to_vec()));
    }
    let one = Key::hash(0, Namespace::Current, id(2))?;
    let two = Key::hash(0, Namespace::Current, id(3))?;
    w.put(one, b"unchanged", 0, false)?;
    w.put(two, b"other root version", 0, false)?;
    assert_eq!(w.get(one)?, Some(b"unchanged".to_vec()));
    Ok(())
}

#[test]
fn history_verified_cache_global_aliases_scope_and_entry_byte_eviction() -> TestResult {
    let (_dir, store) = fixture()?;
    let tx = store.vault.database.begin_read()?;
    let nodes = tx.open_table(NODES)?;
    let values = tx.open_table(VALUES)?;
    let mut w = Work::new(&nodes, &values, &store.crypto, store.root.clone());
    let a = Key::ordinal(0, Namespace::Author0, 17)?;
    let b = Key::ordinal(1, Namespace::Author0, 17)?;
    assert!(w.get(b)?.is_none());
    let mut owner0 = vec![5; 32];
    owner0.extend(id(9));
    w.put(a, &owner0, 0, false)?;
    assert_eq!(w.get(b)?, Some(owner0.clone()));
    let mut owner1 = vec![6; 32];
    owner1.extend(id(10));
    assert!(matches!(w.put(b, &owner1, 0, false), Err(Error::Conflict)));
    w.remove(a)?;
    assert!(w.get(b)?.is_none());
    w.put(b, &owner1, 0, false)?;
    assert_eq!(w.get(a)?, Some(owner1));
    for c in 0..2 {
        w.put(Key::hash(c, Namespace::Current, id(18))?, &[c], 0, false)?;
    }
    assert_eq!(
        w.get(Key::hash(0, Namespace::Current, id(18))?)?,
        Some(vec![0])
    );
    assert_eq!(
        w.get(Key::hash(1, Namespace::Current, id(18))?)?,
        Some(vec![1])
    );
    for n in 100..500 {
        w.get(Key::hash(0, Namespace::Control, id(n))?)?;
        let (entries, bytes) = w.verified_values.sizes();
        assert!(entries <= verified_values::ENTRY_CAP && bytes <= verified_values::BYTE_CAP);
    }
    for n in 0..4 {
        let key = Key::hash(0, Namespace::Current, id(1000 + n))?;
        w.put(key, &vec![n as u8; MAX_VALUE], 0, false)?;
        let (entries, bytes) = w.verified_values.sizes();
        assert!(entries <= 128 && bytes <= 1024 * 1024);
    }
    assert_eq!(
        w.get(Key::hash(0, Namespace::Current, id(1000))?)?,
        Some(vec![0; MAX_VALUE])
    );
    w.root.incarnation[0] ^= 1;
    assert!(matches!(w.get(a), Err(Error::Integrity(_))));
    w.root.incarnation[0] ^= 1;
    w.root.contexts[0][0] ^= 1;
    assert!(matches!(w.get(a), Err(Error::Integrity(_))));
    Ok(())
}

#[test]
fn history_verified_cache_never_crosses_transactions_or_hides_new_access_corruption() -> TestResult
{
    let (_dir, mut store) = fixture()?;
    let key = Key::hash(0, Namespace::Current, id(700))?;
    store.commit(
        store.generation(),
        id(701),
        vec![Mutation::put(key, b"verified".to_vec())],
        vec![],
    )?;
    assert_eq!(store.get(key)?, Some(b"verified".to_vec()));
    let address = store
        .crypto
        .address(key.slot()? as u16, b"value", &key.bytes)?;
    let tx = store.vault.database.begin_write()?;
    {
        let mut table = tx.open_table(VALUES)?;
        let mut raw = table
            .get(address.as_slice())?
            .ok_or("cipher")?
            .value()
            .to_vec();
        let last = raw.len() - 1;
        raw[last] ^= 1;
        table.insert(address.as_slice(), raw.as_slice())?;
    }
    tx.commit()?;
    assert!(matches!(store.get(key), Err(Error::Integrity(_))));
    Ok(())
}

#[test]
fn history_deferred_nodes_publish_aead_and_bounded_reuse_checks_proof_versions() -> TestResult {
    let (_dir, mut store) = fixture()?;
    let mutations = (0u64..512)
        .map(|n| {
            Ok(Mutation::put(
                Key::hash(0, Namespace::Event, id(n))?,
                n.to_be_bytes().to_vec(),
            ))
        })
        .collect::<Result<Vec<_>>>()?;
    let (out, stats) =
        profile::capture(|| store.commit(store.generation(), id(900), mutations, vec![]));
    let report = out?;
    assert!(stats.phases[profile::Phase::NodeSeal as usize].calls <= report.changed_nodes);
    let tx = store.vault.database.begin_read()?;
    let nodes = tx.open_table(NODES)?;
    let values = tx.open_table(VALUES)?;
    let mut w = Work::new(&nodes, &values, &store.crypto, store.root.clone());
    // A pending digest is scoped to the original hash domain. Even matching
    // node bytes must be rechecked after rebinding.
    let mut trial = Work::new(&nodes, &values, &store.crypto, store.root.clone());
    trial.put(Key::hash(0, Namespace::Event, id(710))?, b"trial", 0, false)?;
    let mut foreign = store.crypto.clone();
    foreign.incarnation[0] ^= 1;
    trial.tree.rebind(foreign);
    assert!(matches!(trial.tree.seal_changes(), Err(Error::Integrity(_))));
    w.tree.enable_read_reuse();
    for n in 0u64..512 {
        w.tree.clear_read_proofs();
        assert_eq!(
            w.get(Key::hash(0, Namespace::Event, id(n))?)?,
            Some(n.to_be_bytes().to_vec())
        );
        let (entries, bytes) = w.tree.read_reuse_sizes();
        assert!(entries <= 512 && bytes <= 1024 * 1024);
    }
    let key = Key::hash(0, Namespace::Event, id(0))?;
    let scope = key.slot()? as u16;
    let root = w.root.roots[usize::from(scope)];
    w.tree.clear_read_proofs();
    w.tree.load(scope, ([0; 32], 0), root)?;
    w.tree.clear_read_proofs();
    let mut wrong = root;
    wrong.digest[0] ^= 1;
    assert!(matches!(
        w.tree.load(scope, ([0; 32], 0), wrong),
        Err(Error::Integrity(_))
    ));
    let mutable = Key::hash(0, Namespace::Current, id(901))?;
    w.put(mutable, b"first", 0, false)?;
    w.put(mutable, b"last", 0, false)?;
    w.tree.clear_read_proofs();
    w.verified_values = Default::default();
    assert_eq!(w.get(mutable)?, Some(b"last".to_vec()));
    let final_nodes = w.tree.changed.values().filter(|v| v.is_some()).count() as u64;
    let (out, stats) = profile::capture(|| w.tree.seal_changes());
    out?;
    assert_eq!(
        stats.phases[profile::Phase::NodeSeal as usize].calls,
        final_nodes
    );
    assert!(
        w.tree
            .changed
            .values()
            .flatten()
            .all(|raw| raw[0] == 5 && raw.len() <= super::super::NODE_CAP)
    );
    Ok(())
}

#[test]
fn history_read_node_reuse_never_crosses_transaction_corruption_boundary() -> TestResult {
    let (_dir, mut store) = fixture()?;
    let key = Key::hash(0, Namespace::Event, id(950))?;
    store.commit(
        store.generation(),
        id(951),
        vec![Mutation::put(key, b"verified".to_vec())],
        vec![],
    )?;
    {
        let tx = store.vault.database.begin_read()?;
        let nodes = tx.open_table(NODES)?;
        let values = tx.open_table(VALUES)?;
        let mut w = Work::new(&nodes, &values, &store.crypto, store.root.clone());
        w.tree.enable_read_reuse();
        let (out, stats) = profile::capture(|| w.get(key));
        assert_eq!(out?, Some(b"verified".to_vec()));
        assert_eq!(stats.phases[profile::Phase::NodeOpen as usize].calls, 0);
        assert_eq!(stats.phases[profile::Phase::ValueOpen as usize].calls, 1);
    }
    let address = store.crypto.address(key.slot()? as u16, b"node", &[0; 34])?;
    let tx = store.vault.database.begin_write()?;
    {
        let mut table = tx.open_table(NODES)?;
        let mut raw = table
            .get(address.as_slice())?
            .ok_or("node")?
            .value()
            .to_vec();
        let last = raw.len() - 1;
        raw[last] ^= 1;
        table.insert(address.as_slice(), raw.as_slice())?;
    }
    tx.commit()?;
    let tx = store.vault.database.begin_read()?;
    let nodes = tx.open_table(NODES)?;
    let values = tx.open_table(VALUES)?;
    let mut w = Work::new(&nodes, &values, &store.crypto, store.root.clone());
    w.tree.enable_read_reuse();
    assert!(matches!(w.get(key), Err(Error::Integrity(_))));
    Ok(())
}

#[test]
fn envelope_memo_requires_fresh_bytes_scope_and_prefix() -> TestResult {
    use super::checked_envelopes::Metadata;
    let (_dir, store) = fixture()?;
    let mut crypto = store.crypto.clone();
    for n in 1..=540 {
        let key = id(n);
        let mut old = blake3::Hasher::new_keyed(&crypto.lookup);
        old.update(&crypto.aad(0, b"value", [0; 32])?);
        old.update(&key);
        let expected = *old.finalize().as_bytes();
        assert_eq!(crypto.address(0, b"value", &key)?, expected);
        assert_eq!(crypto.address(0, b"value", &key)?, expected);
    }
    assert!(crypto.addresses.lock().unwrap().len() <= 512);
    let at = crypto.address(0, b"value", &id(540))?;
    assert_ne!(crypto.address(1, b"value", &id(540))?, at);
    assert_ne!(crypto.address(0, b"node", &id(540))?, at);
    crypto.incarnation[0] ^= 1;
    assert_ne!(crypto.address(0, b"value", &id(540))?, at);
    let cache = Metadata::default();
    let address = id(955);
    let checked = (Zeroizing::new(b"metadata".to_vec()), id(956));
    cache.remember(&address, b"scope1", b"raw", || checked.clone());
    assert_eq!(cache.lookup(&address, b"scope1", b"raw"), Some(checked));
    assert!(cache.lookup(&address, b"scope2", b"raw").is_none());
    assert!(cache.lookup(&address, b"scope1", b"raX").is_none());
    let selection = vec![1; 4216];
    cache.remember(&address, b"scope1", &selection, || (Zeroizing::new(vec![2; 4175]), id(957)));
    assert_eq!(cache.lookup(&address, b"scope1", &selection).unwrap().1, id(957));
    cache.remember(&address, b"scope1", &[1; 4609], || panic!("oversized envelope"));
    // Fill one set with identical envelopes at distinct addresses. A hit
    // refreshes only that address and eviction cannot turn a miss into a hit.
    let hot = Metadata::default();
    let colliding = |n: u8| {
        let mut a = [0; 32];
        a[31] = n;
        a
    };
    for n in 0..112 {
        hot.remember(&colliding(n), b"a", b"x", || (Zeroizing::new(vec![n]), id(957)));
    }
    assert!(hot.lookup(&colliding(0), b"a", b"x").is_some());
    hot.remember(&colliding(112), b"a", b"x", || (Zeroizing::new(vec![112]), id(957)));
    assert!(hot.lookup(&colliding(1), b"a", b"x").is_none());
    assert!(hot.lookup(&colliding(0), b"a", b"x").is_some());

    let collisions = super::checked_envelopes::Checked::<u8, 8, 4>::default();
    for n in 0..8 {
        collisions.remember(&[n; 32], b"a", b"raw", || n);
    }
    assert_eq!(collisions.lookup(&[0; 32], b"a", b"raw"), Some(0));
    assert_eq!(collisions.lookup(&[9; 32], b"a", b"raw"), None);
    collisions.remember(&[8; 32], b"a", b"raw", || 8);
    assert_eq!(collisions.lookup(&[1; 32], b"a", b"raw"), None);
    assert_eq!(collisions.lookup(&[0; 32], b"a", b"raw"), Some(0));
    collisions.remember(&[0; 32], b"a", b"next", || 9);
    assert_eq!(collisions.lookup(&[0; 32], b"a", b"raw"), None);
    assert_eq!(collisions.lookup(&[0; 32], b"a", b"next"), Some(9));
    for bits in 0..=256u16 {
        let key = [0xa5; 32];
        let mut expected = key;
        for at in bits..256 {
            expected[usize::from(at / 8)] &= !(0x80 >> (at % 8));
        }
        assert_eq!(tree::prefix(key, bits), expected);
    }
    Ok(())
}

#[test]
fn structural_read_rechecks_envelope_and_never_substitutes_for_a_body() -> TestResult {
    use checked_envelopes::Shape;
    let (_dir, mut store) = fixture()?;
    let projection = Key::hash(0, Namespace::Projection, id(970))?;
    let native = Key::hash(0, Namespace::Native, [0; 32])?;
    let binding = Binding {
        format: 2, view: id(971), kind: 3, role: 0, ordinal: 1, sequence: 1,
        request: [1; 16], previous: Some(id(972)), core_offset: 0, core_len: 1,
        core_hash: id(973), source_hash: id(974), parents: Vec::new(),
    };
    let value = ProjectionValue {
        text: "read the actual body".into(), binding: binding.encode()?, attachment: None,
    }.encode()?;
    store.commit(store.generation(), id(975), vec![
        Mutation::put(projection, value.clone()),
        Mutation::put(native, vec![7; 3072]),
    ], vec![CreditAction::Queue {
        context: 0, sequence: 1, id: id(977), body: b"original".to_vec(),
    }])?;
    // A changed in-memory root must miss even with identical disk bytes.
    let stamp = store.root.request_digest;
    store.root.request_digest[0] ^= 1;
    let generation = store.generation();
    assert!(matches!(store.commit(generation, id(978),
        vec![Mutation::put(native, vec![8; 128])], vec![]), Err(Error::StaleGeneration)));
    assert_eq!(store.generation(), generation);
    store.root.request_digest = stamp;
    let queue = Key::ordinal(0, Namespace::Queue, 1)?;
    let ticket = credits::queued_bytes(id(977), b"original".to_vec());
    let wrong = credits::queued_bytes(id(977), b"modified".to_vec());
    {
        // No priming read. Only structure may survive the write transaction.
        let tx = store.vault.database.begin_read()?;
        let nodes = tx.open_table(NODES)?;
        let values = tx.open_table(VALUES)?;
        for key in [projection, native] {
            let scope = key.slot()? as u16;
            let address = store.crypto.address(scope, b"value", &key.bytes)?;
            let aad = store.crypto.aad(scope, b"value", address)?;
            let raw = values.get(address.as_slice())?.ok_or("cipher")?;
            assert!(store.crypto.checked_metadata.lookup(&address, &aad, raw.value()).is_none());
        }
        let mut w = Work::new(&nodes, &values, &store.crypto, store.root.clone());
        assert!(matches!(
            w.history_structure(projection)?,
            Some(VerifiedRead::Structure(Shape::Text(b))) if b.view == binding.view
        ));
        assert!(matches!(
            w.history_structure(native)?,
            Some(VerifiedRead::Structure(Shape::Native(3072, hash)))
                if hash == *blake3::hash(&[7; 3072]).as_bytes()
        ));
        w.tree.pack_nodes = true;
        assert_eq!(w.prior_value_matches(native, &[8; 3072])?, Some(false));
        assert_eq!(w.prior_value_matches(native, &[7; 3000])?, Some(false));
        assert!(matches!(w.history_structure(native)?,
            Some(VerifiedRead::Structure(Shape::Native(3072, _)))));
        assert_eq!(w.prior_value_matches(native, &[7; 3072])?, Some(true));
        w.tree.pack_nodes = false;
        assert!(w.projection_for(0, id(970), &id(976), true).is_err());
        assert_eq!(w.get(projection)?, Some(value));
        assert_eq!(w.get(native)?, Some(vec![7; 3072]));
        assert_eq!(w.get(queue)?, Some(ticket.clone()));
        for offered in [&wrong, &ticket] {
            let mut reader = Work::new(&nodes, &values, &store.crypto, store.root.clone());
            assert_eq!(reader.get_verified(queue, ReadReuse::QueueCandidate(offered))?,
                Some(ticket.clone()));
        }
        w.put(native, &[8; 128], 0, false)?;
        assert!(matches!(
            w.history_structure(native)?,
            Some(VerifiedRead::Bytes(data)) if data == vec![8; 128]
        ));
    }
    let tx = store.vault.database.begin_write()?;
    {
        let mut table = tx.open_table(VALUES)?;
        for key in [native, projection, queue] {
            let address = store.crypto.address(key.slot()? as u16, b"value", &key.bytes)?;
            let mut raw = table.get(address.as_slice())?.ok_or("cipher")?.value().to_vec();
            raw[30] ^= 1;
            table.insert(address.as_slice(), raw.as_slice())?;
        }
    }
    tx.commit()?;
    let tx = store.vault.database.begin_read()?;
    let nodes = tx.open_table(NODES)?;
    let values = tx.open_table(VALUES)?;
    let mut w = Work::new(&nodes, &values, &store.crypto, store.root.clone());
    assert!(matches!(w.get_verified(queue, ReadReuse::QueueCandidate(&ticket)),
        Err(Error::Integrity(_))));
    w.tree.pack_nodes = true;
    assert!(matches!(w.prior_value_matches(native, &[8; 3072]), Err(Error::Integrity(_))));
    for key in [native, projection] {
        assert!(matches!(w.history_structure(key), Err(Error::Integrity(_))));
        assert!(matches!(w.get(key), Err(Error::Integrity(_))));
    }
    Ok(())
}

#[test]
fn value_binding_matches_independent_coordinates_and_digest() -> TestResult {
    let (_dir, store) = fixture()?;
    let crypto = &store.crypto;
    for scope in [0, 1, 24] {
        for key in [id(1), id(2)] {
            let (address, aad) = crypto.value_binding(scope, &key)?;
            let mut input = crypto.aad(scope, b"value", [0; 32])?;
            input.extend_from_slice(&key);
            assert_eq!(address, *blake3::keyed_hash(&crypto.lookup, &input).as_bytes());
            assert_eq!(aad, crypto.aad(scope, b"value", address)?);
            assert_eq!(crypto.value_binding(scope, &key)?, (address, aad.clone()));
            for len in [0, 1, 63, 64, 1024, 4097] {
                let bytes = vec![71; len];
                assert_eq!(crypto.value_hash(&aad, &bytes), crypto.hash(scope, b"value", &bytes)?);
            }
        }
    }
    Ok(())
}

#[test]
fn original_rows_only_prune_proven_absence_in_one_snapshot() -> TestResult {
    let mut rows = OriginalRows::default();
    let fail = || -> Result<Option<usize>> { Err(Error::Integrity("unavailable")) };
    rows.remember(id(1), Some(0));
    rows.remember(id(2), Some(671));
    assert!(!rows.absent(&id(1)));
    assert_eq!(rows.length(id(1), true, fail)?, Some(0));
    assert_eq!(rows.length(id(2), true, fail)?, Some(671));
    assert!(rows.length(id(2), false, fail).is_err());
    assert!(rows.length(id(3), true, fail).is_err());
    assert!(!rows.absent(&id(3)));
    assert_eq!(rows.length(id(3), true, || Ok(None))?, None);
    assert!(rows.absent(&id(3)));
    for i in 4..=301 {
        rows.remember(id(i), None);
    }
    assert_eq!(rows.lengths.len(), 256);
    assert!(!rows.absent(&id(301)));
    assert_eq!(rows.length(id(301), true, || Ok(Some(9)))?, Some(9));
    assert!(!OriginalRows::default().absent(&id(3)));
    Ok(())
}

#[test]
fn scoped_index_page_split_reopen_shrink_and_corruption() -> TestResult {
    let (_dir, store) = fixture()?;
    let db = &store.vault.database;
    let scope = 0;
    let address = store.crypto.address(scope, b"node", &[0; 34])?;
    let mut root = Summary::default();
    let mut prior = Vec::new();
    for count in (1u64..=23).chain((0..23).rev()) {
        let tx = db.begin_read()?;
        let table = tx.open_table(NODES)?;
        let mut tree = tree::Tree::new(&table, &store.crypto);
        // Existing separate nodes → packed → overflow → promoted root
        // → empty. Subsequent writes must also work outside SendText.
        let ordinary_insert = count == 4 && root.count == 3;
        tree.pack_nodes = count >= 3 && !ordinary_insert;
        root = if count > root.count {
            tree.put(scope, root, tree::leaf(id(count), id(count + 50), 23, 0, 0))?
        } else {
            tree.remove(scope, root, id(count + 1))?
        };
        tree.seal_changes()?;
        if ordinary_insert {
            assert!(tree.changed.values().all(Option::is_some));
        }
        let mut reported = 0;
        tree.plan_bytes.add_to(&mut reported)?;
        let mut measured = 0;
        let writer = db.begin_write()?;
        {
            let mut out = writer.open_table(NODES)?;
            for (key, value) in tree.changed {
                let old = table.get(key.as_slice())?;
                plan_entry(&mut measured, 0, &key, old.as_ref().map(|v| v.value()), value.as_deref())?;
                if let Some(raw) = value {
                    out.insert(key.as_slice(), raw.as_slice())?;
                } else if tree.original_nodes.absent(&key) {
                    assert!(old.is_none());
                } else {
                    out.remove(key.as_slice())?;
                }
            }
        }
        assert_eq!(measured, reported);
        writer.commit()?;
        let fresh = db.begin_read()?;
        let nodes = fresh.open_table(NODES)?;
        let mut loaded = tree::Tree::new(&nodes, &store.crypto);
        for n in 1..=count {
            assert!(loaded.find(scope, root, id(n))?.is_some());
        }
        assert!(loaded.find(scope, root, id(count + 1))?.is_none());
        let row = nodes.get(address.as_slice())?;
        if count == 0 {
            assert!(nodes.iter()?.next().is_none());
        } else {
            let raw = row.ok_or("missing tree root")?.value().to_vec();
            if count == 3 && prior.is_empty() {
                // Three independent leaves and one page for the two branches.
                assert_eq!(nodes.iter()?.count(), 4);
                assert_eq!(raw[0], 6);
                prior = raw;
            } else if count == 23 {
                // All 23 leaves are separate, 8 of the 22 branches
                // fit in the page and 14 remain individually sealed.
                assert_eq!(nodes.iter()?.count(), 23 + 1 + 14);
                // Fresh nonces force cold reads through the standalone
                // decoder, even with the open Vault's memo still populated.
                let mut compact = 0;
                let write = db.begin_write()?;
                {
                    let mut out = write.open_table(NODES)?;
                    for pair in nodes.iter()? {
                        let (key, value) = pair?;
                        if key.value() == address.as_slice() {
                            continue;
                        }
                        let aad = store.crypto.aad(scope, b"node", key.value().try_into()?)?;
                        let bytes = store.crypto.open_node(&aad, value.value())?;
                        if bytes.starts_with(&u16::MAX.to_be_bytes()) {
                            let mut fresh = vec![0; value.value().len()];
                            store.crypto.seal_node(&aad, &bytes, &mut fresh)?;
                            out.insert(key.value(), fresh.as_slice())?;
                            compact += 1;
                        }
                    }
                }
                assert!(compact > 0);
                write.commit()?;
                let cold = db.begin_read()?;
                let rows = cold.open_table(NODES)?;
                let mut check = tree::Tree::new(&rows, &store.crypto);
                for n in 1..=count {
                    assert!(check.find(scope, root, id(n))?.is_some());
                }
                assert_eq!(raw[0], 6);
                let mut damaged = raw.clone();
                *damaged.last_mut().unwrap() ^= 1;
                for bad in [&damaged, &prior] {
                    let write = db.begin_write()?;
                    write.open_table(NODES)?.insert(address.as_slice(), bad.as_slice())?;
                    write.commit()?;
                    let check = db.begin_read()?;
                    let rows = check.open_table(NODES)?;
                    assert!(tree::Tree::new(&rows, &store.crypto).find(scope, root, id(1)).is_err());
                }
                let write = db.begin_write()?;
                write.open_table(NODES)?.insert(address.as_slice(), raw.as_slice())?;
                write.commit()?;
            }
        }
    }
    Ok(())
}
