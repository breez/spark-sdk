// The spawn and reqwest rules in the root clippy.toml guard shipped code, not tests.
#![cfg_attr(test, allow(clippy::disallowed_methods))]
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

pub mod breez_server;
pub mod buy;
pub mod dns;
pub mod error;
pub mod fiat;
pub mod grpc;
pub mod input;
pub mod invoice;
pub mod lnurl;
pub mod network;
pub mod sync;
pub mod tonic_wrap;
pub mod utils;

// Re-export platform-utils HTTP types for backwards compatibility
pub use platform_utils::{
    DefaultHttpClient, HttpClient, HttpError, HttpResponse, create_http_client,
};

// Re-export HttpError as ServiceConnectivityError for backwards compatibility
pub use platform_utils::HttpError as ServiceConnectivityError;

#[cfg(any(test, feature = "test-utils"))]
#[allow(
    clippy::expect_used,
    clippy::get_unwrap,
    clippy::indexing_slicing,
    clippy::panic,
    clippy::string_slice,
    clippy::todo,
    clippy::unimplemented,
    clippy::unreachable,
    clippy::unwrap_used,
    reason = "test doubles: a panic fails the test that uses them"
)]
pub mod test_utils;
