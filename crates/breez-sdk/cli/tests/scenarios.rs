//! Runs the shared behavioral scenarios in `tests/scenarios/` against the
//! Rust CLI binary. One test per scenario file, so failures are greppable by
//! scenario name. A plain `cargo test` ignores them: the itest make targets run
//! them, and even there the suite soft-skips unless `FAUCET_USERNAME` is set
//! (see `harness::engine::run_scenario`).
#![allow(
    clippy::expect_used,
    clippy::get_unwrap,
    clippy::indexing_slicing,
    clippy::panic,
    clippy::string_slice,
    clippy::todo,
    clippy::unimplemented,
    clippy::unreachable,
    clippy::unwrap_used,
    reason = "a panic in a test is a failed assertion"
)]
// Not SDK code: the spawn and reqwest rules in the root clippy.toml guard what
// integrators ship.
#![allow(clippy::disallowed_methods)]

mod harness;

use anyhow::Result;

#[tokio::test]
#[ignore = "needs the regtest faucet: run with make cli-itest"]
async fn scenario_01_get_info_sync() -> Result<()> {
    harness::engine::run_scenario("01_get_info_sync").await
}

#[tokio::test]
#[ignore = "needs the regtest faucet: run with make cli-itest"]
async fn scenario_02_receive_and_parse() -> Result<()> {
    harness::engine::run_scenario("02_receive_and_parse").await
}

#[tokio::test]
#[ignore = "needs the regtest faucet: run with make cli-itest"]
async fn scenario_03_deposit_claim_and_spark_pay() -> Result<()> {
    harness::engine::run_scenario("03_deposit_claim_and_spark_pay").await
}

#[tokio::test]
#[ignore = "needs the regtest faucet: run with make cli-itest"]
async fn scenario_04_lnurl_pay() -> Result<()> {
    harness::engine::run_scenario("04_lnurl_pay").await
}
