pub mod error;

use std::{fmt::Debug, str::FromStr};

use crate::{
    operator::rpc::spark::{
        SatsPayment as ProtoSatsPayment, SparkAddress as ProtoSparkAddress,
        SparkInvoiceFields as ProtoSparkInvoiceFields, TokensPayment as ProtoTokensPayment,
        spark_invoice_fields::PaymentType as ProtoPaymentType,
    },
    signer::{SignSparkInvoiceRequest, SparkInvoiceKind, SparkSigner},
    token::{
        bech32m_decode_token_id, bech32m_encode_token_id, operations::invoice as token_invoice,
    },
    utils::byte_padding::BytePadding,
};
use bitcoin::{
    bech32::{self, Bech32m, Hrp},
    hashes::{Hash, HashEngine, sha256},
    key::Secp256k1,
    secp256k1::{Message, PublicKey, schnorr::Signature},
};

use bytes::BytesMut;
use prost::{Message as ProstMessage, encoding};

use error::AddressError;
use platform_utils::time::{SystemTime, UNIX_EPOCH};
use uuid::Uuid;

use crate::Network;

const HRP_MAINNET: Hrp = Hrp::parse_unchecked("spark");
const HRP_TESTNET: Hrp = Hrp::parse_unchecked("sparkt");
const HRP_REGTEST: Hrp = Hrp::parse_unchecked("sparkrt");
const HRP_SIGNET: Hrp = Hrp::parse_unchecked("sparks");

// TODO: Remove legacy HRPs for silent payment addresses
const HRP_LEGACY_MAINNET: Hrp = Hrp::parse_unchecked("sp");
const HRP_LEGACY_TESTNET: Hrp = Hrp::parse_unchecked("spt");
const HRP_LEGACY_REGTEST: Hrp = Hrp::parse_unchecked("sprt");
const HRP_LEGACY_SIGNET: Hrp = Hrp::parse_unchecked("sps");

#[derive(Clone, PartialEq, Eq, Hash, Debug)]
pub struct SparkAddress {
    pub identity_public_key: PublicKey,
    pub network: Network,
    pub spark_invoice_fields: Option<SparkInvoiceFields>,
}

#[derive(Clone, PartialEq, Eq, Hash, Debug)]
pub struct SparkInvoiceFields {
    pub id: Uuid,
    pub version: u32,
    pub memo: Option<String>,
    pub sender_public_key: Option<PublicKey>,
    pub expiry_time: Option<SystemTime>,
    pub payment_type: Option<SparkAddressPaymentType>,
}

#[derive(Clone, PartialEq, Eq, Hash, Debug)]
pub enum SparkAddressPaymentType {
    TokensPayment(TokensPayment),
    SatsPayment(SatsPayment),
}

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub struct SatsPayment {
    pub amount: Option<u64>,
}

#[derive(Clone, PartialEq, Eq, Hash, Debug)]
pub struct TokensPayment {
    /// Bech32m encoded token identifier
    pub token_identifier: Option<String>,
    pub amount: Option<u128>,
}

impl TryFrom<SparkAddressPaymentType> for ProtoPaymentType {
    type Error = AddressError;
    fn try_from(value: SparkAddressPaymentType) -> Result<Self, Self::Error> {
        let payment_type = match value {
            SparkAddressPaymentType::TokensPayment(tp) => {
                ProtoPaymentType::TokensPayment(ProtoTokensPayment {
                    amount: tp.amount.map(|amount| amount.to_unpadded_be_bytes()),
                    token_identifier: tp
                        .token_identifier
                        .map(|id| {
                            bech32m_decode_token_id(&id, None).map_err(|e| {
                                AddressError::Bech32mDecodeError(format!(
                                    "Invalid token identifier: {e}"
                                ))
                            })
                        })
                        .transpose()?,
                })
            }
            SparkAddressPaymentType::SatsPayment(sp) => {
                ProtoPaymentType::SatsPayment(ProtoSatsPayment { amount: sp.amount })
            }
        };
        Ok(payment_type)
    }
}

impl TryFrom<(ProtoPaymentType, Network)> for SparkAddressPaymentType {
    type Error = AddressError;
    fn try_from((value, network): (ProtoPaymentType, Network)) -> Result<Self, Self::Error> {
        match value {
            ProtoPaymentType::TokensPayment(tp) => {
                let amount = tp
                    .amount
                    .map(|amount| u128::from_unpadded_be_bytes(&amount))
                    .transpose()
                    .map_err(|e| {
                        AddressError::InvalidPaymentIntent(format!("Invalid amount: {e}"))
                    })?;

                Ok(SparkAddressPaymentType::TokensPayment(TokensPayment {
                    token_identifier: tp
                        .token_identifier
                        .map(|id| {
                            bech32m_encode_token_id(&id, network).map_err(|e| {
                                AddressError::Bech32EncodeError(format!(
                                    "Failed to encode token identifier: {e}"
                                ))
                            })
                        })
                        .transpose()?,
                    amount,
                }))
            }
            ProtoPaymentType::SatsPayment(sp) => {
                Ok(SparkAddressPaymentType::SatsPayment(SatsPayment {
                    amount: sp.amount,
                }))
            }
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct AssetIdentifier(Vec<u8>);

impl std::fmt::Display for AssetIdentifier {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", hex::encode(&self.0))
    }
}

impl FromStr for AssetIdentifier {
    type Err = AddressError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let bytes = hex::decode(s).map_err(|_| {
            AddressError::InvalidPaymentIntent("Invalid asset identifier".to_string())
        })?;
        Ok(AssetIdentifier(bytes))
    }
}

impl TryFrom<(ProtoSparkInvoiceFields, Network)> for SparkInvoiceFields {
    type Error = AddressError;

    fn try_from((proto, network): (ProtoSparkInvoiceFields, Network)) -> Result<Self, Self::Error> {
        let sender_public_key = match proto.sender_public_key {
            Some(pk) => Some(
                PublicKey::from_slice(&pk)
                    .map_err(|e| AddressError::InvalidPublicKey(e.to_string()))?,
            ),
            None => None,
        };

        let payment_type = match proto.payment_type {
            Some(pt) => Some((pt, network).try_into().map_err(|e| {
                AddressError::InvalidPaymentIntent(format!("Invalid payment type: {e}"))
            })?),
            None => None,
        };

        Ok(SparkInvoiceFields {
            id: uuid::Uuid::from_bytes(proto.id.try_into().map_err(|_| {
                AddressError::InvalidPaymentIntent("Invalid UUID length".to_string())
            })?),
            version: proto.version,
            sender_public_key,
            expiry_time: proto
                .expiry_time
                .map(|t| {
                    crate::utils::time::prost_timestamp_to_web_time(&t).ok_or_else(|| {
                        AddressError::InvalidPaymentIntent("Invalid expiry time".to_string())
                    })
                })
                .transpose()?,
            payment_type,
            memo: proto.memo,
        })
    }
}

impl TryFrom<SparkInvoiceFields> for ProtoSparkInvoiceFields {
    type Error = AddressError;

    fn try_from(val: SparkInvoiceFields) -> Result<Self, Self::Error> {
        let id = val.id.as_bytes().to_vec();

        let payment_type = val
            .payment_type
            .map(std::convert::TryInto::try_into)
            .transpose()?;

        Ok(ProtoSparkInvoiceFields {
            id,
            version: val.version,
            sender_public_key: val.sender_public_key.map(|pk| pk.serialize().to_vec()),
            expiry_time: val.expiry_time.map(|t| ::prost_types::Timestamp {
                seconds: i64::try_from(t.duration_since(UNIX_EPOCH).unwrap_or_default().as_secs())
                    .unwrap_or(i64::MAX),
                nanos: i32::try_from(
                    t.duration_since(UNIX_EPOCH)
                        .unwrap_or_default()
                        .subsec_nanos(),
                )
                .unwrap_or_default(),
            }),
            payment_type,
            memo: val.memo.clone(),
        })
    }
}

impl SparkAddress {
    pub fn new(
        identity_public_key: PublicKey,
        network: Network,
        spark_invoice_fields: Option<SparkInvoiceFields>,
    ) -> Self {
        SparkAddress {
            identity_public_key,
            network,
            spark_invoice_fields,
        }
    }

    fn network_to_hrp(network: Network) -> Hrp {
        match network {
            Network::Mainnet => HRP_MAINNET,
            Network::Testnet => HRP_TESTNET,
            Network::Regtest => HRP_REGTEST,
            Network::Signet => HRP_SIGNET,
        }
    }

    fn hrp_to_network(hrp: &Hrp) -> Result<Network, AddressError> {
        match hrp {
            hrp if hrp == &HRP_MAINNET || hrp == &HRP_LEGACY_MAINNET => Ok(Network::Mainnet),
            hrp if hrp == &HRP_TESTNET || hrp == &HRP_LEGACY_TESTNET => Ok(Network::Testnet),
            hrp if hrp == &HRP_REGTEST || hrp == &HRP_LEGACY_REGTEST => Ok(Network::Regtest),
            hrp if hrp == &HRP_SIGNET || hrp == &HRP_LEGACY_SIGNET => Ok(Network::Signet),
            _ => Err(AddressError::UnknownHrp(hrp.to_string())),
        }
    }

    pub fn is_invoice(&self) -> bool {
        self.spark_invoice_fields.is_some()
    }

    pub fn to_address_string(&self) -> Result<String, AddressError> {
        if self.is_invoice() {
            return Err(AddressError::Other(
                "Invoice addresses cannot be converted to address strings".to_string(),
            ));
        }

        let proto_address = ProtoSparkAddress {
            identity_public_key: self.identity_public_key.serialize().to_vec(),
            spark_invoice_fields: None,
            signature: None,
        };

        let payload_bytes = encode_spark_address_canonical(&proto_address);

        let hrp = Self::network_to_hrp(self.network);

        bech32::encode::<Bech32m>(hrp, &payload_bytes)
            .map_err(|e| AddressError::Bech32EncodeError(e.to_string()))
    }

    pub async fn to_invoice_string(
        &self,
        spark_signer: &dyn SparkSigner,
    ) -> Result<String, AddressError> {
        if !self.is_invoice() {
            return Err(AddressError::Other(
                "Non-invoice addresses cannot be converted to invoice strings".to_string(),
            ));
        }

        if self.identity_public_key
            != spark_signer.get_identity_public_key().await.map_err(|e| {
                AddressError::Other(format!("Failed to get identity public key: {e}"))
            })?
        {
            return Err(AddressError::Other(
                "Cannot sign invoice for a different identity".to_string(),
            ));
        }

        let invoice_fields = self
            .spark_invoice_fields
            .as_ref()
            .ok_or_else(|| AddressError::Other("No invoice fields".to_string()))?;

        match &invoice_fields.payment_type {
            Some(SparkAddressPaymentType::TokensPayment(payment)) => {
                token_invoice::encode(self, payment, spark_signer).await
            }
            Some(SparkAddressPaymentType::SatsPayment(_)) => {
                let spark_invoice_fields: Option<ProtoSparkInvoiceFields> =
                    Some(invoice_fields.clone().try_into()?);

                let invoice_hash = self.compute_invoice_hash()?;

                let signature =
                    sign_invoice(spark_signer, SparkInvoiceKind::Sats, &invoice_hash).await?;

                let proto_address = ProtoSparkAddress {
                    identity_public_key: self.identity_public_key.serialize().to_vec(),
                    spark_invoice_fields,
                    signature: Some(signature.serialize().to_vec()),
                };

                let payload_bytes = encode_spark_address_canonical(&proto_address);
                let hrp = Self::network_to_hrp(self.network);
                bech32::encode::<Bech32m>(hrp, &payload_bytes).map_err(|e| match e {
                    // Only a long memo makes an invoice too long for bech32m.
                    bech32::EncodeError::TooLong(_) => AddressError::Bech32EncodeError(
                        "the invoice is too long, shorten its description".to_string(),
                    ),
                    e => AddressError::Bech32EncodeError(e.to_string()),
                })
            }
            None => Err(AddressError::Other("No payment type".to_string())),
        }
    }

    pub(crate) fn compute_invoice_hash(&self) -> Result<Vec<u8>, AddressError> {
        let Some(invoice_fields) = &self.spark_invoice_fields else {
            return Err(AddressError::Other("No invoice fields".to_string()));
        };

        if invoice_fields.version != 1 {
            return Err(AddressError::Other(
                "Unsupported invoice version".to_string(),
            ));
        }

        let payment = match invoice_fields.payment_type.as_ref() {
            Some(SparkAddressPaymentType::TokensPayment(payment)) => {
                return token_invoice::hash(self, payment);
            }
            Some(SparkAddressPaymentType::SatsPayment(payment)) => payment,
            None => return Err(AddressError::Other("No payment type".to_string())),
        };

        let mut all_hashes = vec![
            sha256::Hash::hash(&invoice_fields.version.to_be_bytes())
                .to_byte_array()
                .to_vec(),
            sha256::Hash::hash(invoice_fields.id.as_bytes())
                .to_byte_array()
                .to_vec(),
            sha256::Hash::hash(
                &sha256::Hash::hash(&get_magic_network_identifier(self.network)).to_byte_array(),
            )
            .to_byte_array()
            .to_vec(),
            sha256::Hash::hash(&self.identity_public_key.serialize())
                .to_byte_array()
                .to_vec(),
            sha256::Hash::hash(&[2]).to_byte_array().to_vec(),
            sha256::Hash::hash(&payment.amount.unwrap_or(0).to_be_bytes())
                .to_byte_array()
                .to_vec(),
        ];

        if let Some(memo) = &invoice_fields.memo {
            all_hashes.push(sha256::Hash::hash(memo.as_bytes()).to_byte_array().to_vec());
        } else {
            all_hashes.push(sha256::Hash::hash(&[]).to_byte_array().to_vec());
        }

        if let Some(sender_public_key) = &invoice_fields.sender_public_key {
            all_hashes.push(
                sha256::Hash::hash(&sender_public_key.serialize())
                    .to_byte_array()
                    .to_vec(),
            );
        } else {
            all_hashes.push(sha256::Hash::hash(&[0; 33]).to_byte_array().to_vec());
        }

        let expiry = invoice_fields.expiry_time.map_or(0, |t| {
            t.duration_since(UNIX_EPOCH).unwrap_or_default().as_secs()
        });
        all_hashes.push(
            sha256::Hash::hash(&expiry.to_be_bytes())
                .to_byte_array()
                .to_vec(),
        );

        let mut engine = sha256::Hash::engine();
        for hash in all_hashes {
            engine.input(&hash);
        }
        Ok(sha256::Hash::from_engine(engine).to_byte_array().to_vec())
    }
}

/// Schnorr-signs a 32-byte Spark invoice hash with the identity key.
pub(crate) async fn sign_invoice(
    spark_signer: &dyn SparkSigner,
    kind: SparkInvoiceKind,
    hash: &[u8],
) -> Result<bitcoin::secp256k1::schnorr::Signature, AddressError> {
    let invoice_hash: [u8; 32] = hash
        .try_into()
        .map_err(|_| AddressError::Other("invoice hash must be 32 bytes".to_string()))?;
    Ok(spark_signer
        .sign_spark_invoice(SignSparkInvoiceRequest { kind, invoice_hash })
        .await
        .map_err(|e| AddressError::Other(format!("Failed to sign invoice hash: {e}")))?
        .signature)
}

/// Returns 4 bytes of the magic network identifier for the given network.
fn get_magic_network_identifier(network: Network) -> Vec<u8> {
    let magic: i64 = match network {
        Network::Mainnet => 0xd9b4_bef9,
        Network::Regtest => 0xdab5_bffa,
        Network::Testnet => 0x0709_110b,
        Network::Signet => 0x40cf_030a,
    };
    magic.to_be_bytes()[4..].to_vec()
}

impl FromStr for SparkAddress {
    type Err = AddressError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let (hrp, payload_bytes) =
            bech32::decode(s).map_err(|_| AddressError::InvalidBech32mAddress(s.to_string()))?;

        let proto_address = ProtoSparkAddress::decode(&payload_bytes[..])
            .map_err(|e| AddressError::ProtobufDecodeError(e.to_string()))?;

        let identity_public_key = PublicKey::from_slice(&proto_address.identity_public_key)
            .map_err(|e| AddressError::InvalidPublicKey(e.to_string()))?;

        let network = Self::hrp_to_network(&hrp)?;

        let invoice_fields: Option<SparkInvoiceFields> = proto_address
            .spark_invoice_fields
            .map(|f| (f, network).try_into())
            .transpose()?;

        let signature = proto_address
            .signature
            .map(|s| {
                Signature::from_slice(&s).map_err(|e| AddressError::InvalidSignature(e.to_string()))
            })
            .transpose()?;

        let address = SparkAddress::new(identity_public_key, network, invoice_fields);

        if address.is_invoice()
            && let Some(sig) = signature
        {
            let hash = address.compute_invoice_hash()?;
            let secp = Secp256k1::new();
            if secp
                .verify_schnorr(
                    &sig,
                    &Message::from_digest(hash.try_into().unwrap_or_default()),
                    &address.identity_public_key.x_only_public_key().0,
                )
                .is_err()
            {
                return Err(AddressError::Other("Invalid invoice signature".to_string()));
            }
        }

        Ok(address)
    }
}

/// Encodes `SparkInvoiceFields` in canonical field order for server compatibility.
/// Canonical order: version(1), id(2), memo(5), `sender_public_key(6)`, `expiry_time(7)`, `payment_type(3` or 4) last
fn encode_spark_invoice_fields_canonical(fields: &ProtoSparkInvoiceFields) -> Vec<u8> {
    let mut buf = BytesMut::new();

    // version (field 1)
    if fields.version != 0 {
        encoding::uint32::encode(1, &fields.version, &mut buf);
    }

    // id (field 2)
    if !fields.id.is_empty() {
        encoding::bytes::encode(2, &fields.id, &mut buf);
    }

    // memo (field 5)
    if let Some(memo) = &fields.memo {
        encoding::string::encode(5, memo, &mut buf);
    }

    // sender_public_key (field 6)
    if let Some(sender_key) = &fields.sender_public_key {
        encoding::bytes::encode(6, sender_key, &mut buf);
    }

    // expiry_time (field 7)
    if let Some(expiry) = &fields.expiry_time {
        encoding::message::encode(7, expiry, &mut buf);
    }

    // payment_type oneof: tokens (3) or sats (4) - encoded last
    if let Some(payment_type) = &fields.payment_type {
        match payment_type {
            ProtoPaymentType::TokensPayment(tokens) => {
                encoding::message::encode(3, tokens, &mut buf);
            }
            ProtoPaymentType::SatsPayment(sats) => {
                encoding::message::encode(4, sats, &mut buf);
            }
        }
    }

    buf.to_vec()
}

/// Encodes `SparkAddress` with canonical inner `SparkInvoiceFields` encoding.
fn encode_spark_address_canonical(address: &ProtoSparkAddress) -> Vec<u8> {
    let mut buf = BytesMut::new();

    // identity_public_key (field 1)
    encoding::bytes::encode(1, &address.identity_public_key, &mut buf);

    // spark_invoice_fields (field 2) with canonical inner order
    if let Some(invoice_fields) = &address.spark_invoice_fields {
        let inner = encode_spark_invoice_fields_canonical(invoice_fields);
        encoding::bytes::encode(2, &inner, &mut buf);
    }

    // signature (field 3)
    if let Some(signature) = &address.signature {
        encoding::bytes::encode(3, signature, &mut buf);
    }

    buf.to_vec()
}

#[cfg(test)]
mod tests;
