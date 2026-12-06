//! Exact local reading and terminal queue state for Direct reply references.
use super::*;
use kilogram_protocol::{
    ordered_dialog_v2::ParsedCredentialBundle, replies_v1 as wire, revisions_v1,
};

pub struct DirectTarget {
    pub point: reading::DirectPoint,
    pub text: String,
    pub file: bool,
    pub source_ordinal: u64,
}

impl RuntimeRepository {
    #[cfg(all(feature = "verification-scoped-fixture", debug_assertions))]
    pub fn verification_reply_reserved(&self, context: u8) -> Result<u64> {
        if self.store.poisoned {
            return Err(Error::ReopenRequired);
        }
        let slot = scoped_contacts::ScopedSlot::from_tag(context).ok_or(Error::OwnerMismatch)?;
        let (_, reserved) = self.store.root.all_totals()?;
        Ok(reserved[usize::from(slot.ordinal())])
    }

    pub fn direct_reply_target(
        &mut self,
        context: u8,
        reference: wire::Reference,
        current_version: bool,
    ) -> Result<Option<DirectTarget>> {
        let view = self.snapshot(context)?;
        self.read_groups(|work| {
            work.check_direct_reply_target(
                context,
                &view.spec,
                &view.head,
                reference,
                current_version,
            )
        })
    }

    pub fn direct_reply_retired(&self, context: u8, request: [u8; 16]) -> Result<bool> {
        self.read_groups(|work| Ok(work.terminal_reply(context, request)?.is_some()))
    }
}

impl<N: ReadableTable<&'static [u8], &'static [u8]>, V: ReadableTable<&'static [u8], &'static [u8]>>
    Work<'_, N, V>
{
    pub(super) fn check_direct_reply_target(
        &mut self,
        c: u8,
        spec: &RuntimeContextSpec,
        head: &RuntimeHead,
        reference: wire::Reference,
        current_version: bool,
    ) -> Result<Option<DirectTarget>> {
        let Some((dialog, epoch)) = head.dialog.zip(head.epoch) else {
            return Ok(None);
        };
        if !self.root.layout.replies() || reference.scope != (wire::Scope::Direct { dialog, epoch })
        {
            return Ok(None);
        }
        let (_, heads) = self.history_view(c)?;
        let Some((binding, body)) = self.history_projection(c, reference.event, &heads.view)?
        else {
            return Ok(None);
        };
        if binding.format != 2
            || !matches!(
                binding.kind,
                3 | kilogram_protocol::attachments_v1::FILE_KIND | wire::DIRECT_KIND
            )
        {
            return Ok(None);
        }
        let source = self
            .get(Key::hash(c, Namespace::Event, reference.event)?)?
            .ok_or(Error::Integrity("reply target source"))?;
        binding.verify_source(reference.event, &source)?;
        let event = history::protocol2::source::read_event2(&source)?;
        if event.scope.context != head.context
            || event.scope.dialog != dialog
            || event.scope.epoch != epoch
        {
            return Ok(None);
        }
        let auth = self
            .get(Key::hash(c, Namespace::Auth, event.author)?)?
            .ok_or(Error::Integrity("reply target credential"))?;
        let credential = ParsedCredentialBundle::parse(&auth)
            .and_then(|bundle| bundle.verify_root())
            .map_err(|_| Error::Integrity("reply target credential"))?;
        if credential.reference() != event.author
            || credential.cert_ref() != spec.certs[usize::from(binding.role)]
        {
            return Ok(None);
        }
        let location = revisions::Location::Contact(c);
        let chain = self.revision_chain(location, reference.event)?;
        if chain.as_ref().is_some_and(|chain| {
            chain.conflict.is_some() || chain.tip().is_some_and(|node| node.retracted)
        }) {
            return Ok(None);
        }
        if current_version {
            let expected = chain
                .as_ref()
                .and_then(revisions::Chain::tip)
                .map(|node| wire::Version::Edit(node.event))
                .unwrap_or(if matches!(&body, HistoryBody::File(_)) {
                    wire::Version::FileCard
                } else {
                    wire::Version::OriginalText
                });
            if expected != reference.version {
                return Ok(None);
            }
        }
        let (text, file) = match (body, reference.version) {
            (HistoryBody::File(file), wire::Version::FileCard) => (
                file.event(head.context)?
                    .descriptor
                    .metadata
                    .name()
                    .to_owned(),
                true,
            ),
            (HistoryBody::Text(text), wire::Version::OriginalText) => (text, false),
            (HistoryBody::Reply(reply), wire::Version::OriginalText) => {
                (reply.reply()?.body, false)
            }
            (HistoryBody::Text(_) | HistoryBody::Reply(_), wire::Version::Edit(id)) => {
                let Some(entry) = chain.as_ref().and_then(|chain| {
                    chain.history().find(|entry| {
                        entry.event == id
                            && entry.disposition == revisions::HistoryDisposition::Applied
                    })
                }) else {
                    return Ok(None);
                };
                let Some((
                    _,
                    HistoryBody::Revision(revision) | HistoryBody::ReplyRevision(revision),
                )) = self.history_projection(c, id, &heads.view)?
                else {
                    return Ok(None);
                };
                let revision = revision.revision()?;
                let chain = chain
                    .as_ref()
                    .ok_or(Error::Integrity("reply version chain"))?;
                if !entry.matches(&chain.original, &revision) {
                    return Ok(None);
                }
                let revisions_v1::Operation::Edit(text) = revision.operation else {
                    return Ok(None);
                };
                (text, false)
            }
            _ => return Ok(None),
        };
        let mut before = heads.frontiers;
        before[usize::from(binding.role)] = binding.ordinal;
        let point = reading::DirectPoint {
            event: reference.event,
            role: binding.role,
            before,
        };
        self.reading_direct_cursor(c, point)?;
        Ok(Some(DirectTarget { point, text, file, source_ordinal: event.n }))
    }

    pub(super) fn terminal_reply(
        &mut self,
        c: u8,
        request: [u8; 16],
    ) -> Result<Option<HistoryReply>> {
        self.get(terminal_key(c, request)?)?
            .map(HistoryReply::from_bytes)
            .transpose()
    }

    pub(super) fn retire_direct_reply(
        &mut self,
        c: u8,
        spec: &RuntimeContextSpec,
        head: &RuntimeHead,
        request: [u8; 16],
        sequence: u64,
    ) -> Result<()> {
        if self.terminal_reply(c, request)?.is_some() {
            return Ok(());
        }
        let Some((receipt, HistoryBody::Reply(reply))) = self.runtime_request(c, request)? else {
            return Err(Error::Conflict);
        };
        if receipt.event.is_some()
            || receipt.queue_sequence != sequence
            || self
                .check_direct_reply_target(c, spec, head, reply.reply()?.target, true)?
                .is_some()
        {
            return Err(Error::Conflict);
        }
        self.put(terminal_key(c, request)?, reply.as_bytes(), 0, true)?;
        self.remove(Key::ordinal(c, Namespace::Queue, sequence)?)
    }
}

fn terminal_key(c: u8, request: [u8; 16]) -> Result<Key> {
    Key::hash(
        c,
        Namespace::Runtime,
        kilogram_protocol::groups_v1::digest(b"kg:vault:reply-terminal/v1", &request),
    )
}
