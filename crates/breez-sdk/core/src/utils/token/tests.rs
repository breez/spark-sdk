use platform_utils::time::SystemTime;
use spark_wallet::{
    TokenInputs, TokenMintInput, TokenOutput, TokenOutputToSpend, TokenTransaction,
    TokenTransactionStatus, TokenTransferInput,
};

use super::*;

#[cfg(feature = "browser-tests")]
wasm_bindgen_test::wasm_bindgen_test_configure!(run_in_browser);

fn pk(fill_byte: u8) -> PublicKey {
    let mut bytes = [fill_byte; 33];
    bytes[0] = 2;
    PublicKey::from_slice(&bytes).unwrap()
}

fn token_output(owner: PublicKey) -> TokenOutput {
    TokenOutput {
        owner_public_key: owner,
        revocation_commitment: "commitment".to_string(),
        withdraw_bond_sats: 1000,
        withdraw_relative_block_locktime: 144,
        token_public_key: None,
        token_identifier: "tk".to_string(),
        token_amount: 100,
    }
}

const TOKEN: &str = "tk";
const OTHER_TOKEN: &str = "tk-other";

fn invoice(payee: &str, token: Option<&str>, amount: Option<u128>) -> SparkInvoiceDetails {
    SparkInvoiceDetails {
        invoice: format!("inv-{payee}-{token:?}-{amount:?}"),
        identity_public_key: payee.to_string(),
        network: breez_sdk_common::network::BitcoinNetwork::Regtest,
        amount,
        token_identifier: token.map(ToString::to_string),
        expiry_time: None,
        description: None,
        sender_public_key: None,
    }
}

#[macros::test_all]
fn take_invoice_matches_same_payee_by_amount() {
    // Two invoices from one payee: each output must take its own.
    let mut unmatched = vec![
        invoice("alice", Some(TOKEN), Some(100)),
        invoice("alice", Some(TOKEN), Some(250)),
    ];

    let first = take_invoice_for_output(&mut unmatched, "alice", TOKEN, 250).unwrap();
    assert_eq!(first.amount, Some(250));
    let second = take_invoice_for_output(&mut unmatched, "alice", TOKEN, 100).unwrap();
    assert_eq!(second.amount, Some(100));
    assert!(unmatched.is_empty());
}

#[macros::test_all]
fn take_invoice_consumes_indistinguishable_invoices_exactly_once() {
    // Same payee, token and amount: either assignment is correct, but each
    // invoice must be attached once and none dropped. Real invoices always
    // differ by their id, so give the fixtures distinct strings.
    let mut first_invoice = invoice("alice", Some(TOKEN), Some(100));
    first_invoice.invoice = "inv-one".to_string();
    let mut second_invoice = invoice("alice", Some(TOKEN), Some(100));
    second_invoice.invoice = "inv-two".to_string();
    let mut unmatched = vec![first_invoice, second_invoice];

    let first = take_invoice_for_output(&mut unmatched, "alice", TOKEN, 100).unwrap();
    let second = take_invoice_for_output(&mut unmatched, "alice", TOKEN, 100).unwrap();
    assert_ne!(
        first.invoice, second.invoice,
        "the same invoice was attached to two payments"
    );
    assert!(unmatched.is_empty(), "no invoice left unattached");
}

#[macros::test_all]
fn take_invoice_prefers_exact_amount_over_amountless() {
    let mut unmatched = vec![
        invoice("alice", Some(TOKEN), None),
        invoice("alice", Some(TOKEN), Some(100)),
    ];

    let exact = take_invoice_for_output(&mut unmatched, "alice", TOKEN, 100).unwrap();
    assert_eq!(exact.amount, Some(100));
    // The amountless one is still available for the next output.
    let amountless = take_invoice_for_output(&mut unmatched, "alice", TOKEN, 77).unwrap();
    assert_eq!(amountless.amount, None);
}

#[macros::test_all]
fn take_invoice_falls_back_to_amountless() {
    let mut unmatched = vec![invoice("alice", Some(TOKEN), None)];
    let matched = take_invoice_for_output(&mut unmatched, "alice", TOKEN, 4321).unwrap();
    assert_eq!(matched.amount, None);
}

#[macros::test_all]
fn take_invoice_requires_matching_payee() {
    let mut unmatched = vec![invoice("alice", Some(TOKEN), Some(100))];
    assert!(take_invoice_for_output(&mut unmatched, "bob", TOKEN, 100).is_none());
    assert_eq!(unmatched.len(), 1, "a non-match must not consume");
}

#[macros::test_all]
fn take_invoice_requires_matching_token() {
    let mut unmatched = vec![invoice("alice", Some(TOKEN), Some(100))];
    assert!(take_invoice_for_output(&mut unmatched, "alice", OTHER_TOKEN, 100).is_none());
    assert_eq!(unmatched.len(), 1);
}

#[macros::test_all]
fn take_invoice_ignores_sats_invoices() {
    let mut unmatched = vec![invoice("alice", None, Some(100))];
    assert!(take_invoice_for_output(&mut unmatched, "alice", TOKEN, 100).is_none());
}

#[macros::test_all]
fn attribution_is_independent_of_the_order_invoices_arrive_in() {
    // Same payee, token and amount, so only ordering can decide the match.
    // The sending wallet sees them in its caller's order, a syncing wallet in
    // the operators' order; both must reach the same attribution.
    let mut a = invoice("alice", Some(TOKEN), Some(100));
    a.invoice = "inv-aaa".to_string();
    let mut b = invoice("alice", Some(TOKEN), Some(100));
    b.invoice = "inv-bbb".to_string();

    let attribute = |mut invoices: Vec<SparkInvoiceDetails>| {
        // Mirrors token_transaction_to_payments: canonicalise, then match each
        // output in vout order.
        invoices.sort_by(|x, y| x.invoice.cmp(&y.invoice));
        (0..2)
            .map(|_| {
                take_invoice_for_output(&mut invoices, "alice", TOKEN, 100)
                    .map(|i| i.invoice)
                    .unwrap()
            })
            .collect::<Vec<_>>()
    };

    assert_eq!(
        attribute(vec![a.clone(), b.clone()]),
        attribute(vec![b, a]),
        "attribution changed with the order the invoices arrived in"
    );
}

#[macros::test_all]
fn an_address_output_takes_an_invoice_it_matches() {
    // A batch paying alice 100 by address and 100 by invoice leaves two
    // indistinguishable outputs, so the first one in vout order takes the
    // single invoice even when it is the address output.
    let mut unmatched = vec![invoice("alice", Some(TOKEN), Some(100))];

    assert!(take_invoice_for_output(&mut unmatched, "alice", TOKEN, 100).is_some());
    assert!(
        take_invoice_for_output(&mut unmatched, "alice", TOKEN, 100).is_none(),
        "the output paying the invoice is left without it"
    );
}

#[macros::test_all]
fn take_invoice_on_empty_list_is_none() {
    let mut unmatched = Vec::new();
    assert!(take_invoice_for_output(&mut unmatched, "alice", TOKEN, 100).is_none());
}

#[macros::test_all]
fn take_invoice_separates_payees_sharing_an_amount() {
    // A mixed batch: same amount, different payees.
    let mut unmatched = vec![
        invoice("alice", Some(TOKEN), Some(100)),
        invoice("bob", Some(TOKEN), Some(100)),
    ];

    let for_bob = take_invoice_for_output(&mut unmatched, "bob", TOKEN, 100).unwrap();
    assert_eq!(for_bob.identity_public_key, "bob");
    let for_alice = take_invoice_for_output(&mut unmatched, "alice", TOKEN, 100).unwrap();
    assert_eq!(for_alice.identity_public_key, "alice");
}

#[macros::test_all]
fn take_invoice_separates_tokens_sharing_an_amount() {
    let mut unmatched = vec![
        invoice("alice", Some(TOKEN), Some(100)),
        invoice("alice", Some(OTHER_TOKEN), Some(100)),
    ];

    let other = take_invoice_for_output(&mut unmatched, "alice", OTHER_TOKEN, 100).unwrap();
    assert_eq!(other.token_identifier.as_deref(), Some(OTHER_TOKEN));
    let first = take_invoice_for_output(&mut unmatched, "alice", TOKEN, 100).unwrap();
    assert_eq!(first.token_identifier.as_deref(), Some(TOKEN));
}

fn transfer_tx(prev_tx_hash: &str, prev_vout: u32) -> TokenTransaction {
    TokenTransaction {
        hash: "child".to_string(),
        inputs: TokenInputs::Transfer(TokenTransferInput {
            outputs_to_spend: vec![TokenOutputToSpend {
                prev_token_tx_hash: prev_tx_hash.to_string(),
                prev_token_tx_vout: prev_vout,
            }],
        }),
        outputs: vec![],
        status: TokenTransactionStatus::Finalized,
        created_timestamp: SystemTime::now(),
        fulfilled_invoices: vec![],
    }
}

fn parent_tx(outputs: Vec<TokenOutput>) -> TokenTransaction {
    TokenTransaction {
        hash: "parent".to_string(),
        inputs: TokenInputs::Mint(TokenMintInput {
            issuer_public_key: pk(7),
            token_id: None,
        }),
        outputs,
        status: TokenTransactionStatus::Finalized,
        created_timestamp: SystemTime::now(),
        fulfilled_invoices: vec![],
    }
}

#[macros::test_all]
fn transfer_owned_input_returns_true() {
    let identity = pk(1);
    let parent = parent_tx(vec![token_output(identity)]);
    let tx = transfer_tx("parent", 0);
    assert!(token_tx_inputs_are_ours(&tx, Some(&parent), identity).unwrap());
}

#[macros::test_all]
fn transfer_unowned_input_returns_false() {
    let identity = pk(1);
    let other = pk(2);
    let parent = parent_tx(vec![token_output(other)]);
    let tx = transfer_tx("parent", 0);
    assert!(!token_tx_inputs_are_ours(&tx, Some(&parent), identity).unwrap());
}

#[macros::test_all]
fn transfer_picks_input_at_specified_vout() {
    let identity = pk(1);
    let other = pk(2);
    let parent = parent_tx(vec![token_output(other), token_output(identity)]);
    let tx = transfer_tx("parent", 1);
    assert!(token_tx_inputs_are_ours(&tx, Some(&parent), identity).unwrap());
}

#[macros::test_all]
fn transfer_missing_parent_errors() {
    let identity = pk(1);
    let tx = transfer_tx("parent", 0);
    assert!(token_tx_inputs_are_ours(&tx, None, identity).is_err());
}

#[macros::test_all]
fn transfer_no_inputs_errors() {
    let identity = pk(1);
    let tx = TokenTransaction {
        hash: "child".to_string(),
        inputs: TokenInputs::Transfer(TokenTransferInput {
            outputs_to_spend: vec![],
        }),
        outputs: vec![],
        status: TokenTransactionStatus::Finalized,
        created_timestamp: SystemTime::now(),
        fulfilled_invoices: vec![],
    };
    let parent = parent_tx(vec![token_output(identity)]);
    assert!(token_tx_inputs_are_ours(&tx, Some(&parent), identity).is_err());
}

#[macros::test_all]
fn transfer_vout_out_of_range_errors() {
    let identity = pk(1);
    let parent = parent_tx(vec![token_output(identity)]);
    let tx = transfer_tx("parent", 5);
    assert!(token_tx_inputs_are_ours(&tx, Some(&parent), identity).is_err());
}

#[macros::test_all]
fn mint_returns_false_even_when_outputs_are_ours() {
    let identity = pk(1);
    let tx = TokenTransaction {
        hash: "mint".to_string(),
        inputs: TokenInputs::Mint(TokenMintInput {
            issuer_public_key: identity,
            token_id: None,
        }),
        outputs: vec![token_output(identity)],
        status: TokenTransactionStatus::Finalized,
        created_timestamp: SystemTime::now(),
        fulfilled_invoices: vec![],
    };
    assert!(!token_tx_inputs_are_ours(&tx, None, identity).unwrap());
}

fn mint_to(owner: PublicKey) -> TokenTransaction {
    let mut tx = parent_tx(vec![token_output(owner)]);
    tx.hash = "mint".to_string();
    tx
}

#[macros::test_all]
fn a_paying_output_without_metadata_is_missing_metadata() {
    let identity = pk(1);
    let result =
        payments_from_token_transaction(&mint_to(identity), &HashMap::new(), identity, false);
    assert!(matches!(
        result,
        Err(TokenPaymentsError::MissingMetadata(_))
    ));
}

// The web `SystemTime` cannot represent a time before the epoch.
#[cfg(not(all(target_family = "wasm", target_os = "unknown")))]
#[macros::test_not_wasm]
fn a_timestamp_before_the_epoch_is_invalid() {
    let identity = pk(1);
    let mut tx = mint_to(identity);
    tx.created_timestamp = UNIX_EPOCH
        .checked_sub(std::time::Duration::from_secs(1))
        .unwrap();
    let result = payments_from_token_transaction(&tx, &HashMap::new(), identity, false);
    assert!(matches!(result, Err(TokenPaymentsError::Invalid(_))));
}
