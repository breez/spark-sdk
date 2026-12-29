use bitcoin::secp256k1::rand;
use frost_secp256k1_tr::rand_core::RngCore;
use k256::{
    AffinePoint, ProjectivePoint, PublicKey, Scalar,
    elliptic_curve::{PrimeField, generic_array::GenericArray},
};

use crate::signer::{SecretShare, SignerError, VerifiableSecretShare};

/// Represents a polynomial used for Shamir's Secret Sharing.
/// The coefficients are ordered from lowest to highest degree:
/// coefficients[0] is the constant term (the secret),
/// coefficients[1] is the coefficient of x, and so on.
///
/// Each coefficient has a corresponding proof (public key) that can be
/// used to verify shares without revealing the polynomial.
#[derive(Clone)]
struct Polynomial {
    /// Coefficients of the polynomial, starting with the constant term
    coefficients: Vec<Scalar>,

    /// Proofs for each coefficient (public keys derived from the coefficients)
    pub proofs: Vec<PublicKey>,
}

impl Polynomial {
    /// Evaluates the polynomial at a given point using Horner's method
    ///
    /// This implementation uses Horner's method which is more efficient than
    /// direct evaluation, requiring fewer multiplications.
    ///
    /// # Arguments
    /// * `x` - The point at which to evaluate the polynomial
    ///
    /// # Returns
    /// The value of the polynomial at point x
    #[allow(clippy::arithmetic_side_effects)] // scalar field arithmetic is modular
    pub(crate) fn evaluate(&self, x: &Scalar) -> Scalar {
        // Using Horner's method: a_n * x^n + ... + a_1 * x + a_0
        // = a_0 + x * (a_1 + x * (a_2 + ... + x * a_n))
        let mut result = Scalar::ZERO;

        // Iterate in reverse to apply Horner's method
        for coeff in self.coefficients.iter().rev() {
            result = result * *x + *coeff;
        }

        result
    }
}

/// Converts a byte array into a k256 Scalar value
///
/// # Arguments
/// * `bytes` - The 32-byte array to convert
///
/// # Returns
/// * `Ok(Scalar)` - The scalar value if conversion succeeds
/// * `Err(SignerError)` - If input is not 32 bytes or conversion fails
pub(crate) fn from_bytes_to_scalar(bytes: &[u8]) -> Result<Scalar, SignerError> {
    if bytes.len() != 32 {
        return Err(SignerError::SecretSharingError(format!(
            "Invalid byte length for scalar. Expected 32, got {}",
            bytes.len()
        )));
    }

    let arr = GenericArray::clone_from_slice(bytes);

    Scalar::from_repr_vartime(arr).ok_or_else(|| {
        SignerError::SecretSharingError("Failed to convert bytes to scalar".to_string())
    })
}

/// Splits a secret into multiple verifiable shares using Shamir's Secret Sharing
///
/// This implementation creates shares with verifiable proofs that allow recipients
/// to validate shares without revealing the original secret.
///
/// # Arguments
/// * `secret_scalar` - The secret to be shared
/// * `threshold` - The minimum number of shares needed to reconstruct the secret (t)
/// * `number_of_shares` - The total number of shares to generate (n)
///
/// # Returns
/// * `Ok(Vec<VerifiableSecretShare>)` - The generated verifiable shares
/// * `Err(SignerError)` - If parameters are invalid or share generation fails
pub(crate) fn split_secret_with_proofs(
    secret_scalar: &Scalar,
    threshold: usize,
    number_of_shares: usize,
) -> Result<Vec<VerifiableSecretShare>, SignerError> {
    // Validate inputs
    if threshold == 0 || threshold > number_of_shares {
        return Err(SignerError::SecretSharingError(format!(
            "Threshold ({threshold}) must be greater than 0 and less than or equal to the number of shares ({number_of_shares})"
        )));
    }

    // Generate the polynomial using the secret as the constant term
    let polynomial = generate_polynomial_for_secret_sharing(secret_scalar, threshold)?;

    // Generate the shares by evaluating the polynomial at distinct non-zero points
    let mut shares = Vec::with_capacity(number_of_shares);
    for i in 1..=number_of_shares {
        let index = Scalar::from(i as u64);
        let share = polynomial.evaluate(&index);
        shares.push(VerifiableSecretShare {
            secret_share: SecretShare {
                threshold,
                index,
                share,
            },
            proofs: polynomial.proofs.clone(),
        });
    }

    Ok(shares)
}

/// Creates a random polynomial with the secret as the constant term
///
/// # Arguments
/// * `secret` - The secret to be shared (becomes the constant term of the polynomial)
/// * `threshold` - The minimum number of shares needed to reconstruct the secret (t)
///
/// # Returns
/// * `Ok(Polynomial)` - The generated polynomial with corresponding proofs
/// * `Err(SignerError)` - If polynomial generation fails
fn generate_polynomial_for_secret_sharing(
    secret: &Scalar,
    threshold: usize,
) -> Result<Polynomial, SignerError> {
    let mut rng = rand::thread_rng();
    let mut coefficients = Vec::with_capacity(threshold);
    let mut proofs = Vec::with_capacity(threshold);
    // Set the constant term (secret)
    coefficients.push(*secret);

    // Generate proof for secret
    proofs.push(scalar_to_pubkey(secret)?);

    // Generate random coefficients for higher terms
    for _ in 1..threshold {
        let mut random_bytes = [0u8; 32];
        rng.fill_bytes(&mut random_bytes);

        // Convert to scalar and ensure it's within field modulus
        let random_scalar = from_bytes_to_scalar(&random_bytes)?;
        coefficients.push(random_scalar);
        proofs.push(scalar_to_pubkey(&random_scalar)?);
    }

    Ok(Polynomial {
        coefficients,
        proofs,
    })
}

/// Converts a scalar (private key) to its corresponding public key
///
/// This function computes the public key for a given scalar by
/// multiplying the scalar with the generator point on the elliptic curve.
///
/// # Arguments
/// * `secret` - The scalar (private key) to convert
///
/// # Returns
/// * `Ok(PublicKey)` - The corresponding public key
/// * `Err(SignerError)` - If conversion fails
#[allow(clippy::arithmetic_side_effects)] // group arithmetic is modular
fn scalar_to_pubkey(secret: &k256::Scalar) -> Result<PublicKey, SignerError> {
    let point = ProjectivePoint::GENERATOR * *secret;
    PublicKey::from_affine(AffinePoint::from(point)).map_err(|_| {
        SignerError::SecretSharingError("Failed to convert scalar to public key".to_string())
    })
}

#[cfg(test)]
mod tests;
