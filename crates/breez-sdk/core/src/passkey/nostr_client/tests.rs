use bitcoin::secp256k1::rand;

use super::*;

#[cfg(feature = "browser-tests")]
wasm_bindgen_test::wasm_bindgen_test_configure!(run_in_browser);

fn test_keys() -> Keypair {
    Keypair::new(
        &bitcoin::secp256k1::Secp256k1::new(),
        &mut rand::thread_rng(),
    )
}

#[macros::test_all]
fn test_nostr_salt_client_new_default() {
    let client = NostrSaltClient::new(test_keys(), None, None);

    assert!(client.breez_api_key.is_none());
}

#[macros::test_all]
fn test_nostr_salt_client_with_api_key() {
    let client = NostrSaltClient::new(test_keys(), Some("dGVzdC1hcGkta2V5".to_string()), None);

    assert!(client.breez_api_key.is_some());
}

#[macros::test_all]
fn test_relay_sync_state_shared_across_clones() {
    let client1 = NostrSaltClient::new(test_keys(), None, None);
    let client2 = client1.clone();

    assert!(Arc::ptr_eq(
        &client1.relay_sync_triggered,
        &client2.relay_sync_triggered
    ));
    assert!(Arc::ptr_eq(&client1.server_relays, &client2.server_relays));
}

#[macros::test_all]
fn test_breez_nip65_pubkey_is_valid_hex() {
    let result = XOnlyPublicKey::from_str(BREEZ_NIP65_PUBKEY);
    assert!(
        result.is_ok(),
        "BREEZ_NIP65_PUBKEY must be a valid hex pubkey"
    );
}

#[macros::test_all]
fn test_static_relays_first_is_preferred_read() {
    assert_eq!(STATIC_RELAYS[0], "wss://relay.primal.net");
}

#[macros::test_all]
fn test_read_relay_candidates_without_api_key() {
    let client = NostrSaltClient::new(test_keys(), None, None);
    let candidates = client.read_relay_candidates();

    assert_eq!(candidates.len(), STATIC_RELAYS.len());
    assert_eq!(candidates[0], STATIC_RELAYS[0]);
    assert!(!candidates.contains(&BREEZ_RELAY.to_string()));
}

#[macros::test_all]
fn test_read_relay_candidates_with_api_key() {
    let client = NostrSaltClient::new(test_keys(), Some("dGVzdC1hcGkta2V5".to_string()), None);
    let candidates = client.read_relay_candidates();

    // Breez relay should be first
    assert_eq!(candidates[0], BREEZ_RELAY);
    assert_eq!(candidates.len(), STATIC_RELAYS.len() + 1);
}

/// Stores and lists a label for a throwaway identity on the live relays,
/// then publishes its NIP-65 list. With `BREEZ_API_KEY` set, the Breez
/// relay (NIP-42) is used too.
#[cfg(not(all(target_family = "wasm", target_os = "unknown")))]
#[tokio::test]
#[ignore = "publishes to the live Nostr relays"]
async fn test_live_relays_label_roundtrip() {
    let api_key = std::env::var("BREEZ_API_KEY").ok();
    let client = NostrSaltClient::new(test_keys(), api_key, None);
    let label = format!("interop-test-{:08x}", rand::random::<u32>());

    client.store_label(&label).await.unwrap();
    assert!(client.list_labels().await.unwrap().contains(&label));

    let server_relays = client.ensure_server_relays().await;
    assert!(!server_relays.is_empty());
    let filter = Filter::new(client.public_key(), KIND_TEXT_NOTE, None);
    let events = client.read_events(&filter).await.unwrap();
    client.sync_relay_list(events).await.unwrap();
    let published = client.query_nip65_relay_list().await.unwrap().unwrap();
    let published: HashSet<String> = published.into_iter().collect();
    assert_eq!(published, server_relays.into_iter().collect());
}
