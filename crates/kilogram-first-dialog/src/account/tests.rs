use super::*;

#[test]
fn multi_contact_approval_actual_commit_lost_reply_and_exact_readback() -> Result<()> {
    use kilogram_runtime_ipc::{
        account3::Profile3Document,
        ordered2::{ProfileRoute2, ProfileRoutePolicy2},
    };
    use serde_json::json;
    use std::sync::atomic::AtomicBool;
    let images = PathBuf::from(
        std::env::var_os("KILOGRAM_CS_TEST_IMAGE_ROOT").context("Explicit product images")?,
    );
    let base = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../.tmp/usable-peer-chat/native-approval-readback");
    std::fs::create_dir_all(&base)?;
    let dir = tempfile::Builder::new()
        .prefix("actual-cas-")
        .tempdir_in(base)?;
    let mut profiles = Vec::new();
    for label in ["A", "B"] {
        let mut p = Profile::acquire(&dir.path().join(label))?;
        let output = crate::helper::run_account(
            &images.join("kilogram-bootstrap.exe"),
            &p.header.workspace,
            &p.header.local_id,
            Arc::new(AtomicBool::new(false)),
        )?;
        p.accept(output)?;
        p.acknowledge()?;
        profiles.push(p);
    }
    let p = &profiles[0];
    let own = p.ready()?.clone();
    let remote = profiles[1].ready()?;
    let peer = artifact::Identity::new(
        &model::read(&remote.credential_file, 16 * 1024)?,
        &model::read(&remote.authority_file, 16 * 1024)?,
    )?;
    let doc = Profile3Document {
        version: 3,
        profile_mode: ACCOUNT_BOOTSTRAP_MODE.into(),
        home: p.home.clone(),
        public: own.clone(),
        ipc_file: p.home.join("account-connection/ipc.json"),
        locator_directory: p.home.join("account-connection/locators"),
        route: ProfileRoute2 {
            policy: ProfileRoutePolicy2::Auto,
            bind: Some("0.0.0.0:0".parse()?),
            relay: Some("https://relay.example/".into()),
            lan_peer_ipv4: None,
        },
    };
    let mut session = crate::connection::account::AccountSession::start(
        doc.clone(),
        &images.join("kilogram-cli.exe"),
        Arc::new(AtomicBool::new(false)),
    )?;
    let result = (|| -> Result<()> {
        let client = session.client.clone().context("IPC")?;
        let contexts = [artifact::id()?, artifact::id()?];
        let invitation = artifact::id()?;
        let id = relationship(&invitation, &contexts)?;
        let pair = PairRecord {
            version: 1,
            relationship: id.clone(),
            label: "Readback".into(),
            home: p.home.join("contacts").join(&id),
            approved: false,
            // Opaque network bytes for this writer-only fixture. No frontend or transport uses them.
            sealed_network: "00".into(),
            record: Record {
                version: 1,
                local_id: own.claim.clone(),
                invitation,
                contexts: contexts.clone(),
                workspace: own.workspace_dir.clone(),
                peer: Some(peer),
                joined: true,
                acknowledged: true,
                public: Some(own.pair(contexts)?),
                consent: None,
                renewal: None,
                connection: None,
            },
        };
        let generation = client.blocking(json!({"op":"catalogue"}))?["generation"]
            .as_u64()
            .context("Generation")?;
        client.blocking(json!({"op":"register","operation":artifact::id()?,"expected_generation":generation,"pair":pair}))?;
        let store = RuntimePairStore::new(client.clone(), doc.clone(), id)?;
        let failed = store.approve_with(&pair.record, |_| {
            anyhow::bail!("controlled I/O failure BEFORE actual commit")
        });
        ensure!(
            failed.is_err() && !store.load()?.approved,
            "Failed request was adopted"
        );
        let mut binding_refused = None;
        let changed = store.approve_with(&pair.record, |command| {
            let mut next = pair.clone();
            next.sealed_network = "01".into();
            store.save_pair(&pair, &next)?;
            binding_refused = Some(client.blocking(command).is_err());
            anyhow::bail!("controlled different network successor")
        });
        ensure!(
            changed.is_err() && binding_refused == Some(true) && !store.load()?.approved,
            "Different successor adopted as approval"
        );
        let mut expected = store.load()?;
        expected.approved = true;
        let mut replay = None;
        store.approve_with(&pair.record, |command| {
            client.blocking(command.clone())?;
            let generation = client.blocking(json!({"op":"catalogue"}))?["generation"].clone();
            let reply = client.blocking(command)?;
            let after = client.blocking(json!({"op":"catalogue"}))?["generation"].clone();
            replay = Some((reply, generation, after));
            anyhow::bail!("controlled reply loss AFTER actual owner CAS")
        })?;
        let (reply, before, after) = replay.context("Actual replay observations missing")?;
        ensure!(
            reply["already_approved"] == true && before == after,
            "Actual owner approval replay was not idempotent"
        );
        let committed = store.load()?;
        ensure!(
            committed == expected,
            "Lost reply did not reconcile exact canonical successor"
        );
        let mut invoked = false;
        store.approve_with(&pair.record, |_| {
            invoked = true;
            anyhow::bail!("Replay MUST NOT send another approval")
        })?;
        ensure!(!invoked, "Durably approved bridge issued a new request");
        // A stale record cannot transfer a decision to another signed subject.
        let mut old_record = pair.record.clone();
        old_record.invitation = artifact::id()?;
        ensure!(
            store
                .approve_with(&old_record, |_| anyhow::bail!("Must reject before request"))
                .is_err(),
            "Different subject adopted"
        );
        println!(
            "APPROVAL_READBACK_PASS before_commit_failure=unapproved actual_commit_lost_reply=exact_successor durable_replay=no_request stale_record=refused"
        );
        Ok(())
    })();
    let stop = session.finish();
    drop(session);
    ensure!(
        stop.graceful && !stop.forced && stop.reaped && stop.eof,
        "Readback fixture closure {stop:?}"
    );
    result
}

#[test]
fn multi_contact_profile_fence_retains_original_lease_and_reconciles_before_db_conversion()
-> Result<()> {
    let parent = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../.tmp/usable-peer-chat/native-account-fences");
    let [setup, peer] = crate::consent::tests::pair_in(&parent, "same-lock-")?;
    let home = setup.home.clone();
    let original = setup.record.clone();
    let info = AccountBootstrapPublic::from_pair(&setup.ready()?)?;
    let mut repo = crate::consent::tests::repository(&setup)?;
    let generation = repo.generation();
    let before = repo.profile()?;
    drop(repo);
    let pair = PairRecord {
        version: 1,
        relationship: relationship(&original.invitation, &original.contexts)?,
        label: "Прежний собеседник".into(),
        home: home.clone(),
        record: original.clone(),
        approved: true,
        // This fixture tests the public fence/lease, never opens a transport.
        sealed_network: "00".into(),
    };
    let profile = Profile::from_legacy(setup, artifact::id()?, pair.clone(), generation)?;
    let operation = profile
        .header
        .migration
        .as_ref()
        .context("Fence")?
        .operation
        .clone();
    ensure!(
        Profile::acquire(&home).is_err(),
        "Second account owner entered handoff"
    );
    ensure!(
        Setup::open(&home).is_err(),
        "Legacy opener entered retained lock"
    );
    drop(profile); // Simulate exit AFTER the public fence but BEFORE conversion.
    ensure!(
        Setup::open(&home).is_err(),
        "Old writable opener accepted the v2 fence"
    );
    let reopened = Profile::acquire(&home)?;
    let migration = reopened
        .header
        .migration
        .as_ref()
        .context("Lost conversion intent")?;
    ensure!(
        migration.operation == operation
            && migration.old == original
            && migration.pair == pair
            && migration.generation == generation
            && reopened.header.public.as_ref() == Some(&info),
        "Reopen replaced original conversion subject/operation"
    );
    let mut repo = db_repository(&info)?;
    ensure!(
        !repo.is_contacts()
            && repo.generation() == generation
            && repo.profile()?.contexts == before.contexts,
        "Fence changed the legacy DB"
    );
    drop(repo);
    drop(reopened);
    drop(peer);
    println!(
        "MULTI_CONTACT_PROFILE_FENCE same_lease=true precommit_reopen=exact old_writable_open=refused original_DB=unchanged"
    );
    Ok(())
}

fn db_repository(
    info: &AccountBootstrapPublic,
) -> Result<kilogram_state::indexed_dialog::RuntimeRepository> {
    use kilogram_state::{StateDirectoryLock, indexed_dialog as db};
    Ok(db::RuntimeRepository::open(
        StateDirectoryLock::acquire(&info.state_dir)?,
        db::ExpectedOwner {
            account: *info.account_id.as_bytes(),
            claim: kilogram_runtime_ipc::ordered2::id(&info.claim)?,
        },
        db::Config::default(),
    )?)
}

#[test]
fn message_revisions_startup_resumes_the_exact_pending_token() -> Result<()> {
    use crate::{composer::Service, connection::account::AccountSession};
    use kilogram_runtime_ipc::{
        account3::{Client3, Profile3Document},
        ordered2::{ProfileRoute2, ProfileRoutePolicy2},
    };
    use serde_json::{Value, json};
    use std::sync::atomic::AtomicBool;

    let images = PathBuf::from(
        std::env::var_os("KILOGRAM_CS_TEST_IMAGE_ROOT").context("Explicit product images")?,
    );
    let parent = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../.tmp/usable-peer-chat/native-revisions-startup");
    std::fs::create_dir_all(&parent)?;
    let dir = tempfile::Builder::new().prefix("pending-").tempdir_in(parent)?;
    let home = dir.path().join("profile");
    let mut profile = Profile::acquire(&home)?;
    let home = profile.home.clone();
    let output = crate::helper::run_account(
        &images.join("kilogram-bootstrap.exe"),
        &profile.header.workspace,
        &profile.header.local_id,
        Arc::new(AtomicBool::new(false)),
    )?;
    profile.accept(output)?;
    profile.acknowledge()?;
    let doc = Profile3Document {
        version: 3,
        profile_mode: ACCOUNT_BOOTSTRAP_MODE.into(),
        home: profile.home.clone(),
        public: profile.ready()?,
        ipc_file: home.join("account-connection/ipc.json"),
        locator_directory: home.join("account-connection/locators"),
        route: ProfileRoute2 {
            policy: ProfileRoutePolicy2::Auto,
            bind: Some("0.0.0.0:0".parse()?),
            relay: Some("https://relay.example/".into()),
            lan_peer_ipv4: None,
        },
    };
    let with_owner = |run: &mut dyn FnMut(&mut Profile, &Client3) -> Result<()>| -> Result<()> {
        let mut profile = Profile::acquire(&home)?;
        let mut session = AccountSession::start(
            doc.clone(), &images.join("kilogram-cli.exe"), Arc::new(AtomicBool::new(false)),
        )?;
        let result = session.client.clone().context("IPC").and_then(|client| run(&mut profile, &client));
        let stop = session.finish();
        ensure!(stop.graceful && !stop.forced && stop.reaped && stop.eof, "Startup fixture closure {stop:?}");
        result
    };
    drop(profile);

    let source = |layout: &Value| -> Result<(u64, String)> {
        Ok((layout["generation"].as_u64().context("Layout generation")?,
            layout["digest"].as_str().context("Layout digest")?.to_owned()))
    };
    let mut captured = None;
    with_owner(&mut |profile, client| {
        let inc = client.blocking(json!({"op":"catalogue"}))?["incarnation"]
            .as_str().context("Incarnation")?.to_owned();
        let input = profile.prepare_composer(inc, &[])?;
        let mut drafts = Service::start(Ok(input), profile.ownership.clone(), Arc::new(|| {}))?;
        let result = (|| -> Result<()> {
            let (g, d) = source(&client.blocking(json!({"op":"attachment-layout"}))?)?;
            let mark = profile.begin_attachments(g, d)?;
            client.blocking(json!({"op":"initialize-attachments","token":mark.token}))?;
            profile.finish_attachments(&mark)?;
            let (g, d) = source(&client.blocking(json!({"op":"groups-layout"}))?)?;
            let mark = profile.begin_groups(g, d)?;
            drafts.handle.initialize_groups(mark.token.clone())?;
            client.blocking(json!({"op":"initialize-groups","token":mark.token}))?;
            profile.finish_groups(&mark)?;
            let (g, d) = source(&client.blocking(json!({"op":"group-files-layout"}))?)?;
            let mark = profile.begin_group_files(g, d)?;
            client.blocking(json!({"op":"initialize-group-files","token":mark.token}))?;
            profile.finish_group_files(&mark)?;
            let (g, d) = source(&client.blocking(json!({"op":"channels-layout"}))?)?;
            let mark = profile.begin_channels(g, d)?;
            client.blocking(json!({"op":"initialize-channels","token":mark.token}))?;
            profile.finish_channels(&mark)?;
            let (g, d) = source(&client.blocking(json!({"op":"revisions-layout"}))?)?;
            let pending = profile.begin_revisions(g, d)?;
            ensure!(!pending.ready && profile.header.version == 8);
            ensure!(client.blocking(json!({"op":"network-start"})).is_err());
            let unchanged = client.blocking(json!({"op":"revisions-layout"}))?;
            ensure!(source(&unchanged)?.0 == g && unchanged["upgrade"].is_null());
            captured = Some(pending);
            Ok(())
        })();
        let joined = drafts.finish();
        result.and(joined)
    })?;
    let pending = captured.context("First Pending marker")?;
    let mut committed = None;
    with_owner(&mut |profile, client| {
        ensure!(profile.header.revisions.as_ref() == Some(&pending));
        let invalid = artifact::id()?;
        ensure!(client.blocking(json!({"op":"initialize-revisions","token":invalid})).is_err());
        let layout = client.blocking(json!({"op":"initialize-revisions","token":pending.token}))?;
        ensure!(layout["upgrade"]["token"] == pending.token);
        ensure!(client.blocking(json!({"op":"network-start"})).is_err());
        let catalogue = client.blocking(json!({"op":"catalogue"}))?;
        ensure!(catalogue["network_requested"] == false && catalogue["network_ready"] == false);
        committed = Some(layout);
        Ok(())
    })?;
    let committed = committed.context("Vault initialization result")?;
    with_owner(&mut |profile, client| {
        ensure!(profile.header.revisions.as_ref() == Some(&pending));
        let before = client.blocking(json!({"op":"revisions-layout"}))?;
        ensure!(before["upgrade"] == committed["upgrade"]);
        let layout = client.blocking(json!({"op":"initialize-revisions","token":pending.token}))?;
        ensure!(layout == before, "Same token changed Vault generation or layout");
        let inc = client.blocking(json!({"op":"catalogue"}))?["incarnation"]
            .as_str().context("Incarnation")?.to_owned();
        let input = profile.prepare_composer(inc, &[])?;
        let mut drafts = Service::start(Ok(input), profile.ownership.clone(), Arc::new(|| {}))?;
        let result = drafts.handle.initialize_revisions(pending.token.clone())
            .and_then(|()| profile.finish_revisions(&pending));
        let joined = drafts.finish();
        result.and(joined)?;
        let mut ready = pending.clone();
        ready.ready = true;
        ensure!(Profile::read_header(&home)?.revisions == Some(ready));
        Ok(())
    })?;
    println!("MESSAGE_REVISIONS_STARTUP before_vault_pending=true after_vault_pending=true network_refused=true exact_token=true unchanged_generation_on_replay=true ready=true ordinary_join=true");
    Ok(())
}
