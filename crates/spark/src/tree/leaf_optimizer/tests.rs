use super::*;
use macros::{async_test_all, test_all};

#[cfg(feature = "browser-tests")]
wasm_bindgen_test::wasm_bindgen_test_configure!(run_in_browser);

#[test_all]
fn test_optimization_options_validation() {
    let valid = LeafOptimizationOptions {
        multiplicity: 2,
        max_leaves_per_swap: 64,
    };
    assert!(valid.validate().is_ok());

    // multiplicity 0 is valid
    let multiplicity_zero = LeafOptimizationOptions {
        multiplicity: 0,
        ..valid.clone()
    };
    assert!(multiplicity_zero.validate().is_ok());

    let invalid_max_leaves = LeafOptimizationOptions {
        max_leaves_per_swap: 0,
        ..valid
    };
    assert!(invalid_max_leaves.validate().is_err());
}

#[test_all]
fn test_calculate_optimization_swaps() {
    // Test optimize for unilateral exit (multiplicity = 0). Wallet
    // fits in one batch → fully converges.
    assert_eq!(
        calculate_optimization_swaps(&[8], 0, DEFAULT_MAX_LEAVES_PER_SWAP),
        OptimizationPlan {
            swaps: vec![],
            fully_converges: true,
        }
    );
    assert_eq!(
        calculate_optimization_swaps(&[16], 0, DEFAULT_MAX_LEAVES_PER_SWAP),
        OptimizationPlan {
            swaps: vec![],
            fully_converges: true,
        }
    );
    assert_eq!(
        calculate_optimization_swaps(
            &[16, 16, 16, 16, 16, 16, 16, 16],
            0,
            DEFAULT_MAX_LEAVES_PER_SWAP
        ),
        OptimizationPlan {
            swaps: vec![SwapPlan {
                leaves_to_give: vec![16, 16, 16, 16, 16, 16, 16, 16],
                leaves_to_receive: vec![128],
            }],
            fully_converges: true,
        }
    );
    assert_eq!(
        calculate_optimization_swaps(&[100_000], 0, DEFAULT_MAX_LEAVES_PER_SWAP),
        OptimizationPlan {
            swaps: vec![SwapPlan {
                leaves_to_give: vec![100_000],
                leaves_to_receive: vec![32, 128, 512, 1024, 32768, 65536],
            }],
            fully_converges: true,
        }
    );

    // Test optimize for swap minimization (multiplicity = 1). All
    // wallets here fit in one swap (no split branch) → converges.
    assert_eq!(
        calculate_optimization_swaps(&[8], 1, DEFAULT_MAX_LEAVES_PER_SWAP),
        OptimizationPlan {
            swaps: vec![SwapPlan {
                leaves_to_give: vec![8],
                leaves_to_receive: vec![1, 1, 2, 4],
            }],
            fully_converges: true,
        }
    );
    assert_eq!(
        calculate_optimization_swaps(&[1, 4], 1, DEFAULT_MAX_LEAVES_PER_SWAP),
        OptimizationPlan {
            swaps: vec![SwapPlan {
                leaves_to_give: vec![4],
                leaves_to_receive: vec![2, 2],
            }],
            fully_converges: true,
        }
    );
    assert_eq!(
        calculate_optimization_swaps(&[1, 16], 1, DEFAULT_MAX_LEAVES_PER_SWAP),
        OptimizationPlan {
            swaps: vec![SwapPlan {
                leaves_to_give: vec![16],
                leaves_to_receive: vec![2, 2, 4, 8],
            }],
            fully_converges: true,
        }
    );
}

#[test_all]
fn test_calculate_optimization_swaps_does_not_converge_when_split() {
    // multiplicity=0 wallet with more leaves than fits one batch:
    // multiple batches → no convergence guarantee from one iteration.
    let plan = calculate_optimization_swaps(&[16, 16, 16, 16], 0, 2);
    assert!(
        !plan.swaps.is_empty(),
        "expected at least one swap for non-greedy input"
    );
    assert!(
        !plan.fully_converges,
        "multi-batch unilateral-exit plans cannot guarantee convergence in one iteration"
    );

    // multiplicity=15 with a large balance forces the planner into
    // its receive-too-big branch (optimal set far exceeds
    // max_leaves_per_swap), so the emitted plan should NOT claim
    // convergence.
    let plan = calculate_optimization_swaps(&[50_000], 15, DEFAULT_MAX_LEAVES_PER_SWAP);
    assert!(
        !plan.swaps.is_empty(),
        "expected at least one swap when wallet differs from optimal"
    );
    assert!(
        !plan.fully_converges,
        "receive-too-big fallback in minimize_transfer_swap must not claim convergence"
    );
}

#[test_all]
fn test_swap_minimizing_leaves() {
    assert_eq!(swap_minimizing_leaves(0, 1), Vec::<u64>::new());
    assert_eq!(swap_minimizing_leaves(1, 1), vec![1]);
    assert_eq!(
        swap_minimizing_leaves(100, 1),
        vec![1, 1, 2, 4, 4, 8, 16, 32, 32]
    );
    assert_eq!(
        swap_minimizing_leaves(255, 1),
        vec![1, 2, 4, 8, 16, 32, 64, 128]
    );
    assert_eq!(
        swap_minimizing_leaves(256, 1),
        vec![1, 1, 2, 4, 8, 16, 32, 64, 128]
    );
}

#[test_all]
fn test_maximize_unilateral_exit() {
    assert_eq!(
        maximize_unilateral_exit(&[100, 64, 28, 1, 1], DEFAULT_MAX_LEAVES_PER_SWAP),
        OptimizationPlan {
            swaps: vec![SwapPlan {
                leaves_to_give: vec![1, 1, 28, 64, 100],
                leaves_to_receive: vec![2, 64, 128]
            }],
            fully_converges: true,
        }
    );
    assert_eq!(
        maximize_unilateral_exit(&[1, 1, 1, 1, 1, 1, 1, 1], 2),
        OptimizationPlan {
            swaps: vec![
                SwapPlan {
                    leaves_to_give: vec![1, 1],
                    leaves_to_receive: vec![2]
                },
                SwapPlan {
                    leaves_to_give: vec![1, 1],
                    leaves_to_receive: vec![2]
                },
                SwapPlan {
                    leaves_to_give: vec![1, 1],
                    leaves_to_receive: vec![2]
                },
                SwapPlan {
                    leaves_to_give: vec![1, 1],
                    leaves_to_receive: vec![2]
                }
            ],
            // 8 leaves with max=2 = multiple batches: no single-iteration
            // convergence guarantee.
            fully_converges: false,
        }
    );
}

#[test_all]
fn test_minimize_transfer_swap() {
    assert_eq!(
        minimize_transfer_swap(&[8], 1, DEFAULT_MAX_LEAVES_PER_SWAP),
        OptimizationPlan {
            swaps: vec![SwapPlan {
                leaves_to_give: vec![8],
                leaves_to_receive: vec![1, 1, 2, 4]
            }],
            fully_converges: true,
        }
    );
    assert_eq!(
        minimize_transfer_swap(&[100], 1, DEFAULT_MAX_LEAVES_PER_SWAP),
        OptimizationPlan {
            swaps: vec![SwapPlan {
                leaves_to_give: vec![100],
                leaves_to_receive: vec![1, 1, 2, 4, 4, 8, 16, 32, 32]
            }],
            fully_converges: true,
        }
    );
}

#[test_all]
fn test_greedy_leaves() {
    assert_eq!(greedy_leaves(0), Vec::<u64>::new());
    assert_eq!(greedy_leaves(1), vec![1]);
    assert_eq!(greedy_leaves(100), vec![4, 32, 64]);
    assert_eq!(greedy_leaves(255), vec![1, 2, 4, 8, 16, 32, 64, 128]);
    assert_eq!(greedy_leaves(256), vec![256]);
}

#[test_all]
fn test_count_occurrences() {
    let values = vec![100, 200, 100, 300, 100];
    let counter = count_occurrences(&values);
    assert_eq!(counter.get(&100), Some(&3));
    assert_eq!(counter.get(&200), Some(&1));
    assert_eq!(counter.get(&300), Some(&1));
}

#[test_all]
fn test_subtract_counters() {
    let mut a = std::collections::HashMap::new();
    a.insert(100, 5);
    a.insert(200, 3);

    let mut b = std::collections::HashMap::new();
    b.insert(100, 2);
    b.insert(200, 3);
    b.insert(300, 1);

    let result = subtract_counters(&a, &b);
    assert_eq!(result.get(&100), Some(&3));
    assert_eq!(result.get(&200), None); // Equal, so not in result
    assert_eq!(result.get(&300), None); // Not in a
}

#[test_all]
fn test_running_guard_drop_clears_state() {
    let state = Arc::new(std::sync::Mutex::new(RunState { is_running: true }));
    let terminated = Arc::new(tokio::sync::Notify::new());

    {
        let _guard = RunningGuard::new(Arc::clone(&state), Arc::clone(&terminated));
        assert!(state.lock().unwrap().is_running);
    } // guard dropped here

    // After drop, state should be cleared
    assert!(!state.lock().unwrap().is_running);
}

#[async_test_all]
async fn test_running_guard_notifies_on_clear() {
    let state = Arc::new(std::sync::Mutex::new(RunState { is_running: true }));
    let terminated = Arc::new(tokio::sync::Notify::new());

    let notified = terminated.notified();

    let guard = RunningGuard::new(Arc::clone(&state), Arc::clone(&terminated));

    drop(guard);

    // Should be notified
    notified.await;
}

/// Calculate the maximum amount that can be unilaterally exited given fees per leaf
fn calculate_max_unilateral_exit(leaves: &[u64], fee_per_leaf: u64) -> u64 {
    if leaves.is_empty() {
        return 0;
    }

    // Sort leaves in descending order (largest first) to maximize exit value per fee paid
    let mut sorted_leaves = leaves.to_vec();
    sorted_leaves.sort_by(|a, b| b.cmp(a));

    let mut total_exited = 0u64;

    for &leaf_value in &sorted_leaves {
        // Check if we can afford to exit this leaf
        let fee_cost = fee_per_leaf;
        if leaf_value > fee_cost {
            total_exited += leaf_value - fee_cost;
        } else {
            // If we can't afford to exit this leaf profitably, we're done
            // since smaller leaves will be even less profitable
            break;
        }
    }

    total_exited
}

/// Analysis of unilateral exit trade-offs across different multiplicities
/// This analysis explores how multiplicity affects unilateral exit capability under various fee scenarios
/// Run with: cargo test --package spark --lib `leaf_optimizer::tests::unilateral_exit_trade_off_analysis` -- --nocapture --ignored
#[ignore = "prints an analysis table rather than asserting"]
#[test_all]
#[expect(clippy::cast_precision_loss)]
fn unilateral_exit_trade_off_analysis() {
    println!("=== Systematic Unilateral Exit Analysis ===");
    println!("Exploring multiplicity impact across fees and fund sizes\n");

    // Fees per leaf (sats)
    let fee_values = vec![5000, 10000, 20000, 40000];
    let total_funds_values = vec![10000, 100_000, 1_000_000, 10_000_000];
    let multiplicities = vec![0, 1, 2, 3, 4, 5];

    for &fee_per_leaf in &fee_values {
        println!(
            "══════════════════════════════════════════════════════════════════════════════════════════════"
        );
        println!("FEE PER LEAF: {fee_per_leaf} SATS");
        println!(
            "══════════════════════════════════════════════════════════════════════════════════════════════"
        );
        println!("Total Funds | Mult | Leaves | Exit Amount | Efficiency | Loss Amount");
        println!("------------|------|--------|-------------|------------|------------");

        for &total_funds in &total_funds_values {
            for &multiplicity in &multiplicities {
                let leaves = if multiplicity == 0 {
                    greedy_leaves(total_funds)
                } else {
                    swap_minimizing_leaves(total_funds, multiplicity)
                };
                let max_exit = calculate_max_unilateral_exit(&leaves, fee_per_leaf);
                let efficiency = (max_exit as f64) / (total_funds as f64) * 100.0;
                let loss = total_funds - max_exit;

                println!(
                    "{:>10}k | {:>4} | {:>6} | {:>11} | {:>8.1}% | {:>10}",
                    total_funds / 1000,
                    multiplicity,
                    leaves.len(),
                    max_exit,
                    efficiency,
                    loss
                );
            }
            println!("------------|------|--------|-------------|------------|------------");
        }

        println!();
    }
}
