use macros::test_all;

use super::*;

fn graphql_error(json: &str) -> graphql_client::Error {
    serde_json::from_str(json).unwrap()
}

#[test_all]
fn test_deposit_below_dust_limit_is_recognized() {
    let error = graphql_error(
        r#"{"message": "Credit amount after fees is below dust limit: 241",
                "path": ["static_deposit_quote"],
                "extensions": {"error_name": "InvalidInputException"}}"#,
    );
    let result = GraphQLError::from_graphql_errors(&[error]);
    assert!(matches!(
        &result,
        GraphQLError::DepositBelowDustLimit(message)
            if message == "Credit amount after fees is below dust limit: 241"
    ));
    assert_eq!(
        result.to_string(),
        "graphql error: Credit amount after fees is below dust limit: 241"
    );
}

#[test_all]
fn test_other_invalid_input_stays_generic() {
    let error = graphql_error(
        r#"{"message": "Transaction not found",
                "extensions": {"error_name": "InvalidInputException"}}"#,
    );
    assert!(matches!(
        GraphQLError::from_graphql_errors(&[error]),
        GraphQLError::GraphQL(_)
    ));
}

#[test_all]
fn test_dust_message_needs_the_invalid_input_error_name() {
    let error =
        graphql_error(r#"{"message": "Credit amount after fees is below dust limit: 241"}"#);
    assert!(matches!(
        GraphQLError::from_graphql_errors(&[error]),
        GraphQLError::GraphQL(_)
    ));
}
