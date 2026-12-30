use bitcoin::{
    Sequence,
    relative::{Height, LockTime},
};
use tracing::{trace, warn};

const SPARK_SEQUENCE_FLAG: u32 = 1 << 30;
const TIMELOCK_MASK: u32 = 0x0000_FFFF;
const INITIAL_TIME_LOCK: u16 = 2000;
const TIME_LOCK_INTERVAL: u16 = 100;
const DIRECT_TIME_LOCK_OFFSET: u16 = 50;
const MAX_TIME_LOCK: u16 = INITIAL_TIME_LOCK + DIRECT_TIME_LOCK_OFFSET;
const DIRECT_HTLC_TIME_LOCK_OFFSET: u16 = 85;
const HTLC_TIME_LOCK_OFFSET: u16 = 70;

pub fn initial_timelock_sequence() -> (Sequence, Sequence) {
    (
        to_sequence(INITIAL_TIME_LOCK, 0),
        to_sequence(INITIAL_TIME_LOCK + DIRECT_TIME_LOCK_OFFSET, 0),
    )
}

pub fn initial_root_timelock_sequence() -> (Sequence, Sequence) {
    (to_sequence(0, 0), to_sequence(DIRECT_TIME_LOCK_OFFSET, 0))
}

pub fn initial_zero_timelock_sequence() -> (Sequence, Sequence) {
    (to_sequence(0, 0), to_sequence(DIRECT_TIME_LOCK_OFFSET, 0))
}

/// Reads the block-height timelock out of an untrusted sequence. `None` for a
/// disabled or time-based lock, or a value above `MAX_TIME_LOCK`.
pub(crate) fn checked_timelock(sequence: Sequence) -> Option<u16> {
    if !sequence.is_height_locked() {
        return None;
    }
    let timelock = (sequence.to_consensus_u32() & TIMELOCK_MASK) as u16;
    (timelock <= MAX_TIME_LOCK).then_some(timelock)
}

/// `None` when the direct offset does not fit the 16-bit timelock field. Left
/// unchecked the addition wraps in release builds and panics in debug ones.
pub fn current_sequence(current_sequence: Sequence) -> Option<(Sequence, Sequence)> {
    let timelock = (current_sequence.to_consensus_u32() & TIMELOCK_MASK) as u16;
    let direct_timelock = timelock.checked_add(DIRECT_TIME_LOCK_OFFSET)?;
    let spark_sequence_flag = spark_sequence_flag(current_sequence);
    Some((
        current_sequence,
        to_sequence(direct_timelock, spark_sequence_flag),
    ))
}

/// Enforces timelock alignment to `TIME_LOCK_INTERVAL` (100 blocks) by rounding down.
///
/// This is used during claim operations to ensure timelocks are aligned to 100-block
/// boundaries (X00 or X50 with the direct offset).
///
/// # Examples
/// - 1950 -> 1900
/// - 1900 -> 1900 (already aligned)
/// - 1899 -> 1800
pub fn enforce_timelock(sequence: Sequence) -> Sequence {
    let timelock = (sequence.to_consensus_u32() & TIMELOCK_MASK) as u16;

    // Round down to nearest TIME_LOCK_INTERVAL
    let enforced_timelock = timelock.saturating_sub(timelock % TIME_LOCK_INTERVAL);

    let spark_flag = spark_sequence_flag(sequence);
    to_sequence(enforced_timelock, spark_flag)
}

/// Calculates the next pair of sequence numbers for transaction timelocks.
///
/// This function is used in the Spark protocol to generate decreasing timelocks
/// for refund transactions. Each call decreases the timelock by `TIME_LOCK_INTERVAL` blocks.
/// It returns both a CPFP sequence and a direct sequence, where the direct sequence
/// is offset by `DIRECT_TIME_LOCK_OFFSET` blocks from the CPFP sequence.
///
/// # Arguments
///
/// * `current_sequence` - The current sequence number to decrement
///
/// # Returns
///
/// * `Some((cpfp_sequence, direct_sequence))` - A tuple containing the next CPFP and direct sequence numbers
/// * `None` - If the timelock can't be decreased further (would go below zero)
///
/// # Notes
///
/// - CPFP sequences are used for transactions that include an anchor output for fee bumping
/// - Direct sequences are used for transactions that spend directly without anchor outputs
/// - The direct sequence is always `DIRECT_TIME_LOCK_OFFSET` blocks higher than the CPFP sequence
pub fn next_sequence(current_sequence: Sequence) -> Option<(Sequence, Sequence)> {
    let next_timelock = check_next_timelock(current_sequence)?;
    let spark_sequence_flag = spark_sequence_flag(current_sequence);
    Some((
        to_sequence(next_timelock, spark_sequence_flag),
        to_sequence(
            next_timelock.saturating_add(DIRECT_TIME_LOCK_OFFSET),
            spark_sequence_flag,
        ),
    ))
}

/// Calculates the next pair of sequence numbers for HTLC timelocks in a Lightning transaction.
///
/// This function is used in the Spark protocol to generate decreasing timelocks
/// for HTLC refund transactions. Each call decreases the timelock by `TIME_LOCK_INTERVAL` blocks.
/// It returns both a CPFP sequence and a direct sequence, where each sequence
/// is offset by `HTLC_TIME_LOCK_OFFSET` and `DIRECT_HTLC_TIME_LOCK_OFFSET` respectively.
///
/// # Arguments
///
/// * `current_sequence` - The current sequence number to decrement
///
/// # Returns
///
/// * `Some((cpfp_sequence, direct_sequence))` - A tuple containing the next CPFP and direct sequence numbers
/// * `None` - If the timelock can't be decreased further (would go below zero)
///
/// # Notes
///
/// - CPFP sequences are used for transactions that include an anchor output for fee bumping
/// - Direct sequences are used for transactions that spend directly without anchor outputs
/// - CPFP sequences are offset by `HTLC_TIME_LOCK_OFFSET` blocks
/// - Direct sequences are offset by `DIRECT_HTLC_TIME_LOCK_OFFSET` blocks
/// - Both offsets are applied to the base timelock calculated from `current_sequence`
pub fn next_lightning_htlc_sequence(current_sequence: Sequence) -> Option<(Sequence, Sequence)> {
    let next_timelock = check_next_timelock(current_sequence)?;
    let spark_sequence_flag = spark_sequence_flag(current_sequence);
    Some((
        to_sequence(
            next_timelock.saturating_add(HTLC_TIME_LOCK_OFFSET),
            spark_sequence_flag,
        ),
        to_sequence(
            next_timelock.saturating_add(DIRECT_HTLC_TIME_LOCK_OFFSET),
            spark_sequence_flag,
        ),
    ))
}

/// Extracts the 30th bit flag from the given sequence number.
fn spark_sequence_flag(current_sequence: Sequence) -> u32 {
    current_sequence.to_consensus_u32() & SPARK_SEQUENCE_FLAG
}

fn to_sequence(blocks: u16, spark_sequence_flag: u32) -> Sequence {
    let new_locktime = LockTime::Blocks(Height::from_height(blocks));
    let sequence = Sequence::from_consensus(new_locktime.to_consensus_u32() | spark_sequence_flag);
    trace!("To sequence: {sequence:?}");
    sequence
}

fn check_next_timelock(current_sequence: Sequence) -> Option<u16> {
    trace!("Current sequence: {current_sequence:?}");
    let timelock = checked_timelock(current_sequence).unwrap_or_else(|| {
        warn!(
            "Deriving the next sequence from an unexpected timelock {:#x}",
            current_sequence.to_consensus_u32()
        );
        (current_sequence.to_consensus_u32() & TIMELOCK_MASK) as u16
    });

    timelock.checked_sub(TIME_LOCK_INTERVAL).or_else(|| {
        trace!(
            "Current sequence locktime {} is too low to calculate next sequence",
            current_sequence
        );
        None
    })
}

#[cfg(test)]
mod tests;
