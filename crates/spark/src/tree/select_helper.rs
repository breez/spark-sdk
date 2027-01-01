use tracing::{error, trace};

use crate::tree::{
    LeafLike, LeavesReservation, TargetAmounts, TargetLeaves, TreeService, TreeServiceError,
};

pub fn select_leaves_by_target_amounts<L: LeafLike>(
    leaves: &[L],
    target_amounts: Option<&TargetAmounts>,
) -> Result<TargetLeaves<L>, TreeServiceError> {
    let mut remaining_leaves = leaves.to_vec();

    // If no target amounts are specified, return all remaining leaves
    let Some(target_amounts) = target_amounts else {
        trace!("No target amounts specified, returning all remaining leaves");
        return Ok(TargetLeaves::new(remaining_leaves, None));
    };

    match target_amounts {
        TargetAmounts::AmountAndFee {
            amount_sats,
            fee_sats,
        } => {
            // Select leaves that match the target amount_sats
            let amount_leaves = select_leaves_by_exact_amount(&remaining_leaves, *amount_sats)?
                .ok_or(TreeServiceError::UnselectableAmount)?;

            let fee_leaves = match fee_sats {
                Some(fee_sats) => {
                    // Remove the amount_leaves from remaining_leaves to avoid double spending
                    remaining_leaves.retain(|leaf| {
                        !amount_leaves
                            .iter()
                            .any(|amount_leaf| amount_leaf.leaf_id() == leaf.leaf_id())
                    });
                    // Select leaves that match the fee_sats from the remaining leaves
                    Some(
                        select_leaves_by_exact_amount(&remaining_leaves, *fee_sats)?
                            .ok_or(TreeServiceError::UnselectableAmount)?,
                    )
                }
                None => None,
            };

            Ok(TargetLeaves::new(amount_leaves, fee_leaves))
        }
        TargetAmounts::ExactDenominations { denominations } => {
            // Select leaves that match the target denominations
            let denominations_leaves =
                select_leaves_by_exact_denominations(&remaining_leaves, denominations)?;
            Ok(TargetLeaves::new(denominations_leaves, None))
        }
    }
}

/// Selects leaves from the tree that sum up to exactly the target amount.
/// If such a combination of leaves does not exist, it returns `None`.
pub(super) fn select_leaves_by_exact_amount<L: LeafLike>(
    leaves: &[L],
    target_amount_sat: u64,
) -> Result<Option<Vec<L>>, TreeServiceError> {
    if target_amount_sat == 0 {
        return Err(TreeServiceError::InvalidAmount);
    }

    if leaves.iter().map(LeafLike::leaf_value).sum::<u64>() < target_amount_sat {
        return Err(TreeServiceError::InsufficientFunds);
    }

    // Try to find a single leaf that matches the exact amount
    if let Some(leaf) = find_exact_single_match(leaves, target_amount_sat) {
        return Ok(Some(vec![leaf]));
    }

    // Try to find a set of leaves that sum exactly to the target amount
    if let Some(selected_leaves) = find_exact_multiple_match(leaves, target_amount_sat) {
        return Ok(Some(selected_leaves));
    }

    Ok(None)
}

/// [`select_leaves_by_exact_amounts`] using every one of `leaves`. `None` when
/// they cannot be split that way.
pub fn partition_by_exact_amounts<L: LeafLike>(
    leaves: &[L],
    amounts: &[u64],
) -> Option<Vec<Vec<L>>> {
    let total: u64 = leaves.iter().map(LeafLike::leaf_value).sum();
    if amounts.iter().copied().fold(0u64, u64::saturating_add) != total {
        return None;
    }
    select_leaves_by_exact_amounts(leaves, amounts)
}

/// A separate set of `leaves` for each of `amounts` that adds up to it
/// exactly, in the order of `amounts`, leaving any other leaves out. Larger
/// amounts are filled first, which leaves the small ones a chance among the
/// leftovers.
pub(super) fn select_leaves_by_exact_amounts<L: LeafLike>(
    leaves: &[L],
    amounts: &[u64],
) -> Option<Vec<Vec<L>>> {
    let mut order: Vec<(usize, u64)> = amounts.iter().copied().enumerate().collect();
    order.sort_by_key(|&(_, amount)| std::cmp::Reverse(amount));

    let mut remaining = leaves.to_vec();
    let mut groups: Vec<Option<Vec<L>>> = vec![None; amounts.len()];
    for (i, amount) in order {
        let group = select_leaves_by_exact_amount(&remaining, amount).ok()??;
        remaining.retain(|leaf| !group.iter().any(|g| g.leaf_id() == leaf.leaf_id()));
        *groups.get_mut(i)? = Some(group);
    }
    groups.into_iter().collect()
}

/// The leaves [`select_leaves_by_exact_amounts`] picks for `amounts`, when
/// [`partition_by_exact_amounts`] splits them back into those amounts: the
/// leaves are reserved together and split again when paid, and the two
/// searches can part ways on the same leaves.
pub(super) fn select_resplittable_leaves<L: LeafLike>(
    leaves: &[L],
    amounts: &[u64],
) -> Option<Vec<L>> {
    let selected = select_leaves_by_exact_amounts(leaves, amounts)?.concat();
    partition_by_exact_amounts(&selected, amounts).map(|_| selected)
}

pub(super) fn select_leaves_by_exact_denominations<L: LeafLike>(
    leaves: &[L],
    denominations: &[u64],
) -> Result<Vec<L>, TreeServiceError> {
    let mut remaining_leaves = leaves.to_vec();
    let mut selected_leaves = Vec::new();

    for denomination in denominations {
        let idx = remaining_leaves
            .iter()
            .position(|l| l.leaf_value() == *denomination)
            .ok_or(TreeServiceError::UnselectableAmount)?;
        selected_leaves.push(remaining_leaves.swap_remove(idx));
    }

    Ok(selected_leaves)
}

/// Selects leaves from the tree that sum up to at least the target amount.
pub fn select_leaves_by_minimum_amount<L: LeafLike>(
    leaves: &[L],
    target_amount_sat: u64,
) -> Result<Option<Vec<L>>, TreeServiceError> {
    if target_amount_sat == 0 {
        return Err(TreeServiceError::InvalidAmount);
    }
    if leaves.iter().map(LeafLike::leaf_value).sum::<u64>() < target_amount_sat {
        return Err(TreeServiceError::InsufficientFunds);
    }

    let mut result = Vec::new();
    let mut sum = 0;
    for leaf in leaves {
        sum = u64::saturating_add(sum, leaf.leaf_value());
        result.push(leaf.clone());
        if sum >= target_amount_sat {
            break;
        }
    }

    if sum < target_amount_sat {
        return Ok(None);
    }

    Ok(Some(result))
}

pub(crate) fn find_exact_single_match<L: LeafLike>(
    leaves: &[L],
    target_amount_sat: u64,
) -> Option<L> {
    leaves
        .iter()
        .find(|leaf| leaf.leaf_value() == target_amount_sat)
        .cloned()
}

/// Helper to check if a value is a power of two
fn is_power_of_two(value: u64) -> bool {
    value > 0 && value.is_power_of_two()
}

/// Greedy algorithm to find exact match.
/// Sorts leaves by value in descending order and takes the largest leaf that fits
/// the remaining amount until the target is reached or no valid leaf can be found.
fn greedy_exact_match<L: LeafLike>(leaves: &[L], target_amount_sat: u64) -> Option<Vec<L>> {
    let mut sorted_leaves = leaves.to_vec();
    sorted_leaves.sort_by_key(|b| std::cmp::Reverse(b.leaf_value()));

    let mut result = Vec::new();
    let mut remaining = target_amount_sat;

    for leaf in &sorted_leaves {
        let Some(rest) = remaining.checked_sub(leaf.leaf_value()) else {
            continue;
        };
        remaining = rest;
        result.push(leaf.clone());
        if remaining == 0 {
            return Some(result);
        }
    }

    None // Couldn't reach exact target
}

pub(crate) fn find_exact_multiple_match<L: LeafLike>(
    leaves: &[L],
    target_amount_sat: u64,
) -> Option<Vec<L>> {
    if target_amount_sat == 0 {
        return Some(Vec::new());
    }
    if leaves.is_empty() {
        return None;
    }

    // Pass 1: Try greedy on all leaves
    if let Some(result) = greedy_exact_match(leaves, target_amount_sat) {
        return Some(result);
    }

    // Pass 2: Try with only power-of-two leaves (if there were non-power-of-two leaves)
    let power_of_two_leaves: Vec<L> = leaves
        .iter()
        .filter(|l| is_power_of_two(l.leaf_value()))
        .cloned()
        .collect();

    // If all leaves were already power-of-two, no point in retrying
    if power_of_two_leaves.len() == leaves.len() {
        return None;
    }

    greedy_exact_match(&power_of_two_leaves, target_amount_sat)
}

pub async fn with_reserved_leaves<F, R, E>(
    tree_service: &dyn TreeService,
    f: F,
    leaves: &LeavesReservation,
) -> Result<R, E>
where
    F: Future<Output = Result<R, E>>,
{
    match f.await {
        Ok(r) => {
            if let Err(e) = tree_service
                .finalize_reservation(leaves.id.clone(), None)
                .await
            {
                error!("Failed to finalize reservation: {e:?}");
            }
            Ok(r)
        }
        Err(e) => {
            if let Err(e) = tree_service.cancel_reservation(leaves.clone()).await {
                error!("Failed to cancel reservation: {e:?}");
            }
            Err(e)
        }
    }
}

#[cfg(all(test, not(all(target_family = "wasm", target_os = "unknown"))))]
mod tests;
