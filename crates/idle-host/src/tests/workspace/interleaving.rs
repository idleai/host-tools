use super::super::{check, equal};
use super::{
    TestResult, bind, call, configuration,
    federation::{Login, enroll},
    git,
};
use crate::workspace::{Caller, IntakeError};
use idle_coordination::{
    Error,
    service::{Service, identity::Protocol},
};
use idle_history_collector::sources::{SourceError, VersionedRequest};
use idle_protocol::v1::checkout::Binding;
use serde_json::{Value, json};
use tokio::sync::oneshot;

fn source(request: Value) -> serde_json::Result<VersionedRequest> {
    Ok(VersionedRequest {
        version: 1,
        request: serde_json::from_value(request)?,
    })
}

fn setup() -> serde_json::Result<VersionedRequest> {
    source(
        json!({"kind":"connect","provider":"github","account_ref":"work",
        "locations":["a","b"],"event_types":["issue"]}),
    )
}

fn event(
    id: &str,
    expected: u64,
    after: Option<&str>,
    cursor: &str,
) -> serde_json::Result<VersionedRequest> {
    source(
        json!({"kind":"intake","source_id":id,"expected":expected,"after":after,"cursor":cursor,
        "event":{"location":"a","native_id":cursor,"revision":"1","event_ms":1,"event_type":"issue","payload":"body"}}),
    )
}

pub(super) async fn withdraw(service: &mut Service, right: &Value) -> TestResult {
    let binding: Binding = serde_json::from_value(right.clone())?;
    let source_id = Caller::Local
        .source(service, &binding, setup()?, |_, _| true)
        .await?
        .reply
        .source_id;
    let live = Caller::Local
        .source(
            service,
            &binding,
            event(&source_id, 1, None, "1")?,
            |_, _| true,
        )
        .await?;
    check(live.reply.automatic.is_some(), "accepted live event")?;
    let pending = event(&source_id, 1, Some("1"), "2")?;
    let scope = source(
        json!({"kind":"scope","source_id":source_id,"expected":1,"locations":["b"],"event_types":["issue"]}),
    )?;
    let _changed = Caller::Local
        .source(service, &binding, scope, |_, _| true)
        .await?;
    let stale = Caller::Local
        .source(service, &binding, pending, |_, _| true)
        .await;
    check(
        matches!(
            stale,
            Err(IntakeError::Source(SourceError::RevisionConflict))
        ),
        "reject withdrawn revision",
    )?;
    let withdrawn = Caller::Local
        .source(
            service,
            &binding,
            event(&source_id, 2, Some("1"), "2")?,
            |_, _| true,
        )
        .await;
    check(
        matches!(withdrawn, Err(IntakeError::Source(SourceError::OutOfScope))),
        "reject removed location",
    )?;
    Ok(())
}

pub(super) async fn verify_retained(service: &mut Service, window: &Value) -> TestResult {
    let binding = serde_json::from_value(window.clone())?;
    let lookup = source(json!({"kind":"lookup","provider":"github","account_ref":"work"}))?;
    let state = Caller::Local
        .source(service, &binding, lookup, |_, _| true)
        .await?
        .reply;
    equal(
        state.cursor.as_deref(),
        Some("1"),
        "only authorized cursor persisted",
    )?;
    equal(state.revision, 2, "scope change persisted")?;
    let engine = editchain_store::IndexedTail::open(&service.engine.chain)?;
    equal(
        engine.chain().shared_ops().count(),
        1,
        "earlier history retained without late event",
    )?;
    Ok(())
}

#[tokio::test]
async fn membership_and_account_are_rechecked_for_delayed_events() -> TestResult {
    let temp = tempfile::tempdir()?;
    let root = temp.path().join("checkout");
    std::fs::create_dir(&root)?;
    git(&root, &["init", "-b", "main"])?;
    let mut service = configuration(temp.path())?.open().await?;
    let owner = bind(&mut service, "owner").await?;
    let login = Login::new(Protocol::Saml);
    let binding = enroll(&mut service, &owner, &login).await?;
    let caller = Caller::Member(login.connection());
    let id = caller
        .source(&mut service, &binding, setup()?, |_, _| true)
        .await?
        .reply
        .source_id;
    let denied = caller
        .source(&mut service, &binding, event(&id, 1, None, "1")?, |_, _| {
            false
        })
        .await;
    check(
        matches!(denied, Err(IntakeError::Authority(Error::Forbidden))),
        "account permission withdrawn",
    )?;
    let pending = event(&id, 1, None, "1")?;
    let _removed = call(
        &mut service,
        &owner,
        json!({"kind":"roster","data":{"kind":"manage","data":{
            "kind":"revoke_member","contributor_id":"guest","expected_revision":"1"
        }}}),
    )
    .await?;
    let revoked = caller
        .source(&mut service, &binding, pending, |_, _| true)
        .await;
    check(
        matches!(revoked, Err(IntakeError::Authority(Error::Forbidden))),
        "member removed before admission",
    )?;
    let engine = editchain_store::IndexedTail::open(&service.engine.chain)?;
    equal(
        engine.chain().shared_ops().count(),
        0,
        "neither refusal appends history",
    )?;
    Ok(())
}

#[tokio::test]
async fn two_live_checkouts_revalidate_a_delayed_file_read() -> TestResult {
    let first = tempfile::tempdir()?;
    let second = tempfile::tempdir()?;
    let a = first.path().join("checkout");
    let b = second.path().join("checkout");
    std::fs::create_dir(&a)?;
    git(&a, &["init", "-b", "main"])?;
    let mut primary = configuration(first.path())?.open().await?;
    std::fs::write(a.join("file"), "original")?;
    git(&a, &["add", ".idle", "file"])?;
    git(&a, &["commit", "-m", "base"])?;
    git(
        &a,
        &[
            "worktree",
            "add",
            "-b",
            "other",
            b.to_str().ok_or(Error::Invalid)?,
        ],
    )?;
    let mut alternate = configuration(second.path())?;
    alternate.workspace.id = "second".into();
    alternate.workspace.chain = "second-chain".into();
    let mut linked = alternate.open().await?;
    let left = bind(&mut primary, "left").await?;
    let right = bind(&mut linked, "right").await?;
    let (started, ready) = oneshot::channel();
    let (release, waiting) = oneshot::channel();
    let file = std::fs::File::open(a.join("file"))?;
    let reader = tokio::spawn(async move {
        let _sent = started.send(());
        let _finish = waiting.await;
        std::io::read_to_string(file)
    });
    ready.await?;
    git(&a, &["checkout", "--detach", "HEAD"])?;
    let detached = bind(&mut primary, "left").await?;
    let _sent = release.send(());
    let content = reader.await??;
    equal(content.as_str(), "original", "completed original read")?;
    let validate = json!({"kind":"validate"});
    equal(
        &call(&mut primary, &left, validate.clone()).await,
        &Err(Error::Conflict),
        "stale file completion",
    )?;
    equal(
        &call(&mut linked, &left, validate.clone()).await,
        &Err(Error::Conflict),
        "cannot route to linked checkout",
    )?;
    let _current = call(&mut primary, &detached, validate).await?;
    let _closed = call(&mut primary, &detached, json!({"kind":"close"})).await?;
    let remaining = call(&mut linked, &right, json!({"kind":"snapshot"})).await?;
    equal(
        remaining.pointer("/workspace/value/chain"),
        Some(&json!("second-chain")),
        "other checkout still live",
    )?;
    Ok(())
}

async fn profile(service: &mut Service, selection: &Value, model: &str) -> TestResult<Value> {
    let operation = json!({"kind":"preferences","data":{
        "kind":"save","expected":{"kind":"absent"},"value":{
            "schema_version":1,"profiles":{"editor":{"model":model}}
        }
    }});
    let _saved = call(service, selection, operation).await?;
    let record = call(
        service,
        selection,
        json!({"kind":"preferences","data":{"kind":"read"}}),
    )
    .await?;
    equal(
        record
            .pointer("/value/profiles/editor/model")
            .and_then(Value::as_str),
        Some(model),
        "profile from selected branch",
    )?;
    Ok(record)
}

#[tokio::test]
async fn delayed_profile_and_activity_stay_in_their_original_window() -> TestResult {
    use idle_protocol::v1::checkout::BoundReply;

    let first = tempfile::tempdir()?;
    let second = tempfile::tempdir()?;
    let root = first.path().join("checkout");
    let linked_root = second.path().join("checkout");
    std::fs::create_dir(&root)?;
    git(&root, &["init", "-b", "main"])?;
    let mut primary = configuration(first.path())?.open().await?;
    git(&root, &["add", ".idle"])?;
    git(&root, &["commit", "-m", "initial"])?;
    git(
        &root,
        &[
            "worktree",
            "add",
            "-b",
            "parallel",
            linked_root.to_str().ok_or(Error::Invalid)?,
        ],
    )?;
    let mut linked = configuration(second.path())?.open().await?;
    let left = bind(&mut primary, "left").await?;
    let right = bind(&mut linked, "right").await?;
    let original: Binding = serde_json::from_value(left.clone())?;
    let parallel: Binding = serde_json::from_value(right.clone())?;
    let saved = profile(&mut primary, &left, "primary-model").await?;
    let separate = profile(&mut linked, &right, "parallel-model").await?;
    withdraw(&mut primary, &left).await?;
    let chain = primary.engine.chain.clone();
    let stamp = original.clone();
    let (started, ready) = oneshot::channel();
    let (release, waiting) = oneshot::channel();
    let reader = tokio::spawn(async move {
        let _sent = started.send(());
        let _finish = waiting.await;
        let tail = editchain_store::IndexedTail::open(&chain)?;
        let activity = tail.chain().shared_ops().next().ok_or(Error::Invalid)?;
        Ok::<_, Error>([
            BoundReply {
                binding: stamp.clone(),
                result: saved,
            },
            BoundReply {
                binding: stamp,
                result: serde_json::to_value(activity.id)?,
            },
        ])
    });
    ready.await?;
    git(&root, &["checkout", "-qb", "next"])?;
    let _sent = release.send(());
    let replies = reader.await??;
    // A switch can precede the window's rebind. Even a locally matching stamp
    // must be checked against the current Git checkout.
    for reply in &replies {
        let stale = Caller::Local
            .complete_read(&mut primary, &original, reply.clone())
            .await;
        equal(
            &stale,
            &Err(Error::Conflict),
            "late read after branch switch",
        )?;
        let crossed = Caller::Local
            .complete_read(&mut linked, &parallel, reply.clone())
            .await;
        equal(
            &crossed,
            &Err(Error::Conflict),
            "late read routed to the other worktree",
        )?;
    }
    let next = bind(&mut primary, "left").await?;
    let read = json!({"kind":"preferences","data":{"kind":"read"}});
    check(
        call(&mut primary, &next, read.clone()).await?.is_null(),
        "no profile on the new branch",
    )?;
    git(&root, &["checkout", "--detach", "HEAD"])?;
    let detached = bind(&mut primary, "left").await?;
    check(
        call(&mut primary, &detached, read.clone()).await?.is_null(),
        "no profile at detached HEAD",
    )?;
    git(&root, &["checkout", "main"])?;
    let back = bind(&mut primary, "left").await?;
    let current = serde_json::from_value(back.clone())?;
    for reply in replies {
        let returned = Caller::Local
            .complete_read(&mut primary, &current, reply)
            .await;
        equal(
            &returned,
            &Err(Error::Conflict),
            "no revival on return to main",
        )?;
    }
    let other = BoundReply {
        binding: parallel.clone(),
        result: separate.clone(),
    };
    let retained = Caller::Local
        .complete_read(&mut linked, &parallel, other)
        .await?;
    equal(
        &retained,
        &separate,
        "unaffected window receives its own profile",
    )?;
    let fresh = call(&mut primary, &back, read).await?;
    equal(
        fresh.pointer("/value/profiles/editor/model"),
        Some(&json!("primary-model")),
        "fresh read only on original branch",
    )?;
    Ok(())
}

#[tokio::test]
async fn account_switch_rejects_pending_reads_writes_and_intake() -> TestResult {
    use idle_coordination::service::Command;
    use idle_protocol::v1::checkout::BoundReply;

    let temp = tempfile::tempdir()?;
    let root = temp.path().join("checkout");
    std::fs::create_dir(&root)?;
    git(&root, &["init", "-b", "main"])?;
    let mut service = configuration(temp.path())?.open().await?;
    let owner = bind(&mut service, "guest").await?;
    let binding = serde_json::from_value(owner.clone())?;
    let login = Login::new(Protocol::Oidc);
    let guest = enroll(&mut service, &owner, &login).await?;
    let member = Caller::Member(login.connection());
    let source_id = Caller::Local
        .source(&mut service, &binding, setup()?, |_, _| true)
        .await?
        .reply
        .source_id;
    let payload = profile(&mut service, &owner, "owner-only").await?;
    let pending = BoundReply {
        binding: binding.clone(),
        result: payload,
    };
    let crossed = member
        .complete_read(&mut service, &guest, pending.clone())
        .await;
    equal(
        &crossed,
        &Err(Error::Conflict),
        "another member's selection",
    )?;
    let stale = member
        .complete_read(&mut service, &binding, pending.clone())
        .await;
    equal(
        &stale,
        &Err(Error::Conflict),
        "old account reply cannot validate",
    )?;
    let write: Command = serde_json::from_value(json!({"kind":"bound","data":{
        "binding":binding,"operation":{"kind":"preferences","data":{"kind":"save",
        "expected":{"kind":"revision","value":"1"},"value":{"schema_version":1}}}
    }}))?;
    equal(
        &login.connection().call(&mut service, write).await,
        &Err(Error::Conflict),
        "old account cannot save",
    )?;
    let rejected = member
        .source(
            &mut service,
            &binding,
            event(&source_id, 1, None, "1")?,
            |_, _| true,
        )
        .await;
    check(
        matches!(rejected, Err(IntakeError::Authority(Error::Conflict))),
        "old account cannot advance intake",
    )?;
    let retained = Caller::Local
        .complete_read(&mut service, &binding, pending)
        .await?;
    equal(
        retained.pointer("/value/profiles/editor/model"),
        Some(&json!("owner-only")),
        "original owner still valid",
    )?;
    let current = call(
        &mut service,
        &owner,
        json!({"kind":"preferences","data":{"kind":"read"}}),
    )
    .await?;
    equal(&current, &retained, "no cross-account write")?;
    let engine = editchain_store::IndexedTail::open(&service.engine.chain)?;
    equal(
        engine.chain().shared_ops().count(),
        0,
        "no cross-account intake",
    )?;
    Ok(())
}
