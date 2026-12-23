//! Account-wide recovery I/O runs on the existing bounded file worker. The
//! private metadata never leaves the owner except in the sealed package.
use super::{owner::Owner2, *};
use kilogram_identity::{AccountRootState, DeviceCertificate};
use kilogram_runtime_ipc::account3::Profile3Document;
use kilogram_state::{
    RecoveryCardState, RecoveryCatalogue, RecoveryContact, RecoveryPairAddress, RecoveryRoom,
    RecoveryRoomRole, ScopedRecoveryCompanion,
};
use kilogram_state::local_save::{SaveDestination, save_local_file};
use serde::{Deserialize, Serialize};
use serde_json::{Value as Json, json};
use std::{path::PathBuf, sync::atomic::Ordering};
use zeroize::{Zeroize, ZeroizeOnDrop, Zeroizing};

const SECRET_CAP: usize = 8192;

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub enum Operation {
    Export { package: PathBuf, witness: PathBuf },
    Verify { package: PathBuf, witness: PathBuf },
}

#[derive(Serialize, Deserialize, Zeroize, ZeroizeOnDrop)]
struct ProtectedRequest {
    account: Id,
    claim: Id,
    operation: Id,
    intent: Id,
    passphrase: Vec<u8>,
}

fn intent(action: &Operation) -> Result<Id> {
    Ok(wire::hash(b"local-scoped-recovery/1", &postcard::to_allocvec(action)?))
}

pub(crate) fn protect_request(
    doc: &Profile3Document, request: Id, action: &Operation, passphrase: Zeroizing<String>,
) -> Result<Vec<u8>> {
    ensure!((16..=4096).contains(&passphrase.len()), "Пароль нужен длиной от 16 до 4096 байт");
    let data = ProtectedRequest {
        account: *doc.public.account_id.as_bytes(), claim: parse_id(&doc.public.claim)?,
        operation: request, intent: intent(action)?, passphrase: passphrase.as_bytes().to_vec(),
    };
    owner_scoped::protect_pair(&Zeroizing::new(postcard::to_allocvec(&data)?))
}

pub(super) struct Job {
    id: Id,
    intent: Id,
    verification: bool,
    checkpoint: Checkpoint,
    root_dir: PathBuf,
    doc: Profile3Document,
    #[cfg(windows)]
    profile: PathBuf,
    #[cfg(windows)]
    account: String,
    #[cfg(windows)]
    claim: Id,
    outcome: Outcome,
}

#[derive(Clone, Copy, Eq, PartialEq)]
struct Checkpoint {
    publication: u64,
    metadata: Id,
    root: Id,
}

fn root_checkpoint(root: &AccountRootState) -> Result<Id> {
    Ok(root.export_recovery()?.0.package_id()?)
}

enum Outcome {
    Pending(tokio::sync::oneshot::Receiver<Result<Completed>>),
    Complete(Completed),
}

struct Completed {
    status: Json,
    #[cfg(windows)]
    proof: Option<(Vec<u8>, Vec<u8>)>,
}

impl Completed {
    fn status(status: Json) -> Self {
        Self {
            status,
            #[cfg(windows)]
            proof: None,
        }
    }
}

impl Owner2 {
    pub(super) fn scoped_recovery_metadata(&mut self, doc: &Profile3Document) -> Result<ScopedRecoveryCompanion> {
        let profile = self.repository.account_profile()?;
        let retained = self.repository.recovered_metadata()?;
        let old_catalogue = retained.as_ref().and_then(ScopedRecoveryCompanion::catalogue);
        let labels = crate::peer_chat::recovery_contact_labels(&doc.home, &doc.public.claim)?;
        let mut contacts: [Option<RecoveryContact>; db::contacts::MAX_RELATIONSHIPS] =
            Default::default();
        for (slot, relationship) in profile.directory.relationships.iter().enumerate() {
            let entry = profile
                .relationships
                .iter()
                .find(|entry| entry.relationship == relationship.id)
                .context("Связь отсутствует в сохранённом каталоге")?;
            let pair: kilogram_first_dialog::account::PairRecord =
                serde_json::from_slice(&entry.metadata)?;
            pair.validate(&doc.home, &doc.public)?;
            ensure!(
                parse_id(&pair.relationship)? == relationship.id
                    && parse_id(&pair.record.contexts[0])? == relationship.contexts[0]
                    && parse_id(&pair.record.contexts[1])? == relationship.contexts[1],
                "Сохранённая карточка изменилась"
            );
            let state = if relationship.retired {
                RecoveryCardState::Removed
            } else if pair
                .record
                .consent
                .as_ref()
                .is_some_and(|entry| entry.cleanup_blocked)
                || pair
                    .record
                    .renewal
                    .as_ref()
                    .is_some_and(|entry| entry.cleanup_blocked)
            {
                RecoveryCardState::Blocked
            } else if relationship.active {
                RecoveryCardState::Active
            } else {
                RecoveryCardState::Pending
            };
            contacts[slot] = Some(RecoveryContact {
                slot: u8::try_from(slot)?,
                label: pair.label,
                state,
                legacy: Some(RecoveryPairAddress {
                    card: relationship.id,
                    wire: relationship.contexts,
                }),
                scoped: None,
                pending_scoped_card: None,
            });
        }
        for pair in self.repository.scoped_pairs()? {
            let address = pair.address;
            let context = self.repository.resolve_context(db::contacts::ContextRef {
                relationship: address.card,
                context: address.wire[0],
            })?;
            let slot = db::scoped_context_index(context.ordinal())
                .context("Неверное место контекстной карточки")? / 2;
            let contact = contacts
                .get_mut(slot)
                .context("Неверное место контекстной карточки")?;
            let recovered = old_catalogue
                .map(|catalogue| {
                    let slot = u8::try_from(slot)?;
                    let Some(prepared) = catalogue.prepared_direct().iter().find(|row| row.slot() == slot) else {
                        return Ok::<_, anyhow::Error>(None);
                    };
                    let prior = &prepared.anchor().initial;
                    let source = match prepared.target() {
                        kilogram_state::PreparationTarget::Legacy(source)
                        | kilogram_state::PreparationTarget::Scoped(source) => source,
                    };
                    if address.card != source.card || address.wire != prior.lanes || address.scope != prior.scope
                        || self.repository.direct_recovery_installed_phase(slot, prior)?.is_none() {
                        return Ok(None);
                    }
                    Ok(catalogue.contacts().iter().find(|row| row.slot == slot))
                })
                .transpose()?
                .flatten();
            let existing = match contact {
                Some(existing) => existing,
                None => contact.insert(RecoveryContact {
                    slot: u8::try_from(slot)?,
                    label: labels[slot]
                        .as_ref()
                        .filter(|(card, _)| card == &address.card)
                        .map(|(_, name)| name.clone())
                        .or_else(|| recovered.map(|row| row.label.clone()))
                        .unwrap_or_else(|| format!("Контакт {}", slot + 1)),
                    state: RecoveryCardState::Pending,
                    legacy: recovered.and_then(|row| row.legacy),
                    scoped: None,
                    pending_scoped_card: None,
                }),
            };
            if pair.authority_changed {
                existing.state = RecoveryCardState::Unavailable;
            } else if pair.ready {
                existing.state = RecoveryCardState::Active;
            }
            existing.scoped = Some(RecoveryPairAddress {
                card: address.card,
                wire: address.wire,
            });
        }
        for (slot, entry) in labels.into_iter().enumerate() {
            if let Some((card, label)) = entry
                && contacts[slot].is_none()
            {
                contacts[slot] = Some(RecoveryContact {
                    slot: u8::try_from(slot)?,
                    label,
                    state: RecoveryCardState::Pending,
                    legacy: None,
                    scoped: None,
                    pending_scoped_card: Some(card),
                });
            }
        }
        let mut descriptors = Vec::new();
        let mut rooms = Vec::new();
        let mut prepared_rooms = Vec::new();
        for record in self.repository.group_records()? {
            let descriptor = self
                .scoped_room_for(&record)?
                .map(|identity| identity.recovery_descriptor(&record))
                .transpose()?;
            let channel = record.kind()? == kilogram_protocol::channels_v1::Kind::Channel;
            let role = record.local.as_ref().map(|leaf| {
                match (channel, leaf.data.peer == record.creator()) {
                    (true, true) => RecoveryRoomRole::Publisher,
                    (true, false) => RecoveryRoomRole::Reader,
                    (false, true) => RecoveryRoomRole::Creator,
                    (false, false) => RecoveryRoomRole::Member,
                }
            });
            let state = match record.phase {
                db::groups::Phase::Invited | db::groups::Phase::Joining => RecoveryCardState::Pending,
                db::groups::Phase::Active => RecoveryCardState::Active,
                db::groups::Phase::Left => RecoveryCardState::Left,
                db::groups::Phase::Removed | db::groups::Phase::Retiring => RecoveryCardState::Removed,
                db::groups::Phase::Closed => RecoveryCardState::Closed,
                db::groups::Phase::Conflict => RecoveryCardState::Unavailable,
            };
            let room = RecoveryRoom {
                room: record.id(),
                genesis_digest: record.genesis_digest()?,
                head: record.head,
                title: record.title().to_owned(),
                channel,
                leaf: record.local.as_ref().map(|leaf| leaf.data.id),
                role,
                scoped: descriptor.as_ref().map(|entry| entry.scope),
                state,
            };
            if let Some(prepared) = self.repository.exportable_room_preparation(&room)? {
                prepared_rooms.push(prepared);
            }
            rooms.push(room);
            descriptors.extend(descriptor);
        }
        // A reclaimed local card still has a protected retirement marker.
        // Carry that known fact forward before merging the saved catalogue.
        if let Some(saved) = old_catalogue {
            for room in saved.rooms() {
                if rooms.iter().any(|current| current.room == room.room)
                    || !self.repository.group_retired(room.room)?
                {
                    continue;
                }
                let mut history = room.clone();
                if history.state == RecoveryCardState::Active || history.state == RecoveryCardState::Pending {
                    history.state = RecoveryCardState::Unavailable;
                }
                if let Some(scope) = history.scoped {
                    let mut descriptor = retained.as_ref().and_then(|retained| {
                        retained.descriptors().iter().find(|row| row.scope == scope)
                    }).context("Подтверждённое участие комнаты недоступно")?.clone();
                    descriptor.inactive = true;
                    descriptors.push(descriptor);
                }
                rooms.push(history);
            }
        }
        let mut prepared = Vec::new();
        let mut direct_descriptors = Vec::new();
        for ready in self.repository.exportable_direct_preparations()? {
            if contacts[usize::from(ready.proof.slot())].as_ref().is_some_and(|row| row.state == RecoveryCardState::Active) {
                prepared.push(ready.proof);
                direct_descriptors.push(ready.descriptor);
            }
        }
        let catalogue = RecoveryCatalogue::new(contacts.into_iter().flatten().collect(), rooms)?
            .with_prepared_direct(prepared)?
            .with_prepared_rooms(prepared_rooms)?;
        let current = self.repository.scoped_recovery_companion()?
            .with_room_descriptors(descriptors)?
            .with_prepared_direct_descriptors(direct_descriptors)?
            .with_catalogue(catalogue)?;
        if let Some(retained) = retained {
            return Ok(current.with_retained_metadata(&retained)?);
        }
        Ok(current)
    }

    pub(super) fn begin_scoped_recovery(
        &mut self, doc: &Profile3Document, id: Id, action: Operation, sealed: &[u8],
    ) -> Result<Json> {
        let intent = intent(&action)?;
        if self.scoped_recovery.as_ref().is_some_and(|job| job.id == id) {
            ensure!(self.scoped_recovery.as_ref().is_some_and(|job| job.intent == intent), "Запрос уже связан с другими файлами");
            return self.scoped_recovery_status(id);
        }
        ensure!(self.scoped_recovery.as_ref().is_none_or(|job| matches!(job.outcome, Outcome::Complete(_))),
            "Предыдущая операция ещё выполняется");
        ensure!(!self.stop.load(Ordering::Acquire) && sealed.len() <= SECRET_CAP && !sealed.is_empty(),
            "Операция восстановления недоступна");
        let bytes = owner_scoped::unprotect_pair(sealed)?;
        let request: ProtectedRequest = postcard::from_bytes(&bytes)?;
        let profile = self.repository.account_profile()?;
        ensure!(request.account == profile.account && request.claim == profile.claim
            && request.operation == id && request.intent == intent, "Запрос восстановления изменился");
        let account_root = doc.public.account_root_dir.clone();
        let root = AccountRootState::load(&account_root)?;
        let device = DeviceCertificate::decode_and_verify(&profile.enrollment.certificate)?;
        let verification = matches!(action, Operation::Verify { .. });
        let metadata = self.scoped_recovery_metadata(doc)?;
        let mut publication = metadata.revision();
        let checkpoint_root = root_checkpoint(&root)?;
        ensure!(root.account_id().as_bytes() == &request.account, "Владелец комплекта изменился");
        if !verification {
            let Operation::Export { package, witness } = &action else { unreachable!() };
            ensure!(package != witness && package.is_absolute() && witness.is_absolute(), "Выберите два отдельных пути");
            let generation = self.repository.generation();
            let revision = publication.checked_add(1).context("Исчерпан номер комплекта восстановления")?;
            let operation = wire::hash(b"kg:scoped-recovery:publication/v1\0", &id);
            self.commit_scoped_registration(generation, operation, None, db::AccountOperation::ReserveScopedRecovery { revision })?;
            publication = revision;
        }
        let checkpoint = Checkpoint { publication, metadata: metadata.metadata_digest()?, root: checkpoint_root };
        let metadata = metadata.with_publication_revision(publication)?;
        let root_dir = account_root.clone();
        let result = self.file_io()?.submit(move |_, cancelled| {
            ensure!(!cancelled.load(Ordering::Acquire), "Операция отменена");
            let root = AccountRootState::load(&account_root)?;
            ensure!(root.account_id().as_bytes() == &request.account && root_checkpoint(&root)? == checkpoint.root,
                "Состояние аккаунта изменилось. Повторите проверку или сохранение.");
            match action {
                Operation::Export { package, witness } => {
                    ensure!(package != witness && package.is_absolute() && witness.is_absolute(), "Выберите два отдельных пути");
                    let files = kilogram_state::ScopedRecoveryFiles::capture(&root, &device, &metadata, &request.passphrase)?;
                    ensure!(root_checkpoint(&root)? == checkpoint.root, "Состояние аккаунта изменилось. Сохраните комплект заново.");
                    let save = |path, data: &[u8]| save_local_file(data, data.len() as u64, blake3::hash(data),
                        SaveDestination::CreateNew(path), || cancelled.load(Ordering::Acquire));
                    save(package, &files.package)?;
                    if let Err(error) = save(witness, &files.independent_witnesses) {
                        return Ok(Completed::status(json!({"state":"package_saved_witness_unconfirmed","revision":files.revision,"problem":error.to_string()})));
                    }
                    Ok(Completed::status(json!({"state":"saved","revision":files.revision})))
                }
                Operation::Verify { package, witness } => {
                    ensure!(package != witness && package.is_absolute() && witness.is_absolute(), "Выберите комплект и отдельное подтверждение");
                    let read = |path| kilogram_first_dialog::model::read(path, kilogram_state::SCOPED_BUNDLE_CAP);
                    let package = read(&package)?;
                    let witness = kilogram_first_dialog::model::read(&witness, kilogram_state::SCOPED_WITNESS_CAP)?;
                    let verified = kilogram_state::ScopedRecoveryFiles::verify(&package, &witness, None, &request.passphrase)?;
                    verified.verify_live(&root, &metadata)?;
                    let catalogue_included = verified.catalogue().is_some();
                    let scopes = verified.fingerprint_summary(&root)?.into_iter().map(|value| hex(&value)).collect::<Vec<_>>();
                    Ok(Completed {
                        status: json!({"state":if catalogue_included { "verified" } else { "verified_identifiers_only" },
                            "revision":metadata.revision(),"scopes":scopes}),
                        #[cfg(windows)]
                        proof: catalogue_included.then(|| verified.signed_root_package().map(|root| (root, witness))).transpose()?,
                    })
                }
            }
        })?;
        self.scoped_recovery = Some(Job {
            id, intent, verification, checkpoint, root_dir, doc: doc.clone(), outcome: Outcome::Pending(result),
            #[cfg(windows)]
            profile: doc.home.clone(),
            #[cfg(windows)]
            account: doc.public.account_id.to_string(),
            #[cfg(windows)]
            claim: profile.claim,
        });
        Ok(json!({"state":"pending"}))
    }

    pub(super) fn scoped_recovery_status(&mut self, id: Id) -> Result<Json> {
        let Some(job) = self.scoped_recovery.as_mut().filter(|job| job.id == id) else {
            return Ok(json!({"state":"unknown"}));
        };
        if let Outcome::Pending(recv) = &mut job.outcome {
            use tokio::sync::oneshot::error::TryRecvError;
            let value = match recv.try_recv() {
                Ok(Ok(value)) => value,
                Ok(Err(error)) => {
                    let state = if job.verification { "failed" } else { "unconfirmed" };
                    Completed::status(json!({"state":state,"problem":error.to_string()}))
                }
                Err(TryRecvError::Empty) => return Ok(json!({"state":"pending"})),
                Err(TryRecvError::Closed) => Completed::status(json!({"state":"unknown"})),
            };
            job.outcome = Outcome::Complete(value);
        }
        let Outcome::Complete(outcome) = &job.outcome else { unreachable!() };
        let mut outcome = outcome.status.clone();
        let checkpoint = job.checkpoint;
        if matches!(outcome["state"].as_str(), Some("verified" | "verified_identifiers_only" | "saved")) {
            let root_dir = job.root_dir.clone();
            let doc = job.doc.clone();
            let current = (|| -> Result<Checkpoint> {
                let metadata = self.scoped_recovery_metadata(&doc)?;
                Ok(Checkpoint {
                    publication: metadata.revision(),
                    metadata: metadata.metadata_digest()?,
                    root: root_checkpoint(&AccountRootState::load(&root_dir)?)?,
                })
            })();
            match current {
                Ok(current) if current == checkpoint => {
                    #[cfg(windows)]
                    if let Some(Job { profile, account, claim, outcome: Outcome::Complete(completed), .. }) =
                        &mut self.scoped_recovery
                        && let Some((package, witnesses)) = &completed.proof
                    {
                        if crate::account_recovery::verified_current_kit(profile, account, *claim, package, witnesses).is_ok() {
                            completed.proof = None;
                        } else {
                            outcome["state"] = json!("currentness_unconfirmed");
                            outcome["problem"] = json!("Не удалось сохранить подтверждение проверки в этом профиле");
                        }
                    }
                }
                Ok(_) => outcome["state"] = json!("historical"),
                Err(_) => outcome["state"] = json!("currentness_unconfirmed"),
            }
        }
        Ok(outcome)
    }
}
