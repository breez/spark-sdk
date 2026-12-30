use std::collections::HashMap;

use bitcoin::hashes::{Hash, sha256};
use serde::{Deserialize, Serialize};

/// Parameters for acquiring or releasing a distributed lock.
pub struct SetLockParams {
    pub lock_name: String,
    pub acquire: bool,
    pub exclusive: bool,
}
use serde_json::Value;

/// Simple semantic version for schema versioning
/// Supports only major.minor.patch format without pre-release or build metadata
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct SchemaVersion {
    pub major: u64,
    pub minor: u64,
    pub patch: u64,
}

impl SchemaVersion {
    /// Create a new schema version
    pub const fn new(major: u64, minor: u64, patch: u64) -> Self {
        SchemaVersion {
            major,
            minor,
            patch,
        }
    }

    /// Returns true when this schema version can be handled by a client that supports up to
    /// `supported_max`. Compatibility is gated by major version only.
    #[must_use]
    pub const fn is_supported_by(&self, supported_max: &SchemaVersion) -> bool {
        self.major <= supported_max.major
    }
}

impl std::fmt::Display for SchemaVersion {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}.{}.{}", self.major, self.minor, self.patch)
    }
}

impl std::str::FromStr for SchemaVersion {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let parts: Vec<&str> = s.split('.').collect();
        let [major, minor, patch] = parts.as_slice() else {
            return Err(format!(
                "Invalid version format '{s}': expected major.minor.patch"
            ));
        };

        let major = major
            .parse()
            .map_err(|_| format!("Invalid major version: {major}"))?;
        let minor = minor
            .parse()
            .map_err(|_| format!("Invalid minor version: {minor}"))?;
        let patch = patch
            .parse()
            .map_err(|_| format!("Invalid patch version: {patch}"))?;

        Ok(SchemaVersion {
            major,
            minor,
            patch,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Deserialize, Serialize)]
pub struct RecordId {
    pub r#type: String,
    pub data_id: String,
}

impl RecordId {
    pub fn new(r#type: impl Into<String>, data_id: impl Into<String>) -> Self {
        RecordId {
            r#type: r#type.into(),
            data_id: data_id.into(),
        }
    }

    pub fn to_id_string(&self) -> String {
        let combined = format!("{}:{}", self.r#type, self.data_id);
        let hash = sha256::Hash::hash(combined.as_bytes());
        format!("{hash:x}")
    }
}

#[derive(Debug)]
pub struct RecordChangeRequest {
    pub id: RecordId,
    pub schema_version: SchemaVersion,
    pub updated_fields: HashMap<String, Value>,
}

impl From<&RecordChangeRequest> for UnversionedRecordChange {
    fn from(value: &RecordChangeRequest) -> Self {
        UnversionedRecordChange {
            id: value.id.clone(),
            schema_version: value.schema_version.clone(),
            updated_fields: value.updated_fields.clone(),
        }
    }
}

pub struct UnversionedRecordChange {
    pub id: RecordId,
    pub schema_version: SchemaVersion,
    pub updated_fields: HashMap<String, Value>,
}

pub struct OutgoingChange {
    pub change: RecordChange,
    pub parent: Option<Record>,
}

impl OutgoingChange {
    pub fn merge(self) -> Record {
        let parent_revision = self.parent.as_ref().map_or(0, |p| p.revision);
        let mut record = Record {
            id: self.change.id.clone(),
            revision: parent_revision,
            schema_version: self.change.schema_version.clone(),
            data: HashMap::new(),
        };

        if let Some(parent) = self.parent {
            for (k, v) in parent.data {
                record.data.insert(k, v);
            }
        }

        for (k, v) in &self.change.updated_fields {
            record.data.insert(k.clone(), v.clone());
        }

        record
    }
}

#[derive(Clone)]
pub struct IncomingChange {
    /// The incoming record from remote.
    pub new_state: Record,

    /// The current already existing sync state for this record.
    pub old_state: Option<Record>,
    // Pending outgoing changes are changes that have been applied to the relational data store already, but not to the parent.
    // The incoming change will come _before_ these outgoing changes, so to do things perfectly these changes have to be rolled back
    // in reverse order, then the incoming change applied, then the outgoing changes reapplied in forward order.
    // commented out because unneeded at the moment.
    // pub pending_outgoing_changes: Vec<RecordChange>,
}

pub struct RecordChange {
    pub id: RecordId,
    pub schema_version: SchemaVersion,
    pub updated_fields: HashMap<String, Value>,
    /// Local queue id from pending outgoing storage.
    pub local_revision: u64,
}

#[derive(Clone, Debug)]
pub struct Record {
    pub id: RecordId,
    pub revision: u64,
    pub schema_version: SchemaVersion,
    pub data: HashMap<String, Value>,
}

impl Record {
    #[must_use]
    pub fn with_parent(&self, parent: Option<Record>) -> Record {
        let mut record = Record {
            id: self.id.clone(),
            revision: self.revision,
            schema_version: self.schema_version.clone(),
            data: HashMap::new(),
        };

        if let Some(parent) = parent {
            for (k, v) in parent.data {
                record.data.insert(k, v);
            }
        }

        for (k, v) in &self.data {
            record.data.insert(k.clone(), v.clone());
        }

        record
    }

    pub fn change_set(&self, parent: Option<Record>) -> OutgoingChange {
        let mut updated_fields = HashMap::new();

        if let Some(parent) = &parent {
            for (k, v) in &self.data {
                if let Some(parent_value) = parent.data.get(k) {
                    if parent_value != v {
                        updated_fields.insert(k.clone(), v.clone());
                    }
                } else {
                    updated_fields.insert(k.clone(), v.clone());
                }
            }
        } else {
            updated_fields.clone_from(&self.data);
        }

        OutgoingChange {
            change: RecordChange {
                id: self.id.clone(),
                schema_version: self.schema_version.clone(),
                updated_fields,
                local_revision: self.revision,
            },
            parent,
        }
    }
}

#[cfg(test)]
mod test;

#[cfg(test)]
#[cfg(not(all(target_family = "wasm", target_os = "unknown")))]
mod property_tests;
