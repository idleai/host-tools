use super::super::{check, equal};
use super::{TestResult, bind, call, configuration, git};
use idle_coordination::{
    Error, Result,
    service::{
        Command, Service,
        identity::{
            AuditEvent, AuditSink, Connection, ContributorDirectory, IdentityProvider, Outcome,
            Protocol, Provider, VerifiedSubject,
        },
    },
};
use idle_protocol::v1::{
    checkout::{Acceptance, Binding, Selection},
    identity::{ContributorId, ExternalIdentity, Revision, Timestamp, WorkspaceId},
};
use serde_json::{Value, json};
use std::{
    sync::Mutex,
    time::{SystemTime, UNIX_EPOCH},
};

pub(super) struct Login {
    provider: Provider,
    verified: Provider,
    audit: Mutex<Vec<Outcome>>,
    subject: String,
    expiry: Timestamp,
}

impl Login {
    pub(super) fn new(protocol: Protocol) -> Self {
        let issuer = "https://id.example.org".to_owned();
        let provider = Provider {
            protocol,
            issuer,
            realm: "product".into(),
            audience: "workspace-host".into(),
        };
        Self {
            verified: provider.clone(),
            provider,
            audit: Mutex::default(),
            subject: "immutable-42".into(),
            expiry: Timestamp(u64::MAX),
        }
    }
    pub(super) fn connection(&self) -> Connection<'_> {
        Connection::new(self, &Directory, self)
    }
}

impl AuditSink for Login {
    fn record(&self, event: AuditEvent<'_>) {
        self.audit.lock().expect("audit lock").push(event.outcome);
    }
}

impl IdentityProvider for Login {
    fn provider(&self) -> &Provider {
        &self.provider
    }
    fn verified_subject(&self, workspace: &WorkspaceId) -> Result<VerifiedSubject> {
        if workspace.0 != "workspace" {
            return Err(Error::Forbidden);
        }
        Ok(VerifiedSubject {
            provider: self.verified.clone(),
            subject: self.subject.clone(),
            expires_at: self.expiry,
        })
    }
}

struct Directory;

impl ContributorDirectory for Directory {
    fn resolve(
        &self,
        workspace: &WorkspaceId,
        identity: &ExternalIdentity,
    ) -> Result<ContributorId> {
        if workspace.0 != "workspace" || identity.subject != "immutable-42" {
            return Err(Error::Forbidden);
        }
        // Multiple verified providers may link to the same member. A pending
        // external invitation still belongs to exactly one provider identity.
        Ok("guest".into())
    }
}

async fn open_service() -> TestResult<(tempfile::TempDir, Service)> {
    let directory = tempfile::tempdir()?;
    let root = directory.path().join("checkout");
    std::fs::create_dir(&root)?;
    git(&root, &["init", "-b", "main"])?;
    let service = configuration(directory.path())?.open().await?;
    Ok((directory, service))
}

fn deadline() -> TestResult<String> {
    let now = u64::try_from(SystemTime::now().duration_since(UNIX_EPOCH)?.as_millis())?;
    Ok(now.saturating_add(600_000).to_string())
}

fn select() -> Command {
    Command::BindWorkspace(Selection {
        version: 1,
        window: "guest".into(),
    })
}

pub(super) async fn enroll(
    service: &mut Service,
    owner: &Value,
    login: &Login,
) -> TestResult<Binding> {
    let identity = login.provider.identity(&login.subject)?;
    let _invite=call(service,owner,json!({"kind":"roster","data":{"kind":"manage","data":{
        "kind":"invite","invitation_id":"external","invitee":{"kind":"external","value":identity},
        "role":"viewer","expires_at":deadline()?
    }}})).await?;
    let reviewed = |revision: &str| -> TestResult<Command> {
        Ok(Command::AcceptReviewedInvitation(Acceptance {
            workspace: "workspace".into(),
            invitation_id: "external".into(),
            request_id: format!("accept-{revision}").as_str().into(),
            expires_at: Timestamp(deadline()?.parse()?),
            expected_revision: Revision(revision.parse()?),
        }))
    };
    let _changed=call(service,owner,json!({"kind":"roster","data":{"kind":"reviewed","data":{
        "request_id":"change-role","expires_at":deadline()?,
        "change":{"kind":"change_invitation_role","data":{"invitation_id":"external","expected_revision":"1","role":"member"}}
    }}})).await?;
    let guest = login.connection();
    equal(
        &guest.call(service, select()).await,
        &Err(Error::Forbidden),
        "pending grants no access",
    )?;
    equal(
        &guest.call(service, reviewed("1")?).await,
        &Err(Error::Conflict),
        "old role rejected",
    )?;
    let confirm = reviewed("2")?;
    let mut other = Login::new(login.provider.protocol.clone());
    other.provider.realm = "another-tenant".into();
    other.verified.clone_from(&other.provider);
    equal(
        &other.connection().call(service, confirm.clone()).await,
        &Err(Error::Forbidden),
        "different tenant",
    )?;
    let accepted = guest.call(service, confirm.clone()).await?;
    equal(
        accepted.pointer("/value/role"),
        Some(&json!("member")),
        "accept latest role",
    )?;
    equal(
        &guest.call(service, confirm).await?,
        &accepted,
        "recover acceptance",
    )?;
    Ok(serde_json::from_value(
        guest.call(service, select()).await?,
    )?)
}

#[tokio::test]
async fn verified_recipient_uses_one_authority_for_each_protocol() -> TestResult {
    for protocol in [
        Protocol::Oidc,
        Protocol::Saml,
        Protocol::Other("workforce".into()),
    ] {
        let (_directory, mut service) = open_service().await?;
        let owner = bind(&mut service, "owner").await?;
        let mut login = Login::new(protocol);
        let binding = enroll(&mut service, &owner, &login).await?;
        let guest = login.connection();
        let manage = serde_json::from_value(
            json!({"kind":"bound","data":{"binding":binding,"operation":{"kind":"roster","data":{"kind":"snapshot"}}}}),
        )?;
        equal(
            &guest.call(&mut service, manage).await,
            &Err(Error::Forbidden),
            "member cannot manage roster",
        )?;
        equal(
            &guest.call(&mut service, Command::JoinRequest).await,
            &Err(Error::Forbidden),
            "no peer controls",
        )?;
        let read = serde_json::from_value(
            json!({"kind":"bound","data":{"binding":binding,"operation":{"kind":"preferences","data":{"kind":"read"}}}}),
        )?;
        check(
            guest
                .call(&mut service, read)
                .await?
                .get("result")
                .is_some_and(Value::is_null),
            "independent preferences",
        )?;
        equal(
            service.principal.contributor.contributor_id.0.as_str(),
            "owner",
            "owner unchanged",
        )?;
        login.expiry = Timestamp(0);
        equal(
            &login.connection().call(&mut service, select()).await,
            &Err(Error::Expired),
            "expired identity",
        )?;
        login.expiry = Timestamp(u64::MAX);
        login.verified.issuer.push('/');
        equal(
            &login.connection().call(&mut service, select()).await,
            &Err(Error::Forbidden),
            "exact issuer",
        )?;
        login.verified.clone_from(&login.provider);
        login.subject = "unlinked".into();
        equal(
            &login.connection().call(&mut service, select()).await,
            &Err(Error::Forbidden),
            "unlinked subject",
        )?;
        let audit = login.audit.lock().map_err(|_poison| Error::Storage)?;
        check(
            audit.contains(&Outcome::Returned),
            "successful dispatch audited",
        )?;
        check(
            audit.contains(&Outcome::Refused(Error::Expired)),
            "expiry audited",
        )?;
        check(
            audit.contains(&Outcome::Refused(Error::Forbidden)),
            "refusal audited",
        )?;
    }
    Ok(())
}

#[test]
fn same_subject_in_distinct_protocols_is_not_an_account_link() -> TestResult {
    let oidc = Login::new(Protocol::Oidc);
    let subject = oidc.provider.identity("same")?;
    for method in [Protocol::Saml, Protocol::Other("oidc".into())] {
        check(
            Login::new(method).provider.identity("same")? != subject,
            "separate provider namespaces",
        )?;
    }
    check(
        oidc.provider.identity(" ").is_err(),
        "blank subjects rejected",
    )?;
    Ok(())
}

#[tokio::test]
async fn provider_registration_is_checked_before_directory_lookup() -> TestResult {
    struct Unavailable;
    impl ContributorDirectory for Unavailable {
        fn resolve(
            &self,
            _workspace: &WorkspaceId,
            _identity: &ExternalIdentity,
        ) -> Result<ContributorId> {
            Err(Error::Storage)
        }
    }
    let (_directory, mut service) = open_service().await?;
    for field in ["protocol", "issuer", "realm", "audience", "expired"] {
        let mut login = Login::new(Protocol::Oidc);
        match field {
            "protocol" => login.verified.protocol = Protocol::Saml,
            "issuer" => login.verified.issuer.push('/'),
            "realm" => login.verified.realm = "another".into(),
            "audience" => login.verified.audience = "another".into(),
            _ => login.expiry = Timestamp(0),
        }
        let expected = if field == "expired" {
            Error::Expired
        } else {
            Error::Forbidden
        };
        let result = Connection::new(&login, &Unavailable, &login)
            .call(&mut service, select())
            .await;
        equal(&result, &Err(expected), field)?;
    }
    Ok(())
}

#[test]
fn provider_validation_and_private_diagnostics() -> TestResult {
    let mut login = Login::new(Protocol::Oidc);
    let verified = login.verified_subject(&"workspace".into())?;
    let account = login.provider.identity(&verified.subject)?;
    let message = format!("{verified:?} {account:?} {:?}", login.provider);
    for private in [
        &verified.subject,
        &login.provider.issuer,
        &login.provider.realm,
        &login.provider.audience,
    ] {
        check(
            !message.contains(private),
            "private identity omitted from diagnostics",
        )?;
    }
    check(
        login.provider.identity(&"x".repeat(256)).is_err(),
        "OIDC subject length",
    )?;
    check(
        login.provider.identity("café").is_err(),
        "OIDC ASCII subject",
    )?;
    let mut another_client = login.provider.clone();
    another_client.audience = "second-client".into();
    equal(
        &another_client.identity(&login.subject)?,
        &account,
        "audience checks preserve existing directory keys in a shared realm",
    )?;
    for issuer in [
        "http://id.example.org",
        "https://id.example.org?q=test",
        "https://id.example.org/#a",
    ] {
        login.provider.issuer = issuer.into();
        check(
            login.provider.identity("account").is_err(),
            "OIDC issuer format",
        )?;
    }
    let mut saml = Login::new(Protocol::Saml);
    saml.provider.issuer = "urn:example:issuer".into();
    check(
        saml.provider.identity("café").is_ok(),
        "SAML persistent subject",
    )?;
    Ok(())
}

#[tokio::test]
async fn session_expiry_during_resolution_stops_the_write() -> TestResult {
    use std::sync::atomic::{AtomicBool, Ordering};
    struct Rotating<'a> {
        login: &'a Login,
        checked: AtomicBool,
    }
    impl IdentityProvider for Rotating<'_> {
        fn provider(&self) -> &Provider {
            self.login.provider()
        }
        fn verified_subject(&self, workspace: &WorkspaceId) -> Result<VerifiedSubject> {
            let mut verified = self.login.verified_subject(workspace)?;
            if self.checked.swap(true, Ordering::SeqCst) {
                verified.expires_at = Timestamp(0);
            }
            Ok(verified)
        }
    }
    let (_directory, mut service) = open_service().await?;
    let owner = bind(&mut service, "owner").await?;
    let login = Login::new(Protocol::Oidc);
    let binding = enroll(&mut service, &owner, &login).await?;
    let timed = Rotating {
        login: &login,
        checked: AtomicBool::new(false),
    };
    let save = serde_json::from_value(
        json!({"kind":"bound","data":{"binding":binding,"operation":{
            "kind":"preferences","data":{"kind":"save","expected":{"kind":"absent"},"value":{"schema_version":1}}
        }}}),
    )?;
    let pending = Connection::new(&timed, &Directory, &login);
    equal(
        &pending.call(&mut service, save).await,
        &Err(Error::Expired),
        "expired before dispatch",
    )?;
    let current = login.connection().call(&mut service, select()).await?;
    let read = serde_json::from_value(
        json!({"kind":"bound","data":{"binding":current,"operation":{"kind":"preferences","data":{"kind":"read"}}}}),
    )?;
    let result = login.connection().call(&mut service, read).await?;
    check(
        result.get("result").is_some_and(Value::is_null),
        "no write after expiry",
    )?;
    Ok(())
}

#[tokio::test]
async fn returned_mutation_failure_is_audited_as_refused() -> TestResult {
    let (_directory, mut service) = open_service().await?;
    let owner = bind(&mut service, "owner").await?;
    let login = Login::new(Protocol::Oidc);
    let binding = enroll(&mut service, &owner, &login).await?;
    let change = json!({
        "api_version":"1",
        "context":{"workspace_id":"workspace","request_id":"expired-change",
                   "contributor":binding.contributor,"expires_at":"0"},
        "control_fence":null,
        "body":{"kind":"configuration","data":{"document":"Settings","change":{
            "expected":{"kind":"absent"},"value":{"schema_version":1,"json":"{}"}
        }}}
    });
    let command = serde_json::from_value(json!({
        "kind":"bound","data":{"binding":binding,"operation":{"kind":"mutate","data":change}}
    }))?;
    let reply = login.connection().call(&mut service, command).await?;
    equal(
        reply.pointer("/result/result/status"),
        Some(&json!("failure")),
        "domain refusal",
    )?;
    let audit = login.audit.lock().map_err(|_poison| Error::Storage)?;
    equal(
        audit.last(),
        Some(&Outcome::MutationRefused),
        "refusal recorded",
    )?;
    Ok(())
}

#[tokio::test]
async fn changed_directory_link_prevents_binding_after_resolution() -> TestResult {
    use std::sync::atomic::{AtomicBool, Ordering};

    struct ChangedLink(AtomicBool);
    impl ContributorDirectory for ChangedLink {
        fn resolve(
            &self,
            workspace: &WorkspaceId,
            identity: &ExternalIdentity,
        ) -> Result<ContributorId> {
            if self.0.swap(true, Ordering::SeqCst) {
                return Ok("another-member".into());
            }
            Directory.resolve(workspace, identity)
        }
    }

    let (_directory, mut service) = open_service().await?;
    let owner = bind(&mut service, "owner").await?;
    let login = Login::new(Protocol::Saml);
    let binding = enroll(&mut service, &owner, &login).await?;
    let links = ChangedLink(AtomicBool::new(false));
    let changing = Connection::new(&login, &links, &login);
    equal(
        &changing.call(&mut service, select()).await,
        &Err(Error::Forbidden),
        "a new directory assignment invalidates the pending selection",
    )?;
    let original = serde_json::from_value(json!({
        "kind":"bound","data":{"binding":binding,"operation":{"kind":"validate"}}
    }))?;
    equal(
        &login.connection().call(&mut service, original).await,
        &Err(Error::Conflict),
        "an interrupted replacement does not restore the old window",
    )?;
    let _fresh = login.connection().call(&mut service, select()).await?;
    Ok(())
}

#[tokio::test]
async fn entra_login_retires_both_windows_without_changing_the_local_owner() -> TestResult {
    use idle_coordination::service::identity::{AccountDirectory, Journal, MemberSession};
    use idle_protocol::v1::checkout::{BoundRequest, Operation};
    let (root, mut service) = open_service().await?;
    let owner = bind(&mut service, "owner").await?;
    let registration = Provider::entra(
        "bbbbbbbb-1111-4111-8111-111111111111",
        "cccccccc-2222-4222-8222-222222222222",
    )?;
    let mut login = Login::new(Protocol::Oidc);
    login.provider.clone_from(&registration);
    login.verified.clone_from(&registration);
    let workspace = WorkspaceId::from("workspace");
    let accounts = AccountDirectory::open(&root.path().join("directory"))?;
    let journal = Journal::open(&root.path().join("journal"))?;
    let verified = || login.verified_subject(&workspace);
    let mut session = MemberSession::start(&service, registration.clone(), verified()?)?;
    let left = select();
    let right = Command::BindWorkspace(Selection {
        version: 1,
        window: "right".into(),
    });
    let mut wrong_client = verified()?;
    wrong_client.provider.audience = "wrong".into();
    check(
        matches!(
            MemberSession::start(&service, registration.clone(), wrong_client),
            Err(Error::Forbidden)
        ),
        "wrong application",
    )?;
    let _membership = enroll(&mut service, &owner, &login).await?;
    equal(
        &Connection::new(&session, &accounts, &journal)
            .call(&mut service, left.clone())
            .await,
        &Err(Error::Forbidden),
        "no implicit link",
    )?;
    let account = registration.identity(&login.subject)?;
    let member = ContributorId::from("guest");
    accounts.approve(&workspace, &account, &member)?;
    let first = Connection::new(&session, &accounts, &journal);
    let validate = |reply| -> TestResult<Command> {
        Ok(Command::Bound(Box::new(BoundRequest {
            binding: serde_json::from_value(reply)?,
            operation: Operation::Validate,
        })))
    };
    let a = validate(first.call(&mut service, left.clone()).await?)?;
    let b = validate(first.call(&mut service, right).await?)?;
    session.renew(&mut service, verified()?)?;
    let _valid = Connection::new(&session, &accounts, &journal)
        .call(&mut service, a.clone())
        .await?;
    let next = MemberSession::start(&service, registration.clone(), verified()?)?;
    let replacement = Connection::new(&next, &accounts, &journal);
    equal(
        &replacement.call(&mut service, b.clone()).await,
        &Err(Error::Conflict),
        "independent login cannot reuse another window",
    )?;
    session.end(&mut service);
    equal(
        &session.renew(&mut service, verified()?),
        &Err(Error::Expired),
        "logout cannot be renewed",
    )?;
    for old in [a, b] {
        equal(
            &replacement.call(&mut service, old).await,
            &Err(Error::Conflict),
            "both windows retired",
        )?;
    }
    let current = validate(replacement.call(&mut service, left).await?)?;
    accounts.unlink(&workspace, &account, &member)?;
    equal(
        &replacement.call(&mut service, current).await,
        &Err(Error::Forbidden),
        "directory unlink stops work",
    )?;
    let _owner = call(&mut service, &owner, json!({"kind":"validate"})).await?;
    journal.close()?;
    Ok(())
}
