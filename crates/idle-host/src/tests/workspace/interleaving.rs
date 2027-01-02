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
