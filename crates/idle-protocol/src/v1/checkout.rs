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
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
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
#[derive(Clone, Debug, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct BoundRequest {
    /// Previously resolved checkout.
    pub binding: Binding,
    /// Requested action.
    pub operation: Operation,
}
