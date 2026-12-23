//! Operation-local provider. Returning a snapshot does not authorize emitting a frame.
use anyhow::{Context, Result, anyhow, ensure};
use kilogram_identity::DeviceIdentity;
use kilogram_protocol::groups_v1 as group;
use openmls::prelude::*;
use openmls_basic_credential::SignatureKeyPair;
use openmls_rust_crypto::OpenMlsRustCrypto;
use openmls_traits::{OpenMlsProvider, storage::StorageProvider as _};
use serde::{Deserialize, Serialize};
use tls_codec::{Deserialize as TlsDeserialize, Serialize as TlsSerialize};
use zeroize::{Zeroize, Zeroizing};

const SUITE: Ciphersuite = Ciphersuite::MLS_128_DHKEMX25519_AES128GCM_SHA256_Ed25519;
const SCHEME: SignatureScheme = SignatureScheme::ED25519;
const SNAPSHOT_FORMAT: u8 = 1;
const MAX_ENTRIES: usize = 192;
const MAX_STORAGE_KEY: usize = 1024;
const CREDENTIAL_LIMIT: usize = 1024;
mod recovery;
mod conversion;
pub(super) use conversion::{ConversionSeat, ConvertedSeat};
pub(super) use recovery::Replacement;
#[cfg(test)]
mod tests;

#[derive(Serialize, Deserialize)]
struct Snapshot {
    format: u8,
    storage_version: u16,
    group: group::Id,
    rows: group::Limited<StorageRow, MAX_ENTRIES>,
}

#[derive(Serialize, Deserialize)]
struct StorageRow {
    key: group::Limited<u8, MAX_STORAGE_KEY>,
    value: group::Limited<u8, { group::SNAPSHOT_LIMIT }>,
}

impl Drop for StorageRow {
    fn drop(&mut self) {
        std::mem::take(&mut self.value).into_vec().zeroize();
    }
}

pub(super) struct WorkingMls {
    provider: OpenMlsRustCrypto,
    id: group::Id,
    room_identity: Option<super::scoped_rooms::RoomIdentity>,
}

impl WorkingMls {
    pub fn check_commit_frame(transition: &group::Transition) -> Result<()> {
        let frame = input(&transition.commit, group::MAX_CONTROL)?;
        ensure!(
            frame.content_type() == ContentType::Commit
                && frame.group_id().as_slice() == transition.group
                && frame.epoch().as_u64() == transition.parent.epoch,
            "MLS Commit frame scope"
        );
        Ok(())
    }

    pub fn empty(id: group::Id) -> Self {
        Self {
            provider: OpenMlsRustCrypto::default(),
            id,
            room_identity: None,
        }
    }

    pub fn restore(id: group::Id, bytes: &[u8]) -> Result<Self> {
        ensure!(
            !bytes.is_empty() && bytes.len() <= group::SNAPSHOT_LIMIT,
            "MLS snapshot capacity"
        );
        let scoped = super::scoped_rooms::split(bytes)?;
        let raw = scoped.as_ref().map_or(bytes, |(_, encoded)| encoded.as_slice());
        let mut snapshot: Snapshot = postcard::from_bytes(raw)?;
        let canonical = Zeroizing::new(group::encode(&snapshot, group::SNAPSHOT_LIMIT)?);
        ensure!(canonical.as_slice() == raw, "MLS snapshot encoding");
        ensure!(
            snapshot.format == SNAPSHOT_FORMAT
                && snapshot.storage_version == openmls_traits::storage::CURRENT_VERSION
                && snapshot.group == id
                && snapshot.rows.iter().all(|row| !row.key.is_empty())
                && snapshot.rows.windows(2).all(|pair| pair[0]
                    .key
                    .iter()
                    .cmp(pair[1].key.iter())
                    .is_lt()),
            "MLS snapshot scope"
        );
        let mut workspace = Self::empty(id);
        workspace.room_identity = scoped.map(|(identity, _)| identity);
        workspace
            .provider
            .storage()
            .values
            .write()
            .map_err(|_| anyhow!("MLS snapshot lock"))?
            .extend(
                std::mem::take(&mut snapshot.rows)
                    .into_vec()
                    .into_iter()
                    .map(|mut row| {
                        (
                            std::mem::take(&mut row.key).into_vec(),
                            std::mem::take(&mut row.value).into_vec(),
                        )
                    }),
            );
        Ok(workspace)
    }

    pub(super) fn set_scoped_identity(&mut self, identity: super::scoped_rooms::RoomIdentity) -> Result<()> {
        ensure!(identity.local().data.group == self.id && self.room_identity.is_none(), "Scoped MLS identity target changed");
        self.room_identity = Some(identity);
        Ok(())
    }

    pub(super) fn scoped_identity(&self) -> Option<&super::scoped_rooms::RoomIdentity> {
        self.room_identity.as_ref()
    }

    pub(super) fn scoped_identity_mut(&mut self) -> Option<&mut super::scoped_rooms::RoomIdentity> {
        self.room_identity.as_mut()
    }

    pub fn snapshot(&self) -> Result<Zeroizing<Vec<u8>>> {
        let raw = self.storage_snapshot()?;
        if let Some(identity) = &self.room_identity {
            super::scoped_rooms::combine(identity, &raw)
        } else {
            Ok(raw)
        }
    }

    pub(super) fn storage_snapshot(&self) -> Result<Zeroizing<Vec<u8>>> {
        let records = self
            .provider
            .storage()
            .values
            .read()
            .map_err(|_| anyhow!("MLS snapshot lock"))?;
        ensure!(
            records.len() <= MAX_ENTRIES
                && records
                    .keys()
                    .all(|key| !key.is_empty() && key.len() <= MAX_STORAGE_KEY)
                && records
                    .iter()
                    .map(|(key, value)| key.len() + value.len())
                    .sum::<usize>()
                    <= group::SNAPSHOT_LIMIT,
            "MLS snapshot capacity"
        );
        let mut rows: Vec<_> = records
            .iter()
            .map(|(key, value)| {
                Ok::<_, group::Error>(StorageRow {
                    key: group::Limited::new(key.clone())?,
                    value: group::Limited::new(value.clone())?,
                })
            })
            .collect::<Result<_, _>>()?;
        rows.sort_unstable_by(|a, b| a.key.iter().cmp(b.key.iter()));
        Ok(Zeroizing::new(group::encode(
            &Snapshot {
                format: SNAPSHOT_FORMAT,
                storage_version: openmls_traits::storage::CURRENT_VERSION,
                group: self.id,
                rows: group::Limited::new(rows)?,
            },
            group::SNAPSHOT_LIMIT,
        )?))
    }

    fn group(&self) -> Result<MlsGroup> {
        MlsGroup::load(self.provider.storage(), &GroupId::from_slice(&self.id))
            .map_err(|_| anyhow!("MLS stored group invalid"))?
            .context("MLS group absent")
    }

    fn current_head(&self, mls: &MlsGroup) -> Result<group::Head> {
        let context: GroupContext = self
            .provider
            .storage()
            .group_context(mls.group_id())
            .map_err(|_| anyhow!("MLS stored group context"))?
            .context("MLS group context absent")?;
        Ok(head(&context))
    }

    fn signer(&self, leaf: &group::Leaf) -> Result<SignatureKeyPair> {
        ensure!(leaf.group == self.id, "MLS signer group");
        SignatureKeyPair::read(self.provider.storage(), &leaf.signature_key, SCHEME)
            .context("MLS signing key absent")
    }

    #[cfg(test)]
    pub fn create_leaf(
        &self,
        identity: &DeviceIdentity,
        peer: group::Peer,
        member: group::Id,
        invitation: group::Id,
    ) -> Result<group::Signed<group::Leaf>> {
        self.create_leaf_in(identity, peer, member, invitation, group::LEAF)
    }

    pub fn create_leaf_in(
        &self,
        identity: &DeviceIdentity,
        peer: group::Peer,
        member: group::Id,
        invitation: group::Id,
        domain: &[u8],
    ) -> Result<group::Signed<group::Leaf>> {
        ensure!(
            peer.device == *identity.device_id().as_bytes(),
            "MLS local device"
        );
        let signer = SignatureKeyPair::new(SCHEME).map_err(|_| anyhow!("MLS key generation"))?;
        signer
            .store(self.provider.storage())
            .map_err(|_| anyhow!("MLS key storage"))?;
        Ok(group::Signed::new(
            identity,
            domain,
            group::Leaf {
                group: self.id,
                id: member,
                peer,
                invitation,
                signature_key: signer.public().try_into()?,
            },
            CREDENTIAL_LIMIT,
        )?)
    }

    pub fn create(&self, leaf: &group::Signed<group::Leaf>) -> Result<group::Head> {
        let config = MlsGroupCreateConfig::builder()
            .ciphersuite(SUITE)
            .wire_format_policy(PURE_CIPHERTEXT_WIRE_FORMAT_POLICY)
            .use_ratchet_tree_extension(true)
            .max_past_epochs(0)
            .number_of_resumption_psks(0)
            .sender_ratchet_configuration(SenderRatchetConfiguration::new(32, 64))
            .build();
        let mls = MlsGroup::new_with_group_id(
            &self.provider,
            &self.signer(&leaf.data)?,
            &config,
            GroupId::from_slice(&self.id),
            credential(leaf)?,
        )
        .map_err(|_| anyhow!("MLS group creation"))?;
        self.current_head(&mls)
    }

    pub fn key_package(&self, leaf: &group::Signed<group::Leaf>) -> Result<Vec<u8>> {
        let package = KeyPackage::builder()
            .key_package_lifetime(Lifetime::new(group::INVITATION_TTL))
            .build(
                SUITE,
                &self.provider,
                &self.signer(&leaf.data)?,
                credential(leaf)?,
            )
            .map_err(|_| anyhow!("MLS KeyPackage creation"))?;
        tls_encode(package.key_package(), group::MAX_CONTROL)
    }

    pub fn add(
        &self,
        own: &group::Signed<group::Leaf>,
        leaf: &group::Signed<group::Leaf>,
        package: &[u8],
    ) -> Result<(group::Head, Vec<u8>, Vec<u8>)> {
        let package = tls_decode::<KeyPackageIn>(package, group::MAX_CONTROL)?
            .validate(self.provider.crypto(), ProtocolVersion::Mls10)
            .map_err(|_| anyhow!("MLS KeyPackage validation"))?;
        ensure!(
            package.ciphersuite() == SUITE
                && leaf.data.group == self.id
                && !package.last_resort()
                && decode_leaf(package.leaf_node().credential())? == *leaf
                && package.leaf_node().signature_key().as_slice() == leaf.data.signature_key,
            "MLS KeyPackage does not match the authorized leaf"
        );
        let mut mls = self.group()?;
        let (commit, welcome, _) = mls
            .add_members(&self.provider, &self.signer(&own.data)?, &[package])
            .map_err(|_| anyhow!("MLS Add rejected"))?;
        mls.merge_pending_commit(&self.provider)
            .map_err(|_| anyhow!("MLS Add merge"))?;
        Ok((
            self.current_head(&mls)?,
            tls_encode(&commit, group::MAX_CONTROL)?,
            tls_encode(&welcome, group::MAX_CONTROL)?,
        ))
    }

    pub fn remove(
        &self,
        own: &group::Signed<group::Leaf>,
        removed: group::Id,
    ) -> Result<(group::Head, Vec<u8>)> {
        let mut mls = self.group()?;
        let mut target = None;
        for member in mls.members() {
            if decode_leaf(&member.credential)?.data.id == removed {
                ensure!(target.replace(member.index).is_none(), "Repeated MLS leaf");
            }
        }
        let (commit, _, _) = mls
            .remove_members(
                &self.provider,
                &self.signer(&own.data)?,
                &[target.context("MLS Remove member absent")?],
            )
            .map_err(|_| anyhow!("MLS Remove rejected"))?;
        mls.merge_pending_commit(&self.provider)
            .map_err(|_| anyhow!("MLS Remove merge"))?;
        Ok((
            self.current_head(&mls)?,
            tls_encode(&commit, group::MAX_CONTROL)?,
        ))
    }

    pub fn rotate(
        &self,
        own: &group::Signed<group::Leaf>,
        parent: group::Head,
        roster: &group::Roster,
    ) -> Result<(group::Head, Vec<u8>)> {
        let mut mls = self.group()?;
        ensure!(self.current_head(&mls)? == parent && mls.pending_proposals().next().is_none(),
            "Channel rollover must start from the current MLS epoch without proposals");
        let parameters = LeafNodeParameters::builder()
            .with_credential_with_key(credential(own)?)
            .build();
        let (commit, welcome, _) = mls
            .self_update(&self.provider, &self.signer(&own.data)?, parameters)
            .map_err(|_| anyhow!("MLS channel rollover rejected"))?
            .into_contents();
        ensure!(welcome.is_none(), "Channel rollover produced an unexpected Welcome");
        mls.merge_pending_commit(&self.provider)
            .map_err(|_| anyhow!("MLS channel rollover merge"))?;
        verify_roster(mls.members(), roster)?;
        Ok((self.current_head(&mls)?, tls_encode(&commit, group::MAX_CONTROL)?))
    }

    pub fn welcome(
        &self,
        bytes: &[u8],
        creator: group::Peer,
        own: &group::Signed<group::Leaf>,
        expected: group::Head,
        roster: &group::Roster,
    ) -> Result<()> {
        let MlsMessageBodyIn::Welcome(welcome) =
            tls_decode::<MlsMessageIn>(bytes, group::MAX_CONTROL)?.extract()
        else {
            anyhow::bail!("Expected MLS Welcome");
        };
        let config = MlsGroupJoinConfig::builder()
            .wire_format_policy(PURE_CIPHERTEXT_WIRE_FORMAT_POLICY)
            .use_ratchet_tree_extension(true)
            .max_past_epochs(0)
            .number_of_resumption_psks(0)
            .sender_ratchet_configuration(SenderRatchetConfiguration::new(32, 64))
            .build();
        let staged = StagedWelcome::new_from_welcome(&self.provider, &config, welcome, None)
            .map_err(|_| anyhow!("MLS Welcome rejected"))?;
        ensure!(
            staged.group_context().group_id().as_slice() == self.id
                && staged.group_context().ciphersuite() == SUITE
                && head(staged.group_context()) == expected
                && decode_leaf(
                    staged
                        .welcome_sender()
                        .map_err(|_| anyhow!("MLS Welcome sender"))?
                        .credential()
                )?
                .data
                .peer
                    == creator
                && staged
                    .own_leaf_node()
                    .map(|node| decode_leaf(node.credential()))
                    .transpose()?
                    .as_ref()
                    == Some(own),
            "MLS Welcome binding"
        );
        verify_roster(staged.members(), roster)?;
        staged
            .into_group(&self.provider)
            .map_err(|_| anyhow!("MLS Welcome merge"))?;
        Ok(())
    }

    pub fn advance(&self, creator: group::Peer, transition: &group::Transition) -> Result<()> {
        if let group::Change::RecoveredMember { proof } = &transition.change {
            let candidate = &proof.member.candidate;
            let creator_leaf = transition.previous_roster.iter().find(|row| row.data.peer == creator)
                .context("Автор восстановления отсутствует в прежнем составе")?;
            return self.advance_replacement(&Replacement {
                parent: transition.parent, before: &transition.previous_roster, after: &transition.roster,
                holder: creator_leaf, removed: candidate.intent.data.previous.leaf,
                added: candidate.leaf.leaf(), added_package: candidate.intent.data.package,
            }, transition.head, &transition.commit);
        }
        let mut mls = self.group()?;
        ensure!(
            self.current_head(&mls)? == transition.parent,
            "MLS previous head"
        );
        let message = mls
            .process_message(
                &self.provider,
                input(&transition.commit, group::MAX_CONTROL)?,
            )
            .map_err(|_| anyhow!("MLS Commit rejected"))?;
        let committer = decode_leaf(message.credential())?;
        ensure!(
            matches!(message.sender(), Sender::Member(_))
                && committer.data.peer == creator
                && transition.previous_roster.contains(&committer),
            "MLS Commit author"
        );
        let ProcessedMessageContent::StagedCommitMessage(staged) = message.into_content() else {
            anyhow::bail!("Expected MLS Commit");
        };
        ensure!(
            head(staged.group_context()) == transition.head && !staged.self_removed(),
            "MLS Commit scope"
        );
        match transition.change {
            group::Change::RecoveredMember { .. } => unreachable!("checked replacement uses the exact MLS path"),
            group::Change::Add { .. } | group::Change::ScopedAdd { .. } => {
                ensure!(staged.queued_proposals().count() == 1 && staged.add_proposals().count() == 1, "Expected MLS Add")
            }
            group::Change::Remove { .. } => ensure!(
                staged.queued_proposals().count() == 1 && staged.remove_proposals().count() == 1,
                "Expected MLS Remove"
            ),
            group::Change::ChannelRotate => {
                let path = staged.update_path_leaf_node().context("Missing channel update path")?;
                ensure!(
                    transition.previous_roster == transition.roster
                        && staged.queued_proposals().next().is_none()
                        && decode_leaf(path.credential())? == committer
                        && path.signature_key().as_slice() == committer.data.signature_key,
                    "Channel update path changed the publisher or roster"
                );
            }
        }
        mls.merge_staged_commit(&self.provider, *staged)
            .map_err(|_| anyhow!("MLS Commit merge"))?;
        verify_roster(mls.members(), &transition.roster)
    }

    pub fn encrypt(
        &self,
        own: &group::Signed<group::Leaf>,
        event: &group::Signed<group::Event>,
    ) -> Result<Vec<u8>> {
        let data = Zeroizing::new(group::encode(event, group::MAX_APPLICATION)?);
        self.encrypt_application(own, event.data.head, &data)
    }

    pub fn encrypt_file(
        &self,
        own: &group::Signed<group::Leaf>,
        event: &group::Signed<kilogram_protocol::group_files_v1::FileEvent>,
        descriptor: &kilogram_protocol::group_files_v1::GroupFileDescriptor,
    ) -> Result<Vec<u8>> {
        let data = kilogram_protocol::group_files_v1::encode_application(event, descriptor)?;
        self.encrypt_application(own, event.data.scope.origin, &data)
    }

    pub fn encrypt_reply(
        &self, own: &group::Signed<group::Leaf>, event: &group::Signed<kilogram_protocol::replies_v1::Event>,
    ) -> Result<Vec<u8>> {
        event.data.text.value()?;
        let data = Zeroizing::new(group::encode(event, group::MAX_APPLICATION)?);
        self.encrypt_application(own, event.data.head, &data)
    }

    pub fn decrypt_reply(
        &self, sender: &group::Signed<group::Leaf>, expected: group::Head, bytes: &[u8], channel: bool,
    ) -> Result<group::Signed<kilogram_protocol::replies_v1::Event>> {
        use kilogram_protocol::replies_v1 as replies;
        let data = self.decrypt_application(sender, expected, bytes)?;
        let event: group::Signed<replies::Event> = group::decode(&data, group::MAX_APPLICATION)?;
        let domain = if channel { replies::CHANNEL_EVENT } else { replies::GROUP_EVENT };
        event.verify(sender.data.peer.device, domain, group::MAX_APPLICATION)?;
        event.data.text.value()?;
        ensure!(event.data.group == self.id && event.data.head == expected
            && event.data.member == sender.data.id && matches!(event.data.text.target.scope, replies::Scope::Room { .. }),
            "Signed reply scope");
        Ok(event)
    }

    pub fn encrypt_revision(
        &self,
        own: &group::Signed<group::Leaf>,
        event: &group::Signed<kilogram_protocol::revisions_v1::Event>,
    ) -> Result<Vec<u8>> {
        let data = Zeroizing::new(group::encode(event, group::MAX_APPLICATION)?);
        self.encrypt_application(own, event.data.head, &data)
    }

    pub fn decrypt_revision(
        &self, sender: &group::Signed<group::Leaf>, expected: group::Head, bytes: &[u8], channel: bool, reply: bool,
    ) -> Result<group::Signed<kilogram_protocol::revisions_v1::Event>> {
        use kilogram_protocol::{group_files_v1::LeafIdentity, replies_v1 as replies, revisions_v1 as revisions};
        let data = self.decrypt_application(sender, expected, bytes)?;
        let event: group::Signed<revisions::Event> = group::decode(&data, group::MAX_APPLICATION)?;
        event.verify(
            sender.data.peer.device,
            match (channel, reply) {
                (true, true) => replies::CHANNEL_REVISION,
                (false, true) => replies::GROUP_REVISION,
                (true, false) => revisions::CHANNEL_EVENT,
                (false, false) => revisions::GROUP_EVENT,
            },
            group::MAX_APPLICATION,
        )?;
        event.data.check(channel)?;
        ensure!(!reply || !matches!(&event.data.revision.operation,
            revisions::Operation::Edit(text) if text.len() > replies::MAX_TEXT), "Reply revision text cap");
        ensure!(event.data.group == self.id && event.data.head == expected
            && event.data.member == sender.data.id
            && event.data.revision.original.author == revisions::Author::Member(LeafIdentity::from_leaf(sender)?),
            "Signed revision scope or original author");
        Ok(event)
    }

    pub(super) fn encrypt_reaction<T: serde::Serialize>(
        &self, leaf: &group::Signed<group::Leaf>, head: group::Head, event: &group::Signed<T>,
    ) -> Result<group::Limited<u8, { kilogram_protocol::reactions_v1::MAX_CIPHERTEXT }>> {
        let body = Zeroizing::new(group::encode(event, kilogram_protocol::reactions_v1::MAX_APPLICATION)?);
        Ok(group::Limited::new(self.encrypt_application(leaf, head, &body)?)?)
    }

    pub(super) fn decrypt_reaction<T>(
        &self, leaf: &group::Signed<group::Leaf>, head: group::Head, ciphertext: &[u8], domain: &[u8],
    ) -> Result<group::Signed<T>>
    where
        T: serde::Serialize + for<'de> serde::Deserialize<'de>,
    {
        use kilogram_protocol::reactions_v1::{MAX_APPLICATION, MAX_CIPHERTEXT};
        ensure!(ciphertext.len() <= MAX_CIPHERTEXT, "Reaction ciphertext size");
        let data = self.decrypt_application(leaf, head, ciphertext)?;
        let event: group::Signed<T> = group::decode(&data, MAX_APPLICATION)?;
        event.verify(leaf.data.peer.device, domain, MAX_APPLICATION)?;
        Ok(event)
    }

    fn encrypt_application(
        &self,
        own: &group::Signed<group::Leaf>,
        expected: group::Head,
        data: &[u8],
    ) -> Result<Vec<u8>> {
        let mut mls = self.group()?;
        ensure!(self.current_head(&mls)? == expected, "MLS application head");
        let message = mls
            .create_message(&self.provider, &self.signer(&own.data)?, data)
            .map_err(|_| anyhow!("MLS application send"))?;
        tls_encode(&message, group::MAX_APPLICATION)
    }

    #[cfg(test)]
    pub fn decrypt(
        &self,
        sender: &group::Signed<group::Leaf>,
        expected: group::Head,
        bytes: &[u8],
    ) -> Result<group::Signed<group::Event>> {
        self.decrypt_in(sender, expected, bytes, group::EVENT)
    }

    pub fn decrypt_in(
        &self,
        sender: &group::Signed<group::Leaf>,
        expected: group::Head,
        bytes: &[u8],
        domain: &[u8],
    ) -> Result<group::Signed<group::Event>> {
        let data = self.decrypt_application(sender, expected, bytes)?;
        let event: group::Signed<group::Event> = group::decode(&data, group::MAX_APPLICATION)?;
        event.verify(
            sender.data.peer.device,
            domain,
            group::MAX_APPLICATION,
        )?;
        ensure!(
            event.data.group == self.id
                && event.data.head == expected
                && event.data.member == sender.data.id,
            "Signed event scope"
        );
        Ok(event)
    }

    pub fn decrypt_file(
        &self,
        sender: &group::Signed<group::Leaf>,
        expected: group::Head,
        roster: &group::Roster,
        bytes: &[u8],
    ) -> Result<(
        group::Signed<kilogram_protocol::group_files_v1::FileEvent>,
        kilogram_protocol::group_files_v1::GroupFileDescriptor,
        kilogram_protocol::group_files_v1::Audience,
    )> {
        use kilogram_protocol::group_files_v1::{self as file, FileEvent, GroupFileScope};
        let data = self.decrypt_application(sender, expected, bytes)?;
        let (event, descriptor) = file::decode_application(&data)?;
        let (scope, audience) = GroupFileScope::from_roster(expected, sender, roster)?;
        ensure!(scope.group == self.id, "MLS file group");
        FileEvent::verify(&event, scope, &descriptor)?;
        Ok((event, descriptor, audience))
    }

    pub fn decrypt_channel_file(
        &self,
        sender: &group::Signed<group::Leaf>,
        head: group::Head,
        scope: kilogram_protocol::group_files_v1::GroupFileScope,
        bytes: &[u8],
    ) -> Result<(
        group::Signed<kilogram_protocol::group_files_v1::FileEvent>,
        kilogram_protocol::group_files_v1::GroupFileDescriptor,
    )> {
        use kilogram_protocol::group_files_v1 as file;
        let data = self.decrypt_application(sender, head, bytes)?;
        let (event, descriptor) = file::decode_application(&data)?;
        file::FileEvent::verify_channel(&event, head, scope, &descriptor)?;
        Ok((event, descriptor))
    }

    fn decrypt_application(
        &self,
        sender: &group::Signed<group::Leaf>,
        expected: group::Head,
        bytes: &[u8],
    ) -> Result<Zeroizing<Vec<u8>>> {
        let mut mls = self.group()?;
        ensure!(self.current_head(&mls)? == expected, "MLS receive head");
        let message = mls
            .process_message(&self.provider, input(bytes, group::MAX_APPLICATION)?)
            .map_err(|_| anyhow!("MLS application rejected"))?;
        ensure!(
            matches!(message.sender(), Sender::Member(_))
                && decode_leaf(message.credential())? == *sender,
            "MLS application author"
        );
        let ProcessedMessageContent::ApplicationMessage(application) = message.into_content()
        else {
            anyhow::bail!("Expected MLS application message");
        };
        Ok(Zeroizing::new(application.into_bytes()))
    }
}

impl Drop for WorkingMls {
    fn drop(&mut self) {
        if let Ok(mut rows) = self.provider.storage().values.write() {
            for value in rows.values_mut() {
                value.zeroize();
            }
        }
    }
}

fn head(context: &GroupContext) -> group::Head {
    let epoch = context.epoch().as_u64();
    let bytes = [
        context.group_id().as_slice(),
        &epoch.to_be_bytes(),
        context.tree_hash(),
        context.confirmed_transcript_hash(),
    ]
    .concat();
    group::Head {
        epoch,
        id: group::digest(b"MLS-context", &bytes),
    }
}

fn credential(leaf: &group::Signed<group::Leaf>) -> Result<CredentialWithKey> {
    Ok(CredentialWithKey {
        credential: BasicCredential::new(group::encode(leaf, CREDENTIAL_LIMIT)?).into(),
        signature_key: leaf.data.signature_key.to_vec().into(),
    })
}

fn decode_leaf(credential: &Credential) -> Result<group::Signed<group::Leaf>> {
    let basic = BasicCredential::try_from(credential.clone())
        .map_err(|_| anyhow!("MLS leaf credential type"))?;
    let leaf: group::Signed<group::Leaf> = group::decode(basic.identity(), CREDENTIAL_LIMIT)?;
    if leaf.verify(leaf.data.peer.device, group::LEAF, CREDENTIAL_LIMIT).is_err() {
        let domain = kilogram_protocol::channels_v1::Kind::Channel.leaf(leaf.data.invitation == [0; 32]);
        leaf.verify(leaf.data.peer.device, domain, CREDENTIAL_LIMIT)?;
    }
    Ok(leaf)
}

fn verify_roster(members: impl Iterator<Item = Member>, expected: &group::Roster) -> Result<()> {
    let mut ids = std::collections::BTreeSet::new();
    for member in members {
        let leaf = decode_leaf(&member.credential)?;
        ensure!(
            member.signature_key == leaf.data.signature_key
                && expected.contains(&leaf)
                && ids.insert(leaf.data.id),
            "MLS member roster mismatch"
        );
    }
    ensure!(ids.len() == expected.len(), "MLS roster cardinality");
    Ok(())
}

fn tls_encode<T: TlsSerialize>(value: &T, cap: usize) -> Result<Vec<u8>> {
    let bytes = value
        .tls_serialize_detached()
        .map_err(|_| anyhow!("MLS encoding"))?;
    ensure!(bytes.len() <= cap, "MLS message length");
    Ok(bytes)
}

fn tls_decode<T: TlsDeserialize>(bytes: &[u8], cap: usize) -> Result<T> {
    ensure!(
        !bytes.is_empty() && bytes.len() <= cap,
        "MLS message length"
    );
    T::tls_deserialize_exact(bytes).map_err(|_| anyhow!("MLS decoding"))
}

fn input(bytes: &[u8], cap: usize) -> Result<ProtocolMessage> {
    tls_decode::<MlsMessageIn>(bytes, cap)?
        .try_into_protocol_message()
        .map_err(|_| anyhow!("MLS protocol message type"))
}
