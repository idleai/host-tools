//! Workspace invitations never carry peer transport credentials.
use super::{
    Authority, Principal,
    state::{MAX_ENTITIES, State},
    validation,
};
use crate::{Error, Result};
use idle_protocol::v1::{
    Record, WriteCondition,
    checkout::Binding,
    identity::{ContributorId, InvitationId, RequestContext, Revision},
    membership::{
        Invitation, InvitationStatus, Invitee, Membership, MembershipCommand, MembershipStatus,
        Role,
    },
    roster::{RosterChange, RosterCommand},
    standalone::ChangeNotice,
};
use serde_json::{Value, to_value};

impl Authority {
    /// Apply one roster command on the authenticated workspace connection.
    /// A new member can only accept their own reviewed, unexpired invitation.
    ///
    /// # Errors
    /// Rejects stale reviews, duplicate recipients, missing rights and failed durable writes.
    pub fn roster(&mut self, principal: &Principal, command: RosterCommand) -> Result<Value> {
        self.roster_scoped(principal, command, None)
    }

    pub(super) fn roster_scoped(
        &mut self,
        principal: &Principal,
        command: RosterCommand,
        binding: Option<&Binding>,
    ) -> Result<Value> {
        self.healthy()?;
        if self.state.handoff.is_some() || self.state.runtime_transfer.is_some() {
            return Err(Error::Conflict);
        }
        let actor = &principal.contributor.contributor_id;
        let now = self.now()?;
        let (change, context) = match command {
            RosterCommand::Snapshot => {
                self.state
                    .administrator(actor)
                    .map_err(|_error| Error::Forbidden)?;
                self.refresh_invitations(now, binding)?;
                return Ok(serde_json::json!({
                    "memberships":self.state.memberships.values().collect::<Vec<_>>(),
                    "invitations":self.state.invitations.values().collect::<Vec<_>>()
                }));
            }
            RosterCommand::Reviewed {
                request_id,
                expires_at,
                change,
            } => {
                validation::id(&request_id.0).map_err(|_error| Error::Invalid)?;
                let context = RequestContext {
                    workspace_id: self.state.workspace.value.id.clone(),
                    contributor: principal.contributor.clone(),
                    request_id,
                    expires_at,
                };
                (change, Some(context))
            }
            RosterCommand::Manage(change) => (RosterChange::Manage(change), None),
            RosterCommand::Add {
                contributor_id,
                role,
            } => (
                RosterChange::Add {
                    contributor_id,
                    role,
                },
                None,
            ),
            RosterCommand::Resend {
                invitation_id,
                expected_revision,
            } => (
                RosterChange::Resend {
                    invitation_id,
                    expected_revision,
                },
                None,
            ),
        };
        self.state.authorize_roster(principal, &change)?;
        let Some(context) = context else {
            self.refresh_invitations(now, binding)?;
            let mut next = self.state.clone();
            let result = next.apply_roster(actor, change, now)?;
            next.record_change(ChangeNotice::Access)?;
            self.verify_checkout(binding)?;
            self.commit(next)?;
            return Ok(result);
        };
        self.refresh_invitations(now, binding)?;
        self.private_write(
            &context,
            binding,
            ("roster", change),
            |next, (_, change)| {
                let result = next.apply_roster(actor, change, now)?;
                next.record_change(ChangeNotice::Access)?;
                Ok(result)
            },
        )
    }

    fn refresh_invitations(&mut self, now: u64, binding: Option<&Binding>) -> Result<()> {
        let expired = |entry: &Record<Invitation>| {
            entry.value.status == InvitationStatus::Pending && entry.value.expires_at.0 <= now
        };
        if self.state.invitations.values().any(expired) {
            let mut next = self.state.clone();
            for entry in next.invitations.values_mut().filter(|entry| expired(entry)) {
                entry.value.status = InvitationStatus::Expired;
                advance(&mut entry.revision)?;
            }
            next.record_change(ChangeNotice::Access)?;
            self.verify_checkout(binding)?;
            self.commit(next)?;
        }
        Ok(())
    }
}

impl State {
    fn authorize_roster(&self, principal: &Principal, change: &RosterChange) -> Result<()> {
        let actor = &principal.contributor.contributor_id;
        if let RosterChange::Manage(MembershipCommand::AcceptInvitation { invitation_id, .. }) =
            change
        {
            let record = self
                .invitations
                .get(&invitation_id.0)
                .ok_or(Error::Forbidden)?;
            let matches = match &record.value.invitee {
                Invitee::Contributor(id) => id == actor,
                Invitee::External(identity) => identity == &principal.contributor.authenticated_as,
            };
            if !matches
                || self
                    .memberships
                    .get(&actor.0)
                    .is_some_and(|member| member.value.status == MembershipStatus::Revoked)
            {
                return Err(Error::Forbidden);
            }
            return Ok(());
        }
        self.administrator(actor).map_err(|_error| Error::Forbidden)
    }

    fn apply_roster(
        &mut self,
        actor: &ContributorId,
        change: RosterChange,
        now: u64,
    ) -> Result<Value> {
        match change {
            RosterChange::ChangeInvitationRole {
                invitation_id,
                expected_revision,
                role,
            } => {
                if role == Role::Owner {
                    return Err(Error::Forbidden);
                }
                let record = self.advance_pending(&invitation_id, expected_revision)?;
                record.value.role = role;
                Ok(to_value(record)?)
            }
            RosterChange::Manage(MembershipCommand::Invite {
                invitation_id,
                invitee,
                role,
                expires_at,
            }) => {
                if expires_at.0 <= now {
                    return Err(Error::Expired);
                }
                self.invite(Invitation {
                    id: invitation_id,
                    invited_by: actor.clone(),
                    invitee,
                    role,
                    expires_at,
                    status: InvitationStatus::Pending,
                })
            }
            RosterChange::Manage(MembershipCommand::AcceptInvitation {
                invitation_id,
                expected_revision,
            }) => {
                let record = self.advance_pending(&invitation_id, expected_revision)?;
                record.value.status = InvitationStatus::Accepted {
                    contributor_id: actor.clone(),
                };
                let role = record.value.role;
                let accepted = to_value(record)?;
                let _member = self.add_member(actor.clone(), role)?;
                Ok(accepted)
            }
            RosterChange::Resend {
                invitation_id,
                expected_revision,
            } => Ok(to_value(
                self.advance_pending(&invitation_id, expected_revision)?,
            )?),
            RosterChange::Manage(MembershipCommand::RevokeInvitation {
                invitation_id,
                expected_revision,
            }) => {
                let record = self.advance_pending(&invitation_id, expected_revision)?;
                record.value.status = InvitationStatus::Revoked;
                Ok(to_value(record)?)
            }
            RosterChange::Add {
                contributor_id,
                role,
            } => self.add_member(contributor_id, role),
            RosterChange::Manage(MembershipCommand::ChangeRole {
                contributor_id,
                role,
                expected_revision,
            }) => self.edit_member(&contributor_id, expected_revision, Some(role)),
            RosterChange::Manage(MembershipCommand::RevokeMember {
                contributor_id,
                expected_revision,
            }) => self.edit_member(&contributor_id, expected_revision, None),
        }
    }
}

fn advance(revision: &mut Revision) -> Result<()> {
    revision.0 = revision.0.checked_add(1).ok_or(Error::Conflict)?;
    Ok(())
}

impl State {
    fn invite(&mut self, invitation: Invitation) -> Result<Value> {
        if invitation.role == Role::Owner {
            return Err(Error::Forbidden);
        }
        let key = invitation.id.0.clone();
        validation::id(&key).map_err(|_error| Error::Invalid)?;
        match &invitation.invitee {
            Invitee::Contributor(id) => {
                validation::id(&id.0).map_err(|_error| Error::Invalid)?;
                if self.memberships.contains_key(&id.0) {
                    return Err(Error::Conflict);
                }
            }
            Invitee::External(id) => {
                validation::id(&id.issuer).map_err(|_error| Error::Invalid)?;
                validation::id(&id.subject).map_err(|_error| Error::Invalid)?;
            }
        }
        if self.invitations.contains_key(&key)
            || self.invitations.values().any(|entry| {
                entry.value.invitee == invitation.invitee
                    && matches!(
                        entry.value.status,
                        InvitationStatus::Pending | InvitationStatus::Accepted { .. }
                    )
            })
        {
            return Err(Error::Conflict);
        }
        if self.invitations.len() >= MAX_ENTITIES {
            return Err(Error::Busy);
        }
        let record = Record {
            revision: Revision(1),
            value: invitation,
        };
        let result = to_value(&record)?;
        let _previous = self.invitations.insert(key, record);
        Ok(result)
    }

    fn advance_pending(
        &mut self,
        id: &InvitationId,
        expected: Revision,
    ) -> Result<&mut Record<Invitation>> {
        let entry = self.invitations.get_mut(&id.0).ok_or(Error::Conflict)?;
        if entry.value.status == InvitationStatus::Expired {
            return Err(Error::Expired);
        }
        if entry.value.status != InvitationStatus::Pending || entry.revision != expected {
            return Err(Error::Conflict);
        }
        advance(&mut entry.revision)?;
        Ok(entry)
    }

    fn add_member(&mut self, id: ContributorId, role: Role) -> Result<Value> {
        if self.invitations.values().any(|entry| {
            entry.value.status == InvitationStatus::Pending
                && matches!(&entry.value.invitee,Invitee::Contributor(other) if other==&id)
        }) {
            return Err(Error::Conflict);
        }
        self.save_member(
            Membership {
                contributor_id: id,
                role,
                status: MembershipStatus::Active,
            },
            &WriteCondition::Absent,
        )
    }

    fn edit_member(
        &mut self,
        id: &ContributorId,
        expected: Revision,
        role: Option<Role>,
    ) -> Result<Value> {
        let mut member = self
            .memberships
            .get(&id.0)
            .ok_or(Error::Conflict)?
            .value
            .clone();
        if member.status != MembershipStatus::Active {
            return Err(Error::Conflict);
        }
        if let Some(value) = role {
            member.role = value;
        } else {
            member.status = MembershipStatus::Revoked;
        }
        self.save_member(member, &WriteCondition::Revision(expected))
    }

    fn save_member(&mut self, member: Membership, expected: &WriteCondition) -> Result<Value> {
        let key = member.contributor_id.0.clone();
        validation::id(&key).map_err(|_error| Error::Invalid)?;
        if member.role == Role::Owner || member.contributor_id == self.owner {
            return Err(Error::Forbidden);
        }
        if !self.memberships.contains_key(&key) && self.memberships.len() >= MAX_ENTITIES {
            return Err(Error::Busy);
        }
        let record = validation::record(self.memberships.get(&key), expected, member)
            .map_err(|_error| Error::Conflict)?;
        let result = to_value(&record)?;
        let _previous = self.memberships.insert(key, record);
        self.advance_resource_access()?;
        Ok(result)
    }
}
