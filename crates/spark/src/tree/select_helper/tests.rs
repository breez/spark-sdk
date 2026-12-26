use std::collections::BTreeMap;

use proptest::prelude::*;
use rand::{Rng, SeedableRng, rngs::StdRng};
use serde::{Deserialize, Serialize};

use super::*;

#[derive(Clone, Debug, PartialEq, Eq)]
/// A leaf whose id is its index in the input.
struct Leaf {
    id: usize,
    value: u64,
}

impl LeafLike for Leaf {
    type Id = usize;
    fn leaf_id(&self) -> &usize {
        &self.id
    }
    fn leaf_value(&self) -> u64 {
        self.value
    }
}

fn leaves(values: &[u64]) -> Vec<Leaf> {
    values
        .iter()
        .enumerate()
        .map(|(id, value)| Leaf { id, value: *value })
        .collect()
}

fn values(leaves: &[Leaf]) -> Vec<u64> {
    leaves.iter().map(|l| l.value).collect()
}

fn sum(leaves: &[Leaf]) -> u64 {
    leaves.iter().map(|l| l.value).sum()
}

fn amount_and_fee(amount_sats: u64, fee_sats: Option<u64>) -> TargetAmounts {
    TargetAmounts::new_amount_and_fee(amount_sats, fee_sats)
}

/// The selected values, amount first, or the error.
fn select_values(
    leaves: &[Leaf],
    target: &TargetAmounts,
) -> Result<(Vec<u64>, Option<Vec<u64>>), TreeServiceError> {
    select_leaves_by_target_amounts(leaves, Some(target)).map(|t| {
        (
            values(&t.amount_leaves),
            t.fee_leaves.as_deref().map(values),
        )
    })
}

fn assert_distinct_and_from(selected: &[Leaf], input: &[Leaf]) {
    let mut seen = std::collections::BTreeSet::new();
    for leaf in selected {
        assert!(seen.insert(&leaf.id), "{} selected twice", leaf.id);
        assert!(input.contains(leaf), "{} is not an input leaf", leaf.id);
    }
}

fn counts(values: impl IntoIterator<Item = u64>) -> BTreeMap<u64, usize> {
    let mut counts = BTreeMap::new();
    for v in values {
        *counts.entry(v).or_default() += 1;
    }
    counts
}

#[test]
fn no_target_selects_every_leaf() {
    let input = leaves(&[5, 1, 3]);
    let selected = select_leaves_by_target_amounts(&input, None).unwrap();
    assert_eq!(selected.amount_leaves, input);
    assert!(selected.fee_leaves.is_none());
}

#[test]
fn exact_amount_cases() {
    // Leaves, amount, and the selected values or none when no exact match exists.
    type ExactCase<'a> = (&'a [u64], u64, Option<&'a [u64]>);
    let cases: &[ExactCase] = &[
        // A single leaf of the amount wins over a combination listed first.
        (&[3, 2, 5], 5, Some(&[5])),
        // Greedy takes the largest leaf that still fits.
        (&[1, 8, 2, 4], 7, Some(&[4, 2, 1])),
        (
            &[16384, 8192, 4096, 2048, 1024, 512],
            12288,
            Some(&[8192, 4096]),
        ),
        // Greedy on every leaf takes 6 and misses; the power-of-two pass finds 4 + 4.
        (&[6, 4, 4], 8, Some(&[4, 4])),
        // Every leaf is a power of two, so there is no second pass.
        (&[8, 8], 4, None),
        // A combination exists (5 + 5), but neither pass finds it.
        (&[6, 5, 5], 10, None),
        (&[8192, 4096, 2048], 10000, None),
        (&[1024], 1024, Some(&[1024])),
    ];
    for (input, amount, expected) in cases {
        let input = leaves(input);
        let got = select_leaves_by_exact_amount(&input, *amount).unwrap();
        assert_eq!(
            got.as_deref().map(values),
            expected.map(<[u64]>::to_vec),
            "leaves {input:?}, amount {amount}"
        );
    }
}

#[test]
fn exact_amount_errors() {
    let input = leaves(&[4, 2]);
    assert!(matches!(
        select_leaves_by_exact_amount(&input, 0),
        Err(TreeServiceError::InvalidAmount)
    ));
    assert!(matches!(
        select_leaves_by_exact_amount(&input, 7),
        Err(TreeServiceError::InsufficientFunds)
    ));
    assert!(matches!(
        select_leaves_by_exact_amount::<Leaf>(&[], 1),
        Err(TreeServiceError::InsufficientFunds)
    ));
    assert!(matches!(
        select_values(&leaves(&[8, 8]), &amount_and_fee(4, None)),
        Err(TreeServiceError::UnselectableAmount)
    ));
}

#[test]
fn fee_is_selected_from_the_leaves_the_amount_left() {
    let input = leaves(&[4, 2, 1, 1]);
    let (amount, fee) = select_values(&input, &amount_and_fee(4, Some(2))).unwrap();
    assert_eq!(amount, vec![4]);
    assert_eq!(fee, Some(vec![2]));

    // Two leaves of the same value: the fee takes the one the amount did not.
    let input = leaves(&[4, 4]);
    let selected =
        select_leaves_by_target_amounts(&input, Some(&amount_and_fee(4, Some(4)))).unwrap();
    assert_eq!(selected.amount_leaves, vec![input[0].clone()]);
    assert_eq!(selected.fee_leaves, Some(vec![input[1].clone()]));

    // The amount takes the only leaf the fee could have used.
    assert!(matches!(
        select_values(&leaves(&[4, 3]), &amount_and_fee(4, Some(4))),
        Err(TreeServiceError::InsufficientFunds)
    ));
    assert!(matches!(
        select_values(&leaves(&[4, 4]), &amount_and_fee(4, Some(2))),
        Err(TreeServiceError::UnselectableAmount)
    ));
}

#[test]
fn zero_fee_fails_selection() {
    assert!(matches!(
        select_values(&leaves(&[4, 2]), &amount_and_fee(4, Some(0))),
        Err(TreeServiceError::InvalidAmount)
    ));
}

#[test]
fn equal_denominations_are_taken_in_swap_remove_order() {
    let input = leaves(&[4, 4, 4]);
    let selected = select_leaves_by_target_amounts(
        &input,
        Some(&TargetAmounts::new_exact_denominations(vec![4, 4])),
    )
    .unwrap();
    let ids: Vec<usize> = selected.amount_leaves.iter().map(|l| l.id).collect();
    assert_eq!(ids, vec![0, 2]);
}

#[test]
fn exact_denominations_cases() {
    let input = leaves(&[4, 2, 4, 1]);
    let pick = |denominations: &[u64]| {
        select_values(
            &input,
            &TargetAmounts::new_exact_denominations(denominations.to_vec()),
        )
        .map(|(amount, fee)| {
            assert!(fee.is_none());
            amount
        })
    };
    assert_eq!(pick(&[4, 4, 1]).unwrap(), vec![4, 4, 1]);
    assert_eq!(pick(&[]).unwrap(), Vec::<u64>::new());
    assert!(matches!(
        pick(&[4, 4, 4]),
        Err(TreeServiceError::UnselectableAmount)
    ));
    assert!(matches!(
        pick(&[3]),
        Err(TreeServiceError::UnselectableAmount)
    ));
}

#[test]
fn minimum_amount_takes_leaves_in_input_order() {
    let input = leaves(&[1, 8, 2, 4]);
    let pick = |target| select_leaves_by_minimum_amount(&input, target);
    assert_eq!(pick(1).unwrap().as_deref().map(values), Some(vec![1]));
    assert_eq!(pick(5).unwrap().as_deref().map(values), Some(vec![1, 8]));
    assert_eq!(
        pick(15).unwrap().as_deref().map(values),
        Some(vec![1, 8, 2, 4])
    );
    assert!(matches!(pick(0), Err(TreeServiceError::InvalidAmount)));
    assert!(matches!(pick(16), Err(TreeServiceError::InsufficientFunds)));
}

/// Leaf values: mostly powers of two, as the operators issue them, with some
/// other values (from swaps and deposits) and repeats.
fn leaf_values(max_len: usize) -> impl Strategy<Value = Vec<u64>> {
    let value = prop_oneof![
        3 => (0u32..14).prop_map(|e| 1u64 << e),
        1 => 1u64..10_000,
    ];
    prop::collection::vec(value, 0..=max_len)
}

/// Leaves with an amount and a fee. Most amounts and fees are the sums of two
/// disjoint sets of power-of-two leaves, mixed in with other leaves, so that most
/// cases have an exact selection. The rest are random.
fn leaves_amount_and_fee() -> impl Strategy<Value = (Vec<u64>, u64, Option<u64>)> {
    let powers = || prop::collection::vec((0u32..14).prop_map(|e| 1u64 << e), 1..8);
    (
        powers(),
        powers(),
        leaf_values(12),
        prop::option::of(prop::bool::weighted(0.8)),
        prop::bool::weighted(0.8),
        any::<u32>(),
    )
        .prop_flat_map(|(amount_leaves, fee_leaves, filler, fee, exact, random)| {
            let amount_sum: u64 = amount_leaves.iter().sum();
            let fee_sum: u64 = fee_leaves.iter().sum();
            let values: Vec<u64> = amount_leaves
                .into_iter()
                .chain(fee_leaves)
                .chain(filler)
                .collect();
            let total: u64 = values.iter().sum();
            let random = u64::from(random);
            let amount = if exact {
                amount_sum
            } else {
                1 + random % total
            };
            let fee = fee.map(|exact| {
                if exact {
                    fee_sum
                } else {
                    random % (total / 4 + 1)
                }
            });
            (Just(values).prop_shuffle(), Just(amount), Just(fee))
        })
}

/// Whether some subset of `values` sums to `target`, by trying every subset.
fn subset_sums_to(values: &[u64], target: u64) -> bool {
    (0u32..1 << values.len()).any(|mask| {
        values
            .iter()
            .enumerate()
            .filter(|(i, _)| mask & (1 << i) != 0)
            .map(|(_, v)| *v)
            .sum::<u64>()
            == target
    })
}

proptest! {
    #[test]
    fn exact_amount_sums_to_the_amount(input in leaf_values(24), amount in 1u64..40_000) {
        let input = leaves(&input);
        match select_leaves_by_exact_amount(&input, amount) {
            Ok(Some(selected)) => {
                prop_assert_eq!(sum(&selected), amount);
                assert_distinct_and_from(&selected, &input);
            }
            Ok(None) => prop_assert!(sum(&input) >= amount),
            Err(TreeServiceError::InsufficientFunds) => prop_assert!(sum(&input) < amount),
            Err(e) => prop_assert!(false, "unexpected error {e:?}"),
        }
    }

    #[test]
    fn power_of_two_leaves_always_make_a_reachable_amount(
        exponents in prop::collection::vec(0u32..8, 0..=12),
        amount in 1u64..1_024,
    ) {
        let values: Vec<u64> = exponents.iter().map(|e| 1u64 << e).collect();
        let found = matches!(
            select_leaves_by_exact_amount(&leaves(&values), amount),
            Ok(Some(_))
        );
        prop_assert_eq!(found, subset_sums_to(&values, amount));
    }

    #[test]
    fn amount_and_fee_leaves_are_disjoint_and_exact(
        (input, amount, fee) in leaves_amount_and_fee(),
    ) {
        let input = leaves(&input);
        if let Ok(selected) =
            select_leaves_by_target_amounts(&input, Some(&amount_and_fee(amount, fee)))
        {
            prop_assert_eq!(sum(&selected.amount_leaves), amount);
            let fee_leaves = selected.fee_leaves.clone().unwrap_or_default();
            prop_assert_eq!(sum(&fee_leaves), fee.unwrap_or(0));
            prop_assert_eq!(selected.fee_leaves.is_some(), fee.is_some());
            let all: Vec<Leaf> = selected.amount_leaves.into_iter().chain(fee_leaves).collect();
            assert_distinct_and_from(&all, &input);
        }
    }

    /// The wallet selects again from the leaves it reserved, to split them into
    /// amount and fee, so that selection has to succeed too.
    #[test]
    fn reserved_leaves_select_again((input, amount, fee) in leaves_amount_and_fee()) {
        let target = amount_and_fee(amount, fee);
        if let Ok(selected) = select_leaves_by_target_amounts(&leaves(&input), Some(&target)) {
            let reserved: Vec<Leaf> = selected
                .amount_leaves
                .into_iter()
                .chain(selected.fee_leaves.unwrap_or_default())
                .collect();
            let again = select_leaves_by_target_amounts(&reserved, Some(&target));
            prop_assert!(again.is_ok(), "reserved {:?}", values(&reserved));
        }
    }

    /// Stores return candidates in different orders, and must still pick the
    /// same values.
    #[test]
    fn selected_values_do_not_depend_on_leaf_order(
        ((input, amount, fee), shuffled) in leaves_amount_and_fee()
            .prop_flat_map(|c| { let v = c.0.clone(); (Just(c), Just(v).prop_shuffle()) }),
    ) {
        let target = amount_and_fee(amount, fee);
        let sorted = |r: Result<(Vec<u64>, Option<Vec<u64>>), TreeServiceError>| {
            r.ok().map(|(mut a, f)| {
                a.sort_unstable();
                (a, f.map(|mut f| { f.sort_unstable(); f }))
            })
        };
        prop_assert_eq!(
            sorted(select_values(&leaves(&input), &target)),
            sorted(select_values(&leaves(&shuffled), &target))
        );
    }

    #[test]
    fn exact_denominations_match_when_the_leaves_hold_them(
        input in leaf_values(16),
        denominations in prop::collection::vec((0u32..6).prop_map(|e| 1u64 << e), 0..6),
    ) {
        let input = leaves(&input);
        let held = counts(values(&input));
        let wanted = counts(denominations.iter().copied());
        let available = wanted.iter().all(|(v, n)| held.get(v).is_some_and(|h| h >= n));
        let target = TargetAmounts::new_exact_denominations(denominations.clone());
        match select_leaves_by_target_amounts(&input, Some(&target)) {
            Ok(selected) => {
                prop_assert!(available);
                prop_assert_eq!(values(&selected.amount_leaves), denominations);
                assert_distinct_and_from(&selected.amount_leaves, &input);
            }
            Err(_) => prop_assert!(!available),
        }
    }

    #[test]
    fn minimum_amount_is_the_shortest_prefix(input in leaf_values(24), target in 1u64..40_000) {
        let input = leaves(&input);
        match select_leaves_by_minimum_amount(&input, target) {
            Ok(Some(selected)) => {
                prop_assert!(sum(&selected) >= target);
                prop_assert_eq!(&selected[..], &input[..selected.len()]);
                prop_assert!(sum(&selected[..selected.len() - 1]) < target);
            }
            Ok(None) => prop_assert!(false, "no selection with enough funds"),
            Err(TreeServiceError::InsufficientFunds) => prop_assert!(sum(&input) < target),
            Err(e) => prop_assert!(false, "unexpected error {e:?}"),
        }
    }
}

// The JavaScript tree stores carry their own copy of this selection. The test in
// `crates/breez-sdk/wasm/js/tests/leaf-selection.test.cjs` runs each copy on the
// cases in this file and expects the results recorded here.
const VECTORS_PATH: &str = "src/tree/select_helper/vectors.json";
const UPDATE_VECTORS_VAR: &str = "UPDATE_LEAF_SELECTION_VECTORS";

#[derive(Debug, PartialEq, Serialize, Deserialize)]
struct Vectors {
    cases: Vec<Case>,
}

/// Leaves are given by value, and selections by leaf index.
#[derive(Debug, PartialEq, Serialize, Deserialize)]
struct Case {
    name: String,
    leaves: Vec<u64>,
    target: Option<Target>,
    /// The exact selection, amount leaves first, or none when it fails.
    exact: Option<Vec<usize>>,
    /// The minimum-amount selection for the target's total, or none when it fails.
    minimum: Option<Vec<usize>>,
}

/// `TargetAmounts` as the JavaScript stores receive it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "camelCase")]
enum Target {
    #[serde(rename_all = "camelCase")]
    AmountAndFee {
        amount_sats: u64,
        fee_sats: Option<u64>,
    },
    ExactDenominations {
        denominations: Vec<u64>,
    },
}

impl From<&Target> for TargetAmounts {
    fn from(target: &Target) -> Self {
        match target {
            Target::AmountAndFee {
                amount_sats,
                fee_sats,
            } => TargetAmounts::new_amount_and_fee(*amount_sats, *fee_sats),
            Target::ExactDenominations { denominations } => {
                TargetAmounts::new_exact_denominations(denominations.clone())
            }
        }
    }
}

fn indexes(selected: impl IntoIterator<Item = Leaf>) -> Vec<usize> {
    selected.into_iter().map(|l| l.id).collect()
}

fn run_case(name: String, values: Vec<u64>, target: Option<Target>) -> Case {
    let leaves = leaves(&values);
    let amounts = target.as_ref().map(TargetAmounts::from);
    let exact = select_leaves_by_target_amounts(&leaves, amounts.as_ref())
        .ok()
        .map(|t| {
            indexes(
                t.amount_leaves
                    .into_iter()
                    .chain(t.fee_leaves.unwrap_or_default()),
            )
        });
    let total = amounts.as_ref().map_or(0, TargetAmounts::total_sats);
    let minimum = select_leaves_by_minimum_amount(&leaves, total)
        .ok()
        .flatten()
        .map(indexes);
    Case {
        name,
        leaves: values,
        target,
        exact,
        minimum,
    }
}

#[allow(clippy::too_many_lines)]
fn generate_vectors() -> Vectors {
    let amount = |amount_sats, fee_sats| {
        Some(Target::AmountAndFee {
            amount_sats,
            fee_sats,
        })
    };
    let fixed: Vec<(&str, &[u64], Option<Target>)> = vec![
        ("no target", &[5, 1, 3], None),
        ("single leaf of the amount", &[3, 2, 5], amount(5, None)),
        ("greedy, largest first", &[1, 8, 2, 4], amount(7, None)),
        ("power-of-two pass", &[6, 4, 4], amount(8, None)),
        ("no exact match", &[6, 5, 5], amount(10, None)),
        ("insufficient funds", &[4, 2], amount(7, None)),
        ("zero amount", &[4, 2], amount(0, None)),
        (
            "fee from the remaining leaves",
            &[4, 2, 1, 1],
            amount(4, Some(2)),
        ),
        (
            "fee takes the other equal leaf",
            &[4, 4],
            amount(4, Some(4)),
        ),
        ("fee unselectable", &[4, 4], amount(4, Some(2))),
        ("zero fee", &[4, 2], amount(4, Some(0))),
        (
            "denominations",
            &[4, 2, 4, 1],
            Some(Target::ExactDenominations {
                denominations: vec![4, 4, 1],
            }),
        ),
        (
            "missing denomination",
            &[4, 2, 4, 1],
            Some(Target::ExactDenominations {
                denominations: vec![4, 4, 4],
            }),
        ),
        (
            "equal denominations in swap-remove order",
            &[4, 4, 4],
            Some(Target::ExactDenominations {
                denominations: vec![4, 4],
            }),
        ),
        (
            "no denominations",
            &[4, 2],
            Some(Target::ExactDenominations {
                denominations: vec![],
            }),
        ),
        // 6_442_450_944 (3 * 2^31) is not a power of two, but its low 32 bits are,
        // so the power-of-two pass must leave it out.
        (
            "large leaf left out of the power-of-two pass",
            &[6_442_450_944, 4_294_967_296, 4_294_967_296],
            amount(8_589_934_592, None),
        ),
        (
            "large leaf kept out of a power-of-two match",
            &[8_589_934_591, 6_442_450_944, 2_147_483_648, 2_147_483_648],
            amount(8_589_934_592, None),
        ),
        ("empty wallet", &[], amount(1, None)),
    ];
    let mut cases: Vec<Case> = fixed
        .into_iter()
        .map(|(name, values, target)| run_case(name.to_string(), values.to_vec(), target))
        .collect();

    let mut rng = StdRng::seed_from_u64(0x1eaf);
    for i in 0..300 {
        let n = rng.gen_range(0..=16);
        let values: Vec<u64> = (0..n)
            .map(|_| match rng.gen_range(0..20) {
                0..15 => 1u64 << rng.gen_range(0..12),
                // Large leaves, some of them not powers of two in bits above the
                // low 32 only.
                15 => (1u64 << rng.gen_range(28..45)) + (1u64 << rng.gen_range(28..45)),
                _ => rng.gen_range(1..3_000),
            })
            .collect();
        let total: u64 = values.iter().sum();
        // Mostly sums of disjoint subsets, so that most cases have an exact selection.
        let in_amount: Vec<bool> = values.iter().map(|_| rng.gen_bool(0.4)).collect();
        let in_fee: Vec<bool> = in_amount.iter().map(|a| !a && rng.gen_bool(0.3)).collect();
        let subset_sum = |picked: &[bool]| -> u64 {
            values
                .iter()
                .zip(picked)
                .filter(|(_, p)| **p)
                .map(|(v, _)| v)
                .sum()
        };
        let target = if rng.gen_bool(0.2) {
            let picked = values
                .iter()
                .copied()
                .filter(|_| rng.gen_bool(0.3))
                .collect();
            Target::ExactDenominations {
                denominations: picked,
            }
        } else {
            let amount_sats = if rng.gen_bool(0.7) {
                subset_sum(&in_amount).max(1)
            } else {
                rng.gen_range(1..=total.max(1))
            };
            let fee_sats = rng.gen_bool(0.5).then(|| {
                if rng.gen_bool(0.7) {
                    subset_sum(&in_fee)
                } else {
                    rng.gen_range(0..=total / 4)
                }
            });
            Target::AmountAndFee {
                amount_sats,
                fee_sats,
            }
        };
        cases.push(run_case(format!("random {i}"), values, Some(target)));
    }
    // Leaves of 2^28 sats and more, where a 32-bit power-of-two check goes wrong.
    // Amounts are sums of power-of-two leaves, which the power-of-two pass can make.
    for i in 0..100 {
        let n = rng.gen_range(1..=10);
        let values: Vec<u64> = (0..n)
            .map(|_| {
                let power = 1u64 << rng.gen_range(28..45);
                if rng.gen_bool(0.3) {
                    power + (1u64 << rng.gen_range(28..45))
                } else {
                    power
                }
            })
            .collect();
        let amount_sats = values
            .iter()
            .filter(|v| v.is_power_of_two() && rng.gen_bool(0.5))
            .sum::<u64>()
            .max(1);
        let target = Target::AmountAndFee {
            amount_sats,
            fee_sats: None,
        };
        cases.push(run_case(format!("random large {i}"), values, Some(target)));
    }
    Vectors { cases }
}

#[test]
fn shared_vectors_match_this_selection() {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join(VECTORS_PATH);
    if std::env::var_os(UPDATE_VECTORS_VAR).is_some() {
        // One case per line, so a diff shows which cases changed.
        let lines: Vec<String> = generate_vectors()
            .cases
            .iter()
            .map(|c| format!("    {}", serde_json::to_string(c).unwrap()))
            .collect();
        let json = format!("{{\n  \"cases\": [\n{}\n  ]\n}}\n", lines.join(",\n"));
        std::fs::write(&path, json).unwrap();
    }
    let committed: Vectors =
        serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    assert!(
        committed == generate_vectors(),
        "{VECTORS_PATH} no longer matches the selection or the generator. If the change \
         is intended, run with {UPDATE_VECTORS_VAR}=1 and check that the JavaScript \
         stores agree"
    );
}

fn sums(groups: &[Vec<Leaf>]) -> Vec<u64> {
    groups
        .iter()
        .map(|group| group.iter().map(|leaf| leaf.value).sum())
        .collect()
}

#[test]
fn splits_leaves_into_groups_in_the_order_asked() {
    let groups =
        partition_by_exact_amounts(&leaves(&[8_192, 2_048, 256, 64, 16, 4]), &[64, 10_496, 20])
            .unwrap();
    assert_eq!(sums(&groups), vec![64, 10_496, 20]);
    let used: usize = groups.iter().map(Vec::len).sum();
    assert_eq!(used, 6, "every leaf lands in exactly one group");
}

/// What a swap returns for several receivers: each amount in its own
/// power-of-two pieces, some of them shared between the amounts.
#[test]
fn splits_each_amounts_power_of_two_pieces_back_into_it() {
    let pieces = [
        8_192, 1_024, 512, 256, 16, // 10,000
        128, 32, 8, 2, // 170
        16, 8, 4, 2, // 30
    ];
    let groups = partition_by_exact_amounts(&leaves(&pieces), &[10_000, 170, 30]).unwrap();
    assert_eq!(sums(&groups), vec![10_000, 170, 30]);
}

#[test]
fn picks_each_amounts_pieces_out_from_among_change() {
    let swapped = [
        8_192, 1_024, 512, 256, 16, // 10,000
        16, 8, 4, 2, // 30
        4_096, 64, 32, 16, // change
    ];
    let groups = select_leaves_by_exact_amounts(&leaves(&swapped), &[10_000, 30]).unwrap();
    assert_eq!(sums(&groups), vec![10_000, 30]);
}

#[test]
fn refuses_amounts_that_do_not_add_up_to_the_leaves() {
    assert!(partition_by_exact_amounts(&leaves(&[1_024, 512]), &[1_024]).is_none());
    assert!(partition_by_exact_amounts(&leaves(&[1_024]), &[1_024, 1]).is_none());
}

#[test]
fn refuses_a_split_no_subset_makes() {
    // 3 + 3 cannot be carved out of a single 6-sat leaf.
    assert!(partition_by_exact_amounts(&leaves(&[6]), &[3, 3]).is_none());
}

/// Groups found among more leaves can hold a set that, taken alone, splits
/// into the amounts another way the search does not find.
#[test]
fn picks_only_leaves_that_split_back_into_the_amounts() {
    let all = leaves(&[3, 4, 8, 9, 10, 19, 31, 32]);
    let amounts = [22, 40, 44];
    let picked = select_leaves_by_exact_amounts(&all, &amounts)
        .unwrap()
        .concat();
    assert!(partition_by_exact_amounts(&picked, &amounts).is_none());

    assert!(select_resplittable_leaves(&all, &amounts).is_none());
    let pieces = leaves(&[16, 4, 2, 32, 8, 32, 8, 4]);
    let picked = select_resplittable_leaves(&pieces, &amounts).unwrap();
    assert!(partition_by_exact_amounts(&picked, &amounts).is_some());
}
