use bitcoin::secp256k1::{Message, PublicKey, Secp256k1, ecdsa, schnorr};

use crate::{
    operator::rpc::spark_token::{
        QueryTokenAllowancesRequest, RevokeTokenAllowancePayload, TokenAllowanceInfo,
        TokenAllowancePayload, TokenAllowanceStatus,
    },
    services::ServiceError,
    token::operations::allowance::hash::{hash_create_statement, hash_revoke_statement},
};

pub(crate) fn verify_created_record(
    info: &TokenAllowanceInfo,
    signed: &TokenAllowancePayload,
) -> Result<(), ServiceError> {
    match &info.allowance_payload {
        Some(returned)
            if returned.allowance_id == signed.allowance_id
                && returned.owner_public_key == signed.owner_public_key =>
        {
            Ok(())
        }
        _ => Err(ServiceError::Generic(
            "the operator returned a different allowance than the one created".to_string(),
        )),
    }
}

pub(crate) fn verify_queried_record(
    info: &TokenAllowanceInfo,
    query: &QueryTokenAllowancesRequest,
) -> Result<(), ServiceError> {
    let payload = info
        .allowance_payload
        .as_ref()
        .ok_or_else(|| ServiceError::Generic("allowance record has no payload".to_string()))?;
    let wanted =
        |filter: Option<&Vec<u8>>, value: &[u8]| filter.is_none_or(|f| f.as_slice() == value);
    if wanted(query.owner_public_key.as_ref(), &payload.owner_public_key)
        && wanted(
            query.spender_public_key.as_ref(),
            &payload.spender_public_key,
        )
        && wanted(query.token_identifier.as_ref(), &payload.token_identifier)
    {
        return Ok(());
    }
    Err(ServiceError::Generic(
        "the operator returned an allowance the query didn't ask for".to_string(),
    ))
}

pub(crate) fn verify_allowance_record(info: &TokenAllowanceInfo) -> Result<(), ServiceError> {
    let payload = info
        .allowance_payload
        .as_ref()
        .ok_or_else(|| ServiceError::Generic("allowance record has no payload".to_string()))?;
    let owner = PublicKey::from_slice(&payload.owner_public_key)
        .map_err(|_| ServiceError::InvalidPublicKey)?;
    if !owner_signed(
        &info.owner_signature,
        &hash_create_statement(payload)?,
        &owner,
    ) {
        return Err(ServiceError::SignatureVerificationFailed(
            "owner signature does not match the allowance terms".to_string(),
        ));
    }
    if info.status() == TokenAllowanceStatus::Revoked {
        let revoke = RevokeTokenAllowancePayload {
            version: info.revoke_version,
            allowance_id: payload.allowance_id.clone(),
            owner_public_key: payload.owner_public_key.clone(),
            owner_provided_timestamp: info.owner_provided_revoke_timestamp,
        };
        if !owner_signed(
            &info.revoke_signature,
            &hash_revoke_statement(&revoke)?,
            &owner,
        ) {
            return Err(ServiceError::SignatureVerificationFailed(
                "revoke signature does not match the allowance".to_string(),
            ));
        }
    }
    Ok(())
}

fn owner_signed(signature: &[u8], hash: &[u8; 32], owner: &PublicKey) -> bool {
    let secp = Secp256k1::verification_only();
    let message = Message::from_digest(*hash);
    if signature.len() == 64
        && let Ok(sig) = schnorr::Signature::from_slice(signature)
        && secp
            .verify_schnorr(&sig, &message, &owner.x_only_public_key().0)
            .is_ok()
    {
        return true;
    }
    let Ok(mut sig) = ecdsa::Signature::from_der(signature) else {
        return false;
    };
    sig.normalize_s();
    secp.verify_ecdsa(&message, &sig, owner).is_ok()
}

#[cfg(test)]
mod tests;
