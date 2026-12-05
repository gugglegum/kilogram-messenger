use super::*;
use crate::vault::indexed_dialog::{RootLayout, RuntimeContextSpec};
use kilogram_protocol::ordered_dialog_v2::{RootVerifiedCredential, ScopedLinkOffer, ScopedLinkReceipt};

const DISCLOSURE_BYTES: usize = 4096;

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub enum DisclosureDirection {
    Sent,
    Received,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ScopedDisclosure {
    pub offer: ScopedLinkOffer,
    pub receipt: Option<ScopedLinkReceipt>,
}

#[derive(Clone, Serialize)]
pub enum DisclosureOperation {
    Offer(Box<ScopedLinkOffer>),
    Confirm { offer: Id, receipt: ScopedLinkReceipt },
}

#[derive(Clone, Serialize)]
pub struct ScopedDisclosureChange {
    pub context: contacts::ContextRef,
    pub direction: DisclosureDirection,
    pub operation: DisclosureOperation,
    pub wall: u64,
}

fn key(slot: ScopedSlot, direction: DisclosureDirection) -> Result<Key> {
    let subject = match direction {
        DisclosureDirection::Sent => b"outgoing".as_slice(),
        DisclosureDirection::Received => b"incoming".as_slice(),
    };
    Key::scoped(slot, Namespace::Runtime, blake3::derive_key("Kilogram Local Scoped Disclosure v1", subject))
}

impl crate::vault::indexed_dialog::RuntimeRepository {
    pub fn scoped_disclosure(&self, context: contacts::ContextRef, direction: DisclosureDirection) -> Result<Option<ScopedDisclosure>> {
        self.read_groups(|work| work.read_scoped_disclosure(context, direction))
    }
}

impl<'a, N, V> Work<'a, N, V>
where
    N: ReadableTable<&'static [u8], &'static [u8]>,
    V: ReadableTable<&'static [u8], &'static [u8]>,
{
    fn disclosure_slot(&self, context: contacts::ContextRef) -> Result<ScopedSlot> {
        if self.root.layout != RootLayout::RuntimeScoped14 {
            return Err(Error::UnsupportedRuntimeProfile);
        }
        self.root.contacts.as_ref().and_then(|root| root.scoped.as_ref())
            .and_then(|directory| directory.resolve(context)).ok_or(Error::OwnerMismatch)
    }

    fn read_scoped_disclosure(&mut self, context: contacts::ContextRef, direction: DisclosureDirection) -> Result<Option<ScopedDisclosure>> {
        let slot = self.disclosure_slot(context)?;
        let Some(raw) = self.get(key(slot, direction)?)? else { return Ok(None); };
        let value: ScopedDisclosure = runtime2::unpack(&raw, DISCLOSURE_BYTES)?;
        if value.offer.intent().from.context != context.context || value.offer.intent().recipient.context != context.context {
            return Err(Error::Integrity("scoped disclosure context"));
        }
        Ok(Some(value))
    }

    fn disclosure_carrier(&mut self, slot: ScopedSlot, direction: DisclosureDirection, wall: u64) -> Result<[RootVerifiedCredential; 2]> {
        if !self.scoped_ready(slot.tag())? || self.scoped_authority_changed(slot.tag())? {
            return Err(Error::PolicyRejected("disclosure carrier authority"));
        }
        let envelope = self.get(runtime2::key(slot.tag(), b"spec")?)?.ok_or(Error::OwnerMismatch)?;
        let spec: RuntimeContextSpec = runtime2::unpack(&envelope, runtime2::SPEC_BYTES)?;
        let [a, b] = spec.credentials.each_ref().map(|bytes| ParsedCredentialBundle::parse(bytes)
            .and_then(ParsedCredentialBundle::verify_root)
            .map_err(|_| Error::Integrity("disclosure carrier credential")));
        let carrier = [a?, b?];
        let consent = kilogram_protocol::ordered_dialog_v2::ParsedConsent2::parse(&spec.consent)
            .map_err(|_| Error::Integrity("disclosure carrier consent"))?;
        consent.verify(&carrier).map_err(|_| Error::PolicyRejected("disclosure carrier consent"))?;
        let (start, end) = consent.interval();
        if wall < self.account_profile()?.wall_high_water || !(start..end).contains(&wall) {
            return Err(Error::PolicyRejected("disclosure carrier expiry"));
        }
        let own = usize::from(spec.role);
        if own > 1 {
            return Err(Error::Integrity("disclosure carrier role"));
        }
        if (own == 0) == (direction == DisclosureDirection::Sent) {
            Ok(carrier)
        } else {
            let [a, b] = carrier;
            Ok([b, a])
        }
    }

    pub(in crate::vault::indexed_dialog) fn check_scoped_disclosure(&mut self, change: &ScopedDisclosureChange) -> Result<Option<(Key, Vec<u8>)>> {
        let slot = self.disclosure_slot(change.context)?;
        let carrier = self.disclosure_carrier(slot, change.direction, change.wall)?;
        let old = self.read_scoped_disclosure(change.context, change.direction)?;
        let next = match &change.operation {
            DisclosureOperation::Offer(offer) => {
                if offer.intent().from.context != change.context.context {
                    return Err(Error::Conflict);
                }
                offer.verify(carrier.each_ref(), change.wall).map_err(|_| Error::PolicyRejected("disclosure proof"))?;
                if let Some(old) = &old {
                    if &old.offer == offer.as_ref() {
                        return Ok(None);
                    }
                    if old.offer.intent().request == offer.intent().request
                        || old.receipt.is_none() && change.wall < old.offer.intent().expires
                    {
                        return Err(Error::Conflict);
                    }
                }
                ScopedDisclosure { offer: offer.as_ref().clone(), receipt: None }
            }
            DisclosureOperation::Confirm { offer, receipt } => {
                let mut current = old.ok_or(Error::OwnerMismatch)?;
                if current.offer.reference().map_err(|_| Error::Integrity("disclosure reference"))? != *offer {
                    return Err(Error::Conflict);
                }
                receipt.verify(&current.offer, carrier.each_ref(), change.wall)
                    .map_err(|_| Error::PolicyRejected("disclosure receipt proof"))?;
                if let Some(saved) = &current.receipt {
                    if saved == receipt { return Ok(None); }
                    return Err(Error::Conflict);
                }
                current.receipt = Some(receipt.clone());
                current
            }
        };
        Ok(Some((key(slot, change.direction)?, runtime2::packed(&next, DISCLOSURE_BYTES)?)))
    }

    pub(in crate::vault::indexed_dialog) fn apply_scoped_disclosure(&mut self, change: &ScopedDisclosureChange) -> Result<()> {
        if let Some((key, raw)) = self.check_scoped_disclosure(change)? {
            let reserve = (DISCLOSURE_BYTES - raw.len()) as u64;
            self.put(key, &raw, reserve, false)?;
            let mut profile = self.account_profile()?;
            if profile.wall_high_water < change.wall {
                profile.wall_high_water = change.wall;
                self.save_account(&profile)?;
            }
        }
        Ok(())
    }
}
