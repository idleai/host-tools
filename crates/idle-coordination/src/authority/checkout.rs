use super::{Authority, Principal, mutation, validation};
use crate::{Error, Result};
use idle_protocol::v1::checkout::{Binding, BoundRequest, Operation, Selection};
use serde_json::{Value, json};
use std::{path::Path, process::Command};

fn git(root: &Path, args: &[&str]) -> Result<String> {
    optional_git(root, args)?.ok_or(Error::Invalid)
}

fn optional_git(root: &Path, args: &[&str]) -> Result<Option<String>> {
    let output = Command::new("git")
        .current_dir(root)
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE")
        .env("GIT_OPTIONAL_LOCKS", "0")
        .args(args)
        .output()?;
    if output.status.code() == Some(1) {
        return Ok(None);
    }
    if !output.status.success() {
        return Err(Error::Invalid);
    }
    let mut text = String::from_utf8(output.stdout).map_err(|_error| Error::Invalid)?;
    if text.ends_with('\n') {
        let _newline = text.pop();
    }
    Ok(Some(text))
}

fn location(root: &Path, branch: &str) -> Result<Value> {
    validation::id(branch).map_err(|_error| Error::Invalid)?;
    let reference = format!("refs/heads/{branch}");
    let _valid = git(root, &["check-ref-format", &reference])?;
    let listing = git(root, &["worktree", "list", "--porcelain", "-z"])?;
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
    let _exists = git(root, &["show-ref", "--verify", &reference])?;
    if !git(root, &["status", "--porcelain", "-z"])?.is_empty() {
        return Err(Error::Conflict);
    }
    Ok(json!({"occupied":null}))
}

fn checkout(root: &Path) -> Result<(Option<String>, Option<String>)> {
    if Path::new(&git(root, &["rev-parse", "--show-toplevel"])?).canonicalize()? != root {
        return Err(Error::Conflict);
    }
    let reference = optional_git(root, &["symbolic-ref", "--quiet", "HEAD"])?;
    let branch = reference
        .as_deref()
        .map(|name| {
            name.strip_prefix("refs/heads/")
                .map(str::to_owned)
                .ok_or(Error::Invalid)
        })
        .transpose()?;
    let head = optional_git(root, &["rev-parse", "--quiet", "--verify", "HEAD^{commit}"])?;
    if head.is_none() {
        let name = reference.ok_or(Error::Invalid)?;
        if optional_git(root, &["show-ref", "--verify", "--quiet", &name])?.is_some() {
            return Err(Error::Invalid);
        }
    }
    Ok((branch, head))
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
        if selection.version != 1 {
            return Err(Error::Version);
        }
        validation::id(&selection.window).map_err(|_error| Error::Invalid)?;
        let key = serde_json::to_string(&(&principal.contributor, &selection.window))?;
        if self.windows.len() >= 256 && !self.windows.contains_key(&key) {
            return Err(Error::Busy);
        }
        let _old = self.windows.remove(&key);
        let binding = self.resolve(
            principal,
            selection.window,
            uuid::Uuid::new_v4().to_string(),
        )?;
        let _previous = self.windows.insert(key, binding.clone());
        Ok(binding)
    }

    fn resolve(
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
        let (branch, head) = checkout(&root)?;
        self.refresh_repository()?;
        if checkout(&root)? != (branch.clone(), head.clone()) {
            return Err(Error::Conflict);
        }
        // Retire other pending reads as soon as any window observes a switch.
        // A later return to the same commit cannot revive them.
        self.windows
            .retain(|_, prior| prior.branch == branch && prior.head == head);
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
        let BoundRequest { binding, operation } = request;
        if binding.version != 1 {
            return Err(Error::Version);
        }
        let key = serde_json::to_string(&(&principal.contributor, &binding.window))?;
        if binding.contributor != principal.contributor || self.windows.get(&key) != Some(&binding)
        {
            return Err(Error::Conflict);
        }
        if matches!(operation, Operation::Close) {
            let _old = self.windows.remove(&key);
            return Ok(json!({"binding":binding,"result":null}));
        }
        let current = self.resolve(
            principal,
            binding.window.clone(),
            binding.generation.clone(),
        );
        if current.as_ref() != Ok(&binding) {
            let _old = self.windows.remove(&key);
            return Err(current.err().unwrap_or(Error::Conflict));
        }
        let result = match operation {
            Operation::Validate | Operation::Close => Value::Null,
            Operation::Snapshot => serde_json::to_value(self.snapshot(principal)?)?,
            Operation::Configuration => serde_json::to_value(self.workspace_configuration()?)?,
            Operation::Mutate(change) => {
                serde_json::to_value(self.execute_scoped(principal, *change, Some(&binding))?)?
            }
            Operation::Preferences(change) => {
                let scope = serde_json::to_string(&(
                    &binding.worktree,
                    &binding.branch,
                    binding.head.as_ref().filter(|_| binding.branch.is_none()),
                ))?;
                self.preferences(principal, &scope, change)?
            }
            Operation::Roster(change) => self.roster(principal, change)?,
            Operation::Locate(branch) => location(Path::new(&binding.worktree), &branch)?,
        };
        Ok(json!({"binding":binding,"result":result}))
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
    pub(super) fn verify_checkout(&self, binding: Option<&Binding>) -> Result<()> {
        if let Some(expected) = binding {
            let root = self.repository.as_ref().ok_or(Error::Invalid)?.root()?;
            let (branch, head) = checkout(root)?;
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
