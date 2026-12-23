//! Local half of the frozen Direct archive boundary. The owner exchanges
//! only the scoped signed commitment, without the local salt or index roots.
use super::*;
use kilogram_protocol::{groups_v1 as group, recovery_direct_v1::Predecessor};

const ORIGINAL_NAMESPACES: [Namespace; 2] = [Namespace::Event, Namespace::Projection];

#[derive(Clone, Copy, Eq, PartialEq, Serialize, Deserialize)]
enum ArchiveBoundary {
    Retained([Id; 2]),
    RestoredWithoutHistory,
}

impl RuntimeRepository {
    pub fn direct_history_commitment(&self, slot: u8, prior: &Predecessor, salt: Id) -> Result<Id> {
        if self.requires_reopen() {
            return Err(Error::ReopenRequired);
        }
        self.read_groups(|work| work.direct_history_commitment(slot, prior, salt))
    }
}

impl<'a, N, V> Work<'a, N, V>
where
    N: ReadableTable<&'static [u8], &'static [u8]>,
    V: ReadableTable<&'static [u8], &'static [u8]>,
{
    pub(super) fn direct_history_commitment(
        &mut self,
        slot: u8,
        prior: &Predecessor,
        salt: Id,
    ) -> Result<Id> {
        if salt == [0; 32] {
            return Err(Error::Conflict);
        }
        let prepared = self
            .exact_direct_preparation(slot, prior.pair, prior.generation)?
            .ok_or(Error::OwnerMismatch)?;
        if &prepared.anchor().initial != prior {
            return Err(Error::Conflict);
        }
        let boundary = if self.read_live_direct_preparation(slot)?.is_none() {
            ArchiveBoundary::RestoredWithoutHistory
        } else {
            let first = match prepared.target() {
                PreparationTarget::Legacy(_) => slot.checked_mul(2).ok_or(Error::OwnerMismatch)?,
                PreparationTarget::Scoped(_) => scoped_contacts::ScopedSlot::from_ordinal(
                    slot.checked_mul(2).ok_or(Error::OwnerMismatch)?,
                )
                .ok_or(Error::OwnerMismatch)?
                .tag(),
            };
            let address = match prepared.target() {
                PreparationTarget::Legacy(address) | PreparationTarget::Scoped(address) => address,
            };
            let mut digests = [[0; 32]; 2];
            for (lane, digest) in digests.iter_mut().enumerate() {
                let context = first + lane as u8;
                let head = self.rt_head(context)?;
                if head.context != address.wire[lane] || head.epoch.is_none() {
                    return Err(Error::Conflict);
                }
                let mut roots = Vec::new();
                for namespace in ORIGINAL_NAMESPACES {
                    let key = Key::hash(context, namespace, [0; 32])?;
                    let summary = &self.root.roots[key.slot()?];
                    roots.push((summary.digest, summary.count));
                }
                let bytes =
                    Zeroizing::new(runtime2::packed(&(head.context, head.epoch, roots), 512)?);
                *digest = group::digest(b"kg/direct-recovery/local-archive-lane/v1", &bytes);
            }
            ArchiveBoundary::Retained(digests)
        };
        let bytes = Zeroizing::new(runtime2::packed(
            &(prior, prepared.role(), salt, boundary),
            4096,
        )?);
        Ok(group::digest(
            b"kg/direct-recovery/local-archive/v1",
            &bytes,
        ))
    }
}
