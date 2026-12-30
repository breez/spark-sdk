use bitcoin::consensus::encode::{deserialize_hex, serialize_hex};

use super::*;
use crate::core::next_lightning_htlc_sequence;
use crate::utils::{
    transactions::{create_initial_timelock_node_txs, ephemeral_anchor_output},
    tx_test_fixtures::{
        assert_script_bytes, assert_tx_bytes, hash_lock_pubkey, parent_tx, payment_hash,
        sequence_lock_pubkey,
    },
};

// The vectors are the operators' (spark/common/bitcoin_transaction/htlc_test.go): the
// operators rebuild an HTLC and compare bytes, so both must build the same scripts.
const HASH: &str = "02d3bb7a73d1cbdf5193f69bfdac92143703b4e90d7e993dd5644bdda1c0bde1";
const HASH_LOCK_PUBKEY: &str = "0247997a5c32ccf934257a675c306bf6ec37019358240156628af62baad7066a83";
const SEQUENCE_LOCK_PUBKEY: &str =
    "03b66b574670a7b6bea89c0548903f70a6f059fd9abe737dc4c5aafe14a127408f";

fn hash() -> sha256::Hash {
    sha256::Hash::from_str(HASH).unwrap()
}

fn pubkey(hex: &str) -> PublicKey {
    PublicKey::from_str(hex).unwrap()
}

#[test]
fn the_hash_lock_script_matches_the_operators() {
    assert_eq!(
        create_hash_lock_script(&hash(), &pubkey(HASH_LOCK_PUBKEY)).to_hex_string(),
        "82012088a82002d3bb7a73d1cbdf5193f69bfdac92143703b4e90d7e993dd5644bdda1c0bde1882047997a5c32ccf934257a675c306bf6ec37019358240156628af62baad7066a83ac"
    );
}

#[test]
fn the_cpfp_htlc_refund_matches_the_operators() {
    let node_tx: Transaction = deserialize_hex("0300000000010180d6e3ba8082893627a42f2770fdb2e900731638258a2d04cd6b8b2f7a982e150000000000d0070040020002000000000000225120d04e30f634945d8b59283c10831cfab354d6d9cb88d1f7adfdba67cb8a7734f500000000000000000451024e730140ebcc474fdc71b83fe5f547976e418e91025ef8b323b572f68e709b82c36c7303496ee315c3b3b710af59c14f8d2aa97b9a0bc40b778385b32c59f7e0f34fabb200000000").unwrap();
    let refund_tx: Transaction = deserialize_hex("03000000000101d4b9193b8a28d4a986a15f17f5fe4e310c1d73e34865a24d04d39e37dddaccff00000000006c0700000200020000000000002251200686f6870264df6673c066f0591d38b5d60636f4f7a58143b88cbdff327cb68000000000000000000451024e73014003bb8cccc5b494ac9eb2b510618e5c54bd0082c5c5ba0838c9411f3d432dd4a0ec59ec4b4274006a2761040d8aa54702bc01dfed165035c2beaa017e5acc79c100000000").unwrap();
    let (cpfp_sequence, direct_sequence) =
        next_lightning_htlc_sequence(refund_tx.input[0].sequence).unwrap();

    let htlc_refunds = create_lightning_htlc_refund_txs(CreateLightningHtlcRefundTxsParams {
        node_tx: &node_tx,
        direct_tx: None,
        cpfp_sequence,
        direct_sequence,
        hash: &sha256::Hash::from_str(
            "10d31aeabd2bf7cdcba3a229107a4edb7b1c5b35c90c2fca491bd127c68069bd",
        )
        .unwrap(),
        hash_lock_pubkey: &pubkey(
            "028c094a432d46a0ac95349d792c2e3730bd60c29188db716f56a99e39b95338b4",
        ),
        sequence_lock_pubkey: &pubkey(
            "032f0db1a8b99ad42e75e2f1cf4d977511a6d94587b4482c77fbd1fe9acc456a27",
        ),
        network: Network::Regtest,
    })
    .unwrap();

    assert_eq!(
        serialize_hex(&htlc_refunds.cpfp_tx),
        "0300000001d4b9193b8a28d4a986a15f17f5fe4e310c1d73e34865a24d04d39e37dddaccff00000000004e070000020002000000000000225120573d333655621b3276ee0d88da29a46479a29e74e7062db89806069cfe8bf2a100000000000000000451024e7300000000"
    );
}

#[test]
fn the_htlc_address_matches_the_operators() {
    let script_pubkey = create_htlc_taproot_address(
        &hash(),
        &pubkey(HASH_LOCK_PUBKEY),
        Sequence::from_height(LIGHTNING_HTLC_TIME_LOCK),
        &pubkey(SEQUENCE_LOCK_PUBKEY),
        Network::Regtest,
    )
    .unwrap();
    assert_eq!(
        Address::from_script(&script_pubkey, bitcoin::Network::Regtest)
            .unwrap()
            .to_string(),
        "bcrt1pfsk9gy3kmmmq2wnyk5jvy72szlnyh3t5gqh4pdkly6tn9gem3x5syhshne"
    );
}

#[test]
fn sequence_lock_script() {
    assert_script_bytes(
        "htlc_sequence_lock_script",
        &create_sequence_lock_script(
            Sequence::from_height(LIGHTNING_HTLC_TIME_LOCK),
            &sequence_lock_pubkey(),
        ),
    );
}

#[test]
fn lightning_htlc_refund_txs() {
    let node = create_initial_timelock_node_txs(&parent_tx()).unwrap();
    let refunds = create_lightning_htlc_refund_txs(CreateLightningHtlcRefundTxsParams {
        node_tx: &node.cpfp_tx,
        direct_tx: Some(&node.direct_tx),
        cpfp_sequence: Sequence::from_height(1970),
        direct_sequence: Sequence::from_height(1985),
        hash: &payment_hash(),
        hash_lock_pubkey: &hash_lock_pubkey(),
        sequence_lock_pubkey: &sequence_lock_pubkey(),
        network: Network::Regtest,
    })
    .unwrap();
    assert_eq!(refunds.cpfp_tx.output[1], ephemeral_anchor_output());
    assert_tx_bytes("htlc_refund_cpfp", &refunds.cpfp_tx);
    assert_tx_bytes("htlc_refund_direct", &refunds.direct_tx.unwrap());
    assert_tx_bytes(
        "htlc_refund_direct_from_cpfp",
        &refunds.direct_from_cpfp_tx.unwrap(),
    );
}
