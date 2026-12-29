use super::*;
use macros::test_all;

#[cfg(feature = "browser-tests")]
wasm_bindgen_test::wasm_bindgen_test_configure!(run_in_browser);

#[test_all]
fn test_from_bytes_to_scalar() {
    // Test valid conversion
    let bytes = [42u8; 32];
    let result = from_bytes_to_scalar(&bytes);
    assert!(result.is_ok());

    // Test invalid length
    let invalid_bytes = [42u8; 16]; // Only 16 bytes instead of 32
    let result = from_bytes_to_scalar(&invalid_bytes);
    assert!(result.is_err());
    match result {
        Err(SignerError::SecretSharingError(msg)) => {
            assert!(msg.contains("Invalid byte length for scalar"));
        }
        _ => panic!("Expected SecretSharingError"),
    }
}

#[test_all]
fn test_scalar_to_pubkey() {
    // Create a known scalar
    let scalar_bytes = [1u8; 32];
    let scalar = from_bytes_to_scalar(&scalar_bytes).unwrap();

    // Convert to public key
    let pubkey_result = scalar_to_pubkey(&scalar);
    assert!(pubkey_result.is_ok());

    // Verify the public key matches expected value for this scalar
    let pubkey = pubkey_result.unwrap();
    let point = ProjectivePoint::GENERATOR * scalar;
    let expected_pubkey = PublicKey::from_affine(AffinePoint::from(point)).unwrap();
    assert_eq!(
        pubkey.to_sec1_bytes().as_ref(),
        expected_pubkey.to_sec1_bytes().as_ref()
    );
}

#[test_all]
fn test_polynomial_evaluation() {
    // Create a polynomial with known coefficients
    // p(x) = 5 + 3x + 2x² (coefficients [5, 3, 2])
    let five = Scalar::from(5u64);
    let three = Scalar::from(3u64);
    let two = Scalar::from(2u64);

    let polynomial = Polynomial {
        coefficients: vec![five, three, two],
        proofs: vec![], // Proofs not needed for this test
    };

    // Test polynomial evaluation at x=2: p(2) = 5 + 3*2 + 2*2² = 5 + 6 + 8 = 19
    let x = Scalar::from(2u64);
    let result = polynomial.evaluate(&x);
    assert_eq!(result, Scalar::from(19u64));

    // Test polynomial evaluation at x=0: p(0) = 5
    let x = Scalar::ZERO;
    let result = polynomial.evaluate(&x);
    assert_eq!(result, five);

    // Test polynomial evaluation at x=1: p(1) = 5 + 3*1 + 2*1² = 10
    let x = Scalar::ONE;
    let result = polynomial.evaluate(&x);
    assert_eq!(result, Scalar::from(10u64));
}

#[test_all]
fn test_generate_polynomial() {
    // Create a test secret
    let secret_bytes = [1u8; 32];
    let secret = from_bytes_to_scalar(&secret_bytes).unwrap();

    // Generate a polynomial of threshold 3 (degree 2)
    let threshold = 3;
    let poly_result = generate_polynomial_for_secret_sharing(&secret, threshold);

    assert!(poly_result.is_ok());
    let poly = poly_result.unwrap();

    // Check polynomial properties
    assert_eq!(poly.coefficients.len(), threshold);
    assert_eq!(poly.coefficients[0], secret); // Constant term should be the secret
    assert_eq!(poly.proofs.len(), threshold);

    // Verify each proof corresponds to its coefficient
    for (i, coeff) in poly.coefficients.iter().enumerate() {
        let generated_proof = scalar_to_pubkey(coeff).unwrap();
        assert_eq!(&poly.proofs[i], &generated_proof);
    }
}

#[test_all]
fn test_split_secret_basic() {
    // Create a secret to share
    let secret_bytes = [1u8; 32];
    let secret = from_bytes_to_scalar(&secret_bytes).unwrap();

    // Split the secret: threshold=3, shares=5
    let threshold = 3;
    let num_shares = 5;
    let shares_result = split_secret_with_proofs(&secret, threshold, num_shares);

    assert!(shares_result.is_ok());
    let shares = shares_result.unwrap();

    // Verify share properties
    assert_eq!(shares.len(), num_shares);
    for (i, share) in shares.iter().enumerate() {
        // Index should match share number (1-based)
        assert_eq!(share.secret_share.index, Scalar::from((i + 1) as u64));
        assert_eq!(share.secret_share.threshold, threshold);
        assert_eq!(share.proofs.len(), threshold); // t coefficients in polynomial

        // First coefficient proof should match the public key of the secret
        let secret_pubkey = scalar_to_pubkey(&secret).unwrap();
        assert_eq!(&share.proofs[0], &secret_pubkey);
    }
}

#[test_all]
fn test_split_secret_invalid_params() {
    let secret_bytes = [1u8; 32];
    let secret = from_bytes_to_scalar(&secret_bytes).unwrap();

    // Test threshold too low
    let result = split_secret_with_proofs(&secret, 0, 5);
    assert!(result.is_err());
    match result {
        Err(SignerError::SecretSharingError(msg)) => {
            assert!(msg.contains("Threshold (0) must be greater than 0 and less than or equal to the number of shares (5)"));
        }
        _ => panic!("Expected SecretSharingError"),
    }

    // Test threshold > number of shares
    let result = split_secret_with_proofs(&secret, 6, 5);
    assert!(result.is_err());
    match result {
        Err(SignerError::SecretSharingError(msg)) => {
            assert!(msg.contains(
                "Threshold (6) must be greater than 0 and less than or equal to the number of shares (5)"
            ));
        }
        _ => panic!("Expected SecretSharingError"),
    }
}

#[test_all]
fn test_secret_reconstruction() {
    // This is a simplified implementation of Lagrange interpolation to reconstruct the secret
    // In a real implementation, this would be a separate function in the module
    let reconstruct_secret = |shares: &[VerifiableSecretShare]| -> Result<Scalar, SignerError> {
        if shares.is_empty() {
            return Err(SignerError::SecretSharingError(
                "No shares provided".to_string(),
            ));
        }

        let threshold = shares[0].secret_share.threshold;
        if shares.len() < threshold {
            return Err(SignerError::SecretSharingError(format!(
                "Not enough shares. Need {}, got {}",
                threshold,
                shares.len()
            )));
        }

        // Lagrange interpolation to find the constant term (the secret)
        let mut result = Scalar::ZERO;

        for i in 0..threshold {
            let share = &shares[i].secret_share;
            let xi = share.index;
            let yi = share.share;

            // Calculate the Lagrange basis polynomial for this point
            let mut numerator = Scalar::ONE;
            let mut denominator = Scalar::ONE;

            for (j, share) in shares.iter().enumerate().take(threshold) {
                if i == j {
                    continue;
                }

                let xj = share.secret_share.index;
                numerator *= xj;
                denominator *= xj - xi;
            }

            // Calculate the term yi * L_i(0) and add it to the result
            let lagrange_term = yi * numerator * denominator.invert().unwrap_or(Scalar::ZERO);
            result += lagrange_term;
        }

        Ok(result)
    };

    // Create a secret to share
    let secret_bytes = [42u8; 32];
    let secret = from_bytes_to_scalar(&secret_bytes).unwrap();

    // Split the secret: threshold=3, shares=5
    let threshold = 3;
    let num_shares = 5;
    let all_shares = split_secret_with_proofs(&secret, threshold, num_shares).unwrap();

    // Try to reconstruct with exactly the threshold number of shares
    let subset_shares = &all_shares[0..threshold];
    let reconstructed = reconstruct_secret(subset_shares).unwrap();
    assert_eq!(
        reconstructed, secret,
        "Failed to reconstruct secret with threshold shares"
    );

    // Try to reconstruct with more than the threshold number of shares
    let subset_shares = &all_shares[1..threshold + 2]; // Different selection
    let reconstructed = reconstruct_secret(subset_shares).unwrap();
    assert_eq!(
        reconstructed, secret,
        "Failed to reconstruct secret with more than threshold shares"
    );

    // Try to reconstruct with less than the threshold number of shares (should fail)
    let subset_shares = &all_shares[0..threshold - 1];
    let result = reconstruct_secret(subset_shares);
    assert!(result.is_err());
}
