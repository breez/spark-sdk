use std::collections::HashMap;
use std::sync::Mutex;

use bitcoin::secp256k1::{Secp256k1, SecretKey};
use lightning_invoice::{Currency, InvoiceBuilder, PaymentSecret};
use macros::{async_test_all, test_all};
use platform_utils::{HttpClient, HttpError, HttpResponse};
use serde_json::{Value, json};

use super::*;
use crate::operator::rpc::spark::manifest_amount::Amount;
use crate::operator::rpc::spark::{
    FeeComponent, FeeRole, FeeSource, ManifestAmount, ManifestEdge, Network as ProtoNetwork,
};
use crate::operator::testing::unroutable_operator_pool;
use crate::quote::{receive_attestation_digest, verify_identity_signature};
use crate::session_store::{InMemorySessionStore, Session, SessionStore};
use crate::signer::testing::RecordingSparkSigner;
use crate::ssp::{RetryConfig, ServiceProviderConfig};

type Respond = Box<dyn Fn(&str, &Value, PublicKey) -> Value + Send + Sync>;

/// Plays the SSP for the wallet `identity`: answers each GraphQL operation
/// by name and records every request body.
struct ScriptedSsp {
    respond: Respond,
    identity: PublicKey,
    bodies: Mutex<Vec<Value>>,
}

impl ScriptedSsp {
    fn operations(&self) -> Vec<(String, Value)> {
        self.bodies
            .lock()
            .unwrap()
            .iter()
            .map(|body| {
                (
                    body["operationName"].as_str().unwrap().to_string(),
                    body["variables"]["input"].clone(),
                )
            })
            .collect()
    }
}

#[macros::async_trait]
impl HttpClient for ScriptedSsp {
    async fn get(
        &self,
        _url: String,
        _headers: Option<HashMap<String, String>>,
    ) -> Result<HttpResponse, HttpError> {
        Err(HttpError::Builder("the SSP is only posted to".to_string()))
    }

    async fn post(
        &self,
        _url: String,
        _headers: Option<HashMap<String, String>>,
        body: Option<String>,
    ) -> Result<HttpResponse, HttpError> {
        let body: Value = serde_json::from_str(&body.unwrap_or_default()).unwrap();
        let response = (self.respond)(
            body["operationName"].as_str().unwrap(),
            &body,
            self.identity,
        );
        self.bodies.lock().unwrap().push(body);
        Ok(HttpResponse {
            status: 200,
            body: response.to_string(),
            headers: HashMap::new(),
        })
    }

    async fn delete(
        &self,
        _url: String,
        _headers: Option<HashMap<String, String>>,
        _body: Option<String>,
    ) -> Result<HttpResponse, HttpError> {
        Err(HttpError::Builder("the SSP is only posted to".to_string()))
    }
}

const SSP_SEED: u8 = 0x51;

fn key(seed: u8) -> PublicKey {
    SecretKey::from_slice(&[seed; 32])
        .unwrap()
        .public_key(&Secp256k1::new())
}

fn sats(value: u64) -> ManifestAmount {
    ManifestAmount {
        amount: Some(Amount::Sats(value)),
    }
}

/// A 2,000 sat markup on a 100,000 sat net receive for `receiver`.
#[test_all]
fn a_manifest_is_read_only_in_the_format_it_was_written() {
    let bytes = quote_paying(key(0x11), ProtoNetwork::Regtest, 10_000);
    assert!(decode_manifest_bytes(&bytes).is_ok());

    let mut future = TransferManifest::decode(bytes.as_slice()).unwrap();
    future.version = 2;
    assert!(decode_manifest_bytes(&future.encode_to_vec()).is_err());
}

#[test_all]
fn a_manifest_holding_an_unknown_field_is_refused() {
    let mut bytes = quote_paying(key(0x11), ProtoNetwork::Regtest, 10_000);
    // Field 15, varint 1: a field this wallet's proto doesn't have.
    bytes.extend_from_slice(&[0x78, 0x01]);
    assert!(TransferManifest::decode(bytes.as_slice()).is_ok());
    assert!(decode_manifest_bytes(&bytes).is_err());
}

fn net_quote(receiver: PublicKey, network: ProtoNetwork) -> Vec<u8> {
    quote_paying(receiver, network, 100_000)
}

/// A 2,000 sat markup on top of `receiver_sats` for `receiver`.
fn quote_paying(receiver: PublicKey, network: ProtoNetwork, receiver_sats: u64) -> Vec<u8> {
    let ssp = key(SSP_SEED).serialize().to_vec();
    let affiliate = key(0x52).serialize().to_vec();
    let edge = |to: Vec<u8>, amount| ManifestEdge {
        sender_identity_public_key: ssp.clone(),
        receiver_identity_public_key: to,
        amount: Some(sats(amount)),
    };
    let expiry = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs()
        + 600;
    TransferManifest {
        version: 1,
        transfer_id: "0197f9a0-0000-7000-8000-000000000001".to_string(),
        network: network.into(),
        edges: vec![
            edge(receiver.serialize().to_vec(), receiver_sats),
            edge(affiliate.clone(), 2_000),
        ],
        fees: vec![FeeComponent {
            source: FeeSource::PartnerMarkup.into(),
            role: FeeRole::Affiliate.into(),
            amount: Some(sats(2_000)),
            receiver_identity_public_key: affiliate,
        }],
        quote_expiry_time: Some(prost_types::Timestamp {
            seconds: i64::try_from(expiry).unwrap(),
            nanos: 0,
        }),
        ..Default::default()
    }
    .encode_to_vec()
}

fn quote_response(manifest: &[u8]) -> Value {
    json!({"data": {"lightning_receive_quote": {
        "issued_quote": {
            "serialized_manifest": hex::encode(manifest),
            "issuer_signature": "3044",
        },
        "attribution_status": "ATTRIBUTED",
    }}})
}

/// The SSP's invoice for whatever hash and amount the request names.
fn receive_response(body: &Value) -> Value {
    let input = &body["variables"]["input"];
    let payment_hash = sha256::Hash::from_str(input["payment_hash"].as_str().unwrap()).unwrap();
    let amount_sats = input["amount_sats"].as_u64().unwrap();
    let secp = Secp256k1::new();
    let node_key = SecretKey::from_slice(&[0x11; 32]).unwrap();
    let invoice = InvoiceBuilder::new(Currency::Regtest)
        .description("test".to_string())
        .payment_hash(payment_hash)
        .payment_secret(PaymentSecret([0x22; 32]))
        .duration_since_epoch(Duration::from_secs(1_700_000_000))
        .min_final_cltv_expiry_delta(144)
        .expiry_time(Duration::from_secs(u64::from(DEFAULT_RECEIVE_EXPIRY_SECS)))
        .amount_milli_satoshis(amount_sats * 1000)
        .build_signed(|m| secp.sign_ecdsa_recoverable(m, &node_key))
        .unwrap();
    let amount = json!({"__typename": "CurrencyAmount", "original_value": amount_sats,
        "original_unit": "SATOSHI", "preferred_currency_unit": "USD",
        "preferred_currency_value_rounded": 0});
    json!({"data": {"request_lightning_receive": {"request": {
        "__typename": "LightningReceiveRequest", "id": "LightningReceiveRequest:1",
        "created_at": "2026-10-13T00:00:00Z", "updated_at": "2026-10-13T00:00:00Z",
        "network": "REGTEST", "lightning_request_status": "INVOICE_CREATED",
        "invoice": {"__typename": "Invoice", "encoded_invoice": invoice.to_string(),
            "bitcoin_network": "REGTEST", "payment_hash": payment_hash.to_string(),
            "amount": amount, "created_at": "2026-10-13T00:00:00Z",
            "invoice_expired_at": "2026-11-13T00:00:00Z", "memo": null},
        "transfer": null, "lightning_receive_payment_preimage": null,
        "receiver_identity_public_key": null}}}})
}

fn refusal() -> Value {
    json!({"data": null, "errors": [{"message": "malformed quote"}]})
}

async fn service(respond: Respond) -> (LightningService, Arc<ScriptedSsp>, PublicKey) {
    let signer: Arc<dyn SparkSigner> = Arc::new(RecordingSparkSigner::new());
    let identity = signer.get_identity_public_key().await.unwrap();
    let ssp_key = key(SSP_SEED);
    // A live session, so no request has to authenticate.
    let session_store = Arc::new(InMemorySessionStore::default());
    session_store
        .set_session(
            &ssp_key,
            Session {
                token: "token".to_string(),
                expiration: u64::MAX / 2,
                refresh_token: None,
                refresh_token_expiration: None,
            },
        )
        .await
        .unwrap();
    let ssp = Arc::new(ScriptedSsp {
        respond,
        identity,
        bodies: Mutex::default(),
    });
    let ssp_client = Arc::new(ServiceProvider::new_with_client(
        ServiceProviderConfig {
            base_url: "http://ssp.invalid".to_string(),
            schema_endpoint: Some("graphql/spark/rc".to_string()),
            identity_public_key: ssp_key,
            user_agent: None,
            retry_config: RetryConfig {
                max_retries: 0,
                base_delay_ms: 1,
                max_delay_ms: 1,
            },
        },
        Arc::clone(&signer),
        session_store,
        None,
        Arc::clone(&ssp) as Arc<dyn HttpClient>,
    ));
    let operator_pool = unroutable_operator_pool(&signer).await;
    let transfer_service = Arc::new(TransferService::new(
        Arc::clone(&signer),
        Network::Regtest,
        1,
        Arc::clone(&operator_pool),
        None,
        false,
    ));
    let service = LightningService::new(
        operator_pool,
        ssp_client,
        Network::Regtest,
        signer,
        transfer_service,
        1,
        None,
    );
    (service, ssp, identity)
}

async fn receive(service: &LightningService, basis: Option<ReceiveAmountBasis>) {
    // The pool's operator listens nowhere, so the receive stops at the
    // preimage share store, after every SSP call it makes.
    let result = service
        .create_lightning_invoice(
            100_000,
            None,
            InvoicePreimage::FromSigner,
            None,
            false,
            None,
            basis,
        )
        .await;
    assert!(
        matches!(result, Err(ServiceError::PreimageShareStoreFailed(_))),
        "{result:?}"
    );
}

#[async_test_all]
async fn a_quoted_receive_invoices_the_gross_and_attests_to_it() {
    let (service, ssp, me) = service(Box::new(move |op, body, identity| match op {
        "LightningReceiveQuote" => quote_response(&net_quote(identity, ProtoNetwork::Regtest)),
        "RequestLightningReceive" => receive_response(body),
        other => panic!("unexpected {other}"),
    }))
    .await;

    receive(&service, Some(ReceiveAmountBasis::Net)).await;

    let operations = ssp.operations();
    assert_eq!(operations.len(), 2, "{operations:?}");
    let (quote_op, quote_input) = &operations[0];
    assert_eq!(quote_op, "LightningReceiveQuote");
    assert_eq!(quote_input["amount_basis"], "NET");
    assert_eq!(quote_input["receiver_identity_pubkey"], Value::Null);
    let (_, request) = &operations[1];
    assert_eq!(
        request["amount_sats"], 102_000,
        "the invoice is for the gross"
    );
    let committed = &request["committed_quote"];
    let manifest = hex::decode(committed["serialized_manifest"].as_str().unwrap()).unwrap();
    let payment_hash: [u8; 32] = hex::decode(request["payment_hash"].as_str().unwrap())
        .unwrap()
        .try_into()
        .unwrap();
    verify_identity_signature(
        &receive_attestation_digest(&manifest, &payment_hash).unwrap(),
        &hex::decode(committed["attestor_signature"].as_str().unwrap()).unwrap(),
        &me,
    )
    .expect("the attestation verifies under the wallet's identity key");
}

/// A quote without a partner fee is not committed: the invoice is the
/// plain one an unquoted receive gets.
#[async_test_all]
async fn a_quote_without_a_partner_fee_is_not_used() {
    let (service, ssp, _) = service(Box::new(move |op, body, identity| match op {
        "LightningReceiveQuote" => {
            let receiver = identity;
            let mut feeless =
                TransferManifest::decode(net_quote(receiver, ProtoNetwork::Regtest).as_slice())
                    .unwrap();
            feeless.edges.truncate(1);
            feeless.fees.clear();
            quote_response(&feeless.encode_to_vec())
        }
        "RequestLightningReceive" => receive_response(body),
        other => panic!("unexpected {other}"),
    }))
    .await;

    receive(&service, Some(ReceiveAmountBasis::Net)).await;

    let operations = ssp.operations();
    assert_eq!(operations.len(), 2, "{operations:?}");
    let (_, request) = &operations[1];
    assert!(request.get("committed_quote").is_none());
    assert_eq!(request["amount_sats"], 100_000);
}

/// The receive attempted with `respond` answering its SSP calls: the
/// SSP operations it made and how it ended.
async fn attempted_receive(
    respond: impl Fn(&str, &Value, PublicKey) -> Value + Send + Sync + 'static,
) -> (
    Vec<(String, Value)>,
    Result<LightningReceivePayment, ServiceError>,
) {
    let (service, ssp, _) = service(Box::new(move |op, body, identity| {
        respond(op, body, identity)
    }))
    .await;
    let result = service
        .create_lightning_invoice(
            100_000,
            None,
            InvoicePreimage::FromSigner,
            None,
            false,
            None,
            Some(ReceiveAmountBasis::Net),
        )
        .await;
    (ssp.operations(), result)
}

fn with_status(mut response: Value, status: &str) -> Value {
    response["data"]["lightning_receive_quote"]["attribution_status"] = json!(status);
    response
}

#[async_test_all]
async fn a_refused_commit_fails_the_receive() {
    let (operations, result) = attempted_receive(|op, _, me| match op {
        "LightningReceiveQuote" => quote_response(&net_quote(me, ProtoNetwork::Regtest)),
        "RequestLightningReceive" => refusal(),
        other => panic!("unexpected {other}"),
    })
    .await;
    assert!(result.is_err(), "{result:?}");
    assert_eq!(operations.len(), 2, "no unquoted retry: {operations:?}");
}

#[async_test_all]
async fn a_quote_for_another_network_fails_the_receive() {
    let (operations, result) = attempted_receive(|op, body, me| match op {
        "LightningReceiveQuote" => quote_response(&net_quote(me, ProtoNetwork::Mainnet)),
        "RequestLightningReceive" => receive_response(body),
        other => panic!("unexpected {other}"),
    })
    .await;
    assert!(result.is_err(), "{result:?}");
    assert_eq!(operations.len(), 1, "{operations:?}");
}

#[async_test_all]
async fn a_quote_the_ssp_cannot_issue_fails_the_receive() {
    let (operations, result) = attempted_receive(|op, body, _| match op {
        "LightningReceiveQuote" => refusal(),
        "RequestLightningReceive" => receive_response(body),
        other => panic!("unexpected {other}"),
    })
    .await;
    assert!(result.is_err(), "{result:?}");
    assert_eq!(operations.len(), 1, "{operations:?}");
}

/// An affiliate the SSP doesn't know is one charging no fee: the receive
/// goes on unquoted, without asking again.
#[async_test_all]
async fn an_unregistered_affiliate_receives_unquoted() {
    let (operations, result) = attempted_receive(|op, body, me| match op {
        "LightningReceiveQuote" => {
            let mut feeless =
                TransferManifest::decode(net_quote(me, ProtoNetwork::Regtest).as_slice()).unwrap();
            feeless.edges.truncate(1);
            feeless.fees.clear();
            with_status(
                quote_response(&feeless.encode_to_vec()),
                "UNKNOWN_AFFILIATE",
            )
        }
        "RequestLightningReceive" => receive_response(body),
        other => panic!("unexpected {other}"),
    })
    .await;
    assert!(
        matches!(result, Err(ServiceError::PreimageShareStoreFailed(_))),
        "{result:?}"
    );
    let names: Vec<&str> = operations.iter().map(|(op, _)| op.as_str()).collect();
    assert_eq!(names, ["LightningReceiveQuote", "RequestLightningReceive"]);
    assert!(operations[1].1.get("committed_quote").is_none());
}

/// A rejected partner token is asked about once more, and a quote priced
/// after that is used.
#[async_test_all]
async fn a_rejected_partner_token_is_retried_once() {
    let asked = Arc::new(Mutex::new(0));
    let asked_in = Arc::clone(&asked);
    let (operations, result) = attempted_receive(move |op, body, me| match op {
        "LightningReceiveQuote" => {
            let mut asked = asked_in.lock().unwrap();
            *asked += 1;
            let response = quote_response(&net_quote(me, ProtoNetwork::Regtest));
            if *asked == 1 {
                with_status(response, "TOKEN_INVALID")
            } else {
                response
            }
        }
        "RequestLightningReceive" => receive_response(body),
        other => panic!("unexpected {other}"),
    })
    .await;
    assert!(
        matches!(result, Err(ServiceError::PreimageShareStoreFailed(_))),
        "{result:?}"
    );
    let names: Vec<&str> = operations.iter().map(|(op, _)| op.as_str()).collect();
    assert_eq!(
        names,
        [
            "LightningReceiveQuote",
            "LightningReceiveQuote",
            "RequestLightningReceive"
        ]
    );
    assert!(!operations[2].1["committed_quote"].is_null());
}

#[async_test_all]
async fn a_receive_attested_for_another_payee_takes_the_fee_from_the_gross() {
    let payee = key(0x60);
    let (service, ssp, me) = service(Box::new(move |op, body, _| match op {
        "LightningReceiveQuote" => {
            quote_response(&quote_paying(payee, ProtoNetwork::Regtest, 98_000))
        }
        "RequestLightningReceive" => receive_response(body),
        other => panic!("unexpected {other}"),
    }))
    .await;

    let result = service
        .create_lightning_invoice(
            100_000,
            None,
            InvoicePreimage::FromSigner,
            None,
            false,
            Some(payee),
            Some(ReceiveAmountBasis::Gross),
        )
        .await;
    assert!(
        matches!(result, Err(ServiceError::PreimageShareStoreFailed(_))),
        "{result:?}"
    );

    let operations = ssp.operations();
    assert_eq!(operations.len(), 2, "{operations:?}");
    let (_, quote_input) = &operations[0];
    assert_eq!(quote_input["amount_basis"], "GROSS");
    let payee_hex = hex::encode(payee.serialize());
    assert_eq!(quote_input["receiver_identity_pubkey"], payee_hex.as_str());
    let (_, request) = &operations[1];
    assert_eq!(request["amount_sats"], 100_000, "the invoice is the gross");
    assert_eq!(request["receiver_identity_pubkey"], payee_hex.as_str());
    let committed = &request["committed_quote"];
    let manifest = hex::decode(committed["serialized_manifest"].as_str().unwrap()).unwrap();
    let payment_hash: [u8; 32] = hex::decode(request["payment_hash"].as_str().unwrap())
        .unwrap()
        .try_into()
        .unwrap();
    verify_identity_signature(
        &receive_attestation_digest(&manifest, &payment_hash).unwrap(),
        &hex::decode(committed["attestor_signature"].as_str().unwrap()).unwrap(),
        &me,
    )
    .expect("the attestor, not the payee, signs the attestation");
}

#[async_test_all]
async fn a_quoted_hodl_receive_attests_over_the_callers_payment_hash() {
    let (service, ssp, me) = service(Box::new(move |op, body, identity| match op {
        "LightningReceiveQuote" => quote_response(&net_quote(identity, ProtoNetwork::Regtest)),
        "RequestLightningReceive" => receive_response(body),
        other => panic!("unexpected {other}"),
    }))
    .await;
    let payment_hash = sha256::Hash::hash(b"caller's preimage");

    // A HODL receive stores no preimage share, so it reaches no operator.
    let payment = service
        .create_lightning_invoice(
            100_000,
            None,
            InvoicePreimage::Hodl(payment_hash),
            None,
            false,
            None,
            Some(ReceiveAmountBasis::Net),
        )
        .await
        .unwrap();

    assert_eq!(
        payment.quote_fee,
        Some(ReceiveQuoteFee {
            flat_sats: 2_000,
            rate_bps: 0
        })
    );
    let operations = ssp.operations();
    assert_eq!(operations.len(), 2, "{operations:?}");
    let (_, request) = &operations[1];
    assert_eq!(request["amount_sats"], 102_000);
    assert_eq!(request["payment_hash"], payment_hash.to_string());
    let committed = &request["committed_quote"];
    let manifest = hex::decode(committed["serialized_manifest"].as_str().unwrap()).unwrap();
    verify_identity_signature(
        &receive_attestation_digest(&manifest, &payment_hash.to_byte_array()).unwrap(),
        &hex::decode(committed["attestor_signature"].as_str().unwrap()).unwrap(),
        &me,
    )
    .expect("the attestation covers the caller's payment hash");
}

#[async_test_all]
async fn a_quoted_hodl_receive_can_pay_another_wallet() {
    let payee = key(0x61);
    let (service, ssp, me) = service(Box::new(move |op, body, _| match op {
        "LightningReceiveQuote" => {
            quote_response(&quote_paying(payee, ProtoNetwork::Regtest, 98_000))
        }
        "RequestLightningReceive" => receive_response(body),
        other => panic!("unexpected {other}"),
    }))
    .await;
    let payment_hash = sha256::Hash::hash(b"the payee's preimage");

    service
        .create_lightning_invoice(
            100_000,
            None,
            InvoicePreimage::Hodl(payment_hash),
            None,
            false,
            Some(payee),
            Some(ReceiveAmountBasis::Gross),
        )
        .await
        .unwrap();

    let operations = ssp.operations();
    assert_eq!(operations.len(), 2, "{operations:?}");
    let payee_hex = hex::encode(payee.serialize());
    assert_eq!(
        operations[0].1["receiver_identity_pubkey"],
        payee_hex.as_str()
    );
    let (_, request) = &operations[1];
    assert_eq!(request["receiver_identity_pubkey"], payee_hex.as_str());
    assert_eq!(request["payment_hash"], payment_hash.to_string());
    let committed = &request["committed_quote"];
    let manifest = hex::decode(committed["serialized_manifest"].as_str().unwrap()).unwrap();
    verify_identity_signature(
        &receive_attestation_digest(&manifest, &payment_hash.to_byte_array()).unwrap(),
        &hex::decode(committed["attestor_signature"].as_str().unwrap()).unwrap(),
        &me,
    )
    .expect("the creator, not the payee, signs the attestation");
}

#[async_test_all]
async fn a_quoted_receive_attests_over_the_hash_of_the_callers_preimage() {
    let (service, ssp, me) = service(Box::new(move |op, body, identity| match op {
        "LightningReceiveQuote" => quote_response(&net_quote(identity, ProtoNetwork::Regtest)),
        "RequestLightningReceive" => receive_response(body),
        other => panic!("unexpected {other}"),
    }))
    .await;
    let preimage = Preimage::try_from(vec![0x07; 32]).unwrap();
    let payment_hash = preimage.compute_hash();

    // The pool's operator listens nowhere, so the receive stops at the
    // preimage share store, after every SSP call it makes.
    let result = service
        .create_lightning_invoice(
            100_000,
            None,
            InvoicePreimage::FromCaller(preimage),
            None,
            false,
            None,
            Some(ReceiveAmountBasis::Net),
        )
        .await;

    assert!(
        matches!(result, Err(ServiceError::PreimageShareStoreFailed(_))),
        "{result:?}"
    );
    let operations = ssp.operations();
    assert_eq!(operations.len(), 2, "{operations:?}");
    let (_, request) = &operations[1];
    assert_eq!(request["payment_hash"], payment_hash.to_string());
    let committed = &request["committed_quote"];
    let manifest = hex::decode(committed["serialized_manifest"].as_str().unwrap()).unwrap();
    verify_identity_signature(
        &receive_attestation_digest(&manifest, &payment_hash.to_byte_array()).unwrap(),
        &hex::decode(committed["attestor_signature"].as_str().unwrap()).unwrap(),
        &me,
    )
    .expect("the attestation covers the hash of the caller's preimage");
}

#[async_test_all]
async fn a_receive_with_a_spark_address_asks_for_no_quote() {
    let (service, ssp, _) = service(Box::new(|op, body, _| match op {
        "RequestLightningReceive" => receive_response(body),
        other => panic!("unexpected {other}"),
    }))
    .await;

    let _ = service
        .create_lightning_invoice(
            100_000,
            None,
            InvoicePreimage::FromSigner,
            None,
            true,
            None,
            Some(ReceiveAmountBasis::Net),
        )
        .await;

    let operations = ssp.operations();
    assert_eq!(operations.len(), 1, "{operations:?}");
    assert!(operations[0].1.get("committed_quote").is_none());
    assert_eq!(operations[0].1["include_spark_address"], true);
}

#[async_test_all]
async fn an_unquoted_receive_asks_for_no_quote() {
    let (service, ssp, _) = service(Box::new(|op, body, _| match op {
        "RequestLightningReceive" => receive_response(body),
        other => panic!("unexpected {other}"),
    }))
    .await;

    receive(&service, None).await;

    let operations = ssp.operations();
    assert_eq!(operations.len(), 1, "{operations:?}");
    assert!(operations[0].1.get("committed_quote").is_none());
}

// ─── quoted sends ─────────────────────────────────────────────────────

const PARTNER_SEED: u8 = 0x53;
const INVOICE_MSATS: u64 = 100_000_000;

fn bolt11(payment_hash: sha256::Hash, amount_msats: Option<u64>) -> String {
    let secp = Secp256k1::new();
    let node_key = SecretKey::from_slice(&[0x11; 32]).unwrap();
    let builder = InvoiceBuilder::new(Currency::Regtest)
        .description("test".to_string())
        .payment_hash(payment_hash)
        .payment_secret(PaymentSecret([0x22; 32]))
        .duration_since_epoch(Duration::from_secs(1_700_000_000))
        .min_final_cltv_expiry_delta(144);
    match amount_msats {
        Some(msats) => builder
            .amount_milli_satoshis(msats)
            .build_signed(|m| secp.sign_ecdsa_recoverable(m, &node_key))
            .unwrap()
            .to_string(),
        None => builder
            .build_signed(|m| secp.sign_ecdsa_recoverable(m, &node_key))
            .unwrap()
            .to_string(),
    }
}

/// The SSP's split of a 100,000 sat send by `sender`: 100,500 to the SSP,
/// covering the payment and its fees, and a 1,000 sat partner markup.
fn send_manifest(sender: PublicKey, expires_in_secs: i64) -> Vec<u8> {
    let edge = |to: PublicKey, amount| ManifestEdge {
        sender_identity_public_key: sender.serialize().to_vec(),
        receiver_identity_public_key: to.serialize().to_vec(),
        amount: Some(sats(amount)),
    };
    let now = i64::try_from(
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_secs(),
    )
    .unwrap();
    TransferManifest {
        version: 1,
        transfer_id: "0197f9a0-0000-7000-8000-000000000002".to_string(),
        network: ProtoNetwork::Regtest.into(),
        edges: vec![edge(key(SSP_SEED), 100_500), edge(key(PARTNER_SEED), 1_000)],
        fees: vec![FeeComponent {
            source: FeeSource::PartnerMarkup.into(),
            role: FeeRole::Partner.into(),
            amount: Some(sats(1_000)),
            receiver_identity_public_key: key(PARTNER_SEED).serialize().to_vec(),
        }],
        quote_expiry_time: Some(prost_types::Timestamp {
            seconds: now + expires_in_secs,
            nanos: 0,
        }),
        ..Default::default()
    }
    .encode_to_vec()
}

/// The issuer signature the SSP makes over a send quote.
fn issue(signer_seed: u8, manifest: &[u8], payment_hash: sha256::Hash, msats: u64) -> Vec<u8> {
    let digest = send_issuance_digest(manifest, &payment_hash.to_byte_array(), msats).unwrap();
    Secp256k1::new()
        .sign_ecdsa(
            &bitcoin::secp256k1::Message::from_digest(digest),
            &SecretKey::from_slice(&[signer_seed; 32]).unwrap(),
        )
        .serialize_der()
        .to_vec()
}

fn send_quote_response(manifest: &[u8], signature: &[u8], payment_msats: u64) -> Value {
    json!({"data": {"lightning_send_quote": {
        "issued_quote": {
            "serialized_manifest": hex::encode(manifest),
            "issuer_signature": hex::encode(signature),
        },
        "attribution_status": "ATTRIBUTED",
        "payment_msats": payment_msats,
    }}})
}

/// A service whose SSP answers a send quote with `manifest`, signed by the
/// key seeded `signer_seed` for `signed_msats`.
async fn quoting_service(
    manifest: impl Fn(PublicKey) -> Vec<u8> + Send + Sync + 'static,
    signer_seed: u8,
    signed_msats: u64,
) -> (LightningService, PublicKey, sha256::Hash) {
    let payment_hash = sha256::Hash::hash(b"quoted send");
    let (service, _, me) = service(Box::new(move |op, _, identity| match op {
        "LightningSendQuote" => {
            let manifest = manifest(identity);
            let signature = issue(signer_seed, &manifest, payment_hash, signed_msats);
            send_quote_response(&manifest, &signature, signed_msats)
        }
        other => panic!("unexpected {other}"),
    }))
    .await;
    (service, me, payment_hash)
}

#[async_test_all]
async fn a_send_quote_the_ssp_signed_for_this_invoice_is_accepted() {
    let (service, _, payment_hash) =
        quoting_service(|me| send_manifest(me, 600), SSP_SEED, INVOICE_MSATS).await;

    let quote = service
        .fetch_lightning_send_quote(
            &bolt11(payment_hash, Some(INVOICE_MSATS)),
            SendQuoteAmount::Invoice,
            None,
        )
        .await
        .unwrap();

    assert_eq!(quote.amount_sats, 100_000);
    assert_eq!(quote.amount_to_send, None);
    assert_eq!(quote.total_sats, 101_500);
    assert_eq!(quote.payment_hash, payment_hash);
    assert_eq!(
        quote.transfer_id.to_string(),
        "0197f9a0-0000-7000-8000-000000000002"
    );
    let buckets: Vec<(PublicKey, u64)> = quote
        .buckets
        .iter()
        .map(|b| (b.receiver_identity_public_key, b.amount_sats))
        .collect();
    assert_eq!(
        buckets,
        vec![(key(SSP_SEED), 100_500), (key(PARTNER_SEED), 1_000)]
    );
}

/// An expired quote still verifies, so a send prepared under it can be
/// quoted again on the same terms, but it can no longer be committed.
#[async_test_all]
async fn an_expired_send_quote_verifies_but_is_not_committable() {
    let (service, me, payment_hash) =
        quoting_service(|me| send_manifest(me, 600), SSP_SEED, INVOICE_MSATS).await;
    let manifest = send_manifest(me, -1);
    let issued_quote = IssuedQuote {
        issuer_signature: issue(SSP_SEED, &manifest, payment_hash, INVOICE_MSATS),
        serialized_manifest: manifest,
    };

    let quote = service
        .verify_lightning_send_quote(
            &bolt11(payment_hash, Some(INVOICE_MSATS)),
            &issued_quote,
            INVOICE_MSATS,
            SendQuoteAmount::Invoice,
        )
        .await
        .unwrap();

    assert_eq!(quote.total_sats, 101_500);
    assert_eq!(quote.check_unexpired(), Err(QuoteError::Expired));
}

#[async_test_all]
async fn a_send_quote_carries_a_partner_fee_only_with_a_markup() {
    let (service, me, payment_hash) =
        quoting_service(|me| send_manifest(me, 600), SSP_SEED, INVOICE_MSATS).await;
    let verify = |manifest: Vec<u8>| {
        let issued_quote = IssuedQuote {
            issuer_signature: issue(SSP_SEED, &manifest, payment_hash, INVOICE_MSATS),
            serialized_manifest: manifest,
        };
        let service = &service;
        async move {
            service
                .verify_lightning_send_quote(
                    &bolt11(payment_hash, Some(INVOICE_MSATS)),
                    &issued_quote,
                    INVOICE_MSATS,
                    SendQuoteAmount::Invoice,
                )
                .await
                .unwrap()
        }
    };
    assert!(verify(send_manifest(me, 600)).await.carries_partner_fee());

    let mut feeless = TransferManifest::decode(send_manifest(me, 600).as_slice()).unwrap();
    feeless.edges.truncate(1);
    feeless.fees.clear();
    assert!(!verify(feeless.encode_to_vec()).await.carries_partner_fee());
}

async fn assert_quote_refused(
    manifest: impl Fn(PublicKey) -> Vec<u8> + Send + Sync + 'static,
    signer_seed: u8,
    signed_msats: u64,
    invoice_msats: Option<u64>,
    amount_sats: Option<u64>,
) {
    let (service, _, payment_hash) = quoting_service(manifest, signer_seed, signed_msats).await;
    let result = service
        .fetch_lightning_send_quote(
            &bolt11(payment_hash, invoice_msats),
            amount_sats.map_or(SendQuoteAmount::Invoice, SendQuoteAmount::Payment),
            None,
        )
        .await;
    assert!(result.is_err(), "{result:?}");
}

// The issuer signature binds the amount, so a quote priced for one amount
// cannot be committed against another.
#[async_test_all]
async fn a_send_quote_signed_for_another_amount_is_refused() {
    assert_quote_refused(
        |me| send_manifest(me, 600),
        SSP_SEED,
        1_000,
        Some(INVOICE_MSATS),
        None,
    )
    .await;
}

#[async_test_all]
async fn a_send_quote_signed_by_another_key_is_refused() {
    assert_quote_refused(
        |me| send_manifest(me, 600),
        0x77,
        INVOICE_MSATS,
        Some(INVOICE_MSATS),
        None,
    )
    .await;
}

#[async_test_all]
async fn an_expired_send_quote_is_refused() {
    assert_quote_refused(
        |me| send_manifest(me, -1),
        SSP_SEED,
        INVOICE_MSATS,
        Some(INVOICE_MSATS),
        None,
    )
    .await;
}

#[async_test_all]
async fn a_send_quote_debiting_another_wallet_is_refused() {
    assert_quote_refused(
        |_| send_manifest(key(0x78), 600),
        SSP_SEED,
        INVOICE_MSATS,
        Some(INVOICE_MSATS),
        None,
    )
    .await;
}

#[async_test_all]
async fn an_amountless_invoice_is_not_quoted_without_an_amount() {
    assert_quote_refused(
        |me| send_manifest(me, 600),
        SSP_SEED,
        INVOICE_MSATS,
        None,
        None,
    )
    .await;
}

#[async_test_all]
async fn an_amount_beside_the_invoices_own_is_refused() {
    assert_quote_refused(
        |me| send_manifest(me, 600),
        SSP_SEED,
        INVOICE_MSATS,
        Some(INVOICE_MSATS),
        Some(99_999),
    )
    .await;
}

/// A send quote whose SSP prices `payment_msats`, recording what each
/// quote request asked for.
async fn amountless_quoting_service(
    payment_msats: u64,
) -> (LightningService, Arc<ScriptedSsp>, sha256::Hash) {
    let payment_hash = sha256::Hash::hash(b"quoted send");
    let (service, ssp, _) = service(Box::new(move |op, _, identity| match op {
        "LightningSendQuote" => {
            let manifest = send_manifest(identity, 600);
            let signature = issue(SSP_SEED, &manifest, payment_hash, payment_msats);
            send_quote_response(&manifest, &signature, payment_msats)
        }
        other => panic!("unexpected {other}"),
    }))
    .await;
    (service, ssp, payment_hash)
}

#[async_test_all]
async fn a_total_is_quoted_gross_and_pays_what_is_left_after_fees() {
    let (service, ssp, payment_hash) = amountless_quoting_service(INVOICE_MSATS).await;

    let quote = service
        .fetch_lightning_send_quote(
            &bolt11(payment_hash, None),
            SendQuoteAmount::Total(101_500),
            None,
        )
        .await
        .unwrap();

    let (_, input) = &ssp.operations()[0];
    assert_eq!(input["amount_basis"], "GROSS");
    assert_eq!(input["amount_sats"], 101_500);
    assert_eq!(quote.total_sats, 101_500);
    assert_eq!(quote.amount_to_send, Some(100_000));
}

#[async_test_all]
async fn a_quote_spending_other_than_the_total_is_refused() {
    let (service, _, payment_hash) = amountless_quoting_service(INVOICE_MSATS).await;

    let result = service
        .fetch_lightning_send_quote(
            &bolt11(payment_hash, None),
            SendQuoteAmount::Total(101_000),
            None,
        )
        .await;

    assert!(result.is_err(), "{result:?}");
}

#[async_test_all]
async fn a_total_on_an_invoice_with_its_own_amount_pays_the_invoice() {
    let (service, ssp, payment_hash) = amountless_quoting_service(INVOICE_MSATS).await;

    let quote = service
        .fetch_lightning_send_quote(
            &bolt11(payment_hash, Some(INVOICE_MSATS)),
            SendQuoteAmount::Total(101_500),
            None,
        )
        .await
        .unwrap();

    let (_, input) = &ssp.operations()[0];
    assert_eq!(input["amount_basis"], "GROSS");
    assert_eq!(input["amount_sats"], 101_500);
    assert_eq!(quote.total_sats, 101_500);
    assert_eq!(quote.payment_msats, INVOICE_MSATS);
    assert_eq!(quote.amount_to_send, None);
}

#[async_test_all]
async fn a_total_overpaying_an_invoice_with_its_own_amount_is_refused() {
    let (service, _, payment_hash) = amountless_quoting_service(INVOICE_MSATS).await;

    let result = service
        .fetch_lightning_send_quote(
            &bolt11(payment_hash, Some(INVOICE_MSATS - 1_000)),
            SendQuoteAmount::Total(101_500),
            None,
        )
        .await;

    assert!(result.is_err(), "{result:?}");
}

#[async_test_all]
async fn a_quote_commits_the_transfer_asked_for() {
    let (service, ssp, payment_hash) = amountless_quoting_service(INVOICE_MSATS).await;
    let invoice = bolt11(payment_hash, Some(INVOICE_MSATS));
    let asked = TransferId::from_str("0197f9a0-0000-7000-8000-000000000002").unwrap();

    let quote = service
        .fetch_lightning_send_quote(&invoice, SendQuoteAmount::Invoice, Some(&asked))
        .await
        .unwrap();
    assert_eq!(quote.transfer_id, asked);
    assert_eq!(ssp.operations()[0].1["transfer_id"], asked.to_string());

    // The scripted SSP commits its own transfer whatever it is asked.
    let other = TransferId::generate();
    let result = service
        .fetch_lightning_send_quote(&invoice, SendQuoteAmount::Invoice, Some(&other))
        .await;
    assert!(result.is_err(), "{result:?}");
}

#[async_test_all]
async fn an_amountless_invoice_is_quoted_for_the_amount_sent() {
    let payment_hash = sha256::Hash::hash(b"quoted send");
    let (service, ssp, _) = service(Box::new(move |op, _, identity| match op {
        "LightningSendQuote" => {
            let manifest = send_manifest(identity, 600);
            let signature = issue(SSP_SEED, &manifest, payment_hash, INVOICE_MSATS);
            send_quote_response(&manifest, &signature, INVOICE_MSATS)
        }
        other => panic!("unexpected {other}"),
    }))
    .await;

    let quote = service
        .fetch_lightning_send_quote(
            &bolt11(payment_hash, None),
            SendQuoteAmount::Payment(100_000),
            None,
        )
        .await
        .unwrap();

    assert_eq!(ssp.operations()[0].1["amount_sats"], 100_000);
    assert_eq!(quote.amount_sats, 100_000);
    assert_eq!(quote.amount_to_send, Some(100_000));
    assert_eq!(quote.total_sats, 101_500);
}

fn leaf_to(id: &str, value: u64, receiver: PublicKey) -> (LeafKeyTweak, PublicKey) {
    let node = crate::tree::tests::create_test_tree_node(id, value);
    (
        LeafKeyTweak {
            signing_key: crate::signer::LeafSigningKey {
                derived_from: node.id.clone(),
            },
            node,
        },
        receiver,
    )
}

fn buckets() -> Vec<SendManifestBucket> {
    vec![
        SendManifestBucket {
            receiver_identity_public_key: key(SSP_SEED),
            amount_sats: 100_500,
        },
        SendManifestBucket {
            receiver_identity_public_key: key(PARTNER_SEED),
            amount_sats: 1_000,
        },
    ]
}

#[test]
fn leaves_funding_each_bucket_exactly_pass() {
    let leaves = vec![
        leaf_to("a", 100_000, key(SSP_SEED)),
        leaf_to("b", 500, key(SSP_SEED)),
        leaf_to("c", 1_000, key(PARTNER_SEED)),
    ];
    check_buckets_funded(&buckets(), &leaves).unwrap();
}

// The operators enforce exact cover per receiver, so leaves swapped between
// two receivers must fail here rather than strand at their prepare step.
#[test]
fn leaves_misrouted_between_buckets_are_refused() {
    let leaves = vec![
        leaf_to("a", 100_500, key(PARTNER_SEED)),
        leaf_to("c", 1_000, key(SSP_SEED)),
    ];
    assert!(check_buckets_funded(&buckets(), &leaves).is_err());
    let short = vec![leaf_to("a", 100_500, key(SSP_SEED))];
    assert!(check_buckets_funded(&buckets(), &short).is_err());
}

fn with_send_status(mut response: Value, status: &str) -> Value {
    response["data"]["lightning_send_quote"]["attribution_status"] = json!(status);
    response
}

/// `manifest` as the SSP issues it for the quoted send's invoice.
fn signed_send_quote(manifest: &[u8]) -> Value {
    let payment_hash = sha256::Hash::hash(b"quoted send");
    let signature = issue(SSP_SEED, manifest, payment_hash, INVOICE_MSATS);
    send_quote_response(manifest, &signature, INVOICE_MSATS)
}

fn feeless_send_manifest(sender: PublicKey, expires_in_secs: i64) -> Vec<u8> {
    let manifest = send_manifest(sender, expires_in_secs);
    let mut feeless = TransferManifest::decode(manifest.as_slice()).unwrap();
    feeless.edges.truncate(1);
    feeless.fees.clear();
    feeless.encode_to_vec()
}

/// The send quote fetched with `respond` answering its SSP calls: the SSP
/// operations it made and how it ended.
async fn fetched_send_quote(
    respond: impl Fn(&str, PublicKey) -> Value + Send + Sync + 'static,
) -> (
    Vec<(String, Value)>,
    Result<QuotedLightningSend, ServiceError>,
) {
    let (service, ssp, _) = service(Box::new(move |op, _, identity| respond(op, identity))).await;
    let result = service
        .fetch_lightning_send_quote(
            &bolt11(sha256::Hash::hash(b"quoted send"), Some(INVOICE_MSATS)),
            SendQuoteAmount::Invoice,
            None,
        )
        .await;
    (ssp.operations(), result)
}

/// Callers send unquoted from a wallet the partner fee is paid to, and fail on
/// any other bad quote.
#[async_test_all]
async fn a_send_quote_paying_the_sender_is_refused_as_such() {
    let (_, result) = fetched_send_quote(|op, me| match op {
        "LightningSendQuote" => {
            let mut manifest = TransferManifest::decode(send_manifest(me, 600).as_slice()).unwrap();
            let me = me.serialize().to_vec();
            manifest.edges[1]
                .receiver_identity_public_key
                .clone_from(&me);
            manifest.fees[0].receiver_identity_public_key = me;
            signed_send_quote(&manifest.encode_to_vec())
        }
        other => panic!("unexpected {other}"),
    })
    .await;
    assert!(
        matches!(result, Err(ServiceError::Quote(QuoteError::PaysSender))),
        "{result:?}"
    );
}

/// Its send goes on unquoted, so a clock running ahead of the SSP's must not
/// fail it.
#[async_test_all]
async fn an_expired_send_quote_without_a_partner_fee_is_returned() {
    let (_, result) = fetched_send_quote(|op, me| match op {
        "LightningSendQuote" => signed_send_quote(&feeless_send_manifest(me, -1)),
        other => panic!("unexpected {other}"),
    })
    .await;
    assert!(!result.unwrap().carries_partner_fee());
}

#[async_test_all]
async fn a_send_quote_the_ssp_cannot_issue_fails() {
    let (operations, result) = fetched_send_quote(|op, _| match op {
        "LightningSendQuote" => refusal(),
        other => panic!("unexpected {other}"),
    })
    .await;
    assert!(result.is_err(), "{result:?}");
    assert_eq!(operations.len(), 1, "{operations:?}");
}

/// An affiliate the SSP doesn't know is one charging no fee: the quote
/// carries none, so the send goes on unquoted, without asking again.
#[async_test_all]
async fn an_unregistered_affiliate_gets_a_send_quote_without_a_partner_fee() {
    let (operations, result) = fetched_send_quote(|op, me| match op {
        "LightningSendQuote" => with_send_status(
            signed_send_quote(&feeless_send_manifest(me, 600)),
            "UNKNOWN_AFFILIATE",
        ),
        other => panic!("unexpected {other}"),
    })
    .await;
    assert!(!result.unwrap().carries_partner_fee());
    assert_eq!(operations.len(), 1, "{operations:?}");
}

#[async_test_all]
async fn a_rejected_partner_token_is_asked_about_once_more_for_a_send_quote() {
    let asked = Arc::new(Mutex::new(0));
    let asked_in = Arc::clone(&asked);
    let (operations, result) = fetched_send_quote(move |op, me| match op {
        "LightningSendQuote" => {
            let mut asked = asked_in.lock().unwrap();
            *asked += 1;
            let response = signed_send_quote(&send_manifest(me, 600));
            if *asked == 1 {
                with_send_status(response, "TOKEN_INVALID")
            } else {
                response
            }
        }
        other => panic!("unexpected {other}"),
    })
    .await;
    assert!(result.unwrap().carries_partner_fee());
    let names: Vec<&str> = operations.iter().map(|(op, _)| op.as_str()).collect();
    assert_eq!(names, ["LightningSendQuote", "LightningSendQuote"]);
}

/// The outcome of submitting a send under the quote over `manifest`, with
/// `leaves`, and the SSP operations it made.
async fn submitted_quoted_send(
    manifest: impl Fn(PublicKey) -> Vec<u8>,
    leaves: &[(LeafKeyTweak, PublicKey)],
) -> (Vec<(String, Value)>, Result<(), ServiceError>) {
    let (service, ssp, me) = service(Box::new(|op, _, _| panic!("unexpected {op}"))).await;
    let payment_hash = sha256::Hash::hash(b"quoted send");
    let invoice = bolt11(payment_hash, Some(INVOICE_MSATS));
    let manifest = manifest(me);
    let issued_quote = IssuedQuote {
        issuer_signature: issue(SSP_SEED, &manifest, payment_hash, INVOICE_MSATS),
        serialized_manifest: manifest,
    };
    let quote = service
        .verify_lightning_send_quote(
            &invoice,
            &issued_quote,
            INVOICE_MSATS,
            SendQuoteAmount::Invoice,
        )
        .await
        .unwrap();
    let signature = Secp256k1::new().sign_ecdsa(
        &bitcoin::secp256k1::Message::from_digest([0x01; 32]),
        &SecretKey::from_slice(&[0x01; 32]).unwrap(),
    );
    let prepared = PreparedTransfer {
        operator_packages: Vec::new(),
        new_leaf_keys: Vec::new(),
        transfer_user_signature: signature,
    };

    let result = service
        .submit_quoted_lightning_send(&invoice, &quote, leaves, prepared, &signature)
        .await
        .map(|_| ());
    (ssp.operations(), result)
}

fn funding_leaves() -> Vec<(LeafKeyTweak, PublicKey)> {
    vec![
        leaf_to("a", 100_500, key(SSP_SEED)),
        leaf_to("c", 1_000, key(PARTNER_SEED)),
    ]
}

#[async_test_all]
async fn an_expired_quote_is_refused_before_anything_is_sent() {
    let (operations, result) =
        submitted_quoted_send(|me| send_manifest(me, -1), &funding_leaves()).await;
    assert!(
        matches!(result, Err(ServiceError::Quote(QuoteError::Expired))),
        "{result:?}"
    );
    assert!(operations.is_empty(), "{operations:?}");
}

#[async_test_all]
async fn leaves_misrouted_between_receivers_are_refused_before_anything_is_sent() {
    let misrouted = vec![
        leaf_to("a", 100_500, key(PARTNER_SEED)),
        leaf_to("c", 1_000, key(SSP_SEED)),
    ];
    let (operations, result) = submitted_quoted_send(|me| send_manifest(me, 600), &misrouted).await;
    assert!(
        matches!(
            result,
            Err(ServiceError::Quote(QuoteError::InvalidManifest(_)))
        ),
        "{result:?}"
    );
    assert!(operations.is_empty(), "{operations:?}");
}

/// What the SSP is asked when a send committed with the operators is paid,
/// under `quote` when it was quoted.
async fn requested_send(quote: Option<&IssuedQuote>) -> Value {
    let (service, ssp, me) = service(Box::new(|op, _, _| match op {
        "RequestLightningSend" => refusal(),
        other => panic!("unexpected {other}"),
    }))
    .await;
    let transfer_id = TransferId::from_str("0197f9a0-0000-7000-8000-000000000002").unwrap();
    let transfer = Transfer {
        id: transfer_id.clone(),
        sender_identity_public_key: me,
        receiver_identity_public_key: key(SSP_SEED),
        status: TransferStatus::SenderKeyTweaked,
        total_value: 1_000,
        expiry_time: None,
        leaves: Vec::new(),
        created_time: None,
        updated_time: None,
        transfer_type: TransferType::PreimageSwap,
        spark_invoice: None,
        receivers: Vec::new(),
    };
    let payment_hash = sha256::Hash::hash(b"quoted send");

    let result = service
        .request_lightning_send(
            &transfer,
            &transfer_id,
            &bolt11(payment_hash, Some(INVOICE_MSATS)),
            None,
            quote
                .map(committed_send_quote)
                .transpose()
                .unwrap()
                .as_ref(),
        )
        .await
        .map(|_| ());
    assert!(result.is_err(), "the SSP refuses: {result:?}");

    let operations = ssp.operations();
    assert_eq!(operations.len(), 1, "{operations:?}");
    let (op, input) = &operations[0];
    assert_eq!(op, "RequestLightningSend");
    assert_eq!(
        input["user_outbound_transfer_external_id"],
        transfer_id.to_string()
    );
    input.clone()
}

/// A send resumed after its leaves were committed under a quote is paid
/// against that quote's split.
#[async_test_all]
async fn a_resumed_quoted_send_asks_the_ssp_with_the_committed_quote() {
    let payment_hash = sha256::Hash::hash(b"quoted send");
    let manifest = send_manifest(key(0x01), 600);
    let issued_quote = IssuedQuote {
        issuer_signature: issue(SSP_SEED, &manifest, payment_hash, INVOICE_MSATS),
        serialized_manifest: manifest,
    };

    let input = requested_send(Some(&issued_quote)).await;

    let committed = &input["committed_quote"];
    assert_eq!(
        committed["serialized_manifest"],
        hex::encode(&issued_quote.serialized_manifest)
    );
    assert_eq!(
        committed["issuer_signature"],
        hex::encode(&issued_quote.issuer_signature)
    );
    assert_eq!(committed["total_sats"], 101_500);
}

#[async_test_all]
async fn a_resumed_unquoted_send_asks_the_ssp_with_no_quote() {
    let input = requested_send(None).await;
    assert!(input.get("committed_quote").is_none(), "{input}");
}

// ─── unquoted sends ───────────────────────────────────────────────────

/// What a send that accepts `max_fee_sat` pays, when the SSP estimates 21 sats.
async fn validated_payment(max_fee_sat: Option<u64>) -> Result<u64, ServiceError> {
    let (service, _, _) = service(Box::new(|op, _, _| match op {
        "LightningSendFeeEstimate" => {
            json!({"data": {"lightning_send_fee_estimate": {"fee_estimate": {
                "original_value": 21,
                "original_unit": "SATOSHI",
                "preferred_currency_unit": "SATOSHI",
                "preferred_currency_value_rounded": 21,
            }}}})
        }
        other => panic!("unexpected {other}"),
    }))
    .await;
    let amounts = LightningSendAmounts {
        amount_sat: None,
        max_fee_sat,
    };
    let invoice = bolt11(sha256::Hash::hash(b"unquoted send"), Some(INVOICE_MSATS));
    let (total_sat, _) = service.validate_payment(&invoice, amounts, false).await?;
    Ok(total_sat)
}

#[async_test_all]
async fn a_fee_above_the_accepted_one_reads_as_changed() {
    let result = validated_payment(Some(20)).await;
    assert!(
        matches!(
            result,
            Err(ServiceError::FeesChanged {
                fee_sat: 21,
                max_fee_sat: 20
            })
        ),
        "{result:?}"
    );
    for accepted in [Some(21), None] {
        assert_eq!(validated_payment(accepted).await.unwrap(), 100_021);
    }
}
