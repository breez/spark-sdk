use super::*;

#[test]
fn debug_redacts_the_read_token() {
    let response = SubmitResponse {
        order_id: "ord_1".to_string(),
        status: OrderStatus::Completed,
        read_token: Some(ReadToken("eyJ2IjoxLCJwIjoicGFyXzAxOWQ4NmIy".to_string())),
    };
    let rendered = format!("{response:?}");
    assert!(!rendered.contains("eyJ2"), "token leaked: {rendered}");
    assert!(rendered.contains("<redacted>"), "{rendered}");
    assert!(rendered.contains("ord_1"), "{rendered}");
}
