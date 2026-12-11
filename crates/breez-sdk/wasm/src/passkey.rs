use std::sync::Arc;

use wasm_bindgen::prelude::*;

use crate::{
    error::WasmResult,
    models::{
        Seed,
        passkey_prf_provider::{PrfProvider, WasmPrfProvider},
    },
};

/// Relying Party and user identity for the built-in provider on the
/// zero-config path (ignored when you inject your own provider).
#[macros::extern_wasm_bindgen(breez_sdk_spark::passkey::PasskeyProviderOptions)]
pub struct PasskeyProviderOptions {
    /// Relying Party ID. Unset uses the Breez shared RP.
    pub rp_id: Option<String>,
    /// Relying Party name. Unset uses the SDK default (`"Breez"`).
    pub rp_name: Option<String>,
    /// `user.name`: the account identifier the picker shows beneath the
    /// display name (e.g. `john@doe.com`). Unset uses `rpName`.
    pub user_name: Option<String>,
    /// `user.displayName`: the human-friendly name shown most
    /// prominently (e.g. `John Doe`). Unset uses `userName`.
    pub user_display_name: Option<String>,
}

/// Configuration for `PasskeyClient`.
#[macros::extern_wasm_bindgen(breez_sdk_spark::passkey::PasskeyConfig)]
pub struct PasskeyConfig {
    /// Wallet label for `register` / `signIn` when no label is given.
    /// Unset falls back to the internal default `"Default"`.
    pub default_label: Option<String>,
    /// Relying Party and user identity for the built-in provider on the
    /// zero-config path.
    pub provider_options: Option<PasskeyProviderOptions>,
    /// Always rejected here: a SOCKS5 proxy cannot be honoured on WASM.
    pub proxy: Option<crate::models::ProxyConfig>,
}

/// One-shot capability + configuration probe returned by
/// `PasskeyClient.checkAvailability`. Collapses `isSupported` +
/// `checkDomainAssociation` into one tagged value hosts branch on.
#[macros::extern_wasm_bindgen(breez_sdk_spark::passkey::PasskeyAvailability)]
pub enum PasskeyAvailability {
    Available,
    PrfUnsupported,
    NotAssociated { source: String, reason: String },
    Skipped { reason: String },
}

/// A wallet derived from a passkey.
#[macros::extern_wasm_bindgen(breez_sdk_spark::passkey::Wallet)]
pub struct Wallet {
    /// The derived seed.
    pub seed: Seed,
    /// The label used for derivation.
    pub label: String,
}

/// A passkey credential from `register` or `signIn`. `credentialId` is
/// always set. `userId` is set on registration, and on sign-in when the
/// provider surfaces it. The attestation fields (`aaguid`,
/// `backupEligible`) are populated on registration and null on sign-in
/// (an assertion carries no attestation). AAGUID is unverified: a
/// display hint only, never a trust signal.
#[macros::extern_wasm_bindgen(breez_sdk_spark::passkey::PasskeyCredential)]
pub struct PasskeyCredential {
    #[serde(with = "serde_bytes")]
    #[tsify(type = "Uint8Array")]
    pub credential_id: Vec<u8>,
    #[serde(with = "serde_bytes")]
    #[tsify(type = "Uint8Array")]
    pub user_id: Option<Vec<u8>>,
    #[serde(with = "serde_bytes")]
    #[tsify(type = "Uint8Array")]
    pub aaguid: Option<Vec<u8>>,
    pub backup_eligible: Option<bool>,
}

/// A created credential, plus the PRF outputs when the browser evaluated
/// them during the create ceremony. `seeds` is null when it did not, so
/// the caller derives through `deriveSeeds`.
///
/// Seeds returned here must equal what `deriveSeeds` returns for the same
/// salts: the wallet is derived from them either way, so a mismatch means
/// register and sign-in land on different wallets.
#[macros::extern_wasm_bindgen(breez_sdk_spark::passkey::CreatePasskeyOutput)]
pub struct CreatePasskeyOutput {
    pub credential: PasskeyCredential,
    #[tsify(type = "Uint8Array[] | null")]
    pub seeds: Option<Vec<Vec<u8>>>,
}

/// Request shape for `PasskeyClient.register`.
#[macros::extern_wasm_bindgen(breez_sdk_spark::passkey::RegisterRequest)]
pub struct RegisterRequest {
    pub label: Option<String>,
    #[tsify(type = "Uint8Array[]")]
    pub exclude_credentials: Option<Vec<Vec<u8>>>,
}

/// Response shape for `PasskeyClient.register`.
#[macros::extern_wasm_bindgen(breez_sdk_spark::passkey::RegisterResponse)]
pub struct RegisterResponse {
    pub wallet: Wallet,
    pub credential: Option<PasskeyCredential>,
}

/// Request shape for `PasskeyClient.signIn`.
#[macros::extern_wasm_bindgen(breez_sdk_spark::passkey::SignInRequest)]
pub struct SignInRequest {
    pub label: Option<String>,
    #[tsify(type = "Uint8Array[]")]
    pub allow_credentials: Option<Vec<Vec<u8>>>,
    pub prefer_immediately_available_credentials: Option<bool>,
}

/// Response shape for `PasskeyClient.signIn`.
#[macros::extern_wasm_bindgen(breez_sdk_spark::passkey::SignInResponse)]
pub struct SignInResponse {
    pub wallet: Wallet,
    pub labels: Vec<String>,
    pub credential: Option<PasskeyCredential>,
}

/// Request shape for `PasskeyClient.connectWithPasskey`.
#[macros::extern_wasm_bindgen(breez_sdk_spark::passkey::ConnectWithPasskeyRequest)]
pub struct ConnectWithPasskeyRequest {
    pub label: Option<String>,
    #[tsify(type = "Uint8Array[]")]
    pub allow_credentials: Option<Vec<Vec<u8>>>,
    #[tsify(type = "Uint8Array[]")]
    pub exclude_credentials: Option<Vec<Vec<u8>>>,
}

/// Response shape for `PasskeyClient.connectWithPasskey`.
#[macros::extern_wasm_bindgen(breez_sdk_spark::passkey::ConnectWithPasskeyResponse)]
pub struct ConnectWithPasskeyResponse {
    pub wallet: Wallet,
    pub credential: Option<PasskeyCredential>,
    pub labels: Vec<String>,
}

/// High-level orchestrator that collapses register / sign-in flows
/// into single calls. See the matching Rust types for full semantics;
/// the JS surface is a thin wasm-bindgen wrapper.
#[wasm_bindgen]
pub struct PasskeyClient {
    inner: breez_sdk_spark::passkey::PasskeyClient,
    /// Kept so `supportsImmediateMediation` can query the provider
    /// directly: the core client does not expose this capability.
    provider: Arc<WasmPrfProvider>,
}

#[wasm_bindgen]
impl PasskeyClient {
    /// Create a `PasskeyClient` backed by the supplied `PrfProvider` and
    /// the default Nostr-backed label store. `breezApiKey` enables
    /// authenticated (NIP-42) relay access for label storage; omit for
    /// public relays only.
    #[wasm_bindgen(constructor)]
    pub fn new(
        prf_provider: PrfProvider,
        breez_api_key: Option<String>,
        config: Option<PasskeyConfig>,
    ) -> WasmResult<PasskeyClient> {
        let provider = Arc::new(WasmPrfProvider::new(prf_provider));
        Ok(Self {
            inner: breez_sdk_spark::passkey::PasskeyClient::new(
                provider.clone(),
                breez_api_key,
                config.map(Into::into),
            )?,
            provider,
        })
    }

    /// One-shot capability probe (PRF support + domain association)
    /// hosts can gate UX on.
    #[wasm_bindgen(js_name = "checkAvailability")]
    pub async fn check_availability(&self) -> WasmResult<PasskeyAvailability> {
        Ok(self.inner.check_availability().await?.into())
    }

    /// Whether this browser advertises `WebAuthn` immediate mediation: the
    /// silent single-CTA probe (a no-credential sign-in fast-fails with no
    /// UI) works here, so a web host can pick single- vs two-button
    /// onboarding. Web-only and WASM-only: native does the silent probe
    /// inherently, so there is nothing to query off-web.
    #[wasm_bindgen(js_name = "supportsImmediateMediation")]
    pub async fn supports_immediate_mediation(&self) -> bool {
        self.provider.supports_immediate_mediation().await
    }

    /// First-time setup. Drives the platform's create-passkey ceremony
    /// then derives the wallet seed in the same PRF assertion ceremony
    /// where the platform supports it.
    #[wasm_bindgen(js_name = "register")]
    pub async fn register(&self, request: RegisterRequest) -> WasmResult<RegisterResponse> {
        Ok(self.inner.register(request.into()).await?.into())
    }

    /// Returning-user sign-in. With `label` set, uses the fast path
    /// (one ceremony, no Nostr round-trip). With `label` omitted,
    /// derives the default-label wallet and discovers the user's
    /// label set in the same ceremony.
    #[wasm_bindgen(js_name = "signIn")]
    pub async fn sign_in(&self, request: SignInRequest) -> WasmResult<SignInResponse> {
        Ok(self.inner.sign_in(request.into()).await?.into())
    }

    /// Single-CTA onboarding: silent sign-in that falls through to
    /// registration when no credential exists on the device. Pins
    /// immediate mediation, so on web only use it where the browser
    /// advertises it (`supportsImmediateMediation`); otherwise the silent
    /// probe degrades to the standard picker and a dismiss does not fall
    /// through to register, so
    /// present an explicit create / sign-in choice instead. Called without
    /// a `label`, the response `labels` lists a returning user's wallets
    /// for a picker.
    #[wasm_bindgen(js_name = "connectWithPasskey")]
    pub async fn connect_with_passkey(
        &self,
        request: ConnectWithPasskeyRequest,
    ) -> WasmResult<ConnectWithPasskeyResponse> {
        Ok(self
            .inner
            .connect_with_passkey(request.into())
            .await?
            .into())
    }

    /// Label sub-object. List / publish labels for this passkey's identity.
    #[wasm_bindgen(js_name = "labels")]
    pub fn labels(&self) -> PasskeyLabels {
        PasskeyLabels {
            inner: self.inner.labels(),
        }
    }
}

/// Label sub-object surfaced from `PasskeyClient.labels()`.
#[wasm_bindgen]
pub struct PasskeyLabels {
    inner: Arc<breez_sdk_spark::passkey::PasskeyLabels>,
}

#[wasm_bindgen]
impl PasskeyLabels {
    /// List labels published for this passkey's identity.
    #[wasm_bindgen(js_name = "list")]
    pub async fn list(&self) -> WasmResult<Vec<String>> {
        Ok(self.inner.list().await?)
    }

    /// Idempotently publish `label` for this passkey's identity.
    #[wasm_bindgen(js_name = "store")]
    pub async fn store(&self, label: String) -> WasmResult<()> {
        Ok(self.inner.store(label).await?)
    }
}
