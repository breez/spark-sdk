use bitcoin::{
    Address, Amount, OutPoint, ScriptBuf, Sequence, Transaction, TxIn, TxOut, absolute::LockTime,
    key::Secp256k1, secp256k1::PublicKey, transaction::Version,
};
use tracing::info;

use crate::{
    Network,
    core::{
        initial_root_timelock_sequence, initial_timelock_sequence, initial_zero_timelock_sequence,
        next_sequence,
    },
    services::ServiceError,
};

/// Input 0 of `tx`, erroring when it has none.
pub(crate) fn first_input(tx: &Transaction) -> Result<&TxIn, ServiceError> {
    tx.input.first().ok_or_else(|| {
        ServiceError::ValidationError(format!("transaction {} has no inputs", tx.compute_txid()))
    })
}

/// Output 0 of `tx`, the one a spark tx spends from its parent, erroring when
/// it has none.
pub(crate) fn first_output(tx: &Transaction) -> Result<&TxOut, ServiceError> {
    tx.output.first().ok_or_else(|| {
        ServiceError::ValidationError(format!("transaction {} has no outputs", tx.compute_txid()))
    })
}

const ESTIMATED_TX_SIZE: u64 = 191;
const DEFAULT_FEE_RATE: u64 = 5;
const DEFAULT_FEE_SATS: u64 = ESTIMATED_TX_SIZE * DEFAULT_FEE_RATE;

pub(crate) struct NodeTransactions {
    pub cpfp_tx: Transaction,
    pub direct_tx: Transaction,
}

pub struct RefundTransactions {
    pub cpfp_tx: Transaction,
    pub direct_tx: Option<Transaction>,
    pub direct_from_cpfp_tx: Option<Transaction>,
}

pub(crate) struct ConnectorRefundTxsParams<'a> {
    pub cpfp_sequence: Sequence,
    pub direct_sequence: Sequence,
    pub node_tx: &'a Transaction,
    pub direct_tx: Option<&'a Transaction>,
    pub connector_outpoint: OutPoint,
    pub receiving_pubkey: &'a PublicKey,
    pub network: Network,
}

/// Creates a Bitcoin transaction for the Spark protocol with customizable parameters.
///
/// This function builds a transaction with a single input and one or two outputs:
/// - The main output pays to the provided script with the specified value
/// - An optional anchor output (when `include_anchor` is true)
///
/// # Arguments
///
/// * `previous_output` - The outpoint to use as the input for this transaction
/// * `sequence` - The sequence number to use for the input (used for timelocks)
/// * `value` - The amount to send in the transaction
/// * `script_pubkey` - The output script to pay to
/// * `apply_fee` - Whether to subtract a fee from the value (using `DEFAULT_FEE_SATS`)
/// * `include_anchor` - Whether to include an ephemeral anchor output (for CPFP)
pub fn create_spark_tx(
    previous_output: OutPoint,
    sequence: Sequence,
    value: Amount,
    script_pubkey: ScriptBuf,
    apply_fee: bool,
    include_anchor: bool,
) -> Transaction {
    let value = if apply_fee {
        maybe_apply_fee(value.to_sat())
    } else {
        value.to_sat()
    };

    let mut tx = Transaction {
        version: Version::non_standard(3),
        lock_time: LockTime::ZERO,
        input: vec![TxIn {
            previous_output,
            sequence,
            ..Default::default()
        }],
        output: vec![TxOut {
            value: Amount::from_sat(value),
            script_pubkey,
        }],
    };

    if include_anchor {
        tx.output.push(ephemeral_anchor_output());
    }

    tx
}

/// Creates a pair of transactions for a Spark node, a CPFP transaction and an optional direct transaction.
///
/// This function generates two types of transactions:
/// 1. A CPFP (Child Pays For Parent) transaction that always includes an anchor output for fee bumping
/// 2. A direct transaction that can be used for direct spending without an anchor output
///
/// The CPFP transaction is to be broadcast by the user in case of a unilateral exit. The direct transaction
/// is to be used by the watchtower to be broadcast on the user's behalf if in case of an attack while the
/// user is offline and unable to broadcast the CPFP transaction themselves. The sequence number for the
/// direct transaction is always `DIRECT_TIME_LOCK_OFFSET` blocks higher than the CPFP transaction so that
/// the CPFP transaction can be broadcast first.
///
/// # Arguments
///
/// * `parent_tx` - The current parent transaction
/// * `cpfp_sequence` - The sequence number to use for the CPFP transaction's input
/// * `direct_sequence` - The sequence number to use for the direct transaction's input (if created)
/// * `vout` - The output index in the parent transaction to spend
///
/// # Returns
///
/// A `NodeTransactions` struct containing:
/// - `cpfp_tx`: A CPFP transaction that always includes an anchor output
/// - `direct_tx`: A direct transaction without an anchor output
fn create_node_txs(
    parent_tx: &Transaction,
    cpfp_sequence: Sequence,
    direct_sequence: Sequence,
    vout: u32,
) -> Result<NodeTransactions, ServiceError> {
    let parent_tx_out = parent_tx
        .output
        .get(vout as usize)
        .ok_or(ServiceError::InvalidOutputIndex)?;
    let parent_outpoint = OutPoint {
        txid: parent_tx.compute_txid(),
        vout,
    };

    let cpfp_tx = create_spark_tx(
        parent_outpoint,
        cpfp_sequence,
        parent_tx_out.value,
        parent_tx_out.script_pubkey.clone(),
        false,
        true,
    );
    let direct_tx = create_spark_tx(
        parent_outpoint,
        direct_sequence,
        parent_tx_out.value,
        parent_tx_out.script_pubkey.clone(),
        true,
        false,
    );

    Ok(NodeTransactions { cpfp_tx, direct_tx })
}

pub(crate) fn create_root_node_txs(
    parent_tx: &Transaction,
    vout: u32,
) -> Result<NodeTransactions, ServiceError> {
    let (cpfp_sequence, direct_sequence) = initial_root_timelock_sequence();
    info!(
        "create_root_node_txs: cpfp sequence: {cpfp_sequence}, direct sequence: {direct_sequence}"
    );
    create_node_txs(parent_tx, cpfp_sequence, direct_sequence, vout)
}

pub(crate) fn create_initial_timelock_node_txs(
    parent_tx: &Transaction,
) -> Result<NodeTransactions, ServiceError> {
    let (cpfp_sequence, direct_sequence) = initial_timelock_sequence();
    info!(
        "create_initial_timelock_node_txs: cpfp sequence: {cpfp_sequence}, direct sequence: {direct_sequence}"
    );
    create_node_txs(parent_tx, cpfp_sequence, direct_sequence, 0)
}

pub(crate) fn create_decremented_timelock_node_txs(
    parent_tx: &Transaction,
    node_tx: &Transaction,
) -> Result<NodeTransactions, ServiceError> {
    let old_sequence = first_input(node_tx)?.sequence;
    let (cpfp_sequence, direct_sequence) = next_sequence(old_sequence).ok_or(
        ServiceError::Generic("Failed to get next sequence".to_string()),
    )?;
    info!(
        "create_decremented_timelock_node_txs: current sequence: {old_sequence}, next sequence: {cpfp_sequence}",
    );
    create_node_txs(parent_tx, cpfp_sequence, direct_sequence, 0)
}

pub(crate) fn create_zero_timelock_node_txs(
    parent_tx: &Transaction,
) -> Result<NodeTransactions, ServiceError> {
    let (cpfp_sequence, direct_sequence) = initial_zero_timelock_sequence();
    info!(
        "create_zero_timelock_node_txs: cpfp sequence: {cpfp_sequence}, direct sequence: {direct_sequence}"
    );
    create_node_txs(parent_tx, cpfp_sequence, direct_sequence, 0)
}

/// Creates a set of refund transactions that can be used to claim funds in case of protocol failures.
///
/// This function generates three possible transactions:
/// 1. A CPFP (Child Pays For Parent) transaction that always includes an anchor output
/// 2. An optional direct transaction that spends from the direct outpoint
/// 3. An optional direct transaction that spends from the CPFP outpoint, but with a different
///    sequence number (used as an alternative spending path)
///
/// The CPFP refund transaction is to be broadcast by the user in case of a unilateral exit. The direct
/// refund transactions are to be used by the watchtower to be broadcast on the user's behalf if in case
/// of an attack while the user is offline and unable to broadcast the CPFP refund transaction themselves.
/// The sequence number for the direct transaction is always `DIRECT_TIME_LOCK_OFFSET` blocks higher than
/// the CPFP refund transaction so that the CPFP refund transaction can be broadcast first.
///
/// All transactions pay to a P2TR (Pay-to-Taproot) address derived from the provided public key.
///
/// # Arguments
///
/// * `node_tx` - The current leaf node transaction
/// * `direct_tx` - The current optional leaf direct transaction
/// * `cpfp_sequence` - The sequence number to use for the CPFP transaction's input
/// * `direct_sequence` - The sequence number to use for direct transactions' inputs
/// * `receiving_pubkey` - The public key to send the funds to (used to create P2TR address)
/// * `network` - The Bitcoin network to use (affects address format)
///
/// # Returns
///
/// A `RefundTransactions` struct containing:
/// - `cpfp_tx`: Always present, includes an anchor output
/// - `direct_tx`: Only present if `direct_tx` is provided
/// - `direct_from_cpfp_tx`: Alternative transaction that spends from the CPFP outpoint
///   with the direct sequence number
pub(crate) fn create_refund_txs(
    node_tx: &Transaction,
    direct_tx: Option<&Transaction>,
    cpfp_sequence: Sequence,
    direct_sequence: Sequence,
    receiving_pubkey: &PublicKey,
    network: Network,
) -> Result<RefundTransactions, ServiceError> {
    let node_value = first_output(node_tx)?.value;
    let cpfp_outpoint = OutPoint {
        txid: node_tx.compute_txid(),
        vout: 0,
    };
    let addr = refund_address(receiving_pubkey, network);

    let cpfp_tx = create_spark_tx(
        cpfp_outpoint,
        cpfp_sequence,
        node_value,
        addr.script_pubkey(),
        false,
        true,
    );

    let direct_tx = direct_tx
        .map(|tx| {
            let direct_value = first_output(tx)?.value;
            let direct_outpoint = OutPoint {
                txid: tx.compute_txid(),
                vout: 0,
            };
            Ok::<_, ServiceError>(create_spark_tx(
                direct_outpoint,
                direct_sequence,
                direct_value,
                addr.script_pubkey(),
                true,
                false,
            ))
        })
        .transpose()?;

    let direct_from_cpfp_tx = Some(create_spark_tx(
        cpfp_outpoint,
        direct_sequence,
        node_value,
        addr.script_pubkey(),
        true,
        false,
    ));

    Ok(RefundTransactions {
        cpfp_tx,
        direct_tx,
        direct_from_cpfp_tx,
    })
}

/// The cpfp refund of [`create_refund_txs`] without its P2A anchor. It pays no
/// fee, so a child spending its output carries one. The operators accept it only
/// together with a refund ladder.
pub(crate) fn create_anchorless_refund_tx(
    node_tx: &Transaction,
    cpfp_sequence: Sequence,
    receiving_pubkey: &PublicKey,
    network: Network,
) -> Result<Transaction, ServiceError> {
    Ok(create_spark_tx(
        OutPoint {
            txid: node_tx.compute_txid(),
            vout: 0,
        },
        cpfp_sequence,
        first_output(node_tx)?.value,
        refund_address(receiving_pubkey, network).script_pubkey(),
        false,
        false,
    ))
}

fn refund_address(receiving_pubkey: &PublicKey, network: Network) -> Address {
    // TODO: Isolate secp256k1 initialization to avoid multiple initializations
    let secp = Secp256k1::new();
    Address::p2tr(
        &secp,
        receiving_pubkey.x_only_public_key().0,
        None,
        Into::<bitcoin::Network>::into(network),
    )
}

pub fn create_initial_timelock_refund_txs(
    node_tx: &Transaction,
    direct_tx: Option<&Transaction>,
    receiving_pubkey: &PublicKey,
    network: Network,
) -> Result<RefundTransactions, ServiceError> {
    let (cpfp_sequence, direct_sequence) = initial_timelock_sequence();
    create_refund_txs(
        node_tx,
        direct_tx,
        cpfp_sequence,
        direct_sequence,
        receiving_pubkey,
        network,
    )
}

/// Creates a set of refund transactions for a connector in the Spark protocol.
///
/// This function is similar to `create_refund_txs`, but specifically designed for connectors.
/// It generates transactions that spend from both the connector outpoint and one of the node
/// outpoints in a single transaction. This is important for refund scenarios where both
/// inputs need to be spent together.
///
/// The function generates three possible transactions:
/// 1. A CPFP transaction that spends from both the CPFP outpoint and connector outpoint
/// 2. An optional direct transaction that spends from both the direct outpoint and connector outpoint (if provided)
/// 3. An alternative direct transaction that spends from both the CPFP outpoint and connector outpoint,
///    but using the direct sequence number (always present)
///
/// All transactions pay to a P2TR (Pay-to-Taproot) address derived from the provided public key.
///
/// # Arguments
///
/// * `params` - A `ConnectorRefundTxsParams` struct containing:
///   - `cpfp_sequence`: The sequence number for the CPFP transaction
///   - `direct_sequence`: The sequence number for direct transactions
///   - `node_tx`: The node transaction to extract outpoint and amount from
///   - `direct_tx`: Optional direct transaction to extract outpoint and amount from
///   - `connector_outpoint`: The connector's outpoint that must be spent along with node outpoints
///   - `receiving_pubkey`: The public key to send funds to (used to create P2TR address)
///   - `network`: The Bitcoin network to use (affects address format)
///
/// # Returns
///
/// A `RefundTransactions` struct containing:
/// - `cpfp_tx`: Always present, spends both CPFP and connector outpoints
/// - `direct_tx`: Only present if `direct_tx` is provided, spends direct and connector outpoints
/// - `direct_from_cpfp_tx`: Always present, alternative transaction that spends CPFP and connector
///   outpoints with the direct sequence number
#[expect(clippy::needless_pass_by_value)]
pub(crate) fn create_connector_refund_txs(
    params: ConnectorRefundTxsParams<'_>,
) -> Result<RefundTransactions, ServiceError> {
    // TODO: Isolate secp256k1 initialization to avoid multiple initializations
    let secp = Secp256k1::new();
    let network: bitcoin::Network = params.network.into();
    let node_value = first_output(params.node_tx)?.value;
    let cpfp_outpoint = OutPoint {
        txid: params.node_tx.compute_txid(),
        vout: 0,
    };
    let addr = Address::p2tr(
        &secp,
        params.receiving_pubkey.x_only_public_key().0,
        None,
        network,
    );

    let mut cpfp_tx = create_spark_tx(
        cpfp_outpoint,
        params.cpfp_sequence,
        node_value,
        addr.script_pubkey(),
        false,
        true,
    );
    cpfp_tx.input.push(TxIn {
        previous_output: params.connector_outpoint,
        ..Default::default()
    });

    let direct_tx = params
        .direct_tx
        .map(|tx| {
            let direct_value = first_output(tx)?.value;
            let direct_outpoint = OutPoint {
                txid: tx.compute_txid(),
                vout: 0,
            };
            let mut tx = create_spark_tx(
                direct_outpoint,
                params.direct_sequence,
                direct_value,
                addr.script_pubkey(),
                true,
                false,
            );
            tx.input.push(TxIn {
                previous_output: params.connector_outpoint,
                ..Default::default()
            });
            Ok::<_, ServiceError>(tx)
        })
        .transpose()?;

    let direct_from_cpfp_tx = {
        let mut tx = create_spark_tx(
            cpfp_outpoint,
            params.direct_sequence,
            node_value,
            addr.script_pubkey(),
            true,
            false,
        );
        tx.input.push(TxIn {
            previous_output: params.connector_outpoint,
            ..Default::default()
        });
        Some(tx)
    };

    Ok(RefundTransactions {
        cpfp_tx,
        direct_tx,
        direct_from_cpfp_tx,
    })
}

pub(crate) fn create_static_deposit_refund_tx(
    deposit_outpoint: OutPoint,
    amount_sat: u64,
    refund_address: &Address,
) -> Transaction {
    Transaction {
        version: Version::non_standard(3),
        lock_time: LockTime::ZERO,
        input: vec![TxIn {
            previous_output: deposit_outpoint,
            ..Default::default()
        }],
        output: vec![TxOut {
            value: Amount::from_sat(amount_sat),
            script_pubkey: refund_address.script_pubkey(),
        }],
    }
}

pub fn ephemeral_anchor_output() -> TxOut {
    TxOut {
        script_pubkey: ScriptBuf::from(vec![0x51, 0x02, 0x4e, 0x73]), // Pay-to-anchor (P2A) ephemeral anchor output
        value: Amount::from_sat(0),
    }
}

pub fn is_ephemeral_anchor_output(tx_out: &TxOut) -> bool {
    tx_out.value.to_sat() == 0 && tx_out.script_pubkey.as_bytes() == [0x51, 0x02, 0x4e, 0x73]
}

/// Whether `tx` has a P2A anchor output for a CPFP child to spend.
#[must_use]
pub fn has_anchor(tx: &Transaction) -> bool {
    tx.output.iter().any(is_ephemeral_anchor_output)
}

fn maybe_apply_fee(amount_sats: u64) -> u64 {
    if amount_sats > DEFAULT_FEE_SATS {
        amount_sats.saturating_sub(DEFAULT_FEE_SATS)
    } else {
        amount_sats
    }
}

#[cfg(test)]
mod tests {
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
}
