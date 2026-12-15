use std::str::FromStr;

#[allow(clippy::wildcard_imports)]
use bitcoin::{
    Address, Amount, OutPoint, ScriptBuf, Sequence, Transaction, XOnlyPublicKey,
    hashes::{Hash, sha256},
    opcodes::all::*,
    script::Builder,
    secp256k1::{PublicKey, Secp256k1},
    taproot::TaprootBuilder,
};

use crate::{
    Network,
    signer::SignerError,
    utils::transactions::{RefundTransactions, create_spark_tx, first_output},
};

const LIGHTNING_HTLC_TIME_LOCK: u16 = 2160;
const UNSPENDABLE_PUBKEY: &str =
    "0250929b74c1a04954b78b4b6035e97a5e078a5a0f28ec96d547bfee9ace803ac0";

struct CreateLightningHtlcTxsParams<'a> {
    /// The outpoint to use as the input for this transaction
    pub previous_output: OutPoint,
    /// The sequence number to use for the input
    pub sequence: Sequence,
    /// The amount to send in the transaction
    pub value: Amount,
    /// The payment hash for the hash-lock condition
    pub hash: &'a sha256::Hash,
    /// The public key for the hash-lock spending path
    pub hash_lock_pubkey: &'a PublicKey,
    /// The public key for the time-lock spending path
    pub sequence_lock_pubkey: &'a PublicKey,
    /// The Bitcoin network to use (affects address format)
    pub network: Network,
    /// Whether to subtract a fee from the value (using `DEFAULT_FEE_SATS`)
    pub apply_fee: bool,
    /// Whether to include an ephemeral anchor output (for CPFP)
    pub include_anchor: bool,
}

pub struct CreateLightningHtlcRefundTxsParams<'a> {
    /// The current leaf node transaction
    pub node_tx: &'a Transaction,
    /// The current optional leaf direct transaction
    pub direct_tx: Option<&'a Transaction>,
    /// The sequence number to use for the CPFP transaction's input
    pub cpfp_sequence: Sequence,
    /// The sequence number to use for direct transactions' inputs
    pub direct_sequence: Sequence,
    /// The payment hash for the hash-lock condition
    pub hash: &'a sha256::Hash,
    /// The public key for the hash-lock spending path
    pub hash_lock_pubkey: &'a PublicKey,
    /// The public key for the time-lock spending path
    pub sequence_lock_pubkey: &'a PublicKey,
    /// The Bitcoin network to use (affects address format)
    pub network: Network,
}

/// Creates a Lightning-style Hash Time-Locked Contract (HTLC) transaction
///
/// This function creates a transaction that spends to a taproot address with two spending paths:
/// 1. A hash lock path requiring the correct preimage and a signature
/// 2. A time lock path allowing spending after a set time (default 2160 blocks)
///
/// # Arguments
///
/// * `params` - Parameters for creating the HTLC transaction, including:
///   - `previous_output`: The outpoint to use as the input for this transaction
///   - `sequence`: The sequence number to use for the input (used for timelocks)
///   - `value`: The amount to send in the transaction
///   - `hash`: The payment hash for the hash-lock condition
///   - `hash_lock_pubkey`: The public key for the hash-lock spending path
///   - `sequence_lock_pubkey`: The public key for the time-lock spending path
///   - `network`: The Bitcoin network to use
///   - `apply_fee`: Whether to subtract a fee from the value (using `DEFAULT_FEE_SATS`)
///   - `include_anchor`: Whether to include an ephemeral anchor output (for CPFP)
#[expect(clippy::needless_pass_by_value)]
fn create_lightning_htlc_tx(
    params: CreateLightningHtlcTxsParams<'_>,
) -> Result<Transaction, SignerError> {
    let CreateLightningHtlcTxsParams {
        previous_output,
        sequence,
        value,
        hash,
        hash_lock_pubkey,
        sequence_lock_pubkey,
        network,
        apply_fee,
        include_anchor,
    } = params;
    let script_pubkey = create_htlc_taproot_address(
        hash,
        hash_lock_pubkey,
        Sequence::from_height(LIGHTNING_HTLC_TIME_LOCK),
        sequence_lock_pubkey,
        network,
    )?;

    Ok(create_spark_tx(
        previous_output,
        sequence,
        value,
        script_pubkey,
        apply_fee,
        include_anchor,
    ))
}

/// Creates a set of Lightning-style Hash Time-Locked Contract (HTLC) refund transactions
///
/// This function generates refund transactions for different scenarios using HTLC-based
/// taproot addresses with two spending paths:
/// 1. A hash lock path requiring the correct preimage and a signature
/// 2. A time lock path allowing spending after a set timelock period
///
/// It creates three possible transactions:
/// - A CPFP (Child Pays For Parent) transaction that always includes an anchor output
/// - An optional direct transaction that spends from the direct outpoint
/// - An optional transaction that spends from the CPFP outpoint but with the direct sequence number
///
/// The CPFP refund transaction is designed for user-initiated unilateral exits. The direct
/// refund transactions are for watchtowers to broadcast on behalf of offline users in case of
/// attack. The direct transaction has a higher timelock than the CPFP refund transaction
/// to prioritize the CPFP refund path.
///
/// All transactions pay to a P2TR (Pay-to-Taproot) address derived from the provided parameters.
///
/// # Arguments
///
/// * `params` - Parameters for creating the refund transactions, including:
///   - `node_tx` - The current leaf node transaction
///   - `direct_tx` - The current optional leaf direct transaction
///   - `cpfp_sequence`: The sequence number to use for the CPFP transaction's input
///   - `direct_sequence`: The sequence number to use for direct transactions' inputs
///   - `hash`: The payment hash for the hash-lock condition
///   - `hash_lock_pubkey`: The public key for the hash-lock spending path
///   - `sequence_lock_pubkey`: The public key for the time-lock spending path
///   - `network`: The Bitcoin network to use (affects address format)
///
/// # Returns
///
/// A `RefundTransactions` struct containing:
/// - `cpfp_tx`: Always present, includes an anchor output
/// - `direct_tx`: Only present if `direct_tx` is provided
/// - `direct_from_cpfp_tx`: Alternative transaction that spends from the CPFP outpoint
///   with the direct sequence number
#[expect(clippy::needless_pass_by_value)]
pub(crate) fn create_lightning_htlc_refund_txs(
    params: CreateLightningHtlcRefundTxsParams<'_>,
) -> Result<RefundTransactions, SignerError> {
    let CreateLightningHtlcRefundTxsParams {
        node_tx,
        direct_tx,
        cpfp_sequence,
        direct_sequence,
        hash,
        hash_lock_pubkey,
        sequence_lock_pubkey,
        network,
    } = params;
    let node_value = first_output(node_tx)
        .map_err(|e| SignerError::Generic(e.to_string()))?
        .value;
    let cpfp_outpoint = OutPoint {
        txid: node_tx.compute_txid(),
        vout: 0,
    };

    let cpfp_tx = create_lightning_htlc_tx(CreateLightningHtlcTxsParams {
        previous_output: cpfp_outpoint,
        sequence: cpfp_sequence,
        value: node_value,
        hash,
        hash_lock_pubkey,
        sequence_lock_pubkey,
        network,
        apply_fee: false,
        include_anchor: true,
    })?;

    let direct_tx = direct_tx
        .map(|tx| {
            let direct_value = first_output(tx)
                .map_err(|e| SignerError::Generic(e.to_string()))?
                .value;
            let direct_outpoint = OutPoint {
                txid: tx.compute_txid(),
                vout: 0,
            };
            create_lightning_htlc_tx(CreateLightningHtlcTxsParams {
                previous_output: direct_outpoint,
                sequence: direct_sequence,
                value: direct_value,
                hash,
                hash_lock_pubkey,
                sequence_lock_pubkey,
                network,
                apply_fee: true,
                include_anchor: false,
            })
        })
        .transpose()?;

    let direct_from_cpfp_tx = Some(create_lightning_htlc_tx(CreateLightningHtlcTxsParams {
        previous_output: cpfp_outpoint,
        sequence: direct_sequence,
        value: node_value,
        hash,
        hash_lock_pubkey,
        sequence_lock_pubkey,
        network,
        apply_fee: true,
        include_anchor: false,
    })?);

    Ok(RefundTransactions {
        cpfp_tx,
        direct_tx,
        direct_from_cpfp_tx,
    })
}

/// Creates a taproot-based HTLC address with hash lock and sequence lock spending paths
///
/// This function creates a taproot address with two spending paths:
/// 1. A hash lock path that allows spending if the correct hash preimage is provided
/// 2. A sequence lock path that allows spending after a timelock has expired
///
/// # Arguments
///
/// * `hash` - The hash to use for the hash lock script
/// * `hash_lock_pubkey` - The public key that can spend using the hash lock path
/// * `sequence` - The sequence number for the timelock
/// * `sequence_lock_pubkey` - The public key that can spend after the timelock
/// * `network` - The Bitcoin network to use for the address
pub fn create_htlc_taproot_address(
    hash: &sha256::Hash,
    hash_lock_pubkey: &PublicKey,
    sequence: Sequence,
    sequence_lock_pubkey: &PublicKey,
    network: Network,
) -> Result<ScriptBuf, SignerError> {
    let secp = Secp256k1::new();
    let network: bitcoin::Network = network.into();
    let unspendable_pubkey = XOnlyPublicKey::from(
        PublicKey::from_str(UNSPENDABLE_PUBKEY).map_err(|_| SignerError::UnknownKey)?,
    );

    // Create hash lock and sequence lock scripts
    let hash_lock_script = create_hash_lock_script(hash, hash_lock_pubkey);
    let sequence_lock_script = create_sequence_lock_script(sequence, sequence_lock_pubkey);

    // Build a taproot merkle root with both scripts
    let merkle_root = TaprootBuilder::new()
        .add_leaf(1, hash_lock_script)
        .map_err(|e| SignerError::TaprootBuilderError(format!("Error adding hash lock leaf: {e}")))?
        .add_leaf(1, sequence_lock_script)
        .map_err(|e| {
            SignerError::TaprootBuilderError(format!("Error adding sequence lock leaf: {e}"))
        })?
        .finalize(&secp, unspendable_pubkey)
        .map_err(|_| SignerError::TaprootBuilderError("Error finalizing taproot tree".to_string()))?
        .merkle_root();
    let address = Address::p2tr(&secp, unspendable_pubkey, merkle_root, network);

    Ok(address.script_pubkey())
}

/// Creates a hash lock script for an HTLC transaction
///
/// This function builds a script that checks the preimage size, verifies a SHA256 hash and
/// checks a signature:
/// `SIZE 32 EQUALVERIFY SHA256 <hash> EQUALVERIFY <pubkey> CHECKSIG`
///
/// The size check is BOLT 3's: it limits the preimage to the 32 bytes a Lightning HTLC settles
/// with, so a preimage revealed on chain can also settle a Lightning HTLC with the same hash.
///
/// # Arguments
///
/// * `hash` - The hash the preimage must hash to
/// * `hash_lock_pubkey` - The public key that can spend the output if the preimage is provided
pub fn create_hash_lock_script(hash: &sha256::Hash, hash_lock_pubkey: &PublicKey) -> ScriptBuf {
    Builder::new()
        .push_opcode(OP_SIZE)
        .push_int(32)
        .push_opcode(OP_EQUALVERIFY)
        .push_opcode(OP_SHA256)
        .push_slice(hash.to_byte_array())
        .push_opcode(OP_EQUALVERIFY)
        .push_x_only_key(&hash_lock_pubkey.x_only_public_key().0)
        .push_opcode(OP_CHECKSIG)
        .into_script()
}

/// Creates a sequence lock script for an HTLC transaction
///
/// This function builds a script that verifies a timelock and checks a signature:
/// `<sequence> CSV DROP <pubkey> CHECKSIG`
///
/// # Arguments
///
/// * `sequence` - The sequence number for the timelock
/// * `sequence_lock_pubkey` - The public key that can spend after the timelock expires
pub fn create_sequence_lock_script(
    sequence: Sequence,
    sequence_lock_pubkey: &PublicKey,
) -> ScriptBuf {
    Builder::new()
        .push_int(i64::from(sequence.to_consensus_u32()))
        .push_opcode(OP_CSV)
        .push_opcode(OP_DROP)
        .push_x_only_key(&sequence_lock_pubkey.x_only_public_key().0)
        .push_opcode(OP_CHECKSIG)
        .into_script()
}

#[cfg(test)]
mod tests {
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
    const HASH_LOCK_PUBKEY: &str =
        "0247997a5c32ccf934257a675c306bf6ec37019358240156628af62baad7066a83";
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
}
