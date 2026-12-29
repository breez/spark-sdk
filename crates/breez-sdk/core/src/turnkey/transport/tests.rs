use super::*;

fn response_with_retry_after(value: &str) -> HttpResponse {
    HttpResponse {
        status: 429,
        body: String::new(),
        headers: std::iter::once(("retry-after".to_string(), value.to_string())).collect(),
    }
}

#[test]
fn classifies_retryable_statuses() {
    for status in [408u16, 429, 500, 502, 503, 504] {
        assert!(is_retryable_status(status), "{status} should be retryable");
    }
    for status in [400u16, 401, 403, 404, 409] {
        assert!(
            !is_retryable_status(status),
            "{status} should not be retryable"
        );
    }
}

#[test]
fn parses_retry_after_seconds() {
    assert_eq!(
        retry_after_delay(&response_with_retry_after("5")),
        Some(Duration::from_secs(5))
    );
    // Parsed as-is; the retry loop refuses waits that fall outside the
    // request's time budget rather than capping them.
    assert_eq!(
        retry_after_delay(&response_with_retry_after("99999")),
        Some(Duration::from_secs(99999))
    );
    // The HTTP-date form is not parsed; the caller falls back to backoff.
    assert_eq!(
        retry_after_delay(&response_with_retry_after("Wed, 21 Oct 2015 07:28:00 GMT")),
        None
    );
    let no_header = HttpResponse {
        status: 429,
        body: String::new(),
        headers: HashMap::new(),
    };
    assert_eq!(retry_after_delay(&no_header), None);
}

#[test]
fn refuses_retries_past_the_request_timeout() {
    let timeout = Duration::from_secs(60);
    // Fresh request, short wait: retry.
    assert!(retry_within_budget(
        Duration::ZERO,
        Duration::from_secs(5),
        timeout
    ));
    // A Retry-After longer than the whole budget: never retry.
    assert!(!retry_within_budget(
        Duration::ZERO,
        Duration::from_secs(10 * 60),
        timeout
    ));
    // Late attempt: a wait that fit earlier no longer does.
    assert!(!retry_within_budget(
        Duration::from_secs(58),
        Duration::from_secs(5),
        timeout
    ));
    // Budget already exhausted.
    assert!(!retry_within_budget(
        Duration::from_secs(60),
        Duration::ZERO,
        timeout
    ));
}

#[test]
fn pacer_backs_off_on_throttle_and_recovers_on_success() {
    let pacer = AdaptivePacer::new(10);
    // 1s / 10 RPS.
    let min_gap = Duration::from_millis(100);

    // Fresh pacer: the first slot is immediate, the next is spaced by the
    // configured-rate gap. Commit each so the cursor advances.
    let first = pacer.reserve();
    assert_eq!(first.wait(), Duration::ZERO);
    first.commit();
    let second = pacer.reserve();
    assert!(second.wait() > Duration::from_millis(50) && second.wait() <= min_gap);
    second.commit();

    // Each 429 doubles the gap (multiplicative decrease of the rate).
    let g1 = pacer.on_throttle();
    let g2 = pacer.on_throttle();
    assert_eq!(g1, min_gap.saturating_mul(2));
    assert_eq!(g2, g1.saturating_mul(2));

    // Sustained throttling saturates at the ceiling, never beyond.
    for _ in 0..10 {
        assert!(pacer.on_throttle() <= PACE_MAX_GAP);
    }
    assert_eq!(pacer.on_throttle(), PACE_MAX_GAP);

    // Sustained success walks the gap back down to the configured rate
    // (additive increase), and stops there.
    for _ in 0..10_000 {
        pacer.on_success();
    }
    assert_eq!(pacer.on_throttle(), min_gap.saturating_mul(2));
}

#[test]
fn pacer_reclaims_slot_when_reservation_dropped_uncommitted() {
    let pacer = AdaptivePacer::new(10);
    let min_gap = Duration::from_millis(100);

    // Commit one slot so the cursor sits one gap in the future.
    pacer.reserve().commit();
    // Reserve then drop without committing: models a caller cancelled during
    // the pacing wait. The tail slot must be reclaimed.
    drop(pacer.reserve());
    // The next caller reuses the reclaimed slot: one gap out, not two.
    let next = pacer.reserve();
    assert!(next.wait() <= min_gap);
}

#[test]
fn pacer_steady_state_gap_tracks_configured_rate() {
    // A faster configured rate settles at a smaller gap.
    let fast = AdaptivePacer::new(100);
    for _ in 0..10_000 {
        fast.on_success();
    }
    assert_eq!(
        fast.on_throttle(),
        Duration::from_millis(10).saturating_mul(2)
    );

    // Defensive: config rejects 0, but the pacer still never divides by
    // zero, clamping to 1 RPS (a 1s gap).
    let guarded = AdaptivePacer::new(0);
    for _ in 0..10_000 {
        guarded.on_success();
    }
    assert_eq!(
        guarded.on_throttle(),
        Duration::from_secs(1).saturating_mul(2)
    );
}
