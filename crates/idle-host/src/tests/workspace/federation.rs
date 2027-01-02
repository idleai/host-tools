use super::super::{check, equal};
use super::{TestResult, bind, call, configuration, git};
use idle_coordination::{
    Error, Result,
    service::{
        Command, Service,
        identity::{
            Connection, ContributorDirectory, IdentityProvider, Protocol, Provider, VerifiedSubject,
        },
    },
};
use idle_protocol::v1::{
    checkout::{Acceptance, Binding, Selection},
    identity::{ContributorId, ExternalIdentity, Revision, Timestamp, WorkspaceId},
};
use serde_json::{Value, json};
use std::time::{SystemTime, UNIX_EPOCH};

pub(super) struct Login {
    provider: Provider,
    actual_issuer: String,
    subject: String,
    expiry: Timestamp,
}

impl Login {
    pub(super) fn new(protocol: Protocol) -> Self {
        let issuer = "https://id.example.org".to_owned();
        Self {
            provider: Provider {
                protocol,
                issuer: issuer.clone(),
                realm: "product".into(),
            },
            actual_issuer: issuer,
            subject: "immutable-42".into(),
            expiry: Timestamp(u64::MAX),
        }
    }
    pub(super) fn connection(&self) -> Connection<'_> {
        Connection {
            provider: self,
            directory: &Directory,
        }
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
            issuer: self.actual_issuer.clone(),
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
        let directory = tempfile::tempdir()?;
        let root = directory.path().join("checkout");
        std::fs::create_dir(&root)?;
        git(&root, &["init", "-b", "main"])?;
        let mut service = configuration(directory.path())?.open().await?;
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
        login.actual_issuer.push('/');
        equal(
            &login.connection().call(&mut service, select()).await,
            &Err(Error::Forbidden),
            "exact issuer",
        )?;
        login.actual_issuer.clone_from(&login.provider.issuer);
        login.subject = "unlinked".into();
        equal(
            &login.connection().call(&mut service, select()).await,
            &Err(Error::Forbidden),
            "unlinked subject",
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
