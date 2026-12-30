use super::*;
use bitcoin::hashes::Hash;

/// A leaf's refund address is read off its stored `refund_tx` rather than
/// derived from the signer, which this pins: every refund variant pays the
/// P2TR of the receiving key, so the output script is that address.
#[test]
fn a_refund_pays_the_p2tr_of_the_receiving_key() {
    let secp = Secp256k1::new();
    let receiving_pubkey = PublicKey::from_secret_key(
        &secp,
        &bitcoin::secp256k1::SecretKey::from_slice(&[7u8; 32]).unwrap(),
    );
    let node_tx = create_spark_tx(
        OutPoint {
            txid: bitcoin::Txid::from_byte_array([1u8; 32]),
            vout: 0,
        },
        Sequence::ENABLE_RBF_NO_LOCKTIME,
        Amount::from_sat(100_000),
        ScriptBuf::new(),
        false,
        true,
    );

    let refunds = create_refund_txs(
        &node_tx,
        None,
        Sequence::ENABLE_RBF_NO_LOCKTIME,
        Sequence::ENABLE_RBF_NO_LOCKTIME,
        &receiving_pubkey,
        Network::Regtest,
    )
    .unwrap();

    let expected = Address::p2tr(
        &secp,
        receiving_pubkey.x_only_public_key().0,
        None,
        bitcoin::Network::Regtest,
    );
    assert_eq!(
        refunds.cpfp_tx.output[0].script_pubkey,
        expected.script_pubkey()
    );
}

/// The operators rebuild the anchorless refund and compare it byte for byte:
/// it is the anchored cpfp refund with only the anchor left out.
#[test]
fn the_anchorless_refund_is_the_cpfp_refund_without_its_anchor() {
    let secp = Secp256k1::new();
    let receiving_pubkey = PublicKey::from_secret_key(
        &secp,
        &bitcoin::secp256k1::SecretKey::from_slice(&[7u8; 32]).unwrap(),
    );
    let node_tx = create_spark_tx(
        OutPoint {
            txid: bitcoin::Txid::from_byte_array([1u8; 32]),
            vout: 0,
        },
        Sequence::ENABLE_RBF_NO_LOCKTIME,
        Amount::from_sat(100_000),
        ScriptBuf::new(),
        false,
        true,
    );
    let sequence = Sequence::from_height(1900);

    let anchored = create_refund_txs(
        &node_tx,
        None,
        sequence,
        sequence,
        &receiving_pubkey,
        Network::Regtest,
    )
    .unwrap()
    .cpfp_tx;
    let anchorless =
        create_anchorless_refund_tx(&node_tx, sequence, &receiving_pubkey, Network::Regtest)
            .unwrap();

    assert!(has_anchor(&anchored));
    assert!(!has_anchor(&anchorless));
    let mut stripped = anchored.clone();
    stripped
        .output
        .retain(|out| !is_ephemeral_anchor_output(out));
    assert_eq!(anchorless, stripped);
}

mod expected_tx_bytes {
    use bitcoin::{Address, Amount, Sequence, Transaction};

    use super::super::*;
    use crate::utils::tx_test_fixtures::{
        assert_script_bytes, assert_tx_bytes, connector_outpoint, deposit_tx, parent_tx,
        receiving_pubkey,
    };

    fn assert_node_txs(name: &str, txs: &NodeTransactions) {
        assert_tx_bytes(&format!("{name}_cpfp"), &txs.cpfp_tx);
        assert_tx_bytes(&format!("{name}_direct"), &txs.direct_tx);
    }

    fn assert_refund_txs(name: &str, txs: &RefundTransactions) {
        assert_tx_bytes(&format!("{name}_cpfp"), &txs.cpfp_tx);
        assert_tx_bytes(
            &format!("{name}_direct"),
            txs.direct_tx.as_ref().expect("a direct refund"),
        );
        assert_tx_bytes(
            &format!("{name}_direct_from_cpfp"),
            txs.direct_from_cpfp_tx
                .as_ref()
                .expect("a direct refund from the cpfp output"),
        );
    }

    fn initial_node_txs() -> NodeTransactions {
        create_initial_timelock_node_txs(&parent_tx()).unwrap()
    }

    #[test]
    fn root_node_txs_spend_the_given_output() {
        assert_node_txs(
            "root_node",
            &create_root_node_txs(&deposit_tx(), 1).unwrap(),
        );
    }

    #[test]
    fn initial_timelock_node_txs() {
        assert_node_txs("initial_timelock_node", &initial_node_txs());
    }

    #[test]
    fn decremented_timelock_node_txs() {
        let node_tx = initial_node_txs().cpfp_tx;
        assert_node_txs(
            "decremented_timelock_node",
            &create_decremented_timelock_node_txs(&parent_tx(), &node_tx).unwrap(),
        );
    }

    #[test]
    fn zero_timelock_node_txs() {
        assert_node_txs(
            "zero_timelock_node",
            &create_zero_timelock_node_txs(&parent_tx()).unwrap(),
        );
    }

    /// Refunds a node whose own sequences differ from the refund's, as a
    /// deposit's first refund (2000) spends a root node (0), so a refund
    /// that copies its node's sequence produces other bytes.
    #[test]
    fn initial_timelock_refund_txs() {
        let node = create_zero_timelock_node_txs(&parent_tx()).unwrap();
        let refunds = create_initial_timelock_refund_txs(
            &node.cpfp_tx,
            Some(&node.direct_tx),
            &receiving_pubkey(),
            Network::Regtest,
        )
        .unwrap();
        assert_refund_txs("initial_timelock_refund", &refunds);
    }

    #[test]
    fn anchorless_refund_tx() {
        let tx = create_anchorless_refund_tx(
            &initial_node_txs().cpfp_tx,
            Sequence::from_height(1900),
            &receiving_pubkey(),
            Network::Regtest,
        )
        .unwrap();
        assert_tx_bytes("anchorless_refund", &tx);
    }

    #[test]
    fn connector_refund_txs() {
        let node = initial_node_txs();
        let refunds = create_connector_refund_txs(ConnectorRefundTxsParams {
            cpfp_sequence: Sequence::from_height(1900),
            direct_sequence: Sequence::from_height(1950),
            node_tx: &node.cpfp_tx,
            direct_tx: Some(&node.direct_tx),
            connector_outpoint: connector_outpoint(),
            receiving_pubkey: &receiving_pubkey(),
            network: Network::Regtest,
        })
        .unwrap();
        assert_refund_txs("connector_refund", &refunds);
    }

    #[test]
    fn static_deposit_refund_tx() {
        let address = Address::p2tr(
            &Secp256k1::new(),
            receiving_pubkey().x_only_public_key().0,
            None,
            bitcoin::Network::Regtest,
        );
        let tx = create_static_deposit_refund_tx(connector_outpoint(), 12_345, &address);
        assert_tx_bytes("static_deposit_refund", &tx);
    }

    #[test]
    fn ephemeral_anchor_script() {
        let anchor = ephemeral_anchor_output();
        assert_eq!(anchor.value, Amount::ZERO);
        assert_script_bytes("ephemeral_anchor", &anchor.script_pubkey);
    }

    #[test]
    fn only_a_zero_value_p2a_output_is_an_anchor() {
        let anchor = ephemeral_anchor_output();
        assert!(is_ephemeral_anchor_output(&anchor));
        let mut funded = anchor.clone();
        funded.value = Amount::from_sat(1);
        assert!(!is_ephemeral_anchor_output(&funded));
        let mut other_script = anchor;
        other_script.script_pubkey = ScriptBuf::from(vec![0x51, 0x02, 0x4e, 0x74]);
        assert!(!is_ephemeral_anchor_output(&other_script));

        let node = initial_node_txs();
        assert!(has_anchor(&node.cpfp_tx));
        assert!(!has_anchor(&node.direct_tx));
    }

    /// The direct txs subtract a flat 955 sats (191 vbytes at 5 sat/vb), and
    /// leave an output that cannot pay it untouched.
    #[test]
    fn the_direct_fee_is_a_flat_955_sats() {
        for (value, expected) in [
            (0, 0),
            (954, 954),
            (955, 955),
            (956, 1),
            (1_000, 45),
            (100_000, 99_045),
        ] {
            assert_eq!(maybe_apply_fee(value), expected, "value {value}");
        }
    }

    #[test]
    fn a_missing_output_or_input_is_an_error() {
        let empty = Transaction {
            version: bitcoin::transaction::Version::non_standard(3),
            lock_time: bitcoin::absolute::LockTime::ZERO,
            input: Vec::new(),
            output: Vec::new(),
        };
        assert!(first_input(&empty).is_err());
        assert!(first_output(&empty).is_err());
        assert!(matches!(
            create_root_node_txs(&parent_tx(), 2),
            Err(ServiceError::InvalidOutputIndex)
        ));
    }
}
