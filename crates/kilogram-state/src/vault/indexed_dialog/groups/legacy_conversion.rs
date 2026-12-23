//! Durable Legacy conversion decisions while the old room remains readable.
use super::*;
use super::recovery::retained_key;
use kilogram_protocol::{
    legacy_room_conversion_v1 as conversion, scoped_room_admission_v2::AdmissionOrigin,
};

mod stage;
mod conversion_choices;
mod coordinator;
mod coordinator_progress;
pub use coordinator_progress::CoordinatorProgress;
mod observations;
mod prepare_read;
pub use conversion_choices::LegacyConversionChoices;
pub use coordinator::StoreLegacyConversionChoices;
pub use observations::{ObservedLegacyConversion, StoreObservedLegacyConversion};
pub(in crate::vault::indexed_dialog) const PREPARE_LIMIT: usize = coordinator::COORDINATOR_CAP + 4096;
mod vote;
mod record_effect;
mod anchor;
pub use vote::{LegacyConversionVote, StoreLegacyConversionVote};
mod persist;
mod finish;
mod boundary;
use stage::{STAGED, MAX_STAGE};
pub use stage::{ConversionTurn, LegacyRoomConversion, LocalConversionStage};
pub use persist::{CancelLegacyConversion, StoreLegacyConversion};
pub use finish::{FinishLegacyRoomConversion, LegacyConversionNotice, LegacyConversionResult};

pub(in crate::vault::indexed_dialog) const STORE_LIMIT: usize = MAX_STAGE + 4096;
pub(in crate::vault::indexed_dialog) const FINISH_LIMIT: usize = super::OPERATION_LIMIT + group::MAX_CONTROL;
