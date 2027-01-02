//! Host-side identity federation. An authenticated connection supplies only
//! a verified subject. The directory maps that subject to a workspace contributor.
//! Credentials, assertions, provider groups and role claims stay outside commands.

mod audit;
mod directory;
mod session;
use super::{Command, Service};
use crate::{
    Error, Result,
    authority::{Authority, DispatchReply, Principal, validation},
};
pub use audit::{AuditEvent, AuditSink, Journal, OperationKind, Outcome};
pub use directory::AccountDirectory;
use idle_protocol::v1::identity::{
    ContributorId, ContributorIdentity, ExternalIdentity, Timestamp, WorkspaceId,
};
use serde_json::Value;
pub use session::MemberSession;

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
#[derive(Clone, Eq, PartialEq)]
pub struct Provider {
    /// Authentication scheme.
    pub protocol: Protocol,
    /// Exact trusted issuer or entity ID.
    pub issuer: String,
    /// Host-configured identity namespace within this issuer.
    pub realm: String,
    /// Expected client ID or service provider audience for this relying party.
    pub audience: String,
}

impl std::fmt::Debug for Provider {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Provider").finish_non_exhaustive()
    }
}

impl Provider {
    /// Produce the same identity for directory invitations and verified connections.
    /// The namespace uses a versioned tuple to preserve case and delimiters.
    ///
    /// # Errors
    /// Refuses blank or oversized identifiers and control characters.
    pub fn identity(&self, subject: &str) -> Result<ExternalIdentity> {
        for part in [
            self.issuer.as_str(),
            self.realm.as_str(),
            self.audience.as_str(),
            subject,
        ] {
            validate(part)?;
        }
        let (scheme, other) = match &self.protocol {
            Protocol::Oidc => {
                let url = url::Url::parse(&self.issuer).map_err(|_error| Error::Invalid)?;
                if url.scheme() != "https"
                    || !url.has_host()
                    || url.query().is_some()
                    || url.fragment().is_some()
                    || !url.username().is_empty()
                    || url.password().is_some()
                    || !subject.is_ascii()
                    || subject.len() > 255
                {
                    return Err(Error::Invalid);
                }
                ("oidc", None)
            }
            Protocol::Saml => ("saml", None),
            Protocol::Other(name) => {
                validate(name)?;
                ("other", Some(name))
            }
        };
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
pub struct VerifiedSubject {
    /// Actual verified issuer, protocol, realm and selected recipient.
    pub provider: Provider,
    /// Stable subject within this provider's realm.
    pub subject: String,
    /// Exclusive authority-clock deadline in Unix milliseconds.
    pub expires_at: Timestamp,
}

impl std::fmt::Debug for VerifiedSubject {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("VerifiedSubject").finish_non_exhaustive()
    }
}

/// The adapter belongs to the trusted host and is tied to one connection.
/// Never select an adapter or authenticate a caller from a command body.
pub trait IdentityProvider: Send + Sync {
    /// Opaque host lifetime for a login. Stateless integrations may omit it.
    fn lifetime(&self) -> Option<uuid::Uuid> {
        None
    }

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
    provider: &'a dyn IdentityProvider,
    directory: &'a dyn ContributorDirectory,
    audit: &'a dyn AuditSink,
}

impl std::fmt::Debug for Connection<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Connection").finish_non_exhaustive()
    }
}

impl<'a> Connection<'a> {
    /// Attach a trusted session, workspace directory and bounded audit sink.
    #[must_use]
    pub fn new(
        provider: &'a dyn IdentityProvider,
        directory: &'a dyn ContributorDirectory,
        audit: &'a dyn AuditSink,
    ) -> Self {
        Self {
            provider,
            directory,
            audit,
        }
    }

    fn principal(&self, authority: &Authority) -> Result<Principal> {
        let workspace = authority.workspace_id();
        let registered = self.provider.provider();
        let verified = self.provider.verified_subject(workspace)?;
        if &verified.provider != registered {
            return Err(Error::Forbidden);
        }
        if verified.expires_at.0 <= authority.now()? {
            return Err(Error::Expired);
        }
        let authenticated_as = registered.identity(&verified.subject)?;
        let contributor_id = self.directory.resolve(workspace, &authenticated_as)?;
        validate(&contributor_id.0)?;
        if verified.expires_at.0 <= authority.now()? {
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

    /// Report the host's actual intake decision after validating the original
    /// binding. This event is separate from the workspace checkout decision.
    pub fn record_source(&self, binding: &idle_protocol::v1::checkout::Binding, outcome: Outcome) {
        self.audit.record(AuditEvent {
            workspace: &binding.workspace,
            actor: Some(&binding.contributor.contributor_id),
            operation: OperationKind::Source,
            outcome,
        });
    }

    /// Run a workspace command on the existing writer, including pre-membership
    /// acceptance. Owner-only process and peer controls are unavailable here.
    ///
    /// # Errors
    /// Returns authentication, membership, revision and persistence failures.
    pub async fn call(&self, service: &mut Service, command: Command) -> Result<Value> {
        let mut audit = audit::Pending::new(self.audit, service.authority.workspace_id(), &command);
        let result = match self.principal(&service.authority) {
            Ok(principal) => {
                audit.identify(&principal.contributor.contributor_id);
                self.dispatch(&mut service.authority, &principal, command)
                    .await
            }
            Err(error) => Err(error),
        };
        audit.complete(&result);
        result.map(DispatchReply::into_value)
    }

    async fn dispatch(
        &self,
        authority: &mut Authority,
        principal: &Principal,
        command: Command,
    ) -> Result<DispatchReply> {
        let recheck = |current: &Authority| {
            if self.principal(current)?.contributor != principal.contributor {
                return Err(Error::Forbidden);
            }
            Ok(())
        };
        if let Command::BindWorkspace(selection) = command {
            return super::value(
                &authority
                    .bind_checked(principal, selection, self.provider.lifetime(), recheck)
                    .await?,
            )
            .map(DispatchReply::Returned);
        }
        if let Command::Bound(request) = command {
            return authority
                .bound_checked(principal, *request, self.provider.lifetime(), recheck)
                .await;
        }
        if let Command::AcceptReviewedInvitation(request) = command {
            return authority
                .accept_reviewed(principal, request)
                .map(DispatchReply::Returned);
        }
        if let Command::AcceptWorkspaceInvitation {
            workspace,
            invitation_id,
            expected_revision,
        } = command
        {
            return authority
                .accept_workspace_invitation(
                    principal,
                    &workspace,
                    invitation_id,
                    expected_revision,
                )
                .map(DispatchReply::Returned);
        }
        Err(Error::Forbidden)
    }
}
