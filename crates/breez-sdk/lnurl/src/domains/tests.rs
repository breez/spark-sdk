use super::*;

fn cfg(domain: &str, api_key: Option<&str>) -> DomainConfig {
    DomainConfig {
        domain: domain.to_string(),
        api_key: api_key.map(str::to_string),
        jwt: None,
        jwt_key_hash: None,
        quote_receives: false,
    }
}

#[test]
fn to_map_keeps_own_key() {
    let configs = vec![cfg("a.com", Some("own")), cfg("b.com", None)];
    let map = to_map(configs);
    assert_eq!(map["a.com"].api_key, Some("own".to_string()));
    // A domain with no api key maps to None; the default is applied when
    // selecting the wallet, not here.
    assert_eq!(map["b.com"].api_key, None);
}

#[test]
fn lists_domains_without_an_api_key() {
    // Independent of any default: the warning tracks own keys.
    let configs = vec![cfg("a.com", Some("own")), cfg("b.com", None)];
    assert_eq!(domains_without_api_key(&configs), vec!["b.com".to_string()]);
}
