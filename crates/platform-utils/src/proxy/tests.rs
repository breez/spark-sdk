use super::*;

#[test]
fn url_uses_socks5h_so_dns_stays_remote() {
    let proxy = ProxyConfig::new("127.0.0.1", 9050);
    assert_eq!(proxy.reqwest_url(), "socks5h://127.0.0.1:9050");
}

#[test]
fn ipv6_host_is_bracketed() {
    let proxy = ProxyConfig::new("::1", 9050);
    assert_eq!(proxy.address(), "[::1]:9050");
    assert_eq!(proxy.reqwest_url(), "socks5h://[::1]:9050");
    assert!(proxy.address().parse::<std::net::SocketAddr>().is_ok());
}

#[test]
fn already_bracketed_ipv6_host_is_left_alone() {
    let proxy = ProxyConfig::new("[::1]", 9050);
    assert_eq!(proxy.address(), "[::1]:9050");
}

#[test]
fn credentials_need_both_halves() {
    let mut proxy = ProxyConfig::new("127.0.0.1", 9050);
    proxy.username = Some("user".to_string());
    assert_eq!(proxy.credentials(), None);
    proxy.password = Some("pass".to_string());
    assert_eq!(proxy.credentials(), Some(("user", "pass")));
}

#[test]
fn userinfo_specials_are_encoded() {
    let proxy = ProxyConfig {
        host: "127.0.0.1".to_string(),
        port: 9050,
        username: Some("us er".to_string()),
        password: Some("p@ss:/word".to_string()),
    };
    assert_eq!(
        proxy.reqwest_url(),
        "socks5h://us%20er:p%40ss%3A%2Fword@127.0.0.1:9050"
    );
}
