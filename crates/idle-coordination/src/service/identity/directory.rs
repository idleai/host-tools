//! Explicit account approvals held by the trusted host.

use std::{
    path::{Component, Path},
    sync::RwLock,
};

use serde::{Deserialize, Serialize};

use super::{ContributorDirectory, ContributorId, ExternalIdentity, WorkspaceId, validate};
use crate::{
    Error, Result,
    persistence::{FilePersistence, Persistence},
};

const KEY: &str = "account-links";
const MAX_LINKS: usize = 4096;

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Link {
    workspace: WorkspaceId,
    issuer: String,
    subject: String,
    contributor: ContributorId,
}

impl Link {
    fn key(&self) -> (&WorkspaceId, &str, &str) {
        (&self.workspace, &self.issuer, &self.subject)
    }
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Registration {
    version: u8,
    links: Vec<Link>,
}

impl Registration {
    fn load(bytes: Option<&[u8]>) -> Result<Self> {
        let Some(bytes) = bytes else {
            return Ok(Self {
                version: 1,
                links: Vec::new(),
            });
        };
        let mut saved: Self = serde_json::from_slice(bytes)?;
        if saved.version != 1 {
            return Err(Error::Version);
        }
        if saved.links.len() > MAX_LINKS {
            return Err(Error::Invalid);
        }
        for link in &saved.links {
            validate_key(&link.workspace, &link.issuer, &link.subject)?;
            validate(&link.contributor.0)?;
        }
        saved.links.sort_unstable_by(|a, b| a.key().cmp(&b.key()));
        if saved.links.array_windows().any(|[a, b]| a.key() == b.key()) {
            return Err(Error::Conflict);
        }
        Ok(saved)
    }

    fn find(
        &self,
        workspace: &WorkspaceId,
        identity: &ExternalIdentity,
    ) -> std::result::Result<usize, usize> {
        let key = (
            workspace,
            identity.issuer.as_str(),
            identity.subject.as_str(),
        );
        self.links.binary_search_by(|link| link.key().cmp(&key))
    }
}

fn validate_key(workspace: &WorkspaceId, issuer: &str, subject: &str) -> Result<()> {
    for part in [workspace.0.as_str(), issuer, subject] {
        // Bound the work before trimming even an entirely blank input.
        if part.len() > 256 {
            return Err(Error::Invalid);
        }
        validate(part)?;
    }
    Ok(())
}

// Inspect both the host's path and the resolved parent before creating files.
// A linked worktree can have a .git file instead of a directory.
fn check_location(directory: &Path) -> Result<()> {
    if directory
        .components()
        .any(|part| part == Component::ParentDir)
    {
        return Err(Error::Invalid);
    }
    for parent in directory.ancestors() {
        if parent.try_exists()? {
            let resolved = parent.canonicalize()?;
            for ancestor in parent.ancestors().chain(resolved.ancestors()) {
                if ancestor.join(".git").try_exists()?
                    || ancestor.join(".idle/workspace").try_exists()?
                {
                    return Err(Error::Forbidden);
                }
            }
            return Ok(());
        }
    }
    Err(Error::Invalid)
}

struct Snapshot {
    registration: Registration,
    previous: Option<Vec<u8>>,
}

/// Private, host-approved links for one or more workspaces. Share one open
/// instance across connections. Membership and roles remain with the authority.
pub struct AccountDirectory {
    storage: FilePersistence,
    snapshot: RwLock<Option<Snapshot>>,
}

impl std::fmt::Debug for AccountDirectory {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AccountDirectory").finish_non_exhaustive()
    }
}

impl AccountDirectory {
    /// Open a dedicated private registration directory chosen by the host
    /// outside all checkouts. Never take this path from workspace content.
    /// The directory holds up to 4,096 links across all workspaces.
    ///
    /// # Errors
    /// Rejects competing owners, unsafe storage, malformed or ambiguous links.
    pub fn open(directory: &Path) -> Result<Self> {
        let directory = std::path::absolute(directory)?;
        check_location(&directory)?;
        let storage = FilePersistence::open(directory)?;
        let previous = storage.load(KEY)?;
        let registration = Registration::load(previous.as_deref())?;
        Ok(Self {
            storage,
            snapshot: RwLock::new(Some(Snapshot {
                registration,
                previous,
            })),
        })
    }

    /// Record an explicit host decision for a qualified provider identity.
    /// Repeating the same approval is safe. Reassignment requires unlinking first.
    ///
    /// # Errors
    /// Refuses invalid IDs, conflicting approvals, capacity or storage failures.
    pub fn approve(
        &self,
        workspace: &WorkspaceId,
        identity: &ExternalIdentity,
        contributor: &ContributorId,
    ) -> Result<()> {
        validate_key(workspace, &identity.issuer, &identity.subject)?;
        validate(&contributor.0)?;
        self.update(|registration| {
            match registration.find(workspace, identity) {
                Ok(index) => {
                    if registration
                        .links
                        .get(index)
                        .is_some_and(|link| &link.contributor == contributor)
                    {
                        return Ok(false);
                    }
                    return Err(Error::Conflict);
                }
                Err(index) => {
                    if registration.links.len() >= MAX_LINKS {
                        return Err(Error::Invalid);
                    }
                    registration.links.insert(
                        index,
                        Link {
                            workspace: workspace.clone(),
                            issuer: identity.issuer.clone(),
                            subject: identity.subject.clone(),
                            contributor: contributor.clone(),
                        },
                    );
                }
            }
            Ok(true)
        })
    }

    /// Remove only the reviewed link. A stale request cannot unlink a new account.
    ///
    /// # Errors
    /// Refuses invalid IDs, missing or changed links and storage failures.
    pub fn unlink(
        &self,
        workspace: &WorkspaceId,
        identity: &ExternalIdentity,
        expected: &ContributorId,
    ) -> Result<()> {
        validate_key(workspace, &identity.issuer, &identity.subject)?;
        validate(&expected.0)?;
        self.update(|registration| {
            let index = registration
                .find(workspace, identity)
                .map_err(|_index| Error::Conflict)?;
            if registration
                .links
                .get(index)
                .is_none_or(|link| &link.contributor != expected)
            {
                return Err(Error::Conflict);
            }
            let _removed = registration.links.remove(index);
            Ok(true)
        })
    }

    fn update(&self, edit: impl FnOnce(&mut Registration) -> Result<bool>) -> Result<()> {
        let mut guard = self.snapshot.write().map_err(|_error| Error::Storage)?;
        let snapshot = guard.as_mut().ok_or(Error::Storage)?;
        if !edit(&mut snapshot.registration)? {
            return Ok(());
        }
        // An uncertain write may have already replaced the file. Refuse all
        // lookups until the host reopens and validates the durable registration.
        let mut changed = guard.take().ok_or(Error::Storage)?;
        let bytes = serde_json::to_vec(&changed.registration)?;
        self.storage
            .compare_exchange(KEY, changed.previous.as_deref(), Some(&bytes))?;
        changed.previous = Some(bytes);
        *guard = Some(changed);
        Ok(())
    }
}

impl ContributorDirectory for AccountDirectory {
    fn resolve(
        &self,
        workspace: &WorkspaceId,
        identity: &ExternalIdentity,
    ) -> Result<ContributorId> {
        validate_key(workspace, &identity.issuer, &identity.subject)?;
        // Never wait for a registration write on the workspace writer.
        let guard = self.snapshot.try_read().map_err(|_error| Error::Busy)?;
        let registration = &guard.as_ref().ok_or(Error::Storage)?.registration;
        let index = registration
            .find(workspace, identity)
            .map_err(|_index| Error::Forbidden)?;
        let link = registration.links.get(index).ok_or(Error::Forbidden)?;
        Ok(link.contributor.clone())
    }
}

#[cfg(test)]
mod tests {
    use super::{
        AccountDirectory, ContributorDirectory, ContributorId, Error, ExternalIdentity,
        FilePersistence, KEY, Persistence, WorkspaceId,
    };
    use crate::service::identity::{Protocol, Provider};

    fn account(realm: &str, subject: &str) -> ExternalIdentity {
        Provider {
            protocol: Protocol::Oidc,
            issuer: "https://example.test".into(),
            realm: realm.into(),
            audience: "pilot".into(),
        }
        .identity(subject)
        .expect("valid provider")
    }

    #[test]
    fn approvals_and_unlinks_survive_reopen_with_exact_scope() {
        let root = tempfile::tempdir().expect("temporary host");
        let path = root.path().join("accounts");
        let workspace = WorkspaceId::from("first");
        let other = WorkspaceId::from("second");
        let identity = account("pilot", "Subject");
        let alternate = account("other", "Subject");
        let alice = ContributorId::from("alice");
        let bob = ContributorId::from("bob");
        let directory = AccountDirectory::open(&path).expect("new directory");
        assert_eq!(
            directory.resolve(&workspace, &identity),
            Err(Error::Forbidden)
        );
        directory
            .approve(&workspace, &identity, &alice)
            .expect("approve");
        directory
            .approve(&workspace, &identity, &alice)
            .expect("repeat");
        assert_eq!(directory.resolve(&other, &identity), Err(Error::Forbidden));
        assert_eq!(
            directory.resolve(&workspace, &alternate),
            Err(Error::Forbidden)
        );
        assert_eq!(
            directory.resolve(&workspace, &account("pilot", "subject")),
            Err(Error::Forbidden)
        );
        directory
            .approve(&other, &identity, &bob)
            .expect("separate workspace");
        directory
            .approve(&workspace, &alternate, &alice)
            .expect("explicit second identity");
        drop(directory);

        let directory = AccountDirectory::open(&path).expect("reopen approvals");
        assert_eq!(
            directory.approve(&workspace, &identity, &bob),
            Err(Error::Conflict)
        );
        assert_eq!(
            directory.unlink(&workspace, &identity, &bob),
            Err(Error::Conflict)
        );
        assert_eq!(directory.resolve(&workspace, &identity), Ok(alice.clone()));
        directory
            .unlink(&workspace, &identity, &alice)
            .expect("reviewed unlink");
        assert_eq!(
            directory.resolve(&workspace, &identity),
            Err(Error::Forbidden)
        );
        drop(directory);

        let directory = AccountDirectory::open(&path).expect("reopen after unlink");
        assert_eq!(
            directory.resolve(&workspace, &identity),
            Err(Error::Forbidden)
        );
        assert_eq!(directory.resolve(&other, &identity), Ok(bob));
        assert_eq!(directory.resolve(&workspace, &alternate), Ok(alice));
    }

    #[test]
    fn invalid_identifiers_never_create_links() {
        let root = tempfile::tempdir().expect("temporary host");
        let directory = AccountDirectory::open(&root.path().join("accounts")).expect("open");
        let workspace = WorkspaceId::from("workspace");
        let alice = ContributorId::from("alice");
        let mut identity = account("pilot", "Subject");
        assert_eq!(
            directory.approve(&WorkspaceId::from(""), &identity, &alice),
            Err(Error::Invalid)
        );
        assert_eq!(
            directory.approve(&workspace, &identity, &ContributorId::from(" alice")),
            Err(Error::Invalid)
        );
        identity.subject = "x".repeat(257);
        assert_eq!(
            directory.approve(&workspace, &identity, &alice),
            Err(Error::Invalid)
        );
        identity.subject = "Subject".into();
        identity.issuer = "issuer\nname".into();
        assert_eq!(
            directory.approve(&workspace, &identity, &alice),
            Err(Error::Invalid)
        );
    }

    #[test]
    fn ambiguous_or_malformed_storage_fails_closed() {
        for (bytes, error) in [
            (
                r#"{"version":1,"links":[
                {"workspace":"a","issuer":"i","subject":"s","contributor":"alice"},
                {"workspace":"a","issuer":"i","subject":"s","contributor":"bob"}
            ]}"#,
                Error::Conflict,
            ),
            (
                r#"{"version":1,"links":[{"workspace":"a","issuer":"i","subject":"s","contributor":""}]}"#,
                Error::Invalid,
            ),
            (r#"{"version":2,"links":[]}"#, Error::Version),
            (r#"{"version":1,"links":[],"roles":[]}"#, Error::Invalid),
        ] {
            let root = tempfile::tempdir().expect("temporary host");
            let path = root.path().join("accounts");
            FilePersistence::open(&path)
                .expect("storage")
                .compare_exchange(KEY, None, Some(bytes.as_bytes()))
                .expect("fixture");
            assert_eq!(AccountDirectory::open(&path).unwrap_err(), error);
        }
    }

    #[test]
    fn lookups_never_wait_for_storage_or_use_an_uncertain_snapshot() {
        let root = tempfile::tempdir().expect("temporary host");
        let path = root.path().join("accounts");
        let directory = AccountDirectory::open(&path).expect("open");
        assert_eq!(AccountDirectory::open(&path).unwrap_err(), Error::Busy);
        let workspace = WorkspaceId::from("workspace");
        let identity = account("pilot", "Subject");
        let alice = ContributorId::from("alice");
        directory
            .approve(&workspace, &identity, &alice)
            .expect("approve");
        let guard = directory.snapshot.write().expect("simulate pending write");
        assert_eq!(directory.resolve(&workspace, &identity), Err(Error::Busy));
        drop(guard);
        let previous = directory.storage.load(KEY).expect("read");
        directory
            .storage
            .compare_exchange(KEY, previous.as_deref(), None)
            .expect("simulate changed file");
        assert_eq!(
            directory.unlink(&workspace, &identity, &alice),
            Err(Error::Conflict)
        );
        assert_eq!(
            directory.resolve(&workspace, &identity),
            Err(Error::Storage)
        );
    }

    #[test]
    fn checkout_cannot_supply_registration() {
        let root = tempfile::tempdir().expect("temporary checkout");
        std::fs::write(root.path().join(".git"), "gitdir: elsewhere").expect("worktree marker");
        let path = root.path().join("untrusted/accounts");
        assert_eq!(AccountDirectory::open(&path).unwrap_err(), Error::Forbidden);
        assert!(
            !path.exists(),
            "checking the location must precede creation"
        );
    }

    #[cfg(unix)]
    #[test]
    fn symlinked_parent_cannot_redirect_registration_into_checkout() {
        let root = tempfile::tempdir().expect("temporary host");
        let checkout = root.path().join("checkout");
        std::fs::create_dir_all(checkout.join(".idle/workspace")).expect("workspace");
        let alias = root.path().join("alias");
        std::os::unix::fs::symlink(&checkout, &alias).expect("redirect");
        assert_eq!(
            AccountDirectory::open(&alias.join("accounts")).unwrap_err(),
            Error::Forbidden
        );
    }
}
