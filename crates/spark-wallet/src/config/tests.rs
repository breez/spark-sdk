use super::*;

fn opts(min_outputs_threshold: u32, target_output_count: u32) -> TokenOutputsOptimizationOptions {
    TokenOutputsOptimizationOptions {
        min_outputs_threshold,
        target_output_count,
        auto_optimize_interval: None,
    }
}

#[test]
fn default_config_is_valid() {
    SparkWalletConfig::default_config(Network::Mainnet)
        .validate()
        .expect("mainnet default must be valid");
    SparkWalletConfig::default_config(Network::Regtest)
        .validate()
        .expect("regtest default must be valid");
}

#[test]
fn rejects_target_equal_to_threshold() {
    let err = opts(5, 5).validate().unwrap_err();
    assert!(
        matches!(err, SparkWalletError::ValidationError(_)),
        "expected ValidationError, got {err:?}"
    );
}

#[test]
fn rejects_target_above_threshold() {
    opts(5, 6)
        .validate()
        .expect_err("target_output_count >= min_outputs_threshold must fail");
}

#[test]
fn rejects_target_zero() {
    opts(50, 0)
        .validate()
        .expect_err("target_output_count of 0 must fail");
}

#[test]
fn rejects_threshold_le_one() {
    opts(1, 1)
        .validate()
        .expect_err("min_outputs_threshold <= 1 must fail");
}

#[test]
fn accepts_target_below_threshold() {
    opts(50, 5).validate().expect("5 < 50 must pass");
    opts(3, 1).validate().expect("1 < 3 must pass");
}
