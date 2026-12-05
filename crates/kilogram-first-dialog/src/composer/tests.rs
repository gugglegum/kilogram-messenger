//! Disposable actual CurrentUser DPAPI/atomic-file/service tests. Queue evidence
//! in these storage tests is modeled; public runtime qualification is separate.
use super::*;
use std::{fs, path::Path};
use zeroize::Zeroizing;

struct Fixture {
    _dir: std::path::PathBuf,
    binding: ProfileBinding,
    descriptor: Descriptor,
    context: ContextBinding,
}
impl Fixture {
    fn new() -> Result<Self> {
        let own = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../.tmp/usable-peer-chat")
            .canonicalize()?;
        let base = std::env::var_os("KILOGRAM_DRAFT_TEST_EVIDENCE")
            .map(std::path::PathBuf::from)
            .unwrap_or_else(|| own.join("native-composer-fixtures"));
        fs::create_dir_all(&base)?;
        let base = base.canonicalize()?;
        ensure!(base.starts_with(&own), "Disposable composer fixture scope");
        let dir = tempfile::Builder::new()
            .prefix("composer-")
            .tempdir_in(base)?
            .keep();
        let home = fs::canonicalize(&dir)?;
        let local_id = "11".repeat(32);
        let workspace = home.join(format!("account-{local_id}"));
        fs::create_dir(&workspace)?;
        let binding = ProfileBinding {
            local_id,
            home,
            workspace,
            account: "12".repeat(32),
            device: "13".repeat(32),
            claim: "14".repeat(32),
            incarnation: "15".repeat(32),
        };
        let descriptor = Descriptor {
            format: 1,
            epoch: token()?,
            ready: true,
            sources: vec![],
        };
        initialize(binding.clone(), &descriptor, BTreeMap::new())?;
        let context = ContextBinding {
            account: binding.account.clone(),
            incarnation: binding.incarnation.clone(),
            relationship: crate::account::relationship(
                &"23".repeat(32),
                &["33".repeat(32), "44".repeat(32)],
            )?,
            context: "33".repeat(32),
            peer_account: "55".repeat(32),
            peer_device: "66".repeat(32),
            peer_certificate: "77".repeat(32),
        };
        Ok(Self {
            _dir: dir,
            binding,
            descriptor,
            context,
        })
    }
    fn service(&self) -> Result<Service> {
        let (_, lease) = crate::model::Setup::account_ownership(&self.binding.home)?;
        Service::start(
            Ok((self.binding.clone(), self.descriptor.clone())),
            lease,
            Arc::new(|| {}),
        )
    }
    fn writer(&self) -> Result<io::Writer> {
        io::Writer::open(io::Storage::new(
            self.binding.clone(),
            self.descriptor.clone(),
        ))
    }
    fn view(&self, h: &Handle) -> AccountIntentView {
        AccountIntentView {
            handle: h.clone(),
            relationship: self.context.relationship.clone(),
            binding: send_intent::Binding::composer_fixture(
                &self.binding,
                ["33".repeat(32), "44".repeat(32)],
            ),
        }
    }
}
fn stamp(h: &Handle, key: &str, revision: u64) -> Result<Stamp> {
    let s = h.snapshot().context("Snapshot")?;
    let mut stamp = s.slot(key).context("Slot")?.stamp;
    stamp.revision = revision;
    Ok(stamp)
}
fn assert_no_plaintext(dir: &Path, body: &[u8]) -> Result<()> {
    for entry in fs::read_dir(dir)? {
        let raw = fs::read(entry?.path())?;
        assert!(!raw.windows(body.len()).any(|w| w == body));
    }
    Ok(())
}

#[test]
fn message_revisions_dpapi_preserves_newer_equal_edit_across_late_reply_and_reopen() -> Result<()> {
    use kilogram_protocol::{groups_v1::Peer, revisions_v1 as rev};
    let fixture = Fixture::new()?;
    let mut service = fixture.service()?;
    let handle = service.handle.clone();
    handle.initialize_revisions("a1".repeat(32))?;
    let address = EditAddress::Direct(fixture.context.clone());
    let target = EditTarget {
        original: rev::Original {
            scope: rev::Scope::Direct { context:[0x33;32], dialog:[0x45;32], epoch:[0x46;32] },
            event: [0x47;32], author: rev::Author::Direct { role:0, peer:Peer {
                account:[0x12;32], device:[0x13;32], certificate:[0x48;32],
            }}, audience:None,
        }, predecessor:[0x47;32], version:1, audience:None,
    };
    let x = "Защищённая редакция X 日本 👩‍💻";
    handle.open_edit(address.clone(), target.clone(), Zeroizing::new(x.into()))?;
    let initial = handle.snapshot().context("opened edit")?.revisions[0].clone();
    let key = initial.key();
    let original = OriginalRevision { stamp:initial.stamp,
        intent:target.bind(initial.stamp, [0x49;16], rev::Operation::Edit(x.into())), state:RevisionResolution::Unknown };
    handle.prepare_edit(key.clone(), original.clone())?;
    assert!(handle.close_edit(key.clone(), initial.stamp).is_err());
    let mut newer = initial.stamp;
    newer.revision += 1;
    handle.save_edit(key.clone(), newer, Zeroizing::new("Y".into()))?;
    newer.revision += 1;
    handle.save_edit(key.clone(), newer, Zeroizing::new(x.into()))?;
    service.finish()?;
    let mut service = fixture.service()?;
    let handle = service.handle.clone();
    handle.initialize_revisions("a1".repeat(32))?;
    let reopened = handle.snapshot().context("reopened edit")?.revisions[0].clone();
    assert_eq!(reopened.stamp, newer);
    assert_eq!(reopened.text, x);
    assert!(reopened.pending.as_ref() == Some(&original));
    let successor = EditTarget { predecessor: [0x50;32], version: 2, ..target.clone() };
    assert!(handle.continue_edit(reopened.clone(), address.clone(), successor.clone()).is_err());
    handle.finish_edit(key.clone(), original.clone(), RevisionResolution::Event([0x50;32]))?;
    handle.finish_edit(key.clone(), original.clone(), RevisionResolution::Absent)?;
    let latest = handle.snapshot().context("confirmed edit")?.revisions[0].clone();
    assert_eq!(latest.stamp, newer);
    assert_eq!(latest.text, x);
    assert_eq!(latest.pending.as_ref().context("original receipt")?.state, RevisionResolution::Event([0x50;32]));
    assert!(handle.close_edit(key.clone(), initial.stamp).is_err());
    assert!(handle.continue_edit(reopened, address.clone(), successor.clone()).is_err());
    handle.continue_edit(latest, address, successor.clone())?;
    let continued = handle.snapshot().context("new target")?.revisions[0].clone();
    assert_eq!(continued.stamp, newer);
    assert_eq!(continued.text, x);
    assert_eq!(continued.target, successor);
    assert!(continued.pending.is_none());
    let next = OriginalRevision { stamp:newer,
        intent:successor.bind(newer, [0x51;16], rev::Operation::Edit(x.into())), state:RevisionResolution::Unknown };
    handle.prepare_edit(key.clone(), next.clone())?;
    assert!(handle.finish_edit(key, original, RevisionResolution::Event([0x50;32])).is_err());
    service.finish()?;
    let mut service = fixture.service()?;
    service.handle.initialize_revisions("a1".repeat(32))?;
    let restored = service.handle.snapshot().context("continued after reopen")?.revisions
        .into_iter().next().context("protected successor after reopen")?;
    assert_eq!(restored.stamp, newer);
    assert_eq!(restored.text, x);
    assert_eq!(restored.target, successor);
    assert!(restored.pending.as_ref() == Some(&next));
    service.finish()?;
    assert_no_plaintext(&fixture.binding.home.join("composer"), x.as_bytes())?;
    println!("MESSAGE_REVISIONS_DPAPI same_bytes=true newer_stamp_retained=true unknown_reopen=true continued_same_stamp=true stale_refused=true late_original_refused=true ordinary_join=true");
    Ok(())
}

// Models the presenter's required retention/retry of the LATEST immutable edit
// after render-safe mailbox backpressure. No new send/request is allocated.
fn save_latest(
    h: &Handle,
    binding: Option<ContextBinding>,
    stamp: Stamp,
    text: Zeroizing<String>,
) -> Result<()> {
    let until = std::time::Instant::now() + std::time::Duration::from_secs(5);
    loop {
        match h.save(binding.clone(), stamp, text.clone()) {
            Ok(()) => return Ok(()),
            Err(e) if std::time::Instant::now() >= until => return Err(e),
            Err(_) => std::thread::sleep(std::time::Duration::from_millis(1)),
        }
    }
}

#[test]
fn composer_actual_dpapi_close_reopen_preserves_unbound_and_bound() -> Result<()> {
    let f = Fixture::new()?;
    let mut service = f.service()?;
    let h = service.handle.clone();
    h.register(vec![f.context.clone()])?;
    let a = stamp(&h, UNBOUND, 1)?;
    let b = stamp(&h, &f.context.context, 1)?;
    save_latest(&h, None, a, Zeroizing::new("unbound-fixture".into()))?;
    save_latest(
        &h,
        Some(f.context.clone()),
        b,
        Zeroizing::new("bound-fixture".into()),
    )?;
    h.flush()?;
    service.finish()?;
    let mut again = f.service()?;
    again.handle.flush()?;
    let restored = again.handle.snapshot().context("Reopened snapshot")?;
    assert!(restored.available);
    assert!(
        restored
            .slot(UNBOUND)
            .is_some_and(|s| s.text == "unbound-fixture" && s.stamp == a)
    );
    assert!(
        restored
            .slot(&f.context.context)
            .is_some_and(|s| s.text == "bound-fixture" && s.stamp == b)
    );
    assert_no_plaintext(&f.binding.home.join("composer"), b"unbound-fixture")?;
    again.finish()
}
#[test]
fn composer_modeled_queue_accept_clears_only_captured_revision_and_retyped_equal_survives()
-> Result<()> {
    let f = Fixture::new()?;
    let mut service = f.service()?;
    let h = service.handle.clone();
    h.register(vec![f.context.clone()])?;
    let first = stamp(&h, &f.context.context, 1)?;
    save_latest(
        &h,
        Some(f.context.clone()),
        first,
        Zeroizing::new("X".into()),
    )?;
    h.flush()?;
    let view = f.view(&h);
    let capture = Capture {
        binding: f.context.clone(),
        stamp: first,
    };
    let mut original = h.prepare(&view, 0, [8; 16], Zeroizing::new("X".into()), Some(capture))?;
    let newer = stamp(&h, &f.context.context, 2)?;
    save_latest(
        &h,
        Some(f.context.clone()),
        newer,
        Zeroizing::new("X".into()),
    )?;
    h.flush()?;
    h.transition(
        &view.relationship,
        &mut original,
        send_intent::Phase::Accepted { queue_sequence: 7 },
    )?;
    let snapshot = h.snapshot().context("Snapshot")?;
    let slot = snapshot.slot(&f.context.context).context("Slot")?;
    assert!(
        slot.text == "X"
            && slot.stamp == newer
            && slot
                .clear
                .as_ref()
                .is_some_and(|c| c.stamp == first && c.request == [8; 16])
    );
    h.remove(&view.relationship, &original)?;
    service.finish()?;
    let actual = f.writer()?;
    assert!(actual.doc.originals.is_empty());
    assert!(
        actual
            .doc
            .slots
            .get(&f.context.context)
            .is_some_and(|s| s.text == "X" && s.stamp == newer)
    );
    Ok(())
}
#[test]
fn composer_same_revision_tombstone_rejects_late_save_without_poisoning_original_queries()
-> Result<()> {
    let f = Fixture::new()?;
    let mut service = f.service()?;
    let h = service.handle.clone();
    h.register(vec![f.context.clone()])?;
    let first = stamp(&h, &f.context.context, 1)?;
    save_latest(
        &h,
        Some(f.context.clone()),
        first,
        Zeroizing::new("original".into()),
    )?;
    h.flush()?;
    let view = f.view(&h);
    let mut original = h.prepare(
        &view,
        0,
        [9; 16],
        Zeroizing::new("original".into()),
        Some(Capture {
            binding: f.context.clone(),
            stamp: first,
        }),
    )?;
    h.transition(
        &view.relationship,
        &mut original,
        send_intent::Phase::Accepted { queue_sequence: 9 },
    )?;
    save_latest(
        &h,
        Some(f.context.clone()),
        first,
        Zeroizing::new("original".into()),
    )?;
    h.flush()?;
    assert!(
        h.snapshot()
            .and_then(|s| s.slot(&f.context.context).map(|s| s.text.is_empty()))
            .unwrap_or(false)
    );
    assert!(h.load_intent(&view.relationship)?.is_some());
    let second = Stamp {
        revision: 2,
        ..first
    };
    save_latest(
        &h,
        Some(f.context.clone()),
        second,
        Zeroizing::new("newer".into()),
    )?;
    h.flush()?;
    assert!(h.snapshot().is_some_and(|s| {
        s.slot(&f.context.context)
            .is_some_and(|s| s.text == "newer")
    }));
    service.finish()
}
#[test]
fn composer_atomic_publication_lost_reply_is_exact_readback_not_equal_text() -> Result<()> {
    let f = Fixture::new()?;
    let mut w = f.writer()?;
    w.storage.fault.set(Some(io::Fault::AfterPublish));
    w.update(|d| {
        let s = d.slots.get_mut(UNBOUND).context("Slot")?;
        s.text = "same-body".into();
        s.stamp.revision = 1;
        Ok(())
    })?;
    assert_eq!(w.doc.generation, 2);
    assert!(w.storage.read()? == w.doc);
    let old = w.doc.clone();
    let mut foreign = old.clone();
    foreign.operation = token()?;
    foreign.generation += 1;
    w.storage.write(&foreign, false)?;
    assert!(
        w.update(|d| {
            d.slots.get_mut(UNBOUND).context("Slot")?.text = "replace".into();
            Ok(())
        })
        .is_err()
    );
    assert!(w.blocked);
    assert!(w.reconcile().is_err());
    assert!(w.storage.read()? == foreign);
    Ok(())
}
#[test]
fn composer_stage_failure_preserves_final_and_ciphertext_evidence_without_adoption() -> Result<()> {
    let f = Fixture::new()?;
    let mut w = f.writer()?;
    let before = w.doc.clone();
    let body = "synthetic-body-must-not-be-plaintext-on-disk-0123456789";
    w.storage.fault.set(Some(io::Fault::AfterStage));
    assert!(
        w.update(|d| {
            let s = d.slots.get_mut(UNBOUND).context("Slot")?;
            s.text = body.into();
            s.stamp.revision = 1;
            Ok(())
        })
        .is_err()
    );
    let reopened = f.writer()?;
    assert!(reopened.doc == before);
    assert_eq!(fs::read_dir(f.binding.home.join("composer"))?.count(), 2);
    assert_no_plaintext(&f.binding.home.join("composer"), body.as_bytes())?;
    Ok(())
}
#[test]
fn composer_wrong_binding_truncation_missing_ready_never_reset() -> Result<()> {
    let f = Fixture::new()?;
    let path = f.binding.home.join("composer/state.dpapi");
    let before = fs::read(&path)?;
    let mut other = f.binding.clone();
    other.device = "88".repeat(32);
    assert!(io::Writer::open(io::Storage::new(other, f.descriptor.clone())).is_err());
    assert!(fs::read(&path)? == before);
    fs::write(&path, &before[..before.len() / 2])?;
    assert!(f.writer().is_err());
    let truncated = fs::read(&path)?;
    let mut service = f.service()?;
    assert!(service.handle.flush().is_err());
    assert!(service.handle.snapshot().is_some_and(|s| !s.available));
    service.finish()?;
    assert!(fs::read(&path)? == truncated);
    fs::remove_file(&path)?;
    assert!(f.writer().is_err());
    assert!(!path.exists());
    Ok(())
}
#[test]
fn composer_owned_service_retains_actual_setup_lock_until_join() -> Result<()> {
    let f = Fixture::new()?;
    let (_, lease) = crate::model::Setup::account_ownership(&f.binding.home)?;
    let mut service = Service::start(
        Ok((f.binding.clone(), f.descriptor.clone())),
        lease.clone(),
        Arc::new(|| {}),
    )?;
    drop(lease);
    assert!(crate::model::Setup::account_ownership(&f.binding.home).is_err());
    service.finish()?;
    let _ordinary_new_lease = crate::model::Setup::account_ownership(&f.binding.home)?;
    Ok(())
}
#[test]
fn composer_foreign_retained_lease_cannot_start_writer() -> Result<()> {
    let a = Fixture::new()?;
    let b = Fixture::new()?;
    let (_, lease) = crate::model::Setup::account_ownership(&a.binding.home)?;
    let before = fs::read(b.binding.home.join("composer/state.dpapi"))?;
    assert!(
        Service::start(
            Ok((b.binding.clone(), b.descriptor.clone())),
            lease,
            Arc::new(|| {})
        )
        .is_err()
    );
    assert!(fs::read(b.binding.home.join("composer/state.dpapi"))? == before);
    Ok(())
}
#[test]
fn composer_actual_sharing_violation_requires_known_state_then_saves_latest() -> Result<()> {
    use std::os::windows::fs::OpenOptionsExt;
    let f = Fixture::new()?;
    let mut service = f.service()?;
    let h = service.handle.clone();
    h.flush()?;
    let stamp = stamp(&h, UNBOUND, 1)?;
    let locked = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .share_mode(0)
        .open(f.binding.home.join("composer/state.dpapi"))?;
    save_latest(
        &h,
        None,
        stamp,
        Zeroizing::new("latest-after-real-sharing-refusal".into()),
    )?;
    assert!(h.flush().is_err());
    assert!(h.snapshot().is_some_and(|s| !s.available));
    assert!(h.reconcile().is_err());
    drop(locked);
    h.reconcile()?;
    h.flush()?;
    assert!(h.snapshot().is_some_and(|s| {
        s.available
            && s.slot(UNBOUND)
                .is_some_and(|d| d.stamp == stamp && d.text == "latest-after-real-sharing-refusal")
    }));
    service.finish()
}
#[test]
fn composer_modeled_lost_reply_readback_adopts_only_retained_exact_successor() -> Result<()> {
    let f = Fixture::new()?;
    let mut w = f.writer()?;
    w.storage.fault.set(Some(io::Fault::AfterPublishUnreadable));
    assert!(
        w.update(|d| {
            let s = d.slots.get_mut(UNBOUND).context("Slot")?;
            s.text = "actually-published".into();
            s.stamp.revision = 1;
            Ok(())
        })
        .is_err()
    );
    assert!(w.blocked);
    assert!(w.doc.slots.get(UNBOUND).is_some_and(|s| s.text.is_empty()));
    w.reconcile()?;
    assert!(!w.blocked);
    assert!(
        w.doc
            .slots
            .get(UNBOUND)
            .is_some_and(|s| s.text == "actually-published")
    );
    assert!(w.storage.read()? == w.doc);
    Ok(())
}
#[test]
fn composer_each_prepublication_failure_keeps_actual_predecessor_and_no_plaintext() -> Result<()> {
    for boundary in [
        io::Fault::AfterProtect,
        io::Fault::AfterStage,
        io::Fault::BeforePublish,
    ] {
        let f = Fixture::new()?;
        let mut w = f.writer()?;
        let before = w.doc.clone();
        w.storage.fault.set(Some(boundary));
        assert!(
            w.update(|d| {
                let s = d.slots.get_mut(UNBOUND).context("Slot")?;
                s.text = "never-plaintext-fixture-101234567890".into();
                s.stamp.revision = 1;
                Ok(())
            })
            .is_err()
        );
        assert!(w.storage.read()? == before);
        assert_no_plaintext(
            &f.binding.home.join("composer"),
            b"never-plaintext-fixture-101234567890",
        )?;
    }
    Ok(())
}
#[test]
fn composer_maximum_escaped_document_actual_dpapi_and_closed_capacity() -> Result<()> {
    let f = Fixture::new()?;
    let mut w = f.writer()?;
    let worst = "\0".repeat(BODY_CAP);
    w.update(|doc| {
        let unbound = doc.slots.get_mut(UNBOUND).context("Unbound")?;
        unbound.text = worst.clone();
        unbound.stamp.revision = 1;
        for n in 0u8..4 {
            let contexts = [
                format!("{:02x}", 50 + n * 2).repeat(32),
                format!("{:02x}", 51 + n * 2).repeat(32),
            ];
            let relationship = crate::account::relationship(&"23".repeat(32), &contexts)?;
            for context in &contexts {
                let mut binding = f.context.clone();
                binding.relationship = relationship.clone();
                binding.context = context.clone();
                doc.slots.insert(
                    context.clone(),
                    Slot {
                        binding: Some(binding),
                        stamp: Stamp {
                            store: doc.epoch,
                            slot: token()?,
                            revision: 1,
                        },
                        text: worst.clone(),
                        clear: None,
                    },
                );
            }
            let intent = send_intent::Intent::account(
                send_intent::Binding::composer_fixture(&f.binding, contexts),
                0,
                token()?,
                worst.clone(),
                None,
            )?;
            doc.originals.insert(relationship, intent);
        }
        Ok(())
    })?;
    assert_eq!(w.doc.slots.len(), 9);
    assert_eq!(w.doc.originals.len(), 4);
    assert!(serde_json::to_vec(&w.doc)?.len() < PLAIN_CAP);
    assert!(fs::metadata(f.binding.home.join("composer/state.dpapi"))?.len() < FILE_CAP as u64);
    let before = w.doc.clone();
    assert!(
        w.update(|d| {
            d.slots.get_mut(UNBOUND).context("Unbound")?.text.push('x');
            Ok(())
        })
        .is_err()
    );
    assert!(w.storage.read()? == before);
    assert!(
        w.update(|d| {
            let mut b = f.context.clone();
            b.context = "99".repeat(32);
            d.slots.insert(
                b.context.clone(),
                Slot {
                    binding: Some(b),
                    stamp: Stamp {
                        store: d.epoch,
                        slot: token()?,
                        revision: 0,
                    },
                    text: String::new(),
                    clear: None,
                },
            );
            Ok(())
        })
        .is_err()
    );
    assert!(w.storage.read()? == before);
    assert_no_plaintext(&f.binding.home.join("composer"), worst.as_bytes())?;
    Ok(())
}
#[test]
fn composer_legacy_no_capture_never_clears_equal_new_draft() -> Result<()> {
    let f = Fixture::new()?;
    let mut service = f.service()?;
    let h = service.handle.clone();
    h.register(vec![f.context.clone()])?;
    let stamp = stamp(&h, &f.context.context, 1)?;
    save_latest(
        &h,
        Some(f.context.clone()),
        stamp,
        Zeroizing::new("equal-body".into()),
    )?;
    h.flush()?;
    let view = f.view(&h);
    let mut original = h.prepare(
        &view,
        0,
        token()?,
        Zeroizing::new("equal-body".into()),
        None,
    )?;
    h.transition(
        &view.relationship,
        &mut original,
        send_intent::Phase::Accepted { queue_sequence: 7 },
    )?;
    assert!(h.snapshot().is_some_and(|s| {
        s.slot(&f.context.context)
            .is_some_and(|d| d.text == "equal-body" && d.stamp == stamp && d.clear.is_none())
    }));
    service.finish()
}
#[test]
fn composer_explicit_unsaved_close_joins_without_erasing_protected_original() -> Result<()> {
    use std::os::windows::fs::OpenOptionsExt;
    let f = Fixture::new()?;
    let mut service = f.service()?;
    let h = service.handle.clone();
    h.register(vec![f.context.clone()])?;
    let stamp = stamp(&h, &f.context.context, 1)?;
    save_latest(
        &h,
        Some(f.context.clone()),
        stamp,
        Zeroizing::new("saved-before-error".into()),
    )?;
    h.flush()?;
    let original = h.prepare(
        &f.view(&h),
        0,
        token()?,
        Zeroizing::new("protected-original-must-remain".into()),
        None,
    )?;
    let old = fs::read(f.binding.home.join("composer/state.dpapi"))?;
    let file = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .share_mode(0)
        .open(f.binding.home.join("composer/state.dpapi"))?;
    save_latest(
        &h,
        Some(f.context.clone()),
        Stamp {
            revision: 2,
            ..stamp
        },
        Zeroizing::new("explicitly-abandoned-latest-edit".into()),
    )?;
    assert!(h.flush().is_err());
    service.abandon_unsaved_drafts_and_finish()?;
    assert!(service.joined);
    drop(file);
    assert!(fs::read(f.binding.home.join("composer/state.dpapi"))? == old);
    let reopened = f.writer()?;
    assert!(
        reopened
            .doc
            .originals
            .get(&f.context.relationship)
            .is_some_and(|i| i.request == original.request && i.text == original.text)
    );
    assert!(
        reopened
            .doc
            .slots
            .get(&f.context.context)
            .is_some_and(|d| d.text == "saved-before-error")
    );
    Ok(())
}
#[test]
fn composer_actual_closed_encoding_oversize_and_stage_limits_preserve_files() -> Result<()> {
    for kind in 0..3 {
        let f = Fixture::new()?;
        let w = f.writer()?;
        let path = f.binding.home.join("composer/state.dpapi");
        let malformed = if kind == 2 {
            vec![42u8; FILE_CAP + 1]
        } else {
            let mut value = serde_json::to_value(&w.doc)?;
            if kind == 0 {
                value["version"] = serde_json::json!(99);
            } else {
                value["unknown_field"] = serde_json::json!(true);
            }
            send_intent::protect(&zeroize::Zeroizing::new(serde_json::to_vec(&value)?))?
        };
        fs::write(&path, &malformed)?;
        assert!(f.writer().is_err());
        let mut service = f.service()?;
        assert!(service.handle.flush().is_err());
        assert!(service.handle.snapshot().is_some_and(|s| !s.available));
        service.finish()?;
        assert!(fs::read(path)? == malformed);
    }
    let f = Fixture::new()?;
    let mut w = f.writer()?;
    let dir = f.binding.home.join("composer");
    let before = fs::read(dir.join("state.dpapi"))?;
    for name in [
        "draft-aaaaaaaaaaaa.dpapi.tmp",
        "draft-bbbbbbbbbbbb.dpapi.tmp",
    ] {
        fs::write(dir.join(name), &before)?;
    }
    assert!(
        w.update(|d| {
            let s = d.slots.get_mut(UNBOUND).context("Unbound")?;
            s.text = "cannot-grow-stages".into();
            s.stamp.revision = 1;
            Ok(())
        })
        .is_err()
    );
    assert_eq!(fs::read_dir(&dir)?.count(), 3);
    assert!(fs::read(dir.join("state.dpapi"))? == before);
    fs::write(dir.join("draft-cccccccccccc.dpapi.tmp"), &before)?;
    assert!(f.writer().is_err());
    assert_eq!(fs::read_dir(dir)?.count(), 4);
    Ok(())
}
#[test]
fn composer_actual_junction_directory_is_refused_without_following_or_writing() -> Result<()> {
    use std::os::windows::process::CommandExt;
    let f = Fixture::new()?;
    let link = f.binding.home.join("composer");
    let target = f.binding.home.join("preserved-real-composer");
    ensure!(
        link.parent() == Some(f.binding.home.as_path())
            && target.parent() == Some(f.binding.home.as_path()),
        "Exact own fixture move scope"
    );
    let before = fs::read(link.join("state.dpapi"))?;
    fs::rename(&link, &target)?;
    let argument = |p: &Path| -> Result<String> {
        let s = p.to_str().context("Own fixture path")?;
        Ok(s.strip_prefix(r"\\?\").unwrap_or(s).to_owned())
    };
    let output = std::process::Command::new("cmd.exe")
        .args(["/d", "/c", "mklink", "/J"])
        .arg(argument(&link)?)
        .arg(argument(&target)?)
        .creation_flags(0x0800_0000)
        .output()?;
    ensure!(
        output.status.success(),
        "Disposable junction creation unavailable"
    );
    assert!(f.writer().is_err());
    assert!(fs::read(target.join("state.dpapi"))? == before);
    assert_eq!(fs::read_dir(target)?.count(), 1);
    Ok(())
}
#[test]
fn composer_counter_capacity_and_stale_epoch_refuse_without_replacement() -> Result<()> {
    let f = Fixture::new()?;
    let w = f.writer()?;
    let mut exhausted = w.doc.clone();
    exhausted.generation = u64::MAX;
    w.storage.write(&exhausted, false)?;
    let mut w = f.writer()?;
    assert!(
        w.update(|d| {
            let s = d.slots.get_mut(UNBOUND).context("Slot")?;
            s.text = "cannot-wrap".into();
            s.stamp.revision = 1;
            Ok(())
        })
        .is_err()
    );
    assert!(w.storage.read()? == exhausted);
    let fresh = Fixture::new()?;
    let mut service = fresh.service()?;
    let h = service.handle.clone();
    h.register(vec![fresh.context.clone()])?;
    let mut stale = stamp(&h, UNBOUND, 1)?;
    stale.slot = token()?;
    assert!(
        h.save(None, stale, Zeroizing::new("wrong-epoch".into()))
            .is_err()
    );
    h.flush()?;
    assert!(
        fresh
            .writer()?
            .doc
            .slots
            .get(UNBOUND)
            .is_some_and(|s| s.text.is_empty())
    );
    // Refused at ingress, never queued or acknowledged as a durable edit.
    service.finish()?;
    assert!(service.joined);
    Ok(())
}

#[test]
fn composer_retire_exact_dormant_slot_releases_capacity_without_resurrection() -> Result<()> {
    let f = Fixture::new()?;
    let mut service = f.service()?;
    let h = service.handle.clone();
    let mut bindings = vec![];
    for n in 1..=8 {
        let mut b = f.context.clone();
        b.context = format!("{n:064x}");
        bindings.push(b);
    }
    h.register(bindings.clone())?;
    let old = stamp(&h, &bindings[0].context, 1)?;
    save_latest(
        &h,
        Some(bindings[0].clone()),
        old,
        Zeroizing::new("retire exactly this text".into()),
    )?;
    let other = stamp(&h, &bindings[1].context, 1)?;
    save_latest(
        &h,
        Some(bindings[1].clone()),
        other,
        Zeroizing::new("preserve other".into()),
    )?;
    h.flush()?;
    let path = f.binding.home.join("composer/state.dpapi");
    let before = fs::read(&path)?;
    let mut extra = f.context.clone();
    extra.context = "99".repeat(32);
    assert!(h.register(vec![extra.clone()]).is_err());
    assert_eq!(before, fs::read(&path)?);
    assert!(
        h.retire(bindings[0].clone(), Stamp { revision: 0, ..old })
            .is_err()
    );
    h.retire(bindings[0].clone(), old)?;
    assert!(
        h.save(
            Some(bindings[0].clone()),
            old,
            Zeroizing::new("late".into())
        )
        .is_err()
    );
    h.register(vec![extra.clone()])?;
    let snapshot = h.snapshot().context("Snapshot")?;
    assert_eq!(snapshot.slots.len(), 9);
    assert!(snapshot.slot(&bindings[0].context).is_none());
    assert!(
        snapshot
            .slot(&bindings[1].context)
            .is_some_and(|s| s.text == "preserve other" && s.stamp == other)
    );
    h.retire(extra.clone(), stamp(&h, &extra.context, 0)?)?;
    h.register(vec![bindings[0].clone()])?;
    assert!(stamp(&h, &bindings[0].context, 0)?.slot != old.slot);
    assert!(
        h.save(
            Some(bindings[0].clone()),
            old,
            Zeroizing::new("cannot resurrect".into())
        )
        .is_err()
    );
    service.finish()?;
    assert!(service.joined);
    Ok(())
}

#[test]
fn composer_retirement_cannot_erase_captured_original() -> Result<()> {
    let f = Fixture::new()?;
    let mut service = f.service()?;
    let h = service.handle.clone();
    h.register(vec![f.context.clone()])?;
    let stamp = stamp(&h, &f.context.context, 1)?;
    save_latest(
        &h,
        Some(f.context.clone()),
        stamp,
        Zeroizing::new("protected".into()),
    )?;
    h.flush()?;
    let view = f.view(&h);
    let mut original = h.prepare(
        &view,
        0,
        [8; 16],
        Zeroizing::new("protected".into()),
        Some(Capture {
            binding: f.context.clone(),
            stamp,
        }),
    )?;
    assert!(h.retire(f.context.clone(), stamp).is_err());
    assert!(h.load_intent(&view.relationship)?.is_some());
    // Queue acceptance is modeled here; runtime qualification is separate.
    h.transition(
        &view.relationship,
        &mut original,
        send_intent::Phase::Accepted { queue_sequence: 7 },
    )?;
    assert!(h.retire(f.context.clone(), stamp).is_err());
    h.remove(&view.relationship, &original)?;
    h.retire(f.context.clone(), stamp)?;
    service.finish()?;
    assert!(service.joined);
    Ok(())
}

#[test]
fn composer_close_batch_legacy_protected_layout() -> Result<()> {
    assert_composer_close_batch(LEGACY_DIRECT_DRAFTS, false)
}

#[test]
fn composer_close_batch_scoped_protected_layout() -> Result<()> {
    assert_composer_close_batch(SCOPED_DIRECT_DRAFTS, true)
}

fn assert_composer_close_batch(limit: usize, scoped: bool) -> Result<()> {
    let f = Fixture::new()?;
    if scoped {
        // The layout is provisioned for this focused storage fixture. The GUI
        // test separately opens it through the real account migration.
        f.writer()?.update(|doc| {
            doc.version = 2;
            Ok(())
        })?;
    }
    let mut service = f.service()?;
    let h = service.handle.clone();
    let mut bindings = vec![];
    for n in 1..=limit {
        let mut b = f.context.clone();
        b.context = format!("{n:064x}");
        bindings.push(b);
    }
    h.register(bindings)?;
    let snapshot = h.snapshot().context("Snapshot")?;
    assert_eq!(snapshot.context_capacity, limit);
    let edits = || {
        snapshot
            .slots
            .iter()
            .map(|s| Edit {
                binding: s.binding.clone(),
                stamp: Stamp {
                    revision: 1,
                    ..s.stamp
                },
                text: Zeroizing::new(format!("latest-{}", s.key())),
            })
            .collect::<Vec<_>>()
    };
    let path = f.binding.home.join("composer/state.dpapi");
    let before = fs::read(&path)?;
    let mut duplicate = edits();
    let d = &duplicate[0];
    duplicate.push(Edit {
        binding: d.binding.clone(),
        stamp: d.stamp,
        text: d.text.clone(),
    });
    assert!(h.begin_flush_edits(duplicate).is_err());
    {
        // Controlled actual mailbox contention: refuse before any desired value
        // or command is accepted. No storage ACK is fabricated for the refusal.
        assert!(h.test_locked_mailbox_batch(edits())?);
    }
    assert_eq!(before, fs::read(&path)?);
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    let ticket = loop {
        match h.begin_flush_edits(edits()) {
            Ok(ticket) => break ticket,
            Err(e) => {
                ensure!(std::time::Instant::now() < deadline, "{e}");
                std::thread::sleep(std::time::Duration::from_millis(1));
            }
        }
    };
    loop {
        if let Some(result) = ticket.poll() {
            result.map_err(anyhow::Error::msg)?;
            break;
        }
        ensure!(std::time::Instant::now() < deadline, "Batch ACK deadline");
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
    let actual = f.writer()?;
    assert_eq!(actual.doc.slots.len(), limit + 1);
    for slot in actual.doc.slots.values() {
        assert_eq!(slot.stamp.revision, 1);
        assert_eq!(slot.text, format!("latest-{}", slot.key()));
    }
    service.finish()?;
    assert!(service.joined);
    let mut reopened = f.service()?;
    reopened.handle.flush()?;
    let restored = reopened.handle.snapshot().context("Reopened snapshot")?;
    assert_eq!(restored.context_capacity, limit);
    assert_eq!(restored.slots.len(), limit + 1);
    for slot in &restored.slots {
        assert_eq!(slot.stamp.revision, 1);
        assert_eq!(slot.text, format!("latest-{}", slot.key()));
    }
    reopened.finish()
}
#[test]
fn composer_service_coalesces_bounded_edits_and_transfers_two_slots_atomically() -> Result<()> {
    let f = Fixture::new()?;
    let mut service = f.service()?;
    let h = service.handle.clone();
    h.register(vec![f.context.clone()])?;
    let base = stamp(&h, UNBOUND, 0)?;
    for revision in 1..=100 {
        save_latest(
            &h,
            None,
            Stamp { revision, ..base },
            Zeroizing::new(format!("draft-{revision}")),
        )?;
    }
    h.flush()?;
    let source = Stamp {
        revision: 100,
        ..base
    };
    let destination = Capture {
        binding: f.context.clone(),
        stamp: stamp(&h, &f.context.context, 0)?,
    };
    h.transfer(source, destination.clone())?;
    let s = h.snapshot().context("Snapshot")?;
    assert!(
        s.slot(UNBOUND)
            .is_some_and(|s| s.text.is_empty() && s.stamp.revision == 101)
    );
    assert!(
        s.slot(&f.context.context)
            .is_some_and(|s| s.text == "draft-100" && s.stamp.revision == 1)
    );
    assert!(h.transfer(source, destination).is_err());
    assert!(s.slots == h.snapshot().context("Snapshot")?.slots);
    service.finish()
}
