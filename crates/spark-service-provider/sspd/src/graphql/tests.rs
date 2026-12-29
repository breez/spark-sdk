use std::sync::Arc;

use async_graphql::{EmptySubscription, Request, Schema};
use axum::body::Body;
use axum::http::header;
use tower::ServiceExt;

use super::{MAX_QUERY_COMPLEXITY, MAX_QUERY_DEPTH, MutationRoot, QueryRoot, router};
use crate::auth::AuthService;

#[tokio::test]
async fn a_browser_may_call_the_api_with_its_session_token() {
    let schema = Schema::build(QueryRoot, MutationRoot, EmptySubscription).finish();
    let preflight = axum::http::Request::options("/graphql/spark/rc")
        .header(header::ORIGIN, "http://localhost:5173")
        .header(header::ACCESS_CONTROL_REQUEST_METHOD, "POST")
        .header(
            header::ACCESS_CONTROL_REQUEST_HEADERS,
            "authorization,content-type",
        )
        .body(Body::empty())
        .unwrap();

    let response = router(schema, Arc::new(AuthService::from_seed(&[0; 32])))
        .oneshot(preflight)
        .await
        .unwrap();

    assert!(response.status().is_success(), "{}", response.status());
    let headers = response.headers();
    assert_eq!(headers[header::ACCESS_CONTROL_ALLOW_ORIGIN], "*");
    let allowed = headers[header::ACCESS_CONTROL_ALLOW_HEADERS]
        .to_str()
        .unwrap();
    assert!(allowed.contains("authorization"), "{allowed}");
}

#[tokio::test]
async fn sdk_operations_fit_the_query_limits() {
    let document = include_str!("../../../../spark/schema/queries.graphql");
    let schema = Schema::build(QueryRoot, MutationRoot, EmptySubscription)
        .limit_depth(MAX_QUERY_DEPTH)
        .limit_complexity(MAX_QUERY_COMPLEXITY)
        .finish();
    let parsed = async_graphql::parser::parse_query(document).expect("SDK operations parse");
    let names: Vec<String> = parsed
        .operations
        .iter()
        .filter_map(|(name, _)| name.map(ToString::to_string))
        .collect();
    assert!(!names.is_empty());
    for name in names {
        let response = schema
            .execute(Request::new(document).operation_name(&name))
            .await;
        // A resolver's error names its field, and a refused document names none.
        for error in response.errors {
            assert!(!error.path.is_empty(), "{name}: {}", error.message);
        }
    }
}

#[tokio::test]
async fn a_list_longer_than_a_transfer_carries_is_refused() {
    let schema = Schema::build(QueryRoot, MutationRoot, EmptySubscription).finish();
    let query = "query($ids: [UUID!]!) { transfers(transfer_spark_ids: $ids) { __typename } }";
    let refused_for_length = |count: usize| {
        let ids: Vec<String> = (0..count)
            .map(|_| uuid::Uuid::new_v4().to_string())
            .collect();
        let request = Request::new(query).variables(async_graphql::Variables::from_json(
            serde_json::json!({ "ids": ids }),
        ));
        let schema = schema.clone();
        async move {
            schema
                .execute(request)
                .await
                .errors
                .iter()
                .any(|error| error.message.contains("must be less than or equal to 1000"))
        }
    };
    assert!(!refused_for_length(1000).await);
    assert!(refused_for_length(1001).await);
}

#[tokio::test]
async fn aliases_cannot_repeat_a_full_list_of_transfers_without_bound() {
    let schema = Schema::build(QueryRoot, MutationRoot, EmptySubscription)
        .limit_complexity(MAX_QUERY_COMPLEXITY)
        .finish();
    let ids: Vec<String> = (0..1000)
        .map(|_| uuid::Uuid::new_v4().to_string())
        .collect();
    let too_complex = |aliases: usize| {
        let fields = (0..aliases)
            .map(|n| format!("a{n}: transfers(transfer_spark_ids: $ids) {{ spark_id }}"))
            .collect::<Vec<_>>()
            .join(" ");
        let request = Request::new(format!("query($ids: [UUID!]!) {{ {fields} }}")).variables(
            async_graphql::Variables::from_json(serde_json::json!({ "ids": ids })),
        );
        let schema = schema.clone();
        async move {
            schema
                .execute(request)
                .await
                .errors
                .iter()
                .any(|error| error.message.contains("too complex"))
        }
    };
    assert!(!too_complex(3).await);
    assert!(too_complex(4).await);
}
