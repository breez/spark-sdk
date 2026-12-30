use super::*;

#[test]
fn evm_recipient_matches_known_vector() {
    // Hardhat/Anvil default mnemonic; account 0 at m/44'/60'/0'/0/0 is a
    // widely-published vector, so this pins our derivation to the standard
    // path without any network access.
    let mnemonic = "test test test test test test test test test test test junk";
    let (address, _signer) = mainnet_evm_recipient(mnemonic).expect("derivation should succeed");
    assert_eq!(
        address.to_lowercase(),
        "0xf39fd6e51aad88f6f4ce6ab8827279cfffb92266"
    );
}
