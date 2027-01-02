//! Fixed, payload-free audit events for the embedding application.
mod journal;
use super::{Command, DispatchReply, Result};
use crate::Error;
use idle_protocol::v1::{
    checkout::Operation,
    identity::{ContributorId, WorkspaceId},
};
pub use journal::Journal;

/// Class of operation requested on a member connection.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum OperationKind {
    /// Open a window or change its location.
    Bind,
    /// Read or validate checkout metadata, or close the window.
    Checkout,
    /// Read or edit a private document.
    Preferences,
    /// Inspect or change membership or invitations.
    Roster,
    /// Explicit invitation acceptance before opening a window.
    Acceptance,
    /// A conditional workspace mutation.
    Mutation,
    /// Host authorization and collector outcome after checkout validation.
    Source,
    /// Outside the member command set.
    Unsupported,
}

impl OperationKind {
    fn classify(command: &Command) -> Self {
        if let Command::Bound(request) = command {
            return match &request.operation {
                Operation::Mutate(_) => Self::Mutation,
                Operation::Preferences(_) => Self::Preferences,
                Operation::Roster(_) => Self::Roster,
                Operation::Validate
                | Operation::Snapshot
                | Operation::Configuration
                | Operation::Locate(_)
                | Operation::Close => Self::Checkout,
            };
        }
        if matches!(command, Command::BindWorkspace(_)) {
            return Self::Bind;
        }
        if matches!(
            command,
            Command::AcceptReviewedInvitation(_) | Command::AcceptWorkspaceInvitation { .. }
        ) {
            return Self::Acceptance;
        }
        Self::Unsupported
    }
}

/// Dispatch outcome. Use the durable receipt for the state of an individual write.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Outcome {
    /// The service returned a response. This can include an earlier receipt.
    Returned,
    /// The workspace mutation returned a typed domain refusal.
    MutationRefused,
    /// The collector could not admit a request after the host allowed it.
    SourceRefused,
    /// The adapter or service refused or failed the operation.
    Refused(Error),
    /// The future was dropped before a response was delivered.
    Interrupted,
}

/// Only stable host IDs and fixed classifications cross this boundary.
pub struct AuditEvent<'a> {
    /// Authority-selected workspace.
    pub workspace: &'a WorkspaceId,
    /// Resolved actor, absent when authentication did not complete.
    pub actor: Option<&'a ContributorId>,
    /// Operation family, independent of caller-supplied labels.
    pub operation: OperationKind,
    /// Result at the dispatch boundary.
    pub outcome: Outcome,
}

impl std::fmt::Debug for AuditEvent<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AuditEvent")
            .field("operation", &self.operation)
            .field("outcome", &self.outcome)
            .finish_non_exhaustive()
    }
}

/// The host timestamps events, protects storage and monitors delivery.
/// Use a bounded, nonblocking implementation that never panics.
pub trait AuditSink: Send + Sync {
    /// Record one decision without including any command or credential data.
    fn record(&self, event: AuditEvent<'_>);
}

pub(super) struct Pending<'a> {
    sink: &'a dyn AuditSink,
    workspace: WorkspaceId,
    actor: Option<ContributorId>,
    operation: OperationKind,
    outcome: Outcome,
}

impl<'a> Pending<'a> {
    pub(super) fn new(sink: &'a dyn AuditSink, workspace: &WorkspaceId, command: &Command) -> Self {
        Self {
            sink,
            workspace: workspace.clone(),
            actor: None,
            operation: OperationKind::classify(command),
            outcome: Outcome::Interrupted,
        }
    }

    pub(super) fn identify(&mut self, actor: &ContributorId) {
        self.actor = Some(actor.clone());
    }

    pub(super) fn complete(&mut self, result: &Result<DispatchReply>) {
        self.outcome = match result {
            Err(error) => Outcome::Refused(*error),
            Ok(DispatchReply::MutationRefused(_)) => Outcome::MutationRefused,
            Ok(DispatchReply::Returned(_)) => Outcome::Returned,
        }
    }
}

impl Drop for Pending<'_> {
    fn drop(&mut self) {
        self.sink.record(AuditEvent {
            workspace: &self.workspace,
            actor: self.actor.as_ref(),
            operation: self.operation,
            outcome: self.outcome,
        });
    }
}

#[cfg(test)]
mod tests {
    use super::{AuditEvent, AuditSink, Command, OperationKind, Outcome, Pending};
    use idle_protocol::v1::checkout::Selection;
    use std::sync::Mutex;

    #[derive(Default)]
    struct Recorder(Mutex<Vec<Outcome>>);

    impl AuditSink for Recorder {
        fn record(&self, event: AuditEvent<'_>) {
            assert_eq!(event.workspace.0, "private-workspace");
            assert_eq!(
                event.actor.map(|actor| actor.0.as_str()),
                Some("private-member")
            );
            assert_eq!(event.operation, OperationKind::Bind);
            assert!(!format!("{event:?}").contains("private"));
            self.0.lock().expect("audit lock").push(event.outcome);
        }
    }

    #[test]
    fn dropping_a_pending_dispatch_records_one_interruption() {
        let sink = Recorder::default();
        let command = Command::BindWorkspace(Selection {
            version: 1,
            window: "private-window".into(),
        });
        {
            let mut pending = Pending::new(&sink, &"private-workspace".into(), &command);
            pending.identify(&"private-member".into());
        }
        assert_eq!(
            sink.0.into_inner().expect("audit lock"),
            [Outcome::Interrupted]
        );
    }
}
