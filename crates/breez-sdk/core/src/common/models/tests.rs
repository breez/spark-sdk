use super::LnurlWithdrawRequestDetails;

/// Withdraw details stored by older SDK versions carry no `url`; they must
/// keep deserializing, with the empty url falling back to strict callback
/// rules.
#[test]
fn withdraw_details_deserialize_without_url() {
    let details: LnurlWithdrawRequestDetails = serde_json::from_str(
        r#"{
                "callback": "https://service.com/cb",
                "k1": "abc",
                "defaultDescription": "d",
                "minWithdrawable": 1000,
                "maxWithdrawable": 2000
            }"#,
    )
    .unwrap();
    assert_eq!(details.url, "");
}
