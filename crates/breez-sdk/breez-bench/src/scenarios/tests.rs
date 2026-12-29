use super::*;

#[test]
fn test_random_payments_reproducible() {
    let config = ScenarioConfig {
        seed: 42,
        payment_count: 10,
        ..Default::default()
    };

    let payments1 = generate_random_payments(&config);
    let payments2 = generate_random_payments(&config);

    assert_eq!(payments1.len(), payments2.len());
    for (p1, p2) in payments1.iter().zip(payments2.iter()) {
        assert_eq!(p1.amount_sats, p2.amount_sats);
        assert_eq!(p1.delay, p2.delay);
    }
}

#[test]
fn test_edge_case_payments() {
    let config = ScenarioConfig {
        payment_count: 20,
        min_amount: 100,
        max_amount: 10000,
        ..Default::default()
    };

    let payments = generate_edge_case_payments(&config);
    assert_eq!(payments.len(), 20);

    // All amounts should be within range
    for p in &payments {
        assert!(p.amount_sats >= config.min_amount);
        assert!(p.amount_sats <= config.max_amount);
    }
}

#[test]
fn test_config_validation() {
    // Valid config
    let config = ScenarioConfig {
        max_amount: 2000,
        return_interval: 5,
        ..Default::default()
    };
    assert!(config.validate().is_ok());

    // Invalid config - would need too much buffer
    let invalid_config = ScenarioConfig {
        max_amount: 20000,
        return_interval: 5,
        ..Default::default()
    };
    // 20000 * 5 = 100000 > 50000, should fail
    assert!(invalid_config.validate().is_err());
}
