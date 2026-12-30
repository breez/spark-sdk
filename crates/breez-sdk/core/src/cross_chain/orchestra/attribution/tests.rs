use std::sync::Mutex;

use flashnet::FlashnetError;
use macros::{async_test_all, test_all};

use super::{
    AFFILIATE_RETRY_SECS, AffiliatePlan, Attribution, DEFAULT_AFFILIATE_ID,
    STABLE_BALANCE_AFFILIATE_ID,
};

#[cfg(feature = "browser-tests")]
wasm_bindgen_test::wasm_bindgen_test_configure!(run_in_browser);

const PARTNER_ID: &str = "3f0f749007e24b";
const PARTNER: &str = "breez_3f0f749007e24b";
const NOW: u64 = 1_000_000;

/// The rejection Orchestra returns for an unknown or disabled affiliate
/// without specific affiliate errors.
fn unknown_affiliate(id: &str) -> FlashnetError {
    invalid_request(&format!("Unknown affiliateId: {id}"))
}

fn invalid_request(reason: &str) -> FlashnetError {
    FlashnetError::InvalidRequest {
        reason: reason.to_string(),
        code: 400,
    }
}

/// The rejection Orchestra returns for an unusable affiliate with specific
/// affiliate errors. `reason` doesn't have to name the affiliate.
fn affiliate_rejected(reason: &str) -> FlashnetError {
    FlashnetError::AffiliateRejected {
        reason: reason.to_string(),
        code: 400,
    }
}

fn client_error(code: u16, reason: &str) -> FlashnetError {
    FlashnetError::Network {
        reason: reason.to_string(),
        code: Some(code),
    }
}

fn with_partner(partner: &str) -> Vec<String> {
    vec![DEFAULT_AFFILIATE_ID.to_string(), partner.to_string()]
}

fn both() -> Vec<String> {
    with_partner(PARTNER)
}

fn default_only() -> Vec<String> {
    vec![DEFAULT_AFFILIATE_ID.to_string()]
}

fn stable_only() -> Vec<String> {
    vec![STABLE_BALANCE_AFFILIATE_ID.to_string()]
}

/// Runs `attribution` at `now` against scripted responses, one per call,
/// and returns the result with the affiliate ids each call carried.
async fn run(
    attribution: &Attribution,
    now: u64,
    responses: Vec<Result<(), FlashnetError>>,
) -> (Result<(), FlashnetError>, Vec<Vec<String>>) {
    run_plan(attribution, now, AffiliatePlan::Sdk, responses).await
}

async fn run_plan(
    attribution: &Attribution,
    now: u64,
    plan: AffiliatePlan,
    responses: Vec<Result<(), FlashnetError>>,
) -> (Result<(), FlashnetError>, Vec<Vec<String>>) {
    let calls = Mutex::new(Vec::new());
    let responses = Mutex::new(responses.into_iter());
    let result = attribution
        .run_at(now, plan, |ids| {
            calls.lock().unwrap().push(ids);
            let response = responses.lock().unwrap().next().expect("unexpected call");
            async move { response }
        })
        .await;
    (result, calls.into_inner().unwrap())
}

/// The ids the next request carries, one second after `now`.
async fn next_call(attribution: &Attribution, now: u64) -> Vec<String> {
    next_call_for(attribution, now, AffiliatePlan::Sdk).await
}

async fn next_call_for(attribution: &Attribution, now: u64, plan: AffiliatePlan) -> Vec<String> {
    let (_, calls) = run_plan(attribution, now.saturating_add(1), plan, vec![Ok(())]).await;
    calls.into_iter().next().expect("one call")
}

#[test_all]
fn the_tag_is_the_partner_id() {
    assert_eq!(
        Attribution::new(Some(PARTNER_ID.to_string()))
            .tag()
            .as_deref(),
        Some(PARTNER_ID)
    );
    assert_eq!(Attribution::new(None).tag(), None);
}

#[async_test_all]
async fn a_registered_partner_rides_along_with_breez_sdk() {
    let attribution = Attribution::new(Some(PARTNER_ID.to_string()));
    let (result, calls) = run(&attribution, NOW, vec![Ok(())]).await;
    assert!(result.is_ok());
    assert_eq!(calls, vec![both()]);
}

#[async_test_all]
async fn no_partner_sends_breez_sdk_only_and_never_retries() {
    let attribution = Attribution::new(None);
    let (result, calls) = run(&attribution, NOW, vec![Err(invalid_request("bad"))]).await;
    assert!(result.is_err());
    assert_eq!(calls, vec![default_only()]);
}

#[async_test_all]
async fn an_affiliate_rejection_leaves_the_partner_off_until_the_window_passes() {
    // The messages Orchestra sent live for an unknown and a disabled affiliate.
    for reason in [
        format!("Unknown affiliateId: {PARTNER}"),
        "Affiliate is disabled".to_string(),
    ] {
        let attribution = Attribution::new(Some(PARTNER_ID.to_string()));
        let (result, calls) = run(
            &attribution,
            NOW,
            vec![Err(affiliate_rejected(&reason)), Ok(())],
        )
        .await;
        assert!(result.is_ok(), "{reason}");
        assert_eq!(calls, vec![both(), default_only()], "{reason}");

        let (_, calls) = run(&attribution, NOW + AFFILIATE_RETRY_SECS - 1, vec![Ok(())]).await;
        assert_eq!(calls, vec![default_only()], "{reason}");
        let (_, calls) = run(&attribution, NOW + AFFILIATE_RETRY_SECS, vec![Ok(())]).await;
        assert_eq!(calls, vec![both()], "{reason}");
    }
}

#[async_test_all]
async fn an_affiliate_rejection_is_remembered_when_the_retry_also_fails() {
    let attribution = Attribution::new(Some(PARTNER_ID.to_string()));
    let (result, calls) = run(
        &attribution,
        NOW,
        vec![
            Err(affiliate_rejected("Affiliate is disabled")),
            Err(client_error(503, "down")),
        ],
    )
    .await;
    assert!(matches!(
        result,
        Err(FlashnetError::Network {
            code: Some(503),
            ..
        })
    ));
    assert_eq!(calls, vec![both(), default_only()]);
    assert_eq!(next_call(&attribution, NOW).await, default_only());
}

#[async_test_all]
async fn an_affiliate_rejection_without_the_partner_is_returned_without_a_retry() {
    let attribution = Attribution::new(None);
    let (result, calls) = run(
        &attribution,
        NOW,
        vec![Err(affiliate_rejected("Affiliate is disabled"))],
    )
    .await;
    assert!(matches!(
        result,
        Err(FlashnetError::AffiliateRejected { .. })
    ));
    assert_eq!(calls, vec![default_only()]);

    let attribution = Attribution::new(Some(PARTNER_ID.to_string()));
    let (setup, _) = run(
        &attribution,
        NOW,
        vec![Err(affiliate_rejected("Affiliate is disabled")), Ok(())],
    )
    .await;
    assert!(setup.is_ok());
    let (result, calls) = run(
        &attribution,
        NOW + 1,
        vec![Err(affiliate_rejected("Affiliate is disabled"))],
    )
    .await;
    assert!(result.is_err());
    assert_eq!(calls, vec![default_only()]);
}

#[async_test_all]
async fn a_rejection_naming_the_partner_leaves_it_off_until_the_window_passes() {
    let attribution = Attribution::new(Some(PARTNER_ID.to_string()));
    let (result, calls) = run(
        &attribution,
        NOW,
        vec![Err(unknown_affiliate(PARTNER)), Ok(())],
    )
    .await;
    assert!(result.is_ok());
    assert_eq!(calls, vec![both(), default_only()]);

    let (_, calls) = run(&attribution, NOW + AFFILIATE_RETRY_SECS - 1, vec![Ok(())]).await;
    assert_eq!(calls, vec![default_only()]);
    let (_, calls) = run(&attribution, NOW + AFFILIATE_RETRY_SECS, vec![Ok(())]).await;
    assert_eq!(calls, vec![both()]);
}

#[async_test_all]
async fn a_rejection_mentioning_the_partner_in_other_words_leaves_it_off() {
    let rejections = [
        invalid_request(&format!("Unknown affiliateId: {PARTNER}.")),
        invalid_request(&format!("Unknown affiliateId: '{PARTNER}'")),
        invalid_request(&format!("Affiliate \"{PARTNER}\" is disabled")),
        invalid_request(&format!(
            "Unknown affiliateIds: {DEFAULT_AFFILIATE_ID}, {PARTNER}"
        )),
        client_error(404, &format!("Affiliate {PARTNER} not found")),
        client_error(409, &format!("affiliate_disabled ({PARTNER})")),
        client_error(422, &format!("[{PARTNER}] has no fee plan")),
    ];
    for rejection in rejections {
        let label = format!("{rejection:?}");
        let attribution = Attribution::new(Some(PARTNER_ID.to_string()));
        let (result, calls) = run(&attribution, NOW, vec![Err(rejection), Ok(())]).await;
        assert!(result.is_ok(), "{label}");
        assert_eq!(calls, vec![both(), default_only()], "{label}");
        assert_eq!(
            next_call(&attribution, NOW).await,
            default_only(),
            "{label}"
        );
    }
}

#[async_test_all]
async fn a_rejection_naming_the_partner_is_remembered_when_the_retry_also_fails() {
    let attribution = Attribution::new(Some(PARTNER_ID.to_string()));
    let (result, calls) = run(
        &attribution,
        NOW,
        vec![
            Err(unknown_affiliate(PARTNER)),
            Err(client_error(503, "down")),
        ],
    )
    .await;
    assert!(matches!(
        result,
        Err(FlashnetError::Network {
            code: Some(503),
            ..
        })
    ));
    assert_eq!(calls, vec![both(), default_only()]);
    assert_eq!(next_call(&attribution, NOW).await, default_only());
}

#[async_test_all]
async fn a_longer_id_containing_the_partner_is_not_a_mention() {
    let partner = "breez_1";
    let attribution = Attribution::new(Some("1".to_string()));
    let (result, calls) = run(
        &attribution,
        NOW,
        vec![Err(unknown_affiliate("breez_1a2b")), Ok(())],
    )
    .await;
    assert!(result.is_ok());
    assert_eq!(calls, vec![with_partner(partner), default_only()]);
    assert_eq!(next_call(&attribution, NOW).await, with_partner(partner));
}

#[async_test_all]
async fn an_unattributed_rejection_is_retried_once_without_being_remembered() {
    let rejections = [
        invalid_request("recipientAddress is invalid"),
        unknown_affiliate("breez_someone_else"),
        client_error(400, "Bad request"),
        client_error(404, "Not found"),
        client_error(409, "Conflict"),
        client_error(422, "Unprocessable"),
    ];
    for rejection in rejections {
        let label = format!("{rejection:?}");
        let attribution = Attribution::new(Some(PARTNER_ID.to_string()));
        let (result, calls) = run(&attribution, NOW, vec![Err(rejection), Ok(())]).await;
        assert!(result.is_ok(), "{label}");
        assert_eq!(calls, vec![both(), default_only()], "{label}");
        assert_eq!(next_call(&attribution, NOW).await, both(), "{label}");
    }
}

#[async_test_all]
async fn an_unattributed_rejection_that_persists_returns_the_retry_error() {
    let attribution = Attribution::new(Some(PARTNER_ID.to_string()));
    let (result, calls) = run(
        &attribution,
        NOW,
        vec![
            Err(invalid_request("recipientAddress is invalid")),
            Err(invalid_request("still invalid")),
        ],
    )
    .await;
    assert!(matches!(
        result,
        Err(FlashnetError::InvalidRequest { ref reason, .. }) if reason == "still invalid"
    ));
    assert_eq!(calls, vec![both(), default_only()]);
    assert_eq!(next_call(&attribution, NOW).await, both());
}

#[async_test_all]
async fn a_rejection_naming_breez_sdk_surfaces_and_is_not_blamed_on_the_partner() {
    let attribution = Attribution::new(Some(PARTNER_ID.to_string()));
    let (result, calls) = run(
        &attribution,
        NOW,
        vec![
            Err(unknown_affiliate(DEFAULT_AFFILIATE_ID)),
            Err(unknown_affiliate(DEFAULT_AFFILIATE_ID)),
        ],
    )
    .await;
    assert!(matches!(
        result,
        Err(FlashnetError::InvalidRequest { ref reason, .. })
            if *reason == format!("Unknown affiliateId: {DEFAULT_AFFILIATE_ID}")
    ));
    assert_eq!(calls, vec![both(), default_only()]);
    assert_eq!(next_call(&attribution, NOW).await, both());
}

#[async_test_all]
async fn throttling_credentials_and_typed_errors_are_returned_without_a_retry() {
    let errors = [
        client_error(401, "no"),
        client_error(403, "no"),
        client_error(429, &format!("Too many requests for {PARTNER}")),
        client_error(500, &format!("Affiliate {PARTNER} lookup failed")),
        client_error(503, "busy"),
        FlashnetError::Network {
            reason: "transport".to_string(),
            code: None,
        },
        FlashnetError::AmountOutOfRange {
            reason: "too small".to_string(),
            too_small: true,
        },
        FlashnetError::RouteUnavailable {
            reason: "busy".to_string(),
            temporary: true,
        },
    ];
    for error in errors {
        let label = format!("{error:?}");
        let attribution = Attribution::new(Some(PARTNER_ID.to_string()));
        let (result, calls) = run(&attribution, NOW, vec![Err(error)]).await;
        assert!(result.is_err(), "{label}");
        assert_eq!(calls, vec![both()], "{label}");
        assert_eq!(next_call(&attribution, NOW).await, both(), "{label}");
    }
}

#[async_test_all]
async fn while_the_partner_is_left_off_a_rejection_is_returned_without_a_retry() {
    let attribution = Attribution::new(Some(PARTNER_ID.to_string()));
    let (setup, _) = run(
        &attribution,
        NOW,
        vec![Err(unknown_affiliate(PARTNER)), Ok(())],
    )
    .await;
    assert!(setup.is_ok());
    let (result, calls) = run(
        &attribution,
        NOW + 1,
        vec![Err(invalid_request("recipientAddress is invalid"))],
    )
    .await;
    assert!(result.is_err());
    assert_eq!(calls, vec![default_only()]);
}

#[async_test_all]
async fn a_clock_moving_back_keeps_the_partner_left_off() {
    let attribution = Attribution::new(Some(PARTNER_ID.to_string()));
    let (setup, _) = run(
        &attribution,
        NOW,
        vec![Err(unknown_affiliate(PARTNER)), Ok(())],
    )
    .await;
    assert!(setup.is_ok());
    let (_, calls) = run(&attribution, NOW - 600, vec![Ok(())]).await;
    assert_eq!(calls, vec![default_only()]);
}

#[async_test_all]
async fn stable_balance_sends_its_affiliate_alone() {
    for partner in [None, Some(PARTNER_ID.to_string())] {
        let attribution = Attribution::new(partner.clone());
        let (result, calls) = run_plan(
            &attribution,
            NOW,
            AffiliatePlan::StableBalance,
            vec![Ok(())],
        )
        .await;
        assert!(result.is_ok(), "{partner:?}");
        assert_eq!(calls, vec![stable_only()], "{partner:?}");
    }
}

#[async_test_all]
async fn a_rejected_stable_balance_affiliate_falls_back_to_breez_sdk_until_the_window_passes() {
    // The rejection Orchestra sent live for the unregistered id, and the
    // specific affiliate error.
    for rejection in [
        unknown_affiliate(STABLE_BALANCE_AFFILIATE_ID),
        affiliate_rejected("Affiliate is disabled"),
    ] {
        let label = format!("{rejection:?}");
        let attribution = Attribution::new(Some(PARTNER_ID.to_string()));
        let (result, calls) = run_plan(
            &attribution,
            NOW,
            AffiliatePlan::StableBalance,
            vec![Err(rejection), Ok(())],
        )
        .await;
        assert!(result.is_ok(), "{label}");
        assert_eq!(calls, vec![stable_only(), default_only()], "{label}");
        // The partner is not blamed.
        assert_eq!(next_call(&attribution, NOW).await, both(), "{label}");

        let (_, calls) = run_plan(
            &attribution,
            NOW + AFFILIATE_RETRY_SECS - 1,
            AffiliatePlan::StableBalance,
            vec![Ok(())],
        )
        .await;
        assert_eq!(calls, vec![default_only()], "{label}");
        let (_, calls) = run_plan(
            &attribution,
            NOW + AFFILIATE_RETRY_SECS,
            AffiliatePlan::StableBalance,
            vec![Ok(())],
        )
        .await;
        assert_eq!(calls, vec![stable_only()], "{label}");
    }
}

#[async_test_all]
async fn a_rejected_partner_leaves_the_stable_balance_affiliate_on() {
    let attribution = Attribution::new(Some(PARTNER_ID.to_string()));
    let (setup, _) = run(
        &attribution,
        NOW,
        vec![Err(unknown_affiliate(PARTNER)), Ok(())],
    )
    .await;
    assert!(setup.is_ok());
    assert_eq!(
        next_call_for(&attribution, NOW, AffiliatePlan::StableBalance).await,
        stable_only()
    );
}

#[async_test_all]
async fn an_unattributed_stable_balance_rejection_is_retried_without_being_remembered() {
    let attribution = Attribution::new(None);
    let (result, calls) = run_plan(
        &attribution,
        NOW,
        AffiliatePlan::StableBalance,
        vec![Err(invalid_request("recipientAddress is invalid")), Ok(())],
    )
    .await;
    assert!(result.is_ok());
    assert_eq!(calls, vec![stable_only(), default_only()]);
    assert_eq!(
        next_call_for(&attribution, NOW, AffiliatePlan::StableBalance).await,
        stable_only()
    );
}

#[async_test_all]
async fn stable_balance_errors_other_than_rejections_are_returned_without_a_retry() {
    for error in [
        client_error(
            429,
            &format!("Too many requests for {STABLE_BALANCE_AFFILIATE_ID}"),
        ),
        client_error(503, "busy"),
        FlashnetError::Network {
            reason: "transport".to_string(),
            code: None,
        },
    ] {
        let label = format!("{error:?}");
        let attribution = Attribution::new(None);
        let (result, calls) = run_plan(
            &attribution,
            NOW,
            AffiliatePlan::StableBalance,
            vec![Err(error)],
        )
        .await;
        assert!(result.is_err(), "{label}");
        assert_eq!(calls, vec![stable_only()], "{label}");
        assert_eq!(
            next_call_for(&attribution, NOW, AffiliatePlan::StableBalance).await,
            stable_only(),
            "{label}"
        );
    }
}
