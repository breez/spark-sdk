use super::*;

fn retry_after(value: &str) -> Option<Duration> {
    HttpResponse {
        status: 429,
        body: String::new(),
        headers: HashMap::from([("retry-after".to_string(), value.to_string())]),
    }
    .retry_after()
}

#[test]
fn retry_after_reads_delta_seconds_only() {
    assert_eq!(retry_after("5"), Some(Duration::from_secs(5)));
    assert_eq!(retry_after(" 120 "), Some(Duration::from_secs(120)));
    assert_eq!(
        retry_after("18446744073709551615"),
        Some(Duration::from_secs(u64::MAX))
    );
    for unusable in [
        "",
        "-1",
        "1.5",
        "18446744073709551616",
        "Wed, 21 Oct 2015 07:28:00 GMT",
    ] {
        assert_eq!(retry_after(unusable), None, "{unusable:?}");
    }
}

#[test]
fn retry_after_is_none_without_the_header() {
    let response = HttpResponse {
        status: 429,
        body: String::new(),
        headers: HashMap::new(),
    };
    assert_eq!(response.retry_after(), None);
}
