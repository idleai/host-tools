//! Workspace membership administration, independent of device pairing.
use super::{
    identity::{ContributorId, InvitationId, Revision},
    membership::{MembershipCommand, Role},
};
use serde::{Deserialize, Serialize};

/// One reviewed recipient per operation. The caller supplies no actor credentials.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(
    tag = "kind",
    content = "data",
    rename_all = "snake_case",
    deny_unknown_fields
)]
pub enum RosterCommand {
    /// List members and invitation states for administrators.
    Snapshot,
    /// Submit a reviewed role change, invitation or acceptance.
    Manage(MembershipCommand),
    /// Confirm another delivery of an existing unexpired invitation.
    Resend {
        /// Original invitation.
        invitation_id: InvitationId,
        /// Revision shown during review.
        expected_revision: Revision,
    },
    /// Activate an already resolved directory identity.
    Add {
        /// Stable directory entry.
        contributor_id: ContributorId,
        /// Workspace metadata role, with Member representing Editor.
        role: Role,
    },
}
