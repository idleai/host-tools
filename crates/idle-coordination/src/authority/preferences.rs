use std::collections::BTreeSet;

use idle_protocol::v1::preferences::{PreferenceCommand, Preferences};
use serde_json::Value;

use super::{Authority, Principal, state::MAX_ENTITIES, validation};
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
        let current = self.state.preferences.get(&key);
        let PreferenceCommand::Save { expected, value } = command else {
            return Ok(serde_json::to_value(current)?);
        };
        if self.state.handoff.is_some() || self.state.runtime_transfer.is_some() {
            return Err(Error::Conflict);
        }
        if current.is_none() && self.state.preferences.len() >= MAX_ENTITIES {
            return Err(Error::Busy);
        }
        validate(&value)?;
        let record =
            validation::record(current, &expected, *value).map_err(|_error| Error::Conflict)?;
        let result = serde_json::to_value(&record)?;
        let mut next = self.state.clone();
        let _previous = next.preferences.insert(key, record);
        self.commit(next)?;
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
    {
        validation::id(id).map_err(|_error| Error::Invalid)?;
    }
    Ok(())
}

pub(super) fn validate_saved(state: &super::state::State) -> Result<()> {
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
