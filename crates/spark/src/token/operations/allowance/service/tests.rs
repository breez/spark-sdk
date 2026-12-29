use std::{cell::RefCell, future::ready, task::Poll};

use futures::future::poll_fn;
use macros::async_test_all;

use super::{read_pages, send_to_every_operator};
use crate::{
    operator::rpc::spark_token::{
        QueryTokenAllowancesRequest, QueryTokenAllowancesResponse, TokenAllowanceInfo,
        TokenAllowancePayload, TokenAllowanceStatus as Proto,
    },
    services::ServiceError,
    token::TokenAllowanceFailure,
};

#[cfg(feature = "browser-tests")]
wasm_bindgen_test::wasm_bindgen_test_configure!(run_in_browser);

fn record(tag: u8, status: Proto, owner_provided_timestamp: u64) -> TokenAllowanceInfo {
    TokenAllowanceInfo {
        allowance_payload: Some(TokenAllowancePayload {
            allowance_id: vec![tag; 16],
            owner_provided_timestamp,
            ..Default::default()
        }),
        status: status as i32,
        ..Default::default()
    }
}

type Page = Result<QueryTokenAllowancesResponse, ServiceError>;

#[expect(clippy::unnecessary_wraps)]
fn page(allowances: Vec<TokenAllowanceInfo>, offset: i64) -> Page {
    Ok(QueryTokenAllowancesResponse { allowances, offset })
}

fn revoked(count: u8) -> Vec<TokenAllowanceInfo> {
    (0..count)
        .map(|tag| record(tag, Proto::Revoked, u64::from(tag)))
        .collect()
}

async fn paged(
    start: i64,
    row_cap: usize,
    pages: Vec<Page>,
) -> (
    Result<Vec<TokenAllowanceInfo>, ServiceError>,
    Vec<(i64, i64)>,
) {
    let sent = RefCell::new(Vec::new());
    let mut pages = pages.into_iter();
    let records = read_pages(
        &QueryTokenAllowancesRequest {
            offset: start,
            ..Default::default()
        },
        row_cap,
        |request| {
            sent.borrow_mut().push((request.offset, request.limit));
            ready(pages.next().expect("a page nobody expected"))
        },
    )
    .await;
    (records, sent.into_inner())
}

#[async_test_all]
async fn the_newest_grant_on_the_second_page_is_found() {
    let (records, sent) = paged(
        0,
        usize::MAX,
        vec![
            page(revoked(100), 100),
            page(vec![record(200, Proto::Exhausted, 1_000)], -1),
        ],
    )
    .await;
    assert_eq!(sent, vec![(0, 100), (100, 100)]);
    let newest = records.unwrap().pop().unwrap().allowance_payload.unwrap();
    assert_eq!(newest.allowance_id[0], 200);
}

#[async_test_all]
async fn paging_stops_at_the_last_page() {
    for last in [
        page(revoked(100), -1),
        page(revoked(99), 99),
        page(revoked(100), 0),
    ] {
        let (records, sent) = paged(0, usize::MAX, vec![last]).await;
        assert_eq!(sent, vec![(0, 100)]);
        assert!(records.is_ok());
    }
}

#[async_test_all]
async fn paging_stops_at_the_row_cap() {
    let (records, sent) = paged(
        10,
        150,
        vec![page(revoked(100), 110), page(revoked(50), 160)],
    )
    .await;
    assert_eq!(sent, vec![(10, 100), (110, 50)]);
    assert_eq!(records.unwrap().len(), 150);

    let (records, sent) = paged(0, 0, vec![]).await;
    assert!(sent.is_empty());
    assert!(records.unwrap().is_empty());
}

#[async_test_all]
async fn more_than_twenty_pages_are_refused() {
    let full_pages = || {
        (1..=20)
            .map(|n| page(revoked(100), n * 100))
            .collect::<Vec<_>>()
    };
    let (records, sent) = paged(0, usize::MAX, full_pages()).await;
    assert_eq!(sent.len(), 20);
    assert!(matches!(records, Err(ServiceError::InvalidInput(_))));

    let (records, _) = paged(0, 2_000, full_pages()).await;
    assert_eq!(records.unwrap().len(), 2_000);
}

async fn yield_once() {
    let mut yielded = false;
    poll_fn(|cx| {
        if yielded {
            return Poll::Ready(());
        }
        yielded = true;
        cx.waker().wake_by_ref();
        Poll::Pending
    })
    .await;
}

#[async_test_all]
async fn the_revoke_reaches_every_operator() {
    let reached = RefCell::new(Vec::new());
    let result = send_to_every_operator([0, 1, 2], |operator| {
        reached.borrow_mut().push(operator);
        ready(Ok(()))
    })
    .await;
    assert!(result.is_ok());
    assert_eq!(reached.into_inner(), vec![0, 1, 2]);
}

#[async_test_all]
async fn one_refusal_fails_the_revoke_but_the_others_still_get_it() {
    let reached = RefCell::new(Vec::new());
    let result = send_to_every_operator([0, 1, 2], |operator| {
        let reached = &reached;
        async move {
            if operator == 0 {
                return Err(TokenAllowanceFailure::NotFound.into_error("refused"));
            }
            yield_once().await;
            reached.borrow_mut().push(operator);
            Ok(())
        }
    })
    .await;
    assert!(matches!(
        result,
        Err(ServiceError::TokenAllowance {
            failure: TokenAllowanceFailure::NotFound,
            ..
        })
    ));
    assert_eq!(reached.into_inner(), vec![1, 2]);
}
