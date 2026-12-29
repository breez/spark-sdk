use super::{
    RefundAction, already_on_network, refund_action_from_outspend, refund_action_from_status,
};
use crate::{RefundState, chain::Outspend, chain::TxStatus};

fn status(confirmed: bool) -> TxStatus {
    TxStatus {
        confirmed,
        block_height: None,
        block_time: None,
    }
}

fn spent(confirmed: bool) -> Outspend {
    Outspend::Spent {
        txid: "spender-txid".to_string(),
        vin: 0,
        status: status(confirmed),
    }
}

fn pending() -> RefundState {
    RefundState::BroadcastPending { last_error: None }
}

#[test]
fn a_confirmed_refund_settles_the_deposit() {
    assert_eq!(
        refund_action_from_status(Some(&status(true)), Some(&pending())),
        Some(RefundAction::Delete)
    );
    assert_eq!(
        refund_action_from_status(Some(&status(true)), Some(&RefundState::Broadcast)),
        Some(RefundAction::Delete)
    );
}

#[test]
fn a_refund_already_on_chain_did_reach_the_network() {
    assert_eq!(
        refund_action_from_status(Some(&status(false)), Some(&pending())),
        Some(RefundAction::MarkBroadcast)
    );
    // A refund stored before this state existed is not known to have landed.
    assert_eq!(
        refund_action_from_status(Some(&status(false)), None),
        Some(RefundAction::MarkBroadcast)
    );
    // Already recorded, nothing to change.
    assert_eq!(
        refund_action_from_status(Some(&status(false)), Some(&RefundState::Broadcast)),
        Some(RefundAction::None)
    );
}

#[test]
fn an_unknown_refund_defers_to_the_deposit_output() {
    assert_eq!(refund_action_from_status(None, Some(&pending())), None);
    assert_eq!(refund_action_from_status(None, None), None);
    assert_eq!(
        refund_action_from_status(None, Some(&RefundState::Broadcast)),
        None
    );
}

#[test]
fn an_unspent_deposit_rebroadcasts_the_stored_refund() {
    // Never broadcast, or broadcast and since dropped from the mempool.
    assert_eq!(
        refund_action_from_outspend(Some(&Outspend::Unspent)),
        RefundAction::Rebroadcast
    );
    // Without an outspend endpoint the refund is assumed never to have
    // landed, which is what recovers a deposit stuck by a failed broadcast.
    assert_eq!(refund_action_from_outspend(None), RefundAction::Rebroadcast);
}

#[test]
fn a_resend_the_network_already_has_is_not_a_failure() {
    // What Bitcoin Core answers a resend with, through esplora's passthrough.
    assert!(already_on_network(
        "Status error: 400 - sendrawtransaction RPC error: \
         {\"code\":-27,\"message\":\"Transaction already in block chain\"}"
    ));
    assert!(already_on_network("bad-txns: txn-already-in-mempool"));
    assert!(already_on_network("Transaction already in mempool"));
    assert!(already_on_network("txn-already-known"));
    // Core >= v25 wording for the same rejection.
    assert!(already_on_network(
        "Transaction outputs already in utxo set"
    ));
    // A genuine refusal still records why.
    assert!(!already_on_network(
        "min relay fee not met, 111 < 222 (code -26)"
    ));
    assert!(!already_on_network("txn-mempool-conflict"));
}

#[test]
fn a_deposit_spent_for_good_settles_whoever_spent_it() {
    assert_eq!(
        refund_action_from_outspend(Some(&spent(true))),
        RefundAction::Delete
    );
}

#[test]
fn a_replacement_that_never_got_out_is_rebroadcast() {
    // The outpoint is only read when the stored refund is not on chain, so an
    // unconfirmed spender is a different transaction and the stored refund is a
    // replacement that never landed.
    assert_eq!(
        refund_action_from_outspend(Some(&spent(false))),
        RefundAction::Rebroadcast
    );
}
