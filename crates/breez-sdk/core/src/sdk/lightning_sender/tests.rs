use super::*;

#[test]
fn the_guard_unmarks_on_drop() {
    let in_flight = InFlight::default();
    {
        let _guard = InFlightSend::mark(&in_flight, "a");
        assert!(lock_in_flight(&in_flight).contains_key("a"));
    }
    assert!(!lock_in_flight(&in_flight).contains_key("a"));
}

/// The case that a paired release call got wrong: a `?` between marking the
/// send and starting it. A mark left behind would make every later resume
/// skip this transfer for the life of the process.
#[test]
fn the_guard_unmarks_when_the_send_never_starts() {
    fn fails_before_sending(in_flight: &InFlight) -> Result<(), &'static str> {
        let _guard = InFlightSend::mark(in_flight, "a");
        Err("prepared transfer was unusable")?;
        unreachable!()
    }

    let in_flight = InFlight::default();
    assert!(fails_before_sending(&in_flight).is_err());
    assert!(!lock_in_flight(&in_flight).contains_key("a"));
}

#[test]
fn concurrent_sends_are_marked_independently() {
    let in_flight = InFlight::default();
    let first = InFlightSend::mark(&in_flight, "a");
    let _second = InFlightSend::mark(&in_flight, "b");

    drop(first);

    assert!(!lock_in_flight(&in_flight).contains_key("a"));
    assert!(lock_in_flight(&in_flight).contains_key("b"));
}

#[test]
fn a_claimed_send_cannot_be_claimed_again_until_released() {
    let in_flight = InFlight::default();
    let claim = InFlightSend::claim(&in_flight, "a").unwrap();
    assert!(InFlightSend::claim(&in_flight, "a").is_none());

    // Recording the send marks it again: releasing that mark keeps the claim.
    drop(InFlightSend::mark(&in_flight, "a"));
    assert!(InFlightSend::claim(&in_flight, "a").is_none());

    drop(claim);
    assert!(InFlightSend::claim(&in_flight, "a").is_some());
}

#[test]
fn a_new_quote_stands_in_for_the_prepared_one_unless_it_costs_more_or_pays_less() {
    let prepared = QuotedSats {
        amount: 1_000,
        total: 1_030,
    };
    // (case, amount, total, expected)
    let cases = [
        ("the same terms", 1_000, 1_030, true),
        ("a lower fee", 1_000, 1_029, true),
        ("a lower fee left to the payee", 1_001, 1_030, true),
        ("a higher total", 1_000, 1_031, false),
        ("less for the payee", 999, 1_030, false),
        ("a lower total that pays the payee less", 999, 1_029, false),
        ("more for the payee at a higher total", 1_001, 1_031, false),
    ];
    for (case, amount, total, expected) in cases {
        assert_eq!(
            QuotedSats { amount, total }.honors(prepared),
            expected,
            "{case}"
        );
    }
}
