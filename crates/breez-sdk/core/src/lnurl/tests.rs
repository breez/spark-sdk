use super::parse_domain;

/// The URL a request is addressed to and the authority its signature names,
/// for every shape a configured domain arrives in. Checked as a pair: the
/// signature only verifies if the domain matches the `Host` the request URL
/// resolves to, so one being right is worth nothing without the other.
///
/// The URL is the parse's normalized form, so a configured host may come
/// back lowercased and without a port its scheme implies. Both address the
/// same server and produce the same `Host`.
#[test]
fn a_configured_domain_yields_a_request_url_and_the_authority_it_resolves_to() {
    for (configured, base_url, signed_domain) in [
        (
            "https://lnurl.breez.technology",
            "https://lnurl.breez.technology",
            "lnurl.breez.technology",
        ),
        (
            "lnurl.breez.technology",
            "https://lnurl.breez.technology",
            "lnurl.breez.technology",
        ),
        (
            "http://localhost:8080",
            "http://localhost:8080",
            "localhost:8080",
        ),
        // The server lowercases the authority it resolves, and so does the
        // `Host` the HTTP client derives from the URL, so this must too.
        (
            "https://LNURL.Breez.Technology",
            "https://lnurl.breez.technology",
            "lnurl.breez.technology",
        ),
        // A port the scheme already implies is absent from `Host`, so it
        // must be absent from the signed authority too.
        (
            "https://lnurl.breez.technology:443",
            "https://lnurl.breez.technology",
            "lnurl.breez.technology",
        ),
        ("http://localhost:80", "http://localhost", "localhost"),
        // A non-default port does reach `Host`.
        (
            "https://lnurl.breez.technology:8443",
            "https://lnurl.breez.technology:8443",
            "lnurl.breez.technology:8443",
        ),
        // Only the scheme's own default is redundant.
        (
            "https://lnurl.breez.technology:80",
            "https://lnurl.breez.technology:80",
            "lnurl.breez.technology:80",
        ),
        // A deployment mounted under a path prefix: the routes hang off it,
        // and none of it is part of the authority.
        (
            "https://lnurl.breez.technology/base",
            "https://lnurl.breez.technology/base",
            "lnurl.breez.technology",
        ),
        // A trailing slash would double the one every route starts with.
        (
            "lnurl.breez.technology/",
            "https://lnurl.breez.technology",
            "lnurl.breez.technology",
        ),
        // A query or fragment would swallow the route appended to it.
        (
            "https://lnurl.breez.technology?a=1",
            "https://lnurl.breez.technology",
            "lnurl.breez.technology",
        ),
        (
            "https://lnurl.breez.technology#frag",
            "https://lnurl.breez.technology",
            "lnurl.breez.technology",
        ),
        // Userinfo stays in the URL and out of the signed authority.
        (
            "https://user@lnurl.breez.technology",
            "https://user@lnurl.breez.technology",
            "lnurl.breez.technology",
        ),
        (
            "https://user:pw@lnurl.breez.technology:8443/base?a=1",
            "https://user:pw@lnurl.breez.technology:8443/base",
            "lnurl.breez.technology:8443",
        ),
        // A bracketed IPv6 literal, with and without a port to strip.
        ("http://[::1]", "http://[::1]", "[::1]"),
        ("https://[::1]:443", "https://[::1]", "[::1]"),
        ("http://[::1]:8080", "http://[::1]:8080", "[::1]:8080"),
    ] {
        let parsed = parse_domain(configured);
        assert_eq!(parsed.base_url, base_url, "base_url: {configured}");
        assert_eq!(
            parsed.signed_domain, signed_domain,
            "signed_domain: {configured}"
        );
    }
}
