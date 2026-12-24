//! Fresh production OD2. One owner; no legacy Engine or component writer fallback.
use super::{
    admin as shared_admin,
    state::{hex, parse_id},
};
use anyhow::{Context, Result, ensure};
use kilogram_protocol::ordered_dialog_v2 as wire;
use kilogram_state::indexed_dialog as db;
use wire::{Id, Value, a, b, opt, u};
const MAX_CONTEXTS: usize = 2 * db::contacts::MAX_CONTEXTS;
fn context_index(context: u8) -> usize {
    if let Some(scoped) = db::scoped_context_index(context) {
        db::contacts::MAX_CONTEXTS + scoped
    } else if usize::from(context) < db::contacts::MAX_CONTEXTS {
        usize::from(context)
    } else {
        MAX_CONTEXTS
    }
}

fn logical_context_index(context: u8) -> usize {
    db::scoped_context_index(context).unwrap_or(usize::from(context))
}
pub mod admin;
pub mod account;
mod admission;
mod attachments;
mod file_transfer;
mod forwarding;
pub(crate) mod notifications;
mod groups_mls;
mod groups;
mod group_transfer;
pub mod config;
pub mod continuity;
mod data;
mod diagnostics;
pub mod discovery;
mod handshake;
mod hooks;
pub(crate) use hooks::group_presenter_barrier;
mod lan;
#[cfg(windows)]
pub mod lan_metadata;
#[cfg(windows)]
mod lan_runtime;
mod native;
mod network;
pub mod owner;
mod owner_idle;
mod owner_recovery;
mod recovery_readout;
mod room_preparation_stream;
mod room_policy_coordination_stream;
mod room_candidate_proposal_stream;
mod room_creator_readback_stream;
mod room_reader_stream;
mod room_member_issuer_probe_stream;
mod room_member_issuer_address_stream;
mod room_member_result_stream;
mod room_cut_stream;
mod room_resume_stream;
mod recovery_rehearsal;
mod recovery_bind;
mod recovery_preparation;
mod owner_recovery_preparation;
mod owner_recovery_proposal;
mod recovery_proposal;
mod recovery_topology;
mod account_rendezvous;
pub(crate) mod owner_scoped;
pub(crate) mod scoped_recovery;
mod scoped_rooms;
pub(crate) mod scoped_disclosure;
mod policy;
mod public_import;
mod resources;
mod reactions;
mod revisions;
mod replies;
pub(crate) mod search;
pub mod conversation_files;
pub mod runtime;
mod timing;
pub(super) mod window;

/// Use the same assigned-interface and prefix checks as fresh LAN startup.
pub fn verify_lan_interface(lan: wire::DirectLan2) -> Result<()> {
    lan::verify_interface(lan)
}

pub fn now() -> Result<u64> {
    if let Some(wall) = hooks::clock()? {
        return Ok(wall);
    }
    Ok(std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .context("ClockBlocked")?
        .as_secs())
}

pub(crate) fn scoped_advance_held(phase: &str) -> Result<bool> {
    Ok(hooks::load()?.scoped_advance_hold.as_deref() == Some(phase))
}
fn auth(xs: &[&wire::RootVerifiedCredential]) -> Vec<db::HistoryAuth> {
    xs.iter()
        .map(|c| (c.reference(), c.raw().to_vec()))
        .collect::<std::collections::BTreeMap<_, _>>()
        .into_iter()
        .map(|(id, bytes)| db::HistoryAuth { id, bytes })
        .collect()
}
