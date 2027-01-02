//! Dispatch read-only source operations on the running workspace writer.
//! The embedding host owns the authenticated connection and account permissions.

use idle_coordination::{
    Error,
    service::{
        Command, Service,
        identity::{Connection, Outcome},
    },
};
use idle_history_collector::sources::{
    SourceContext, SourceError, SourceRequest, Sources, VersionedReply, VersionedRequest,
};
use idle_protocol::v1::checkout::{Binding, BoundReply, BoundRequest, Operation};
use tokio_util::sync::CancellationToken;

/// The host selects the connection independently of adapter payloads.
#[derive(Debug)]
pub enum Caller<'a> {
    /// Local principal already authenticated by the private service.
    Local,
    /// A member authenticated by an embedding host.
    Member(Connection<'a>),
}

/// Distinguish an expired selection or permission from a source conflict.
#[derive(Debug)]
pub enum IntakeError {
    /// Membership, authentication, checkout or account authorization failed.
    Authority(Error),
    /// The collector refused the request or could not persist it.
    Source(SourceError),
}

impl std::fmt::Display for IntakeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Authority(error) => error.fmt(f),
            Self::Source(error) => error.fmt(f),
        }
    }
}
impl std::error::Error for IntakeError {}

impl Caller<'_> {
    async fn validate(&self, service: &mut Service, binding: &Binding) -> Result<(), Error> {
        let check = Command::Bound(Box::new(BoundRequest {
            binding: binding.clone(),
            operation: Operation::Validate,
        }));
        let _confirmed = match self {
            Self::Local => service.call(check, &CancellationToken::new()).await,
            Self::Member(connection) => connection.call(service, check).await,
        }?;
        Ok(())
    }

    /// Release a delayed read only to its originating selection. Supply the
    /// destination window's current binding independently of the original reply.
    /// The caller must also discard the result if the window changes while awaiting.
    ///
    /// # Errors
    /// Refuses a different destination, expired login, revoked membership or
    /// changed checkout, even if the window has not yet observed the change.
    pub async fn complete_read<T>(
        &self,
        service: &mut Service,
        selected: &Binding,
        reply: BoundReply<T>,
    ) -> Result<T, Error> {
        if selected != &reply.binding {
            return Err(Error::Conflict);
        }
        self.validate(service, selected).await?;
        Ok(reply.result)
    }

    /// Recheck the original binding and the host's source permission immediately
    /// before admission. The policy must verify the authenticated account, its
    /// read scope and the requested action against current host-owned grants.
    /// The exclusive service borrow spans the final check and durable write.
    ///
    /// # Errors
    /// Returns a typed refusal without advancing the cursor on rejected intake.
    pub async fn source(
        &self,
        service: &mut Service,
        binding: &Binding,
        request: VersionedRequest,
        authorized: impl FnOnce(&Binding, &SourceRequest) -> bool,
    ) -> Result<VersionedReply, IntakeError> {
        self.validate(service, binding)
            .await
            .map_err(IntakeError::Authority)?;
        if !authorized(binding, &request.request) {
            if let Self::Member(connection) = self {
                connection.record_source(binding, Outcome::Refused(Error::Forbidden));
            }
            return Err(IntakeError::Authority(Error::Forbidden));
        }
        let account = &binding.contributor;
        let context = SourceContext {
            workspace: binding.workspace.0.clone(),
            chain: binding.chain.0.clone(),
            contributor_id: account.contributor_id.0.clone(),
            issuer: account.authenticated_as.issuer.clone(),
            subject: account.authenticated_as.subject.clone(),
            membership_revision: binding.membership_revision.0,
        };
        let result = Sources::execute_versioned(&service.engine.chain, &context, request);
        if let Self::Member(connection) = self {
            connection.record_source(
                binding,
                if result.is_ok() {
                    Outcome::Returned
                } else {
                    Outcome::SourceRefused
                },
            );
        }
        result.map_err(IntakeError::Source)
    }
}
