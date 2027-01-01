use std::sync::Arc;

use idle_coordination::Error;
use idle_protocol::v1::{
    Change, WriteCondition,
    identity::Revision,
    membership::{Membership, MembershipStatus, Role},
    preferences::PreferenceCommand,
    standalone::Mutation,
};
use serde_json::json;

use super::support::{self, Memory, TestClock, authority, principal, request};

fn save() -> serde_json::Result<PreferenceCommand> {
    serde_json::from_value(json!({
        "kind":"save", "expected":{"kind":"absent"},
        "value":{"schema_version":1, "order":["list"], "hidden":["list"],
        "views":{"list":{"source":"private-list"}}, "groups":{"today":{"filter":"now"}},
        "profiles":{"editor":{"model":"local"}}, "automations":{"check":"42"}}
    }))
}

#[test]
fn private_views_are_conditional_and_isolated_across_members_and_checkouts() -> support::TestResult
{
    let storage = Arc::new(Memory::default());
    let clock = Arc::new(TestClock::default());
    let mut host = authority(storage.clone(), clock.clone())?;
    let owner = principal("owner");
    let viewer = principal("viewer");
    let _result = host.execute(
        &owner,
        request(
            &owner,
            "add",
            Mutation::Membership(Change {
                expected: WriteCondition::Absent,
                value: Membership {
                    contributor_id: "viewer".into(),
                    role: Role::Viewer,
                    status: MembershipStatus::Active,
                },
            }),
        ),
    )?;
    let first = host.preferences(&owner, "main", save()?)?;
    equal!(first.get("revision"), Some(&json!("1")), "first revision")?;
    ensure!(
        matches!(
            host.preferences(&owner, "main", save()?),
            Err(Error::Conflict)
        ),
        "stale edit accepted"
    )?;
    drop(host);
    let mut host = authority(storage, clock)?;
    equal!(
        host.preferences(&owner, "main", PreferenceCommand::Read)?,
        first,
        "reopen"
    )?;
    ensure!(
        host.preferences(&owner, "other", PreferenceCommand::Read)?
            .is_null(),
        "branch leak"
    )?;
    ensure!(
        host.preferences(&viewer, "main", PreferenceCommand::Read)?
            .is_null(),
        "member leak"
    )?;
    ensure!(
        !serde_json::to_string(&host.snapshot(&viewer)?)?.contains("private-list"),
        "shared snapshot leak"
    )?;
    let PreferenceCommand::Save { value, .. } = save()? else {
        return Err(Error::Invalid.into());
    };
    let next = host.preferences(
        &owner,
        "main",
        PreferenceCommand::Save {
            expected: WriteCondition::Revision(Revision(1)),
            value,
        },
    )?;
    equal!(
        next.get("revision"),
        Some(&json!("2")),
        "conditional save advances revision"
    )?;
    Ok(())
}

#[test]
fn preference_writes_validate_version_and_never_authorize_the_caller() -> support::TestResult {
    let mut host = authority(Arc::new(Memory::default()), Arc::new(TestClock::default()))?;
    let owner = principal("owner");
    ensure!(
        matches!(
            host.preferences(&principal("unknown"), "main", save()?),
            Err(Error::Forbidden)
        ),
        "non-member accessed preferences"
    )?;
    let PreferenceCommand::Save {
        mut value,
        expected,
    } = save()?
    else {
        return Err(Error::Invalid.into());
    };
    value.schema_version = 2;
    ensure!(
        matches!(
            host.preferences(
                &owner,
                "main",
                PreferenceCommand::Save {
                    expected: expected.clone(),
                    value: value.clone()
                }
            ),
            Err(Error::Version)
        ),
        "unknown version accepted"
    )?;
    value.schema_version = 1;
    value.order.push("list".into());
    ensure!(
        matches!(
            host.preferences(&owner, "main", PreferenceCommand::Save { expected, value }),
            Err(Error::Invalid)
        ),
        "duplicate order accepted"
    )?;
    ensure!(
        host.preferences(&owner, "main", PreferenceCommand::Read)?
            .is_null(),
        "failed writes changed state"
    )?;
    let _saved = host.preferences(&owner, "main", save()?)?;
    let mut second_account = owner.clone();
    second_account.contributor.authenticated_as.subject = "separate".into();
    ensure!(
        host.preferences(&second_account, "main", PreferenceCommand::Read)?
            .is_null(),
        "account leak"
    )?;
    ensure!(
        host.snapshot(&owner)?.grants.is_empty(),
        "preference granted access"
    )?;
    Ok(())
}
