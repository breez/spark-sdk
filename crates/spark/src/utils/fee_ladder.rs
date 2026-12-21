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
mod tests {
    use bitcoin::{Txid, hashes::Hash};
    use macros::test_all;

    use super::*;

    #[cfg(feature = "browser-tests")]
    wasm_bindgen_test::wasm_bindgen_test_configure!(run_in_browser);

    fn p2tr_script() -> ScriptBuf {
        let mut bytes = vec![0x51, 0x20];
        bytes.extend_from_slice(&[7u8; 32]);
        ScriptBuf::from_bytes(bytes)
    }

    fn dust() -> u64 {
        p2tr_script().minimal_non_dust().to_sat()
    }

    fn fees(value: u64, vsize: u64) -> Vec<u64> {
        ladder_fees(value, vsize, &p2tr_script())
    }

    /// A refund without an anchor: one output paying `value` to the receiver.
    #[expect(clippy::decimal_bitwise_operands)]
    fn anchorless_refund(value: u64) -> Transaction {
        Transaction {
            version: Version::non_standard(3),
            lock_time: LockTime::ZERO,
            input: vec![TxIn {
                previous_output: OutPoint {
                    txid: Txid::from_byte_array([1; 32]),
                    vout: 0,
                },
                sequence: Sequence(1 << 30 | 1900),
                ..Default::default()
            }],
            output: vec![TxOut {
                value: Amount::from_sat(value),
                script_pubkey: p2tr_script(),
            }],
        }
    }

    /// Bounds each step from both sides. Below: the operators' 1.25x minimum.
    /// Above: the even step that reaches the top in `LADDER_MAX_RUNGS`, or 1.25x
    /// when that is smaller, rounded up to a whole sat. The top rung may sit up
    /// to one more minimum step above the rung before it.
    #[expect(
        clippy::cast_precision_loss,
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss
    )]
    fn assert_valid_ladder(fees: &[u64], value: u64, vsize: u64) {
        assert!(!fees.is_empty() && fees.len() <= LADDER_MAX_RUNGS);
        assert!(fees[0] >= vsize);
        let top = value - dust();
        assert_eq!(*fees.last().unwrap(), top);
        let even_step = (top as f64 / fees[0] as f64).powf(1.0 / (LADDER_MAX_RUNGS - 1) as f64);
        let step = even_step.max(1.25);
        let largest_next =
            |prev: u64| ((prev as f64 * step).ceil() as u64).max((prev * 125).div_ceil(100));
        for (i, pair) in fees.windows(2).enumerate() {
            assert!(
                pair[1] * 100 >= pair[0] * 125,
                "{} after {} is below the minimum step",
                pair[1],
                pair[0]
            );
            let limit = if i + 2 == fees.len() {
                (largest_next(pair[0]) + 1) * 125 / 100 + 1
            } else {
                largest_next(pair[0])
            };
            assert!(
                pair[1] <= limit,
                "{} after {} is above the step of {step}",
                pair[1],
                pair[0]
            );
        }
    }

    #[test]
    fn a_ladder_runs_from_the_relay_floor_to_dust() {
        for value in [1_000, 5_000, 38_000, 100_000, 1_000_000, 100_000_000] {
            assert_valid_ladder(&fees(value, 222), value, 222);
        }
    }

    #[test]
    fn a_large_output_still_reaches_dust_within_the_rung_limit() {
        let value = 21_000_000 * 100_000_000;
        let ladder = fees(value, 222);
        assert_eq!(ladder.len(), LADDER_MAX_RUNGS);
        assert_valid_ladder(&ladder, value, 222);
    }

    #[test]
    fn a_small_output_gets_fewer_rungs() {
        let ladder = fees(5_000, 222);
        assert!(ladder.len() < LADDER_MAX_RUNGS);
        assert_valid_ladder(&ladder, 5_000, 222);
    }

    #[test]
    fn an_output_just_above_the_floor_gets_only_the_top_rung() {
        assert_eq!(fees(600, 222), vec![270]);
    }

    /// A rung exactly at the largest fee the top is still a valid step above is
    /// kept, and so is a floor there.
    #[test]
    fn a_rung_may_sit_exactly_one_minimum_step_below_the_top() {
        assert_eq!(fees(608, 222), vec![222, 278]);
        assert_eq!(fees(678, 222), vec![222, 278, 348]);
    }

    /// Above 2^53 sats an f64 cannot hold every fee, so the scaled step can round
    /// below 1.25x. The integer minimum still holds.
    #[test]
    fn the_minimum_step_holds_where_f64_loses_precision() {
        let vsize = (1 << 54) + 1;
        let value = 2 * vsize + dust();
        assert_valid_ladder(&fees(value, vsize), value, vsize);
    }

    #[test]
    fn an_output_that_cannot_fund_the_floor_gets_no_ladder() {
        assert!(fees(551, 222).is_empty());
        assert!(fees(300, 222).is_empty());
        assert!(fees(10_000, 0).is_empty());
        assert_eq!(fees(552, 222), vec![222]);
    }

    #[test]
    fn a_refund_rung_spends_the_refund_and_pays_the_same_script() {
        let refund = anchorless_refund(10_000);
        let rung = refund_rung_tx(&refund, 9_000);
        assert_eq!(rung.version, Version::non_standard(3));
        assert_eq!(rung.lock_time, LockTime::ZERO);
        assert_eq!(rung.input.len(), 1);
        assert_eq!(rung.input[0].previous_output.txid, refund.compute_txid());
        assert_eq!(rung.input[0].previous_output.vout, 0);
        assert_eq!(rung.input[0].sequence, Sequence(0xffff_fffd));
        assert_eq!(rung.output.len(), 1);
        assert_eq!(rung.output[0].script_pubkey, refund.output[0].script_pubkey);
        assert_eq!(rung.output[0].value, Amount::from_sat(9_000));
    }

    #[test]
    fn a_refund_ladder_prices_the_refund_and_the_rung() {
        // One key-path input and one P2TR output: 10.5 + 57.5 + 43 vbytes.
        let refund = anchorless_refund(100_000);
        assert_eq!(signed_key_path_vsize(&refund), 111);
        assert_eq!(
            signed_key_path_vsize(&refund_rung_tx(&refund, 100_000)),
            111
        );
        let ladder = refund_ladder_fees(&refund);
        assert_valid_ladder(&ladder, 100_000, 222);
        assert_eq!(ladder[0], 222);
    }

    #[test]
    fn direct_node_ladder_rungs_copy_the_direct_tx_and_vary_only_the_value() {
        let direct = anchorless_refund(50_000);
        let script = p2tr_script();
        let rungs = direct_node_ladder_txs(&direct, &script, 50_000);
        assert!(!rungs.is_empty());
        for rung in &rungs {
            assert_eq!(rung.version, direct.version);
            assert_eq!(rung.lock_time, LockTime::ZERO);
            assert_eq!(rung.input.len(), 1);
            assert_eq!(
                rung.input[0].previous_output,
                direct.input[0].previous_output
            );
            assert_eq!(rung.input[0].sequence, direct.input[0].sequence);
            assert_eq!(rung.output.len(), 1);
            assert_eq!(rung.output[0].script_pubkey, script);
        }
        let fees: Vec<u64> = rungs
            .iter()
            .map(|rung| 50_000 - rung.output[0].value.to_sat())
            .collect();
        assert_valid_ladder(&fees, 50_000, signed_key_path_vsize(&rungs[0]));
    }

    /// Runs on wasm too, whose `f64::powf` is not the host's libm, so a step
    /// rounded differently there shows up as a different rung.
    #[test_all]
    fn ladders_have_fixed_rungs() {
        for (value, expected) in [
            (
                5_000,
                vec![
                    222, 278, 348, 435, 544, 680, 850, 1063, 1329, 1662, 2078, 2598, 3248, 4670,
                ],
            ),
            (
                100_000,
                vec![
                    222, 290, 379, 495, 646, 843, 1100, 1435, 1872, 2442, 3185, 4154, 5418, 7066,
                    9215, 12_018, 15_673, 20_440, 26_656, 34_763, 45_335, 59_122, 77_102, 99_670,
                ],
            ),
            (
                21_000_000 * 100_000_000,
                vec![
                    222,
                    814,
                    2984,
                    10_939,
                    40_101,
                    147_003,
                    538_883,
                    1_975_435,
                    7_241_539,
                    26_545_993,
                    97_312_152,
                    356_726_340,
                    1_307_685_412,
                    4_793_705_833,
                    17_572_739_895,
                    64_418_051_121,
                    236_143_329_669,
                    865_652_890_402,
                    3_173_305_499_298,
                    11_632_685_460_332,
                    42_643_032_966_396,
                    156_320_590_526_930,
                    573_039_141_984_681,
                    2_099_999_999_999_670,
                ],
            ),
        ] {
            assert_eq!(fees(value, 222), expected, "value {value}");
        }
    }

    #[test]
    fn ladder_rungs_are_fixed_transactions() {
        use crate::utils::tx_test_fixtures::{assert_tx_bytes, leaf_script};

        let refund = anchorless_refund(100_000);
        assert_tx_bytes("refund_ladder_rung", &refund_rung_tx(&refund, 99_778));
        let rungs = direct_node_ladder_txs(&refund, &leaf_script(), 100_000);
        assert_tx_bytes("direct_node_ladder_first_rung", &rungs[0]);
        assert_tx_bytes("direct_node_ladder_last_rung", rungs.last().unwrap());
    }

    /// The bounds on outputs from dust to the whole supply, on wasm too.
    #[test_all]
    fn ladders_stay_in_bounds_across_magnitudes() {
        for vsize in [1, 111, 222, 1_000, 100_000] {
            let mut headroom = 0;
            while headroom <= Amount::MAX_MONEY.to_sat() {
                let value = vsize + dust() + headroom;
                assert_valid_ladder(&fees(value, vsize), value, vsize);
                headroom = headroom * 5 / 4 + 1;
            }
        }
    }

    #[cfg(not(all(target_family = "wasm", target_os = "unknown")))]
    mod properties {
        use proptest::prelude::*;

        use super::*;

        proptest! {
            #[test]
            fn a_ladder_exists_exactly_when_the_output_funds_the_floor_above_dust(
                (vsize, value) in prop_oneof![0u64..=1_000, 0u64..=1 << 40].prop_flat_map(|vsize| {
                    let edge = vsize + dust();
                    let value = prop_oneof![
                        (-2i64..=2).prop_map(move |d| edge.saturating_add_signed(d)),
                        0u64..=10_000,
                        0..=Amount::MAX_MONEY.to_sat(),
                    ];
                    (Just(vsize), value)
                }),
            ) {
                let ladder = fees(value, vsize);
                if vsize > 0 && value >= vsize + dust() {
                    assert_valid_ladder(&ladder, value, vsize);
                } else {
                    prop_assert!(ladder.is_empty(), "{ladder:?}");
                }
            }
        }
    }
}
