// Not SDK code: the spawn and reqwest rules in the root clippy.toml guard what
// integrators ship.
#![allow(clippy::disallowed_methods)]
#![cfg_attr(
    not(test),
    warn(
        clippy::expect_used,
        clippy::indexing_slicing,
        clippy::panic,
        clippy::string_slice,
        clippy::todo,
        clippy::unimplemented,
        clippy::unreachable,
        clippy::unwrap_used
    )
)]
#![cfg_attr(
    test,
    allow(
        clippy::expect_used,
        clippy::get_unwrap,
        clippy::indexing_slicing,
        clippy::panic,
        clippy::string_slice,
        clippy::unreachable,
        clippy::unwrap_used,
        reason = "a panic in a test is a failed assertion"
    )
)]

pub mod auth;
pub mod bitcoind;
pub mod chain;
pub mod coop_exit;
pub mod fees;
pub mod frost;
pub mod graphql;
pub mod handover;
pub mod in_flight;
pub mod incoming_leaves;
pub mod internal_server;
pub mod leaves;
pub mod lightning;
pub mod operator_rpc;
pub mod pool;
pub mod postgresql;
pub mod shutdown;
pub mod static_deposit;
pub mod swap;
pub mod tree;
pub mod wakeup;
pub mod wallet;
