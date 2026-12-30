use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use bitcoin::secp256k1::{Secp256k1, SecretKey};
use platform_utils::{HttpClient, HttpError, HttpResponse};

use crate::Network;
use crate::error::SignerError;
use crate::signer::ExternalBreezSigner;
use crate::turnkey::breez_signer::TurnkeyBreezSigner;
use crate::turnkey::config::TurnkeyConfig;
use crate::turnkey::transport::TurnkeyClient;

/// `HttpClient` that denies every request with HTTP 403, simulating a
/// Turnkey policy that rejects `EXPORT_WALLET_ACCOUNT` (and any activity).
/// `post_calls` counts POSTs so a test can assert the export is attempted
/// only once (memoized) across repeated ECIES/HMAC calls.
#[derive(Default)]
struct Always403 {
    post_calls: Arc<AtomicUsize>,
}

#[macros::async_trait]
impl HttpClient for Always403 {
    async fn get(
        &self,
        _url: String,
        _headers: Option<HashMap<String, String>>,
    ) -> Result<HttpResponse, HttpError> {
        Ok(forbidden())
    }
    async fn post(
        &self,
        _url: String,
        _headers: Option<HashMap<String, String>>,
        _body: Option<String>,
    ) -> Result<HttpResponse, HttpError> {
        self.post_calls.fetch_add(1, Ordering::SeqCst);
        Ok(forbidden())
    }
    async fn delete(
        &self,
        _url: String,
        _headers: Option<HashMap<String, String>>,
        _body: Option<String>,
    ) -> Result<HttpResponse, HttpError> {
        Ok(forbidden())
    }
}

fn forbidden() -> HttpResponse {
    HttpResponse {
        status: 403,
        body: "{\"message\":\"forbidden\"}".to_string(),
        headers: HashMap::new(),
    }
}

/// A Turnkey client backed by `http` whose every request is denied (403).
/// Uses a secp256k1 API keypair (supported without the `turnkey-p256`
/// feature).
fn deny_client(http: Arc<Always403>) -> Arc<TurnkeyClient> {
    let secp = Secp256k1::new();
    let sk = SecretKey::from_slice(&[0x11; 32]).unwrap();
    let pk = sk.public_key(&secp);
    let config = TurnkeyConfig {
        base_url: Some("https://turnkey.invalid".to_string()),
        organization_id: "test-org".to_string(),
        api_public_key: hex::encode(pk.serialize()),
        api_private_key: hex::encode(sk.secret_bytes()),
        wallet_id: "test-wallet".to_string(),
        network: Network::Regtest,
        account_number: Some(0),
        identity_public_key: None,
        retry: None,
        max_rps: None,
        proxy: None,
    };
    Arc::new(TurnkeyClient::new(&config, http).unwrap())
}

#[tokio::test]
async fn breez_signer_lazy_export_denied_reports_unavailable() {
    let signer = TurnkeyBreezSigner::new(
        deny_client(Arc::new(Always403::default())),
        Network::Regtest,
        0,
    );
    // The encryption key is exported lazily on first ECIES use. Under a
    // deny-export policy that export is rejected (403), surfaced as
    // EncryptionUnavailable rather than a panic or a generic error.
    match signer
        .encrypt_ecies(vec![1, 2, 3], "m/0'".to_string())
        .await
    {
        Err(SignerError::EncryptionUnavailable(_)) => {}
        other => panic!("expected EncryptionUnavailable, got {other:?}"),
    }
}

#[tokio::test]
async fn breez_signer_export_denial_is_memoized() {
    let http = Arc::new(Always403::default());
    let post_calls = http.post_calls.clone();
    let signer = TurnkeyBreezSigner::new(deny_client(http), Network::Regtest, 0);

    // First ECIES use attempts the export and is denied (403).
    assert!(matches!(
        signer
            .encrypt_ecies(vec![1, 2, 3], "m/0'".to_string())
            .await,
        Err(SignerError::EncryptionUnavailable(_))
    ));
    let after_first = post_calls.load(Ordering::SeqCst);
    assert!(after_first >= 1, "first ECIES use must attempt the export");

    // The denial is memoized, so neither a second ECIES call nor an HMAC
    // call re-exports: no further Turnkey requests are made.
    assert!(matches!(
        signer
            .encrypt_ecies(vec![4, 5, 6], "m/0'".to_string())
            .await,
        Err(SignerError::EncryptionUnavailable(_))
    ));
    assert!(matches!(
        signer.hmac_sha256(vec![7, 8, 9], "m/0'".to_string()).await,
        Err(SignerError::EncryptionUnavailable(_))
    ));
    assert_eq!(
        post_calls.load(Ordering::SeqCst),
        after_first,
        "a memoized denial must not trigger another export"
    );
}

/// Turnkey is asked to tweak a sent leaf away from the key it is held under
/// and towards the key derived from its new leaf id, naming the leaf by its
/// node id.
#[test]
fn a_sent_leaf_goes_to_turnkey_under_the_key_it_is_held_under() {
    use crate::signer::{ExternalLeafSigningKey, ExternalTransferLeafInput, ExternalTreeNodeId};

    let id = |id: &str| ExternalTreeNodeId { id: id.to_string() };
    let leaf = ExternalTransferLeafInput {
        node_id: id("leaf"),
        new_leaf_id: id("new"),
        signing_key: ExternalLeafSigningKey {
            derived_from: id("held"),
        },
        receiver_public_key: vec![2; 33],
    };

    let request = serde_json::to_value(super::transfer_leaf(&leaf).unwrap()).unwrap();

    assert_eq!(
        request,
        serde_json::json!({
            "leafId": "leaf",
            "oldLeafDerivation": { "signingLeaf": { "leafId": "held" } },
            "newLeafDerivation": { "signingLeaf": { "leafId": "new" } },
        })
    );
}

/// Turnkey takes an adaptor public key but no adaptor version, so it signs
/// version 1 adaptor signatures and a version 2 job never reaches it.
#[test]
fn turnkey_signs_only_version_1_adaptor_signatures() {
    use spark_wallet::{FrostAdaptor, FrostDerivation, FrostJob};

    let public_key = SecretKey::from_slice(&[3; 32])
        .unwrap()
        .public_key(&Secp256k1::new());
    let job = |v2| FrostJob {
        derivation: FrostDerivation::Identity,
        sighash: [7; 32],
        verifying_key: public_key,
        operator_commitments: std::collections::BTreeMap::new(),
        adaptor: Some(FrostAdaptor { public_key, v2 }),
    };

    let request = super::frost_job_to_request(&job(false)).unwrap();
    assert_eq!(
        request.adaptor_public_key,
        Some(hex::encode(public_key.serialize()))
    );
    assert!(super::frost_job_to_request(&job(true)).is_err());
}
