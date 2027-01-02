//! Durable retry results for private documents and reviewed roster operations.
use super::{
    Authority, checkout,
    state::{MAX_DEADLINE_MS, MAX_RECEIPTS, State},
    validation,
};
use crate::{Error, Result};
use idle_protocol::v1::{
    checkout::Binding,
    identity::{RequestContext, RequestKey, Timestamp},
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
#[derive(Clone, Debug, Deserialize, Serialize)]
pub(super) struct PrivateReceipt {
    key: RequestKey,
    expires_at: Timestamp,
    // Bind the exact subject and checkout without storing rejected payloads.
    request_digest: String,
    result: Result<Value>,
}

impl State {
    pub(super) fn has_private_request(&self, key: &RequestKey) -> bool {
        self.private_receipts
            .iter()
            .any(|record| record.key == *key)
    }

    pub(super) fn reserve_receipt(&mut self, now: u64) -> Result<()> {
        self.private_receipts
            .retain(|stored| stored.expires_at.0 > now);
        self.receipts.retain(|stored| {
            stored.request.context.expires_at.0 > now
                || self.session_journal.retains(&stored.request.context.key())
        });
        if self
            .receipts
            .len()
            .saturating_add(self.private_receipts.len())
            >= MAX_RECEIPTS
        {
            return Err(Error::Busy);
        }
        Ok(())
    }
}

impl Authority {
    // Callers must check current rights before consulting an earlier result.
    pub(super) fn private_write<T: Serialize>(
        &mut self,
        context: &RequestContext,
        binding: Option<&Binding>,
        change: T,
        apply: impl FnOnce(&mut State, T) -> Result<Value>,
    ) -> Result<Value> {
        let now = self.now()?;
        validation::id(&context.request_id.0).map_err(|_error| Error::Invalid)?;
        let key = context.key();
        let checkout_scope = binding.map(checkout::scope_digest).transpose()?;
        let request = serde_json::to_vec(&(
            &context.contributor.authenticated_as,
            checkout_scope,
            &change,
        ))?;
        let request_digest = blake3::hash(&request).to_hex().to_string();
        if let Some(previous) = self
            .state
            .private_receipts
            .iter()
            .find(|stored| stored.key == key)
        {
            if previous.expires_at != context.expires_at
                || previous.request_digest != request_digest
            {
                return Err(Error::Conflict);
            }
            return previous.result.clone();
        }
        if self
            .state
            .receipts
            .iter()
            .any(|stored| stored.request.context.key() == key)
        {
            return Err(Error::Conflict);
        }
        if context.expires_at.0 <= now || context.expires_at.0 > now.saturating_add(MAX_DEADLINE_MS)
        {
            return Err(Error::Expired);
        }
        let mut next = self.state.clone();
        let result = apply(&mut next, change);
        match &result {
            Ok(_) => {}
            // Discard any partial work, including an acceptance whose member insert failed.
            Err(Error::Conflict | Error::Expired | Error::Forbidden | Error::Invalid) => {
                next.clone_from(&self.state);
            }
            Err(error) => return Err(*error),
        }
        next.reserve_receipt(now)?;
        next.private_receipts.push(PrivateReceipt {
            key,
            expires_at: context.expires_at,
            request_digest,
            result: result.clone(),
        });
        self.verify_checkout(binding)?;
        self.commit(next)?;
        result
    }
}
