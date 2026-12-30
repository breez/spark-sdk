use std::str::FromStr;

use bitcoin::secp256k1::SecretKey;

use super::*;

#[cfg(feature = "browser-tests")]
wasm_bindgen_test::wasm_bindgen_test_configure!(run_in_browser);

/// Secret key 3, whose x-only public key is a well-known BIP-340 vector.
fn fixed_keys() -> Keypair {
    let mut bytes = [0u8; 32];
    bytes[31] = 3;
    keypair(&SecretKey::from_slice(&bytes).unwrap())
}

// Ids below were produced by rust-nostr 0.43 for the same inputs.

#[macros::test_all]
fn test_text_note_id_matches_reference() {
    let keys = fixed_keys();
    assert_eq!(
        keys.x_only_public_key().0.to_string(),
        "f9308a019258c31049344f85f89d5229b531c845836f99b08601f113bce036f9"
    );
    let event = Event::sign_at(&keys, 1_700_000_000, KIND_TEXT_NOTE, vec![], "Default");
    assert_eq!(
        event.id.to_string(),
        "7907d5d0c623c0c9c63801dedd784be5837dee661042c2545966a124755ade6a"
    );
    assert!(event.verify());
}

#[macros::test_all]
fn test_id_escaping_matches_reference() {
    let content =
        "tab\there \"q\" \\ nl\n cr\r bs\u{8} ff\u{c} ctl\u{1} uni \u{e9} \u{1f680} </script>";
    let event = Event::sign_at(
        &fixed_keys(),
        1_700_000_000,
        KIND_TEXT_NOTE,
        vec![],
        content,
    );
    assert_eq!(
        event.id.to_string(),
        "ed83800b58ed6cac3a4dd9a669e85cac374e8d1724c006dd00a1e7c9327f7eb2"
    );
}

#[macros::test_all]
fn test_auth_event_matches_reference() {
    // The shape `Relay::recv` signs in answer to a challenge.
    let tags = vec![
        vec!["challenge".to_string(), "challenge-123".to_string()],
        vec![
            "relay".to_string(),
            "wss://nr1.breez.technology".to_string(),
        ],
    ];
    let event = Event::sign_at(&fixed_keys(), 1_700_000_000, KIND_AUTHENTICATION, tags, "");
    assert_eq!(
        event.id.to_string(),
        "39bde66e9a8f26c3da139363b5302df493ba8828dfcd66d3ced6e397b6695fce"
    );
}

#[macros::test_all]
fn test_relay_list_matches_reference() {
    let urls: Vec<String> = [
        "wss://nr1.breez.technology",
        "wss://relay.primal.net",
        "wss://relay.damus.io/",
        "wss://Relay.Example.com:443",
        "ws://example.com:8080/path",
    ]
    .iter()
    .filter_map(|url| normalize_relay_url(url))
    .collect();
    assert_eq!(
        urls,
        vec![
            "wss://nr1.breez.technology",
            "wss://relay.primal.net",
            "wss://relay.damus.io/",
            "wss://relay.example.com",
            "ws://example.com:8080/path",
        ]
    );

    let event = Event::sign_at(
        &fixed_keys(),
        1_700_000_000,
        KIND_RELAY_LIST,
        relay_list_tags(&urls),
        "",
    );
    assert_eq!(
        event.id.to_string(),
        "0f62c3237f3b0c63e82aabc86ea2b566de88f5bb253eb6f01fed4274ad6f0633"
    );
    assert_eq!(relay_list_urls(&event), urls);
}

#[macros::test_all]
fn test_relay_list_urls_skips_invalid_tags() {
    let json = r#"{"id":"0000000000000000000000000000000000000000000000000000000000000000","pubkey":"f9308a019258c31049344f85f89d5229b531c845836f99b08601f113bce036f9","created_at":1,"kind":10002,"tags":[["r","wss://a.com"],["r","wss://b.com/","read"],["r","wss://c.com","bogus"],["r","https://d.com"],["R","wss://e.com"],["r"],["p","wss://f.com"],["r","wss://g.com","write","extra"],["r","not a url"],["r","wss://h.com://x"]],"content":"","sig":"00000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000"}"#;
    let event: Event = serde_json::from_str(json).unwrap();
    // Same result rust-nostr 0.43 gives for this event.
    assert_eq!(
        relay_list_urls(&event),
        vec!["wss://a.com", "wss://b.com/", "wss://g.com"]
    );
}

#[macros::test_all]
fn test_verify_known_events() {
    // Published events with tags and escaped content (NIP-01 vectors
    // from rust-nostr's own test suite).
    let events = [
        r#"{"content":"","created_at":1698412975,"id":"f55c30722f056e330d8a7a6a9ba1522f7522c0f1ced1c93d78ea833c78a3d6ec","kind":3,"pubkey":"f831caf722214748c72db4829986bd0cbb2bb8b3aeade1c959624a52a9629046","sig":"5092a9ffaecdae7d7794706f085ff5852befdf79df424cc3419bb797bf515ae05d4f19404cb8324b8b4380a4bd497763ac7b0f3b1b63ef4d3baa17e5f5901808","tags":[["p","4ddeb9109a8cd29ba279a637f5ec344f2479ee07df1f4043f3fe26d8948cfef9","",""],["p","bb6fd06e156929649a73e6b278af5e648214a69d88943702f1fb627c02179b95","",""],["p","b8b8210f33888fdbf5cedee9edf13c3e9638612698fe6408aff8609059053420","",""],["p","9dcee4fabcd690dc1da9abdba94afebf82e1e7614f4ea92d61d52ef9cd74e083","",""],["p","3eea9e831fefdaa8df35187a204d82edb589a36b170955ac5ca6b88340befaa0","",""],["p","885238ab4568f271b572bf48b9d6f99fa07644731f288259bd395998ee24754e","",""],["p","568a25c71fba591e39bebe309794d5c15d27dbfa7114cacb9f3586ea1314d126","",""]]}"#,
        r#"{"content":"Think about this.\n\nThe most powerful centralized institutions in the world have been replaced by a protocol that protects the individual. #bitcoin\n\nDo you doubt that we can replace everything else?\n\nBullish on the future of humanity\nnostr:nevent1qqs9ljegkuk2m2ewfjlhxy054n6ld5dfngwzuep0ddhs64gc49q0nmqpzdmhxue69uhhyetvv9ukzcnvv5hx7un8qgsw3mfhnrr0l6ll5zzsrtpeufckv2lazc8k3ru5c3wkjtv8vlwngksrqsqqqqqpttgr27","created_at":1703184271,"id":"38acf9b08d06859e49237688a9fd6558c448766f47457236c2331f93538992c6","kind":1,"pubkey":"e8ed3798c6ffebffa08501ac39e271662bfd160f688f94c45d692d8767dd345a","sig":"f76d5ecc8e7de688ac12b9d19edaacdcffb8f0c8fa2a44c00767363af3f04dbc069542ddc5d2f63c94cb5e6ce701589d538cf2db3b1f1211a96596fabb6ecafe","tags":[["e","5fcb28b72cadab2e4cbf7311f4acf5f6d1a99a1c2e642f6b6f0d5518a940f9ec","","mention"],["p","e8ed3798c6ffebffa08501ac39e271662bfd160f688f94c45d692d8767dd345a","","mention"],["t","bitcoin"],["t","bitcoin"]]}"#,
    ];
    for json in events {
        let event: Event = serde_json::from_str(json).unwrap();
        assert!(event.verify());
    }
}

#[macros::test_all]
fn test_verify_rejects_tampering() {
    let keys = fixed_keys();
    let event = Event::sign(&keys, KIND_TEXT_NOTE, vec![], "label");
    assert!(event.verify());

    let mut tampered = event.clone();
    tampered.content = "other".to_string();
    assert!(!tampered.verify());

    let other = Event::sign(&keys, KIND_TEXT_NOTE, vec![], "other");
    let mut wrong_sig = event;
    wrong_sig.sig = other.sig;
    assert!(!wrong_sig.verify());
}

#[macros::test_all]
fn test_filter() {
    let keys = fixed_keys();
    let author = keys.x_only_public_key().0;
    let filter = Filter::new(author, KIND_RELAY_LIST, Some(1));
    assert_eq!(
        serde_json::to_string(&filter).unwrap(),
        r#"{"authors":["f9308a019258c31049344f85f89d5229b531c845836f99b08601f113bce036f9"],"kinds":[10002],"limit":1}"#
    );

    let note = Event::sign(&keys, KIND_TEXT_NOTE, vec![], "x");
    assert!(Filter::new(author, KIND_TEXT_NOTE, None).matches(&note));
    assert!(!filter.matches(&note));
    let stranger = XOnlyPublicKey::from_str(
        "e8ed3798c6ffebffa08501ac39e271662bfd160f688f94c45d692d8767dd345a",
    )
    .unwrap();
    assert!(!Filter::new(stranger, KIND_TEXT_NOTE, None).matches(&note));
}

/// Serves one connection the way the Breez relay does: a NIP-42
/// challenge on connect, and `REQ`/`EVENT` refused until it is answered.
/// Events with content `spam` are rejected.
#[cfg(not(all(target_family = "wasm", target_os = "unknown")))]
async fn spawn_auth_relay() -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("ws://{}", listener.local_addr().unwrap());
    let relay_url = url.clone();
    tokio::spawn(async move {
        let (tcp, _) = listener.accept().await.unwrap();
        let mut ws = tokio_tungstenite::accept_async(tcp).await.unwrap();
        let challenge = json!(["AUTH", "challenge-123"]).to_string();
        ws.send(WsMessage::text(challenge)).await.unwrap();
        let mut authenticated = false;
        while let Some(Ok(WsMessage::Text(text))) = ws.next().await {
            let message: Value = serde_json::from_str(text.as_str()).unwrap();
            let reply = match message[0].as_str().unwrap() {
                "AUTH" => {
                    let event: Event = serde_json::from_value(message[1].clone()).unwrap();
                    authenticated = event.verify()
                        && event.kind == KIND_AUTHENTICATION
                        && event.tags[0] == ["challenge", "challenge-123"]
                        && event.tags[1] == ["relay", relay_url.as_str()];
                    json!(["OK", event.id, authenticated, ""])
                }
                "REQ" if authenticated => json!(["EOSE", message[1]]),
                "REQ" => json!(["CLOSED", message[1], "auth-required: sign in"]),
                "EVENT" if authenticated && message[1]["content"] == "spam" => {
                    json!(["OK", message[1]["id"], false, "blocked: spam"])
                }
                "EVENT" if authenticated => json!(["OK", message[1]["id"], true, ""]),
                "EVENT" => json!(["OK", message[1]["id"], false, "auth-required: sign in"]),
                _ => continue,
            };
            ws.send(WsMessage::text(reply.to_string())).await.unwrap();
        }
    });
    url
}

#[cfg(not(all(target_family = "wasm", target_os = "unknown")))]
#[tokio::test]
async fn test_authenticates_and_retries_refused_requests() {
    let url = spawn_auth_relay().await;
    let keys = fixed_keys();
    let options = RelayOptions {
        auth_keys: keys,
        proxy: None,
    };
    let filter = Filter::new(keys.x_only_public_key().0, KIND_TEXT_NOTE, None);

    let (mut relays, events) = fetch(&[url], &options, &filter, Duration::from_secs(5))
        .await
        .unwrap();
    assert!(events.is_empty());
    let event = Event::sign(&keys, KIND_TEXT_NOTE, vec![], "label");
    publish(&mut relays, &event).await.unwrap();

    // A rejected event leaves the relay in place for the next one.
    let spam = Event::sign(&keys, KIND_TEXT_NOTE, vec![], "spam");
    assert!(publish(&mut relays, &spam).await.is_err());
    let event = Event::sign(&keys, KIND_TEXT_NOTE, vec![], "another label");
    publish(&mut relays, &event).await.unwrap();
    close(relays).await;
}

#[cfg(not(all(target_family = "wasm", target_os = "unknown")))]
#[tokio::test]
async fn test_rejects_oversized_messages() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("ws://{}", listener.local_addr().unwrap());
    tokio::spawn(async move {
        let (tcp, _) = listener.accept().await.unwrap();
        let mut ws = tokio_tungstenite::accept_async(tcp).await.unwrap();
        // Without the cap the oversized notice is skipped and EOSE ends
        // the fetch successfully.
        while let Some(Ok(WsMessage::Text(text))) = ws.next().await {
            let message: Value = serde_json::from_str(text.as_str()).unwrap();
            if message[0] == "REQ" {
                let notice = json!(["NOTICE", "x".repeat(MAX_MESSAGE_SIZE)]);
                let _ = ws.send(WsMessage::text(notice.to_string())).await;
                let eose = json!(["EOSE", message[1]]);
                let _ = ws.send(WsMessage::text(eose.to_string())).await;
            }
        }
    });
    let keys = fixed_keys();
    let options = RelayOptions {
        auth_keys: keys,
        proxy: None,
    };
    let filter = Filter::new(keys.x_only_public_key().0, KIND_TEXT_NOTE, None);

    let result = fetch(&[url], &options, &filter, Duration::from_secs(5)).await;
    assert!(result.is_err());
}

#[cfg(not(all(target_family = "wasm", target_os = "unknown")))]
#[tokio::test]
async fn test_connect_tcp_reaches_an_ipv4_only_listener() {
    // `localhost` usually resolves to `::1` as well, which refuses here.
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    connect_tcp("localhost", port).await.unwrap();
}

#[macros::test_all]
fn test_normalize_rejects_non_relay_urls() {
    for input in ["https://relay.damus.io", "not a url", "wss://h.com://x", ""] {
        assert_eq!(normalize_relay_url(input), None, "{input}");
    }
}
