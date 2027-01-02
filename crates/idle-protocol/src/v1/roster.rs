//! Workspace membership administration, independent of device pairing.
use super::{
    identity::{ContributorId, InvitationId, RequestId, Revision, Timestamp},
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
    /// Retry the identical command with the same authenticated account and checkout.
    /// After the deadline, refresh the roster before submitting a new review.
    Reviewed {
        /// Caller-generated key, unique across this contributor's workspace requests.
        request_id: RequestId,
        /// Authority-clock request deadline, at most 24 hours ahead.
        expires_at: Timestamp,
        /// One confirmed mutation.
        change: RosterChange,
    },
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

/// A mutation eligible for durable replay. Legacy commands without a request ID
/// require a fresh snapshot after a lost reply.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(
    tag = "kind",
    content = "data",
    rename_all = "snake_case",
    deny_unknown_fields
)]
pub enum RosterChange {
    /// Revise the proposed role without granting membership or resending.
    ChangeInvitationRole {
        /// Pending invitation under review.
        invitation_id: InvitationId,
        /// Revision shown during review.
        expected_revision: Revision,
        /// Proposed metadata role, with Member representing Editor.
        role: Role,
    },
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
