//! Protected local KeyPackage for an authorized same-room conversion.
//! The old writer keeps its provider until the exact conversion is complete.
use super::*;
use kilogram_protocol::legacy_room_conversion_v1 as conversion;

const LOCAL_SEAT: &[u8] = b"vault legacy room scoped local seat/v1";
const LOCAL_SEAT_CAP: usize = group::SNAPSHOT_LIMIT + 2 * group::MAX_CONTROL;
pub(in crate::vault::indexed_dialog) const LEGACY_LOCAL_SEAT_OPERATION_LIMIT: usize = LOCAL_SEAT_CAP + 4096;

#[derive(Clone, Serialize, Deserialize)]
pub struct LegacyLocalSeat {
    pub request: group::Signed<conversion::ConversionRequest>,
    pub offer: group::Signed<conversion::ConversionSeatOffer>,
    keys: ScopedPairKeys,
    provider: Vec<u8>,
}

impl Drop for LegacyLocalSeat {
    fn drop(&mut self) {
        use zeroize::Zeroize;
        self.provider.zeroize();
    }
}

impl LegacyLocalSeat {
    pub fn from_prepared(request: group::Signed<conversion::ConversionRequest>,
        offer: group::Signed<conversion::ConversionSeatOffer>, keys: ScopedPairKeys,
        provider: Zeroizing<Vec<u8>>,
    ) -> Result<Self> {
        if provider.is_empty() || provider.len() > group::SNAPSHOT_LIMIT {
            return Err(Error::Bound("legacy conversion candidate provider"));
        }
        Ok(Self { request, offer, keys, provider: provider.to_vec() })
    }

    pub fn keys(&self) -> ScopedPairKeys { self.keys.clone() }

    pub fn provider(&self) -> Zeroizing<Vec<u8>> { Zeroizing::new(self.provider.clone()) }

    pub fn stamp(&self) -> Result<Id> {
        let value = Zeroizing::new(runtime2::packed(self, LOCAL_SEAT_CAP)?);
        Ok(group::digest(b"kg/vault/legacy-room-conversion/selected-local-seat/v1", &value))
    }

    pub(in crate::vault::indexed_dialog) fn check(&self, current: &Record, displayed: Id) -> Result<()> {
        let old = current.local.as_ref().ok_or(Error::OwnerMismatch)?;
        if current.current_scoped()? || current.phase != Phase::Active
            || current.closure.is_some() || current.conflict.is_some() || current.pending.is_some()
            || !current.roster.contains(old) || self.provider.is_empty() || self.provider.len() > group::SNAPSHOT_LIMIT
            || self.offer.data.seat.old != old.data.id
        {
            return Err(Error::PolicyRejected("local conversion seat changed"));
        }
        let known = conversion::ConversionRequest::verify(&self.request, current.opening()?, current.head, &current.roster)
            .map_err(|_| Error::Conflict)?;
        known.verify_offer(&self.offer, old.data.peer).map_err(|_| Error::Conflict)?;
        let stamp = group::digest(b"kg/vault/legacy-room-conversion/display-seat/v1",
            &encode(&(&self.request, &known.place(old.data.id).map_err(|_| Error::Conflict)?))?);
        let leaf = self.offer.data.seat.scoped.leaf();
        if stamp != displayed || self.keys.signing().device_id().as_bytes() != &leaf.data.peer.device {
            return Err(Error::Conflict);
        }
        Ok(())
    }
}

#[derive(Clone, Serialize)]
pub struct StoreLegacyLocalSeat {
    pub room: Id,
    pub wall: u64,
    pub expected_revision: u64,
    pub displayed: Id,
    pub value: Box<LegacyLocalSeat>,
}

impl<'a, N, V> Work<'a, N, V>
where
    N: ReadableTable<&'static [u8], &'static [u8]>,
    V: ReadableTable<&'static [u8], &'static [u8]>,
{
    pub(in crate::vault::indexed_dialog) fn read_legacy_local_seat(&mut self, room: Id) -> Result<Option<LegacyLocalSeat>> {
        self.get(retained_key(room, LOCAL_SEAT)?)?
            .map(|raw| runtime2::unpack(&Zeroizing::new(raw), LOCAL_SEAT_CAP)).transpose()
    }

    pub(in crate::vault::indexed_dialog) fn check_store_legacy_local_seat(&mut self, work: &StoreLegacyLocalSeat) -> Result<bool> {
        if self.root.layout != RootLayout::RuntimeRecovery20 || work.wall < self.account_profile()?.wall_high_water {
            return Err(Error::PolicyRejected("legacy room conversion unavailable"));
        }
        let current = self.group_record(work.room)?.ok_or(Error::OwnerMismatch)?;
        if current.revision != work.expected_revision || work.value.request.data.room != work.room { return Err(Error::Conflict); }
        work.value.check(&current, work.displayed)?;
        if let Some(known) = self.read_legacy_local_seat(work.room)? {
            return if known.stamp()? == work.value.stamp()? { Ok(false) } else { Err(Error::Conflict) };
        }
        Ok(true)
    }

    pub(in crate::vault::indexed_dialog) fn remove_legacy_local_seat(&mut self, room: Id) -> Result<()> {
        self.remove(retained_key(room, LOCAL_SEAT)?)?;
        Ok(())
    }

    pub(in crate::vault::indexed_dialog) fn store_legacy_local_seat(&mut self, work: &StoreLegacyLocalSeat) -> Result<()> {
        if !self.check_store_legacy_local_seat(work)? { return Ok(()); }
        let raw = Zeroizing::new(runtime2::packed(&work.value, LOCAL_SEAT_CAP)?);
        self.put(retained_key(work.room, LOCAL_SEAT)?, &raw, (LOCAL_SEAT_CAP - raw.len()) as u64, true)?;
        let mut profile = self.account_profile()?;
        profile.wall_high_water = profile.wall_high_water.max(work.wall);
        self.save_account(&profile)
    }
}

impl RuntimeRepository {
    pub fn legacy_room_local_seat(&self, room: Id) -> Result<Option<LegacyLocalSeat>> {
        if self.requires_reopen() { return Err(Error::ReopenRequired); }
        self.read_groups(|work| work.read_legacy_local_seat(room))
    }
}
