#![cfg_attr(
    test,
    allow(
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
    )
)]

pub use breez_sdk_spark::*;

uniffi::setup_scaffolding!();
