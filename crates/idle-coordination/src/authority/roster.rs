//! Workspace invitations never carry peer transport credentials.
use super::{
    Authority, Principal,
    state::{MAX_ENTITIES, State},
    validation,
};
use crate::{Error, Result};
use idle_protocol::v1::{
    Record, WriteCondition,
    identity::{ContributorId, InvitationId, Revision},
    membership::{
        Invitation, InvitationStatus, Invitee, Membership, MembershipCommand, MembershipStatus,
        Role,
    },
    roster::RosterCommand,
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
        self.healthy()?;
        if self.state.handoff.is_some() || self.state.runtime_transfer.is_some() {
            return Err(Error::Conflict);
        }
        let actor = &principal.contributor.contributor_id;
        if !matches!(
            command,
            RosterCommand::Manage(MembershipCommand::AcceptInvitation { .. })
        ) {
            self.state
                .administrator(actor)
                .map_err(|_error| Error::Forbidden)?;
        }
        let now = self.now()?;
        let mut next = self.state.clone();
        // Commit expired states even if this request will subsequently fail.
        if next.expire_invitations(now)? {
            next.record_change(ChangeNotice::Access)?;
            self.commit(next.clone())?;
        }
        let result = match command {
            RosterCommand::Snapshot => {
                return Ok(serde_json::json!({
                    "memberships":next.memberships.values().collect::<Vec<_>>(),
                    "invitations":next.invitations.values().collect::<Vec<_>>()
                }));
            }
            RosterCommand::Manage(MembershipCommand::Invite {
                invitation_id,
                invitee,
                role,
                expires_at,
            }) => {
                if expires_at.0 <= now {
                    return Err(Error::Expired);
                }
                next.invite(Invitation {
                    id: invitation_id,
                    invited_by: actor.clone(),
                    invitee,
                    role,
                    expires_at,
                    status: InvitationStatus::Pending,
                })?
            }
            RosterCommand::Manage(MembershipCommand::AcceptInvitation {
                invitation_id,
                expected_revision,
            }) => {
                let record = next
                    .invitations
                    .get(&invitation_id.0)
                    .ok_or(Error::Forbidden)?;
                let matches = match &record.value.invitee {
                    Invitee::Contributor(id) => id == actor,
                    Invitee::External(identity) => {
                        identity == &principal.contributor.authenticated_as
                    }
                };
                if !matches {
                    return Err(Error::Forbidden);
                }
                let role = record.value.role;
                let accepted = next.review(
                    &invitation_id,
                    expected_revision,
                    InvitationStatus::Accepted {
                        contributor_id: actor.clone(),
                    },
                )?;
                let _member = next.add_member(actor.clone(), role)?;
                accepted
            }
            RosterCommand::Resend {
                invitation_id,
                expected_revision,
            } => next.review(&invitation_id, expected_revision, InvitationStatus::Pending)?,
            RosterCommand::Manage(MembershipCommand::RevokeInvitation {
                invitation_id,
                expected_revision,
            }) => next.review(&invitation_id, expected_revision, InvitationStatus::Revoked)?,
            RosterCommand::Add {
                contributor_id,
                role,
            } => next.add_member(contributor_id, role)?,
            RosterCommand::Manage(MembershipCommand::ChangeRole {
                contributor_id,
                role,
                expected_revision,
            }) => next.edit_member(&contributor_id, expected_revision, Some(role))?,
            RosterCommand::Manage(MembershipCommand::RevokeMember {
                contributor_id,
                expected_revision,
            }) => next.edit_member(&contributor_id, expected_revision, None)?,
        };
        next.record_change(ChangeNotice::Access)?;
        self.commit(next)?;
        Ok(result)
    }
}

fn advance(revision: &mut Revision) -> Result<()> {
    revision.0 = revision.0.checked_add(1).ok_or(Error::Conflict)?;
    Ok(())
}

impl State {
    fn expire_invitations(&mut self, now: u64) -> Result<bool> {
        let mut changed = false;
        for record in self.invitations.values_mut() {
            if record.value.status == InvitationStatus::Pending && record.value.expires_at.0 <= now
            {
                record.value.status = InvitationStatus::Expired;
                advance(&mut record.revision)?;
                changed = true;
            }
        }
        Ok(changed)
    }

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

    fn review(
        &mut self,
        id: &InvitationId,
        expected: Revision,
        status: InvitationStatus,
    ) -> Result<Value> {
        let entry = self.invitations.get_mut(&id.0).ok_or(Error::Conflict)?;
        if entry.value.status == InvitationStatus::Expired {
            return Err(Error::Expired);
        }
        if entry.value.status != InvitationStatus::Pending || entry.revision != expected {
            return Err(Error::Conflict);
        }
        advance(&mut entry.revision)?;
        entry.value.status = status;
        Ok(to_value(entry)?)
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
