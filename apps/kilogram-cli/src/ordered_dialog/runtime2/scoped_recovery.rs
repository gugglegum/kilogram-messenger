//! Account-wide recovery I/O runs on the existing bounded file worker. The
//! private metadata never leaves the owner except in the sealed package.
use super::{owner::Owner2, *};
use kilogram_identity::{AccountRootState, DeviceCertificate};
use kilogram_runtime_ipc::account3::Profile3Document;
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
    Pending(tokio::sync::oneshot::Receiver<Result<Json>>),
    Complete(Json),
}

impl Owner2 {
    fn scoped_recovery_metadata(&mut self) -> Result<kilogram_state::ScopedRecoveryCompanion> {
        let mut rooms = Vec::new();
        for record in self.repository.group_records()? {
            if let Some(identity) = self.scoped_room_for(&record)? {
                rooms.push(identity.recovery_descriptor(&record)?);
            }
        }
        Ok(self.repository.scoped_recovery_companion()?.with_room_descriptors(rooms)?)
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
        let metadata = self.scoped_recovery_metadata()?;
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
                        return Ok(json!({"state":"package_saved_witness_unconfirmed","revision":files.revision,"problem":error.to_string()}));
                    }
                    Ok(json!({"state":"saved","revision":files.revision}))
                }
                Operation::Verify { package, witness } => {
                    ensure!(package != witness && package.is_absolute() && witness.is_absolute(), "Выберите комплект и отдельное подтверждение");
                    let read = |path| kilogram_first_dialog::model::read(path, kilogram_state::SCOPED_BUNDLE_CAP);
                    let package = read(&package)?;
                    let witness = read(&witness)?;
                    let verified = kilogram_state::ScopedRecoveryFiles::verify(&package, &witness, None, &request.passphrase)?;
                    verified.verify_live(&root, &metadata)?;
                    let scopes = verified.fingerprint_summary(&root)?.into_iter().map(|value| hex(&value)).collect::<Vec<_>>();
                    Ok(json!({"state":"verified","revision":metadata.revision(),"scopes":scopes}))
                }
            }
        })?;
        self.scoped_recovery = Some(Job { id, intent, verification, checkpoint, root_dir, outcome: Outcome::Pending(result) });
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
                    json!({"state":state,"problem":error.to_string()})
                }
                Err(TryRecvError::Empty) => return Ok(json!({"state":"pending"})),
                Err(TryRecvError::Closed) => json!({"state":"unknown"}),
            };
            job.outcome = Outcome::Complete(value);
        }
        let Outcome::Complete(outcome) = &job.outcome else { unreachable!() };
        let mut outcome = outcome.clone();
        let checkpoint = job.checkpoint;
        if matches!(outcome["state"].as_str(), Some("verified" | "saved")) {
            let root_dir = job.root_dir.clone();
            let current = (|| -> Result<Checkpoint> {
                let metadata = self.scoped_recovery_metadata()?;
                Ok(Checkpoint {
                    publication: metadata.revision(),
                    metadata: metadata.metadata_digest()?,
                    root: root_checkpoint(&AccountRootState::load(&root_dir)?)?,
                })
            })();
            match current {
                Ok(current) if current == checkpoint => {}
                Ok(_) => outcome["state"] = json!("historical"),
                Err(_) => outcome["state"] = json!("currentness_unconfirmed"),
            }
        }
        Ok(outcome)
    }
}
