use bitcoin::{ScriptBuf, WitnessProgram, WitnessVersion, address::NetworkUnchecked};
use spark_wallet::SilentPaymentAddress;

use crate::error::SdkError;

/// Returns the minimum non-dust amount in sats for the given Bitcoin address
/// or silent payment address.
pub(crate) fn get_dust_limit_sats(address: &str) -> Result<u64, SdkError> {
    let addr = match address.parse::<bitcoin::Address<NetworkUnchecked>>() {
        Ok(addr) => addr,
        Err(_) if address.parse::<SilentPaymentAddress>().is_ok() => {
            return Ok(taproot_dust_limit_sats());
        }
        Err(e) => return Err(SdkError::InvalidInput(format!("Invalid address: {e}"))),
    };
    Ok(addr
        .assume_checked()
        .script_pubkey()
        .minimal_non_dust()
        .to_sat())
}

/// A payment to a silent payment address is a taproot output. Every taproot
/// output script has the same length, so they share one dust limit.
#[expect(clippy::expect_used, reason = "a constant program that parses")]
fn taproot_dust_limit_sats() -> u64 {
    let program = WitnessProgram::new(WitnessVersion::V1, &[0u8; 32])
        .expect("32 bytes make a taproot witness program");
    ScriptBuf::new_witness_program(&program)
        .minimal_non_dust()
        .to_sat()
}

#[cfg(test)]
mod tests;
