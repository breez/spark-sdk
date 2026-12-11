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

pub mod amm;
mod cache;
mod config;
mod error;
pub mod models;
pub mod orchestra;
pub mod rewards;

pub use amm::api::{BTC_ASSET_ADDRESS, FlashnetClient};
pub use amm::models::*;
pub use amm::pool_selection::select_best_pool;
pub use amm::pool_validation::PoolValidationError;
pub use cache::CacheStore;
pub use config::*;
pub use error::FlashnetError;
pub use models::*;
pub use orchestra::{OrchestraClient, OrchestraConfigResolver};
