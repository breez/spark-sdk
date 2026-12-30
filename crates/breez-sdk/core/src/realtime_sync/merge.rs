use std::str::FromStr;

use breez_sdk_common::sync::{Record, SchemaVersion};
use serde::Deserialize;
use serde_json::Value;

use super::storage::{DELETED_AT_FIELD, RecordType};
use crate::ConversionStatus;

/// Merges a local record that is not known to be on the server with the server's
/// copy. A result whose data equals the remote data means that copy stands.
/// `None` means this version cannot read one of the two.
pub(super) fn merge_unsynced(local: &Record, remote: &Record) -> Option<Record> {
    readable_type(local)?;
    let mut merged = match readable_type(remote)? {
        RecordType::Contact => take_greater(local, remote, |record| {
            (
                record.data.contains_key(DELETED_AT_FIELD),
                timestamp(record, "updated_at"),
            )
        }),
        RecordType::CrossChainSwap => take_greater(local, remote, |record| {
            let is_terminal = record.data.get("isTerminal").and_then(Value::as_bool);
            (is_terminal.unwrap_or(false), timestamp(record, "updatedAt"))
        }),
        RecordType::PaymentMetadata => merge_payment_metadata(local, remote),
        RecordType::LightningAddress => remote.clone(),
    };

    let version = |v: &SchemaVersion| (v.major, v.minor, v.patch);
    if merged.data != remote.data
        && version(&local.schema_version) > version(&remote.schema_version)
    {
        merged.schema_version = local.schema_version.clone();
    }
    Some(merged)
}

fn readable_type(record: &Record) -> Option<RecordType> {
    let record_type = RecordType::from_str(&record.id.r#type).ok()?;
    record
        .schema_version
        .is_supported_by(&record_type.schema_version())
        .then_some(record_type)
}

/// Lays the local fields over the remote ones when local ranks higher, so that a
/// field only a newer app knows survives.
fn take_greater<K: Ord>(local: &Record, remote: &Record, rank: impl Fn(&Record) -> K) -> Record {
    let mut merged = remote.clone();
    if rank(local) > rank(remote) {
        merged.data.extend(local.data.clone());
    }
    merged
}

fn timestamp(record: &Record, field: &str) -> u64 {
    record.data.get(field).and_then(Value::as_u64).unwrap_or(0)
}

fn merge_payment_metadata(local: &Record, remote: &Record) -> Record {
    let mut merged = remote.clone();
    for (field, value) in local.data.iter().filter(|(_, value)| !value.is_null()) {
        let local_wins = match merged.data.get(field) {
            None | Some(Value::Null) => true,
            Some(server) => status_rank(field, value) > status_rank(field, server),
        };
        if local_wins {
            merged.data.insert(field.clone(), value.clone());
        }
    }
    merged
}

/// Ranks a conversion status. `Completed` is on top: it records that the conversion ran,
/// while a device can also store `Failed` because it stopped waiting.
fn status_rank(field: &str, value: &Value) -> u8 {
    let status = match field {
        "conversion_info" => value.get("status"),
        "conversion_status" => Some(value),
        _ => None,
    };
    match status.map(ConversionStatus::deserialize) {
        Some(Ok(ConversionStatus::Completed)) => 2,
        Some(Ok(ConversionStatus::Failed | ConversionStatus::Refunded)) => 1,
        _ => 0,
    }
}

#[cfg(test)]
mod tests;
