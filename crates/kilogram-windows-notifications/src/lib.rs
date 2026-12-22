//! Only the Windows shell boundary can call native notification APIs.
#[cfg(windows)]
#[allow(unsafe_code)]
mod native;

#[cfg(windows)]
pub use native::{Live, Outcome, bind_window, dispatch, foreground, probe_window};
