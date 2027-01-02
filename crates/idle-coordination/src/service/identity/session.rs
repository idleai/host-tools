//! A host-owned login lifetime scoped to one workspace.
use super::{IdentityProvider, Protocol, Provider, Service, VerifiedSubject};
use crate::{Error, Result};
use idle_protocol::v1::identity::WorkspaceId;
use uuid::Uuid;

impl Provider {
    /// Pin a public-cloud Entra v2 client. The tenant and client come from
    /// managed configuration, independent of any interactive sign-in.
    ///
    /// # Errors
    /// Refuses absent, invalid or nil directory and application IDs.
    pub fn entra(tenant: &str, client: &str) -> Result<Self> {
        let id = |value: &str| {
            Uuid::parse_str(value)
                .ok()
                .filter(|uuid| !uuid.is_nil())
                .ok_or(Error::Invalid)
        };
        let tenant = id(tenant)?;
        let client = id(client)?;
        Ok(Self {
            protocol: Protocol::Oidc,
            issuer: format!("https://login.microsoftonline.com/{tenant}/v2.0"),
            realm: format!("{tenant}/{client}"),
            audience: client.to_string(),
        })
    }
}

/// One verified login shared by an account's windows on a single writer.
/// Keep this object in the embedding host. End it on logout or account change.
/// Opening a new login never grants access to the previous login's windows.
pub struct MemberSession {
    registration: Provider,
    workspace: WorkspaceId,
    lifetime: Uuid,
    current: Option<VerifiedSubject>,
}

impl std::fmt::Debug for MemberSession {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MemberSession").finish_non_exhaustive()
    }
}

impl MemberSession {
    /// Begin a login after the platform verifier returns. Membership and
    /// directory decisions still occur on every command.
    ///
    /// # Errors
    /// Refuses mismatched, invalid or expired identities.
    pub fn start(
        service: &Service,
        registration: Provider,
        verified: VerifiedSubject,
    ) -> Result<Self> {
        Self::validate(service, &registration, &verified)?;
        Ok(Self {
            registration,
            workspace: service.authority.workspace_id().clone(),
            lifetime: Uuid::new_v4(),
            current: Some(verified),
        })
    }

    fn validate(service: &Service, expected: &Provider, verified: &VerifiedSubject) -> Result<()> {
        if *expected != verified.provider {
            return Err(Error::Forbidden);
        }
        let _identity = expected.identity(&verified.subject)?;
        if verified.expires_at.0 <= service.authority.now()? {
            return Err(Error::Expired);
        }
        Ok(())
    }

    /// Replace the verified deadline without changing the account or lifetime.
    /// A refused refresh ends the login and retires its selections.
    ///
    /// # Errors
    /// A new interactive login is required after expiry, logout or account change.
    pub fn renew(&mut self, service: &mut Service, verified: VerifiedSubject) -> Result<()> {
        if service.authority.workspace_id() != &self.workspace {
            return Err(Error::Forbidden);
        }
        let result = self
            .current
            .as_ref()
            .ok_or(Error::Expired)
            .and_then(|prior| {
                Self::validate(service, &self.registration, prior)?;
                Self::validate(service, &self.registration, &verified)?;
                if prior.subject != verified.subject {
                    return Err(Error::Forbidden);
                }
                Ok(())
            });
        if let Err(error) = result {
            self.end(service);
            return Err(error);
        }
        self.current = Some(verified);
        Ok(())
    }

    /// Sign out every window of this login, leaving other callers untouched.
    pub fn end(&mut self, service: &mut Service) {
        self.current = None;
        service.authority.retire_login(self.lifetime);
    }
}

impl IdentityProvider for MemberSession {
    fn lifetime(&self) -> Option<Uuid> {
        Some(self.lifetime)
    }

    fn provider(&self) -> &Provider {
        &self.registration
    }

    fn verified_subject(&self, workspace: &WorkspaceId) -> Result<VerifiedSubject> {
        if workspace != &self.workspace {
            return Err(Error::Forbidden);
        }
        let current = self.current.as_ref().ok_or(Error::Expired)?;
        Ok(VerifiedSubject {
            provider: self.registration.clone(),
            subject: current.subject.clone(),
            expires_at: current.expires_at,
        })
    }
}
