use super::{SyncedDeposit, TxOutput, deposit_unobserved};
use std::collections::{HashMap, HashSet};

fn key(txid: &str) -> TxOutput {
    TxOutput {
        txid: txid.to_string(),
        vout: 0,
    }
}

#[test]
fn absent_from_both_sources_is_unobserved() {
    assert!(deposit_unobserved(
        &key("a"),
        &HashMap::new(),
        &HashSet::new()
    ));
}

#[test]
fn an_outpoint_the_watch_saw_confirmed_counts_as_observed() {
    // The handoff case: the operators read it before the block, the watch
    // read it after. Without this the row is deleted and re-announced.
    let confirmed_onchain: HashSet<TxOutput> = [key("a")].into_iter().collect();
    assert!(!deposit_unobserved(
        &key("a"),
        &HashMap::new(),
        &confirmed_onchain
    ));
}

#[test]
fn the_operator_feed_still_counts_on_its_own() {
    let mut all_utxos: HashMap<TxOutput, SyncedDeposit> = HashMap::new();
    all_utxos.insert(
        key("a"),
        SyncedDeposit {
            txid: "a".to_string(),
            vout: 0,
            amount_sats: 1,
            is_mature: true,
        },
    );
    assert!(!deposit_unobserved(&key("a"), &all_utxos, &HashSet::new()));
}
