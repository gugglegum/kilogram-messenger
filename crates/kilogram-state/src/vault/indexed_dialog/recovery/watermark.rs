//! Reserve a sequence before dispatching a route publication. Losing the SDK
//! reply still consumes the sequence.
use super::*;

const WATERMARK_BYTES: usize = 160;
const MAX_SEQUENCE: i64 = 1 << 40;
const MIN_ATTEMPT_INTERVAL: u64 = 60;

#[derive(Clone, Copy, Eq, PartialEq, Serialize, Deserialize)]
pub struct Watermark {
    pub scope: Scope,
    pub record: Id,
    pub reserved: i64,
    pub attempt_wall: u64,
}

#[derive(Clone, Serialize)]
pub struct Reserve {
    pub expected: Option<Watermark>,
    pub next: Watermark,
    pub observed: Option<i64>,
    pub settings_generation: u64,
}

fn key(record: Id) -> Result<Key> {
    if record == [0; 32] {
        return Err(Error::OwnerMismatch);
    }
    Key::hash(
        contacts::MAX_CONTEXTS as u8,
        Namespace::Recovery,
        blake3::derive_key("kilogram indexed recovery route watermark/v1", &record),
    )
}

impl RuntimeRepository {
    pub fn recovery_route_watermark(&self, record: Id) -> Result<Option<Watermark>> {
        self.read_groups(|work| work.read_recovery_route_watermark(record))
    }
}

impl<'a, N, V> Work<'a, N, V>
where
    N: ReadableTable<&'static [u8], &'static [u8]>,
    V: ReadableTable<&'static [u8], &'static [u8]>,
{
    fn read_recovery_route_watermark(&mut self, record: Id) -> Result<Option<Watermark>> {
        if self.root.layout != RootLayout::RuntimeRecovery20 {
            return Ok(None);
        }
        let output: Option<Watermark> = self
            .get(key(record)?)?
            .map(|raw| runtime2::unpack(&raw, WATERMARK_BYTES))
            .transpose()?;
        if output.as_ref().is_some_and(|row| {
            row.record != record
                || !row.scope.valid()
                || !(1..=MAX_SEQUENCE).contains(&row.reserved)
        }) {
            return Err(Error::Integrity("recovery route watermark"));
        }
        Ok(output)
    }

    pub(in crate::vault::indexed_dialog) fn check_route_reserve(
        &mut self,
        reserve: &Reserve,
    ) -> Result<()> {
        let next = reserve.next;
        let prefs = self.read_recovery_settings()?;
        if !prefs.allows(next.scope)
            || prefs.generation != reserve.settings_generation
            || next.attempt_wall < self.account_profile()?.wall_high_water
        {
            return Err(Error::PolicyRejected("publication permission changed"));
        }
        let current = match next.scope {
            Scope::Direct { .. } => self.direct_recovery_routes_for(next.scope, next.attempt_wall)?
                .into_iter()
                .any(|route| route.directions[route.role.index()].record_key() == &next.record),
            Scope::Room { .. } => self.room_routes_for(next.scope, next.attempt_wall)?.into_iter().any(|route| {
                route.publisher.is_some() && route.key.record_key() == &next.record
            }),
        };
        if !current { return Err(Error::OwnerMismatch); }
        let old = self.read_recovery_route_watermark(next.record)?;
        if old != reserve.expected
            || old.is_some_and(|old| {
                old.scope != next.scope
                    || next.attempt_wall.saturating_sub(old.attempt_wall) < MIN_ATTEMPT_INTERVAL
            })
            || reserve
                .observed
                .is_some_and(|seen| !(1..MAX_SEQUENCE).contains(&seen))
        {
            return Err(Error::Conflict);
        }
        let floor = old.map_or(0, |row| row.reserved);
        if reserve.observed.unwrap_or(0).max(floor).checked_add(1) != Some(next.reserved)
            || next.reserved > MAX_SEQUENCE
        {
            return Err(Error::Conflict);
        }
        Ok(())
    }

    pub(in crate::vault::indexed_dialog) fn apply_route_reserve(
        &mut self,
        reserve: &Reserve,
    ) -> Result<()> {
        let value = runtime2::packed(&reserve.next, WATERMARK_BYTES)?;
        self.put(
            key(reserve.next.record)?,
            &value,
            (WATERMARK_BYTES - value.len()) as u64,
            true,
        )?;
        let mut profile = self.account_profile()?;
        if profile.wall_high_water < reserve.next.attempt_wall {
            profile.wall_high_water = reserve.next.attempt_wall;
            self.save_account(&profile)?;
        }
        Ok(())
    }
}
