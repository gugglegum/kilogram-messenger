//! Actual v2 GUI-created accounts, retained Profile/Runtime ownership and DPAPI
//! conversion. The old Accepted/Conflict phases below are format fixtures; they
//! are explicitly not claims of runtime queue delivery.
use super::*;
use crate::{
    account::Profile,
    composer::{self, Service},
    connection::account::AccountSession,
};
use std::{fs, path::PathBuf, sync::atomic::AtomicBool};

fn loaded_pairs(client: &Client3) -> Result<(Value, Vec<crate::account::PairRecord>)> {
    let catalogue = client.blocking(json!({"op":"catalogue"}))?;
    let pairs = catalogue["pairs"]
        .as_array()
        .context("Catalogue")?
        .iter()
        .map(|p| -> Result<_> {
            Ok(serde_json::from_slice(&client.blocking_pair(
                p["relationship"].as_str().context("Relationship")?,
            )?)?)
        })
        .collect::<Result<_>>()?;
    Ok((catalogue, pairs))
}
#[test]
fn protected_draft_v2_actual_intent_import_and_initializing_reopen_boundaries() -> Result<()> {
    let first = PathBuf::from(
        std::env::var_os("KILOGRAM_DRAFT_V2_PROFILE")
            .context("Explicit completed old-image GUI profile required")?,
    )
    .canonicalize()?;
    let own = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../.tmp/usable-peer-chat")
        .canonicalize()?;
    let relative = first.strip_prefix(&own)?;
    ensure!(
        relative
            .components()
            .next()
            .is_some_and(|c| c.as_os_str().to_string_lossy().starts_with("gui-public-"))
            && first.ends_with("A/profile"),
        "Own old-image fixture only"
    );
    let second = first
        .parent()
        .and_then(|p| p.parent())
        .context("Fixture")?
        .join("B/profile")
        .canonicalize()?;
    let images = PathBuf::from(
        std::env::var_os("KILOGRAM_CS_TEST_IMAGE_ROOT").context("Explicit stable images")?,
    );
    let mut reports = Vec::new();
    for (index, home) in [first, second].into_iter().enumerate() {
        let mut profile = Profile::acquire(&home)?;
        ensure!(
            profile.header.version == 2 && profile.header.composer.is_none(),
            "Unconverted exact v2 fixture"
        );
        let doc: Profile3Document =
            serde_json::from_slice(&fs::read(home.join("account-connection/profile.json"))?)?;
        ensure!(
            doc.home == home && doc.public == profile.ready()?,
            "Exact original account"
        );
        let mut session = AccountSession::start(
            doc.clone(),
            &images.join("kilogram-cli.exe"),
            Arc::new(AtomicBool::new(false)),
        )?;
        let result = (|| -> Result<_> {
            let client = session.client.clone().context("IPC")?;
            let (catalogue, pairs) = loaded_pairs(&client)?;
            let pair = pairs.first().context("Real GUI contact")?;
            let mut phase_receipts = Vec::new();
            let mut source = None;
            if index == 0 {
                let store = crate::account::RuntimePairStore::new(
                    client.clone(),
                    doc.clone(),
                    pair.relationship.clone(),
                )?;
                let setup = Setup::scoped(
                    pair.home.clone(),
                    pair.record.clone(),
                    &profile.ownership,
                    store,
                )?;
                let projection = Profile2Document {
                    version: 2,
                    profile_mode: "ordered-dialog-v2".into(),
                    state_dir: doc.public.state_dir.clone(),
                    account: doc.public.account_id.to_string(),
                    claim: doc.public.claim.clone(),
                    device: doc.public.device_id.to_string(),
                    contexts: pair.record.contexts.clone(),
                    enabled: vec![0, 1],
                    ipc_file: doc.ipc_file.clone(),
                    locator_directory: doc.locator_directory.clone(),
                    route: doc.route.clone(),
                    lan_discovery: LanDiscovery2::default(),
                    logical_quota: None,
                    physical_quota: None,
                };
                let legacy = crate::send_intent::Store::new(&setup, &projection)?;
                let mut intent = legacy.prepare(
                    0,
                    composer::token()?,
                    Zeroizing::new("legacy-import-immutable-body".into()),
                )?;
                for phase in [
                    crate::send_intent::Phase::Prepared,
                    crate::send_intent::Phase::Accepted { queue_sequence: 7 },
                    crate::send_intent::Phase::Conflict,
                ] {
                    legacy.transition(&mut intent, phase)?;
                    let (_, imported) = composer::conversion_sources(&pairs)?;
                    let got = imported
                        .get(&pair.relationship)
                        .context("Imported original")?;
                    ensure!(
                        got.request == intent.request
                            && got.text == intent.text
                            && got.phase == phase
                            && got.capture.is_none()
                            && got.version == 2,
                        "Exact old phase/body/request import"
                    );
                    phase_receipts.push(json!({"request":artifact::hex(&intent.request),"prepared":phase==crate::send_intent::Phase::Prepared,"accepted":matches!(phase,crate::send_intent::Phase::Accepted{..}),"conflict":phase==crate::send_intent::Phase::Conflict,"queue_phase_modelled":true}));
                }
                let path = pair.home.join("pending-send/intent.dpapi");
                source = Some((path.clone(), fs::read(path)?));
            }
            let (sources, originals) = composer::conversion_sources(&pairs)?;
            let descriptor = composer::Descriptor {
                format: 1,
                epoch: composer::token()?,
                ready: false,
                sources,
            };
            let mut fence = profile.header.clone();
            fence.version = 3;
            fence.composer = Some(descriptor.clone());
            profile.persist(fence)?;
            ensure!(
                crate::model::Setup::account_ownership(&home).is_err(),
                "Conversion released actual profile lock"
            );
            // First account stops after fence/no final. The second stops after
            // actual final publication/before Ready, not a mocked write ACK.
            if index == 1 {
                let binding = composer::ProfileBinding {
                    local_id: profile.header.local_id.clone(),
                    home: home.clone(),
                    workspace: profile.header.workspace.clone(),
                    account: doc.public.account_id.to_string(),
                    device: doc.public.device_id.to_string(),
                    claim: doc.public.claim.clone(),
                    incarnation: catalogue["incarnation"]
                        .as_str()
                        .context("Incarnation")?
                        .into(),
                };
                composer::initialize(binding, &descriptor, originals)?;
            }
            Ok((
                source,
                phase_receipts,
                descriptor,
                catalogue["incarnation"]
                    .as_str()
                    .context("Incarnation")?
                    .to_owned(),
                pairs,
            ))
        })();
        let stop = session.finish();
        ensure!(
            stop.graceful && !stop.forced && stop.reaped && stop.eof,
            "Old scope ordinary closure {stop:?}"
        );
        let (source, phases, descriptor, incarnation, pairs) = result?;
        drop(profile);
        let mut reopened = Profile::acquire(&home)?;
        ensure!(
            reopened.header.version == 3 && reopened.header.composer.as_ref() == Some(&descriptor),
            "Exact initializing fence after reopen"
        );
        let (binding, ready) = reopened.prepare_composer(incarnation, &pairs)?;
        ensure!(
            ready.ready && ready.epoch == descriptor.epoch && ready.sources == descriptor.sources,
            "Reopen initialization changed binding"
        );
        let mut service = Service::start(
            Ok((binding, ready)),
            reopened.ownership.clone(),
            Arc::new(|| {}),
        )?;
        service.handle.flush()?;
        if let Some((path, bytes)) = source {
            ensure!(fs::read(path)? == bytes, "Legacy source changed/cleaned");
        }
        service.finish()?;
        ensure!(service.joined, "Composer writer not joined");
        reports.push(json!({"home":home,"passed":true,"old_profile_version":2,"new_profile_version":3,"reopen_after":if index==0{"fence-before-final"}else{"final-before-ready"},"phases":phases,"canonical_identity_unchanged":reopened.ready()?==doc.public,"old_source_preserved":true,"composer_joined":service.joined}));
    }
    let evidence = PathBuf::from(
        std::env::var_os("KILOGRAM_DRAFT_TEST_EVIDENCE").context("Explicit evidence")?,
    );
    fs::write(
        evidence.join("actual-v2-conversion.json"),
        serde_json::to_vec_pretty(&reports)?,
    )?;
    Ok(())
}
