#![forbid(unsafe_code)]

pub mod canonical_sync_v2_runtime;
#[cfg(windows)]
pub mod account_recovery;
pub mod ordered_dialog;
mod peer_chat;
pub mod recovery_view;
pub mod peer_app;
pub mod terminal_chat;
pub mod terminal_setup;
