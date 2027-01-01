use axum::{
    Extension, Json,
    body::Bytes,
    extract::{FromRequestParts, Path, Query},
    http::{HeaderMap, StatusCode, header, request::Parts},
    response::IntoResponse,
};
use bitcoin::{
    bech32,
    hashes::{Hash, HashEngine, Hmac, HmacEngine, sha256},
    secp256k1::{PublicKey, Secp256k1, XOnlyPublicKey, ecdsa::Signature},
};
use lightning_invoice::Bolt11Invoice;
use lnurl_models::{
    CheckUsernameAvailableRequest, CheckUsernameAvailableResponse, ListMetadataRequest,
    ListMetadataResponse, RecoverLnurlPayRequest, RecoverLnurlPayResponse, RegisterLnurlPayRequest,
    RegisterLnurlPayResponse, TransferLnurlPayRequest, TransferLnurlPayResponse,
    UnregisterLnurlPayRequest, sanitize_username, signed_message,
};
use nostr::{Alphabet, Event, JsonUtil, Kind, TagStandard};
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use spark::utils::verify_signature::verify_signature_ecdsa;
use std::marker::PhantomData;
use std::str::FromStr;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;
use tracing::{debug, error, info, trace, warn};

use crate::domain_aliases::{ActualDomain, Verbatim, replace_domain};
use crate::{
    invoice_paid::{create_invoice, handle_invoice_paid},
    repository::LnurlSenderComment,
    time::{now_millis, now_u64},
    zap::{Zap, derive_user_nostr_keys},
};
use crate::{
    repository::{
        LnurlRepository, LnurlRepositoryError, NameStatus, StatementClaim, TransferRequest,
    },
    state::State,
    user::{USERNAME_VALIDATION_REGEX, User, shown_description},
};

/// Named locally for how it reads at the call sites, defined in `lnurl-models`
/// so this server and every client bound a timestamp identically.
const ACCEPTABLE_TIME_DIFF_SECS: u64 = signed_message::VALIDITY_SECS;
/// LUD-17 scheme prefixes an `lnurl` tag may carry in place of http(s).
const LNURL_SCHEME_PREFIXES: [&str; 4] = ["lnurlp://", "lnurlw://", "lnurlc://", "keyauth://"];
const DEFAULT_METADATA_OFFSET: u32 = 0;
const DEFAULT_METADATA_LIMIT: u32 = 100;
/// Maximum size (bytes) of a nostr event JSON (zap request or zap receipt).
const MAX_NOSTR_EVENT_SIZE: usize = 32_768;
/// Maximum length of a sender comment (LUD-12).
const MAX_COMMENT_LENGTH: usize = 255;
/// Where `list_metadata` reads its credential from, in preference to the query
/// string. A GET's query string lands in proxy and access logs; the response
/// carries preimages.
const METADATA_SIGNATURE_HEADER: &str = "x-breez-signature";
const METADATA_TIMESTAMP_HEADER: &str = "x-breez-timestamp";
/// How often the accumulated legacy signed-message counts are logged.
const LEGACY_REPORT_INTERVAL: Duration = Duration::from_mins(1);

#[derive(Debug, Default, Serialize, Deserialize)]
pub struct LnurlPayCallbackParams {
    pub amount: Option<u64>,
    pub comment: Option<String>,
    pub nostr: Option<String>,
    pub expiry: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Tag {
    #[serde(rename = "payRequest")]
    Pay,
    #[serde(rename = "withdrawRequest")]
    Withdraw,
    #[serde(rename = "channelRequest")]
    Channel,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct PayResponse {
    /// a second-level url which give you an invoice with a GET request
    /// and an amount
    pub callback: String,
    /// max sendable amount for a given user on a given service
    #[serde(rename = "maxSendable")]
    pub max_sendable: u64,
    /// min sendable amount for a given user on a given service,
    /// can not be less than 1 or more than `max_sendable`
    #[serde(rename = "minSendable")]
    pub min_sendable: u64,
    /// tag of the request
    pub tag: Tag,
    /// Metadata json which must be presented as raw string here,
    /// this is required to pass signature verification at a later step
    pub metadata: String,

    /// Optional, if true, the service allows comments
    /// the number is the max length of the comment
    #[serde(rename = "commentAllowed")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub comment_allowed: Option<u32>,

    /// Optional, if true, the service allows nostr zaps
    #[serde(rename = "allowsNostr")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub allows_nostr: Option<bool>,

    /// Optional, if true, the nostr pubkey that will be used to sign zap events
    #[serde(rename = "nostrPubkey")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub nostr_pubkey: Option<XOnlyPublicKey>,

    /// URL that checks whether a message was signed by the key that owns the address.
    #[serde(rename = "ownershipVerify")]
    pub ownership_verify: String,
}

#[derive(Debug, Deserialize)]
pub struct OwnershipParams {
    pub message: String,
    /// Hex, in DER or compact encoding, as the SDK's `sign_message` returns it.
    pub signature: String,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct OwnershipResponse {
    pub valid: bool,
    /// The key that owns the address. Only present when `valid` is true.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pubkey: Option<String>,
}

pub struct LnurlServer<DB> {
    db: PhantomData<DB>,
}

impl<DB> LnurlServer<DB>
where
    DB: LnurlRepository + crate::webhooks::WebhookRepository + Clone + Send + Sync + 'static,
{
    pub async fn available(
        Host(host): Host,
        Path(identifier): Path<String>,
        Extension(state): Extension<State<DB>>,
    ) -> Result<Json<CheckUsernameAvailableResponse>, (StatusCode, Json<Value>)> {
        let username = sanitize_username(&identifier);
        validate_username(&username)?;
        let domain = sanitize_domain(&state, &host).await?;
        // Answers for nobody, so a name held for the pubkey that gave it up
        // reads as unavailable here too. Telling that pubkey apart would mean
        // saying who a name is held for, and this route carries no signature.
        // `available_for_pubkey` is the one that answers a wallet about its own
        // released name.
        let status = name_status(&state, &domain, &username, None).await?;

        Ok(Json(CheckUsernameAvailableResponse {
            available: status == NameStatus::Free,
        }))
    }

    /// The availability check answered for the pubkey that signed it, which is
    /// what lets a wallet see a name it gave up as one it may take back.
    pub async fn available_for_pubkey(
        Host(host): Host,
        Extension(ActualDomain(actual_domain)): Extension<ActualDomain>,
        Path(pubkey): Path<String>,
        Extension(state): Extension<State<DB>>,
        Json(payload): Json<CheckUsernameAvailableRequest>,
    ) -> Result<Json<CheckUsernameAvailableResponse>, (StatusCode, Json<Value>)> {
        let CheckUsernameAvailableRequest {
            username,
            signature,
            timestamp,
        } = payload;
        let username = sanitize_username(&username);
        validate_username(&username)?;
        let domain = sanitize_domain(&state, &host).await?;

        let (identity, signature) = parse_signed_request(&pubkey, &signature)?;
        if !timestamp_is_fresh(timestamp) {
            return Err(invalid_timestamp());
        }
        // Claims nothing, for the same reason as `recover`. No legacy message
        // either: the route is new, so every signature it ever sees is v2.
        let message =
            signed_message::available(&actual_domain, &identity.to_string(), &username, timestamp);
        let secp = Secp256k1::new();
        if verify_signature_ecdsa(&secp, &message, &signature, &identity).is_err() {
            trace!("invalid signature for availability check on domain '{actual_domain}'");
            return Err(invalid_signature_for_domain(&actual_domain));
        }

        let status = name_status(&state, &domain, &username, Some(&identity.to_string())).await?;

        Ok(Json(CheckUsernameAvailableResponse {
            available: status == NameStatus::Free,
        }))
    }

    pub async fn register(
        Host(host): Host,
        Extension(ActualDomain(actual_domain)): Extension<ActualDomain>,
        Path(pubkey): Path<String>,
        Extension(state): Extension<State<DB>>,
        Json(payload): Json<RegisterLnurlPayRequest>,
    ) -> Result<Json<RegisterLnurlPayResponse>, (StatusCode, Json<Value>)> {
        let RegisterLnurlPayRequest {
            username,
            signature,
            timestamp,
            description,
        } = payload;
        let username = sanitize_username(&username);
        validate_username(&username)?;
        // The description and the actual domain are both fields of the v2
        // message, so both are settled before anything verifies a signature.
        // Resolving the domain first also refuses a request naming a host this
        // server does not serve without spending the statement.
        validate_description(description.as_deref())?;
        let domain = sanitize_domain(&state, &host).await?;

        let (pubkey, signature) = parse_signed_request(&pubkey, &signature)?;
        if !timestamp_is_fresh(timestamp) {
            return Err(invalid_timestamp());
        }
        let candidates =
            register_candidates(&actual_domain, &username, description.as_deref(), timestamp);
        let candidate = verify_candidates(&pubkey, &signature, &candidates, &actual_domain)?;
        // Register and the legacy unregister candidate cover identical bytes,
        // so claiming here spends the statement for both routes. The claim
        // outlives that candidate: it also keeps a spent statement from
        // resurrecting an address the pubkey has since unregistered.
        claim_statement(&state, &pubkey, candidate).await?;

        let user = User {
            domain,
            pubkey: pubkey.to_string(),
            name: username,
            description,
        };

        if let Err(e) = state.db.upsert_user(&user, state.registration_limit).await {
            match e {
                LnurlRepositoryError::NameTaken => {
                    trace!("name already taken: {}", user.name);
                    return Err((
                        StatusCode::CONFLICT,
                        Json(Value::String("name already taken".into())),
                    ));
                }
                LnurlRepositoryError::NameReserved => {
                    trace!(
                        "name reserved for the pubkey that released it: {}",
                        user.name
                    );
                    return Err((
                        StatusCode::CONFLICT,
                        Json(Value::String("name is reserved".into())),
                    ));
                }
                LnurlRepositoryError::RegistrationLimitExceeded => {
                    debug!("registration limit reached for pubkey {}", user.pubkey);
                    return Err((
                        StatusCode::TOO_MANY_REQUESTS,
                        Json(Value::String("registration limit reached".into())),
                    ));
                }
                e => {
                    error!("failed to execute query: {}", e);
                    return Err((
                        StatusCode::INTERNAL_SERVER_ERROR,
                        Json(Value::String("internal server error".into())),
                    ));
                }
            }
        }

        debug!("registered user '{}' for pubkey {}", user.name, pubkey);
        let lnurl = format!("lnurlp://{}/lnurlp/{}", user.domain, user.name);
        Ok(Json(RegisterLnurlPayResponse {
            lnurl,
            lightning_address: format!("{}@{}", user.name, user.domain),
            description: Some(shown_description(
                &user.name,
                &user.domain,
                user.description.as_deref(),
            )),
        }))
    }

    #[allow(clippy::too_many_lines)]
    pub async fn transfer(
        Host(host): Host,
        Extension(ActualDomain(actual_domain)): Extension<ActualDomain>,
        Path(to_pubkey): Path<String>,
        Extension(state): Extension<State<DB>>,
        Json(payload): Json<TransferLnurlPayRequest>,
    ) -> Result<Json<TransferLnurlPayResponse>, (StatusCode, Json<Value>)> {
        let TransferLnurlPayRequest {
            username,
            description,
            from_pubkey,
            from_signature,
            to_signature,
            timestamp,
        } = payload;
        let username = sanitize_username(&username);
        validate_username(&username)?;
        validate_description(description.as_deref())?;
        let domain = sanitize_domain(&state, &host).await?;

        let (from_pk, from_sig) = parse_signed_request(&from_pubkey, &from_signature)?;
        let (to_pk, to_sig) = parse_signed_request(&to_pubkey, &to_signature)?;

        // A timestamp selects the v2 messages on both signatures. Bounded with
        // the same symmetric window as every other route: an asymmetric
        // future bound would cap a stolen authorization slightly tighter at the
        // cost of a route that fails on a device where every other route works.
        if let Some(timestamp) = timestamp
            && !timestamp_is_fresh(timestamp)
        {
            return Err(transfer_expired());
        }

        // Role-tagged, so the current owner's signature does not verify in the
        // transferee's slot. The transferee's message commits to the description
        // because the transferee is the one choosing it.
        let from_candidates = transfer_from_candidates(
            &actual_domain,
            &username,
            &from_pk,
            &to_pk,
            &to_pubkey,
            timestamp,
        );
        let to_candidates = transfer_to_candidates(
            &actual_domain,
            &username,
            &from_pk,
            &to_pk,
            &to_pubkey,
            description.as_deref(),
            timestamp,
        );
        let authorization =
            verify_candidates(&from_pk, &from_sig, &from_candidates, &actual_domain)?;
        verify_candidates(&to_pk, &to_sig, &to_candidates, &actual_domain)?;

        if from_pk == to_pk {
            return Err((
                StatusCode::BAD_REQUEST,
                Json(Value::String(
                    "transfer source and target are the same pubkey".into(),
                )),
            ));
        }

        // Claimed in the same transaction as the transfer, so a transfer that
        // rolls back leaves the statement actionable.
        if let Err(e) = state
            .db
            .transfer_username(
                TransferRequest {
                    domain: &domain,
                    from_pubkey: &from_pk.to_string(),
                    to_pubkey: &to_pk.to_string(),
                    username: &username,
                    description: description.as_deref(),
                },
                StatementClaim {
                    hash: &statement_hash(&from_pk, &authorization.message),
                    expires_at: authorization.expiry.expires_at(),
                },
            )
            .await
        {
            return Err(match e {
                LnurlRepositoryError::SourceNotOwner => {
                    trace!("transfer source pubkey does not own username '{username}'");
                    (
                        StatusCode::NOT_FOUND,
                        Json(Value::String(
                            "source pubkey does not own this username".into(),
                        )),
                    )
                }
                LnurlRepositoryError::NameTaken => {
                    trace!("name already taken during transfer: {username}");
                    (
                        StatusCode::CONFLICT,
                        Json(Value::String("name already taken".into())),
                    )
                }
                LnurlRepositoryError::StatementAlreadyUsed => {
                    trace!("transfer of '{username}' from {from_pk} to {to_pk} already performed");
                    (
                        StatusCode::CONFLICT,
                        Json(Value::String("signature has already been used".into())),
                    )
                }
                // A held name has no owner to transfer it, so the source check
                // inside the transfer answers first and a transfer never
                // reports a name as reserved. The registration limit binds the
                // register route only, so a transfer never reports it either.
                // Matched rather than folded into a catch-all, so a transfer
                // that starts checking holds or quota has to answer for the
                // status code here.
                LnurlRepositoryError::NameReserved
                | LnurlRepositoryError::RegistrationLimitExceeded
                | LnurlRepositoryError::General(_) => {
                    error!("failed to execute transfer query: {e}");
                    (
                        StatusCode::INTERNAL_SERVER_ERROR,
                        Json(Value::String("internal server error".into())),
                    )
                }
            });
        }

        debug!("transferred '{username}' from {from_pk} to {to_pk}");
        let lnurl = format!("lnurlp://{domain}/lnurlp/{username}");
        Ok(Json(TransferLnurlPayResponse {
            lnurl,
            lightning_address: format!("{username}@{domain}"),
            description: Some(shown_description(
                &username,
                &domain,
                description.as_deref(),
            )),
        }))
    }

    pub async fn unregister(
        Host(host): Host,
        Extension(ActualDomain(actual_domain)): Extension<ActualDomain>,
        Path(pubkey): Path<String>,
        Extension(state): Extension<State<DB>>,
        Json(payload): Json<UnregisterLnurlPayRequest>,
    ) -> Result<(), (StatusCode, Json<Value>)> {
        let UnregisterLnurlPayRequest {
            username,
            signature,
            timestamp,
        } = payload;
        let username = sanitize_username(&username);
        // Resolved before the claim, so a request naming a host this server
        // does not serve is refused without spending the statement.
        let domain = sanitize_domain(&state, &host).await?;

        let (pubkey, signature) = parse_signed_request(&pubkey, &signature)?;
        if !timestamp_is_fresh(timestamp) {
            return Err(invalid_timestamp());
        }
        let candidates = unregister_candidates(&actual_domain, &username, timestamp);
        let candidate = verify_candidates(&pubkey, &signature, &candidates, &actual_domain)?;
        // Register claims the same bare statement, so a statement spent there
        // is already claimed here. The claim outlives that candidate: it also
        // keeps a spent statement from acting again after the name is
        // re-registered.
        claim_statement(&state, &pubkey, candidate).await?;

        let registered = state
            .db
            .get_user_by_pubkey(&domain, &pubkey.to_string())
            .await
            .map_err(|e| {
                error!("failed to execute query: {}", e);
                (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    Json(Value::String("internal server error".into())),
                )
            })?;

        match unregister_action(&username, registered.as_ref()) {
            UnregisterAction::Delete => {}
            UnregisterAction::AlreadyGone => {
                debug!("pubkey {pubkey} holds no address, nothing to unregister");
                return Ok(());
            }
            UnregisterAction::NameMismatch => {
                debug!(
                    "unregister signature names '{username}', not the address pubkey {pubkey} holds"
                );
                return Err(unregister_name_mismatch());
            }
        }

        let removed = state
            .db
            .delete_user(&domain, &pubkey.to_string(), &username)
            .await
            .map_err(|e| {
                error!("failed to execute query: {}", e);
                (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    Json(Value::String("internal server error".into())),
                )
            })?;

        if !removed {
            debug!("address for pubkey {pubkey} changed while unregistering '{username}'");
            return Err(unregister_name_mismatch());
        }

        debug!("unregistered user for pubkey {}", pubkey);
        Ok(())
    }

    pub async fn recover(
        Host(host): Host,
        Extension(ActualDomain(actual_domain)): Extension<ActualDomain>,
        Path(pubkey): Path<String>,
        Extension(state): Extension<State<DB>>,
        Json(payload): Json<RecoverLnurlPayRequest>,
    ) -> Result<Json<RecoverLnurlPayResponse>, (StatusCode, Json<Value>)> {
        let RecoverLnurlPayRequest {
            signature,
            timestamp,
        } = payload;
        let domain = sanitize_domain(&state, &host).await?;

        let (identity, signature) = parse_signed_request(&pubkey, &signature)?;
        if !timestamp_is_fresh(timestamp) {
            return Err(invalid_timestamp());
        }
        let candidates = recover_candidates(&actual_domain, &identity, &pubkey, timestamp);
        // Claims nothing: this is a read, and claiming it would break a
        // legitimate client retry.
        verify_candidates(&identity, &signature, &candidates, &actual_domain)?;

        let user = state
            .db
            .get_user_by_pubkey(&domain, &identity.to_string())
            .await
            .map_err(|e| {
                error!("failed to execute query: {}", e);
                (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    Json(Value::String("internal server error".into())),
                )
            })?;

        match user {
            Some(user) => {
                let lnurl = format!("lnurlp://{}/lnurlp/{}", &user.domain, user.name);
                let description =
                    shown_description(&user.name, &user.domain, user.description.as_deref());
                Ok(Json(RecoverLnurlPayResponse {
                    lnurl,
                    lightning_address: format!("{}@{}", user.name, &user.domain),
                    username: user.name,
                    description,
                }))
            }
            None => Err((
                StatusCode::NOT_FOUND,
                Json(Value::String("user not found".into())),
            )),
        }
    }

    pub async fn list_metadata(
        Host(host): Host,
        Extension(ActualDomain(actual_domain)): Extension<ActualDomain>,
        Path(pubkey): Path<String>,
        headers: HeaderMap,
        Query(params): Query<ListMetadataRequest>,
        Extension(state): Extension<State<DB>>,
    ) -> Result<impl IntoResponse, (StatusCode, Json<Value>)> {
        let ListMetadataRequest {
            signature,
            timestamp,
            offset,
            limit,
            updated_after,
        } = params;
        let (signature, timestamp) = metadata_credentials(&headers, signature, timestamp)?;
        sanitize_domain(&state, &host).await?;

        let (identity, signature) = parse_signed_request(&pubkey, &signature)?;
        if !timestamp_is_fresh(timestamp) {
            return Err(invalid_timestamp());
        }
        let candidates = metadata_candidates(&actual_domain, &identity, &pubkey, timestamp);
        // Claims nothing, for the same reason as `recover`.
        verify_candidates(&identity, &signature, &candidates, &actual_domain)?;

        // Rows are keyed by the identity pubkey, which is the same principal on
        // every domain a deployment serves, so they are not filtered by domain:
        // the domain in the message is doing anti-replay work, not authorization
        // work.
        let metadata = state
            .db
            .get_metadata_by_pubkey(
                &identity.to_string(),
                offset.unwrap_or(DEFAULT_METADATA_OFFSET),
                limit.unwrap_or(DEFAULT_METADATA_LIMIT),
                updated_after,
            )
            .await
            .map_err(|e| {
                error!("failed to execute query: {}", e);
                (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    Json(Value::String("internal server error".into())),
                )
            })?;

        // The response carries preimages, so it must not be retained by any
        // cache between here and the client.
        Ok((
            [(header::CACHE_CONTROL, "no-store, private")],
            // Payers wrote the comments and signed the zap requests.
            Extension(Verbatim),
            Json(ListMetadataResponse { metadata }),
        ))
    }

    pub async fn handle_lnurl_pay(
        Host(host): Host,
        Path(identifier): Path<String>,
        Extension(state): Extension<State<DB>>,
    ) -> Result<Json<PayResponse>, (StatusCode, Json<Value>)> {
        if identifier.is_empty() {
            return Err((StatusCode::NOT_FOUND, Json(Value::String(String::new()))));
        }

        let username = sanitize_username(strip_lud16_tag(&identifier));
        let user = state
            .db
            .get_user_by_name(&sanitize_domain(&state, &host).await?, &username)
            .await
            .map_err(|e| {
                error!("failed to execute query: {}", e);
                lnurl_error("internal server error")
            })?;

        let Some(user) = user else {
            return Err((StatusCode::NOT_FOUND, Json(Value::String(String::new()))));
        };

        let nostr_pubkey = user_nostr_pubkey(state.nostr_keys.as_ref(), &user.pubkey)?;
        let allows_nostr = nostr_pubkey.is_some().then_some(true);
        Ok(Json(PayResponse {
            callback: format!(
                "{}://{}/lnurlp/{}/invoice",
                state.scheme, &user.domain, user.name
            ),
            max_sendable: state.max_sendable,
            min_sendable: state.min_sendable,
            tag: Tag::Pay,
            metadata: get_metadata(&user.domain, &user),
            #[allow(clippy::cast_possible_truncation)]
            comment_allowed: Some(MAX_COMMENT_LENGTH as u32),
            allows_nostr,
            nostr_pubkey,
            ownership_verify: format!(
                "{}://{}/lnurlp/{}/ownership",
                state.scheme, &user.domain, user.name
            ),
        }))
    }

    /// Answers whether the wallet that owns the address signed `message`.
    /// The answer names the owner's key only when it did.
    pub async fn handle_ownership(
        Host(host): Host,
        Path(identifier): Path<String>,
        Query(params): Query<OwnershipParams>,
        Extension(state): Extension<State<DB>>,
    ) -> Result<impl IntoResponse, (StatusCode, Json<Value>)> {
        let username = sanitize_username(&identifier);
        let user = state
            .db
            .get_user_by_name(&sanitize_domain(&state, &host).await?, &username)
            .await
            .map_err(|e| {
                error!("failed to execute query: {}", e);
                (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    Json(Value::String("internal server error".into())),
                )
            })?;

        // The answer follows the address's current owner, which changes when
        // the name is transferred or unregistered, so no cache may keep it.
        let not_owner = (
            [(header::CACHE_CONTROL, "no-store")],
            Json(OwnershipResponse {
                valid: false,
                pubkey: None,
            }),
        );
        let Some(user) = user else {
            return Ok(not_owner);
        };
        let Some(signature) = parse_der_or_compact(&params.signature) else {
            trace!("invalid ownership signature, could not parse");
            return Ok(not_owner);
        };
        let owner = parse_pubkey(&user.pubkey)?;
        if verify_signature_ecdsa(&Secp256k1::new(), &params.message, &signature, &owner).is_err() {
            return Ok(not_owner);
        }

        Ok((
            [(header::CACHE_CONTROL, "no-store")],
            Json(OwnershipResponse {
                valid: true,
                pubkey: Some(owner.to_string()),
            }),
        ))
    }

    /// The ownership check of the user named `verify`. Its path is static, so
    /// the name comes from here rather than from the path.
    pub async fn handle_verify_user_ownership(
        host: Host,
        params: Query<OwnershipParams>,
        state: Extension<State<DB>>,
    ) -> Result<impl IntoResponse, (StatusCode, Json<Value>)> {
        Self::handle_ownership(host, Path("verify".to_string()), params, state).await
    }

    #[allow(clippy::too_many_lines)]
    pub async fn handle_invoice(
        Host(host): Host,
        Extension(ActualDomain(actual_domain)): Extension<ActualDomain>,
        Path(identifier): Path<String>,
        Query(params): Query<LnurlPayCallbackParams>,
        Extension(state): Extension<State<DB>>,
    ) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
        if identifier.is_empty() {
            return Err((StatusCode::NOT_FOUND, Json(Value::String(String::new()))));
        }

        let username = sanitize_username(&identifier);
        let domain = sanitize_domain(&state, &host).await?;

        let user = state
            .db
            .get_user_by_name(&domain, &username)
            .await
            .map_err(|e| {
                error!("failed to execute query: {}", e);
                lnurl_error("internal server error")
            })?;
        let Some(user) = user else {
            return Err((StatusCode::NOT_FOUND, Json(Value::String(String::new()))));
        };

        let Some(amount_msat) = params.amount else {
            trace!("missing amount");
            return Err(lnurl_error("missing amount"));
        };

        if amount_msat % 1000 != 0 {
            trace!("not a full sat amount");
            return Err(lnurl_error("amount must be a whole sat amount"));
        }

        validate_amount_bounds(amount_msat, state.min_sendable, state.max_sendable)?;

        let zap_request = match &params.nostr {
            Some(event) => {
                let Some(receipt_pubkey) =
                    user_nostr_pubkey(state.nostr_keys.as_ref(), &user.pubkey)?
                else {
                    trace!("nostr zap not supported");
                    return Err(lnurl_error("nostr zap not supported"));
                };

                if event.len() > MAX_NOSTR_EVENT_SIZE {
                    return Err(lnurl_error("nostr event too large"));
                }

                let event = Event::from_json(event).map_err(|e| {
                    trace!("invalid nostr event, could not parse: {}", e);
                    lnurl_error("invalid nostr event")
                })?;
                validate_nostr_zap_request(amount_msat, &event, receipt_pubkey)?;
                log_lnurl_tag_mismatch(&event, &actual_domain, &user.name);

                Some(event)
            }
            None => None,
        };

        let desc_hash = if let Some(event) = &zap_request {
            sha256::Hash::hash(event.as_json().as_bytes())
        } else {
            let metadata = metadata_sent_to_payer(&user, &actual_domain);
            sha256::Hash::hash(metadata.as_bytes())
        };

        let pubkey = parse_pubkey(&user.pubkey)?;
        let (wallet, quote_basis) = state.invoice_wallet(&domain).await.map_err(|e| {
            error!("failed to build the quoting wallet for '{domain}': {e}");
            lnurl_error("failed to create invoice")
        })?;
        let res = wallet
            .create_lightning_invoice(
                amount_msat / 1000,
                Some(spark_wallet::InvoiceDescription::DescriptionHash(
                    desc_hash.to_byte_array(),
                )),
                spark_wallet::InvoicePreimage::FromSigner,
                Some(pubkey),
                params.expiry,
                state.include_spark_address,
                quote_basis,
            )
            .await
            .map_err(|e| {
                error!("failed to create lightning invoice: {}", e);
                lnurl_error("failed to create invoice")
            })?;

        debug!("Created lightning invoice: {:?}", res);

        let invoice = Bolt11Invoice::from_str(&res.invoice).map_err(|e| {
            error!("failed to parse invoice: {}", e);
            lnurl_error("internal server error")
        })?;

        // Calculate expiry timestamp: current time + expiry duration from invoice
        let expiry_timestamp = invoice.expires_at().ok_or_else(|| {
            error!(
                "invoice has invalid expiry: duration since epoch {}s, expiry time: {}s",
                invoice.duration_since_epoch().as_secs(),
                invoice.expiry_time().as_secs()
            );
            lnurl_error("internal server error")
        })?;

        let updated_at = now_millis();
        let payment_hash = invoice.payment_hash().to_string();
        let invoice_expiry: i64 = i64::try_from(expiry_timestamp.as_secs()).map_err(|e| {
            error!(
                "invoice has invalid expiry for i64: duration since epoch {}s, expiry time: {}s: {e}",
                invoice.duration_since_epoch().as_secs(),
                invoice.expiry_time().as_secs(),
            );
            lnurl_error("internal server error")
        })?;

        // save to zap event to db
        if let Some(event) = zap_request {
            let zap = Zap {
                payment_hash: payment_hash.clone(),
                // Canonical form, matching the description hash the invoice
                // commits to and the receipt's description tag.
                zap_request: event.as_json(),
                zap_event: None,
                user_pubkey: user.pubkey.clone(),
                invoice_expiry,
                updated_at,
                is_user_nostr_key: false,
            };
            if let Err(e) = state.db.upsert_zap(&zap).await {
                error!("failed to save zap event: {}", e);
                return Err(lnurl_error("internal server error"));
            }
        }

        if let Some(comment) = params.comment {
            let comment = comment.trim();
            if comment.len() > MAX_COMMENT_LENGTH {
                return Err(lnurl_error("comment too long"));
            }
            if !comment.is_empty()
                && let Err(e) = state
                    .db
                    .insert_lnurl_sender_comment(&LnurlSenderComment {
                        comment: comment.to_string(),
                        payment_hash: payment_hash.clone(),
                        user_pubkey: user.pubkey.clone(),
                        updated_at,
                    })
                    .await
            {
                error!("Failed to insert lnurl sender comment: {:?}", e);
                return Err(lnurl_error("internal server error"));
            }
        }

        // Store invoice for LUD-21 verify support and webhook delivery
        if let Err(e) = create_invoice(
            &state.db,
            &payment_hash,
            &user,
            &res.invoice,
            invoice_expiry,
            &actual_domain,
            res.quote_fee
                .and_then(|fee| i64::try_from(fee.flat_sats).ok()),
        )
        .await
        {
            error!("Failed to create invoice record: {}", e);
            return Err(lnurl_error("internal server error"));
        }

        let verify_url = format!(
            "{}://{}/lnurlp/verify/{}",
            state.scheme, domain, payment_hash
        );

        Ok(Json(json!({
            "pr": res.invoice,
            "routes": Vec::<String>::new(),
            "verify": verify_url,
        })))
    }

    /// The invoice callback of the user named `verify`. Its path is static, so
    /// the name comes from here rather than from the path.
    pub async fn handle_verify_user_invoice(
        host: Host,
        actual_domain: Extension<ActualDomain>,
        params: Query<LnurlPayCallbackParams>,
        state: Extension<State<DB>>,
    ) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
        Self::handle_invoice(
            host,
            actual_domain,
            Path("verify".to_string()),
            params,
            state,
        )
        .await
    }

    /// LUD-21 verify endpoint
    pub async fn verify(
        Path(payment_hash): Path<String>,
        Extension(state): Extension<State<DB>>,
    ) -> impl IntoResponse {
        let invoice = match state.db.get_invoice_by_payment_hash(&payment_hash).await {
            Ok(Some(invoice)) => invoice,
            Ok(None) => {
                return Json(json!({
                    "status": "ERROR",
                    "reason": "Not found"
                }));
            }
            Err(e) => {
                error!("Failed to get invoice by payment hash: {}", e);
                return Json(json!({
                    "status": "ERROR",
                    "reason": "Internal server error"
                }));
            }
        };

        let settled = invoice.preimage.is_some();
        Json(json!({
            "status": "OK",
            "settled": settled,
            "preimage": invoice.preimage,
            "pr": invoice.invoice
        }))
    }

    /// Webhook endpoint for SSP payment notifications.
    /// Verifies HMAC-SHA256 signature and processes payment preimages.
    pub async fn webhook(
        Extension(state): Extension<State<DB>>,
        headers: HeaderMap,
        body: Bytes,
    ) -> Result<(), (StatusCode, Json<Value>)> {
        process_webhook(
            &state.db,
            &state.webhook_service,
            &state.webhook_secret,
            &state.invoice_paid_trigger,
            &headers,
            &body,
        )
        .await
    }
}

#[allow(clippy::too_many_lines)]
async fn process_webhook<DB>(
    db: &DB,
    webhook_service: &crate::webhooks::WebhookService<DB>,
    webhook_secret: &str,
    invoice_paid_trigger: &tokio::sync::watch::Sender<()>,
    headers: &HeaderMap,
    body: &Bytes,
) -> Result<(), (StatusCode, Json<Value>)>
where
    DB: LnurlRepository + crate::webhooks::WebhookRepository + Clone + Send + Sync + 'static,
{
    // Verify HMAC-SHA256 signature
    let signature_header = headers
        .get("X-Spark-Signature")
        .and_then(|v| v.to_str().ok())
        .ok_or_else(|| {
            trace!("missing X-Spark-Signature header");
            (
                StatusCode::UNAUTHORIZED,
                Json(Value::String("missing signature".into())),
            )
        })?;

    let signature_bytes = hex::decode(signature_header).map_err(|_| {
        trace!("invalid signature hex encoding");
        (
            StatusCode::UNAUTHORIZED,
            Json(Value::String("invalid signature".into())),
        )
    })?;

    let mut engine = HmacEngine::<sha256::Hash>::new(webhook_secret.as_bytes());
    engine.input(body);
    let expected_hmac: Hmac<sha256::Hash> = Hmac::from_engine(engine);

    if expected_hmac.to_byte_array() != signature_bytes.as_slice() {
        trace!("invalid webhook signature");
        return Err((
            StatusCode::UNAUTHORIZED,
            Json(Value::String("invalid signature".into())),
        ));
    }

    // Parse the body
    let payload: SspWebhookPayload = serde_json::from_slice(body).map_err(|e| {
        trace!("invalid webhook payload: {}", e);
        (
            StatusCode::BAD_REQUEST,
            Json(Value::String("invalid payload".into())),
        )
    })?;

    // Only process lightning receive finished events
    if payload.event_type != "SPARK_LIGHTNING_RECEIVE_FINISHED" {
        debug!("ignoring webhook event type: {}", payload.event_type);
        return Ok(());
    }

    let payment_preimage = payload.payment_preimage.ok_or_else(|| {
        trace!("missing payment_preimage in webhook payload");
        (
            StatusCode::BAD_REQUEST,
            Json(Value::String("missing payment_preimage".into())),
        )
    })?;

    let receiver_pubkey = payload.receiver_identity_public_key.ok_or_else(|| {
        trace!("missing receiver_identity_public_key in webhook payload");
        (
            StatusCode::BAD_REQUEST,
            Json(Value::String("missing receiver_identity_public_key".into())),
        )
    })?;

    // Compute payment hash from preimage
    let preimage_bytes = hex::decode(&payment_preimage).map_err(|e| {
        trace!("invalid preimage hex: {}", e);
        (
            StatusCode::BAD_REQUEST,
            Json(Value::String("invalid preimage".into())),
        )
    })?;
    let payment_hash = sha256::Hash::hash(&preimage_bytes).to_string();

    // Look up invoice
    let invoice = db
        .get_invoice_by_payment_hash(&payment_hash)
        .await
        .map_err(|e| {
            error!("failed to get invoice: {}", e);
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(Value::String("internal server error".into())),
            )
        })?;

    let Some(invoice) = invoice else {
        debug!(
            "no invoice found for payment hash {} from webhook",
            payment_hash
        );
        return Ok(());
    };

    // Verify invoice belongs to the receiver
    if invoice.user_pubkey != receiver_pubkey {
        warn!(
            "webhook invoice user mismatch: expected={}, got={}",
            receiver_pubkey, invoice.user_pubkey
        );
        return Ok(());
    }

    let amount_received_sat = match &payload.htlc_amount {
        Some(amount) if amount.unit == "SATOSHI" => Some(amount.value),
        Some(amount) if amount.unit == "MILLISATOSHI" => {
            if amount.value % 1000 != 0 {
                warn!(
                    "truncating htlc_amount from {} msat to {} sat",
                    amount.value,
                    amount.value / 1000
                );
            }
            Some(amount.value / 1000)
        }
        Some(amount) => {
            warn!("unexpected htlc_amount unit: {}", amount.unit);
            None
        }
        None => None,
    };

    // Logged because a null amount_sat in the outgoing webhook is otherwise
    // unattributable after the fact. Kept unmodelled rather than projected onto
    // known fields, so fields SSP adds later still show up. The preimage is
    // stripped: it is proof of payment, and logs leave the database's trust
    // boundary.
    if amount_received_sat.is_none() {
        let mut redacted: Value = serde_json::from_slice(body).unwrap_or(Value::Null);
        if let Some(object) = redacted.as_object_mut() {
            object.remove("payment_preimage");
        }
        debug!("no usable htlc_amount for {payment_hash}, payload: {redacted}");
    } else {
        trace!("htlc_amount present in webhook payload for {payment_hash}");
    }

    // Handle the invoice paid event
    if let Err(e) = handle_invoice_paid(
        db,
        webhook_service,
        &payment_hash,
        &payment_preimage,
        amount_received_sat,
        invoice_paid_trigger,
    )
    .await
    {
        error!(
            "failed to handle webhook invoice paid for {}: {}",
            payment_hash, e
        );
        return Err((
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(Value::String("internal server error".into())),
        ));
    }

    debug!(
        "webhook processed: invoice {} paid for pubkey {}",
        payment_hash, receiver_pubkey
    );
    Ok(())
}

fn validate_nostr_zap_request(
    amount_msat: u64,
    event: &Event,
    receipt_pubkey: XOnlyPublicKey,
) -> Result<(), (StatusCode, Json<Value>)> {
    if event.kind != Kind::ZapRequest {
        trace!("nostr event is incorrect kind");
        return Err(lnurl_error("invalid nostr event"));
    }

    // 1. It MUST have a valid nostr signature
    if event.verify().is_err() {
        trace!("invalid nostr event, does not verify");
        return Err(lnurl_error("invalid nostr event"));
    }

    // 2. It MUST have tags
    if event.tags.is_empty() {
        trace!("invalid nostr event, missing tags");
        return Err(lnurl_error("invalid nostr event"));
    }

    // 3. It MUST have only one p tag
    if event
        .tags
        .iter()
        .filter_map(nostr::Tag::single_letter_tag)
        .filter(|t| t.is_lowercase() && t.character == Alphabet::P)
        .count()
        != 1
    {
        trace!("invalid nostr event, missing or multiple 'p' tags");
        return Err(lnurl_error("invalid nostr event"));
    }

    // 4. It MUST have 0 or 1 e tags
    if event
        .tags
        .iter()
        .filter_map(nostr::Tag::single_letter_tag)
        .filter(|t| t.is_lowercase() && t.character == Alphabet::E)
        .count()
        > 1
    {
        trace!("invalid nostr event, multiple 'e' tags");
        return Err(lnurl_error("invalid nostr event"));
    }

    // 5. There should be a relays tag with the relays to send the zap receipt to.
    if !event
        .tags
        .iter()
        .any(|t| matches!(t.as_standardized(), Some(TagStandard::Relays(_))))
    {
        trace!("invalid nostr event, missing relay tag");
        return Err(lnurl_error("invalid nostr event"));
    }

    // 6. If there is an amount tag, it MUST be equal to the amount query parameter.
    if let Some(millisats) = event.tags.iter().find_map(|t| {
        if let Some(TagStandard::Amount { millisats, .. }) = t.as_standardized() {
            Some(millisats)
        } else {
            None
        }
    }) && *millisats != amount_msat
    {
        trace!("invalid nostr event, amount does not match");
        return Err(lnurl_error("invalid nostr event"));
    }

    // 7. If there is an 'a' tag, it MUST be a valid event coordinate
    // NOTE: Assuming the tag is well-formed and contains the necessary fields, because it's standard.

    // 8. There MUST be 0 or 1 P tags. If there is one, it MUST be equal to the
    // zap receipt's pubkey, which is the key this user's receipts are signed
    // with. A sender holds it already, having read it from the LNURL-pay
    // response, so setting it pins the key they expect to see sign the receipt.
    let mut uppercase_p_tags = event.tags.iter().filter(|t| {
        t.single_letter_tag()
            .is_some_and(|t| t.is_uppercase() && t.character == Alphabet::P)
    });
    if let Some(tag) = uppercase_p_tags.next() {
        if uppercase_p_tags.next().is_some() {
            trace!("invalid nostr event, multiple 'P' tags");
            return Err(lnurl_error("invalid nostr event"));
        }

        let pinned_signer = tag
            .content()
            .and_then(|content| nostr::PublicKey::parse(content).ok())
            .and_then(|pubkey| pubkey.xonly().ok());
        if pinned_signer != Some(receipt_pubkey) {
            trace!("invalid nostr event, 'P' tag is not the receipt signer");
            return Err(lnurl_error("invalid nostr event"));
        }
    }

    Ok(())
}

/// The `nostrPubkey` an address advertises. NIP-57 validates a receipt against
/// this, so it must be the key the publisher signs that address's receipts
/// with. `None` when the service runs without a nostr key, which is also how it
/// reports that it supports no zaps.
fn user_nostr_pubkey(
    nostr_keys: Option<&nostr::Keys>,
    owner_pubkey: &str,
) -> Result<Option<XOnlyPublicKey>, (StatusCode, Json<Value>)> {
    let Some(nostr_keys) = nostr_keys else {
        return Ok(None);
    };

    let xonly_pubkey = derive_user_nostr_keys(nostr_keys, owner_pubkey)
        .map_err(|e| {
            error!("could not derive the receipt signing key: {e}");
            lnurl_error("internal server error")
        })?
        .public_key
        .xonly()
        .map_err(|e| {
            error!("derived nostr pubkey could not be parsed: {:?}", e);
            lnurl_error("internal server error")
        })?;
    Ok(Some(xonly_pubkey))
}

/// Warn when a zap request names an lnurl other than the address being paid,
/// which NIP-57 expects to match.
///
/// Logged rather than rejected while the shape of real traffic is measured:
/// senders emit bech32, bare lightning addresses and plain URLs, and a
/// deployment serving several domains may see legitimate cross-domain values.
fn log_lnurl_tag_mismatch(event: &Event, domain: &str, username: &str) {
    let Some(tag) = event.tags.iter().find_map(|t| {
        if let Some(TagStandard::Lnurl(lnurl)) = t.as_standardized() {
            Some(lnurl.clone())
        } else {
            None
        }
    }) else {
        return;
    };

    match decode_lnurl_tag(&tag) {
        Some(decoded) if lnurl_targets_address(&decoded, domain, username) => {}
        Some(decoded) => warn!(
            "zap request lnurl tag names {}, but the invoice is for {username}@{domain}",
            for_log(&decoded)
        ),
        None => warn!(
            "zap request lnurl tag could not be decoded: {}",
            for_log(&tag)
        ),
    }
}

/// Bound a sender-supplied value before it reaches the log. A tag carries
/// whatever fits in a zap request, which is `MAX_NOSTR_EVENT_SIZE` bytes.
fn for_log(value: &str) -> String {
    /// Longer than any real lnurl, which runs to a couple of hundred
    /// characters in its bech32 form.
    const MAX_LOGGED_CHARS: usize = 256;

    let mut logged: String = value.chars().take(MAX_LOGGED_CHARS).collect();
    if logged.chars().count() < value.chars().count() {
        logged.push_str("... (truncated)");
    }
    logged
}

/// Resolve an `lnurl` tag to the http(s) URL it stands for. Accepts the bech32
/// form the spec describes plus the bare lightning address and plain URL forms
/// senders also emit.
fn decode_lnurl_tag(tag: &str) -> Option<String> {
    if let Ok((hrp, data)) = bech32::decode(tag)
        && hrp.to_lowercase() == "lnurl"
    {
        return String::from_utf8(data).ok();
    }

    if let Some((name, domain)) = tag.split_once('@')
        && !name.is_empty()
        && !domain.is_empty()
        && !domain.contains('/')
    {
        return Some(format!("https://{domain}/.well-known/lnurlp/{name}"));
    }

    tag.contains("://").then(|| tag.to_string())
}

/// Whether an lnurl-pay URL addresses `username` at `domain`, across the LUD-16
/// well-known path and the shorter path this service also serves.
fn lnurl_targets_address(lnurl: &str, domain: &str, username: &str) -> bool {
    let rest = LNURL_SCHEME_PREFIXES
        .iter()
        .find_map(|prefix| lnurl.strip_prefix(prefix))
        .or_else(|| lnurl.split_once("://").map(|(_, rest)| rest))
        .unwrap_or(lnurl)
        .trim_end_matches('/')
        .to_lowercase();
    let rest = strip_lud16_tag(&rest);

    let domain = domain.to_lowercase();
    let username = sanitize_username(username);
    rest == format!("{domain}/.well-known/lnurlp/{username}")
        || rest == format!("{domain}/lnurlp/{username}")
}

fn strip_lud16_tag(username_or_url: &str) -> &str {
    username_or_url
        .split_once('+')
        .map_or(username_or_url, |(untagged, _)| untagged)
}

fn validate_username(username: &str) -> Result<(), (StatusCode, Json<Value>)> {
    if username.chars().take(65).count() > 64 {
        return Err((
            StatusCode::BAD_REQUEST,
            Json(Value::String("username too long".into())),
        ));
    }

    let regex = Regex::new(USERNAME_VALIDATION_REGEX).map_err(|e| {
        error!("failed to compile regex: {}", e);
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(Value::String("internal server error".into())),
        )
    })?;

    if !regex.is_match(username) {
        trace!("invalid username doesn't match regex");
        return Err((
            StatusCode::BAD_REQUEST,
            Json(Value::String("invalid username".into())),
        ));
    }

    // This covers `_`, the name of a domain's default address in LUD-16: its
    // user would receive payments meant for the domain's owner.
    if !username.chars().any(|c| c.is_ascii_alphanumeric()) {
        return Err((
            StatusCode::BAD_REQUEST,
            Json(Value::String("username has no letter or digit".into())),
        ));
    }

    Ok(())
}

/// Enforce the advertised LUD-06 min/max sendable bounds on the callback. The
/// sending wallet is expected to honor them, but a direct client can request
/// any amount, so the service rejects out-of-bounds amounts itself. Bounds and
/// `amount_msat` are all in millisatoshi.
fn validate_amount_bounds(
    amount_msat: u64,
    min_sendable: u64,
    max_sendable: u64,
) -> Result<(), (StatusCode, Json<Value>)> {
    if amount_msat < min_sendable || amount_msat > max_sendable {
        trace!(
            "amount out of bounds: {amount_msat} msat, allowed {min_sendable}..={max_sendable} msat"
        );
        return Err(lnurl_error("amount out of bounds"));
    }
    Ok(())
}

fn validate_description(description: Option<&str>) -> Result<(), (StatusCode, Json<Value>)> {
    if description.is_some_and(|description| description.chars().take(256).count() > 255) {
        return Err((
            StatusCode::BAD_REQUEST,
            Json(Value::String("description too long".into())),
        ));
    }
    Ok(())
}

/// Take the metadata request's signature and timestamp from the headers,
/// falling back to the query string only where a header is absent.
///
/// A present header wins outright, and one that fails to parse is refused
/// rather than falling through, so a query parameter can never override what a
/// client put in the header. The response carries preimages, which is why the
/// credential belongs in a header: a query string lands in proxy and access
/// logs.
fn metadata_credentials(
    headers: &HeaderMap,
    query_signature: Option<String>,
    query_timestamp: Option<u64>,
) -> Result<(String, u64), (StatusCode, Json<Value>)> {
    let signature = match headers.get(METADATA_SIGNATURE_HEADER) {
        Some(value) => Some(
            value
                .to_str()
                .map_err(|_| malformed_header(METADATA_SIGNATURE_HEADER))?
                .to_string(),
        ),
        None => query_signature,
    };
    let timestamp = match headers.get(METADATA_TIMESTAMP_HEADER) {
        Some(value) => Some(
            value
                .to_str()
                .ok()
                .and_then(|value| value.parse().ok())
                .ok_or_else(|| malformed_header(METADATA_TIMESTAMP_HEADER))?,
        ),
        None => query_timestamp,
    };

    match (signature, timestamp) {
        (Some(signature), Some(timestamp)) => Ok((signature, timestamp)),
        _ => Err((
            StatusCode::BAD_REQUEST,
            Json(Value::String("missing signature or timestamp".into())),
        )),
    }
}

fn malformed_header(name: &str) -> (StatusCode, Json<Value>) {
    trace!("malformed '{name}' header");
    (
        StatusCode::BAD_REQUEST,
        Json(Value::String(format!("malformed '{name}' header"))),
    )
}

/// Parse the identity pubkey and DER signature a signed request carries.
/// Independent of the message the signature covers.
fn parse_signed_request(
    pubkey: &str,
    signature: &str,
) -> Result<(PublicKey, Signature), (StatusCode, Json<Value>)> {
    let pubkey = parse_pubkey(pubkey)?;
    let signature = hex::decode(signature).map_err(|e| {
        trace!("invalid signature, could not decode: {}", e);
        (
            StatusCode::BAD_REQUEST,
            Json(Value::String("invalid signature".into())),
        )
    })?;
    let signature = Signature::from_der(&signature).map_err(|e| {
        trace!("invalid signature, could not parse: {:?}", e);
        (
            StatusCode::BAD_REQUEST,
            Json(Value::String("invalid signature".into())),
        )
    })?;

    Ok((pubkey, signature))
}

fn parse_der_or_compact(signature: &str) -> Option<Signature> {
    let signature = hex::decode(signature).ok()?;
    Signature::from_der(&signature)
        .or_else(|_| Signature::from_compact(&signature))
        .ok()
}

/// Whether a signed request's timestamp is inside the accept window, bounded
/// symmetrically so a device whose clock runs fast still works.
fn timestamp_is_fresh(timestamp: u64) -> bool {
    is_fresh_at(timestamp, now_u64())
}

fn is_fresh_at(timestamp: u64, now: u64) -> bool {
    let diff = timestamp.abs_diff(now);
    if diff > ACCEPTABLE_TIME_DIFF_SECS {
        trace!(
            "invalid timestamp, too far off: {}, now: {}, diff: {}",
            timestamp, now, diff
        );
        return false;
    }
    true
}

fn invalid_timestamp() -> (StatusCode, Json<Value>) {
    (
        StatusCode::BAD_REQUEST,
        Json(Value::String("invalid timestamp".into())),
    )
}

/// Distinct from a rejected signature so a partner can tell a stale
/// authorization from a mis-signed one. Both sides sign the same timestamp, so
/// this covers a handover that took longer than the accept window.
fn transfer_expired() -> (StatusCode, Json<Value>) {
    (
        StatusCode::BAD_REQUEST,
        Json(Value::String(
            "transfer authorization is expired or not yet valid".into(),
        )),
    )
}

/// Naming the actual domain separates "signed for another domain" from "not
/// signed by this key", which is the difference between diagnosing a proxy that
/// rewrites `Host` in minutes or with a packet capture. The caller chose the
/// header that resolved to this domain, so the response tells it nothing new.
fn invalid_signature_for_domain(domain: &str) -> (StatusCode, Json<Value>) {
    (
        StatusCode::BAD_REQUEST,
        Json(Value::String(format!(
            "invalid signature for domain '{domain}'"
        ))),
    )
}

/// Append the timestamp the way every pre-v2 message did.
fn legacy_timestamped(message: &str, timestamp: u64) -> String {
    format!("{message}-{timestamp}")
}

/// The messages a register signature may cover, most-preferred first.
fn register_candidates(
    domain: &str,
    username: &str,
    description: Option<&str>,
    timestamp: u64,
) -> Vec<Candidate> {
    vec![
        Candidate::v2(
            signed_message::register(domain, username, description, timestamp),
            SignedRoute::Register,
            timestamp,
        ),
        // Commits to neither the domain nor the description, so a legacy
        // signature can still be aimed at another served domain by header.
        // TODO: drop at the legacy cutoff, and flip
        // `register_signature_still_verifies_against_the_legacy_message`.
        Candidate::legacy(
            legacy_timestamped(username, timestamp),
            SignedRoute::Register,
            ClaimExpiry::Bounded(timestamp),
        ),
    ]
}

/// The messages an unregister signature may cover, most-preferred first.
///
/// The legacy `unregister:` prefix domain-separates deletion from the other
/// pre-v2 messages. The bare legacy form is `register`'s own, and a statement
/// claimed by one route is spent for the other.
///
/// TODO: drop both legacy candidates at the cutoff.
fn unregister_candidates(domain: &str, username: &str, timestamp: u64) -> Vec<Candidate> {
    vec![
        Candidate::v2(
            signed_message::unregister(domain, username, timestamp),
            SignedRoute::Unregister,
            timestamp,
        ),
        Candidate::legacy(
            legacy_timestamped(&format!("unregister:{username}"), timestamp),
            SignedRoute::Unregister,
            ClaimExpiry::Bounded(timestamp),
        ),
        Candidate::legacy(
            legacy_timestamped(username, timestamp),
            SignedRoute::Unregister,
            ClaimExpiry::Bounded(timestamp),
        ),
    ]
}

/// The messages a recover signature may cover, most-preferred first.
///
/// `raw_pubkey` is the path segment verbatim, which is what the legacy message
/// was built from; the v2 message uses the parsed, normalized form.
fn recover_candidates(
    domain: &str,
    pubkey: &PublicKey,
    raw_pubkey: &str,
    timestamp: u64,
) -> Vec<Candidate> {
    vec![
        Candidate::v2(
            signed_message::recover(domain, &pubkey.to_string(), timestamp),
            SignedRoute::Recover,
            timestamp,
        ),
        // Byte-identical to the legacy metadata message, so a legacy recover
        // signature is a valid credential for the metadata route until the
        // cutoff. TODO: drop at the legacy cutoff.
        Candidate::legacy(
            legacy_timestamped(raw_pubkey, timestamp),
            SignedRoute::Recover,
            ClaimExpiry::Bounded(timestamp),
        ),
    ]
}

/// The messages a metadata signature may cover, most-preferred first. See
/// [`recover_candidates`] for the shared legacy message.
fn metadata_candidates(
    domain: &str,
    pubkey: &PublicKey,
    raw_pubkey: &str,
    timestamp: u64,
) -> Vec<Candidate> {
    vec![
        Candidate::v2(
            signed_message::metadata(domain, &pubkey.to_string(), timestamp),
            SignedRoute::Metadata,
            timestamp,
        ),
        // TODO: drop at the legacy cutoff.
        Candidate::legacy(
            legacy_timestamped(raw_pubkey, timestamp),
            SignedRoute::Metadata,
            ClaimExpiry::Bounded(timestamp),
        ),
    ]
}

/// The message the current owner's transfer signature may cover.
///
/// A timestamp selects v2 outright with no legacy fallback, which is what makes
/// stripping it from a v2 request fail rather than downgrade.
fn transfer_from_candidates(
    domain: &str,
    username: &str,
    from_pubkey: &PublicKey,
    to_pubkey: &PublicKey,
    raw_to_pubkey: &str,
    timestamp: Option<u64>,
) -> Vec<Candidate> {
    match timestamp {
        Some(timestamp) => vec![Candidate::v2(
            signed_message::transfer_from(
                domain,
                username,
                &from_pubkey.to_string(),
                &to_pubkey.to_string(),
                timestamp,
            ),
            SignedRoute::Transfer,
            timestamp,
        )],
        None => vec![legacy_transfer_candidate(username, raw_to_pubkey)],
    }
}

/// The message the transferee's signature may cover. Role-tagged and
/// description-committing, so it is not the bytes the current owner signed.
fn transfer_to_candidates(
    domain: &str,
    username: &str,
    from_pubkey: &PublicKey,
    to_pubkey: &PublicKey,
    raw_to_pubkey: &str,
    description: Option<&str>,
    timestamp: Option<u64>,
) -> Vec<Candidate> {
    match timestamp {
        Some(timestamp) => vec![Candidate::v2(
            signed_message::transfer_to(
                domain,
                username,
                &from_pubkey.to_string(),
                &to_pubkey.to_string(),
                description,
                timestamp,
            ),
            SignedRoute::Transfer,
            timestamp,
        )],
        None => vec![legacy_transfer_candidate(username, raw_to_pubkey)],
    }
}

/// The pre-v2 transfer message, signed identically by both parties: it names
/// neither the domain, nor the time, nor the current owner, so one pair of
/// signatures authorizes one transfer wherever it is submitted. Its claim is
/// therefore never pruned.
///
/// TODO: drop at the legacy cutoff, along with the accumulated unbounded rows.
fn legacy_transfer_candidate(username: &str, raw_to_pubkey: &str) -> Candidate {
    Candidate::legacy(
        format!("transfer:{username}-{raw_to_pubkey}"),
        SignedRoute::Transfer,
        ClaimExpiry::Unbounded,
    )
}

/// The response when the signed name is not the one the pubkey holds, whether
/// the read saw that or the delete raced with a change.
fn unregister_name_mismatch() -> (StatusCode, Json<Value>) {
    (
        StatusCode::CONFLICT,
        Json(Value::String(
            "signature does not cover the registered address".into(),
        )),
    )
}

/// What an unregister request does to the address a pubkey holds.
#[derive(Debug, PartialEq, Eq)]
enum UnregisterAction {
    /// The signature names the registered address: remove it.
    Delete,
    /// The pubkey holds no address, so the request's goal already holds.
    AlreadyGone,
    /// The pubkey holds an address the signature does not name.
    NameMismatch,
}

/// Decide an unregister from the name the signature covers and the address the
/// pubkey holds.
///
/// The signature approves removing one specific name, so a name it does not
/// cover is never removed, whichever address the pubkey currently holds.
fn unregister_action(signed_name: &str, registered: Option<&User>) -> UnregisterAction {
    match registered {
        None => UnregisterAction::AlreadyGone,
        Some(user) if user.name == signed_name => UnregisterAction::Delete,
        Some(_) => UnregisterAction::NameMismatch,
    }
}

/// A route whose requests carry an identity-key signature.
///
/// Names the claim rows a route writes and the legacy counter it increments.
/// `Recover` and `Metadata` claim nothing: they are reads, and claiming them
/// would break legitimate client retries.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SignedRoute {
    Register,
    Unregister,
    Transfer,
    Recover,
    Metadata,
}

impl SignedRoute {
    const ALL: [Self; 5] = [
        Self::Register,
        Self::Unregister,
        Self::Transfer,
        Self::Recover,
        Self::Metadata,
    ];

    fn as_str(self) -> &'static str {
        match self {
            Self::Register => "register",
            Self::Unregister => "unregister",
            Self::Transfer => "transfer",
            Self::Recover => "recover",
            Self::Metadata => "metadata",
        }
    }

    fn index(self) -> usize {
        match self {
            Self::Register => 0,
            Self::Unregister => 1,
            Self::Transfer => 2,
            Self::Recover => 3,
            Self::Metadata => 4,
        }
    }
}

/// How long the claim over a message must be retained.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ClaimExpiry {
    /// The message carries this timestamp, so the claim may be pruned once
    /// [`timestamp_is_fresh`] rejects it on its own.
    ///
    /// Retention is tied to the accept window: widening
    /// `ACCEPTABLE_TIME_DIFF_SECS` requires extending retention first.
    Bounded(u64),
    /// Nothing bounds the message in time. Dropping the claim would put the
    /// statement back in play, since no other check refuses it later.
    Unbounded,
}

impl ClaimExpiry {
    fn expires_at(self) -> i64 {
        match self {
            // Saturating: an unrepresentable expiry only retains the claim
            // longer, and the timestamp is already bounded to now anyway.
            Self::Bounded(timestamp) => {
                i64::try_from(timestamp.saturating_add(ACCEPTABLE_TIME_DIFF_SECS))
                    .unwrap_or(i64::MAX)
            }
            Self::Unbounded => i64::MAX,
        }
    }
}

/// A message a signature may cover, carrying everything the route needs once it
/// matches.
///
/// Pairing the message with its expiry here, rather than at the claim call, is
/// what keeps a route from claiming an untimestamped message with a prunable
/// expiry, which would let the claim be forgotten while the message stays
/// valid.
struct Candidate {
    message: String,
    expiry: ClaimExpiry,
    route: SignedRoute,
    /// A pre-v2 message, accepted only for the compatibility window.
    legacy: bool,
}

impl Candidate {
    fn v2(message: String, route: SignedRoute, timestamp: u64) -> Self {
        Self {
            message,
            expiry: ClaimExpiry::Bounded(timestamp),
            route,
            legacy: false,
        }
    }

    fn legacy(message: String, route: SignedRoute, expiry: ClaimExpiry) -> Self {
        Self {
            message,
            expiry,
            route,
            legacy: true,
        }
    }
}

/// Legacy verifies since the last flush, per route.
///
/// Counted rather than logged per verify: these are unauthenticated paths, so a
/// line per legacy verify would be caller-driven unbounded log volume. The tail
/// reading zero everywhere for 30 consecutive days is the gate on dropping the
/// legacy candidates.
static LEGACY_VERIFIES: [AtomicU64; SignedRoute::ALL.len()] =
    [const { AtomicU64::new(0) }; SignedRoute::ALL.len()];

/// Target the legacy-usage line is logged on, so a deployment can route it
/// somewhere durable without keeping the rest of this module's output.
pub const LEGACY_SIGNATURE_TARGET: &str = "breez_lnurl::legacy_signatures";

fn record_legacy_verify(route: SignedRoute) {
    LEGACY_VERIFIES[route.index()].fetch_add(1, Ordering::Relaxed);
}

/// Take and reset the counts since the last drain, one entry per route
/// including the zeroes: a route silently missing from the report cannot be
/// told apart from a route that has stopped seeing legacy traffic.
fn drain_legacy_verifies() -> Vec<(&'static str, u64)> {
    SignedRoute::ALL
        .iter()
        .map(|route| {
            (
                route.as_str(),
                LEGACY_VERIFIES[route.index()].swap(0, Ordering::Relaxed),
            )
        })
        .collect()
}

/// Log one line per interval, so the pre-v2 tail is observable before the
/// legacy candidates are dropped.
pub fn spawn_legacy_signature_reporter() {
    tokio::spawn(async move {
        loop {
            tokio::time::sleep(LEGACY_REPORT_INTERVAL).await;
            let counts: Vec<String> = drain_legacy_verifies()
                .into_iter()
                .map(|(route, count)| format!("{route}={count}"))
                .collect();
            info!(
                target: LEGACY_SIGNATURE_TARGET,
                "legacy signed-message verifies: {}",
                counts.join(" ")
            );
        }
    });
}

/// Verify `signature` against each candidate, accepting the first match.
/// Returns the candidate whose exact bytes it covered, which is what identifies
/// the statement to claim.
fn verify_candidates<'a>(
    pubkey: &PublicKey,
    signature: &Signature,
    candidates: &'a [Candidate],
    domain: &str,
) -> Result<&'a Candidate, (StatusCode, Json<Value>)> {
    let secp = Secp256k1::new();
    for candidate in candidates {
        if verify_signature_ecdsa(&secp, &candidate.message, signature, pubkey).is_ok() {
            if candidate.legacy {
                record_legacy_verify(candidate.route);
            }
            return Ok(candidate);
        }
    }

    trace!("invalid signature, no candidate message verified for domain '{domain}'");
    Err(invalid_signature_for_domain(domain))
}

/// Identify the statement a signature authorized, for the claim record.
///
/// Hashes what was authorized rather than the signature bytes: ECDSA
/// signatures are malleable, so keying on them would let a reshaped signature
/// re-authorize a statement that was already claimed.
fn statement_hash(pubkey: &PublicKey, signed_message: &str) -> [u8; 32] {
    let mut engine = sha256::Hash::engine();
    engine.input(pubkey.to_string().as_bytes());
    // Separator: the pubkey is fixed-width hex, but the boundary is still worth
    // marking so no pubkey/message split can be read two ways.
    engine.input(b"\x00");
    engine.input(signed_message.as_bytes());
    sha256::Hash::from_engine(engine).to_byte_array()
}

/// Look up what stands between `username` and whoever is asking. See
/// [`LnurlRepository::name_status`] for what `asking_pubkey` changes.
async fn name_status<DB>(
    state: &State<DB>,
    domain: &str,
    username: &str,
    asking_pubkey: Option<&str>,
) -> Result<NameStatus, (StatusCode, Json<Value>)>
where
    DB: LnurlRepository,
{
    state
        .db
        .name_status(domain, username, asking_pubkey)
        .await
        .map_err(|e| {
            error!("failed to execute query: {}", e);
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(Value::String("internal server error".into())),
            )
        })
}

/// Claim the statement a verified signature authorized, rejecting a replay.
///
/// A statement is claimable once, whichever route presents it and whichever
/// host the request was addressed to. Claims before the route acts, so a replay
/// cannot slip in alongside the request it copies.
///
/// A client that has to retry re-signs, which produces a fresh timestamp and so
/// a statement of its own. Resending identical bytes is rejected.
async fn claim_statement<DB>(
    state: &State<DB>,
    pubkey: &PublicKey,
    candidate: &Candidate,
) -> Result<(), (StatusCode, Json<Value>)>
where
    DB: LnurlRepository,
{
    let claimed = state
        .db
        .claim_signed_message(
            &statement_hash(pubkey, &candidate.message),
            candidate.route.as_str(),
            candidate.expiry.expires_at(),
        )
        .await
        .map_err(|e| {
            error!("failed to claim signed message: {e}");
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(Value::String("internal server error".into())),
            )
        })?;

    if claimed {
        return Ok(());
    }

    trace!(
        "signature already used, rejecting on '{}'",
        candidate.route.as_str()
    );
    Err((
        StatusCode::CONFLICT,
        Json(Value::String("signature has already been used".into())),
    ))
}

fn parse_pubkey(pubkey: &str) -> Result<PublicKey, (StatusCode, Json<Value>)> {
    let pubkey = hex::decode(pubkey).map_err(|e| {
        trace!("invalid pubkey, could not decode: {}", e);
        (
            StatusCode::BAD_REQUEST,
            Json(Value::String("invalid pubkey".into())),
        )
    })?;
    let pubkey = PublicKey::from_slice(&pubkey).map_err(|e| {
        trace!("invalid pubkey, could not parse: {}", e);
        (
            StatusCode::BAD_REQUEST,
            Json(Value::String("invalid pubkey".into())),
        )
    })?;
    Ok(pubkey)
}

fn get_metadata(domain: &str, user: &User) -> String {
    json!(vec![
        vec![
            "text/plain",
            &shown_description(&user.name, domain, user.description.as_deref()),
        ],
        vec!["text/identifier", &format!("{}@{}", user.name, domain)],
    ])
    .to_string()
}

/// The metadata the server sent a payer who asked `actual_domain` for `user`.
/// The payer checks the invoice against it.
fn metadata_sent_to_payer(user: &User, actual_domain: &str) -> String {
    replace_domain(
        &get_metadata(&user.domain, user),
        &user.domain,
        actual_domain,
    )
}

fn lnurl_error(message: &str) -> (StatusCode, Json<Value>) {
    (
        StatusCode::OK,
        Json(Value::Object(
            vec![
                ("status".into(), Value::String("ERROR".to_string())),
                ("reason".into(), Value::String(message.to_string())),
            ]
            .into_iter()
            .collect(),
        )),
    )
}

#[derive(Debug, Deserialize)]
struct SspWebhookPayload {
    #[serde(rename = "type")]
    event_type: String,
    payment_preimage: Option<String>,
    receiver_identity_public_key: Option<String>,
    /// What the payer sent, any partner fee included.
    htlc_amount: Option<SspAmount>,
}

#[derive(Debug, Deserialize)]
struct SspAmount {
    value: i64,
    unit: String,
}

async fn sanitize_domain<DB>(
    state: &State<DB>,
    domain: &str,
) -> Result<String, (StatusCode, Json<Value>)> {
    let domain = domain.trim().to_lowercase();
    // The server serves an alias as its target or not at all.
    if state.aliases.read().await.contains_key(&domain) {
        warn!("domain alias not served: {domain}");
        return Err((StatusCode::NOT_FOUND, Json(Value::String(String::new()))));
    }
    let domains = state.domains.read().await;
    if domains.contains_key(&domain) {
        return Ok(domain);
    }
    // An empty allow-list falls open to any host, for local/test setups only.
    // Never on mainnet: there it must be an explicit deny.
    if domains.is_empty() && !state.is_mainnet {
        return Ok(domain);
    }
    warn!("domain not allowed: {}", domain);
    Err((StatusCode::NOT_FOUND, Json(Value::String(String::new()))))
}

pub struct Host(pub String);

impl<S> FromRequestParts<S> for Host
where
    S: Send + Sync,
{
    type Rejection = (StatusCode, Json<Value>);

    async fn from_request_parts(parts: &mut Parts, _state: &S) -> Result<Self, Self::Rejection> {
        if let Some(host) = parts.headers.get("host").and_then(|h| h.to_str().ok()) {
            return Ok(Host(host.to_string()));
        }

        if let Some(authority) = parts.uri.authority() {
            return Ok(Host(authority.to_string()));
        }

        Err((
            StatusCode::BAD_REQUEST,
            Json(Value::String("missing host header".into())),
        ))
    }
}

#[cfg(test)]
mod tests;
