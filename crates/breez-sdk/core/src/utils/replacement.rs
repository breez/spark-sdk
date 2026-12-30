use bitcoin::Transaction;
use spark_wallet::MIN_RELAY_FEE_SAT_PER_VBYTE;

/// A transaction on the network that a replacement has to displace. Its size
/// matters as well as its fee: the replacement has to beat its feerate, not just
/// its total.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Replaced {
    pub(crate) fee_sats: u64,
    pub(crate) vsize: u64,
}

impl Replaced {
    /// Describes `tx`, which spends inputs worth `input_value_sats`. `None` if
    /// it pays out more than that.
    pub(crate) fn spending(tx: &Transaction, input_value_sats: u64) -> Option<Self> {
        Some(Self {
            fee_sats: fee_paid_sats(tx, input_value_sats)?,
            vsize: tx.vsize().try_into().unwrap_or(u64::MAX),
        })
    }

    /// Minimum fee a replacement of `vsize` vbytes must pay to displace this
    /// transaction: more than it pays, plus the relay cost of its own size.
    pub(crate) fn min_replacement_fee_sats(&self, vsize: u64) -> u64 {
        // Cover the replaced fee plus the replacement's own relay bandwidth.
        let bandwidth = self
            .fee_sats
            .saturating_add(vsize.saturating_mul(MIN_RELAY_FEE_SAT_PER_VBYTE));
        // And beat its feerate outright, which only bites when the replacement is
        // the larger transaction, as it is when the destination widens to taproot.
        // The comparison is made on feerates truncated to whole sat/kvB, so a fee
        // that is higher as an exact rational can still land in the same bucket and
        // be refused.
        let replaced_per_kvb = self
            .fee_sats
            .saturating_mul(1000)
            .checked_div(self.vsize)
            .unwrap_or(u64::MAX);
        let feerate = replaced_per_kvb
            .saturating_add(1)
            .saturating_mul(vsize)
            .div_ceil(1000);
        bandwidth.max(feerate)
    }
}

/// The fee `tx` pays out of inputs worth `input_value_sats`. `None` if it pays
/// out more.
pub(crate) fn fee_paid_sats(tx: &Transaction, input_value_sats: u64) -> Option<u64> {
    let out_sats: u64 = tx.output.iter().map(|o| o.value.to_sat()).sum();
    input_value_sats.checked_sub(out_sats)
}

#[cfg(test)]
mod tests;
