use super::{ApiResult, Authority, Principal, mutation, validation};
use crate::{Error, Result};
use idle_host_io::git::{LIST_LIMIT, READ_TIMEOUT, VALUE_LIMIT, run};
use idle_protocol::v1::checkout::{Binding, BoundRequest, Operation, Selection};
use serde_json::{Value, json};
use std::{io, path::Path};
use tokio::{
    runtime::{Builder, Handle, RuntimeFlavor},
    time::{Instant, timeout_at},
};

// The synchronous commit path may recheck Git more than once. It must share
// the dispatch deadline even when the check runs on a separate runtime.
tokio::task_local! {
    static CHECKOUT_DEADLINE: Instant;
}

// Synchronous embedders and the final locked write check cannot yield to a caller.
// A current-thread executor cannot drive a second runtime on the same thread.
fn blocking<T: Send>(read: impl Future<Output = Result<T>> + Send) -> Result<T> {
    let runtime = Handle::try_current();
    if let Ok(handle) = &runtime
        && handle.runtime_flavor() == RuntimeFlavor::MultiThread
    {
        return tokio::task::block_in_place(|| handle.block_on(read));
    }
    let drive = || {
        Builder::new_current_thread()
            .enable_all()
            .build()?
            .block_on(read)
    };
    if runtime.is_err() {
        return drive();
    }
    std::thread::scope(|scope| {
        std::thread::Builder::new()
            .spawn_scoped(scope, drive)?
            .join()
            .map_err(|_panic| Error::Storage)?
    })
}

async fn within_deadline<T>(read: impl Future<Output = Result<T>>) -> Result<T> {
    let deadline = Instant::now()
        .checked_add(READ_TIMEOUT)
        .ok_or(Error::Timeout)?;
    CHECKOUT_DEADLINE
        .scope(deadline, until(deadline, read))
        .await
}

async fn until<T>(deadline: Instant, read: impl Future<Output = Result<T>>) -> Result<T> {
    if Instant::now() >= deadline {
        return Err(Error::Timeout);
    }
    timeout_at(deadline, read)
        .await
        .map_err(|_elapsed| Error::Timeout)?
}

async fn git(root: &Path, args: &[&str], limit: u64) -> Result<String> {
    optional_git(root, args, limit).await?.ok_or(Error::Invalid)
}

async fn optional_git(root: &Path, args: &[&str], limit: u64) -> Result<Option<String>> {
    let output = run(root, args, limit).await.map_err(|error| {
        if error.kind() == io::ErrorKind::TimedOut {
            Error::Timeout
        } else {
            error.into()
        }
    })?;
    if output.status.code() == Some(1) {
        return Ok(None);
    }
    if !output.status.success() {
        return Err(Error::Invalid);
    }
    let mut text = String::from_utf8(output.bytes).map_err(|_error| Error::Invalid)?;
    if text.ends_with('\n') {
        let _newline = text.pop();
    }
    Ok(Some(text))
}

async fn location(root: &Path, branch: &str) -> Result<Value> {
    validation::id(branch).map_err(|_error| Error::Invalid)?;
    let reference = format!("refs/heads/{branch}");
    let _valid = git(root, &["check-ref-format", &reference], VALUE_LIMIT).await?;
    let listing = git(root, &["worktree", "list", "--porcelain", "-z"], LIST_LIMIT).await?;
    for record in listing.split("\0\0") {
        if record
            .split('\0')
            .any(|line| line.strip_prefix("branch ") == Some(&reference))
        {
            let path = record
                .split('\0')
                .next()
                .and_then(|line| line.strip_prefix("worktree "))
                .ok_or(Error::Invalid)?;
            let target = Path::new(path).canonicalize()?;
            return Ok(json!({"occupied":target}));
        }
    }
    let _exists = git(root, &["show-ref", "--verify", &reference], VALUE_LIMIT).await?;
    if !git(root, &["status", "--porcelain", "-z"], LIST_LIMIT)
        .await?
        .is_empty()
    {
        return Err(Error::Conflict);
    }
    Ok(json!({"occupied":null}))
}

// Retain the typed decision when a refusal is a normal wire reply.
pub(crate) enum DispatchReply {
    Returned(Value),
    MutationRefused(Value),
}

impl DispatchReply {
    pub(crate) fn into_value(self) -> Value {
        match self {
            Self::Returned(value) | Self::MutationRefused(value) => value,
        }
    }
}

impl Authority {
    /// Start a fresh window lifetime using only trusted host and repository state.
    ///
    /// # Errors
    /// Refuses missing memberships, unsupported versions and inaccessible checkouts.
    pub fn bind_workspace(
        &mut self,
        principal: &Principal,
        selection: Selection,
    ) -> Result<Binding> {
        blocking(self.bind_workspace_async(principal, selection))
    }

    /// Start a window lifetime with cancellable Git reads.
    ///
    /// # Errors
    /// Returns the same failures as [`Self::bind_workspace`].
    pub async fn bind_workspace_async(
        &mut self,
        principal: &Principal,
        selection: Selection,
    ) -> Result<Binding> {
        self.bind_checked(principal, selection, None, |_| Ok(()))
            .await
    }

    pub(crate) async fn bind_checked(
        &mut self,
        principal: &Principal,
        selection: Selection,
        lifetime: Option<uuid::Uuid>,
        recheck: impl FnOnce(&Self) -> Result<()>,
    ) -> Result<Binding> {
        if selection.version != 1 {
            return Err(Error::Version);
        }
        validation::id(&selection.window).map_err(|_error| Error::Invalid)?;
        let key = serde_json::to_string(&(&principal.contributor, &selection.window))?;
        if self.windows.len() >= 256 && !self.windows.contains_key(&key) {
            return Err(Error::Busy);
        }
        let _old = self.windows.remove(&key);
        let binding = within_deadline(self.resolve(
            principal,
            selection.window,
            uuid::Uuid::new_v4().to_string(),
        ))
        .await?;
        recheck(self)?;
        let _previous = self.windows.insert(key, (binding.clone(), lifetime));
        Ok(binding)
    }

    pub(crate) fn retire_login(&mut self, lifetime: uuid::Uuid) {
        self.windows
            .retain(|_, (_, current)| *current != Some(lifetime));
    }

    async fn observe_checkout(&mut self, root: &Path) -> Result<(Option<String>, Option<String>)> {
        if Path::new(&git(root, &["rev-parse", "--show-toplevel"], VALUE_LIMIT).await?)
            .canonicalize()?
            != root
        {
            self.windows.clear();
            return Err(Error::Conflict);
        }
        let reference =
            optional_git(root, &["symbolic-ref", "--quiet", "HEAD"], VALUE_LIMIT).await?;
        let branch = if let Some(name) = &reference {
            let Some(branch) = name.strip_prefix("refs/heads/") else {
                self.windows.clear();
                return Err(Error::Invalid);
            };
            Some(branch.to_owned())
        } else {
            None
        };
        // Each authority owns one checkout. Retire stale windows before the next
        // await, but leave matching windows alone if a read is cancelled.
        self.windows.retain(|_, (prior, _)| prior.branch == branch);
        let head = optional_git(
            root,
            &["rev-parse", "--quiet", "--verify", "HEAD^{commit}"],
            VALUE_LIMIT,
        )
        .await?;
        self.windows.retain(|_, (prior, _)| prior.head == head);
        if head.is_none() {
            let name = reference.ok_or(Error::Invalid)?;
            if optional_git(
                root,
                &["show-ref", "--verify", "--quiet", &name],
                VALUE_LIMIT,
            )
            .await?
            .is_some()
            {
                return Err(Error::Invalid);
            }
        }
        Ok((branch, head))
    }

    async fn resolve(
        &mut self,
        principal: &Principal,
        window: String,
        generation: String,
    ) -> Result<Binding> {
        self.healthy()?;
        let actor = &principal.contributor.contributor_id;
        let _role = self
            .state
            .member(actor)
            .map_err(|_error| Error::Forbidden)?;
        let root = self
            .repository
            .as_ref()
            .ok_or(Error::Invalid)?
            .root()?
            .to_owned();
        let identity = self.observe_checkout(&root).await?;
        self.refresh_repository()?;
        if self.observe_checkout(&root).await? != identity {
            return Err(Error::Conflict);
        }
        let (branch, head) = identity;
        let workspace = &self.state.workspace.value;
        let configuration = self.workspace_configuration()?;
        Ok(Binding {
            version: 1,
            window,
            generation,
            workspace: workspace.id.clone(),
            manifest: configuration.manifest.id.clone(),
            repository: mutation::repository_id(workspace)
                .ok_or(Error::Invalid)?
                .clone(),
            chain: workspace.chain.clone(),
            contributor: principal.contributor.clone(),
            membership_revision: self
                .state
                .memberships
                .get(&actor.0)
                .ok_or(Error::Forbidden)?
                .revision,
            configuration_revision: configuration.revision.clone(),
            worktree: root
                .into_os_string()
                .into_string()
                .map_err(|_error| Error::Invalid)?,
            branch,
            head,
        })
    }

    /// Revalidate on dispatch. The response echoes the originating lifetime.
    ///
    /// # Errors
    /// Rejects replaced windows, stale checkouts, changed members and refused writes.
    pub fn bound(&mut self, principal: &Principal, request: BoundRequest) -> Result<Value> {
        blocking(self.bound_async(principal, request))
    }

    /// Revalidate and dispatch with a shared deadline for resolution and location.
    ///
    /// # Errors
    /// Returns the same failures as [`Self::bound`].
    pub async fn bound_async(
        &mut self,
        principal: &Principal,
        request: BoundRequest,
    ) -> Result<Value> {
        self.bound_checked(principal, request, None, |_| Ok(()))
            .await
            .map(DispatchReply::into_value)
    }

    pub(crate) async fn bound_checked(
        &mut self,
        principal: &Principal,
        request: BoundRequest,
        lifetime: Option<uuid::Uuid>,
        recheck: impl Fn(&Self) -> Result<()>,
    ) -> Result<DispatchReply> {
        within_deadline(self.dispatch_bound(principal, request, lifetime, recheck)).await
    }

    async fn dispatch_bound(
        &mut self,
        principal: &Principal,
        request: BoundRequest,
        lifetime: Option<uuid::Uuid>,
        recheck: impl Fn(&Self) -> Result<()>,
    ) -> Result<DispatchReply> {
        let BoundRequest { binding, operation } = request;
        if binding.version != 1 {
            return Err(Error::Version);
        }
        let key = serde_json::to_string(&(&principal.contributor, &binding.window))?;
        if binding.contributor != principal.contributor
            || !self
                .windows
                .get(&key)
                .is_some_and(|(known, login)| known == &binding && *login == lifetime)
        {
            return Err(Error::Conflict);
        }
        if matches!(operation, Operation::Close) {
            let _old = self.windows.remove(&key);
            return Ok(DispatchReply::Returned(
                json!({"binding":binding,"result":null}),
            ));
        }
        let current = self
            .resolve(
                principal,
                binding.window.clone(),
                binding.generation.clone(),
            )
            .await;
        if current.as_ref() != Ok(&binding) {
            let _old = self.windows.remove(&key);
            return Err(current.err().unwrap_or(Error::Conflict));
        }
        // A provider or directory lookup can change while checkout reads are pending.
        // Reconfirm the caller before entering synchronous authority operations.
        if let Err(error) = recheck(self) {
            let _old = self.windows.remove(&key);
            return Err(error);
        }
        let mut mutation_refused = false;
        let result = match operation {
            Operation::Validate | Operation::Close => Value::Null,
            Operation::Snapshot => serde_json::to_value(self.snapshot(principal)?)?,
            Operation::Configuration => serde_json::to_value(self.workspace_configuration()?)?,
            Operation::Mutate(change) => {
                let response = self.execute_scoped(principal, *change, Some(&binding))?;
                mutation_refused = matches!(response.result, ApiResult::Failure(_));
                serde_json::to_value(response)?
            }
            Operation::Preferences(change) => {
                let scope = serde_json::to_string(&(
                    &binding.worktree,
                    &binding.branch,
                    binding.head.as_ref().filter(|_| binding.branch.is_none()),
                ))?;
                self.preferences_scoped(principal, &scope, change, Some(&binding))?
            }
            Operation::Roster(change) => self.roster_scoped(principal, change, Some(&binding))?,
            Operation::Locate(branch) => {
                let located = location(Path::new(&binding.worktree), &branch).await?;
                recheck(self)?;
                located
            }
        };
        let reply =
            serde_json::to_value(idle_protocol::v1::checkout::BoundReply { binding, result })?;
        Ok(if mutation_refused {
            DispatchReply::MutationRefused(reply)
        } else {
            DispatchReply::Returned(reply)
        })
    }
}

impl Authority {
    pub(crate) fn accept_workspace_invitation(
        &mut self,
        principal: &Principal,
        workspace: &idle_protocol::v1::identity::WorkspaceId,
        invitation_id: idle_protocol::v1::identity::InvitationId,
        expected_revision: idle_protocol::v1::identity::Revision,
    ) -> Result<Value> {
        if self.state.workspace.value.id != *workspace {
            return Err(Error::Forbidden);
        }
        self.roster(
            principal,
            idle_protocol::v1::roster::RosterCommand::Manage(
                idle_protocol::v1::membership::MembershipCommand::AcceptInvitation {
                    invitation_id,
                    expected_revision,
                },
            ),
        )
    }
}

pub(super) fn scope_digest(binding: &Binding) -> Result<String> {
    let fields = serde_json::to_vec(&(
        &binding.worktree,
        &binding.branch,
        &binding.head,
        &binding.repository,
        &binding.chain,
        &binding.manifest,
    ))?;
    Ok(blake3::hash(&fields).to_hex().to_string())
}

impl Authority {
    // Recheck after preparing a mutation, under the repository write lock for authored files.
    pub(super) fn verify_checkout(&mut self, binding: Option<&Binding>) -> Result<()> {
        if let Some(expected) = binding {
            let root = self
                .repository
                .as_ref()
                .ok_or(Error::Invalid)?
                .root()?
                .to_owned();
            let deadline = CHECKOUT_DEADLINE
                .try_with(|&deadline| deadline)
                .map_err(|_missing| Error::Invalid)?;
            let (branch, head) = blocking(until(deadline, self.observe_checkout(&root)))?;
            if branch != expected.branch
                || head != expected.head
                || self.workspace_configuration()?.revision != expected.configuration_revision
            {
                return Err(Error::Conflict);
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::{CHECKOUT_DEADLINE, Error, Instant, until, within_deadline};
    use std::time::Duration;

    #[tokio::test(start_paused = true)]
    async fn final_check_only_has_the_remaining_checkout_budget() {
        let started = Instant::now();
        let result = within_deadline(async {
            tokio::time::sleep(Duration::from_secs(8)).await;
            let deadline = CHECKOUT_DEADLINE.get();
            until(deadline, async {
                tokio::time::sleep(Duration::from_secs(4)).await;
                Ok(())
            })
            .await
        })
        .await;
        assert_eq!(
            result,
            Err(Error::Timeout),
            "the final check must not renew the budget"
        );
        assert!(
            (Duration::from_secs(10)..Duration::from_secs(11)).contains(&started.elapsed()),
            "one deadline covers the entire read"
        );
    }
}
