use super::{Preimage, ServiceError, preimage_scalar};
use bitcoin::secp256k1::constants::CURVE_ORDER;

fn preimage(bytes: [u8; 32]) -> Preimage {
    Preimage::try_from(bytes.to_vec()).unwrap()
}

#[test]
fn preimage_scalar_refuses_zero_and_values_from_the_group_order() {
    for bytes in [[0u8; 32], CURVE_ORDER, [0xff; 32]] {
        assert!(
            matches!(
                preimage_scalar(&preimage(bytes)),
                Err(ServiceError::InvalidInput(_))
            ),
            "preimage_scalar accepted {}",
            hex::encode(bytes)
        );
    }
}

#[test]
fn preimage_scalar_accepts_one_and_the_largest_value_below_the_group_order() {
    let mut one = [0u8; 32];
    one[31] = 1;
    let mut largest = CURVE_ORDER;
    largest[31] -= 1;

    for bytes in [one, largest] {
        assert!(preimage_scalar(&preimage(bytes)).is_ok());
    }
}
