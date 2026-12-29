//! Fee ladders: the same exit transaction pre-signed at increasing fees
//! ("rungs"), so the watchtower can pick the fee the mempool needs at broadcast
//! time. The operators validate every ladder against the bounds below.

use bitcoin::{
    Amount, FeeRate, OutPoint, Script, ScriptBuf, Sequence, Transaction, TxIn, TxOut, Witness,
    absolute::LockTime, secp256k1::constants::SCHNORR_SIGNATURE_SIZE, transaction::Version,
};

/// The rung table the operators validate ladders against.
pub const LADDER_RUNG_TABLE_VERSION: u32 = 1;

pub const LADDER_MAX_RUNGS: usize = 24;

/// Each fee must be at least 1.25 times the previous one, compared as
/// `fee[i] * 100 >= fee[i - 1] * 125`.
const MIN_STEP_NUMERATOR: u64 = 125;
const MIN_STEP_DENOMINATOR: u64 = 100;

/// The fees of a ladder spending `value` sats into `script_pubkey`, cheapest
/// first. `vsize` is what each rung pays for: the refund plus the rung for a
/// refund ladder, the rung alone for a direct node ladder. The operators state
/// their bounds in vsize, so the fees are computed on it rather than on weight,
/// which rounds a refund and its rung together.
///
/// The lowest fee is the minimum relay fee. The highest spends the output down
/// to dust, so outbidding the ladder costs more than the output is worth. The
/// step is 1.25x, raised when needed to reach the top within the rung limit.
/// Empty when `value` cannot fund even the lowest fee.
#[must_use]
pub fn ladder_fees(value: u64, vsize: u64, script_pubkey: &Script) -> Vec<u64> {
    let Some(floor) = FeeRate::BROADCAST_MIN.fee_vb(vsize).map(Amount::to_sat) else {
        return Vec::new();
    };
    let Some(ceiling) = value.checked_sub(script_pubkey.minimal_non_dust().to_sat()) else {
        return Vec::new();
    };
    if vsize == 0 || ceiling < floor {
        return Vec::new();
    }

    // The largest fee the ceiling is still a valid step above.
    let max_below_ceiling = ceiling.saturating_mul(MIN_STEP_DENOMINATOR) / MIN_STEP_NUMERATOR;
    if floor > max_below_ceiling {
        return vec![ceiling];
    }

    #[allow(clippy::cast_precision_loss)]
    let auto_step = (ceiling as f64 / floor as f64).powf(1.0 / (LADDER_MAX_RUNGS - 1) as f64);
    #[expect(clippy::cast_precision_loss)]
    let step = auto_step.max(MIN_STEP_NUMERATOR as f64 / MIN_STEP_DENOMINATOR as f64);

    let mut fees = vec![floor];
    let mut prev = floor;
    while fees.len() < LADDER_MAX_RUNGS - 1 {
        #[allow(clippy::cast_precision_loss, clippy::cast_possible_truncation)]
        #[allow(clippy::cast_sign_loss)]
        let scaled = (prev as f64 * step).ceil() as u64;
        let next = scaled.max(min_next_fee(prev));
        if next > max_below_ceiling {
            break;
        }
        fees.push(next);
        prev = next;
    }
    fees.push(ceiling);
    fees
}

/// The smallest fee that is a valid step above `prev`.
fn min_next_fee(prev: u64) -> u64 {
    prev.saturating_mul(MIN_STEP_NUMERATOR)
        .div_ceil(MIN_STEP_DENOMINATOR)
        .max(prev.saturating_add(1))
}

/// A refund ladder rung: spends the refund's output and pays `output_value` back
/// to the same script. The rest of the refund's value is the fee for both.
#[must_use]
pub fn refund_rung_tx(refund_tx: &Transaction, output_value: u64) -> Transaction {
    let script_pubkey = refund_tx
        .output
        .first()
        .map(|out| out.script_pubkey.clone())
        .unwrap_or_default();
    Transaction {
        version: Version::non_standard(3),
        lock_time: LockTime::ZERO,
        input: vec![TxIn {
            previous_output: OutPoint {
                txid: refund_tx.compute_txid(),
                vout: 0,
            },
            // Leaves the relative timelock off, so the rung can go out as soon
            // as its refund does.
            sequence: Sequence::ENABLE_RBF_NO_LOCKTIME,
            ..Default::default()
        }],
        output: vec![TxOut {
            value: Amount::from_sat(output_value),
            script_pubkey,
        }],
    }
}

/// A direct node ladder rung: the direct node tx's input and sequence, paying
/// `output_value` to `script_pubkey` (the leaf's verifying key). Operators
/// rebuild it from the direct node tx and compare it byte for byte, so only the
/// value may differ between rungs.
#[must_use]
pub fn direct_node_ladder_rung_tx(
    direct_node_tx: &Transaction,
    script_pubkey: ScriptBuf,
    output_value: u64,
) -> Transaction {
    Transaction {
        version: direct_node_tx.version,
        lock_time: LockTime::ZERO,
        input: direct_node_tx
            .input
            .iter()
            .take(1)
            .map(|input| TxIn {
                previous_output: input.previous_output,
                sequence: input.sequence,
                ..Default::default()
            })
            .collect(),
        output: vec![TxOut {
            value: Amount::from_sat(output_value),
            script_pubkey,
        }],
    }
}

/// The vsize of `tx` once its single input carries a key-path signature, which
/// is the size the operators price the relay floor against.
#[must_use]
pub fn signed_key_path_vsize(tx: &Transaction) -> u64 {
    let mut signed = tx.clone();
    for input in &mut signed.input {
        input.witness = Witness::from_slice(&[[0u8; SCHNORR_SIGNATURE_SIZE]]);
    }
    signed.vsize() as u64
}

/// The fees of a refund ladder for `refund_tx`: each rung pays for the refund
/// and itself, which are the same size.
#[must_use]
pub fn refund_ladder_fees(refund_tx: &Transaction) -> Vec<u64> {
    let Some(output) = refund_tx.output.first() else {
        return Vec::new();
    };
    let value = output.value.to_sat();
    let rung_vsize = signed_key_path_vsize(&refund_rung_tx(refund_tx, value));
    ladder_fees(value, rung_vsize.saturating_mul(2), &output.script_pubkey)
}

/// The rungs of a direct node ladder for `direct_node_tx`, cheapest first, spending
/// a parent output of `parent_value` sats. Empty when the output is too small
/// to fund one.
#[must_use]
pub fn direct_node_ladder_txs(
    direct_node_tx: &Transaction,
    script_pubkey: &ScriptBuf,
    parent_value: u64,
) -> Vec<Transaction> {
    let probe = direct_node_ladder_rung_tx(direct_node_tx, script_pubkey.clone(), parent_value);
    ladder_fees(parent_value, signed_key_path_vsize(&probe), script_pubkey)
        .into_iter()
        .map(|fee| {
            direct_node_ladder_rung_tx(
                direct_node_tx,
                script_pubkey.clone(),
                parent_value.saturating_sub(fee),
            )
        })
        .collect()
}

#[cfg(test)]
mod tests;
