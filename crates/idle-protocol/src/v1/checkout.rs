//! Host-resolved, window-specific checkout contexts for the local service.
use super::{
    api::Request,
    identity::{ChainRef, ContributorIdentity, RepositoryId, Revision, WorkspaceId},
    preferences::PreferenceCommand,
    roster::RosterCommand,
    standalone::Mutation,
};
use serde::{Deserialize, Serialize};

/// Resolve again on every location or account change, even when returning.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct Selection {
    /// Checkout contract version, currently 1.
    pub version: u16,
    /// Opaque client window identity.
    pub window: String,
}

/// A private response correlation stamp. Never grants access.
#[derive(Clone, Eq, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct Binding {
    /// Checkout contract version.
    pub version: u16,
    /// Owning window.
    pub window: String,
    /// Unique for each selection, including returns to the same location.
    pub generation: String,
    /// Logical authority.
    pub workspace: WorkspaceId,
    /// Authored manifest identity, reusable across clones.
    pub manifest: WorkspaceId,
    /// Repository attachment.
    pub repository: RepositoryId,
    /// Logical history identity.
    pub chain: ChainRef,
    /// Authenticated account and member.
    pub contributor: ContributorIdentity,
    /// Current member record.
    pub membership_revision: Revision,
    /// Confirmed authored files digest.
    pub configuration_revision: String,
    /// Canonical local checkout path.
    pub worktree: String,
    /// Short local branch name, absent at detached HEAD.
    pub branch: Option<String>,
    /// Exact commit, absent only on an unborn branch.
    pub head: Option<String>,
}

impl std::fmt::Debug for Binding {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Binding").finish_non_exhaustive()
    }
}

/// Operation requiring a current checkout.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(tag = "kind", content = "data", rename_all = "snake_case")]
pub enum Operation {
    /// Check a delayed read before presenting its result.
    Validate,
    /// Read the authenticated snapshot.
    Snapshot,
    /// Read authored definitions.
    Configuration,
    /// Conditional authority write.
    Mutate(Box<Request<Mutation>>),
    /// Private workspace settings.
    Preferences(PreferenceCommand),
    /// Membership administration.
    Roster(RosterCommand),
    /// Find an occupied worktree or report whether a clean switch is possible.
    Locate(String),
    /// Release one window.
    Close,
}

/// Submit the original stamp unchanged with each operation.
#[derive(Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct BoundRequest {
    /// Previously resolved checkout.
    pub binding: Binding,
    /// Requested action.
    pub operation: Operation,
}

impl std::fmt::Debug for BoundRequest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("BoundRequest").finish_non_exhaustive()
    }
}

/// The result of a successful checkout call. Match the stamp before using the payload.
#[derive(Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct BoundReply<T> {
    /// Original verified selection.
    pub binding: Binding,
    /// Result of the corresponding operation.
    pub result: T,
}

impl<T> std::fmt::Debug for BoundReply<T> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("BoundReply").finish_non_exhaustive()
    }
}

/// Private roster available to authorized managers.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct RosterSnapshot {
    /// Current and revoked workspace members.
    pub memberships: Vec<super::Record<super::membership::Membership>>,
    /// Pending and resolved workspace invitations.
    pub invitations: Vec<super::Record<super::membership::Invitation>>,
}

/// Reply shapes for the checkout v1 schema. Clients can decode the expected
/// payload directly using a concrete type parameter on [`BoundReply`].
#[derive(Clone, Debug, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(untagged)]
pub enum CheckoutResult {
    /// Successful validation, close or missing private document.
    Empty,
    /// Snapshot for the authenticated audience.
    Snapshot(Box<super::standalone::RepositorySnapshot>),
    /// Authored files.
    Configuration(Box<super::workspace_config::WorkspaceConfiguration>),
    /// Conditional mutation result.
    Mutation(Box<super::api::Response<super::standalone::MutationResult>>),
    /// Private settings.
    Preferences(Box<super::Record<super::preferences::Preferences>>),
    /// Member and invitation lists.
    Roster(RosterSnapshot),
    /// Changed invitation.
    Invitation(Box<super::Record<super::membership::Invitation>>),
    /// Changed member.
    Member(super::Record<super::membership::Membership>),
    /// Branch location.
    Location(Location),
}

/// An occupied branch resolves to a worktree. A free branch returns null.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct Location {
    /// Canonical path when this branch has a checkout.
    #[serde(deserialize_with = "Option::<String>::deserialize")]
    #[cfg_attr(
        feature = "schema",
        schemars(required, schema_with = "occupied_schema")
    )]
    pub occupied: Option<String>,
}

#[cfg(feature = "schema")]
fn occupied_schema(_generator: &mut schemars::SchemaGenerator) -> schemars::Schema {
    schemars::json_schema!({"type":["string","null"]})
}

/// A recipient can accept before becoming a member. Caller identity comes
/// from the host connection. Preserve all fields for an uncertain retry.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct Acceptance {
    /// Intended workspace.
    pub workspace: WorkspaceId,
    /// Invitation under review.
    pub invitation_id: super::identity::InvitationId,
    /// Revision reviewed by this recipient.
    pub expected_revision: Revision,
    /// Unique logical request.
    pub request_id: super::identity::RequestId,
    /// First-receipt deadline.
    pub expires_at: super::identity::Timestamp,
}
