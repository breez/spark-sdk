use super::*;
use crate::postgresql::Reported;

fn dispute(node_id: &str, reported: Reported) -> Dispute {
    Dispute {
        node_id: node_id.parse().unwrap(),
        reported,
    }
}

#[test]
fn a_dispute_is_returned_once_when_it_is_seen_a_second_time() {
    let unreported = dispute("unreported", Reported::Unreported);
    let mut lasting = Lasting::default();

    assert!(lasting.seen_again(vec![unreported.clone()]).is_empty());
    assert_eq!(
        lasting.seen_again(vec![unreported.clone()]),
        std::slice::from_ref(&unreported)
    );
    assert!(lasting.seen_again(vec![unreported]).is_empty());
}

#[test]
fn a_dispute_gone_after_the_next_report_is_not_returned() {
    let locked = dispute("leaf", Reported::Status("TransferLocked".to_string()));
    let mut lasting = Lasting::default();

    assert!(lasting.seen_again(vec![locked.clone()]).is_empty());
    assert!(lasting.seen_again(Vec::new()).is_empty());
    assert!(lasting.seen_again(vec![locked]).is_empty());
}

#[test]
fn a_leaf_the_operators_report_differently_is_another_dispute() {
    let leaf = |reported| dispute("leaf", reported);
    let mut lasting = Lasting::default();

    assert!(
        lasting
            .seen_again(vec![leaf(Reported::Unreported)])
            .is_empty()
    );
    let exited = leaf(Reported::Status("ParentExited".to_string()));
    assert!(lasting.seen_again(vec![exited.clone()]).is_empty());
    assert_eq!(lasting.seen_again(vec![exited.clone()]), [exited]);
}
