use std::collections::HashMap;

use proptest::prelude::*;
use serde_json::Value;

use super::{OutgoingChange, Record, RecordChange, RecordId, SchemaVersion};

fn value() -> impl Strategy<Value = Value> {
    prop_oneof![
        Just(Value::Null),
        any::<bool>().prop_map(Value::from),
        (0i64..3).prop_map(Value::from),
        "[ab]{0,2}".prop_map(Value::from),
    ]
}

/// Few keys and values, so a record and its parent often share fields.
fn record() -> impl Strategy<Value = Record> {
    (
        prop::collection::hash_map("[a-e]", value(), 0..=5),
        0u64..10,
        0u64..3,
    )
        .prop_map(|(data, revision, minor)| Record {
            id: RecordId::new("payment", "1"),
            revision,
            schema_version: SchemaVersion::new(1, minor, 0),
            data,
        })
}

proptest! {
    #[test]
    fn merging_a_change_set_puts_the_record_over_its_parent(
        record in record(),
        parent in prop::option::of(record()),
    ) {
        let merged = record.change_set(parent.clone()).merge();
        prop_assert_eq!(merged.revision, parent.as_ref().map_or(0, |p| p.revision));
        prop_assert_eq!(merged.data, record.with_parent(parent).data);
        prop_assert_eq!(merged.id, record.id);
        prop_assert_eq!(merged.schema_version, record.schema_version);
    }

    #[test]
    fn a_change_set_holds_the_fields_that_differ_from_the_parent(
        record in record(),
        parent in prop::option::of(record()),
    ) {
        let updated = record.change_set(parent.clone()).change.updated_fields;
        for (key, value) in &record.data {
            let unchanged = parent.as_ref().and_then(|p| p.data.get(key)) == Some(value);
            prop_assert_eq!(updated.get(key), (!unchanged).then_some(value), "{}", key);
        }
        prop_assert!(updated.keys().all(|key| record.data.contains_key(key)));
    }

    #[test]
    fn an_empty_change_set_changes_nothing(parent in record()) {
        prop_assert!(parent.change_set(Some(parent.clone())).change.updated_fields.is_empty());
        let merged = OutgoingChange {
            change: RecordChange {
                id: parent.id.clone(),
                schema_version: parent.schema_version.clone(),
                updated_fields: HashMap::new(),
                local_revision: 0,
            },
            parent: Some(parent.clone()),
        }
        .merge();
        prop_assert_eq!(merged.data, parent.data);
    }

    #[test]
    fn a_schema_version_reads_back_from_its_string(major: u64, minor: u64, patch: u64) {
        let version = SchemaVersion::new(major, minor, patch);
        prop_assert_eq!(version.to_string().parse::<SchemaVersion>(), Ok(version));
    }
}
