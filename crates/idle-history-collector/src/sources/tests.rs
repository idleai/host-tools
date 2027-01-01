use super::{SourceReply, Sources};
use editchain_engine::Engine;
use serde_json::{Value, json};
use std::io;

fn run(store: &Sources, request: Value) -> io::Result<SourceReply> {
    store.execute(serde_json::from_value(request)?)
}

#[test]
fn source_lifecycle_and_replay() {
    let temp = tempfile::tempdir().expect("fixture succeeds");
    let chain = temp.path().join("history");
    drop(Engine::open(&chain).expect("fixture succeeds"));
    let store = Sources::open(&chain, temp.path()).expect("fixture succeeds");
    let connect = json!({"kind":"connect","provider":"github","account_ref":"user","locations":["a","b"],"event_types":["issue"]});
    let id = run(&store, connect.clone())
        .expect("fixture succeeds")
        .source_id;
    let before = std::fs::read(store.root.join(&id)).expect("fixture succeeds");
    let event = json!({"native_id":"123","revision":"v1","event_ms":999,"event_type":"issue","location":"a","payload":"first"});
    let mut intake = json!({"kind":"intake","source_id":id,"expected":1,"after":null,"cursor":"one","event":event});
    assert!(
        run(&store, intake.clone())
            .expect("fixture succeeds")
            .automatic
            .is_some(),
        "live event"
    );
    // Model a crash after durable append but before checkpoint publication.
    std::fs::write(store.root.join(&id), before).expect("fixture succeeds");
    assert!(
        run(&store, intake.clone())
            .expect("fixture succeeds")
            .automatic
            .is_none(),
        "append recovery"
    );
    let mut duplicate = intake.clone();
    *duplicate.pointer_mut("/after").expect("fixture field") = json!("one");
    assert!(
        run(&store, duplicate)
            .expect("fixture succeeds")
            .automatic
            .is_none(),
        "duplicate excluded"
    );
    let sample = run(
        &store,
        json!({"kind":"test","source_id":id,"expected":1,"event":event}),
    )
    .expect("fixture succeeds");
    assert!(sample.automatic.is_none(), "sample excluded");
    assert_eq!(
        sample.cursor.as_deref(),
        Some("one"),
        "sample does not advance"
    );
    *intake.pointer_mut("/after").expect("fixture field") = json!("one");
    *intake.pointer_mut("/cursor").expect("fixture field") = json!("two");
    *intake
        .pointer_mut("/event/revision")
        .expect("fixture field") = json!("v2");
    *intake
        .pointer_mut("/event/event_ms")
        .expect("fixture field") = json!(1);
    assert!(
        run(&store, intake.clone())
            .expect("fixture succeeds")
            .automatic
            .is_some(),
        "late revision"
    );
    *intake.pointer_mut("/after").expect("fixture field") = json!("two");
    *intake
        .pointer_mut("/event/revision")
        .expect("fixture field") = json!("v3");
    let other = Sources::open(&chain, temp.path()).expect("fixture succeeds");
    let change =
        |kind: &str, expected: u64| json!({"kind":kind,"source_id":id,"expected":expected});
    let _paused = run(&other, change("pause", 1)).expect("fixture succeeds");
    assert!(
        run(&store, intake.clone()).is_err(),
        "stale in-flight event"
    );
    *intake.pointer_mut("/expected").expect("fixture field") = json!(2);
    assert!(run(&store, intake.clone()).is_err(), "paused");
    let _resumed = run(&store, change("resume", 2)).expect("fixture succeeds");
    let _scope = run(
        &other,
        json!({"kind":"scope","source_id":id,"expected":3,"locations":["b"],"event_types":["issue"]}),
    ).expect("fixture succeeds");
    *intake.pointer_mut("/expected").expect("fixture field") = json!(4);
    assert!(run(&store, intake).is_err(), "revoked location");
    let _removed = run(&other, change("disconnect", 4)).expect("fixture succeeds");
    let reopened = Sources::open(&chain, temp.path()).expect("fixture succeeds");
    assert!(
        run(&reopened, change("resume", 5)).is_err(),
        "disconnect persists"
    );
    assert!(run(&reopened, connect).is_err(), "no implicit reconnect");
    assert_eq!(
        run(&reopened, change("status", 5))
            .expect("fixture succeeds")
            .cursor
            .as_deref(),
        Some("two"),
        "retained checkpoint"
    );
    let engine = editchain_store::IndexedTail::open(&chain).expect("fixture succeeds");
    assert_eq!(
        engine.chain().shared_ops().count(),
        3,
        "exactly one sample and two live revisions"
    );
    drop(engine);
    let _confirmed = run(
        &reopened,
        json!({"kind":"reconnect","source_id":id,"expected":5,"locations":["a"],"event_types":["issue"]}),
    ).expect("fixture succeeds");
    assert_eq!(
        run(&reopened, change("status", 6))
            .expect("fixture succeeds")
            .revision,
        6,
        "explicit reconnection"
    );
}

#[test]
fn collector_requires_a_reviewed_nonempty_scope() {
    let temp = tempfile::tempdir().expect("fixture succeeds");
    let chain = temp.path().join("history");
    drop(Engine::open(&chain).expect("fixture succeeds"));
    let mut service = crate::service::Service::new(
        crate::Binding {
            workspace: temp.path().to_path_buf(),
            chain,
            sessions: temp.path().join("sources"),
            helper: temp.path().join("unused"),
        },
        crate::ImportCancellation::default(),
    )
    .expect("fixture succeeds");
    let request = |locations: Value| {
        serde_json::to_vec(
            &json!({"id":27,"body":{"kind":"connect","provider":"github","account_ref":"work","locations":locations,"event_types":["issue"]}}),
        )
    };
    let refused: Value = serde_json::from_slice(
        &service
            .handle(&request(json!([])).expect("fixture succeeds"))
            .expect("fixture succeeds"),
    )
    .expect("fixture succeeds");
    assert!(refused.pointer("/body/Err").is_some(), "empty location set");
    let confirmed: Value = serde_json::from_slice(
        &service
            .handle(&request(json!(["org/repo"])).expect("fixture succeeds"))
            .expect("fixture succeeds"),
    )
    .expect("fixture succeeds");
    assert_eq!(
        confirmed.pointer("/body/Ok/revision"),
        Some(&json!(1)),
        "service accepts version one"
    );
    assert!(
        service
            .handle(br#"{"id":1,"body":{"kind":"execute"}}"#)
            .is_err(),
        "source cannot authorize execution"
    );
}
