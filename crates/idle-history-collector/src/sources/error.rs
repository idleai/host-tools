use std::{fmt, io};

/// Failure of a trusted source operation.
#[derive(Debug)]
pub enum SourceError {
    /// Another operation owns the source store. Retry after revalidating authority.
    Busy,
    /// Unknown request or stored format.
    UnsupportedVersion,
    /// Missing or malformed authenticated identity.
    InvalidContext,
    /// No such registration for the verified owner.
    NotFound,
    /// Malformed registration identifier.
    InvalidId,
    /// The approved membership revision has changed.
    MembershipConflict,
    /// The command refers to an obsolete registration revision.
    RevisionConflict,
    /// Connect would replace the approved scope.
    ScopeConflict,
    /// Invalid provider, account alias, locations or event types.
    InvalidScope,
    /// Event outside the approved locations or event types.
    OutOfScope,
    /// Missing native identity, invalid revision or excessive payload.
    InvalidEvent,
    /// Already recorded native revision with different contents.
    EventConflict,
    /// Invalid or obsolete cursor.
    CheckpointConflict,
    /// Intake is suspended.
    Paused,
    /// Explicit reconnection is required.
    Disconnected,
    /// The operation is unavailable in the current state.
    InvalidTransition,
    /// The persisted state cannot belong to this registration.
    InvalidState,
    /// Storage, encoding or history write failed.
    Storage(io::Error),
}

impl fmt::Display for SourceError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Busy => "source store busy",
            Self::UnsupportedVersion => "unsupported source version",
            Self::InvalidContext => "invalid source owner",
            Self::NotFound => "source not found",
            Self::InvalidId => "invalid source ID",
            Self::MembershipConflict => "source membership revision conflict",
            Self::RevisionConflict => "source revision conflict",
            Self::ScopeConflict => "source scope conflict",
            Self::InvalidScope => "invalid or empty source scope",
            Self::OutOfScope => "source event outside authorized scope",
            Self::InvalidEvent => "invalid source event",
            Self::EventConflict => "conflicting native revision",
            Self::CheckpointConflict => "invalid source checkpoint",
            Self::Paused => "source paused",
            Self::Disconnected => "source disconnected",
            Self::InvalidTransition => "invalid source transition",
            Self::InvalidState => "invalid source registration",
            Self::Storage(error) => return error.fmt(f),
        })
    }
}

impl std::error::Error for SourceError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        if let Self::Storage(error) = self {
            Some(error)
        } else {
            None
        }
    }
}

impl From<io::Error> for SourceError {
    fn from(error: io::Error) -> Self {
        Self::Storage(error)
    }
}

impl From<serde_json::Error> for SourceError {
    fn from(error: serde_json::Error) -> Self {
        Self::Storage(error.into())
    }
}
