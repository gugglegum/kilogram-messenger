//! MLS-specific execution of an already authorized room replacement.
//! Use a disposable WorkingMls restored from the exact parent snapshot.
use super::*;

pub(in crate::ordered_dialog::runtime2) struct Replacement<'a> {
    pub parent: group::Head,
    pub before: &'a group::Roster,
    pub after: &'a group::Roster,
    pub holder: &'a group::Signed<group::Leaf>,
    pub removed: group::Id,
    pub added: &'a group::Signed<group::Leaf>,
    pub added_package: group::Id,
}

pub(in crate::ordered_dialog::runtime2) struct StagedReplacement {
    pub head: group::Head,
    pub commit: Vec<u8>,
    /// Carry this only in the protected stage until Owner commit/readback.
    pub welcome: Vec<u8>,
}

impl Replacement<'_> {
    fn check(&self, id: group::Id, mls: &MlsGroup) -> Result<(LeafNodeIndex, LeafNodeIndex)> {
        ensure!(
            self.holder.data.group == id
                && self.added.data.group == id
                && self.before.len() == self.after.len()
                && self.before.contains(self.holder)
                && self.removed != self.holder.data.id
                && self.removed != self.added.data.id
                && !self
                    .before
                    .iter()
                    .any(|leaf| leaf.data.id == self.added.data.id)
                && !self.after.iter().any(|leaf| leaf.data.id == self.removed)
                && self.after.contains(self.added)
                && self
                    .before
                    .iter()
                    .filter(|leaf| leaf.data.id != self.removed)
                    .all(|leaf| self.after.contains(leaf)),
            "Room recovery must replace one exact leaf"
        );
        verify_roster(mls.members(), self.before)?;
        let mut removed = None;
        let mut holder = None;
        for member in mls.members() {
            let leaf = decode_leaf(&member.credential)?;
            if leaf.data.id == self.removed {
                removed = Some(member.index);
            }
            if leaf == *self.holder {
                holder = Some(member.index);
            }
        }
        Ok((
            removed.context("Removed MLS leaf absent")?,
            holder.context("Recovery holder absent")?,
        ))
    }

    fn check_proposals(
        &self,
        staged: &StagedCommit,
        removed: LeafNodeIndex,
        holder: LeafNodeIndex,
    ) -> Result<()> {
        let sender = Sender::Member(holder);
        let mut removed_proposals = staged.remove_proposals();
        let mut added_proposals = staged.add_proposals();
        let removed_proposal = removed_proposals
            .next()
            .context("Room recovery Remove absent")?;
        let added_proposal = added_proposals.next().context("Room recovery Add absent")?;
        let package = added_proposal.add_proposal().key_package();
        let package_raw = tls_encode(package, group::MAX_CONTROL)?;
        let added = package.leaf_node();
        ensure!(
            staged.queued_proposals().count() == 2
                && removed_proposal.remove_proposal().removed() == removed
                && removed_proposal.sender() == &sender
                && added_proposal.sender() == &sender
                && group::digest(b"kg/room-recovery/key-package/v1", &package_raw) == self.added_package
                && decode_leaf(added.credential())? == *self.added
                && added.signature_key().as_slice() == self.added.data.signature_key
                && !staged.self_removed(),
            "Room recovery MLS proposals changed"
        );
        let path = staged
            .update_path_leaf_node()
            .context("Room recovery MLS update path absent")?;
        ensure!(
            decode_leaf(path.credential())? == *self.holder
                && path.signature_key().as_slice() == self.holder.data.signature_key,
            "Room recovery changed the holder leaf"
        );
        Ok(())
    }
}

impl WorkingMls {
    pub(in crate::ordered_dialog::runtime2) fn replace_leaf(
        &self,
        args: &Replacement<'_>,
        package: &[u8],
    ) -> Result<StagedReplacement> {
        ensure!(
            group::digest(b"kg/room-recovery/key-package/v1", package) == args.added_package,
            "MLS recovery KeyPackage differs from the selected Intent"
        );
        let package = tls_decode::<KeyPackageIn>(package, group::MAX_CONTROL)?
            .validate(self.provider.crypto(), ProtocolVersion::Mls10)
            .map_err(|_| anyhow!("MLS recovery KeyPackage invalid"))?;
        ensure!(
            package.ciphersuite() == SUITE
                && !package.last_resort()
                && decode_leaf(package.leaf_node().credential())? == *args.added
                && package.leaf_node().signature_key().as_slice() == args.added.data.signature_key,
            "MLS recovery KeyPackage binding"
        );
        let mut mls = self.group()?;
        ensure!(
            self.current_head(&mls)? == args.parent && mls.pending_commit().is_none(),
            "MLS recovery predecessor changed"
        );
        let (removed, holder) = args.check(self.id, &mls)?;
        ensure!(
            mls.own_leaf_index() == holder,
            "Recovery requires the current holder MLS key"
        );
        let signer = self.signer(&args.holder.data)?;
        let bundle = mls
            .commit_builder()
            .consume_proposal_store(false)
            .propose_removals([removed])
            .propose_adds([package])
            .load_psks(self.provider.storage())
            .map_err(|_| anyhow!("MLS recovery PSK check"))?
            .build(
                self.provider.rand(),
                self.provider.crypto(),
                &signer,
                |_| true,
            )
            .map_err(|_| anyhow!("MLS recovery commit rejected"))?
            .stage_commit(&self.provider)
            .map_err(|_| anyhow!("MLS recovery commit stage"))?;
        let staged = mls.pending_commit().context("MLS recovery stage absent")?;
        args.check_proposals(staged, removed, holder)?;
        let expected = head(staged.group_context());
        ensure!(
            args.parent.epoch.checked_add(1) == Some(expected.epoch),
            "MLS recovery epoch"
        );
        let (commit, welcome, _) = bundle.into_messages();
        let welcome = welcome.context("MLS recovery Welcome absent")?;
        mls.merge_pending_commit(&self.provider)
            .map_err(|_| anyhow!("MLS recovery workspace merge"))?;
        verify_roster(mls.members(), args.after)?;
        ensure!(
            self.current_head(&mls)? == expected,
            "MLS recovery merge changed head"
        );
        Ok(StagedReplacement {
            head: expected,
            commit: tls_encode(&commit, group::MAX_CONTROL)?,
            welcome: tls_encode(&welcome, group::MAX_CONTROL)?,
        })
    }

    pub(in crate::ordered_dialog::runtime2) fn advance_replacement(
        &self,
        args: &Replacement<'_>,
        expected: group::Head,
        commit: &[u8],
    ) -> Result<()> {
        let mut mls = self.group()?;
        ensure!(
            self.current_head(&mls)? == args.parent,
            "MLS recovery predecessor changed"
        );
        let (removed, holder) = args.check(self.id, &mls)?;
        let frame = mls
            .process_message(&self.provider, input(commit, group::MAX_CONTROL)?)
            .map_err(|_| anyhow!("MLS recovery commit rejected"))?;
        ensure!(
            frame.sender() == &Sender::Member(holder)
                && decode_leaf(frame.credential())? == *args.holder,
            "MLS recovery holder not authenticated"
        );
        let ProcessedMessageContent::StagedCommitMessage(staged) = frame.into_content() else {
            anyhow::bail!("Expected MLS recovery commit");
        };
        ensure!(
            head(staged.group_context()) == expected
                && args.parent.epoch.checked_add(1) == Some(expected.epoch),
            "MLS recovery child changed"
        );
        args.check_proposals(&staged, removed, holder)?;
        mls.merge_staged_commit(&self.provider, *staged)
            .map_err(|_| anyhow!("MLS recovery reader merge"))?;
        verify_roster(mls.members(), args.after)
    }
}
