use std::collections::BTreeSet;

use idle_protocol::v1::{
    WriteCondition,
    identity::RequestContext,
    preferences::{PreferenceCommand, Preferences},
};
use serde_json::Value;

use super::{
    Authority, Principal,
    state::{MAX_ENTITIES, State},
    validation,
};
use crate::{Error, Result};

impl Authority {
    /// Read or replace one authenticated member's private settings. The host
    /// supplies the canonical checkout and branch or detached commit as scope.
    /// Only the private store changes. Shared views and grants are independent.
    ///
    /// # Errors
    /// Refuses inactive members, unsupported documents, invalid IDs, stale
    /// revisions, frozen authorities and unconfirmed persistence.
    pub fn preferences(
        &mut self,
        principal: &Principal,
        scope: &str,
        command: PreferenceCommand,
    ) -> Result<Value> {
        self.preferences_scoped(principal, scope, command, None)
    }

    pub(super) fn preferences_scoped(
        &mut self,
        principal: &Principal,
        scope: &str,
        command: PreferenceCommand,
        binding: Option<&idle_protocol::v1::checkout::Binding>,
    ) -> Result<Value> {
        self.healthy()?;
        let member = &principal.contributor.contributor_id;
        let _role = self
            .state
            .member(member)
            .map_err(|_error| Error::Forbidden)?;
        if scope.is_empty() || scope.len() > 16 * 1024 {
            return Err(Error::Invalid);
        }
        // JSON tuples distinguish separators and authenticated account changes.
        let key = serde_json::to_string(&(&principal.contributor, scope))?;

        match command {
            PreferenceCommand::Read => Ok(serde_json::to_value(self.state.preferences.get(&key))?),
            _ if self.state.handoff.is_some() || self.state.runtime_transfer.is_some() => {
                Err(Error::Conflict)
            }
            PreferenceCommand::Save { expected, value } => {
                let mut next = self.state.clone();
                let result = next.save_preferences(key, &expected, *value)?;
                self.verify_checkout(binding)?;
                self.commit(next)?;
                Ok(result)
            }
            PreferenceCommand::SaveReviewed {
                request_id,
                expires_at,
                expected,
                value,
            } => {
                let context = RequestContext {
                    workspace_id: self.workspace_id().clone(),
                    contributor: principal.contributor.clone(),
                    request_id,
                    expires_at,
                };
                self.private_write(
                    &context,
                    binding,
                    ("preferences", key, expected, value),
                    |state, (_, id, expected, value)| state.save_preferences(id, &expected, *value),
                )
            }
        }
    }
}

impl State {
    fn save_preferences(
        &mut self,
        key: String,
        expected: &WriteCondition,
        value: Preferences,
    ) -> Result<Value> {
        let current = self.preferences.get(&key);
        if current.is_none() && self.preferences.len() >= MAX_ENTITIES {
            return Err(Error::Busy);
        }
        validate(&value)?;
        let record =
            validation::record(current, expected, value).map_err(|_error| Error::Conflict)?;
        validate_visibility(&record.value, self)?;
        let result = serde_json::to_value(&record)?;
        let _previous = self.preferences.insert(key, record);
        Ok(result)
    }
}

fn validate(value: &Preferences) -> Result<()> {
    if value.schema_version != 1 {
        return Err(Error::Version);
    }
    if serde_json::to_vec(value)?.len() > 256 * 1024 {
        return Err(Error::Invalid);
    }
    for ids in [&value.order, &value.hidden] {
        let unique: BTreeSet<_> = ids.iter().collect();
        if unique.len() != ids.len() {
            return Err(Error::Invalid);
        }
    }
    for id in value
        .views
        .keys()
        .chain(value.groups.keys())
        .chain(value.profiles.keys())
        .chain(value.automations.keys())
        .chain(&value.order)
        .chain(&value.hidden)
        .chain(&value.selected_view)
    {
        validation::id(id).map_err(|_error| Error::Invalid)?;
    }
    Ok(())
}

// Check reachability only on save. Older documents can hide every view,
// and shared definitions can change without a private edit.
fn validate_visibility(value: &Preferences, state: &State) -> Result<()> {
    // Clients include built-ins in order. An incomplete order must not
    // exclude shared or private definitions from the available choices.
    let mut visible: BTreeSet<_> = value
        .order
        .iter()
        .chain(value.views.keys())
        .chain(state.views.keys())
        .collect();
    let populated = !visible.is_empty();
    for id in &value.hidden {
        let _removed = visible.remove(id);
    }
    if (populated && visible.is_empty())
        || value
            .selected_view
            .as_ref()
            .is_some_and(|id| !visible.contains(id))
    {
        return Err(Error::Invalid);
    }
    Ok(())
}

pub(super) fn validate_saved(state: &State) -> Result<()> {
    if state.preferences.len() > MAX_ENTITIES {
        return Err(Error::Invalid);
    }
    for (key, record) in &state.preferences {
        let (identity, scope): (idle_protocol::v1::identity::ContributorIdentity, String) =
            serde_json::from_str(key)?;
        if record.revision.0 == 0
            || scope.is_empty()
            || scope.len() > 16 * 1024
            || serde_json::to_string(&(identity, scope))? != *key
        {
            return Err(Error::Invalid);
        }
        validate(&record.value)?;
    }
    Ok(())
}
