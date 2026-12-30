use crate::{Network, default_config, default_server_config};

use super::runtime_from_config;

#[test]
fn runtime_from_default_config_starts_background_services() {
    let runtime = runtime_from_config(&default_config(Network::Regtest));

    assert!(runtime.starts_background_services());
}

#[test]
fn server_runtime_gates_background_services() {
    let config = default_server_config(Network::Regtest);
    let runtime = runtime_from_config(&config);

    assert!(!runtime.starts_background_services());
}
