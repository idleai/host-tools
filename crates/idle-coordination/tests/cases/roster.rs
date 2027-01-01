use super::support::{self, Memory, NOW, TestClock, authority, principal};
use idle_coordination::Error;
use idle_protocol::v1::{
    identity::{Revision, Timestamp},
    membership::{Invitee, MembershipCommand as Change, Role},
    roster::RosterCommand as Action,
};
use std::sync::{Arc, atomic::Ordering};

fn invite(id: &str) -> Action {
    Action::Manage(Change::Invite {
        invitation_id: id.into(),
        invitee: Invitee::External(principal("guest").contributor.authenticated_as),
        role: Role::Member,
        expires_at: Timestamp(NOW + 100),
    })
}

fn accept(revision: u64) -> Action {
    Action::Manage(Change::AcceptInvitation {
        invitation_id: "one".into(),
        expected_revision: Revision(revision),
    })
}

#[test]
fn roster_resend_revocation_restart_and_expiry() -> support::TestResult {
    let memory = Arc::new(Memory::default());
    let clock = Arc::new(TestClock::default());
    let owner = principal("owner");
    let guest = principal("guest");
    let mut first = authority(memory.clone(), clock.clone())?;
    let _created = first.roster(&owner, invite("one"))?;
    drop(first);
    let mut next = authority(memory, clock.clone())?;
    ensure!(
        matches!(next.roster(&owner, invite("two")), Err(Error::Conflict)),
        "duplicate invitee"
    )?;
    let sent = next.roster(
        &owner,
        Action::Resend {
            invitation_id: "one".into(),
            expected_revision: Revision(1),
        },
    )?;
    equal!(
        sent.pointer("/revision")
            .and_then(serde_json::Value::as_str),
        Some("2"),
        "same invitation advanced"
    )?;
    ensure!(
        matches!(next.roster(&guest, accept(1)), Err(Error::Conflict)),
        "stale review"
    )?;
    let _revoked = next.roster(
        &owner,
        Action::Manage(Change::RevokeInvitation {
            invitation_id: "one".into(),
            expected_revision: Revision(2),
        }),
    )?;
    ensure!(next.roster(&guest, accept(3)).is_err(), "revoked invite")?;
    let _fresh = next.roster(&owner, invite("new"))?;
    clock.0.store(NOW + 100, Ordering::SeqCst);
    let roster = next.roster(&owner, Action::Snapshot)?;
    ensure!(
        roster.to_string().contains("expired"),
        "expired at deadline"
    )?;
    Ok(())
}

#[test]
fn roster_acceptance_and_management_use_authenticated_subject() -> support::TestResult {
    let mut host = authority(Arc::new(Memory::default()), Arc::new(TestClock::default()))?;
    let owner = principal("owner");
    let admin = principal("admin");
    let guest = principal("guest");
    let _added = host.roster(
        &owner,
        Action::Add {
            contributor_id: "admin".into(),
            role: Role::Admin,
        },
    )?;
    let _created = host.roster(&admin, invite("one"))?;
    ensure!(
        matches!(
            host.roster(&principal("wrong"), accept(1)),
            Err(Error::Forbidden)
        ),
        "wrong recipient"
    )?;
    let _accepted = host.roster(&guest, accept(1))?;
    ensure!(
        host.snapshot(&guest)?.grants.is_empty(),
        "membership grants no resources"
    )?;
    let change = Action::Manage(Change::ChangeRole {
        contributor_id: "guest".into(),
        role: Role::Viewer,
        expected_revision: Revision(1),
    });
    let _changed = host.roster(&admin, change.clone())?;
    ensure!(
        matches!(host.roster(&admin, change), Err(Error::Conflict)),
        "stale member edit"
    )?;
    ensure!(
        matches!(host.roster(&guest, invite("second")), Err(Error::Forbidden)),
        "viewer cannot invite"
    )?;
    let _removed = host.roster(
        &admin,
        Action::Manage(Change::RevokeMember {
            contributor_id: "guest".into(),
            expected_revision: Revision(2),
        }),
    )?;
    ensure!(
        host.snapshot(&guest).is_err(),
        "revocation affects existing connections"
    )?;
    Ok(())
}

#[test]
fn roster_demoted_administrator_loses_management_on_both_devices() -> support::TestResult {
    let mut host = authority(Arc::new(Memory::default()), Arc::new(TestClock::default()))?;
    let owner = principal("owner");
    let first = principal("admin");
    let mut second = first.clone();
    second.contributor.authenticated_as.subject = "other-device".into();
    let _added = host.roster(
        &owner,
        Action::Add {
            contributor_id: "admin".into(),
            role: Role::Admin,
        },
    )?;
    let _listed = host.roster(&second, Action::Snapshot)?;
    let _changed = host.roster(
        &owner,
        Action::Manage(Change::ChangeRole {
            contributor_id: "admin".into(),
            role: Role::Viewer,
            expected_revision: Revision(1),
        }),
    )?;
    for client in [&first, &second] {
        ensure!(
            matches!(host.roster(client, invite("new")), Err(Error::Forbidden)),
            "demotion must apply immediately"
        )?;
    }
    let _removed = host.roster(
        &owner,
        Action::Manage(Change::RevokeMember {
            contributor_id: "admin".into(),
            expected_revision: Revision(2),
        }),
    )?;
    for client in [&first, &second] {
        ensure!(
            matches!(host.snapshot(client), Err(Error::Forbidden)),
            "revocation must apply immediately"
        )?;
    }
    ensure!(
        host.roster(
            &owner,
            Action::Add {
                contributor_id: "admin".into(),
                role: Role::Admin
            }
        )
        .is_err(),
        "cannot revive revoked grants"
    )?;
    Ok(())
}
