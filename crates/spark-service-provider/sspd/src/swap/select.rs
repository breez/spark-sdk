/// Largest first, none above `largest`.
pub fn decompose_into_powers_of_two(mut amount: u64, largest: u64) -> Vec<u64> {
    let mut result = Vec::new();
    while amount > 0 {
        let leaf = (1u64 << amount.ilog2()).min(largest);
        result.push(leaf);
        amount = amount.saturating_sub(leaf);
    }
    result
}

/// Each target is decomposed on its own, so every target can be made up exactly
/// from a separate subset of the leaves: decomposing the total can yield a leaf
/// larger than a target (17232 yields 16384, more than a 15000 target).
pub fn swap_denominations(targets: &[u64], amount_to_send: u64, largest: u64) -> Option<Vec<u64>> {
    let target_sum: u64 = targets.iter().sum();
    let change = amount_to_send.checked_sub(target_sum)?;

    let mut denominations = Vec::new();
    for &target in targets {
        denominations.extend(decompose_into_powers_of_two(target, largest));
    }
    if change > 0 {
        denominations.extend(decompose_into_powers_of_two(change, largest));
    }
    Some(denominations)
}

#[cfg(test)]
mod tests;
