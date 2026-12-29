use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use bitcoin::secp256k1::{All, PublicKey, Secp256k1};
use frost_secp256k1_tr::keys::{PublicKeyPackage, VerifyingShare};
use frost_secp256k1_tr::round1::SigningCommitments;
use frost_secp256k1_tr::{Identifier, SigningPackage, VerifyingKey};

use crate::signer::{
    AggregateFrostRequest, FrostAdaptor, FrostJob, FrostShareResult, SignerError, SparkSigner,
};
use crate::tree::TreeNode;

/// The user's own signing public key for an OWNED leaf, recovered from persisted
/// tree data as `verifying_public_key - signing_keyshare.public_key` rather than
/// via a signer round-trip: FROST composes the group verifying key as the user's
/// share plus the operators' aggregate share.
///
/// The result is only as trustworthy as the persisted operands: a poisoned
/// `signing_keyshare.public_key` steers it, so use it only where a wrong value
/// fails closed (an invalid signature), never to choose a payout destination.
/// Valid only for owned leaves: an incoming (claim) leaf is mid-transfer, so its
/// stored SE share need not pair with the new key.
pub(crate) fn derive_leaf_signing_public_key(
    node: &TreeNode,
    secp: &Secp256k1<All>,
) -> Result<PublicKey, SignerError> {
    let se_share = node.signing_keyshare.public_key.negate(secp);
    node.verifying_public_key
        .combine(&se_share)
        .map_err(|e| SignerError::Generic(format!("failed to derive leaf signing key: {e}")))
}

/// Zips signer shares back onto their caller-side metadata one-to-one, erroring
/// on a count mismatch instead of silently dropping the tail (a plain `zip`
/// truncates to the shorter side, misrouting every share past the gap). This is
/// the single length guard behind the batched signing paths, so the reliance on
/// `sign_frost` returning one share per job in order is enforced in one place.
pub(crate) fn zip_checked<S, T>(
    shares: Vec<S>,
    pending: Vec<T>,
) -> Result<Vec<(T, S)>, SignerError> {
    if shares.len() != pending.len() {
        return Err(SignerError::Generic(format!(
            "sign_frost returned {} shares, expected {}",
            shares.len(),
            pending.len()
        )));
    }
    Ok(pending.into_iter().zip(shares).collect())
}

/// Signs a batch of FROST jobs in a single `sign_frost` call, pairing each
/// returned share with its caller-side metadata (order preserved).
pub(crate) async fn sign_frost_batch<T>(
    spark_signer: &Arc<dyn SparkSigner>,
    jobs: Vec<FrostJob>,
    pending: Vec<T>,
) -> Result<Vec<(T, FrostShareResult)>, SignerError> {
    let shares = spark_signer.sign_frost(jobs).await?;
    zip_checked(shares, pending)
}

/// Builds the FROST [`SigningPackage`] for a user + statechain signing round.
///
/// Adds the user's commitment to the statechain commitments and splits the
/// participants into two groups (statechain, user), optionally binding an
/// adaptor for adaptor-signature flows (atomic swaps).
#[expect(clippy::needless_pass_by_value)]
pub(crate) fn frost_signing_package(
    user_identifier: Identifier,
    message: &[u8],
    statechain_commitments: BTreeMap<Identifier, SigningCommitments>,
    self_commitment: &SigningCommitments,
    adaptor: Option<FrostAdaptor>,
) -> Result<SigningPackage, SignerError> {
    // Clone statechain commitments to add our own commitment
    let mut signing_commitments = statechain_commitments.clone();

    // Create participant groups for the signing operation.
    // First group is all statechain participants.
    let mut signing_participants_groups = Vec::new();
    signing_participants_groups.push(
        statechain_commitments
            .keys()
            .copied()
            .collect::<BTreeSet<_>>(),
    );

    // Add the user's commitment to the signing commitments
    signing_commitments.insert(user_identifier, *self_commitment);
    // Add a second participant group containing only the user
    signing_participants_groups.push(BTreeSet::from([user_identifier]));

    let Some(adaptor) = adaptor else {
        return Ok(SigningPackage::new_with_adaptor(
            signing_commitments,
            Some(signing_participants_groups),
            message,
            None,
        ));
    };
    let adaptor_key = VerifyingKey::deserialize(adaptor.public_key.serialize().as_slice())
        .map_err(|e| {
            SignerError::SerializationError(format!(
                "Failed to deserialize adaptor public key: {e}"
            ))
        })?;
    let new_signing_package = if adaptor.v2 {
        SigningPackage::new_with_adaptor_v2
    } else {
        SigningPackage::new_with_adaptor
    };
    Ok(new_signing_package(
        signing_commitments,
        Some(signing_participants_groups),
        message,
        Some(adaptor_key),
    ))
}

/// Aggregates FROST signature shares (user + statechain) into a complete
/// Schnorr signature.
///
/// This is **pure public math** (no private key is involved), so it lives as a
/// free function callable without a [`Signer`](crate::signer::Signer). Flows
/// that already hold a valid user signature share (e.g. the atomic-swap adaptor
/// step) can aggregate it directly rather than re-signing.
pub fn aggregate_frost(
    request: AggregateFrostRequest<'_>,
) -> Result<frost_secp256k1_tr::Signature, SignerError> {
    // Derive an identifier for the local user
    let user_identifier =
        Identifier::derive("user".as_bytes()).map_err(|_| SignerError::IdentifierError)?;

    // Create a signing package containing commitments, participant groups, message and adaptor
    let signing_package = frost_signing_package(
        user_identifier,
        request.message,
        request.statechain_commitments,
        request.self_commitment,
        request.adaptor,
    )?;

    // Combine all signature shares (statechain + user)
    let mut signature_shares = request.statechain_signatures.clone();
    signature_shares.insert(user_identifier, *request.self_signature);

    // Build a map of verifying shares for all participants
    let mut verifying_shares = BTreeMap::new();
    // Convert statechain public keys to verifying shares
    for (id, pk) in &request.statechain_public_keys {
        let verifying_key =
            VerifyingShare::deserialize(pk.serialize().as_slice()).map_err(|e| {
                SignerError::SerializationError(format!(
                    "Failed to deserialize public key for participant {id:?}: {e} (culprits: {:?})",
                    e.culprits()
                ))
            })?;
        verifying_shares.insert(*id, verifying_key);
    }

    // Add the user's public key as a verifying share
    verifying_shares.insert(
        user_identifier,
        VerifyingShare::deserialize(request.public_key.serialize().as_slice()).map_err(|e| {
            SignerError::SerializationError(format!(
                "Failed to deserialize user public key: {e} (culprits: {:?})",
                e.culprits()
            ))
        })?,
    );

    let verifying_key = VerifyingKey::deserialize(request.verifying_key.serialize().as_slice())
        .map_err(|e| {
            SignerError::SerializationError(format!(
                "Failed to deserialize group verifying key: {e} (culprits: {:?})",
                e.culprits()
            ))
        })?;

    // Create a public key package with all verifying shares and the group's verifying key
    let public_key_package = PublicKeyPackage::new(verifying_shares, verifying_key, None);

    // For taproot signatures, we provide an empty merkle root
    let merkle_root = Vec::new();

    // Aggregate all signature shares into a final signature
    frost_secp256k1_tr::aggregate_with_tweak(
        &signing_package,
        &signature_shares,
        &public_key_package,
        Some(&merkle_root),
    )
    .map_err(|e| {
        SignerError::FrostError(format!(
            "Failed to aggregate signatures: {e} (culprits: {:?})",
            e.culprits()
        ))
    })
}

#[cfg(test)]
mod tests;
