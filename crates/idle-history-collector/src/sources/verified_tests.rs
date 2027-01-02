use super::{
    SourceContext, SourceError, SourceReply, SourceRequest, Sources, Status, VersionedReply,
    VersionedRequest,
};
use serde_json::{Value, json};
use std::{fs, path::Path};

fn owner() -> SourceContext {
    SourceContext {
        workspace: "team".to_owned(),
        chain: "events".to_owned(),
        contributor_id: "member".to_owned(),
        issuer: "sso".to_owned(),
        subject: "account".to_owned(),
        membership_revision: 4,
    }
}

fn connect() -> Value {
    json!({"kind":"connect","provider":"github","account_ref":"work",
        "locations":["a","b"],"event_types":["issue"]})
}

fn lookup() -> Value {
    json!({"kind":"lookup","provider":"github","account_ref":"work"})
}

fn change(id: &str, expected: u64, kind: &str) -> Value {
    json!({"kind":kind,"source_id":id,"expected":expected})
}

fn intake(id: &str, expected: u64, after: Option<&str>, cursor: &str) -> Value {
    json!({"kind":"intake","source_id":id,"expected":expected,"after":after,"cursor":cursor,
        "event":{"native_id":cursor,"revision":"1","location":"a","event_type":"issue",
        "event_ms":123,"payload":"text"}})
}

fn call(chain: &Path, context: &SourceContext, request: Value) -> Result<SourceReply, SourceError> {
    let typed = VersionedRequest {
        version: 1,
        request: serde_json::from_value(request)?,
    };
    Ok(Sources::execute_versioned(chain, context, typed)?.reply)
}

#[test]
fn versioned_source_contract() {
    let temp = tempfile::tempdir().expect("temporary directory");
    let chain = temp.path().join("chain");
    let context = owner();
    let request = |version| VersionedRequest {
        version,
        request: serde_json::from_value(connect()).expect("connect"),
    };
    assert!(
        matches!(
            Sources::execute_versioned(&chain, &context, request(2)),
            Err(SourceError::UnsupportedVersion)
        ),
        "unknown request version"
    );
    assert!(
        matches!(call(&chain, &context, lookup()), Err(SourceError::NotFound)),
        "lookup before connect"
    );
    assert!(!chain.exists(), "failed commands create no storage");
    for body in [
        connect(),
        lookup(),
        change("id", 1, "status"),
        intake("id", 1, None, "first"),
    ] {
        let command = json!({"version":1,"request":body});
        let typed: VersionedRequest =
            serde_json::from_value(command.clone()).expect("valid command");
        assert_eq!(
            serde_json::to_value(typed).expect("encode command"),
            command,
            "stable request shape"
        );
    }
    let result = Sources::execute_versioned(&chain, &context, request(1)).expect("first connect");
    let fixture = json!({"version":1,"reply":{
        "source_id":"aed0b6fde1266611675ed6e47a0f513f07b61a4e87861ad7f3bde385cfdc7194",
        "revision":1,"status":"connected","cursor":null,"automatic":null,
        "registration":{"provider":"github","account_ref":"work","locations":["a","b"],"event_types":["issue"]}}});
    assert_eq!(
        serde_json::to_value(result).expect("encoded reply"),
        fixture,
        "stable source reply"
    );
    let decoded: VersionedReply = serde_json::from_value(fixture).expect("typed response");
    assert_eq!(decoded.reply.status, Status::Connected, "initial state");
    assert!(
        serde_json::from_value::<VersionedReply>(json!({"version":2,"reply":decoded.reply}))
            .is_err(),
        "unsupported reply version"
    );
    assert!(
        serde_json::from_value::<VersionedRequest>(json!({"request":lookup()})).is_err(),
        "version required"
    );
    for invalid in [
        json!({"kind":"lookup","provider":"github","account_ref":"work","issuer":"other"}),
        json!({"kind":"pause","source_id":"id","expected":1,"membership_revision":4}),
        json!({"kind":"connect","provider":"github","account_ref":"work","locations":["a"],"event_types":["issue"],"subject":"other"}),
    ] {
        assert!(
            serde_json::from_value::<SourceRequest>(invalid).is_err(),
            "wire cannot supply authority"
        );
    }
}

#[test]
fn retries_recover_current_state_without_reconnecting_or_restoring_scope() {
    let temp = tempfile::tempdir().expect("temporary directory");
    let chain = temp.path().join("chain");
    let run = |request| call(&chain, &owner(), request);
    let id = run(connect()).expect("initial registration").source_id;
    let live = run(intake(&id, 1, None, "first")).expect("live admission");
    assert!(live.automatic.is_some(), "first intake returns a candidate");
    for (status, revision) in [
        (Status::Connected, 1),
        (Status::Paused, 2),
        (Status::Disconnected, 3),
    ] {
        for request in [connect(), lookup(), change(&id, 0, "status")] {
            let current = run(request).expect("read current state after reopening");
            assert_eq!(current.source_id, id, "stable identity");
            assert_eq!(current.revision, revision, "retry does not edit");
            assert_eq!(current.status, status, "no implicit lifecycle change");
            assert_eq!(current.cursor.as_deref(), Some("first"), "cursor retained");
            assert!(current.automatic.is_none(), "never repeat a candidate");
        }
        match status {
            Status::Connected => {
                let _paused = run(change(&id, 1, "pause")).expect("pause");
            }
            Status::Paused => {
                let _disconnected = run(change(&id, 2, "disconnect")).expect("disconnect");
            }
            Status::Disconnected | Status::ReviewRequired => {}
        }
    }
    assert!(
        matches!(
            run(change(&id, 3, "resume")),
            Err(SourceError::Disconnected)
        ),
        "explicit reconnect required"
    );
    let _restored = run(json!({"kind":"reconnect","source_id":id,"expected":3,"locations":["b"],"event_types":["issue"]})).expect("explicitly approve a narrower scope");
    assert!(
        matches!(run(connect()), Err(SourceError::ScopeConflict)),
        "old connect cannot restore a revoked location"
    );
    let current = run(lookup()).expect("lookup without old scope");
    assert_eq!(
        current.registration.locations,
        ["b"],
        "narrower scope retained"
    );
    assert!(
        matches!(
            run(intake(&id, 1, Some("first"), "late")),
            Err(SourceError::RevisionConflict)
        ),
        "stale registration"
    );
    assert!(
        matches!(
            run(intake(&id, 4, Some("first"), "late")),
            Err(SourceError::OutOfScope)
        ),
        "revoked location"
    );
    assert_eq!(
        run(lookup()).expect("read").cursor.as_deref(),
        Some("first"),
        "checkpoint unchanged"
    );
    assert_eq!(
        editchain_store::IndexedTail::open(&chain)
            .expect("read history")
            .chain()
            .shared_ops()
            .count(),
        1,
        "only the control event"
    );
}

#[test]
fn changed_membership_requires_review_and_explicit_resume() {
    let temp = tempfile::tempdir().expect("temporary directory");
    let chain = temp.path().join("chain");
    let old = owner();
    let new = SourceContext {
        membership_revision: 5,
        ..old.clone()
    };
    let id = call(&chain, &old, connect()).expect("create").source_id;
    let _live = call(&chain, &old, intake(&id, 1, None, "first")).expect("control event");
    let run = |request| call(&chain, &new, request);
    for request in [
        connect(),
        intake(&id, 1, Some("first"), "late"),
        change(&id, 1, "pause"),
    ] {
        assert!(
            matches!(run(request), Err(SourceError::MembershipConflict)),
            "new revision cannot silently adopt scope"
        );
    }
    let current = run(lookup()).expect("inspect for review");
    assert_eq!(
        current.status,
        Status::ReviewRequired,
        "changed membership blocks intake"
    );
    assert_eq!(
        current.cursor.as_deref(),
        Some("first"),
        "delayed event refused"
    );
    let reaffirm = |locations: Value| json!({"kind":"reaffirm","expected":1,"source_id":id,"locations":locations,"event_types":["issue"]});
    assert!(
        matches!(run(reaffirm(json!(["a"]))), Err(SourceError::ScopeConflict)),
        "review exact scope"
    );
    let reviewed = run(reaffirm(json!(["a", "b"]))).expect("confirmed");
    assert_eq!(
        reviewed.status,
        Status::Paused,
        "review does not start collection"
    );
    assert_eq!(reviewed.source_id, id, "same registration");
    assert_eq!(reviewed.revision, 2, "advance revision on review");
    assert!(
        matches!(
            call(&chain, &old, change(&id, 2, "disconnect")),
            Err(SourceError::MembershipConflict)
        ),
        "older revision cannot withdraw new approval"
    );
    assert!(
        matches!(
            run(intake(&id, 2, Some("first"), "late")),
            Err(SourceError::Paused)
        ),
        "explicit resume required"
    );
    let _resumed = run(change(&id, 2, "resume")).expect("resume");
    let withdrawn = call(
        &chain,
        &SourceContext {
            membership_revision: 6,
            ..new
        },
        change(&id, 3, "disconnect"),
    )
    .expect("withdraw under fresh membership");
    assert_eq!(withdrawn.status, Status::Disconnected, "withdrawn");
    assert_eq!(
        withdrawn.cursor.as_deref(),
        Some("first"),
        "retained existing checkpoint"
    );
    assert_eq!(
        editchain_store::IndexedTail::open(&chain)
            .expect("read history")
            .chain()
            .shared_ops()
            .count(),
        1,
        "no delayed append"
    );
}

#[test]
fn registration_is_private_to_each_logical_owner_and_channel() {
    let temp = tempfile::tempdir().expect("temporary directory");
    let chain = temp.path().join("chain");
    let context = owner();
    let id = call(&chain, &context, connect()).expect("create").source_id;
    for other in [
        SourceContext {
            workspace: "other".to_owned(),
            ..owner()
        },
        SourceContext {
            chain: "other".to_owned(),
            ..owner()
        },
        SourceContext {
            contributor_id: "other".to_owned(),
            ..owner()
        },
        SourceContext {
            issuer: "other".to_owned(),
            ..owner()
        },
        SourceContext {
            subject: "other".to_owned(),
            ..owner()
        },
    ] {
        assert!(
            matches!(call(&chain, &other, lookup()), Err(SourceError::NotFound)),
            "private lookup"
        );
        let other_id = call(&chain, &other, connect())
            .expect("independent owner")
            .source_id;
        assert_ne!(other_id, id, "different scoped identity");
        assert!(
            matches!(
                call(&chain, &other, change(&id, 1, "disconnect")),
                Err(SourceError::NotFound)
            ),
            "known ID grants no access"
        );
    }
    let legacy = Sources::open(&chain, temp.path()).expect("old channel");
    let run = |request| legacy.execute(serde_json::from_value(request).expect("legacy command"));
    assert!(run(lookup()).is_err(), "no implicit migration");
    let old_id = run(connect()).expect("legacy registration").source_id;
    assert_ne!(old_id, id, "different domain");
    assert!(
        run(change(&id, 1, "status")).is_err(),
        "legacy cannot inspect verified source"
    );
    assert!(
        matches!(
            call(&chain, &context, change(&old_id, 1, "status")),
            Err(SourceError::NotFound)
        ),
        "verified cannot inspect legacy source"
    );
    let reopened = Sources::open(&chain, temp.path()).expect("reopen legacy store");
    let retry = reopened
        .execute(serde_json::from_value(connect()).expect("retry"))
        .expect("lost reply recovery");
    assert_eq!(
        retry.source_id, old_id,
        "recover original legacy registration"
    );
    assert_eq!(retry.revision, 1, "no duplicate legacy registration");
}

#[test]
fn busy_source_store_refuses_without_waiting() {
    let temp = tempfile::tempdir().expect("temporary directory");
    let chain = temp.path().join("chain");
    let context = owner();
    let id = call(&chain, &context, connect()).expect("create").source_id;
    let root = fs::read_dir(&chain)
        .expect("private directory")
        .next()
        .expect("entry")
        .expect("directory")
        .path();
    let lock = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(root.join("owner.lock"))
        .expect("existing lock");
    lock.try_lock().expect("hold lock");
    assert!(
        matches!(
            call(&chain, &context, change(&id, 1, "disconnect")),
            Err(SourceError::Busy)
        ),
        "contended lock"
    );
    drop(lock);
    assert_eq!(
        call(&chain, &context, lookup()).expect("read").status,
        Status::Connected,
        "no queued change"
    );
}

#[test]
fn private_service_cannot_dispatch_verified_requests() {
    let temp = tempfile::tempdir().expect("temporary directory");
    let chain = temp.path().join("history");
    let id = call(&chain, &owner(), connect())
        .expect("verified source")
        .source_id;
    let mut service = crate::service::Service::new(
        crate::Binding {
            workspace: temp.path().to_path_buf(),
            chain: chain.clone(),
            sessions: temp.path().join("sessions"),
            helper: temp.path().join("unused"),
        },
        crate::ImportCancellation::default(),
    )
    .expect("legacy service");
    let frame = |body: &Value| serde_json::to_vec(&json!({"id":9,"body":body})).expect("frame");
    let command = change(&id, 1, "disconnect");
    assert!(
        service
            .handle(&frame(&json!({"version":1,"request":command})))
            .is_err(),
        "versioned commands require an embedding host"
    );
    for request in [lookup(), command] {
        let response: Value =
            serde_json::from_slice(&service.handle(&frame(&request)).expect("legacy command"))
                .expect("reply");
        assert_eq!(
            response,
            json!({"id":9,"body":{"Err":"source not found"}}),
            "legacy namespace refuses verified registration"
        );
    }
    let current = call(&chain, &owner(), lookup()).expect("verified lookup");
    assert_eq!(
        current.status,
        Status::Connected,
        "private channel did not withdraw registration"
    );
}
