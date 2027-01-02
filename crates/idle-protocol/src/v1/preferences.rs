//! Private member settings in the checkout resolved by the host.
//! Saved definitions are data only. They cannot authorize a resource.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use super::{WriteCondition, identity::Revision};

/// A member's saved criteria. No materialized results or account credentials.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct Preferences {
    /// Supported document version is one.
    pub schema_version: u32,
    /// Saved source, filter and layout definitions keyed by stable ID.
    #[serde(default)]
    pub views: BTreeMap<String, Map<String, Value>>,
    /// Saved work group definitions keyed by stable ID.
    #[serde(default)]
    pub groups: BTreeMap<String, Map<String, Value>>,
    /// Profile selections scoped to this checkout.
    #[serde(default)]
    pub profiles: BTreeMap<String, Map<String, Value>>,
    /// Automation IDs and the revisions reviewed by this member.
    #[serde(default)]
    pub automations: BTreeMap<String, Revision>,
    /// Ordered view IDs, including client built-ins and shared definitions.
    #[serde(default)]
    pub order: Vec<String>,
    /// Hidden IDs, independent of ordering and access.
    #[serde(default)]
    pub hidden: Vec<String>,
    /// Visible view ID to restore when available in this checkout.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub selected_view: Option<String>,
}

/// Conditional replacement of one private document. The host selects the
/// member, workspace and checkout. A missing document reads as JSON null.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum PreferenceCommand {
    /// Read the current private record.
    Read,
    /// Retain an idempotent result for this authenticated member and location.
    SaveReviewed {
        /// Unique mutation key.
        request_id: super::identity::RequestId,
        /// Authority deadline for first receipt.
        expires_at: super::identity::Timestamp,
        /// Required precondition.
        expected: WriteCondition,
        /// Proposed private settings.
        value: Box<Preferences>,
    },
    /// Save only against the latest revision.
    Save {
        /// Absent for creation, current revision for replacement.
        expected: WriteCondition,
        /// Entire replacement document.
        value: Box<Preferences>,
    },
}
