use bitcoin::BlockHash;
use bitcoin::hashes::Hash;

use super::*;

fn block(height: u64) -> BlockHeader {
    let mut hash = [0; 32];
    hash[..8].copy_from_slice(&height.to_be_bytes());
    BlockHeader {
        hash: BlockHash::from_byte_array(hash),
        height,
    }
}

#[test]
fn while_a_block_is_stored_the_tip_below_counts_and_the_stored_tip_is_not_known() {
    let chain_tip = ChainTip::at(block(100));
    assert_eq!(chain_tip.record(), Some(block(100)));
    assert_eq!(chain_tip.stored(), Some(block(100)));

    chain_tip.writing(Some(block(101)));
    assert_eq!(chain_tip.record(), Some(block(100)));
    assert_eq!(chain_tip.stored(), None);

    chain_tip.written();
    assert_eq!(chain_tip.record(), Some(block(101)));
    assert_eq!(chain_tip.stored(), Some(block(101)));
}

#[test]
fn while_a_block_is_undone_the_tip_below_counts_and_the_stored_tip_is_not_known() {
    let chain_tip = ChainTip::at(block(101));

    chain_tip.writing(Some(block(100)));
    assert_eq!(chain_tip.record(), Some(block(100)));
    assert_eq!(chain_tip.stored(), None);

    chain_tip.written();
    assert_eq!(chain_tip.record(), Some(block(100)));
    assert_eq!(chain_tip.stored(), Some(block(100)));
}

#[test]
fn after_a_write_that_did_not_land_the_stored_tip_is_known_once_it_is_read_again() {
    let chain_tip = ChainTip::at(block(101));
    chain_tip.writing(Some(block(100)));

    // The monitor failed to undo block 101, and reads it from the database
    // at its next sync.
    chain_tip.stored_is(Some(block(101)));

    assert_eq!(chain_tip.record(), Some(block(101)));
    assert_eq!(chain_tip.stored(), Some(block(101)));
}

#[test]
fn a_record_without_a_block_has_no_tip_until_its_first_block_has_landed() {
    let chain_tip = ChainTip::default();
    assert_eq!(chain_tip.record(), None);
    assert_eq!(chain_tip.stored(), None);

    chain_tip.writing(Some(block(100)));
    assert_eq!(chain_tip.record(), None);
    assert_eq!(chain_tip.stored(), None);

    chain_tip.written();
    assert_eq!(chain_tip.record(), Some(block(100)));
    assert_eq!(chain_tip.stored(), Some(block(100)));
}
