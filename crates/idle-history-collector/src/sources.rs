//! Scoped intake for read-only provider adapters on the trusted local host.
//! Each registration serializes edits with final admission and cursor publication.
mod admission;
mod error;
mod verified;

pub use error::SourceError;
pub use verified::{SourceContext, VersionedReply, VersionedRequest};
#[cfg(test)]
mod tests;
#[cfg(test)]
mod verified_tests;

use editchain_store::durable::atomic_write;
use serde::{Deserialize, Serialize};
use std::{
    fs, io,
    path::{Path, PathBuf},
};

/// Reviewed account and scope. Account references are local aliases only.
#[derive(Debug, Deserialize, Serialize, Eq, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Registration {
    /// Stable adapter name.
    pub provider: String,
    /// Alias in the host's account store.
    pub account_ref: String,
    /// Exact provider location identifiers.
    pub locations: Vec<String>,
    /// Exact allowed event types.
    pub event_types: Vec<String>,
}

/// Provider event before admission.
#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Event {
    /// Origin within the reviewed scope.
    pub location: String,
    /// Provider event category.
    pub event_type: String,
    /// Stable provider identifier.
    pub native_id: String,
    /// Provider revision.
    pub revision: String,
    /// Event time, independent of receipt order.
    pub event_ms: u64,
    /// Unmodified text supplied by the adapter.
    pub payload: String,
}

/// Revision-checked operation for an existing registration.
#[derive(Debug, Deserialize, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum Action {
    /// Inspect the current checkpoint.
    #[serde(deserialize_with = "empty_action")]
    Status,
    /// Suspend new admissions.
    #[serde(deserialize_with = "empty_action")]
    Pause,
    /// Restart a paused source.
    #[serde(deserialize_with = "empty_action")]
    Resume,
    /// Withdraw access permanently until explicit reconnection.
    #[serde(deserialize_with = "empty_action")]
    Disconnect,
    /// Confirm the retained scope after membership changes. Requires explicit resume.
    Reaffirm {
        /// Existing locations reviewed by the current member.
        locations: Vec<String>,
        /// Existing event types reviewed by the current member.
        event_types: Vec<String>,
    },
    /// Explicitly approve a new scope after disconnection.
    Reconnect {
        /// Confirmed locations.
        locations: Vec<String>,
        /// Confirmed event types.
        event_types: Vec<String>,
    },
    /// Confirm a new authorized scope.
    Scope {
        /// Replacement location set.
        locations: Vec<String>,
        /// Replacement event type set.
        event_types: Vec<String>,
    },
    /// Record a labeled example without moving the live cursor.
    Test {
        /// Test record.
        event: Event,
    },
    /// Commit exactly one provider observation.
    Intake {
        /// Previously read checkpoint.
        after: Option<String>,
        /// Checkpoint covered by this event.
        cursor: String,
        /// Live record.
        event: Event,
    },
}

// Internally tagged unit variants otherwise silently discard extra fields.
fn empty_action<'de, D: serde::Deserializer<'de>>(decoder: D) -> Result<(), D::Error> {
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Empty {}
    Empty::deserialize(decoder).map(|Empty {}| ())
}

/// Local adapter command. Only the trusted host may install a registration.
#[derive(Debug, Deserialize, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum SourceRequest {
    /// Recover current state without needing a source ID or a previous scope.
    Lookup {
        /// Stable adapter name.
        provider: String,
        /// Alias in the host's account store.
        account_ref: String,
    },
    /// Initial setup.
    #[serde(untagged)]
    Register(Setup),
    /// Operation bound to a registration revision.
    #[serde(untagged, deserialize_with = "decode_change")]
    Change {
        /// Host-issued stable identity.
        source_id: String,
        /// Reviewed registration revision.
        expected: u64,
        /// Requested change.
        #[serde(flatten)]
        action: Action,
    },
}

// The flattened action checks its own fields. Serde cannot combine flatten
// with the outer deny_unknown_fields used by lookup.
fn decode_change<'de, D: serde::Deserializer<'de>>(
    decoder: D,
) -> Result<(String, u64, Action), D::Error> {
    #[derive(Deserialize)]
    struct Change {
        source_id: String,
        expected: u64,
        #[serde(flatten)]
        action: Action,
    }
    let change = Change::deserialize(decoder)?;
    Ok((change.source_id, change.expected, change.action))
}

/// Confirmed setup command.
#[derive(Debug, Deserialize, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Setup {
    /// Create an initially connected registration.
    Connect(Registration),
}

/// Read-only lifecycle independent of any execution right.
#[derive(Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    /// May admit records in scope.
    Connected,
    /// Retained but suspended.
    Paused,
    /// The current membership must explicitly reaffirm or withdraw this scope.
    ReviewRequired,
    /// Withdrawn.
    Disconnected,
}

/// Confirmed state after the operation.
#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct SourceReply {
    /// Stable registration key.
    pub source_id: String,
    /// Monotonically increasing registration revision.
    pub revision: u64,
    /// Current lifecycle.
    pub status: Status,
    /// Last durable live checkpoint.
    pub cursor: Option<String>,
    /// Reviewed configuration, never persisted in history.
    pub registration: Registration,
    /// Newly admitted live observation ID, absent for samples and replays.
    pub automatic: Option<String>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct VerifiedState {
    version: u16,
    membership_revision: u64,
    reply: SourceReply,
}

impl VerifiedState {
    fn checked(
        mut self,
        revision: u64,
        action: Option<&Action>,
    ) -> Result<SourceReply, SourceError> {
        if self.version != 2 {
            return Err(SourceError::UnsupportedVersion);
        }
        if self.reply.status == Status::ReviewRequired {
            return Err(SourceError::InvalidState);
        }
        if self.membership_revision == revision {
            if matches!(action, Some(Action::Reaffirm { .. })) {
                return Err(SourceError::InvalidTransition);
            }
            return Ok(self.reply);
        }
        if revision < self.membership_revision
            || !matches!(
                action,
                Some(
                    Action::Status
                        | Action::Disconnect
                        | Action::Reaffirm { .. }
                        | Action::Reconnect { .. }
                )
            )
        {
            return Err(SourceError::MembershipConflict);
        }
        if matches!(action, Some(Action::Status)) && self.reply.status != Status::Disconnected {
            self.reply.status = Status::ReviewRequired;
        }
        Ok(self.reply)
    }
}

/// Host-owned source store. Only legacy checkout-bound handles can be retained.
#[derive(Debug)]
pub struct Sources {
    chain: PathBuf,
    root: PathBuf,
    namespace: String,
    membership_revision: Option<u64>,
}

fn valid(value: &str) -> bool {
    !value.trim().is_empty() && value.len() <= 1024 && !value.chars().any(char::is_control)
}

fn validate(scope: &Registration) -> Result<(), SourceError> {
    if !valid(&scope.provider)
        || !valid(&scope.account_ref)
        || [&scope.locations, &scope.event_types]
            .iter()
            .any(|list| list.is_empty() || list.len() > 256 || !list.iter().all(|name| valid(name)))
    {
        return Err(SourceError::InvalidScope);
    }
    Ok(())
}

impl Sources {
    /// Bind a legacy collector to checkout-local storage. Workspace hosts use
    /// [`Self::execute_versioned`] instead.
    /// # Errors
    /// Returns filesystem failures and invalid private directories.
    pub fn open(chain: &Path, workspace: &Path) -> io::Result<Self> {
        let workspace = blake3::hash(workspace.canonicalize()?.as_os_str().as_encoded_bytes())
            .to_hex()
            .to_string();
        Self::directory(&chain.canonicalize()?, workspace, None, true).map_err(io::Error::other)
    }

    fn directory(
        chain: &Path,
        namespace: String,
        membership_revision: Option<u64>,
        create: bool,
    ) -> Result<Self, SourceError> {
        let version = if membership_revision.is_some() { 2 } else { 1 };
        let root = chain.join(format!("sources-v{version}-{namespace}"));
        if create {
            fs::create_dir_all(&root)?;
        } else if !root.try_exists()? {
            return Err(SourceError::NotFound);
        }
        if !root.symlink_metadata()?.is_dir() {
            return Err(SourceError::InvalidState);
        }
        Ok(Self {
            chain: chain.canonicalize()?,
            root: root.canonicalize()?,
            namespace,
            membership_revision,
        })
    }

    /// Execute on the isolated legacy checkout channel.
    /// # Errors
    /// Rejects stale revisions, forbidden events, incompatible transitions or storage failure.
    pub fn execute(&self, request: SourceRequest) -> io::Result<SourceReply> {
        self.dispatch(request).map_err(io::Error::other)
    }

    fn id(&self, provider: &str, account_ref: &str) -> Result<String, SourceError> {
        if !valid(provider) || !valid(account_ref) {
            return Err(SourceError::InvalidScope);
        }
        let domain = if self.membership_revision.is_some() {
            "source-v2"
        } else {
            "source-v1"
        };
        Ok(blake3::hash(&serde_json::to_vec(&(
            domain,
            &self.namespace,
            provider,
            account_ref,
        ))?)
        .to_hex()
        .to_string())
    }

    fn load(&self, id: &str, action: Option<&Action>) -> Result<SourceReply, SourceError> {
        if id.len() != 64
            || !id
                .bytes()
                .all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase())
        {
            return Err(SourceError::InvalidId);
        }
        let bytes = match fs::read(self.root.join(id)) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                return Err(SourceError::NotFound);
            }
            result => result?,
        };
        let state = if let Some(revision) = self.membership_revision {
            let saved: VerifiedState = serde_json::from_slice(&bytes)?;
            saved.checked(revision, action)?
        } else {
            serde_json::from_slice(&bytes)?
        };
        let reg = &state.registration;
        if state.source_id != id
            || self.id(&reg.provider, &reg.account_ref)? != id
            || state.automatic.is_some()
            || state.revision == 0
        {
            return Err(SourceError::InvalidState);
        }
        validate(reg)?;
        Ok(state)
    }

    fn dispatch(&self, request: SourceRequest) -> Result<SourceReply, SourceError> {
        let lock = fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(self.root.join("owner.lock"))?;
        match lock.try_lock() {
            Ok(()) => {}
            Err(fs::TryLockError::WouldBlock) => return Err(SourceError::Busy),
            Err(fs::TryLockError::Error(error)) => return Err(error.into()),
        }
        let mut state = match request {
            SourceRequest::Lookup {
                provider,
                account_ref,
            } => {
                return self.load(&self.id(&provider, &account_ref)?, Some(&Action::Status));
            }
            SourceRequest::Register(Setup::Connect(registration)) => {
                validate(&registration)?;
                let source_id = self.id(&registration.provider, &registration.account_ref)?;
                if self.root.join(&source_id).try_exists()? {
                    let current = self.load(&source_id, None)?;
                    if current.registration != registration {
                        return Err(SourceError::ScopeConflict);
                    }
                    return Ok(current);
                }
                SourceReply {
                    source_id,
                    registration,
                    revision: 1,
                    status: Status::Connected,
                    cursor: None,
                    automatic: None,
                }
            }
            SourceRequest::Change {
                source_id,
                expected,
                action,
            } => {
                let mut current = self.load(&source_id, Some(&action))?;
                if matches!(action, Action::Status) {
                    return Ok(current);
                }
                if expected != current.revision {
                    return Err(SourceError::RevisionConflict);
                }
                self.apply(&mut current, action)?;
                current
            }
        };
        let automatic = state.automatic.take();
        if let Some(membership_revision) = self.membership_revision {
            let saved = VerifiedState {
                version: 2,
                membership_revision,
                reply: state,
            };
            atomic_write(
                &self.root.join(&saved.reply.source_id),
                &serde_json::to_vec(&saved)?,
            )?;
            state = saved.reply;
        } else {
            atomic_write(
                &self.root.join(&state.source_id),
                &serde_json::to_vec(&state)?,
            )?;
        }
        state.automatic = automatic;
        Ok(state)
    }

    fn apply(&self, state: &mut SourceReply, action: Action) -> Result<(), SourceError> {
        if state.status == Status::Disconnected && !matches!(&action, Action::Reconnect { .. }) {
            return Err(SourceError::Disconnected);
        }
        if state.status != Status::Disconnected && matches!(&action, Action::Reconnect { .. }) {
            return Err(SourceError::InvalidTransition);
        }
        match action {
            Action::Pause if state.status == Status::Connected => state.status = Status::Paused,
            Action::Resume if state.status == Status::Paused => state.status = Status::Connected,
            Action::Disconnect => state.status = Status::Disconnected,
            Action::Reaffirm {
                locations,
                event_types,
            } => {
                if self.membership_revision.is_none() {
                    return Err(SourceError::InvalidTransition);
                }
                if state.registration.locations != locations
                    || state.registration.event_types != event_types
                {
                    return Err(SourceError::ScopeConflict);
                }
                state.status = Status::Paused;
            }
            Action::Reconnect {
                locations,
                event_types,
            }
            | Action::Scope {
                locations,
                event_types,
            } => {
                state.registration.locations = locations;
                state.registration.event_types = event_types;
                validate(&state.registration)?;
                if state.status == Status::Disconnected {
                    state.status = Status::Connected;
                }
            }
            Action::Test { event } => return self.admit(state, event, true),
            Action::Intake {
                after,
                cursor,
                event,
            } => {
                if state.cursor != after || !valid(&cursor) {
                    return Err(SourceError::CheckpointConflict);
                }
                self.admit(state, event, false)?;
                state.cursor = Some(cursor);
                return Ok(());
            }
            Action::Status | Action::Resume | Action::Pause => {
                return Err(SourceError::InvalidTransition);
            }
        }
        state.revision = state
            .revision
            .checked_add(1)
            .ok_or(SourceError::InvalidState)?;
        Ok(())
    }
}
