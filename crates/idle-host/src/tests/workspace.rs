use idle_coordination::{
    Error,
    service::{Service, native::Configuration},
};
use idle_history_collector::sources::Sources;
use serde_json::{Value, json};
use std::{path::Path, process::Command};
use tokio_util::sync::CancellationToken;

type TestResult<T = ()> = Result<T, Box<dyn std::error::Error>>;

fn git(root: &Path, args: &[&str]) -> TestResult {
    let out = Command::new("git")
        .current_dir(root)
        .args([
            "-c",
            "user.name=Idle",
            "-c",
            "user.email=test@example.invalid",
        ])
        .args(args)
        .output()?;
    if !out.status.success() {
        return Err(String::from_utf8_lossy(&out.stderr).into_owned().into());
    }
    Ok(())
}

fn configuration(base: &Path) -> serde_json::Result<Configuration> {
    serde_json::from_value(json!({
        "workspace_root":base.join("checkout"),"chain_directory":base.join("chain"),
        "device_directory":base.join("device"),"state_directory":base.join("private"),
        "workspace":{"id":"workspace","name":"Repository","chain":"logical-chain",
        "mode":{"kind":"standalone","repository":{"id":"repository","name":"Repository"}}},
        "contributor":{"contributor_id":"owner","authenticated_as":{"issuer":"test","subject":"owner"}},
        "resume_sharing":false
    }))
}

async fn bind(service: &mut Service, window: &str) -> idle_coordination::Result<Value> {
    service
        .call(
            serde_json::from_value(
                json!({"kind":"bind_workspace","data":{"window":window,"version":1}}),
            )?,
            &CancellationToken::new(),
        )
        .await
}

async fn call(
    service: &mut Service,
    binding: &Value,
    operation: Value,
) -> idle_coordination::Result<Value> {
    let command = serde_json::from_value(
        json!({"kind":"bound","data":{"binding":binding,"operation":operation}}),
    )?;
    let reply = service.call(command, &CancellationToken::new()).await?;
    if reply.get("binding") != Some(binding) {
        return Err(Error::Conflict);
    }
    reply.get("result").cloned().ok_or(Error::Invalid)
}

async fn switch(service: &mut Service, root: &Path) -> TestResult {
    let original = bind(service, "left").await?;
    let delayed = call(service, &original, json!({"kind":"snapshot"})).await?;
    git(root, &["checkout", "-qb", "next"])?;
    super::equal(
        &call(service, &original, json!({"kind":"validate"})).await,
        &Err(Error::Conflict),
        "reject late response",
    )?;
    let next = bind(service, "left").await?;
    super::check(
        next.get("generation") != original.get("generation"),
        "new lifetime",
    )?;
    super::check(
        delayed.get("workspace").is_some(),
        "read completed before switch",
    )?;
    git(root, &["checkout", "--detach", "HEAD"])?;
    let detached = bind(service, "left").await?;
    super::check(
        detached.get("branch").is_some_and(Value::is_null)
            && detached.get("head").is_some_and(Value::is_string),
        "detached",
    )?;
    git(root, &["checkout", "main"])?;
    let linked = root.with_file_name("linked");
    git(
        root,
        &[
            "worktree",
            "add",
            linked.to_str().ok_or(Error::Invalid)?,
            "next",
        ],
    )?;
    let current = bind(service, "left").await?;
    let located = call(service, &current, json!({"kind":"locate","data":"next"})).await?;
    super::equal(
        &located.get("occupied"),
        &Some(&json!(linked.canonicalize()?)),
        "reuse linked checkout",
    )?;
    super::equal(
        &call(service, &original, json!({"kind":"validate"})).await,
        &Err(Error::Conflict),
        "reject A-B-A",
    )?;
    Ok(())
}

async fn invitations(service: &mut Service, left: &Value) -> TestResult {
    let manage = |data: Value| json!({"kind":"roster","data":{"kind":"manage","data":data}});
    let invite = manage(
        json!({"kind":"invite","invitation_id":"invite1","invitee":{"kind":"contributor","value":"guest"},"role":"viewer","expires_at":"4102444800000"}),
    );
    let _created = call(service, left, invite).await?;
    let _resent=call(service,left,json!({"kind":"roster","data":{"kind":"resend","data":{"invitation_id":"invite1","expected_revision":"1"}}})).await?;
    let _revoked = call(
        service,
        left,
        manage(
            json!({"kind":"revoke_invitation","invitation_id":"invite1","expected_revision":"2"}),
        ),
    )
    .await?;
    Ok(())
}

fn withdraw(base: &Path) -> TestResult {
    let chain = base.join("chain");
    std::fs::create_dir_all(&chain)?;
    let store = Sources::open(&chain, &base.join("checkout"))?;
    let source=store.execute(serde_json::from_value(json!({"kind":"connect","provider":"github","account_ref":"local","locations":["a","b"],"event_types":["issue"]}))?)?;
    let pending = serde_json::from_value(
        json!({"kind":"intake","source_id":source.source_id,"expected":1,"cursor":"1","event":{"location":"a","native_id":"1","event_ms":1,"revision":"1","event_type":"issue","payload":"later"}}),
    )?;
    let _change=store.execute(serde_json::from_value(json!({"kind":"scope","source_id":source.source_id,"expected":1,"locations":["b"],"event_types":["issue"]}))?)?;
    let reopened = Sources::open(&chain, &base.join("checkout"))?;
    super::check(
        reopened.execute(pending).is_err(),
        "withdrawn source rejected",
    )?;
    Ok(())
}

#[tokio::test]
async fn two_windows_reject_stale_results_and_retain_confirmed_state() -> TestResult {
    let temp = tempfile::tempdir()?;
    let base = temp.path();
    let root = base.join("checkout");
    std::fs::create_dir(&root)?;
    git(&root, &["init", "-b", "main"])?;
    let mut service = configuration(base)?.open().await?;
    git(&root, &["add", ".idle"])?;
    git(&root, &["commit", "-m", "initial"])?;
    switch(&mut service, &root).await?;
    let left = bind(&mut service, "left").await?;
    let right = bind(&mut service, "right").await?;
    let save = json!({"kind":"preferences","data":{"kind":"save","expected":{"kind":"absent"},
        "value":{"schema_version":1,"views":{"first":{"filter":"mine"},"second":{"filter":"team"}},
        "order":["first","second"],"selected_view":"second","hidden":["first"]}}});
    let saved = call(&mut service, &left, save.clone()).await?;
    super::equal(
        &call(&mut service, &right, save).await,
        &Err(Error::Conflict),
        "no lost update",
    )?;
    invitations(&mut service, &right).await?;
    withdraw(base)?;
    drop(service);
    let mut reopened = configuration(base)?.open().await?;
    super::equal(
        &call(&mut reopened, &left, json!({"kind":"validate"})).await,
        &Err(Error::Conflict),
        "restart retires windows",
    )?;
    let current = bind(&mut reopened, "left").await?;
    let read = call(
        &mut reopened,
        &current,
        json!({"kind":"preferences","data":{"kind":"read"}}),
    )
    .await?;
    super::equal(&read, &saved, "private save survives")?;
    let roster = call(
        &mut reopened,
        &current,
        json!({"kind":"roster","data":{"kind":"snapshot"}}),
    )
    .await?;
    super::equal(
        &roster.pointer("/invitations/0/value/status/kind"),
        &Some(&json!("revoked")),
        "withdrawal survives",
    )?;
    Ok(())
}
