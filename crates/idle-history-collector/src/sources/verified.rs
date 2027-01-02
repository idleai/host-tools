//! Typed host entry point. The private collector never decodes a source context.

use super::{SourceError, SourceReply, SourceRequest, Sources, valid};
use serde::{Deserialize, Serialize};
use std::path::Path;

/// Current host-verified membership. Construct from the authority's validated binding
/// for this operation. Never accept these fields from the adapter's wire request.
#[derive(Clone)]
pub struct SourceContext {
    /// Stable workspace authority ID.
    pub workspace: String,
    /// Logical chain ID associated with the selected storage.
    pub chain: String,
    /// Authenticated member in this workspace.
    pub contributor_id: String,
    /// Authentication authority.
    pub issuer: String,
    /// Immutable account ID at that issuer.
    pub subject: String,
    /// Current revision of this member's authorization.
    pub membership_revision: u64,
}

impl std::fmt::Debug for SourceContext {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SourceContext").finish_non_exhaustive()
    }
}

/// Adapter request embedded inside a separately authenticated host operation.
#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VersionedRequest {
    /// Source command contract version, currently 1.
    pub version: u16,
    /// One reviewed operation.
    pub request: SourceRequest,
}

/// Result of a successful versioned host operation.
#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VersionedReply {
    /// Source command contract version.
    #[serde(deserialize_with = "supported_version")]
    pub version: u16,
    /// Durable state and any one-shot automatic candidate.
    pub reply: SourceReply,
}

const VERSION: u16 = 1;

fn supported_version<'de, D: serde::Deserializer<'de>>(decoder: D) -> Result<u16, D::Error> {
    match u16::deserialize(decoder)? {
        VERSION => Ok(VERSION),
        _ => Err(serde::de::Error::custom(SourceError::UnsupportedVersion)),
    }
}

impl SourceContext {
    fn namespace(&self) -> Result<String, SourceError> {
        let owner = [
            &self.workspace,
            &self.chain,
            &self.contributor_id,
            &self.issuer,
            &self.subject,
        ];
        if owner.iter().any(|value| !valid(value)) {
            return Err(SourceError::InvalidContext);
        }
        Ok(blake3::hash(&serde_json::to_vec(&owner)?)
            .to_hex()
            .to_string())
    }
}

impl Sources {
    /// Dispatch a versioned adapter request under current host authority.
    /// # Errors
    /// Rejects unsupported versions before accessing storage. Otherwise see
    /// [`Self::execute_verified`].
    pub fn execute_versioned(
        chain: &Path,
        context: &SourceContext,
        request: VersionedRequest,
    ) -> Result<VersionedReply, SourceError> {
        if request.version != VERSION {
            return Err(SourceError::UnsupportedVersion);
        }
        Ok(VersionedReply {
            version: VERSION,
            reply: Self::execute_verified(chain, context, request.request)?,
        })
    }

    /// Execute one operation while the host holds the verified membership current.
    /// The host must select the chain path and revalidate the original binding on
    /// every delivery, including delayed events and retries.
    /// # Errors
    /// Rejects invalid identities, changed membership, stale scope or cursor,
    /// unauthorized events, invalid transitions and storage failures.
    pub fn execute_verified(
        chain: &Path,
        context: &SourceContext,
        request: SourceRequest,
    ) -> Result<SourceReply, SourceError> {
        let create = matches!(request, SourceRequest::Register(_));
        if let SourceRequest::Register(super::Setup::Connect(registration)) = &request {
            super::validate(registration)?;
        }
        let store = Self::directory(
            chain,
            context.namespace()?,
            Some(context.membership_revision),
            create,
        )?;
        store.dispatch(request)
    }
}
