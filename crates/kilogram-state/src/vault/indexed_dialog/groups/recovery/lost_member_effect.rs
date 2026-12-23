//! Draft Vault guard for the ordinary Advance that continues a room after a
//! non-creator's recovery. The recovery proof is carried inside the signed
//! ordinary transition. Do not send the Welcome to surviving old leaves.
use super::*;

impl<'a, N, V> Work<'a, N, V>
where
    N: ReadableTable<&'static [u8], &'static [u8]>,
    V: ReadableTable<&'static [u8], &'static [u8]>,
{
    pub(super) fn check_lost_member_transition_delta(
        &mut self,
        current: &Record,
        operation: &Apply,
        authorization: &recovery::LostMemberTransition,
        commit: &[u8],
        wall: u64,
    ) -> Result<()> {
        let next = &operation.record;
        let kind = current.kind()?;
        let creator = current.creator();
        let transition = operation
            .retain_transition
            .as_ref()
            .ok_or(Error::Conflict)?;
        let body = &transition.data;
        transition
            .verify(creator.device, kind.transition(), group::MAX_CONTROL)
            .map_err(|_| Error::Conflict)?;
        if body.group != current.id()
            || body.parent != current.head
            || body.head != next.head
            || body.previous_roster != current.roster
            || body.roster != next.roster
            || &body.commit[..] != commit
            || !matches!(&body.change, group::Change::RecoveredMember { proof } if proof.as_ref() == authorization)
        {
            return Err(Error::Conflict);
        }
        let fp = group::digest(
            b"commit-object",
            &group::encode(transition, group::MAX_CONTROL)
                .map_err(|_| Error::Bound("lost member transition"))?,
        );
        let mut transitions = current.transitions.clone();
        let oldest = if transitions.len() == 64 {
            transitions.first().copied()
        } else {
            None
        };
        if let Some(oldest) = oldest {
            transitions.retain(|entry| *entry != oldest);
        }
        transitions
            .push((body.parent, body.head, fp))
            .map_err(|_| Error::Quota)?;
        if next.transitions != transitions
            || operation.retire_transition != oldest.map(|entry| entry.2)
        {
            return Err(Error::Conflict);
        }

        let mut seen = current.seen.clone();
        for row in seen
            .iter_mut()
            .filter(|row| row.delivery == group::Delivery::AwaitingParent)
        {
            row.delivery = group::Delivery::EpochChanged;
        }
        if !next.gaps.is_empty()
            || operation.abandoned.as_slice() != &current.gaps[..]
            || next.seen != seen
        {
            return Err(Error::Conflict);
        }
        let eligible: Vec<_> = body
            .previous_roster
            .iter()
            .filter(|leaf| leaf.data.peer != creator && body.roster.contains(leaf))
            .map(|leaf| leaf.data.peer)
            .collect();
        let advance = match (eligible.is_empty(), operation.enqueue.as_slice()) {
            (true, []) => None,
            (false, [packet]) => {
                packet
                    .verify(creator.device, kind.frame(), group::MAX_CONTROL)
                    .map_err(|_| Error::Conflict)?;
                if packet.data.group != current.id()
                    || packet.data.head != current.head
                    || packet.data.target != [0; 32]
                    || !matches!(&packet.data.payload, group::Payload::Advance(value) if value == transition)
                {
                    return Err(Error::Conflict);
                }
                Some(group::frame_id(packet).map_err(|_| Error::Conflict)?)
            }
            _ => return Err(Error::Conflict),
        };

        let mut retired = Vec::new();
        let mut remaining = Vec::new();
        for debt in current.debts.iter().copied() {
            let raw = self
                .get(scoped(
                    Namespace::GroupDelivery,
                    current.id(),
                    debt.wire_id,
                )?)?
                .ok_or(Error::Integrity("missing room debt packet"))?;
            let packet: group::Packet = decode(&raw)?;
            let continuing = body
                .previous_roster
                .iter()
                .any(|leaf| leaf.data.peer == debt.target && body.roster.contains(leaf));
            let retired_epoch = kind == kilogram_protocol::channels_v1::Kind::Channel
                && oldest.is_some_and(|entry| debt.head == entry.0);
            let retiring_at_change = if debt.membership {
                matches!(
                    packet.data.payload,
                    group::Payload::Invite(_)
                        | group::Payload::Readiness { .. }
                        | group::Payload::Join { .. }
                )
            } else {
                kind != kilogram_protocol::channels_v1::Kind::Channel
                    || !continuing
                    || matches!(packet.data.payload, group::Payload::ChannelReaction { .. })
            };
            if retired_epoch || debt.head.epoch < next.head.epoch && retiring_at_change {
                retired.push(debt);
            } else {
                remaining.push(debt);
            }
        }
        let prefix_count = remaining.len();
        if !next.debts.starts_with(&remaining) || next.debts.len() != prefix_count + eligible.len()
        {
            return Err(Error::Conflict);
        }
        let expires = wall
            .checked_add(group::DELIVERY_TTL)
            .ok_or(Error::Bound("room membership deadline"))?;
        for (target, observed) in eligible.into_iter().zip(&next.debts[prefix_count..]) {
            if advance != Some(observed.wire_id)
                || observed.target != target
                || observed.head != body.parent
                || observed.event.is_some()
                || !observed.membership
                || observed.awaiting_parent
                || observed.expires != expires
            {
                return Err(Error::Conflict);
            }
        }
        let mut discard: Vec<_> = retired
            .iter()
            .filter(|debt| !remaining.iter().any(|kept| kept.wire_id == debt.wire_id))
            .map(|debt| debt.wire_id)
            .collect();
        discard.sort_unstable();
        discard.dedup();
        let mut observed = operation.discard.clone();
        observed.sort_unstable();
        if discard != observed {
            return Err(Error::Conflict);
        }

        let mut expected_delivery = retired
            .iter()
            .filter_map(|debt| debt.event.map(|event| (event, debt.target)))
            .collect::<Vec<_>>();
        for update in &operation.delivery {
            if update.result != group::Delivery::EpochChanged || update.effect.is_some() {
                return Err(Error::Conflict);
            }
            let index = expected_delivery
                .iter()
                .position(|row| *row == (update.event, update.target))
                .ok_or(Error::Conflict)?;
            expected_delivery.swap_remove(index);
        }
        if !expected_delivery.is_empty() {
            return Err(Error::Conflict);
        }
        Ok(())
    }

    pub(super) fn check_lost_member_channel_delta(
        &mut self,
        current: &Record,
        operation: &Apply,
        channel: Option<&ChannelApply>,
    ) -> Result<()> {
        use kilogram_protocol::channels_v1 as wire;

        let Some(channel) = channel else {
            return if current.kind()? == wire::Kind::Group {
                Ok(())
            } else {
                Err(Error::Conflict)
            };
        };
        if current.kind()? != wire::Kind::Channel || channel.reaction.is_some() {
            return Err(Error::Conflict);
        }
        let transition = operation
            .retain_transition
            .as_ref()
            .ok_or(Error::Conflict)?;
        let decision = group::digest(
            b"channels/1/decision",
            &group::encode(
                &group::Decision::Commit(transition.clone()),
                group::MAX_CONTROL,
            )
            .map_err(|_| Error::Bound("lost member channel decision"))?,
        );
        let mut state = self
            .channel_state(current.id())?
            .ok_or(Error::OwnerMismatch)?;
        state.membership = decision;
        state.cursors.retain(|cursor| {
            operation
                .record
                .roster
                .iter()
                .any(|leaf| leaf.data.id == cursor.reader_leaf)
        });
        if channel.state.as_ref() != Some(&state) {
            return Err(Error::Conflict);
        }

        let mut windows = self.read_channel_windows(current.id())?;
        let retained = windows.clone();
        windows.retain(|window| {
            operation.record.roster.iter().any(|leaf| {
                leaf.data.id == window.reader_leaf && leaf.data.peer != current.creator()
            })
        });
        if let Some(retired) = operation.retire_transition {
            let earliest = current
                .transitions
                .iter()
                .find(|row| row.2 == retired)
                .map(|row| row.1)
                .ok_or(Error::Conflict)?;
            for cursor in state
                .cursors
                .iter()
                .filter(|cursor| cursor.head.epoch < earliest.epoch)
            {
                if !windows
                    .iter()
                    .any(|window| window.reader_leaf == cursor.reader_leaf)
                {
                    windows
                        .push(wire::WindowExhausted {
                            reader_leaf: cursor.reader_leaf,
                            requested: cursor.head,
                            earliest,
                        })
                        .map_err(|_| Error::Quota)?;
                }
            }
        }
        let changes_windows = windows != retained || operation.retire_transition.is_some();
        if channel.windows.as_ref() != changes_windows.then_some(&windows) {
            return Err(Error::Conflict);
        }

        let [epoch] = &channel.epochs[..] else {
            return Err(Error::Conflict);
        };
        let mut prior = self.channel_epoch(current.id(), current.head)?;
        if prior.prefix.is_some() || prior.waiting_decision.is_some() {
            return Err(Error::Conflict);
        }
        let prefix = epoch.prefix.as_ref().ok_or(Error::Conflict)?;
        if prefix.data.channel != current.id()
            || prefix.data.parent != current.head
            || prefix.data.decision != decision
            || prefix.data.positions != prior.positions
        {
            return Err(Error::Conflict);
        }
        prior.prefix = Some(prefix.clone());
        if epoch != &prior {
            return Err(Error::Conflict);
        }
        // The ordinary channel guard verifies the signature and inherited
        // prefix/position limits under the exact current creator.
        self.check_channel_apply(operation, channel)
    }
}
