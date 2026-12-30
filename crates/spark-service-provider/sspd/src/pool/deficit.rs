use std::collections::HashMap;

use super::config::PoolConfig;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TreeSpec {
    pub denomination: u64,
    pub leaf_count: usize,
}

impl TreeSpec {
    pub fn total_value(&self) -> u64 {
        self.denomination.saturating_mul(self.leaf_count as u64)
    }
}

/// The trees to create, and the requested leaves they do not cover.
#[derive(Debug)]
pub(crate) struct Plan {
    pub trees: Vec<TreeSpec>,
    pub unplanned: HashMap<u64, u32>,
}

/// Plans at most `max_trees` whole trees for the largest deficits first, within
/// `budget_sats` with `output_fee_sats` charged per tree. `available` is the
/// number of usable leaves of each denomination. `pending_creations`
/// counts towards the target, and `requested` is on top of it.
pub(crate) fn compute_trees_needed(
    available: &HashMap<u64, u32>,
    config: &PoolConfig,
    budget_sats: u64,
    output_fee_sats: u64,
    pending_creations: &HashMap<u64, u32>,
    requested: &HashMap<u64, u32>,
    max_trees: usize,
) -> Plan {
    let mut deficits: Vec<(u64, u32, u32)> = config
        .denominations()
        .into_iter()
        .filter_map(|denom| {
            let current = available.get(&denom).copied().unwrap_or(0);
            let pending = pending_creations.get(&denom).copied().unwrap_or(0);
            let short = config
                .leaves_per_denomination
                .saturating_sub(current.saturating_add(pending));
            let asked = requested.get(&denom).copied().unwrap_or(0);
            (short.saturating_add(asked) > 0).then_some((denom, short, asked))
        })
        .collect();
    deficits.sort_by(|a, b| {
        let deficit = |(_, short, asked): &(u64, u32, u32)| short.saturating_add(*asked);
        deficit(b).cmp(&deficit(a)).then_with(|| a.0.cmp(&b.0))
    });

    let mut remaining = budget_sats;
    let mut plan = Plan {
        trees: Vec::new(),
        unplanned: requested.clone(),
    };
    for (denom, short, asked) in deficits {
        let leaf_count = PoolConfig::leaves_per_tree(denom);
        let tree_leaves = u32::try_from(leaf_count).unwrap_or(u32::MAX);
        let tree_cost = PoolConfig::tree_value(denom).saturating_add(output_fee_sats);
        let mut planned: u32 = 0;
        for _ in 0..short.saturating_add(asked).div_ceil(tree_leaves) {
            if tree_cost > remaining || plan.trees.len() >= max_trees {
                break;
            }
            plan.trees.push(TreeSpec {
                denomination: denom,
                leaf_count,
            });
            remaining = remaining.saturating_sub(tree_cost);
            planned = planned.saturating_add(tree_leaves);
        }
        if let Some(left) = plan.unplanned.get_mut(&denom) {
            *left = left.saturating_sub(planned.saturating_sub(short));
        }
    }
    plan.unplanned.retain(|_, count| *count > 0);
    plan
}

#[cfg(test)]
mod tests;
