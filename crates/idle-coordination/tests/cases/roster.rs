use super::support::{self, Memory, NOW, TestClock, authority, principal};
use idle_coordination::Error;
use idle_protocol::v1::{
    Record, WriteCondition,
    api::{ApiResult, ErrorCode},
    identity::{Revision, Timestamp},
    membership::{Invitation, InvitationStatus, Invitee, MembershipCommand as Change, Role},
    roster::{RosterChange, RosterCommand as Action},
    standalone::Mutation,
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
    equal!(
        next.roster(&owner, edit("revoked", 3, Role::Admin)),
        Err(Error::Conflict),
        "revoked invitation cannot be edited"
    )?;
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

fn reviewed(id: &str, change: RosterChange) -> Action {
    Action::Reviewed {
        request_id: id.into(),
        expires_at: Timestamp(NOW + 1_000),
        change,
    }
}

fn edit(id: &str, revision: u64, role: Role) -> Action {
    reviewed(
        id,
        RosterChange::ChangeInvitationRole {
            invitation_id: "one".into(),
            expected_revision: Revision(revision),
            role,
        },
    )
}

#[test]
fn roster_pending_role_requires_fresh_review_and_current_rights() -> support::TestResult {
    let mut host = authority(Arc::new(Memory::default()), Arc::new(TestClock::default()))?;
    let owner = principal("owner");
    let guest = principal("guest");
    let admin = principal("admin");
    let _admin = host.roster(
        &owner,
        Action::Add {
            contributor_id: "admin".into(),
            role: Role::Admin,
        },
    )?;
    let _viewer = host.roster(
        &owner,
        Action::Add {
            contributor_id: "viewer".into(),
            role: Role::Viewer,
        },
    )?;
    let _created = host.roster(
        &owner,
        reviewed(
            "invite",
            RosterChange::Manage(Change::Invite {
                invitation_id: "one".into(),
                invitee: Invitee::Contributor("guest".into()),
                role: Role::Viewer,
                expires_at: Timestamp(NOW + 100),
            }),
        ),
    )?;
    let change = edit("edit", 1, Role::Member);
    equal!(
        host.roster(&principal("viewer"), change.clone()),
        Err(Error::Forbidden),
        "viewer cannot edit"
    )?;
    equal!(
        host.roster(&admin, edit("owner", 1, Role::Owner)),
        Err(Error::Forbidden),
        "cannot grant ownership"
    )?;
    let pending: Record<Invitation> = serde_json::from_value(host.roster(&admin, change.clone())?)?;
    equal!(pending.revision, Revision(2), "edit advances once")?;
    equal!(
        pending.value.status,
        InvitationStatus::Pending,
        "still pending"
    )?;
    equal!(pending.value.role, Role::Member, "editor proposed")?;
    equal!(
        pending.value.invited_by,
        owner.contributor.contributor_id,
        "original inviter"
    )?;
    equal!(
        pending.value.expires_at,
        Timestamp(NOW + 100),
        "expiry unchanged"
    )?;
    equal!(
        host.snapshot(&guest),
        Err(Error::Forbidden),
        "no early membership"
    )?;
    equal!(
        host.roster(&admin, edit("stale", 1, Role::Admin)),
        Err(Error::Conflict),
        "stale role"
    )?;
    equal!(
        host.roster(&guest, accept(1)),
        Err(Error::Conflict),
        "old confirmation refused"
    )?;
    let _demoted = host.roster(
        &owner,
        Action::Manage(Change::ChangeRole {
            contributor_id: "admin".into(),
            expected_revision: Revision(1),
            role: Role::Viewer,
        }),
    )?;
    equal!(
        host.roster(&admin, change),
        Err(Error::Forbidden),
        "demotion blocks replay"
    )?;
    let _accepted = host.roster(&guest, accept(2))?;
    ensure!(
        host.snapshot(&guest)?
            .memberships
            .iter()
            .any(
                |row| row.value.contributor_id == guest.contributor.contributor_id
                    && row.value.role == Role::Member
            ),
        "accepted the revised role"
    )?;
    equal!(
        host.roster(&owner, edit("late", 3, Role::Viewer)),
        Err(Error::Conflict),
        "already accepted"
    )?;
    Ok(())
}

#[test]
fn roster_lost_resend_and_acceptance_replies_survive_restart() -> support::TestResult {
    let memory = Arc::new(Memory::default());
    let clock = Arc::new(TestClock::default());
    let owner = principal("owner");
    let guest = principal("guest");
    let mut host = authority(memory.clone(), clock.clone())?;
    let _created = host.roster(&owner, invite("one"))?;
    let change = edit("edit", 1, Role::Viewer);
    let edited = host.roster(&owner, change.clone())?;
    let resend = reviewed(
        "resend",
        RosterChange::Resend {
            invitation_id: "one".into(),
            expected_revision: Revision(2),
        },
    );
    memory.uncertain.store(true, Ordering::SeqCst);
    equal!(
        host.roster(&owner, resend.clone()),
        Err(Error::Storage),
        "lost resend reply"
    )?;
    drop(host);
    let mut host = authority(memory.clone(), clock.clone())?;
    let before = host.snapshot(&owner)?.as_of;
    let sent = host.roster(&owner, resend.clone())?;
    equal!(
        sent.get("revision").and_then(serde_json::Value::as_str),
        Some("3"),
        "single resend"
    )?;
    equal!(
        host.snapshot(&owner)?.as_of,
        before,
        "no resend notice on retry"
    )?;
    equal!(
        host.roster(&guest, accept(2)),
        Err(Error::Conflict),
        "resend invalidates old confirmation"
    )?;
    let acceptance = reviewed(
        "accept",
        RosterChange::Manage(Change::AcceptInvitation {
            invitation_id: "one".into(),
            expected_revision: Revision(3),
        }),
    );
    memory.uncertain.store(true, Ordering::SeqCst);
    equal!(
        host.roster(&guest, acceptance.clone()),
        Err(Error::Storage),
        "lost acceptance reply"
    )?;
    drop(host);
    clock.0.store(NOW + 100, Ordering::SeqCst);
    let mut host = authority(memory, clock)?;
    let before = host.snapshot(&owner)?;
    let accepted: Record<Invitation> =
        serde_json::from_value(host.roster(&guest, acceptance.clone())?)?;
    equal!(accepted.revision, Revision(4), "accepted once")?;
    equal!(
        accepted.value.status,
        InvitationStatus::Accepted {
            contributor_id: "guest".into()
        },
        "saved acceptance"
    )?;
    equal!(
        host.roster(&owner, resend)?,
        sent,
        "resend replay after acceptance"
    )?;
    equal!(host.roster(&owner, change)?, edited, "original edit result")?;
    equal!(
        host.snapshot(&owner)?,
        before,
        "replay changes no records or cursor"
    )?;
    equal!(
        host.roster(&principal("wrong"), acceptance.clone()),
        Err(Error::Forbidden),
        "wrong recipient"
    )?;
    let _removed = host.roster(
        &owner,
        Action::Manage(Change::RevokeMember {
            contributor_id: "guest".into(),
            expected_revision: Revision(1),
        }),
    )?;
    equal!(
        host.roster(&guest, acceptance),
        Err(Error::Forbidden),
        "removed recipient cannot replay"
    )?;
    Ok(())
}

#[test]
fn roster_retries_bind_subject_deadline_and_payload_and_keep_refusals() -> support::TestResult {
    let memory = Arc::new(Memory::default());
    let clock = Arc::new(TestClock::default());
    let owner = principal("owner");
    let mut other = owner.clone();
    other.contributor.authenticated_as.subject = "another-device".into();
    let mut host = authority(memory.clone(), clock.clone())?;
    let _created = host.roster(&owner, invite("one"))?;
    let premature = edit("future", 2, Role::Admin);
    equal!(
        host.roster(&owner, premature.clone()),
        Err(Error::Conflict),
        "future revision rejected"
    )?;
    let change = edit("edit", 1, Role::Viewer);
    let _edited = host.roster(&owner, change.clone())?;
    drop(host);
    let mut host = authority(memory, clock.clone())?;
    equal!(
        host.roster(&owner, premature),
        Err(Error::Conflict),
        "failure retained when revision becomes current"
    )?;
    equal!(
        host.roster(&other, change.clone()),
        Err(Error::Conflict),
        "changed subject"
    )?;
    equal!(
        host.roster(&owner, edit("edit", 2, Role::Admin)),
        Err(Error::Conflict),
        "changed payload"
    )?;
    let mut extended = change;
    if let Action::Reviewed { expires_at, .. } = &mut extended {
        *expires_at = Timestamp(NOW + 2_000);
    }
    equal!(
        host.roster(&owner, extended),
        Err(Error::Conflict),
        "changed deadline"
    )?;
    equal!(
        host.roster(&owner, edit("", 2, Role::Admin)),
        Err(Error::Invalid),
        "empty key"
    )?;
    clock.0.store(NOW + 100, Ordering::SeqCst);
    equal!(
        host.roster(&owner, edit("expired", 2, Role::Admin)),
        Err(Error::Expired),
        "expired invitation"
    )?;
    clock.0.store(NOW + 1_000, Ordering::SeqCst);
    let expired = reviewed(
        "too-late",
        RosterChange::Add {
            contributor_id: "late".into(),
            role: Role::Viewer,
        },
    );
    equal!(
        host.roster(&owner, expired),
        Err(Error::Expired),
        "request deadline"
    )?;
    Ok(())
}

#[test]
fn roster_and_shared_mutations_share_request_keys() -> support::TestResult {
    let mut host = authority(Arc::new(Memory::default()), Arc::new(TestClock::default()))?;
    let owner = principal("owner");
    let shared = |id: &str| {
        support::request(
            &owner,
            id,
            Mutation::Workspace(idle_protocol::v1::Change {
                expected: WriteCondition::Revision(Revision(1)),
                value: support::workspace(),
            }),
        )
    };
    let add = |id: &str, name: &str| {
        reviewed(
            id,
            RosterChange::Add {
                contributor_id: name.into(),
                role: Role::Viewer,
            },
        )
    };
    let _added = host.roster(&owner, add("first", "one"))?;
    ensure!(
        matches!(host.execute(&owner, shared("first"))?.result, ApiResult::Failure(error) if error.code == ErrorCode::IdempotencyConflict),
        "shared change cannot reuse roster key"
    )?;
    ensure!(
        matches!(
            host.execute(&owner, shared("second"))?.result,
            ApiResult::Success(_)
        ),
        "independent shared change"
    )?;
    equal!(
        host.roster(&owner, add("second", "two")),
        Err(Error::Conflict),
        "roster cannot reuse shared key"
    )?;
    Ok(())
}

#[test]
fn roster_reviewed_wire_keeps_legacy_commands() -> support::TestResult {
    let legacy = serde_json::json!({
        "kind": "manage",
        "data": {"kind": "accept_invitation", "invitation_id": "one", "expected_revision": "1"}
    });
    equal!(
        serde_json::to_value(accept(1))?,
        legacy,
        "legacy acceptance"
    )?;
    let wire = serde_json::json!({
        "kind": "reviewed",
        "data": {
            "request_id": "edit",
            "expires_at": (NOW + 1_000).to_string(),
            "change": {
                "kind": "change_invitation_role",
                "data": {"invitation_id": "one", "expected_revision": "1", "role": "member"}
            }
        }
    });
    equal!(
        serde_json::from_value::<Action>(wire.clone())?,
        edit("edit", 1, Role::Member),
        "reviewed role wire"
    )?;
    equal!(
        serde_json::to_value(edit("edit", 1, Role::Member))?,
        wire,
        "reviewed role round trip"
    )?;
    Ok(())
}
