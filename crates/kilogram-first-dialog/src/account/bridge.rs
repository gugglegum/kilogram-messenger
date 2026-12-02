use super::*;
use kilogram_runtime_ipc::account3::{Client3, Profile3Document};
use serde_json::{Value, json};

/// A fixed relationship view of the existing authenticated owner. No lease,
/// keys, child process, prompt state or mutable selection lives here.
pub struct RuntimePairStore {
    pub client: Client3,
    pub profile: Profile3Document,
    pub relationship: String,
}
fn hash(raw: &[u8]) -> String {
    blake3::hash(raw).to_hex().to_string()
}
impl RuntimePairStore {
    pub fn new(
        client: Client3,
        profile: Profile3Document,
        relationship: String,
    ) -> Result<Arc<Self>> {
        artifact::canonical_id(&relationship)?;
        profile.validate()?;
        let store = Arc::new(Self {
            client,
            profile,
            relationship,
        });
        store.load()?;
        Ok(store)
    }
    pub fn load(&self) -> Result<PairRecord> {
        let raw = self.client.blocking_pair(&self.relationship)?;
        let pair: PairRecord = serde_json::from_slice(&raw)?;
        pair.validate(&self.profile.home, &self.profile.public)?;
        ensure!(
            pair.relationship == self.relationship,
            "Scoped contact response"
        );
        Ok(pair)
    }
    pub fn save_pair(&self, old: &PairRecord, next: &PairRecord) -> Result<()> {
        old.validate(&self.profile.home, &self.profile.public)?;
        next.validate(&self.profile.home, &self.profile.public)?;
        let operation = artifact::id()?;
        let command = json!({"op":"save","operation":operation,"expected_hash":hash(&serde_json::to_vec(old)?),"pair":next});
        match self.client.blocking(command) {
            Ok(_) => Ok(()),
            Err(primary) => {
                // Same descriptor/relationship readback, never a new operation after
                // an uncertain CAS. Exact actual successor proves a lost reply.
                match self.load() {
                    Ok(actual) if actual == *next => Ok(()),
                    Ok(_) => Err(primary
                        .context("Contact update not reconciled; original operation preserved")),
                    Err(check) => {
                        Err(primary.context(format!("Contact readback failed: {check:#}")))
                    }
                }
            }
        }
    }
    pub fn approve(&self, record: &Record) -> Result<()> {
        self.approve_with(record, |command| self.client.blocking(command))
    }
    pub(super) fn approve_with(
        &self,
        record: &Record,
        issue: impl FnOnce(Value) -> Result<Value>,
    ) -> Result<()> {
        let old = self.load()?;
        ensure!(old.record == *record, "Approval record changed");
        if old.approved {
            return Ok(());
        }
        let response = issue(
            json!({"op":"approve","relationship":self.relationship,"record_hash":hash(&serde_json::to_vec(record)?),"expected_hash":hash(&serde_json::to_vec(&old)?)}),
        );
        let mut expected = old;
        expected.approved = true;
        // Even a lost response cannot transfer this decision to another record
        // or network binding. Only this exact canonical successor proves commit.
        match self.load() {
            Ok(actual) if actual == expected => Ok(()),
            Ok(_) => Err(response
                .err()
                .unwrap_or_else(|| anyhow::anyhow!("Approval commit not observed"))),
            Err(check) => Err(response
                .err()
                .unwrap_or_else(|| anyhow::anyhow!("Approval readback failed"))
                .context(format!("Approval readback: {check:#}"))),
        }
    }
    pub fn save_network(&self, record: &Record, sealed: String) -> Result<()> {
        let old = self.load()?;
        ensure!(old.record == *record, "Network contact record changed");
        let mut next = old.clone();
        next.sealed_network = sealed;
        self.save_pair(&old, &next)
    }
}
impl PairStore for RuntimePairStore {
    fn check(&self, record: &Record) -> Result<()> {
        ensure!(
            self.load()?.record == *record,
            "Canonical contact changed; reload before action"
        );
        Ok(())
    }
    fn validate(&self, record: &Record) -> Result<()> {
        let mut pair = self.load()?;
        pair.record = record.clone();
        pair.validate(&self.profile.home, &self.profile.public)
    }
    fn compare_exchange(&self, old: &Record, next: &Record) -> Result<()> {
        let pair = self.load()?;
        ensure!(pair.record == *old, "Contact Record CAS conflict");
        let mut changed = pair.clone();
        changed.record = next.clone();
        self.save_pair(&pair, &changed)
    }
    fn ready(&self, record: &Record) -> Result<Ordered2BootstrapPublic> {
        self.check(record)?;
        verify_receipt(&self.profile.public)?;
        self.profile.public.pair(record.contexts.clone())
    }
    fn begin_install(&self, record: &Record) -> Result<()> {
        self.check(record)?;
        self.client.blocking(json!({"op":"begin-install","relationship":self.relationship,"record_hash":hash(&serde_json::to_vec(record)?)}))?;
        Ok(())
    }
    fn install(&self, record: &Record, raw: &[u8]) -> Result<()> {
        self.check(record)?;
        let reference = record
            .consent
            .as_ref()
            .and_then(|c| c.final_artifact.as_ref())
            .context("Final consent reference")?;
        let pair = self.load()?;
        let bytes = model::read(
            &pair.home.join("consent").join(&reference.name),
            artifact::FILE_CAP,
        )?;
        ensure!(hash(&bytes) == reference.digest, "Final file changed");
        let envelope = crate::consent_artifact::Envelope::decode(&bytes)?;
        ensure!(
            envelope.payloads()?.iter().any(|b| b == raw),
            "Initial install payload mismatch"
        );
        self.client.blocking(json!({"op":"install","relationship":self.relationship,"record_hash":hash(&serde_json::to_vec(record)?)}))?;
        Ok(())
    }
    fn continuity(
        &self,
        record: &Record,
        action: &str,
        packet: Option<&crate::renewal_wire::Packet>,
        extra: &[std::ffi::OsString],
    ) -> Result<Value> {
        self.check(record)?;
        let mut slot = 0;
        let mut cursor = None;
        let mut expected = None;
        let mut i = 0;
        while i < extra.len() {
            let option = extra[i].to_str().context("Continuity option encoding")?;
            i += 1;
            match option {
                "--slot" => {
                    slot = extra
                        .get(i)
                        .and_then(|s| s.to_str())
                        .context("History slot")?
                        .parse::<u8>()?;
                    i += 1;
                }
                "--cursor" => {
                    cursor = Some(
                        extra
                            .get(i)
                            .and_then(|s| s.to_str())
                            .context("History cursor")?
                            .to_owned(),
                    );
                    i += 1;
                }
                "--expected-current" => {
                    expected = Some([
                        extra
                            .get(i)
                            .and_then(|s| s.to_str())
                            .context("Predecessor0")?
                            .to_owned(),
                        extra
                            .get(i + 1)
                            .and_then(|s| s.to_str())
                            .context("Predecessor1")?
                            .to_owned(),
                    ]);
                    i += 2;
                }
                _ => anyhow::bail!("Unsupported scoped continuity option"),
            }
        }
        self.client.blocking(json!({"op":"continuity","relationship":self.relationship,"record_hash":hash(&serde_json::to_vec(record)?),"action":action,"packet":packet,"slot":slot,"cursor":cursor,"expected_current":expected}))
    }
}
