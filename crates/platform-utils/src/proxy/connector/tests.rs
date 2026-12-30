use super::*;

#[test]
fn port_falls_back_to_scheme_default() {
    assert_eq!(
        target_port(&Uri::from_static("https://example.com")),
        Some(443)
    );
    assert_eq!(
        target_port(&Uri::from_static("http://example.com")),
        Some(80)
    );
    assert_eq!(
        target_port(&Uri::from_static("https://example.com:8443")),
        Some(8443)
    );
}

#[tokio::test]
async fn connect_failure_names_proxy_and_target() {
    // Port 1 has nothing listening, so the dial fails before any SOCKS
    // handshake and the error should still identify both endpoints.
    let proxy = ProxyConfig::new("127.0.0.1", 1);
    let mut connector = Socks5Connector::new(&proxy);
    let err = connector
        .call(Uri::from_static("https://example.com"))
        .await
        .expect_err("nothing is listening on 127.0.0.1:1");
    let msg = err.to_string();
    assert!(msg.contains("127.0.0.1:1"), "missing proxy: {msg}");
    assert!(msg.contains("example.com:443"), "missing target: {msg}");
}
