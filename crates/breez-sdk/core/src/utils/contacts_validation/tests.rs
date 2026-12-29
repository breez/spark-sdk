use super::*;

const VALID_NAME: &str = "Alice";

#[test]
fn test_accepts_lightning_address() {
    assert!(validate_contact_input(VALID_NAME, "user@domain.com").is_ok());
}

#[test]
fn test_rejects_non_lightning_address() {
    assert!(validate_contact_input(VALID_NAME, "not_a_lightning_address").is_err());
    assert!(validate_contact_input(VALID_NAME, "1andreas3batLhQa2FawWjeyjCqyBzypd").is_err());
}

#[test]
fn test_rejects_oversized_payment_identifier() {
    let long_id = "a".repeat(2001);
    let result = validate_contact_input(VALID_NAME, &long_id);
    assert!(result.is_err());
    assert!(
        result
            .unwrap_err()
            .to_string()
            .contains("cannot exceed 2000")
    );
}

#[test]
fn test_rejects_empty_name() {
    assert!(validate_contact_input("", "user@domain.com").is_err());
}

#[test]
fn test_rejects_empty_payment_identifier() {
    assert!(validate_contact_input(VALID_NAME, "").is_err());
}
