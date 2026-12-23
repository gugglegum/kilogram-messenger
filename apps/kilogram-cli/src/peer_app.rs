//! Typed product application boundary. Presenters never own an account writer.
pub use crate::peer_chat::desktop::ImageAccess;
pub use crate::peer_chat::desktop::notifications::{Availability as NotificationAvailability,
    Delivery as NotificationDelivery, Outcome as NotificationOutcome, View as NotificationView,
    WorkerPort as NotificationWorkerPort};
#[cfg(debug_assertions)]
pub use crate::peer_chat::desktop::notifications::FixtureReply as NotificationFixtureReply;
pub use crate::ordered_dialog::runtime2::notifications::{Body as NotificationBody, Card as NotificationCard, parse_token as notification_token};
pub use kilogram_state::indexed_dialog::notifications::{Change as NotificationChange, MuteTarget as NotificationMuteTarget, Update as NotificationUpdate};
pub use crate::peer_chat::desktop::{
    AccountView, ActionReceipt, AppHandle, ArchiveContent, ArchiveFileAction, ArchiveFileReply, ArchiveResult,
    ArchivedFile, ArchivedLocalCopy, ArchivedOriginal, ArchivedPage, SavedFileRef,
    CancelOffer, ChoiceRef, CloseReport, ContactRef,
    ContactSetup, ContactView, ConversationView, Decision, DecisionKind, DecisionOffer, DecisionView, DraftRef,
    DraftWrite, FileCard, FileStatus, HistoryAttachment, HistoryBatch, HistoryRow, Lifecycle, OpenOptions, OwnerView, PageRef, PendingSend,
    PresentedCancel, PresentedDecision, PresentedTarget, RecoveryWords, SendPresentation, SendRef,
    SendState, SendUpdate, TargetOffer,
    GroupAction, GroupCard, GroupDelivery, GroupExport, GroupFile, GroupFileAction, GroupIdentity, GroupImport, GroupInvitation, GroupMember, GroupPage, GroupPhase, GroupRoute, GroupRow, GroupsView, PresentedGroup,
    MessageVersion, RevisionAction, RevisionSelection, VersionPage,
    ReadingPage, ReadingRoomProjection, ReadingSelection, ReadingView,
    ReplyAction, ReplyCard, ReplyResult, ReplyTargetRow, ReactionView,
    ForwardAction, ForwardContent, ForwardResult, ForwardState, ForwardStatus,
    SearchPreview, SearchProgress, SearchView,
    ConversationFilesView, conversation_file_types,
    ScopedUpgradeAction, ScopedUpgradeView, ScopedInviteAction, ScopedInviteView, ScopedLink, ScopedRecoveryStatus,
    ScopedAdvanceAction, ScopedAdvanceView,
    ScopedDisclosureAction, ScopedDisclosureChoice, ScopedDisclosureEntry, ScopedDisclosureView,
};
pub use crate::ordered_dialog::runtime2::scoped_recovery::Operation as ScopedRecoveryOperation;
#[cfg(all(debug_assertions, feature = "verification-scoped-fixture"))]
pub use crate::peer_chat::desktop::{ReactionTestPort, ReplyTestPort};
use anyhow::{Result, ensure};
pub use kilogram_protocol::groups_v1::Delivery as GroupDeliveryState;
pub use kilogram_state::indexed_dialog::revisions::HistoryDisposition;
pub use kilogram_state::indexed_dialog::forwarding::{Selection as ForwardSelection, Source as ForwardSource};
pub use kilogram_state::indexed_dialog::reactions::RequestState as ReactionDelivery;
pub use kilogram_state::indexed_dialog::groups::HistoryOrigin as GroupHistoryOrigin;
pub use kilogram_state::indexed_dialog::reading::{Change as ReadingChange, Point as ReadingPoint,
    Summary as ReadingSummary, Target as ReadingTarget};
pub use kilogram_first_dialog::composer::{
    ContextBinding as DraftContext, Slot as DraftSlot, Snapshot as DraftSnapshot,
    Stamp as DraftStamp, Ticket as DraftTicket,
};
use std::path::{Path, PathBuf};

/// Fixed helper siblings, validated before the account worker starts.
#[derive(Clone, Debug)]
pub struct ToolPaths {
    pub(crate) cli: PathBuf,
    pub(crate) bootstrap: PathBuf,
}
impl ToolPaths {
    pub fn from_directory(directory: &Path) -> Result<Self> {
        ensure!(directory.is_absolute(), "Helper directory must be absolute");
        let paths = Self {
            cli: directory.join("kilogram-cli.exe"),
            bootstrap: directory.join("kilogram-bootstrap.exe"),
        };
        for path in [&paths.cli, &paths.bootstrap] {
            let metadata = std::fs::symlink_metadata(path)?;
            ensure!(
                metadata.is_file() && !metadata.file_type().is_symlink(),
                "Helper is not a regular file"
            );
            #[cfg(windows)]
            {
                use std::os::windows::fs::MetadataExt;
                ensure!(
                    metadata.file_attributes() & 0x400 == 0,
                    "Reparse helper refused"
                );
            }
        }
        Ok(paths)
    }
}

pub async fn run_terminal(
    home: PathBuf,
    join: Option<String>,
    relay: Option<String>,
    jsonl: bool,
) -> Result<()> {
    Box::pin(crate::peer_chat::run(home, join, relay, jsonl)).await
}

pub use crate::peer_chat::desktop::{LegacyRoomPreparationAction, LegacyRoomPreparationState, LegacyRoomPreparationView,
    RoomHolderChoice, RoomPolicyView, RoomPreparationAction, RoomPreparationView};

pub use crate::peer_chat::desktop::{RoomReplacementChoice, RoomReplacementView};
pub use kilogram_state::indexed_dialog::RecoveryScope;
