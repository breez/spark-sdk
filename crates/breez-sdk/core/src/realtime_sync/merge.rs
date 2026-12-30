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
mod tests {
    use breez_sdk_common::sync::{Record, RecordId, SchemaVersion};
    use macros::test_all;
    use serde_json::{Value, json};

    use super::merge_unsynced;

    #[cfg(feature = "browser-tests")]
    wasm_bindgen_test::wasm_bindgen_test_configure!(run_in_browser);

    fn record(record_type: &str, data: Value) -> Record {
        Record {
            id: RecordId::new(record_type.to_string(), "id"),
            revision: 0,
            schema_version: SchemaVersion::new(1, 0, 0),
            data: serde_json::from_value(data).unwrap(),
        }
    }

    fn merged(record_type: &str, local: Value, remote: Value) -> Value {
        let merged = merge_unsynced(&record(record_type, local), &record(record_type, remote))
            .expect("records are readable");
        json!(merged.data)
    }

    fn contact(name: &str, updated_at: u64) -> Value {
        json!({
            "name": name,
            "payment_identifier": format!("{name}@example.com"),
            "created_at": 1,
            "updated_at": updated_at,
        })
    }

    fn deleted(mut contact: Value, deleted_at: u64) -> Value {
        contact["deleted_at"] = json!(deleted_at);
        contact
    }

    fn swap(data: &str, is_terminal: bool, updated_at: u64) -> Value {
        json!({
            "provider": "boltz",
            "id": "swap",
            "isTerminal": is_terminal,
            "updatedAt": updated_at,
            "data": data,
            "secrets": "",
        })
    }

    fn conversion(status: &str) -> Value {
        json!({
            "conversion_info": {"type": "amm", "conversion_id": status, "status": status},
            "conversion_status": status,
        })
    }

    #[test_all]
    fn newer_contact_wins() {
        let local = contact("local", 20);
        let data = merged("Contact", local.clone(), contact("remote", 10));
        assert_eq!(data, local);
    }

    #[test_all]
    fn older_contact_loses() {
        let remote = contact("remote", 20);
        let data = merged("Contact", contact("local", 10), remote.clone());
        assert_eq!(data, remote);
    }

    #[test_all]
    fn tied_contact_goes_to_the_server() {
        let remote = contact("remote", 10);
        let data = merged("Contact", contact("local", 10), remote.clone());
        assert_eq!(data, remote);
    }

    #[test_all]
    fn locally_deleted_contact_stays_deleted() {
        let data = merged(
            "Contact",
            deleted(contact("local", 10), 15),
            contact("remote", 20),
        );
        assert_eq!(data["deleted_at"], json!(15));
    }

    #[test_all]
    fn remotely_deleted_contact_stays_deleted() {
        let remote = deleted(contact("remote", 10), 15);
        let data = merged("Contact", contact("local", 20), remote.clone());
        assert_eq!(data, remote);
    }

    #[test_all]
    fn emptied_local_contact_loses() {
        let remote = contact("remote", 10);
        let data = merged("Contact", json!({}), remote.clone());
        assert_eq!(data, remote);
    }

    #[test_all]
    fn emptied_remote_contact_is_restored() {
        let local = contact("local", 10);
        let data = merged("Contact", local.clone(), json!({}));
        assert_eq!(data, local);
    }

    #[test_all]
    fn higher_schema_version_is_kept_only_when_local_changes_the_data() {
        let merged_version = |local_minor, local_at, remote_minor, remote_at| {
            let mut local = record("Contact", contact("local", local_at));
            local.schema_version = SchemaVersion::new(1, local_minor, 0);
            let mut remote = record("Contact", contact("remote", remote_at));
            remote.schema_version = SchemaVersion::new(1, remote_minor, 0);
            merge_unsynced(&local, &remote)
                .expect("records are readable")
                .schema_version
        };
        assert_eq!(merged_version(1, 20, 0, 10), SchemaVersion::new(1, 1, 0));
        assert_eq!(merged_version(1, 10, 0, 20), SchemaVersion::new(1, 0, 0));
        assert_eq!(merged_version(0, 20, 1, 10), SchemaVersion::new(1, 1, 0));
    }

    #[test_all]
    fn remote_only_field_survives_a_local_win() {
        let mut remote = contact("remote", 10);
        remote["added_later"] = json!("kept");
        let data = merged("Contact", contact("local", 20), remote);
        assert_eq!(data["name"], json!("local"));
        assert_eq!(data["added_later"], json!("kept"));
    }

    #[test_all]
    fn finished_swap_beats_newer_unfinished_one() {
        let local = swap("local", true, 10);
        let data = merged("CrossChainSwap", local.clone(), swap("remote", false, 20));
        assert_eq!(data, local);
    }

    #[test_all]
    fn unfinished_swap_loses_to_older_finished_one() {
        let remote = swap("remote", true, 10);
        let data = merged("CrossChainSwap", swap("local", false, 20), remote.clone());
        assert_eq!(data, remote);
    }

    #[test_all]
    fn newer_swap_wins_when_both_are_finished() {
        let local = swap("local", true, 20);
        let data = merged("CrossChainSwap", local.clone(), swap("remote", true, 10));
        assert_eq!(data, local);
    }

    #[test_all]
    fn metadata_fields_are_combined() {
        let data = merged(
            "PaymentMetadata",
            json!({"lnurl_description": "a"}),
            json!({"parent_payment_id": "p"}),
        );
        assert_eq!(
            data,
            json!({"lnurl_description": "a", "parent_payment_id": "p"})
        );
    }

    #[test_all]
    fn null_metadata_field_counts_as_absent() {
        let data = merged(
            "PaymentMetadata",
            json!({"lnurl_description": null, "parent_payment_id": "p"}),
            json!({"lnurl_description": "b", "parent_payment_id": null}),
        );
        assert_eq!(
            data,
            json!({"lnurl_description": "b", "parent_payment_id": "p"})
        );
    }

    #[test_all]
    fn null_local_metadata_field_is_not_added() {
        let data = merged(
            "PaymentMetadata",
            json!({"lnurl_description": null}),
            json!({}),
        );
        assert_eq!(data, json!({}));
    }

    #[test_all]
    fn metadata_conflict_goes_to_the_server() {
        let data = merged(
            "PaymentMetadata",
            json!({"lnurl_description": "a"}),
            json!({"lnurl_description": "b"}),
        );
        assert_eq!(data, json!({"lnurl_description": "b"}));
    }

    #[test_all]
    fn finished_conversion_beats_pending() {
        let local = conversion("Completed");
        let data = merged("PaymentMetadata", local.clone(), conversion("Pending"));
        assert_eq!(data, local);
    }

    #[test_all]
    fn completed_conversion_beats_failed_and_refunded() {
        let completed = conversion("Completed");
        for other in ["Failed", "Refunded"] {
            for (local, remote) in [("Completed", other), (other, "Completed")] {
                let data = merged("PaymentMetadata", conversion(local), conversion(remote));
                assert_eq!(data, completed, "local {local}, remote {remote}");
            }
        }
    }

    #[test_all]
    fn refund_needed_is_not_finished() {
        let remote = conversion("Pending");
        let data = merged(
            "PaymentMetadata",
            conversion("RefundNeeded"),
            remote.clone(),
        );
        assert_eq!(data, remote);
    }

    #[test_all]
    fn pending_conversion_loses_to_finished() {
        let remote = conversion("Refunded");
        let data = merged("PaymentMetadata", conversion("Pending"), remote.clone());
        assert_eq!(data, remote);
    }

    #[test_all]
    fn lightning_address_goes_to_the_server() {
        let remote = json!({"address": "remote"});
        let data = merged(
            "LightningAddress",
            json!({"address": "local"}),
            remote.clone(),
        );
        assert_eq!(data, remote);
    }

    #[test_all]
    fn unknown_type_is_not_merged() {
        let unknown = record("FutureType", json!({}));
        assert!(merge_unsynced(&unknown, &unknown).is_none());
    }

    #[test_all]
    fn newer_major_schema_is_not_merged() {
        let current = record("Contact", contact("current", 10));
        let mut newer = record("Contact", contact("newer", 20));
        newer.schema_version = SchemaVersion::new(2, 0, 0);
        assert!(merge_unsynced(&current, &newer).is_none());
        assert!(merge_unsynced(&newer, &current).is_none());
    }
}
