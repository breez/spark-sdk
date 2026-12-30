use super::*;
use crate::postgresql::testing::TestDatabase;
use bitcoin::secp256k1::{Secp256k1, SecretKey};

fn key(byte: u8) -> PublicKey {
    SecretKey::from_slice(&[byte; 32])
        .unwrap()
        .public_key(&Secp256k1::new())
}

#[tokio::test]
async fn an_address_keeps_the_user_and_keys_it_was_first_stored_with() {
    let database = TestDatabase::new().await;
    let pool = Arc::clone(&database.pool);
    let store = PostgresStaticDepositAddressStore::new(pool);
    let first = StaticDepositAddress {
        address: "bcrt1first".to_string(),
        user_identity_public_key: key(1),
        user_signing_public_key: key(2),
        verifying_public_key: key(3),
    };
    assert_eq!(store.get(&first.address).await.unwrap(), None);

    store.insert(&first).await.unwrap();
    let other = StaticDepositAddress {
        user_identity_public_key: key(4),
        user_signing_public_key: key(5),
        verifying_public_key: key(6),
        ..first.clone()
    };
    store.insert(&other).await.unwrap();

    assert_eq!(store.get(&first.address).await.unwrap(), Some(first));
}
