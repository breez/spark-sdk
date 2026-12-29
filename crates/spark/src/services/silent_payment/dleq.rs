//! BIP-374 DLEQ proof verification: a proof that `A = a·G` and `C = a·B` share
//! the scalar `a`, without revealing it.

use bitcoin::secp256k1::{PublicKey, Scalar, Secp256k1, Verification, constants::CURVE_ORDER};

use super::tagged_hash;

const CHALLENGE_TAG: &str = "BIP0374/challenge";

#[expect(clippy::many_single_char_names)]
pub(super) fn verify_proof(
    a: &PublicKey,
    b: &PublicKey,
    c: &PublicKey,
    proof: &[u8; 64],
    g: &PublicKey,
    message: Option<&[u8; 32]>,
) -> bool {
    let secp = Secp256k1::verification_only();
    let (e_bytes, s_bytes) = proof.split_at(32);
    let (Ok(e), Ok(s)) = (scalar(e_bytes), scalar(s_bytes)) else {
        return false;
    };
    let Some(r1) = difference(&secp, g, &s, a, &e) else {
        return false;
    };
    let Some(r2) = difference(&secp, b, &s, c, &e) else {
        return false;
    };
    let challenge = challenge(a, b, c, g, &r1, &r2, message);
    challenge.as_slice() == e_bytes
}

/// `int(bytes) mod n` per BIP-374. A hash is below `2n`, so one subtraction
/// of the order reduces it.
pub(super) fn reduce(bytes: [u8; 32]) -> [u8; 32] {
    if Scalar::from_be_bytes(bytes).is_ok() {
        return bytes;
    }
    let mut reduced = [0u8; 32];
    let mut borrow = false;
    for ((out, byte), order) in reduced
        .iter_mut()
        .zip(bytes.iter())
        .zip(CURVE_ORDER.iter())
        .rev()
    {
        let (difference, below_order) = byte.overflowing_sub(*order);
        let (difference, below_borrow) = difference.overflowing_sub(u8::from(borrow));
        *out = difference;
        borrow = below_order || below_borrow;
    }
    reduced
}

pub(super) fn challenge(
    a: &PublicKey,
    b: &PublicKey,
    c: &PublicKey,
    g: &PublicKey,
    r1: &PublicKey,
    r2: &PublicKey,
    message: Option<&[u8; 32]>,
) -> [u8; 32] {
    let message: &[u8] = message.map_or(&[], |message| message);
    reduce(tagged_hash(
        CHALLENGE_TAG,
        &[
            &a.serialize(),
            &b.serialize(),
            &c.serialize(),
            &g.serialize(),
            &r1.serialize(),
            &r2.serialize(),
            message,
        ],
    ))
}

fn scalar(bytes: &[u8]) -> Result<Scalar, ()> {
    let bytes: [u8; 32] = bytes.try_into().map_err(|_| ())?;
    Scalar::from_be_bytes(bytes).map_err(|_| ())
}

/// `s·p - e·q`, or `None` for the point at infinity.
fn difference<C: Verification>(
    secp: &Secp256k1<C>,
    p: &PublicKey,
    s: &Scalar,
    q: &PublicKey,
    e: &Scalar,
) -> Option<PublicKey> {
    // `mul_tweak` fails exactly when the scalar is zero, the one case where the
    // product is the point at infinity.
    let sp = p.mul_tweak(secp, s).ok();
    let negative_eq = q.mul_tweak(secp, e).ok().map(|point| point.negate(secp));
    match (sp, negative_eq) {
        (Some(sp), Some(negative_eq)) => sp.combine(&negative_eq).ok(),
        (Some(point), None) | (None, Some(point)) => Some(point),
        (None, None) => None,
    }
}

#[cfg(test)]
pub(super) mod tests;
