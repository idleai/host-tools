//! Scoped intake for read-only provider adapters on the trusted local host.
//! Each registration serializes edits with final admission and cursor publication.
mod admission;
#[cfg(test)]
mod tests;

use editchain_store::durable::atomic_write;
use serde::{Deserialize, Serialize};
use std::{
    fs, io,
    path::{Path, PathBuf},
};

/// Reviewed account and scope. Account references are local aliases only.
#[derive(Debug, Deserialize, Serialize)]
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
    Status,
    /// Suspend new admissions.
    Pause,
    /// Restart a paused source.
    Resume,
    /// Withdraw access permanently until explicit reconnection.
    Disconnect,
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

/// Local adapter command. Only the trusted host may install a registration.
#[derive(Debug, Deserialize, Serialize)]
#[serde(untagged)]
pub enum SourceRequest {
    /// Initial setup.
    Register(Setup),
    /// Operation bound to a registration revision.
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
    /// Withdrawn.
    Disconnected,
}

/// Confirmed state after the operation.
#[derive(Debug, Deserialize, Serialize)]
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

/// Host-owned source store bound to a single checkout and chain.
#[derive(Debug)]
pub struct Sources {
    chain: PathBuf,
    root: PathBuf,
    workspace: String,
}

fn valid(value: &str) -> bool {
    !value.trim().is_empty() && value.len() <= 1024 && !value.chars().any(char::is_control)
}

fn validate(scope: &Registration) -> io::Result<()> {
    if !valid(&scope.provider)
        || !valid(&scope.account_ref)
        || [&scope.locations, &scope.event_types]
            .iter()
            .any(|list| list.is_empty() || list.len() > 256 || !list.iter().all(|name| valid(name)))
    {
        return Err(io::Error::other("invalid or empty source scope"));
    }
    Ok(())
}

impl Sources {
    /// Bind to host-selected storage, outside the tracked checkout files.
    /// # Errors
    /// Returns filesystem failures and invalid private directories.
    pub fn open(chain: &Path, workspace: &Path) -> io::Result<Self> {
        let chain = chain.canonicalize()?;
        let workspace = blake3::hash(workspace.canonicalize()?.as_os_str().as_encoded_bytes())
            .to_hex()
            .to_string();
        let root = chain.join(format!("sources-v1-{workspace}"));
        if !root.try_exists()? {
            fs::create_dir_all(&root)?;
        }
        if !root.symlink_metadata()?.is_dir() {
            return Err(io::Error::other("invalid source directory"));
        }
        Ok(Self {
            chain,
            root,
            workspace,
        })
    }

    /// Apply a reviewed change or commit a bounded observation under the same lock.
    /// # Errors
    /// Rejects stale revisions, forbidden events, incompatible transitions or storage failure.
    pub fn execute(&self, request: SourceRequest) -> io::Result<SourceReply> {
        let lock = fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(self.root.join("owner.lock"))?;
        lock.lock()?;
        let mut state = match request {
            SourceRequest::Register(Setup::Connect(registration)) => {
                validate(&registration)?;
                let source_id = blake3::hash(&serde_json::to_vec(&(
                    "source-v1",
                    &self.workspace,
                    &registration.provider,
                    &registration.account_ref,
                ))?)
                .to_hex()
                .to_string();
                if self.root.join(&source_id).try_exists()? {
                    return Err(io::Error::other("source already registered"));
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
                let _key = blake3::Hash::from_hex(&source_id).map_err(io::Error::other)?;
                let mut state: SourceReply =
                    serde_json::from_slice(&fs::read(self.root.join(&source_id))?)?;
                if source_id != state.source_id
                    || (expected != state.revision && !matches!(action, Action::Status))
                {
                    return Err(io::Error::other("source revision conflict"));
                }
                if matches!(action, Action::Status) {
                    return Ok(state);
                }
                self.apply(&mut state, action)?;
                state
            }
        };
        let automatic = state.automatic.take();
        atomic_write(
            &self.root.join(&state.source_id),
            &serde_json::to_vec(&state)?,
        )?;
        state.automatic = automatic;
        Ok(state)
    }

    fn apply(&self, state: &mut SourceReply, action: Action) -> io::Result<()> {
        if (state.status == Status::Disconnected) != matches!(&action, Action::Reconnect { .. }) {
            return Err(io::Error::other("source disconnected"));
        }
        match action {
            Action::Pause if state.status == Status::Connected => state.status = Status::Paused,
            Action::Resume if state.status == Status::Paused => state.status = Status::Connected,
            Action::Disconnect => state.status = Status::Disconnected,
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
                    return Err(io::Error::other("invalid source checkpoint"));
                }
                self.admit(state, event, false)?;
                state.cursor = Some(cursor);
                return Ok(());
            }
            Action::Status | Action::Resume | Action::Pause => {
                return Err(io::Error::other("invalid source transition"));
            }
        }
        state.revision = state
            .revision
            .checked_add(1)
            .ok_or_else(|| io::Error::other("source revision exhausted"))?;
        Ok(())
    }
}
