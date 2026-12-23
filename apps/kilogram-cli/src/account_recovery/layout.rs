//! Offline preparation of an empty recovered catalogue under the profile lease.
use anyhow::{Result, ensure};
use kilogram_first_dialog::{account::Profile, composer::Service};
use kilogram_state::{StateDirectoryLock, indexed_dialog as db};
use std::sync::Arc;

pub(super) fn initialize(
    profile: &mut Profile,
    publication: u64,
    retained: Option<&kilogram_state::ScopedRecoveryCompanion>,
) -> Result<()> {
    let owner = profile.ready()?;
    let mut repo = db::RuntimeRepository::open(
        StateDirectoryLock::acquire(&owner.state_dir)?,
        db::ExpectedOwner {
            account: *owner.account_id.as_bytes(),
            claim: kilogram_bootstrap_contract::parse_ordered2_id(&owner.claim)?,
        },
        db::Config::default(),
    )?;
    let account = repo.account_profile()?;
    ensure!(
        account.relationships.is_empty() && repo.context_ids()?.is_empty(),
        "Recovery catalogue is not empty"
    );
    let composer = profile.prepare_composer(hex(account.incarnation), &[])?;
    let mut service = Service::start(Ok(composer), profile.ownership.clone(), Arc::new(|| {}))?;
    let operation = (|| {
        let layout = repo.attachment_layout()?;
        let pending = match profile.header.attachments.clone() {
            Some(pending) => pending,
            None => {
                ensure!(
                    layout.upgrade.is_none(),
                    "Missing recovery attachment fence"
                );
                profile.begin_attachments(layout.generation, hex(layout.digest))?
            }
        };
        let upgrade = db::AttachmentUpgrade {
            source_generation: pending.source_generation,
            source_digest: id(&pending.source_digest)?,
            token: id(&pending.token)?,
        };
        if !pending.ready && layout.upgrade.is_none() {
            repo.account_commit(
                upgrade.source_generation,
                upgrade.token,
                db::AccountOperation::InitializeAttachments(upgrade.clone()),
                &mut || Ok(()),
            )?;
        }
        ensure!(
            repo.attachment_layout()?.upgrade == Some(upgrade),
            "Recovery attachment readback"
        );
        if !pending.ready {
            profile.finish_attachments(&pending)?;
        }

        macro_rules! layout {
            ($field:ident, $read:ident, $begin:ident, $finish:ident, $operation:expr, $prepare:expr) => {{
                let layout = repo.$read()?;
                let pending = match profile.header.$field.clone() {
                    Some(pending) => pending,
                    None => {
                        ensure!(layout.upgrade.is_none(), "Missing recovery layout fence");
                        profile.$begin(layout.generation, hex(layout.digest))?
                    }
                };
                let upgrade = db::groups::GroupsUpgrade {
                    source_generation: pending.source_generation,
                    source_digest: id(&pending.source_digest)?,
                    token: id(&pending.token)?,
                };
                if !pending.ready && layout.upgrade.is_none() {
                    repo.account_commit(
                        upgrade.source_generation,
                        upgrade.token,
                        ($operation)(upgrade.clone()),
                        &mut || Ok(()),
                    )?;
                }
                ensure!(
                    repo.$read()?.upgrade == Some(upgrade),
                    "Recovery layout readback"
                );
                ($prepare)(pending.token.clone())?;
                if !pending.ready {
                    profile.$finish(&pending)?;
                }
            }};
        }
        let composer = &service.handle;
        let no_composer_change = |_: String| -> Result<()> { Ok(()) };
        use db::AccountOperation::*;
        layout!(
            groups,
            groups_layout,
            begin_groups,
            finish_groups,
            InitializeGroups,
            |token| composer.initialize_groups(token)
        );
        layout!(
            group_files,
            group_files_layout,
            begin_group_files,
            finish_group_files,
            InitializeGroupFiles,
            no_composer_change
        );
        layout!(
            channels,
            channels_layout,
            begin_channels,
            finish_channels,
            InitializeChannels,
            no_composer_change
        );
        layout!(
            revisions,
            revisions_layout,
            begin_revisions,
            finish_revisions,
            InitializeRevisions,
            |token| composer.initialize_revisions(token)
        );
        layout!(
            scoped_identity,
            scoped_identity_layout,
            begin_scoped_identity,
            finish_scoped_identity,
            |upgrade| InitializeRecoveredScopedIdentity {
                upgrade,
                publication
            },
            no_composer_change
        );
        layout!(
            reading,
            reading_layout,
            begin_reading,
            finish_reading,
            InitializeReading,
            no_composer_change
        );
        layout!(
            replies,
            replies_layout,
            begin_replies,
            finish_replies,
            InitializeReplies,
            no_composer_change
        );
        layout!(
            reactions,
            reactions_layout,
            begin_reactions,
            finish_reactions,
            InitializeReactions,
            no_composer_change
        );
        layout!(
            forwarding,
            forwarding_layout,
            begin_forwarding,
            finish_forwarding,
            InitializeForwarding,
            no_composer_change
        );
        layout!(
            notifications,
            notifications_layout,
            begin_notifications,
            finish_notifications,
            InitializeNotifications,
            no_composer_change
        );
        composer.flush()?;
        ensure!(
            composer
                .snapshot()
                .is_some_and(|s| s.available && !s.loading && s.problem.is_none()),
            "Recovery composer readback"
        );
        let companion = repo.scoped_recovery_companion()?;
        ensure!(
            companion.revision() == publication
                && companion.descriptors().is_empty()
                && repo.group_records()?.is_empty()
                && repo.attachment_copies()?.is_empty(),
            "Recovery empty layout readback"
        );
        if let Some(retained) = retained {
            let layout = repo.recovery_continuity_layout()?;
            let pending = match profile.header.recovery_continuity.clone() {
                Some(header) => header,
                None => {
                    ensure!(layout.upgrade.is_none(), "Сохранённая граница восстановления отсутствует");
                    profile.begin_recovery_continuity(layout.generation, hex(layout.digest))?
                }
            };
            let marker = db::groups::GroupsUpgrade {
                source_generation: pending.source_generation,
                source_digest: id(&pending.source_digest)?,
                token: id(&pending.token)?,
            };
            if repo.recovered_metadata()?.is_none() {
                ensure!(!pending.ready && layout.upgrade.is_none(), "Сохранённая подготовка каталога изменилась");
                repo.account_commit(
                    pending.source_generation,
                    marker.token,
                    InitializeRecoveryCatalogue { marker: marker.clone(), metadata: Box::new(retained.clone()) },
                    &mut || Ok(()),
                )?;
            }
            ensure!(
                repo.recovered_metadata()?.as_ref() == Some(retained)
                    && repo.recovery_continuity_layout()?.upgrade.as_ref() == Some(&marker),
                "Сохранённый каталог принадлежит другой публикации"
            );
            if !pending.ready {
                profile.finish_recovery_continuity(&pending)?;
            }
        } else {
            ensure!(repo.recovered_metadata()?.is_none(), "Профиль подготовлен из другого комплекта");
        }
        Ok(())
    })();
    let stopped = service.finish();
    operation.and(stopped)
}

fn id(value: &str) -> Result<[u8; 32]> {
    Ok(kilogram_bootstrap_contract::parse_ordered2_id(value)?)
}

fn hex(value: [u8; 32]) -> String {
    value.iter().map(|byte| format!("{byte:02x}")).collect()
}
