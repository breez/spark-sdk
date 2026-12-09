// Exports keep the signature JavaScript sees: an owned argument, a method on its class,
// a Promise even when nothing is awaited. So these pedantic lints do not fit here.
#![allow(
    clippy::needless_pass_by_value,
    clippy::unused_async,
    clippy::unused_self
)]

mod bridging;
mod chain_service;
mod error;
mod event;
mod issuer;
mod logger;
mod models;
mod passkey;
mod persist;
mod sdk;
mod sdk_builder;
mod sdk_context;
mod signer;
mod token_store;
mod tree_store;
mod turnkey;

use wasm_bindgen::prelude::wasm_bindgen;

/// Runs automatically when the wasm module is instantiated. Installs the
/// panic hook so Rust panics surface as readable `console.error` output
/// (with the panic message + `file.rs:line`) instead of a bare
/// `RuntimeError: unreachable`.
#[wasm_bindgen(start)]
pub fn start() {
    console_error_panic_hook::set_once();
}
