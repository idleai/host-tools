//! Host-side identity federation. An authenticated connection supplies only
//! a verified subject. The directory maps that subject to a workspace contributor.
//! Credentials, assertions, provider groups and role claims stay outside commands.

use super::{Command, Service};
use crate::{
    Error, Result,
    authority::{Principal, validation},
};
use idle_protocol::v1::identity::{
    ContributorId, ContributorIdentity, ExternalIdentity, Timestamp, WorkspaceId,
};
use serde_json::Value;

/// Authentication protocol selected by the embedding host.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Protocol {
    /// Use the exact issuer and stable subject from a verified ID token.
    Oidc,
    /// Use the identity provider entity ID and persistent, qualified subject.
    Saml,
    /// A distinct host-defined protocol namespace for another SSO mechanism.
    Other(String),
}

/// Trusted provider registration. Keep the realm stable across client restarts.
/// Separate tenants or relying parties with different subject namespaces.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Provider {
    /// Authentication scheme.
    pub protocol: Protocol,
    /// Exact trusted issuer or entity ID.
    pub issuer: String,
    /// Host-configured identity namespace within this issuer.
    pub realm: String,
}

impl Provider {
    /// Produce the same identity for directory invitations and verified connections.
    /// The namespace uses a versioned tuple to preserve case and delimiters.
    ///
    /// # Errors
    /// Refuses blank or oversized identifiers and control characters.
    pub fn identity(&self, subject: &str) -> Result<ExternalIdentity> {
        let (scheme, other) = match &self.protocol {
            Protocol::Oidc => ("oidc", None),
            Protocol::Saml => ("saml", None),
            Protocol::Other(name) => {
                validate(name)?;
                ("other", Some(name))
            }
        };
        for part in [self.issuer.as_str(), self.realm.as_str(), subject] {
            validate(part)?;
        }
        let namespace = serde_json::to_vec(&(scheme, other, &self.issuer, &self.realm))?;
        Ok(ExternalIdentity {
            issuer: format!("sso:v1:{}", blake3::hash(&namespace).to_hex()),
            subject: subject.to_owned(),
        })
    }
}

fn validate(value: &str) -> Result<()> {
    if value.trim() != value {
        return Err(Error::Invalid);
    }
    validation::id(value).map_err(|_error| Error::Invalid)
}

/// Output of an authentication library after provider-specific checks.
/// Construct only from a verified connection. No wire representation.
#[derive(Debug)]
pub struct VerifiedSubject {
    /// Actual issuer reported by the verifier.
    pub issuer: String,
    /// Stable subject within this provider's realm.
    pub subject: String,
    /// Exclusive authority-clock deadline in Unix milliseconds.
    pub expires_at: Timestamp,
}

/// The adapter belongs to the trusted host and is tied to one connection.
/// Never select an adapter or authenticate a caller from a command body.
pub trait IdentityProvider: Send + Sync {
    /// Pinned provider configuration for this connection.
    fn provider(&self) -> &Provider;

    /// Supply a current identity for the requested workspace. Use a supported
    /// verifier outside the authority. This lookup must be local and bounded.
    ///
    /// # Errors
    /// Refuse invalid, expired or signed-out sessions and unknown workspaces.
    fn verified_subject(&self, workspace: &WorkspaceId) -> Result<VerifiedSubject>;
}

/// Account links are host-managed and separate from workspace roles.
pub trait ContributorDirectory: Send + Sync {
    /// Resolve exactly one stable contributor, including intended invitees.
    ///
    /// # Errors
    /// Reject missing or ambiguous links. Never match by address or display name.
    fn resolve(
        &self,
        workspace: &WorkspaceId,
        identity: &ExternalIdentity,
    ) -> Result<ContributorId>;
}

/// Authenticated workspace caller, supplied by a trusted embedding adapter.
/// Every operation obtains a fresh identity and checks the local directory.
pub struct Connection<'a> {
    /// The provider for the authenticated transport.
    pub provider: &'a dyn IdentityProvider,
    /// Workspace-aware, verified identity links.
    pub directory: &'a dyn ContributorDirectory,
}

impl std::fmt::Debug for Connection<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Connection").finish_non_exhaustive()
    }
}

impl Connection<'_> {
    fn principal(&self, service: &Service) -> Result<Principal> {
        let workspace = service.authority.workspace_id();
        let registered = self.provider.provider();
        let verified = self.provider.verified_subject(workspace)?;
        if verified.issuer != registered.issuer {
            return Err(Error::Forbidden);
        }
        let authenticated_as = registered.identity(&verified.subject)?;
        let contributor_id = self.directory.resolve(workspace, &authenticated_as)?;
        validate(&contributor_id.0)?;
        if verified.expires_at.0 <= service.authority.now()? {
            return Err(Error::Expired);
        }
        Ok(Principal {
            contributor: ContributorIdentity {
                contributor_id,
                authenticated_as,
            },
            runtime: None,
        })
    }

    /// Run a workspace command on the existing writer, including pre-membership
    /// acceptance. Owner-only process and peer controls are unavailable here.
    ///
    /// # Errors
    /// Returns authentication, membership, revision and persistence failures.
    pub async fn call(&self, service: &mut Service, command: Command) -> Result<Value> {
        let principal = self.principal(service)?;
        if let Command::BindWorkspace(selection) = command {
            return super::value(
                &service
                    .authority
                    .bind_workspace_async(&principal, selection)
                    .await?,
            );
        }
        if let Command::Bound(request) = command {
            return service.authority.bound_async(&principal, *request).await;
        }
        if let Command::AcceptReviewedInvitation(request) = command {
            return service.authority.accept_reviewed(&principal, request);
        }
        if let Command::AcceptWorkspaceInvitation {
            workspace,
            invitation_id,
            expected_revision,
        } = command
        {
            return service.authority.accept_workspace_invitation(
                &principal,
                &workspace,
                invitation_id,
                expected_revision,
            );
        }
        Err(Error::Forbidden)
    }
}
