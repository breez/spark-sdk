use super::*;
use crate::signer::breez::BreezSignerImpl;
use bitcoin::bip32::Xpriv;

#[test]
fn sync_derivation_paths() {
    let master = Xpriv::new_master(bitcoin::Network::Signet, &[7; 32]).unwrap();
    let signer = Arc::new(BreezSignerImpl::new(master));
    for (network, signing, encryption) in [
        (
            Network::Mainnet,
            "m/1220588449'/0'/0'/0/0",
            "m/1782705014'/0'/0'/0/0",
        ),
        (
            Network::Regtest,
            "m/1220588449'/1'/0'/0/0",
            "m/1782705014'/1'/0'/0/0",
        ),
        (
            Network::Signet,
            "m/1220588449'/1'/1'/0/0",
            "m/1782705014'/1'/1'/0/0",
        ),
    ] {
        let sync = RTSyncSigner::new(signer.clone(), signer.clone(), network).unwrap();
        assert_eq!(sync.signing_path, signing.parse().unwrap());
        assert_eq!(sync.encryption_path, encryption.parse().unwrap());
    }
}

#[macros::async_test_all]
async fn signet_sync_is_isolated_from_regtest_with_the_same_signer() {
    let master = Xpriv::new_master(bitcoin::Network::Signet, &[7; 32]).unwrap();
    let shared_signer = Arc::new(BreezSignerImpl::new(master));
    let signet = RTSyncSigner::new(
        shared_signer.clone(),
        shared_signer.clone(),
        Network::Signet,
    )
    .unwrap();
    let regtest =
        RTSyncSigner::new(shared_signer.clone(), shared_signer, Network::Regtest).unwrap();
    let message = b"sync data".to_vec();
    assert_ne!(
        signet.sign_ecdsa_recoverable(&message).await.unwrap(),
        regtest.sign_ecdsa_recoverable(&message).await.unwrap()
    );
    for (source, other) in [(&signet, &regtest), (&regtest, &signet)] {
        let encrypted = source.encrypt_ecies(message.clone()).await.unwrap();
        assert_eq!(
            source.decrypt_ecies(encrypted.clone()).await.unwrap(),
            message
        );
        assert!(other.decrypt_ecies(encrypted).await.is_err());
    }
}
