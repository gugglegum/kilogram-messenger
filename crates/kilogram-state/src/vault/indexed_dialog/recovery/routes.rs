use super::*;

// Protected route enumeration. These entries are consumed by the account
// worker and never serialized to the desktop or any diagnostic log.
#[derive(Clone)]
pub struct ActiveDirectRoute {
    pub scope: Scope,
    pub record_scope: Id,
    pub generation: u64,
    pub role: kilogram_protocol::recovery_direct_v1::Role,
    pub purpose: kilogram_protocol::recovery_route_v1::Use,
    pub provisional: Option<kilogram_protocol::recovery_direct_v1::Subject>,
    pub directions: [kilogram_protocol::recovery_route_v1::ReadKey; 2],
    pub publisher: Zeroizing<Id>,
}

impl RuntimeRepository {
    pub fn active_direct_recovery_routes(&self, wall: u64) -> Result<Vec<ActiveDirectRoute>> {
        if self.requires_reopen() {
            return Err(Error::ReopenRequired);
        }
        if self.store.root.layout != RootLayout::RuntimeRecovery20 {
            return Ok(Vec::new());
        }
        self.read_groups(|work| work.active_direct_recovery_routes(wall))
    }
}

impl<'a, N, V> Work<'a, N, V>
where
    N: ReadableTable<&'static [u8], &'static [u8]>,
    V: ReadableTable<&'static [u8], &'static [u8]>,
{
    fn active_direct_recovery_routes(&mut self, wall: u64) -> Result<Vec<ActiveDirectRoute>> {
        let settings = self.read_recovery_settings()?;
        if !settings.enabled || wall < self.account_profile()?.wall_high_water {
            return Ok(Vec::new());
        }
        let mut routes = Vec::new();
        for &scope in settings.grants.iter() {
            routes.extend(self.direct_recovery_routes_for(scope, wall)?);
        }
        Ok(routes)
    }

    pub(super) fn direct_recovery_routes_for(
        &mut self,
        scope: Scope,
        wall: u64,
    ) -> Result<Vec<ActiveDirectRoute>> {
        use kilogram_protocol::recovery_route_v1::Use;

        let Scope::Direct {
            slot,
            pair,
            generation,
        } = scope
        else {
            return Ok(Vec::new());
        };
        let mut routes = Vec::new();
        let mut prepare = Use::Prepare;
        if let Some(selected) = self.read_cutover(slot)? {
            if selected.intent().prior.pair != pair
                || selected.intent().prior.generation != generation
            {
                return Ok(routes);
            }
            if let Some(outcome) = self.read_outcome_storage(&selected)? {
                match self.check_direct_recovery_readback(scope, wall) {
                    Ok(()) => {}
                    Err(Error::Conflict | Error::OwnerMismatch | Error::PolicyRejected(_)) => {
                        return Ok(routes);
                    }
                    Err(error) => return Err(error),
                }
                routes.push(ActiveDirectRoute {
                    scope,
                    record_scope: pair,
                    generation: selected.generation(),
                    role: selected.local_role(),
                    purpose: Use::ReadOutcome,
                    provisional: None,
                    directions: match &outcome {
                        OutcomeStorage::Staged(stage) => stage.routes(),
                        OutcomeStorage::Terminal(terminal) => terminal.routes(),
                    },
                    publisher: match &outcome {
                        OutcomeStorage::Staged(stage) => stage.publisher(),
                        OutcomeStorage::Terminal(terminal) => terminal.publisher(),
                    },
                });
                if !selected.old_route_overlap(wall) {
                    return Ok(routes);
                }
                prepare = Use::Continue;
            }
        }
        let prepared = match self.exact_direct_preparation(slot, pair, generation) {
            Ok(Some(row)) => row,
            Ok(None) | Err(Error::Conflict | Error::OwnerMismatch | Error::PolicyRejected(_)) => {
                return Ok(routes);
            }
            Err(error) => return Err(error),
        };
        if routes.is_empty()
            && let Some(pending) = self.read_provisional_route(slot)?
            && pending.prior == pair
            && pending.role == prepared.role()
            && generation.checked_add(1) == Some(pending.subject.generation)
        {
            routes.push(ActiveDirectRoute {
                scope, record_scope: pair, generation: pending.subject.generation, role: pending.role,
                purpose: Use::ReadOutcome, provisional: Some(pending.subject), directions: pending.directions,
                publisher: Zeroizing::new([0; 32]),
            });
        }
        if self.observe_provisional_refusal(slot)?.is_some() {
            return Ok(routes);
        }
        routes.push(ActiveDirectRoute {
            scope,
            record_scope: pair,
            generation,
            role: prepared.role(),
            purpose: prepare,
            provisional: None,
            directions: prepared.routes().clone(),
            publisher: prepared.publisher(),
        });
        Ok(routes)
    }
}

impl RuntimeRepository {
    /// Opaque local card bindings for the ordinary settings surface. This
    /// projection supplies no route key, authority grant, nonce, or address.
    pub fn direct_recovery_settings_targets(&self) -> Result<Vec<(Id, u8, Scope)>> {
        if self.requires_reopen() {
            return Err(Error::ReopenRequired);
        }
        if self.store.root.layout != RootLayout::RuntimeRecovery20 {
            return Ok(Vec::new());
        }
        self.read_groups(|work| work.direct_recovery_settings_targets())
    }
}

impl<'a, N, V> Work<'a, N, V>
where
    N: ReadableTable<&'static [u8], &'static [u8]>,
    V: ReadableTable<&'static [u8], &'static [u8]>,
{
    fn direct_recovery_settings_targets(&mut self) -> Result<Vec<(Id, u8, Scope)>> {
        let imported = self.recovered_metadata()?;
        let catalogue = imported
            .as_ref()
            .and_then(crate::ScopedRecoveryCompanion::catalogue);
        let mut contacts = Vec::new();
        for slot in 0..contacts::MAX_RELATIONSHIPS as u8 {
            let live = self.read_live_direct_preparation(slot)?;
            let prepared = live.as_ref().map(|row| &row.proof).or_else(|| {
                catalogue.and_then(|catalogue| {
                    catalogue
                        .prepared_direct()
                        .iter()
                        .find(|row| row.slot() == slot)
                })
            });
            let Some(prepared) = prepared else {
                continue;
            };
            let anchor = &prepared.anchor().initial;
            if anchor.generation < self.direct_recovery_generation_floor(slot)? { continue; }
            let card = match prepared.target() {
                PreparationTarget::Legacy(address) | PreparationTarget::Scoped(address) => {
                    address.card
                }
            };
            contacts.push((
                card,
                slot,
                Scope::Direct {
                    slot,
                    pair: anchor.pair,
                    generation: anchor.generation,
                },
            ));
        }
        Ok(contacts)
    }
}
