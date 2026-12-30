use super::*;

#[tokio::test(start_paused = true)]
async fn sspd_is_synced_while_the_monitor_waits_and_for_a_while_after() {
    let synced = Synced::new();
    assert!(!synced.is_synced());

    synced.waiting();
    tokio::time::advance(Duration::from_hours(1)).await;
    assert!(synced.is_synced());

    synced.stopped();
    tokio::time::advance(GRACE.saturating_sub(Duration::from_secs(1))).await;
    assert!(synced.is_synced());
    tokio::time::advance(Duration::from_secs(1)).await;
    assert!(!synced.is_synced());

    synced.waiting();
    assert!(synced.is_synced());
}

fn block(height: u64) -> BlockHeader {
    BlockHeader {
        hash: bitcoin::hashes::Hash::from_byte_array([7; 32]),
        height,
    }
}

#[test]
fn before_the_monitor_has_reached_bitcoind_sspd_reports_what_it_has() {
    let synced = Synced::new();
    let nothing = ChainSync::NotSynced {
        record: None,
        bitcoind: None,
    };
    assert_eq!(synced.chain_sync(&ChainTip::default()), nothing);

    // After a restart, sspd has the stored tip before it has bitcoind's sync
    // state.
    let chain_tip = ChainTip::at(block(100));
    let stored = ChainSync::NotSynced {
        record: Some(block(100)),
        bitcoind: None,
    };
    assert_eq!(synced.chain_sync(&chain_tip), stored);

    let bitcoind = SyncState {
        height: 250,
        synced: false,
    };
    chain_tip.set_bitcoind_sync_state(bitcoind);
    let behind = ChainSync::NotSynced {
        record: Some(block(100)),
        bitcoind: Some(bitcoind),
    };
    assert_eq!(synced.chain_sync(&chain_tip), behind);
}

#[tokio::test(start_paused = true)]
async fn a_synced_sspd_reports_the_chain_records_tip_until_it_is_no_longer_synced() {
    let synced = Synced::new();
    let chain_tip = ChainTip::at(block(100));
    let bitcoind = SyncState {
        height: 100,
        synced: true,
    };
    chain_tip.set_bitcoind_sync_state(bitcoind);

    synced.waiting();
    let at_tip = ChainSync::Synced { tip: block(100) };
    assert_eq!(synced.chain_sync(&chain_tip), at_tip);

    synced.stopped();
    tokio::time::advance(GRACE).await;
    let lost = ChainSync::NotSynced {
        record: Some(block(100)),
        bitcoind: Some(bitcoind),
    };
    assert_eq!(synced.chain_sync(&chain_tip), lost);
}

#[tokio::test(start_paused = true)]
async fn a_wait_that_ends_twice_counts_from_the_first_time() {
    let synced = Synced::new();
    synced.waiting();
    synced.stopped();
    tokio::time::advance(GRACE.saturating_sub(Duration::from_secs(1))).await;
    synced.stopped();
    tokio::time::advance(Duration::from_secs(1)).await;
    assert!(!synced.is_synced());
}
