//! High-level passkey orchestration. [`PasskeyClient`] is the ergonomic
//! entry point for hosts: it composes the lower-level [`Passkey`]
//! (label store + identity cache) and the [`PrfProvider`] trait into a
//! handful of named flows that match real onboarding UI states.

use std::sync::Arc;

use super::Passkey;
use super::error::{PasskeyError, PrfProviderError};
use super::models::{PasskeyConfig, PasskeyCredential, SetupWalletRequest, Wallet};
use super::passkey_prf_provider::PrfProvider;
#[cfg(test)]
use super::{LabelStore, LabelStoreBuilder};

/// Single-value result of [`PasskeyClient::check_availability`].
/// Collapses [`PrfProvider::is_supported`] +
/// [`PrfProvider::check_domain_association`] into one variant per
/// distinct host UX reaction.
#[derive(Debug, Clone)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Enum))]
pub enum PasskeyAvailability {
    /// PRF is supported and the platform's domain-association check
    /// (when present) passed. Safe to proceed with register / sign-in.
    Available,
    /// The authenticator does not implement the `WebAuthn` PRF
    /// extension. Hosts gate the passkey UX path off this value.
    PrfUnsupported,
    /// PRF is supported but the platform's out-of-band verification
    /// (iOS AASA / Android assetlinks / browser `rpId` scope) reports a
    /// configuration mismatch. The strings carry the verification
    /// origin and the concrete reason for diagnostic UI.
    NotAssociated { source: String, reason: String },
    /// Domain-association verification was not performed (no source,
    /// SSR context, etc.). Not a negative signal; passkey flows are
    /// still safe to attempt.
    Skipped { reason: String },
}

/// Request shape for [`PasskeyClient::register`].
#[derive(Debug, Default, Clone)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct RegisterRequest {
    /// User-chosen label for the new wallet. Defaults to the configured
    /// default label when `None`. Always published to the label
    /// store as part of registration.
    #[cfg_attr(feature = "uniffi", uniffi(default = None))]
    pub label: Option<String>,

    /// Optional list of already-registered credential IDs. Prevents
    /// registering the same device twice: when any entry matches a
    /// credential already on the device, the platform raises
    /// [`crate::passkey::PrfProviderError::CredentialAlreadyExists`]
    /// so the host can flip the user to the sign-in path. Unset is
    /// treated as empty. Forwarded to [`PrfProvider::create_passkey`].
    #[cfg_attr(feature = "uniffi", uniffi(default = None))]
    pub exclude_credentials: Option<Vec<Vec<u8>>>,
}

/// Response from [`PasskeyClient::register`].
#[derive(Debug, Clone)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct RegisterResponse {
    /// The newly-derived wallet for [`RegisterRequest::label`].
    pub wallet: Wallet,
    /// The credential the platform just registered. Persist
    /// [`PasskeyCredential::credential_id`] to populate
    /// `exclude_credentials` on future [`PasskeyClient::register`]
    /// calls. Always set on the register path.
    pub credential: Option<PasskeyCredential>,
}

/// Request shape for [`PasskeyClient::sign_in`].
#[derive(Debug, Default, Clone)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct SignInRequest {
    /// When present, the fast path: one ceremony, no label-store
    /// query. When absent, triggers discovery: derives the configured
    /// default label and also returns the user's full label set in
    /// [`SignInResponse::labels`].
    #[cfg_attr(feature = "uniffi", uniffi(default = None))]
    pub label: Option<String>,

    /// Optional credential IDs the assertion is restricted to
    /// (reauthentication of a known user). Unset or empty lets the OS
    /// pick any matching credential for this RP. Forwarded to
    /// [`crate::passkey::DeriveSeedsRequest::allow_credentials`].
    #[cfg_attr(feature = "uniffi", uniffi(default = None))]
    pub allow_credentials: Option<Vec<Vec<u8>>>,

    /// Forwarded to
    /// [`crate::passkey::DeriveSeedsRequest::prefer_immediately_available_credentials`].
    #[cfg_attr(feature = "uniffi", uniffi(default = None))]
    pub prefer_immediately_available_credentials: Option<bool>,
}

/// Response from [`PasskeyClient::sign_in`].
#[derive(Debug, Clone)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct SignInResponse {
    pub wallet: Wallet,
    /// Empty on the fast path. Populated on discovery (or empty if
    /// the label store was unreachable).
    pub labels: Vec<String>,
    /// The credential the user signed in with, when the underlying
    /// [`PrfProvider`] surfaces it. `None` for providers that don't
    /// expose this signal (CLI / file-backed / hardware). Only
    /// `credential_id` and, when the provider surfaces it, `user_id`
    /// are set: a sign-in assertion carries no attestation.
    pub credential: Option<PasskeyCredential>,
}

/// Request shape for [`PasskeyClient::connect_with_passkey`].
#[derive(Debug, Default, Clone)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct ConnectWithPasskeyRequest {
    /// Wallet label. Defaults to the configured default label when
    /// `None`. Used both for the silent sign-in attempt and, if it
    /// fast-fails, for the fallback registration.
    #[cfg_attr(feature = "uniffi", uniffi(default = None))]
    pub label: Option<String>,

    /// Optional credential IDs to restrict the sign-in attempt to
    /// (reauthentication path). A non-empty list runs the modal sign-in
    /// rather than the immediate probe (a pin means a credential is already
    /// known). See [`SignInRequest::allow_credentials`]. Ignored on the
    /// fallback registration path.
    #[cfg_attr(feature = "uniffi", uniffi(default = None))]
    pub allow_credentials: Option<Vec<Vec<u8>>>,

    /// Optional already-registered credential IDs to surface
    /// duplicates on the fallback registration path. See
    /// [`RegisterRequest::exclude_credentials`]. Ignored on the
    /// silent sign-in attempt.
    #[cfg_attr(feature = "uniffi", uniffi(default = None))]
    pub exclude_credentials: Option<Vec<Vec<u8>>>,
}

/// Response from [`PasskeyClient::connect_with_passkey`].
///
/// `credential` carries whichever credential signed in or was
/// registered, when the provider surfaces it. The register path also
/// populates the attestation fields (`aaguid`, `backup_eligible`). The
/// sign-in path sets only `credential_id` and, when the provider
/// surfaces it, `user_id`.
///
/// `labels` is the user's discovered label set when `request.label` was
/// `None` (the returning-user multi-wallet case): `wallet` is the default
/// label, and a host showing more than one entry lets the user pick
/// another via [`PasskeyClient::sign_in`]. Empty on the register path (a
/// new user has no other labels) and when a specific label was requested.
#[derive(Debug, Clone)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct ConnectWithPasskeyResponse {
    pub wallet: Wallet,
    pub credential: Option<PasskeyCredential>,
    pub labels: Vec<String>,
}

/// High-level orchestration over a [`PrfProvider`] and the internal
/// Nostr-backed label store. Two named flows match the real onboarding
/// states:
///
/// - [`Self::register`]: first-time setup (create credential + derive
///   wallet + publish label) in one ceremony where the platform
///   supports dual-salt PRF.
/// - [`Self::sign_in`]: returning user. Fast path when the host has
///   the label cached locally; cold-restore-with-discovery when not.
///
/// Label management hangs off the [`Self::labels`] sub-object.
///
/// The `breez_api_key` is the Breez relay key used for authenticated
/// (NIP-42) label storage. Hosts that already construct the SDK
/// [`crate::Config`] can use [`Self::from_config`] to forward it.
#[derive(Clone)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Object))]
pub struct PasskeyClient {
    passkey: Passkey,
}

#[cfg_attr(feature = "uniffi", uniffi::export(async_runtime = "tokio"))]
impl PasskeyClient {
    /// Construct with the default Nostr-backed label store.
    ///
    /// Fails when `config` carries a proxy the relay transport cannot
    /// honour, rather than letting a wallet be created whose label can
    /// never be published.
    #[cfg_attr(feature = "uniffi", uniffi::constructor)]
    pub fn new(
        prf_provider: Arc<dyn PrfProvider>,
        breez_api_key: Option<String>,
        config: Option<PasskeyConfig>,
    ) -> Result<Self, PasskeyError> {
        Ok(Self {
            passkey: Passkey::new(prf_provider, breez_api_key, config)?,
        })
    }

    /// One-shot capability + configuration probe. Collapses
    /// [`PrfProvider::is_supported`] and
    /// [`PrfProvider::check_domain_association`] into a single value
    /// hosts can branch on.
    pub async fn check_availability(&self) -> Result<PasskeyAvailability, PasskeyError> {
        self.passkey.check_availability().await
    }

    /// First-time setup. Drives [`PrfProvider::create_passkey`], which
    /// returns the seeds inline where the platform evaluates PRF during
    /// the create ceremony; otherwise the wallet-derivation flow behind
    /// [`Passkey::setup_wallet`] runs as a second ceremony. The label is
    /// validated before anything is created, and published in the
    /// background: it may still be in flight when this returns `Ok`.
    pub async fn register(
        &self,
        request: RegisterRequest,
    ) -> Result<RegisterResponse, PasskeyError> {
        // Validate before anything is created: an invalid label would
        // otherwise mint a real passkey and only then fail, and the
        // recovery that failure points at runs the same validation on the
        // same label.
        let label = self.passkey.resolve_label(request.label)?;
        let salts = Passkey::wallet_salts(&label);

        // Ask for the PRF outputs in the create ceremony itself. A platform
        // that returns them removes the assertion below, and with it the
        // window where the credential exists but is not yet resolvable.
        let created = self
            .passkey
            .prf_provider()
            .create_passkey(
                request.exclude_credentials.unwrap_or_default(),
                salts.clone(),
            )
            .await?;
        let credential = created.credential;

        if let Some(seeds) = created.seeds.filter(|seeds| seeds.len() == salts.len()) {
            let setup = self
                .passkey
                .finish_wallet_setup(
                    label,
                    seeds,
                    Some(credential.credential_id.clone()),
                    credential.user_id.clone(),
                    true,
                )
                .await
                // Same contract as the fallback below: the passkey exists
                // from here on, so an authenticator failure has to carry it
                // or the host's recovery strands it.
                .map_err(|e| match e {
                    PasskeyError::Prf(source) => PasskeyError::CreatedButNotDerived {
                        credential_id: credential.credential_id.clone(),
                        source,
                    },
                    other => other,
                })?;
            return Ok(RegisterResponse {
                wallet: setup.wallet,
                credential: Some(credential),
            });
        }

        let setup = match self
            .passkey
            .setup_wallet(SetupWalletRequest {
                label: Some(label),
                publish_label: true,
                // Pin the derive to the just-created credential so the
                // seed comes from it, not another resident passkey for
                // this RP that the OS could otherwise resolve.
                allow_credentials: vec![credential.credential_id.clone()],
                prefer_immediately_available_credentials: None,
            })
            .await
        {
            Ok(setup) => setup,
            // The credential is on the device from here on, so the error
            // has to carry it. Dropping it leaves the host unable to tell
            // "nothing was created" from "created, not derived", and the
            // natural recovery (register again) strands this passkey.
            //
            // Only the authenticator's own failures are wrapped: the rest
            // are SDK-internal and keep their own variant, so hosts have
            // one shape to unwrap rather than two.
            Err(PasskeyError::Prf(source)) => {
                return Err(PasskeyError::CreatedButNotDerived {
                    credential_id: credential.credential_id,
                    source,
                });
            }
            Err(e) => return Err(e),
        };

        Ok(RegisterResponse {
            wallet: setup.wallet,
            credential: Some(credential),
        })
    }

    /// Returning-user sign-in. Fast path (`label` set) skips the
    /// label-store query; discovery path (`label = None`) derives
    /// the configured default label and lists the user's labels in
    /// the same ceremony. Never re-publishes the label.
    pub async fn sign_in(&self, request: SignInRequest) -> Result<SignInResponse, PasskeyError> {
        let discovery = request.label.is_none();

        let setup = self
            .passkey
            .setup_wallet(SetupWalletRequest {
                label: request.label,
                publish_label: false,
                allow_credentials: request.allow_credentials.unwrap_or_default(),
                prefer_immediately_available_credentials: request
                    .prefer_immediately_available_credentials,
            })
            .await?;

        // The credential observed during the derive ceremony, carried
        // back on the setup result. A sign-in assertion carries no
        // attestation.
        let credential = setup
            .credential_id
            .map(|id| PasskeyCredential::from_assertion(id, setup.user_id));

        let labels = if discovery {
            self.passkey.list_labels().await.unwrap_or_default()
        } else {
            Vec::new()
        };

        Ok(SignInResponse {
            wallet: setup.wallet,
            labels,
            credential,
        })
    }

    /// Single-CTA onboarding: silent sign-in, falling through to
    /// registration when no credential exists on the device.
    ///
    /// The silent sign-in pins `prefer_immediately_available_credentials =
    /// true` regardless of [`SignInRequest`]: the fallback depends on the OS
    /// fast-failing with [`PrfProviderError::CredentialNotFound`] when no
    /// local credential exists. Only `CredentialNotFound` flips to the
    /// register path; every other error (`Cancel`, `Timeout`, ...) propagates
    /// unchanged.
    ///
    /// On WASM the silent sign-in maps to `WebAuthn` `uiMode: 'immediate'`
    /// where the browser advertises it. Web hosts gate on the browser's
    /// immediate-mediation capability (the WASM client surfaces it):
    /// without it the probe shows the standard picker and a dismiss is a
    /// cancel, not `CredentialNotFound`, so it never reaches register.
    /// Present an explicit create / sign-in choice there instead.
    pub async fn connect_with_passkey(
        &self,
        request: ConnectWithPasskeyRequest,
    ) -> Result<ConnectWithPasskeyResponse, PasskeyError> {
        let sign_in_result = self
            .sign_in(SignInRequest {
                label: request.label.clone(),
                allow_credentials: request.allow_credentials,
                prefer_immediately_available_credentials: Some(true),
            })
            .await;

        match sign_in_result {
            Ok(response) => Ok(ConnectWithPasskeyResponse {
                wallet: response.wallet,
                credential: response.credential,
                // Discovery labels (populated when `label` was None) so a
                // returning multi-wallet user can be offered a picker.
                labels: response.labels,
            }),
            Err(PasskeyError::Prf(PrfProviderError::CredentialNotFound(_))) => {
                let register_response = self
                    .register(RegisterRequest {
                        label: request.label,
                        exclude_credentials: request.exclude_credentials,
                    })
                    .await?;
                Ok(ConnectWithPasskeyResponse {
                    wallet: register_response.wallet,
                    credential: register_response.credential,
                    // New user: nothing to pick from.
                    labels: Vec::new(),
                })
            }
            Err(e) => Err(e),
        }
    }

    /// Label sub-object. List or publish labels for this passkey's
    /// identity.
    pub fn labels(&self) -> Arc<PasskeyLabels> {
        Arc::new(PasskeyLabels {
            passkey: self.passkey.clone(),
        })
    }
}

/// Convenience constructors that don't cross the `UniFFI` boundary.
impl PasskeyClient {
    /// Build from the SDK's [`crate::Config`], reusing its `api_key` and
    /// `proxy` for the default Nostr-backed label store.
    ///
    /// A proxy already set on `passkey_config` wins; otherwise the one on
    /// `sdk_config` is inherited, so the label relays do not connect direct
    /// while the rest of the SDK is tunnelled.
    pub fn from_config(
        prf_provider: Arc<dyn PrfProvider>,
        sdk_config: &crate::Config,
        passkey_config: Option<PasskeyConfig>,
    ) -> Result<Self, PasskeyError> {
        let mut passkey_config = passkey_config.unwrap_or_default();
        if passkey_config.proxy.is_none() {
            passkey_config.proxy.clone_from(&sdk_config.proxy);
        }
        Self::new(
            prf_provider,
            sdk_config.api_key.clone(),
            Some(passkey_config),
        )
    }

    /// Test-only: construct with a custom [`LabelStore`] builder so unit
    /// tests inject an in-memory store instead of reaching Nostr relays.
    #[cfg(test)]
    pub(crate) fn new_with_store_builder(
        prf_provider: Arc<dyn PrfProvider>,
        breez_api_key: Option<String>,
        config: Option<PasskeyConfig>,
        store_builder: LabelStoreBuilder,
    ) -> Self {
        Self {
            passkey: Passkey::new_with_store_builder(
                prf_provider,
                breez_api_key,
                config,
                store_builder,
            )
            .expect("test config is valid"),
        }
    }
}

/// Label sub-object surfaced from [`PasskeyClient::labels`]. Holds a
/// clone of the parent [`Passkey`] so calls re-use its cached identity.
#[cfg_attr(feature = "uniffi", derive(uniffi::Object))]
pub struct PasskeyLabels {
    passkey: Passkey,
}

#[cfg_attr(feature = "uniffi", uniffi::export(async_runtime = "tokio"))]
impl PasskeyLabels {
    /// List labels published for this passkey's identity.
    pub async fn list(&self) -> Result<Vec<String>, PasskeyError> {
        self.passkey.list_labels().await
    }

    /// Idempotently publish `label` for this passkey's identity.
    pub async fn store(&self, label: String) -> Result<(), PasskeyError> {
        self.passkey.store_label(label).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;
    use std::sync::Mutex;

    use super::super::error::PrfProviderError;
    use super::super::{CreatePasskeyOutput, DeriveSeedsOutput, DeriveSeedsRequest};
    // Wasm-safe tokio (tokio_with_wasm under wasm-bindgen-test) so the sleep in
    // wait_for_stored uses web timers instead of std::time, which is unsupported
    // on wasm32-unknown-unknown.
    use platform_utils::tokio;

    /// Salt-aware mock that produces deterministic per-salt PRF
    /// outputs so multi-salt ceremonies can round-trip through tests.
    /// Also tracks `create_passkey` calls so registration flows can be
    /// asserted on.
    struct MockProvider {
        base: [u8; 32],
        salts_seen: Mutex<HashMap<String, Vec<u8>>>,
        create_calls: Mutex<usize>,
        fail_create: bool,
        /// FIFO of errors to return from `derive_seeds`. Each call pops
        /// the front; when empty, `derive_seeds` succeeds.
        derive_errors: Mutex<Vec<PrfProviderError>>,
        /// Credential ID surfaced from `derive_seeds`, mimicking a
        /// provider that reports the signed-in credential. `None` mirrors
        /// providers that don't expose it (CLI / file-backed / hardware).
        derive_credential_id: Option<Vec<u8>>,
        /// User handle surfaced from `derive_seeds` alongside the
        /// credential ID.
        derive_user_id: Option<Vec<u8>>,
        /// `allow_credentials` seen on each `derive_seeds` call, so tests
        /// can assert pinning.
        derive_allow: Mutex<Vec<Vec<Vec<u8>>>>,
        /// Return PRF outputs from the create ceremony, as an
        /// authenticator supporting `prf.eval` at registration does.
        prf_at_create: bool,
        /// Return fewer outputs than salts, as an authenticator that drops
        /// `prf.eval.second` does.
        partial_prf_at_create: bool,
    }

    impl MockProvider {
        fn new(base: [u8; 32]) -> Self {
            Self {
                base,
                salts_seen: Mutex::new(HashMap::new()),
                create_calls: Mutex::new(0),
                fail_create: false,
                derive_errors: Mutex::new(Vec::new()),
                derive_credential_id: None,
                derive_user_id: None,
                derive_allow: Mutex::new(Vec::new()),
                prf_at_create: false,
                partial_prf_at_create: false,
            }
        }

        /// Surface `credential_id` from `derive_seeds`, mimicking a
        /// sign-in assertion that reports which credential the user picked.
        fn with_derive_credential_id(mut self, credential_id: Vec<u8>) -> Self {
            self.derive_credential_id = Some(credential_id);
            self
        }

        /// Surface the asserted credential's user handle from `derive_seeds`.
        fn with_derive_user_id(mut self, user_id: Vec<u8>) -> Self {
            self.derive_user_id = Some(user_id);
            self
        }

        fn unsupported() -> Self {
            Self {
                fail_create: true,
                ..Self::new([0u8; 32])
            }
        }

        fn queue_derive_error(&self, err: PrfProviderError) {
            self.derive_errors.lock().unwrap().push(err);
        }

        /// Mimic an authenticator that evaluates PRF during the create
        /// ceremony, so `register` needs no assertion.
        fn with_prf_at_create(mut self) -> Self {
            self.prf_at_create = true;
            self
        }

        /// Mimic an authenticator that evaluates PRF at create but drops
        /// all but the first output, which is not a usable derive.
        fn with_partial_prf_at_create(mut self) -> Self {
            self.prf_at_create = true;
            self.partial_prf_at_create = true;
            self
        }

        fn output_for(&self, salt: &str) -> Vec<u8> {
            let mut cache = self.salts_seen.lock().unwrap();
            if let Some(v) = cache.get(salt) {
                return v.clone();
            }
            let mut out = [0u8; 32];
            for (i, b) in salt.bytes().enumerate() {
                out[i % 32] ^= b;
            }
            for (i, byte) in out.iter_mut().enumerate() {
                *byte ^= self.base[i];
            }
            let v = out.to_vec();
            cache.insert(salt.to_string(), v.clone());
            v
        }
    }

    #[macros::async_trait]
    impl PrfProvider for MockProvider {
        async fn derive_seeds(
            &self,
            request: DeriveSeedsRequest,
        ) -> Result<DeriveSeedsOutput, PrfProviderError> {
            self.derive_allow
                .lock()
                .unwrap()
                .push(request.allow_credentials.clone());
            if let Some(err) = {
                let mut errs = self.derive_errors.lock().unwrap();
                if errs.is_empty() {
                    None
                } else {
                    Some(errs.remove(0))
                }
            } {
                return Err(err);
            }
            Ok(DeriveSeedsOutput {
                seeds: request
                    .salts
                    .into_iter()
                    .map(|s| self.output_for(&s))
                    .collect(),
                credential_id: self.derive_credential_id.clone(),
                user_id: self.derive_user_id.clone(),
            })
        }

        async fn is_supported(&self) -> Result<bool, PrfProviderError> {
            Ok(true)
        }

        async fn create_passkey(
            &self,
            _exclude_credentials: Vec<Vec<u8>>,
            salts: Vec<String>,
        ) -> Result<CreatePasskeyOutput, PrfProviderError> {
            if self.fail_create {
                return Err(PrfProviderError::PrfNotSupported);
            }
            {
                let mut count = self.create_calls.lock().unwrap();
                *count = count.checked_add(1).expect("create_calls overflow");
            }
            let seeds = self.prf_at_create.then(|| {
                let take = if self.partial_prf_at_create {
                    1
                } else {
                    salts.len()
                };
                salts
                    .iter()
                    .take(take)
                    .map(|s| self.output_for(s))
                    .collect()
            });
            Ok(CreatePasskeyOutput {
                credential: PasskeyCredential {
                    credential_id: vec![0xab, 0xcd, 0xef],
                    user_id: Some(vec![0u8; 16]),
                    aaguid: Some(vec![0; 16]),
                    backup_eligible: Some(true),
                },
                seeds,
            })
        }
    }

    /// Records the calls the orchestrator makes against the label store.
    #[derive(Default)]
    struct StoreCalls {
        /// Labels handed to `store_label`, in order.
        stored: Vec<String>,
        /// Number of `list_labels` queries.
        list_calls: usize,
    }

    /// In-memory [`LabelStore`] so client unit tests never reach the Nostr
    /// relays. Records every call into a shared [`StoreCalls`] so tests can
    /// assert the publish / query contract, not just that nothing panicked.
    struct MockLabelStore {
        keys: bitcoin::secp256k1::Keypair,
        calls: Arc<Mutex<StoreCalls>>,
    }

    #[macros::async_trait]
    impl LabelStore for MockLabelStore {
        async fn store_label(&self, label: &str) -> Result<(), PasskeyError> {
            self.calls.lock().unwrap().stored.push(label.to_string());
            Ok(())
        }

        async fn list_labels(&self) -> Result<Vec<String>, PasskeyError> {
            let mut calls = self.calls.lock().unwrap();
            calls.list_calls = calls
                .list_calls
                .checked_add(1)
                .expect("list_calls overflow");
            Ok(Vec::new())
        }

        fn signing_keys(&self) -> bitcoin::secp256k1::Keypair {
            self.keys
        }
    }

    /// A [`PasskeyClient`] backed by the in-memory label store (no network),
    /// plus the shared [`StoreCalls`] recording what the client published or
    /// queried. Every store this client builds shares the one recorder.
    fn client_with_store(
        prf_provider: Arc<dyn PrfProvider>,
        config: Option<PasskeyConfig>,
    ) -> (PasskeyClient, Arc<Mutex<StoreCalls>>) {
        let calls = Arc::new(Mutex::new(StoreCalls::default()));
        let store_calls = calls.clone();
        let builder: LabelStoreBuilder = Arc::new(move |keys, _api_key| {
            Arc::new(MockLabelStore {
                keys,
                calls: store_calls.clone(),
            }) as Arc<dyn LabelStore>
        });
        let client = PasskeyClient::new_with_store_builder(prf_provider, None, config, builder);
        (client, calls)
    }

    /// Store-agnostic [`client_with_store`] for tests that don't inspect
    /// label persistence.
    fn test_client(
        prf_provider: Arc<dyn PrfProvider>,
        config: Option<PasskeyConfig>,
    ) -> PasskeyClient {
        client_with_store(prf_provider, config).0
    }

    /// Poll until the spawned label publish lands, since it no longer
    /// completes before `register` returns.
    async fn wait_for_stored(store: &Arc<Mutex<StoreCalls>>, expected: &str) {
        for _ in 0..100 {
            if store.lock().unwrap().stored.iter().any(|l| l == expected) {
                return;
            }
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
        panic!("label '{expected}' was not stored");
    }

    #[macros::async_test_all]
    async fn register_returns_credential_and_publishes_label() {
        let provider = Arc::new(MockProvider::new([7u8; 32]));
        let (client, store) = client_with_store(provider.clone(), None);
        let response = client
            .register(RegisterRequest {
                label: Some("alice".to_string()),
                ..Default::default()
            })
            .await
            .unwrap();

        let credential = response
            .credential
            .expect("register surfaces the credential");
        assert_eq!(credential.credential_id, vec![0xab, 0xcd, 0xef]);
        assert_eq!(credential.user_id.expect("user_id").len(), 16);
        // Registration is the one ceremony that carries attestation, so
        // the full credential shape must round-trip (hosts key UI off it:
        // aaguid -> provider name, backup_eligible -> sync status).
        assert_eq!(credential.aaguid.expect("aaguid").len(), 16);
        assert_eq!(credential.backup_eligible, Some(true));
        assert_eq!(*provider.create_calls.lock().unwrap(), 1);
        assert_eq!(response.wallet.label, "alice");
        // Registration publishes the label exactly once. It now happens off
        // the setup path, so wait for the spawned task before asserting.
        wait_for_stored(&store, "alice").await;
        assert_eq!(store.lock().unwrap().stored, vec!["alice".to_string()]);
    }

    #[macros::async_test_all]
    async fn register_propagates_create_passkey_failure() {
        let provider = Arc::new(MockProvider::unsupported());
        let client = test_client(provider, None);
        let result = client.register(RegisterRequest::default()).await;
        assert!(matches!(
            result.unwrap_err(),
            PasskeyError::Prf(PrfProviderError::PrfNotSupported)
        ));
    }

    #[macros::async_test_all]
    async fn sign_in_fast_path_returns_wallet_without_listing() {
        let provider = Arc::new(MockProvider::new([0u8; 32]));
        let (client, store) = client_with_store(provider.clone(), None);
        let response = client
            .sign_in(SignInRequest {
                label: Some("personal".to_string()),
                ..Default::default()
            })
            .await
            .unwrap();
        assert_eq!(response.wallet.label, "personal");
        // create_passkey is NOT called on the sign-in path.
        assert_eq!(*provider.create_calls.lock().unwrap(), 0);
        // Fast path: the store is never queried (the reason `labels` is
        // empty), and a known label is never re-published.
        let calls = store.lock().unwrap();
        assert_eq!(calls.list_calls, 0);
        assert!(calls.stored.is_empty());
        assert!(response.labels.is_empty());
    }

    #[macros::async_test_all]
    async fn register_pins_derive_to_created_credential() {
        let provider = Arc::new(MockProvider::new([7u8; 32]));
        let client = test_client(provider.clone(), None);
        client
            .register(RegisterRequest {
                label: Some("alice".to_string()),
                ..Default::default()
            })
            .await
            .unwrap();
        // The seed derive is pinned to the credential create_passkey
        // returned, so the OS resolves it and not another resident passkey.
        let allow = provider.derive_allow.lock().unwrap();
        assert!(!allow.is_empty());
        for call in allow.iter() {
            assert_eq!(call, &vec![vec![0xab, 0xcd, 0xef]]);
        }
    }

    #[macros::async_test_all]
    async fn register_returns_the_created_credentials_user_id() {
        // The derive ceremony after the create reports a different handle.
        let provider = Arc::new(MockProvider::new([7u8; 32]).with_derive_user_id(vec![0x0b; 16]));
        let client = test_client(provider.clone(), None);
        let response = client
            .register(RegisterRequest {
                label: Some("alice".to_string()),
                ..Default::default()
            })
            .await
            .unwrap();
        assert!(!provider.derive_allow.lock().unwrap().is_empty());
        let credential = response
            .credential
            .expect("register returns the created credential");
        assert_eq!(credential.user_id, Some(vec![0u8; 16]));
    }

    #[macros::async_test_all]
    async fn register_skips_the_assertion_when_create_evaluates_prf() {
        let provider = Arc::new(MockProvider::new([7u8; 32]).with_prf_at_create());
        let client = test_client(provider.clone(), None);
        let with_prf = client
            .register(RegisterRequest {
                label: Some("alice".to_string()),
                ..Default::default()
            })
            .await
            .unwrap();

        // No assertion ran, so nothing can race the new credential
        // becoming resolvable.
        assert!(provider.derive_allow.lock().unwrap().is_empty());
        assert!(with_prf.credential.is_some());

        // Same wallet either way: the fast path is a shortcut, not a
        // different derivation.
        let fallback_provider = Arc::new(MockProvider::new([7u8; 32]));
        let fallback = test_client(fallback_provider.clone(), None)
            .register(RegisterRequest {
                label: Some("alice".to_string()),
                ..Default::default()
            })
            .await
            .unwrap();
        assert!(!fallback_provider.derive_allow.lock().unwrap().is_empty());
        assert_eq!(mnemonic_of(&with_prf.wallet), mnemonic_of(&fallback.wallet));
        assert_eq!(with_prf.wallet.label, fallback.wallet.label);
    }

    #[macros::async_test_all]
    async fn register_falls_back_when_create_returns_partial_seeds() {
        // One output for two salts is not a usable derive, so the guard
        // must reject it rather than deriving from a short set.
        let provider = Arc::new(MockProvider::new([7u8; 32]).with_partial_prf_at_create());
        let partial = test_client(provider.clone(), None)
            .register(RegisterRequest {
                label: Some("alice".to_string()),
                ..Default::default()
            })
            .await
            .unwrap();

        // The assertion ran, so the fallback path produced this wallet.
        assert!(!provider.derive_allow.lock().unwrap().is_empty());

        let full_provider = Arc::new(MockProvider::new([7u8; 32]));
        let full = test_client(full_provider.clone(), None)
            .register(RegisterRequest {
                label: Some("alice".to_string()),
                ..Default::default()
            })
            .await
            .unwrap();
        assert_eq!(mnemonic_of(&partial.wallet), mnemonic_of(&full.wallet));
    }

    fn mnemonic_of(wallet: &Wallet) -> String {
        match &wallet.seed {
            crate::Seed::Mnemonic { mnemonic, .. } => mnemonic.clone(),
            other @ crate::Seed::Entropy(_) => {
                panic!("expected a mnemonic seed, got {other:?}")
            }
        }
    }

    #[macros::async_test_all]
    async fn sign_in_surfaces_credential_id_without_attestation() {
        // Provider reports the signed-in credential; a sign-in assertion
        // carries no attestation, so only credential_id is populated.
        let provider = Arc::new(
            MockProvider::new([0u8; 32]).with_derive_credential_id(vec![0x01, 0x02, 0x03]),
        );
        let client = test_client(provider, None);
        let response = client
            .sign_in(SignInRequest {
                label: Some("personal".to_string()),
                ..Default::default()
            })
            .await
            .unwrap();
        let credential = response
            .credential
            .expect("sign-in surfaces the asserted credential");
        assert_eq!(credential.credential_id, vec![0x01, 0x02, 0x03]);
        assert!(credential.user_id.is_none());
        assert!(credential.aaguid.is_none());
        assert!(credential.backup_eligible.is_none());
    }

    #[macros::async_test_all]
    async fn sign_in_surfaces_user_id_from_the_assertion() {
        let provider = Arc::new(
            MockProvider::new([0u8; 32])
                .with_derive_credential_id(vec![0x01, 0x02, 0x03])
                .with_derive_user_id(vec![0x0a; 16]),
        );
        let client = test_client(provider, None);
        let response = client
            .sign_in(SignInRequest {
                label: Some("personal".to_string()),
                ..Default::default()
            })
            .await
            .unwrap();
        let credential = response
            .credential
            .expect("sign-in surfaces the asserted credential");
        assert_eq!(credential.credential_id, vec![0x01, 0x02, 0x03]);
        assert_eq!(credential.user_id, Some(vec![0x0a; 16]));
        assert!(credential.aaguid.is_none());
        assert!(credential.backup_eligible.is_none());
    }

    #[macros::async_test_all]
    async fn sign_in_drops_user_id_without_credential_id() {
        let provider = Arc::new(MockProvider::new([0u8; 32]).with_derive_user_id(vec![0x0a; 16]));
        let client = test_client(provider, None);
        let response = client
            .sign_in(SignInRequest {
                label: Some("personal".to_string()),
                ..Default::default()
            })
            .await
            .unwrap();
        assert!(response.credential.is_none());
    }

    #[macros::async_test_all]
    async fn sign_in_wallet_is_independent_of_user_id() {
        let request = || SignInRequest {
            label: Some("personal".to_string()),
            ..Default::default()
        };
        let without = test_client(
            Arc::new(MockProvider::new([5u8; 32]).with_derive_credential_id(vec![0x01])),
            None,
        )
        .sign_in(request())
        .await
        .unwrap();
        let with = test_client(
            Arc::new(
                MockProvider::new([5u8; 32])
                    .with_derive_credential_id(vec![0x01])
                    .with_derive_user_id(vec![0x0a; 16]),
            ),
            None,
        )
        .sign_in(request())
        .await
        .unwrap();
        assert_eq!(mnemonic_of(&with.wallet), mnemonic_of(&without.wallet));
    }

    /// An SDK config whose proxy fails validation (port 0), so a passkey
    /// client that picks it up is rejected.
    fn sdk_config_with_invalid_proxy() -> crate::Config {
        let mut config = crate::default_config(crate::Network::Mainnet);
        config.proxy = Some(crate::ProxyConfig {
            host: "127.0.0.1".to_string(),
            port: 0,
            username: None,
            password: None,
        });
        config
    }

    /// The relays would otherwise connect direct while the rest of the SDK is
    /// tunnelled. Observed through the invalid-proxy reject, which only fires
    /// if the SDK proxy was read at all.
    #[macros::test_all]
    fn from_config_inherits_the_sdk_proxy() {
        let provider = Arc::new(MockProvider::new([0u8; 32]));
        let config = sdk_config_with_invalid_proxy();

        match PasskeyClient::from_config(provider, &config, None).err() {
            Some(PasskeyError::InvalidConfig(_)) => {}
            other => panic!("expected the SDK proxy to be inherited and rejected, got {other:?}"),
        }
    }

    /// An explicit passkey proxy is not overwritten by the SDK's.
    #[macros::test_all]
    fn from_config_keeps_an_explicit_passkey_proxy() {
        let provider = Arc::new(MockProvider::new([0u8; 32]));
        let config = sdk_config_with_invalid_proxy();
        let passkey_config = PasskeyConfig {
            proxy: Some(crate::ProxyConfig {
                host: "127.0.0.1".to_string(),
                port: 9050,
                username: None,
                password: None,
            }),
            ..PasskeyConfig::default()
        };

        let result = PasskeyClient::from_config(provider, &config, Some(passkey_config));
        // WASM cannot honour any proxy, so the accept case is native-only.
        if cfg!(all(target_family = "wasm", target_os = "unknown")) {
            assert!(matches!(result.err(), Some(PasskeyError::InvalidConfig(_))));
        } else {
            assert!(result.is_ok(), "the valid passkey proxy should have won");
        }
    }

    #[macros::async_test_all]
    async fn default_label_from_config_overrides_internal_default() {
        let provider = Arc::new(MockProvider::new([0u8; 32]));
        let (client, store) = client_with_store(
            provider,
            Some(PasskeyConfig {
                default_label: Some("my-app".to_string()),
                ..Default::default()
            }),
        );
        let response = client
            .sign_in(SignInRequest {
                label: None,
                ..Default::default()
            })
            .await
            .unwrap();
        assert_eq!(response.wallet.label, "my-app");
        // Discovery (label = None) queries the store for the label set;
        // the positive control for the fast path's zero-query assertion.
        assert_eq!(store.lock().unwrap().list_calls, 1);
    }

    #[macros::async_test_all]
    async fn connect_with_passkey_returns_none_credential_when_sign_in_succeeds() {
        let provider = Arc::new(MockProvider::new([1u8; 32]));
        let client = test_client(provider.clone(), None);
        let response = client
            .connect_with_passkey(ConnectWithPasskeyRequest {
                label: Some("personal".to_string()),
                ..Default::default()
            })
            .await
            .unwrap();
        assert_eq!(response.wallet.label, "personal");
        // Sign-in path: the mock provider surfaces no credential_id.
        assert!(response.credential.is_none());
        // No registration ceremony on the silent-sign-in success path.
        assert_eq!(*provider.create_calls.lock().unwrap(), 0);
    }

    #[macros::async_test_all]
    async fn connect_with_passkey_surfaces_user_id_when_sign_in_succeeds() {
        let provider = Arc::new(
            MockProvider::new([1u8; 32])
                .with_derive_credential_id(vec![0x01, 0x02, 0x03])
                .with_derive_user_id(vec![0x0a; 16]),
        );
        let client = test_client(provider.clone(), None);
        let response = client
            .connect_with_passkey(ConnectWithPasskeyRequest {
                label: Some("personal".to_string()),
                ..Default::default()
            })
            .await
            .unwrap();
        let credential = response
            .credential
            .expect("sign-in surfaces the asserted credential");
        assert_eq!(credential.credential_id, vec![0x01, 0x02, 0x03]);
        assert_eq!(credential.user_id, Some(vec![0x0a; 16]));
        assert!(credential.aaguid.is_none());
        assert_eq!(*provider.create_calls.lock().unwrap(), 0);
    }

    #[macros::async_test_all]
    async fn connect_with_passkey_falls_through_to_register_on_no_credential() {
        let provider = Arc::new(MockProvider::new([2u8; 32]));
        // Silent sign-in attempt fast-fails; subsequent derive (called
        // from register's setup_wallet) succeeds.
        provider.queue_derive_error(PrfProviderError::CredentialNotFound(
            "no local credential".to_string(),
        ));
        let client = test_client(provider.clone(), None);
        let response = client
            .connect_with_passkey(ConnectWithPasskeyRequest {
                label: Some("personal".to_string()),
                ..Default::default()
            })
            .await
            .unwrap();
        assert_eq!(response.wallet.label, "personal");
        let credential = response
            .credential
            .expect("registered path must surface the new credential");
        assert_eq!(credential.credential_id, vec![0xab, 0xcd, 0xef]);
        assert_eq!(*provider.create_calls.lock().unwrap(), 1);
    }

    #[macros::async_test_all]
    async fn connect_with_passkey_propagates_cancel_without_registering() {
        let provider = Arc::new(MockProvider::new([3u8; 32]));
        provider.queue_derive_error(PrfProviderError::UserCancelled);
        let client = test_client(provider.clone(), None);
        let result = client
            .connect_with_passkey(ConnectWithPasskeyRequest::default())
            .await;
        assert!(matches!(
            result.unwrap_err(),
            PasskeyError::Prf(PrfProviderError::UserCancelled)
        ));
        // A real cancel must NOT silently register.
        assert_eq!(*provider.create_calls.lock().unwrap(), 0);
    }
}
