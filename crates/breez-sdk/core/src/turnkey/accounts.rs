//! Shared Turnkey wallet-account operations and byte conversions used by both
//! the Spark signer and the SDK-layer (Breez) signer.

use std::str::FromStr;

use bitcoin::bip32::{ChainCode, ChildNumber, Fingerprint, Xpriv};
use bitcoin::secp256k1::{PublicKey, Secp256k1, SecretKey, ecdsa, schnorr};
use bitcoin::{Address, KnownHrp, NetworkKind};
use spark_wallet::SparkAddress;

use crate::Network;

use turnkey_enclave_encrypt::{ExportClient, QuorumPublicKey};

use super::error::TurnkeyError;
use super::transport::{OnConflict, TurnkeyClient};
use super::types::{
    ADDRESS_FORMAT_BITCOIN_MAINNET_P2TR, ADDRESS_FORMAT_BITCOIN_REGTEST_P2TR,
    ADDRESS_FORMAT_BITCOIN_SIGNET_P2TR, ADDRESS_FORMAT_COMPRESSED, ADDRESS_FORMAT_SPARK_MAINNET,
    ADDRESS_FORMAT_SPARK_REGTEST, CREATE_WALLET_ACCOUNTS_PATH, CREATE_WALLET_ACCOUNTS_RESULT,
    CREATE_WALLET_ACCOUNTS_TYPE, CURVE_SECP256K1, CreateWalletAccountsIntent,
    CreateWalletAccountsResult, ENCODING_HEXADECIMAL, EXPORT_WALLET_ACCOUNT_PATH,
    EXPORT_WALLET_ACCOUNT_RESULT, EXPORT_WALLET_ACCOUNT_TYPE, ExportWalletAccountIntent,
    ExportWalletAccountResult, GET_WALLET_ACCOUNT_PATH, GetWalletAccountRequest,
    GetWalletAccountResponse, PATH_FORMAT_BIP32, SIGN_RAW_PAYLOAD_PATH, SIGN_RAW_PAYLOAD_RESULT,
    SIGN_RAW_PAYLOAD_TYPE, SignRawPayloadIntent, SignRawPayloadResult, WalletAccount,
    WalletAccountParams,
};

/// The Spark address format (and thus the BIP-340 Schnorr signing scheme) for
/// the wallet's network.
pub(crate) fn spark_address_format(network: Network) -> Result<&'static str, TurnkeyError> {
    match network {
        Network::Mainnet => Ok(ADDRESS_FORMAT_SPARK_MAINNET),
        Network::Regtest => Ok(ADDRESS_FORMAT_SPARK_REGTEST),
        // Turnkey exposes Spark formats only for mainnet and regtest.
        Network::Signet => Err(TurnkeyError::InvalidConfig(
            "Turnkey does not support Spark Signet accounts".to_string(),
        )),
    }
}

/// The Bitcoin P2TR address format (and thus the BIP341 tweaked-Schnorr signing
/// scheme) for the wallet's network. Used to sign leaf refund outputs in a
/// unilateral exit.
pub(crate) fn bitcoin_p2tr_format(network: Network) -> &'static str {
    match network {
        Network::Mainnet => ADDRESS_FORMAT_BITCOIN_MAINNET_P2TR,
        Network::Regtest => ADDRESS_FORMAT_BITCOIN_REGTEST_P2TR,
        Network::Signet => ADDRESS_FORMAT_BITCOIN_SIGNET_P2TR,
    }
}

impl TurnkeyClient {
    /// Addresses of the accounts at `path` with `address_formats`, in order.
    /// Existing accounts are looked up and only the missing ones are created, in
    /// one activity, so an existing account costs a query rather than a failed
    /// `CREATE_WALLET_ACCOUNTS` activity.
    pub(crate) async fn ensure_accounts(
        &self,
        path: &str,
        address_formats: &[&'static str],
    ) -> Result<Vec<String>, TurnkeyError> {
        let at_path = self.account_by_path(path).await?;
        let mut addresses = Vec::with_capacity(address_formats.len());
        let mut missing = Vec::new();
        for &address_format in address_formats {
            let address = self
                .existing_address(at_path.as_ref(), address_format)
                .await?;
            if address.is_none() {
                missing.push(address_format);
            }
            addresses.push(address);
        }
        let mut created = if missing.is_empty() {
            Vec::new()
        } else {
            self.create_accounts(path, &missing).await?
        }
        .into_iter();
        addresses
            .into_iter()
            .map(|address| {
                address.or_else(|| created.next()).ok_or_else(|| {
                    TurnkeyError::UnexpectedResponse(
                        "create_wallet_accounts returned too few addresses".into(),
                    )
                })
            })
            .collect()
    }

    /// Address of the account at `path` with `address_format`, created if the
    /// wallet has none (see [`Self::ensure_accounts`]).
    pub(crate) async fn ensure_account(
        &self,
        path: &str,
        address_format: &'static str,
    ) -> Result<String, TurnkeyError> {
        self.ensure_accounts(path, &[address_format])
            .await?
            .pop()
            .ok_or_else(|| TurnkeyError::UnexpectedResponse("no account address".into()))
    }

    /// Creates the account at `path` with `address_format` (see
    /// [`Self::create_accounts`]), for a caller that already looked it up.
    async fn create_account(
        &self,
        path: &str,
        address_format: &'static str,
    ) -> Result<String, TurnkeyError> {
        self.create_accounts(path, &[address_format])
            .await?
            .pop()
            .ok_or_else(|| TurnkeyError::UnexpectedResponse("no account address".into()))
    }

    /// Creates the accounts at `path` with `address_formats` in one activity,
    /// returning their addresses in order. A 409 means one of them already
    /// exists, so their addresses are read back.
    async fn create_accounts(
        &self,
        path: &str,
        address_formats: &[&'static str],
    ) -> Result<Vec<String>, TurnkeyError> {
        let intent = CreateWalletAccountsIntent {
            wallet_id: self.wallet_id.clone(),
            accounts: address_formats
                .iter()
                .map(|&address_format| WalletAccountParams {
                    curve: CURVE_SECP256K1,
                    path_format: PATH_FORMAT_BIP32,
                    path: path.to_string(),
                    address_format,
                })
                .collect(),
        };
        let result: Result<CreateWalletAccountsResult, TurnkeyError> = self
            .submit_activity(
                CREATE_WALLET_ACCOUNTS_PATH,
                CREATE_WALLET_ACCOUNTS_TYPE,
                intent,
                CREATE_WALLET_ACCOUNTS_RESULT,
                OnConflict::Surface,
            )
            .await;
        match result {
            Ok(result) if result.addresses.len() == address_formats.len() => Ok(result.addresses),
            Ok(result) => Err(TurnkeyError::UnexpectedResponse(format!(
                "create_wallet_accounts returned {} addresses for {} accounts",
                result.addresses.len(),
                address_formats.len()
            ))),
            Err(conflict @ TurnkeyError::Http { status: 409, .. }) => {
                let at_path = self.account_by_path(path).await?;
                let mut addresses = Vec::with_capacity(address_formats.len());
                for &address_format in address_formats {
                    match self
                        .existing_address(at_path.as_ref(), address_format)
                        .await?
                    {
                        Some(address) => addresses.push(address),
                        None => return Err(conflict),
                    }
                }
                Ok(addresses)
            }
            Err(e) => Err(e),
        }
    }

    /// Address of the existing account with `address_format` at the path that
    /// `at_path` was looked up by. A by-path lookup returns one account even when
    /// several formats share the path, so another format is looked up by the
    /// address derived from their shared key. `None` when there is none, or when
    /// the format's address can't be derived.
    async fn existing_address(
        &self,
        at_path: Option<&WalletAccount>,
        address_format: &str,
    ) -> Result<Option<String>, TurnkeyError> {
        let Some(account) = at_path else {
            return Ok(None);
        };
        if account.address_format == address_format {
            return Ok(Some(account.address.clone()));
        }
        let Some(address) = account
            .public_key
            .as_deref()
            .map(|key| derived_address(key, address_format))
            .transpose()?
            .flatten()
        else {
            return Ok(None);
        };
        Ok(self
            .account_by_address(&address)
            .await?
            .map(|account| account.address))
    }

    async fn account_by_path(&self, path: &str) -> Result<Option<WalletAccount>, TurnkeyError> {
        self.wallet_account(Some(path.to_string()), None).await
    }

    async fn account_by_address(
        &self,
        address: &str,
    ) -> Result<Option<WalletAccount>, TurnkeyError> {
        self.wallet_account(None, Some(address.to_string())).await
    }

    /// The wallet account at `path` or with `address`, or `None` when Turnkey
    /// has none (a 404).
    async fn wallet_account(
        &self,
        path: Option<String>,
        address: Option<String>,
    ) -> Result<Option<WalletAccount>, TurnkeyError> {
        let request = GetWalletAccountRequest {
            organization_id: self.organization_id.clone(),
            wallet_id: self.wallet_id.clone(),
            path,
            address,
        };
        match self
            .process_request::<_, GetWalletAccountResponse>(
                GET_WALLET_ACCOUNT_PATH,
                &request,
                OnConflict::Surface,
            )
            .await
        {
            Ok(resp) => Ok(Some(resp.account)),
            Err(TurnkeyError::Http { status: 404, .. }) => Ok(None),
            Err(e) => Err(e),
        }
    }

    /// Compressed public key (hex) for `path`: prefers an existing account's
    /// `publicKey`, else creates an `ADDRESS_FORMAT_COMPRESSED` account (whose
    /// address is the compressed key).
    pub(crate) async fn compressed_pubkey_at(&self, path: String) -> Result<String, TurnkeyError> {
        if let Some(public_key) = self
            .account_by_path(&path)
            .await?
            .and_then(|account| account.public_key)
        {
            return Ok(public_key);
        }
        self.create_account(&path, ADDRESS_FORMAT_COMPRESSED).await
    }

    /// Internal (untweaked) public key (hex) for a P2TR account at `path`,
    /// provisioning it P2TR-format if absent. Creating it P2TR (not compressed)
    /// lets the same path later sign its refund output as a tweaked BIP341
    /// key-path spend for a unilateral exit, with one account per leaf path.
    /// Creating returns the taproot address, so the key is read back.
    pub(crate) async fn p2tr_pubkey_at(
        &self,
        path: String,
        network: Network,
    ) -> Result<String, TurnkeyError> {
        if let Some(public_key) = self
            .account_by_path(&path)
            .await?
            .and_then(|account| account.public_key)
        {
            return Ok(public_key);
        }
        self.create_account(&path, bitcoin_p2tr_format(network))
            .await?;
        self.account_by_path(&path)
            .await?
            .and_then(|account| account.public_key)
            .ok_or_else(|| {
                TurnkeyError::UnexpectedResponse(
                    "P2TR wallet account did not expose a public key".into(),
                )
            })
    }

    /// Submits a `SIGN_RAW_PAYLOAD` activity: signs `payload_hex` with the
    /// `sign_with` account using `hash_function`.
    pub(crate) async fn sign_raw(
        &self,
        sign_with: String,
        payload_hex: String,
        hash_function: &'static str,
    ) -> Result<SignRawPayloadResult, TurnkeyError> {
        self.submit_activity(
            SIGN_RAW_PAYLOAD_PATH,
            SIGN_RAW_PAYLOAD_TYPE,
            SignRawPayloadIntent {
                sign_with,
                payload: payload_hex,
                encoding: ENCODING_HEXADECIMAL,
                hash_function,
            },
            SIGN_RAW_PAYLOAD_RESULT,
            OnConflict::Retry,
        )
        .await
    }

    /// Exports the secret key for the account at `path`, decrypting the bundle
    /// against the pinned production quorum key. Used where Turnkey's design
    /// requires a local key (static-deposit refund, SDK-layer encryption/HMAC).
    pub(crate) async fn export_secret_key(
        &self,
        path: String,
        address_format: &'static str,
    ) -> Result<SecretKey, TurnkeyError> {
        let address = self.ensure_account(&path, address_format).await?;
        let mut export_client = ExportClient::new(&QuorumPublicKey::production_signer());
        let target_public_key = export_client
            .target_public_key()
            .map_err(|e| TurnkeyError::Deserialize(format!("export target key: {e}")))?;
        let result: ExportWalletAccountResult = self
            .submit_activity(
                EXPORT_WALLET_ACCOUNT_PATH,
                EXPORT_WALLET_ACCOUNT_TYPE,
                ExportWalletAccountIntent {
                    address,
                    target_public_key,
                },
                EXPORT_WALLET_ACCOUNT_RESULT,
                OnConflict::Retry,
            )
            .await?;
        let private_bytes = export_client
            .decrypt_private_key(&result.export_bundle, &self.organization_id)
            .map_err(|e| TurnkeyError::Deserialize(format!("export decrypt: {e}")))?;
        SecretKey::from_slice(&private_bytes)
            .map_err(|e| TurnkeyError::Deserialize(format!("export secret key: {e}")))
    }
}

/// The address Turnkey gives an `address_format` account whose compressed key
/// is `public_key` (hex), for the formats the SDK creates. `None` for other
/// formats.
fn derived_address(public_key: &str, address_format: &str) -> Result<Option<String>, TurnkeyError> {
    let key = PublicKey::from_str(public_key)
        .map_err(|e| TurnkeyError::Deserialize(format!("account public key: {e}")))?;
    let spark = |network: Network| {
        SparkAddress::new(key, network.into(), None)
            .to_address_string()
            .map_err(|e| TurnkeyError::Deserialize(format!("spark address: {e}")))
    };
    // A key-path-only taproot output (no script tree).
    let p2tr = |hrp: KnownHrp| {
        Address::p2tr(
            &Secp256k1::verification_only(),
            key.x_only_public_key().0,
            None,
            hrp,
        )
        .to_string()
    };
    let address = match address_format {
        ADDRESS_FORMAT_COMPRESSED => hex::encode(key.serialize()),
        ADDRESS_FORMAT_SPARK_MAINNET => spark(Network::Mainnet)?,
        ADDRESS_FORMAT_SPARK_REGTEST => spark(Network::Regtest)?,
        ADDRESS_FORMAT_BITCOIN_MAINNET_P2TR => p2tr(KnownHrp::Mainnet),
        ADDRESS_FORMAT_BITCOIN_REGTEST_P2TR => p2tr(KnownHrp::Regtest),
        ADDRESS_FORMAT_BITCOIN_SIGNET_P2TR => p2tr(KnownHrp::Testnets),
        _ => return Ok(None),
    };
    Ok(Some(address))
}

/// Decodes a hex scalar into 32 bytes, left-padding if Turnkey omitted leading
/// zeros.
pub(crate) fn decode_scalar_32(hex_str: &str) -> Result<[u8; 32], TurnkeyError> {
    let bytes =
        hex::decode(hex_str).map_err(|e| TurnkeyError::Deserialize(format!("scalar hex: {e}")))?;
    let mut out = [0u8; 32];
    let tail = 32usize
        .checked_sub(bytes.len())
        .and_then(|start| out.get_mut(start..))
        .ok_or_else(|| TurnkeyError::Deserialize("scalar exceeds 32 bytes".into()))?;
    tail.copy_from_slice(&bytes);
    Ok(out)
}

pub(crate) fn ecdsa_from_rs(r_hex: &str, s_hex: &str) -> Result<ecdsa::Signature, TurnkeyError> {
    let mut compact = [0u8; 64];
    compact[..32].copy_from_slice(&decode_scalar_32(r_hex)?);
    compact[32..].copy_from_slice(&decode_scalar_32(s_hex)?);
    let mut signature = ecdsa::Signature::from_compact(&compact)
        .map_err(|e| TurnkeyError::Deserialize(e.to_string()))?;
    signature.normalize_s();
    Ok(signature)
}

/// Normalizes a recoverable ECDSA signature to low-s, returning the 64-byte
/// compact `r || s` and the matching recovery id. Turnkey returns the raw `s`,
/// which may be high; secp256k1 verifiers and BIP-146 require low-s. Negating
/// `s` (s -> n - s) negates the nonce point R, flipping its y-parity, so the
/// recovery id's low bit must flip with it or the signature recovers to the
/// wrong key.
pub(crate) fn ecdsa_recoverable_low_s(
    r_hex: &str,
    s_hex: &str,
    recovery_id: u8,
) -> Result<([u8; 64], u8), TurnkeyError> {
    let mut compact = [0u8; 64];
    compact[..32].copy_from_slice(&decode_scalar_32(r_hex)?);
    compact[32..].copy_from_slice(&decode_scalar_32(s_hex)?);
    let mut signature = ecdsa::Signature::from_compact(&compact)
        .map_err(|e| TurnkeyError::Deserialize(e.to_string()))?;
    let before = signature.serialize_compact();
    signature.normalize_s();
    let after = signature.serialize_compact();
    let recovery_id = if before == after {
        recovery_id
    } else {
        recovery_id ^ 1
    };
    Ok((after, recovery_id))
}

pub(crate) fn schnorr_from_rs(
    r_hex: &str,
    s_hex: &str,
) -> Result<schnorr::Signature, TurnkeyError> {
    let mut sig = [0u8; 64];
    sig[..32].copy_from_slice(&decode_scalar_32(r_hex)?);
    sig[32..].copy_from_slice(&decode_scalar_32(s_hex)?);
    schnorr::Signature::from_slice(&sig).map_err(|e| TurnkeyError::Deserialize(e.to_string()))
}

/// Wraps a raw exported secret key as an `Xpriv` so it can root a local signer.
/// The chain code is a fixed placeholder: the master key is used directly via
/// the empty path, and any child derivations off it are deterministic (the
/// exported key plus this fixed chain code), which is all the consistency the
/// ECIES/HMAC and static-deposit-refund uses require.
pub(crate) fn xpriv_from_secret(secret: SecretKey, network: Network) -> Xpriv {
    Xpriv {
        network: match network {
            Network::Mainnet => NetworkKind::Main,
            Network::Signet | Network::Regtest => NetworkKind::Test,
        },
        depth: 0,
        parent_fingerprint: Fingerprint::default(),
        child_number: ChildNumber::Normal { index: 0 },
        private_key: secret,
        chain_code: ChainCode::from([0u8; 32]),
    }
}

#[cfg(test)]
mod tests;
