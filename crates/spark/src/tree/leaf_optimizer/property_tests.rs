use std::collections::BTreeMap;

use proptest::prelude::*;

use super::*;

/// Leaf values as a wallet holds them: mostly powers of two, some not.
fn wallet() -> impl Strategy<Value = Vec<u64>> {
    prop::collection::vec(
        prop_oneof![3 => (0u32..20).prop_map(|e| 1u64 << e), 1 => 1u64..100_000],
        0..=100,
    )
}

/// Leaf values once the wallet has been optimized: powers of two only.
fn power_of_two_wallet() -> impl Strategy<Value = Vec<u64>> {
    prop::collection::vec((0u32..20).prop_map(|e| 1u64 << e), 0..=100)
}

fn multiplicity() -> impl Strategy<Value = u8> {
    0u8..=16
}

/// Small limits make the planners split their swaps.
fn max_leaves_per_swap() -> impl Strategy<Value = u32> {
    prop_oneof![1u32..=8, Just(DEFAULT_MAX_LEAVES_PER_SWAP)]
}

fn counts(values: &[u64]) -> BTreeMap<u64, usize> {
    let mut counts = BTreeMap::new();
    for value in values {
        *counts.entry(*value).or_insert(0) += 1;
    }
    counts
}

/// The wallet once every swap of `plan` has gone through.
fn after(wallet: &[u64], plan: &OptimizationPlan) -> Vec<u64> {
    let mut held = wallet.to_vec();
    for swap in &plan.swaps {
        for given in &swap.leaves_to_give {
            let i = held.iter().position(|v| v == given).unwrap();
            held.swap_remove(i);
        }
        held.extend(&swap.leaves_to_receive);
    }
    held
}

proptest! {
    #[test]
    fn each_swap_receives_what_it_gives_in_powers_of_two(
        wallet in wallet(),
        multiplicity in multiplicity(),
        max in max_leaves_per_swap(),
    ) {
        for swap in calculate_optimization_swaps(&wallet, multiplicity, max).swaps {
            prop_assert!(!swap.leaves_to_give.is_empty(), "{:?}", swap);
            prop_assert_eq!(
                swap.leaves_to_give.iter().sum::<u64>(),
                swap.leaves_to_receive.iter().sum::<u64>(),
                "{:?}", swap
            );
            prop_assert!(swap.leaves_to_receive.iter().all(|v| v.is_power_of_two()), "{:?}", swap);
            prop_assert_ne!(
                counts(&swap.leaves_to_give),
                counts(&swap.leaves_to_receive),
                "gets back what it gives: {:?}", swap
            );
        }
    }

    #[test]
    fn a_plan_gives_only_leaves_the_wallet_holds(
        wallet in wallet(),
        multiplicity in multiplicity(),
        max in max_leaves_per_swap(),
    ) {
        let plan = calculate_optimization_swaps(&wallet, multiplicity, max);
        let given: Vec<u64> = plan
            .swaps
            .iter()
            .flat_map(|swap| swap.leaves_to_give.iter().copied())
            .collect();
        let held = counts(&wallet);
        for (value, n) in counts(&given) {
            let n_held = held.get(&value).copied().unwrap_or(0);
            prop_assert!(n <= n_held, "gives {} leaves of {} sats, holds {}", n, value, n_held);
        }
    }

    /// The optimizer plans again after each pass until a plan has no swaps.
    /// One that never runs out would swap forever. At the default limit the
    /// wallet settles on the target; a smaller limit can stop short of it.
    #[test]
    fn replanning_settles_and_keeps_the_balance(
        wallet in wallet(),
        multiplicity in multiplicity(),
        max in max_leaves_per_swap(),
    ) {
        let balance: u64 = wallet.iter().sum();
        let mut current = wallet;
        for _ in 0..100 {
            let plan = calculate_optimization_swaps(&current, multiplicity, max);
            if plan.swaps.is_empty() {
                if max == DEFAULT_MAX_LEAVES_PER_SWAP {
                    let mut target = if multiplicity == 0 {
                        greedy_leaves(balance)
                    } else {
                        swap_minimizing_leaves(balance, multiplicity)
                    };
                    target.sort_unstable();
                    current.sort_unstable();
                    prop_assert_eq!(current, target);
                }
                return Ok(());
            }
            let next = after(&current, &plan);
            prop_assert_eq!(next.iter().sum::<u64>(), balance);
            if plan.fully_converges {
                let again = calculate_optimization_swaps(&next, multiplicity, max);
                prop_assert!(
                    again.swaps.is_empty(),
                    "{:?} claims to settle {:?}, then plans {:?}", plan.swaps, current, again.swaps
                );
            }
            current = next;
        }
        prop_assert!(false, "still swapping after 100 plans: {:?}", current);
    }

    /// A sum of n powers of two has at most n set bits, so with such leaves
    /// a limit on what a swap gives also bounds what it receives.
    #[test]
    fn swaps_of_power_of_two_leaves_stay_within_the_limit(
        wallet in power_of_two_wallet(),
        multiplicity in multiplicity(),
        max in max_leaves_per_swap(),
    ) {
        let limit = usize::try_from(max).unwrap();
        for swap in calculate_optimization_swaps(&wallet, multiplicity, max).swaps {
            prop_assert!(swap.leaves_to_give.len() <= limit, "{:?}", swap);
            prop_assert!(swap.leaves_to_receive.len() <= limit, "{:?}", swap);
        }
    }

    #[test]
    fn target_leaves_are_powers_of_two_summing_to_the_amount(
        amount in prop_oneof![0u64..=100_000, any::<u64>()],
        multiplicity in multiplicity(),
    ) {
        for leaves in [greedy_leaves(amount), swap_minimizing_leaves(amount, multiplicity)] {
            let sum: u128 = leaves.iter().map(|v| u128::from(*v)).sum();
            prop_assert_eq!(sum, u128::from(amount));
            prop_assert!(leaves.iter().all(|v| v.is_power_of_two()), "{:?}", leaves);
        }
    }
}
