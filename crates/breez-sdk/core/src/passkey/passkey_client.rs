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
mod tests;
