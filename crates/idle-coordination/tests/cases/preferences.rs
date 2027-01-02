use std::sync::Arc;

use idle_coordination::{Error, persistence::Persistence};
use idle_protocol::v1::{
    Change, Record, WriteCondition,
    identity::Revision,
    membership::{Membership, MembershipStatus, Role},
    preferences::{PreferenceCommand, Preferences},
    projections::ProjectionKind,
    standalone::{Mutation, ViewDefinition},
};
use serde_json::{Value, json};

use super::support::{self, Memory, TestClock, authority, principal, request};

fn create(value: Value) -> serde_json::Result<PreferenceCommand> {
    Ok(PreferenceCommand::Save {
        expected: WriteCondition::Absent,
        value: serde_json::from_value(value)?,
    })
}

fn save() -> serde_json::Result<PreferenceCommand> {
    create(json!({
        "schema_version":1, "order":["list","board"], "hidden":["list"],
        "selected_view":"board",
        "views":{"list":{"source":"private-list"}, "board":{"source":"work"}},
        "groups":{"today":{"filter":"now"}},
        "profiles":{"editor":{"model":"local"}}, "automations":{"check":"42"}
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
    equal!(
        first.pointer("/value/selected_view"),
        Some(&json!("board")),
        "save returns the visible selection"
    )?;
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

fn edit(
    mut snapshot: Record<Preferences>,
    source: &str,
) -> idle_coordination::Result<PreferenceCommand> {
    let list = snapshot.value.views.get_mut("list").ok_or(Error::Invalid)?;
    let _previous = list.insert("source".into(), json!(source));
    Ok(PreferenceCommand::Save {
        expected: WriteCondition::Revision(snapshot.revision),
        value: Box::new(snapshot.value),
    })
}

#[test]
fn stale_editor_reloads_the_winning_view_and_selection() -> support::TestResult {
    let mut host = authority(Arc::new(Memory::default()), Arc::new(TestClock::default()))?;
    let owner = principal("owner");
    let _created = host.preferences(&owner, "main", save()?)?;
    let left =
        serde_json::from_value(host.preferences(&owner, "main", PreferenceCommand::Read)?)?;
    let mut right: Record<Preferences> =
        serde_json::from_value(host.preferences(&owner, "main", PreferenceCommand::Read)?)?;
    right.value.hidden = vec!["board".into()];
    right.value.selected_view = Some("list".into());
    let winner = host.preferences(&owner, "main", edit(right, "assigned")?)?;
    ensure!(
        matches!(
            host.preferences(&owner, "main", edit(left, "created")?),
            Err(Error::Conflict)
        ),
        "stale replacement accepted"
    )?;
    let refreshed = host.preferences(&owner, "main", PreferenceCommand::Read)?;
    equal!(refreshed, winner, "conflict changed the saved document")?;
    equal!(
        refreshed.get("revision"),
        Some(&json!("2")),
        "winning revision"
    )?;
    equal!(
        refreshed.pointer("/value/views/list/source"),
        Some(&json!("assigned")),
        "winning criteria"
    )?;
    equal!(
        refreshed.pointer("/value/selected_view"),
        Some(&json!("list")),
        "winning selection"
    )?;
    equal!(
        refreshed.pointer("/value/hidden"),
        Some(&json!(["board"])),
        "winning visibility"
    )?;
    Ok(())
}

#[test]
fn legacy_all_hidden_preferences_reopen_without_rewriting_choices() -> support::TestResult {
    let storage = Arc::new(Memory::default());
    let clock = Arc::new(TestClock::default());
    let mut host = authority(storage.clone(), clock.clone())?;
    let owner = principal("owner");
    let original = create(json!({
        "schema_version":1, "views":{"only":{"source":"mine"}}, "order":["only"]
    }))?;
    let _saved = host.preferences(&owner, "main", original)?;
    drop(host);

    // Reproduce a version-one store written before the last-view check.
    let bytes = storage.load("authority")?.ok_or(Error::Storage)?;
    let mut state: Value = serde_json::from_slice(&bytes)?;
    let record = state
        .get_mut("preferences")
        .and_then(Value::as_object_mut)
        .and_then(|records| records.values_mut().next())
        .ok_or(Error::Invalid)?;
    *record.pointer_mut("/value/hidden").ok_or(Error::Invalid)? = json!(["only"]);
    let legacy = record.clone();
    storage.compare_exchange(
        "authority",
        Some(&bytes),
        Some(&serde_json::to_vec(&state)?),
    )?;

    let mut reopened = authority(storage, clock)?;
    let current = reopened.preferences(&owner, "main", PreferenceCommand::Read)?;
    equal!(current, legacy, "legacy record changed on reopen")?;
    ensure!(
        current.pointer("/value/selected_view").is_none(),
        "invented a selection"
    )?;
    Ok(())
}

#[test]
fn saves_keep_a_view_reachable_and_the_selection_visible() -> support::TestResult {
    let mut host = authority(Arc::new(Memory::default()), Arc::new(TestClock::default()))?;
    let owner = principal("owner");
    for value in [
        json!({"schema_version":1,"views":{"only":{}},"order":["only"],"hidden":["only"]}),
        json!({"schema_version":1,"views":{"only":{}},"hidden":["only"]}),
        json!({"schema_version":1,"order":["all"],"hidden":["all"]}),
        json!({"schema_version":1,"order":["all","mine"],"hidden":["all"],"selected_view":"all"}),
        json!({"schema_version":1,"order":["all"],"selected_view":"missing"}),
    ] {
        ensure!(
            matches!(
                host.preferences(&owner, "main", create(value.clone())?),
                Err(Error::Invalid)
            ),
            "invalid visibility accepted for {value}"
        )?;
    }
    let _empty = host.preferences(&owner, "empty", create(json!({"schema_version":1}))?)?;
    let builtin = create(json!({
        "schema_version":1, "order":["all"], "views":{"mine":{}},
        "hidden":["mine"], "selected_view":"all"
    }))?;
    let _saved = host.preferences(&owner, "main", builtin)?;
    let private = create(json!({
        "schema_version":1, "order":["all"], "views":{"mine":{}},
        "hidden":["all"], "selected_view":"mine"
    }))?;
    let _saved = host.preferences(&owner, "other", private)?;
    Ok(())
}

#[test]
fn shared_views_count_even_when_omitted_from_the_private_order() -> support::TestResult {
    let mut host = authority(Arc::new(Memory::default()), Arc::new(TestClock::default()))?;
    let owner = principal("owner");
    let _shared = host.execute(
        &owner,
        request(
            &owner,
            "view",
            Mutation::View(Change {
                expected: WriteCondition::Absent,
                value: ViewDefinition {
                    id: "team".into(),
                    title: "Team".into(),
                    kind: ProjectionKind::Task,
                    schema_version: 1,
                    json: "{}".into(),
                },
            }),
        ),
    )?;
    let hidden = create(json!({"schema_version":1,"hidden":["team"]}))?;
    ensure!(
        matches!(
            host.preferences(&owner, "main", hidden),
            Err(Error::Invalid)
        ),
        "hid the only shared view"
    )?;
    let visible = create(json!({
        "schema_version":1, "views":{"mine":{}}, "order":["mine"],
        "hidden":["mine"], "selected_view":"team"
    }))?;
    let saved = host.preferences(&owner, "main", visible)?;
    equal!(
        saved.pointer("/value/selected_view"),
        Some(&json!("team")),
        "shared fallback"
    )?;
    let hide_both = serde_json::from_value(json!({
        "kind":"save", "expected":{"kind":"revision","value":"1"},
        "value":{"schema_version":1, "views":{"mine":{}}, "hidden":["mine","team"]}
    }))?;
    ensure!(
        matches!(
            host.preferences(&owner, "main", hide_both),
            Err(Error::Invalid)
        ),
        "replacement hid both private and shared views"
    )?;
    equal!(
        host.preferences(&owner, "main", PreferenceCommand::Read)?,
        saved,
        "invalid replacement changed the document"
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

#[test]
fn reviewed_preferences_recover_only_for_same_subject_scope_and_change() -> support::TestResult {
    let storage = Arc::new(Memory::default());
    let clock = Arc::new(TestClock::default());
    let mut host = authority(storage.clone(), clock.clone())?;
    let owner = principal("owner");
    let save_reviewed = |view: &str| {
        serde_json::from_value(json!({
            "kind":"save_reviewed","request_id":"view-1","expires_at":support::NOW.saturating_add(5000).to_string(),
            "expected":{"kind":"absent"},"value":{"schema_version":1,"order":[view],"selected_view":view}
        }))
    };
    let original = host.preferences(&owner, "main", save_reviewed("team")?)?;
    drop(host);
    let mut host = authority(storage, clock)?;
    equal!(
        host.preferences(&owner, "main", save_reviewed("team")?)?,
        original,
        "lost reply recovered"
    )?;
    equal!(
        host.preferences(&owner, "other", save_reviewed("team")?),
        Err(Error::Conflict),
        "different checkout"
    )?;
    equal!(
        host.preferences(&owner, "main", save_reviewed("other")?),
        Err(Error::Conflict),
        "changed content"
    )?;
    let mut alternate = owner.clone();
    alternate.contributor.authenticated_as.subject = "another-account".into();
    equal!(
        host.preferences(&alternate, "main", save_reviewed("team")?),
        Err(Error::Conflict),
        "different subject"
    )?;
    Ok(())
}
