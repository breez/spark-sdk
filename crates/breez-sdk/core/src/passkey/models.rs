use crate::Seed;

/// A wallet derived from a passkey.
#[derive(Debug, Clone)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct Wallet {
    pub seed: Seed,
    /// Label used for derivation: user-provided or the default.
    pub label: String,
}

/// Request for [`crate::passkey::Passkey::setup_wallet`].
#[derive(Debug, Default, Clone)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct SetupWalletRequest {
    /// Wallet label. Unset uses the configured default label.
    #[cfg_attr(feature = "uniffi", uniffi(default = None))]
    pub label: Option<String>,
    /// Publish the label to Nostr after deriving. Leave false for
    /// speculative derivations (cold restore).
    #[cfg_attr(feature = "uniffi", uniffi(default = false))]
    pub publish_label: bool,

    /// Restrict the assertion to these credential IDs. Useful for
    /// server-driven flows that resolve the credential set out-of-band.
    #[cfg_attr(feature = "uniffi", uniffi(default = []))]
    pub allow_credentials: Vec<Vec<u8>>,

    /// Prefer credentials already on this device over the cross-device
    /// picker. Unset uses the platform default.
    #[cfg_attr(feature = "uniffi", uniffi(default = None))]
    pub prefer_immediately_available_credentials: Option<bool>,
}

/// Response from [`crate::passkey::Passkey::setup_wallet`].
#[derive(Debug, Clone)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct WalletSetup {
    pub wallet: Wallet,
    /// Credential that derived this wallet. Absent when the provider
    /// does not surface it.
    pub credential_id: Option<Vec<u8>>,
    /// `WebAuthn` user handle of that credential. Absent when the
    /// provider does not surface it.
    #[cfg_attr(feature = "uniffi", uniffi(default = None))]
    pub user_id: Option<Vec<u8>>,
}

/// Derived seeds plus the credential observed in the same assertion.
#[derive(Clone)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct DeriveSeedsOutput {
    pub seeds: Vec<Vec<u8>>,
    /// Absent when the provider does not surface it.
    pub credential_id: Option<Vec<u8>>,
    /// `WebAuthn` user handle of the asserted credential. Absent when
    /// the provider does not surface it.
    #[cfg_attr(feature = "uniffi", uniffi(default = None))]
    pub user_id: Option<Vec<u8>>,
}

impl std::fmt::Debug for DeriveSeedsOutput {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DeriveSeedsOutput")
            .field("seeds", &"<redacted>")
            .field("credential_id", &self.credential_id)
            .field("user_id", &self.user_id)
            .finish()
    }
}

/// A newly created credential, plus the PRF outputs when the platform
/// evaluated them during the create ceremony itself.
///
/// `seeds` present means no assertion is needed: the caller skips the
/// second ceremony, and with it the window in which a credential exists
/// but is not yet resolvable. Absent means the platform returned no PRF
/// results at create (or dropped one of a pair), so the caller derives
/// through [`super::PrfProvider::derive_seeds`] as before.
#[derive(Clone)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct CreatePasskeyOutput {
    pub credential: PasskeyCredential,
    /// One output per requested salt, in request order.
    pub seeds: Option<Vec<Vec<u8>>>,
}

impl std::fmt::Debug for CreatePasskeyOutput {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CreatePasskeyOutput")
            .field("credential", &self.credential)
            .field("seeds", &self.seeds.as_ref().map(|_| "<redacted>"))
            .finish()
    }
}

/// A passkey credential from a register or sign-in ceremony.
/// `credential_id` is always set. `user_id` is set on registration, and
/// on sign-in when the provider surfaces it. The attestation fields
/// are populated on registration and absent on sign-in (an assertion
/// carries no attestation). Persist `credential_id` to drive
/// `exclude_credentials` / `allow_credentials` on later calls.
#[derive(Debug, Clone)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct PasskeyCredential {
    /// The credential used on sign-in or created on registration.
    pub credential_id: Vec<u8>,
    /// `WebAuthn` user handle, provider-minted at registration. Absent
    /// on sign-in when the provider does not surface it.
    pub user_id: Option<Vec<u8>>,
    /// Authenticator AAGUID. A display hint only: the attestation is
    /// unverified. Absent on sign-in.
    pub aaguid: Option<Vec<u8>>,
    /// Whether the credential is eligible for cloud backup / sync.
    /// Absent on sign-in.
    pub backup_eligible: Option<bool>,
}

impl PasskeyCredential {
    /// Build from the credential ID and user handle observed during a
    /// sign-in assertion, where no attestation is available.
    pub(crate) fn from_assertion(credential_id: Vec<u8>, user_id: Option<Vec<u8>>) -> Self {
        Self {
            credential_id,
            user_id,
            aaguid: None,
            backup_eligible: None,
        }
    }
}

/// Relying Party and user identity for the built-in passkey provider.
/// Applies only when a binding builds the provider for you (the
/// zero-config path); a provider you construct yourself owns these and
/// ignores them.
#[derive(Debug, Default, Clone)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct PasskeyProviderOptions {
    /// Relying Party ID. Unset uses the Breez shared RP
    /// (`keys.breez.technology`).
    #[cfg_attr(feature = "uniffi", uniffi(default = None))]
    pub rp_id: Option<String>,

    /// Relying Party name. Unset uses `"Breez"`.
    #[cfg_attr(feature = "uniffi", uniffi(default = None))]
    pub rp_name: Option<String>,

    /// `WebAuthn` `user.name`: the account identifier the OS sign-in
    /// picker shows beneath the display name, typically an email or
    /// handle (e.g. `john@doe.com`). Set a stable per-user
    /// value to keep each registration a distinct entry. Unset uses
    /// `rp_name`.
    #[cfg_attr(feature = "uniffi", uniffi(default = None))]
    pub user_name: Option<String>,

    /// `WebAuthn` `user.display_name`: the human-friendly name the
    /// picker shows most prominently (e.g. `John Doe`). Unset uses
    /// `user_name`.
    #[cfg_attr(feature = "uniffi", uniffi(default = None))]
    pub user_display_name: Option<String>,
}

/// Configuration for the passkey client.
#[derive(Debug, Default, Clone)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct PasskeyConfig {
    /// Default wallet label when a call provides none. Unset uses
    /// `"Default"`.
    #[cfg_attr(feature = "uniffi", uniffi(default = None))]
    pub default_label: Option<String>,

    /// Relying Party and user identity for the built-in provider, used
    /// on the zero-config path. Ignored when you inject your own
    /// provider.
    #[cfg_attr(feature = "uniffi", uniffi(default = None))]
    pub provider_options: Option<PasskeyProviderOptions>,

    /// Routes the Nostr relay connections that store wallet labels through a
    /// SOCKS5 proxy. Pass the same value as [`Config::proxy`](crate::Config::proxy):
    /// the passkey client is built before the SDK, so it cannot pick the setting
    /// up on its own.
    #[cfg_attr(feature = "uniffi", uniffi(default = None))]
    pub proxy: Option<crate::ProxyConfig>,
}

impl PasskeyConfig {
    /// Rejects a proxy the relay transport cannot honour.
    ///
    /// Checked when the client is built rather than at the first label
    /// operation: a wallet label is one of the two PRF salts its seed is
    /// derived from, and the relay directory is the only copy the SDK
    /// keeps. Failing later would hand back a working wallet whose label
    /// can never be published, and so can never be recovered.
    pub(crate) fn validate(&self) -> Result<(), super::PasskeyError> {
        let Some(proxy) = &self.proxy else {
            return Ok(());
        };
        proxy
            .validate()
            .map_err(|e| super::PasskeyError::InvalidConfig(e.to_string()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn debug_redacts_seeds() {
        let secret = vec![0xab; 32];
        let wallet = Wallet {
            seed: Seed::Entropy(secret.clone()),
            label: "Default".to_string(),
        };
        let derived = DeriveSeedsOutput {
            seeds: vec![secret.clone()],
            credential_id: None,
            user_id: None,
        };
        let created = CreatePasskeyOutput {
            credential: PasskeyCredential::from_assertion(vec![1], None),
            seeds: Some(vec![secret]),
        };
        for rendered in [
            format!("{wallet:?}"),
            format!("{derived:?}"),
            format!("{created:?}"),
        ] {
            assert!(!rendered.contains("171"), "{rendered}");
        }
    }
}
