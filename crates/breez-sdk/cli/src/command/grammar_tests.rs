//! Grammar tests for the REPL command surface. They pin the exact clap
//! grammar (names, aliases, defaults, conflicts) that the language CLI ports
//! mirror, so a grammar change here is a deliberate, reviewed act.

use std::path::Path;

use breez_sdk_spark::{
    AssetFilter, MaxOnchainFee, PaymentStatus, PaymentType, SparkHtlcStatus, TokenAllowanceLimit,
    TokenAllowanceRole, TokenTransactionType,
};
use clap::Parser;

use super::advanced::{AdvancedCommand, FundingKindArg, FundingStrategyArg};
use super::bridging::BridgingCommand;
use super::contacts::ContactCommand;
use super::issuer::IssuerCommand;
use super::stable_balance::StableBalanceCommand;
use super::token_allowances::TokenAllowanceCommand;
use super::webhooks::{WebhookCommand, WebhookEventTypeArg};
use super::{Command, ReceivePaymentMethodArg};

fn parse(line: &str) -> Result<Command, clap::Error> {
    let mut args = vec!["breez-cli".to_string()];
    args.extend(shlex::split(line).expect("test input must be shlex-splittable"));
    Command::try_parse_from(args)
}

fn parse_ok(line: &str) -> Command {
    parse(line).unwrap_or_else(|e| panic!("'{line}' failed to parse: {e}"))
}

fn parse_err(line: &str) -> String {
    match parse(line) {
        Ok(_) => panic!("'{line}' parsed but should fail"),
        Err(e) => e.to_string(),
    }
}

#[test]
fn get_info() {
    assert!(matches!(
        parse_ok("get-info"),
        Command::GetInfo {
            ensure_synced: None
        }
    ));
    assert!(matches!(
        parse_ok("get-info -e true"),
        Command::GetInfo {
            ensure_synced: Some(true)
        }
    ));
    assert!(matches!(
        parse_ok("get-info --ensure-synced false"),
        Command::GetInfo {
            ensure_synced: Some(false)
        }
    ));
}

#[test]
fn get_payment() {
    let Command::GetPayment { payment_id } = parse_ok("get-payment abc123") else {
        panic!("expected GetPayment");
    };
    assert_eq!(payment_id, "abc123");
    parse_err("get-payment");
}

#[test]
fn fetch_lightning_send_status() {
    let Command::FetchLightningSendStatus { invoice } =
        parse_ok("fetch-lightning-send-status lnbcrt1abc")
    else {
        panic!("expected FetchLightningSendStatus");
    };
    assert_eq!(invoice, "lnbcrt1abc");
    parse_err("fetch-lightning-send-status");
}

#[test]
fn sync() {
    assert!(matches!(parse_ok("sync"), Command::Sync));
}

#[test]
fn list_payments_defaults() {
    let Command::ListPayments {
        type_filter,
        status_filter,
        asset_filter,
        spark_htlc_status_filter,
        tx_hash,
        tx_type,
        from_timestamp,
        to_timestamp,
        limit,
        offset,
        sort_ascending,
    } = parse_ok("list-payments")
    else {
        panic!("expected ListPayments");
    };
    assert!(type_filter.is_none());
    assert!(status_filter.is_none());
    assert!(asset_filter.is_none());
    assert!(spark_htlc_status_filter.is_none());
    assert!(tx_hash.is_none());
    assert!(tx_type.is_none());
    assert!(from_timestamp.is_none());
    assert!(to_timestamp.is_none());
    assert_eq!(limit, Some(10));
    assert_eq!(offset, Some(0));
    assert!(sort_ascending.is_none());
}

#[test]
fn list_payments_filters() {
    let Command::ListPayments {
        type_filter,
        status_filter,
        asset_filter,
        spark_htlc_status_filter,
        tx_type,
        limit,
        offset,
        sort_ascending,
        ..
    } = parse_ok(
        "list-payments -t send -t receive -s completed -a token:tok1 \
         --spark-htlc-status-filter PreimageShared --tx-type mint \
         --limit 5 --offset 2 --sort-ascending true",
    )
    else {
        panic!("expected ListPayments");
    };
    assert!(matches!(
        type_filter.as_deref(),
        Some([PaymentType::Send, PaymentType::Receive])
    ));
    assert!(matches!(
        status_filter.as_deref(),
        Some([PaymentStatus::Completed])
    ));
    assert!(matches!(
        asset_filter,
        Some(AssetFilter::Token {
            token_identifier: Some(t)
        }) if t == "tok1"
    ));
    assert!(matches!(
        spark_htlc_status_filter.as_deref(),
        Some([SparkHtlcStatus::PreimageShared])
    ));
    assert!(matches!(tx_type, Some(TokenTransactionType::Mint)));
    assert_eq!(limit, Some(5));
    assert_eq!(offset, Some(2));
    assert_eq!(sort_ascending, Some(true));

    parse_err("list-payments -t onchain");
    parse_err("list-payments --limit ten");
}

#[test]
fn receive_methods() {
    for (line, expected) in [
        ("receive -m sparkaddress", "sparkaddress"),
        ("receive -m sparkinvoice", "sparkinvoice"),
        ("receive -m bitcoin", "bitcoin"),
        ("receive -m bolt11", "bolt11"),
        ("receive --method bolt11", "bolt11"),
        ("receive -m crosschain -a 1000000", "crosschain"),
    ] {
        let Command::Receive { payment_method, .. } = parse_ok(line) else {
            panic!("expected Receive for '{line}'");
        };
        let matches_expected = match payment_method {
            ReceivePaymentMethodArg::SparkAddress => expected == "sparkaddress",
            ReceivePaymentMethodArg::SparkInvoice => expected == "sparkinvoice",
            ReceivePaymentMethodArg::Bitcoin => expected == "bitcoin",
            ReceivePaymentMethodArg::Bolt11 => expected == "bolt11",
            ReceivePaymentMethodArg::CrossChain => expected == "crosschain",
        };
        assert!(matches_expected, "'{line}' parsed the wrong method");
    }
    parse_err("receive");
    parse_err("receive -m lightning");
}

#[test]
fn receive_crosschain_flags() {
    let Command::Receive {
        payment_method,
        amount,
        cross_chain_max_slippage_bps,
        cross_chain_fees_included,
        cross_chain_target_overpay_bps,
        ..
    } = parse_ok(
        "receive -m crosschain -a 1000000 --cross-chain-max-slippage-bps 250 \
         --cross-chain-fees-included --cross-chain-target-overpay-bps 30",
    )
    else {
        panic!("expected Receive");
    };
    assert!(matches!(
        payment_method,
        ReceivePaymentMethodArg::CrossChain
    ));
    assert_eq!(amount, Some(1_000_000));
    assert_eq!(cross_chain_max_slippage_bps, Some(250));
    assert!(cross_chain_fees_included);
    assert_eq!(cross_chain_target_overpay_bps, Some(30));

    let Command::Receive {
        cross_chain_max_slippage_bps,
        cross_chain_fees_included,
        cross_chain_target_overpay_bps,
        ..
    } = parse_ok("receive -m crosschain -a 1000000")
    else {
        panic!("expected Receive");
    };
    assert_eq!(cross_chain_max_slippage_bps, None);
    assert!(!cross_chain_fees_included);
    assert_eq!(cross_chain_target_overpay_bps, None);

    let Command::Receive {
        cross_chain_to_bitcoin,
        ..
    } = parse_ok("receive -m crosschain -a 1000000 --cross-chain-to-bitcoin")
    else {
        panic!("expected Receive");
    };
    assert!(cross_chain_to_bitcoin);

    let Command::Receive {
        cross_chain_refund_address,
        ..
    } = parse_ok("receive -m crosschain -a 1000000 --cross-chain-refund-address 0xpayer")
    else {
        panic!("expected Receive");
    };
    assert_eq!(cross_chain_refund_address.as_deref(), Some("0xpayer"));

    parse_err("receive -m crosschain -a 1000000 --cross-chain-max-slippage-bps ten");
    parse_err("receive -m crosschain -a 1000000 --cross-chain-to-bitcoin -t btkn1abc");
}

#[test]
fn receive_args() {
    let Command::Receive {
        description,
        amount,
        token_identifier,
        expiry_secs,
        sender_public_key,
        hodl,
        new_address,
        ..
    } = parse_ok(
        "receive -m bolt11 -d \"coffee and cake\" -a 2500 -t tok1 -e 3600 -s 02aa --hodl \
         --new-address",
    )
    else {
        panic!("expected Receive");
    };
    assert_eq!(description.as_deref(), Some("coffee and cake"));
    assert_eq!(amount, Some(2500));
    assert_eq!(token_identifier.as_deref(), Some("tok1"));
    assert_eq!(expiry_secs, Some(3600));
    assert_eq!(sender_public_key.as_deref(), Some("02aa"));
    assert!(hodl);
    assert!(new_address);

    let Command::Receive {
        hodl, new_address, ..
    } = parse_ok("receive -m bolt11")
    else {
        panic!("expected Receive");
    };
    assert!(!hodl);
    assert!(!new_address);
}

#[test]
fn pay() {
    let Command::Pay {
        payment_request,
        amount,
        token_identifier,
        idempotency_key,
        convert_from_bitcoin,
        convert_from_token_identifier,
        convert_max_slippage_bps,
        cross_chain_max_slippage_bps,
        fees_included,
    } = parse_ok(
        "pay -r lnbc1... -a 1000 -t tok1 -i key1 -s 40 --cross-chain-max-slippage-bps 100",
    )
    else {
        panic!("expected Pay");
    };
    assert_eq!(payment_request, "lnbc1...");
    assert_eq!(amount, Some(1000));
    assert_eq!(token_identifier.as_deref(), Some("tok1"));
    assert_eq!(idempotency_key.as_deref(), Some("key1"));
    assert_eq!(convert_from_bitcoin, Some(false));
    assert!(convert_from_token_identifier.is_none());
    assert_eq!(convert_max_slippage_bps, Some(40));
    assert_eq!(cross_chain_max_slippage_bps, Some(100));
    assert!(!fees_included);

    let Command::Pay {
        convert_from_bitcoin,
        fees_included,
        ..
    } = parse_ok("pay -r addr1 --from-bitcoin --fees-included")
    else {
        panic!("expected Pay");
    };
    assert_eq!(convert_from_bitcoin, Some(true));
    assert!(fees_included);

    let Command::Pay {
        convert_from_token_identifier,
        ..
    } = parse_ok("pay -r addr1 --from-token tok1")
    else {
        panic!("expected Pay");
    };
    assert_eq!(convert_from_token_identifier.as_deref(), Some("tok1"));

    parse_err("pay");
    let err = parse_err("pay -r addr1 --from-bitcoin --from-token tok1");
    assert!(
        err.contains("cannot be used with"),
        "unexpected error: {err}"
    );
}

#[test]
fn pay_batch() {
    let Command::PayBatch { recipients } = parse_ok(
        "pay-batch -r addr1 --recipient addr2:1000 -r addr3:2000:tok1 -r invoice1:: -r addr4:",
    ) else {
        panic!("expected PayBatch");
    };
    assert_eq!(recipients.len(), 5);

    assert_eq!(recipients[0].payment_request, "addr1");
    assert!(recipients[0].amount.is_none());
    assert!(recipients[0].token_identifier.is_none());

    assert_eq!(recipients[1].payment_request, "addr2");
    assert_eq!(recipients[1].amount, Some(1000));
    assert!(recipients[1].token_identifier.is_none());

    assert_eq!(recipients[2].payment_request, "addr3");
    assert_eq!(recipients[2].amount, Some(2000));
    assert_eq!(recipients[2].token_identifier.as_deref(), Some("tok1"));

    // Empty amount and token fields are absent, not parse errors.
    assert_eq!(recipients[3].payment_request, "invoice1");
    assert!(recipients[3].amount.is_none());
    assert!(recipients[3].token_identifier.is_none());
    assert!(recipients[4].amount.is_none());

    parse_err("pay-batch");
    assert!(parse_err("pay-batch -r ''").contains("Missing payment request"));
    assert!(parse_err("pay-batch -r addr1:notanumber").contains("Invalid amount"));
    assert!(parse_err("pay-batch -r addr1:1000:tok1:extra").contains("Invalid recipient"));
}

#[test]
fn lnurl_pay() {
    let Command::LnurlPay {
        lnurl,
        comment,
        validate_success_url,
        idempotency_key,
        token_identifier,
        convert_from_token_identifier,
        convert_max_slippage_bps,
        fees_included,
    } = parse_ok(
        "lnurl-pay user@domain.com -c hello -v true -i key1 -t tok1 --from-token tok2 -s 30",
    )
    else {
        panic!("expected LnurlPay");
    };
    assert_eq!(lnurl, "user@domain.com");
    assert_eq!(comment.as_deref(), Some("hello"));
    assert_eq!(validate_success_url, Some(true));
    assert_eq!(idempotency_key.as_deref(), Some("key1"));
    assert_eq!(token_identifier.as_deref(), Some("tok1"));
    assert_eq!(convert_from_token_identifier.as_deref(), Some("tok2"));
    assert_eq!(convert_max_slippage_bps, Some(30));
    assert!(!fees_included);

    parse_err("lnurl-pay");
}

#[test]
fn lnurl_withdraw() {
    let Command::LnurlWithdraw {
        lnurl,
        completion_timeout_secs,
    } = parse_ok("lnurl-withdraw lnurl1... -t 30")
    else {
        panic!("expected LnurlWithdraw");
    };
    assert_eq!(lnurl, "lnurl1...");
    assert_eq!(completion_timeout_secs, Some(30));
}

#[test]
fn lnurl_auth() {
    let Command::LnurlAuth { lnurl } = parse_ok("lnurl-auth lnurl1...") else {
        panic!("expected LnurlAuth");
    };
    assert_eq!(lnurl, "lnurl1...");
}

#[test]
fn claim_htlc_payment() {
    let Command::ClaimHtlcPayment {
        preimage,
        transfer_id,
        min_amount_sats,
    } = parse_ok("claim-htlc-payment deadbeef")
    else {
        panic!("expected ClaimHtlcPayment");
    };
    assert_eq!(preimage, "deadbeef");
    assert_eq!(transfer_id, None);
    assert_eq!(min_amount_sats, None);
}

#[test]
fn claim_htlc_payment_with_options() {
    let Command::ClaimHtlcPayment {
        preimage,
        transfer_id,
        min_amount_sats,
    } = parse_ok("claim-htlc-payment deadbeef --transfer-id 0193-abc --min-amount-sats 5000")
    else {
        panic!("expected ClaimHtlcPayment");
    };
    assert_eq!(preimage, "deadbeef");
    assert_eq!(transfer_id.as_deref(), Some("0193-abc"));
    assert_eq!(min_amount_sats, Some(5_000));
}

#[test]
fn fetch_htlc_payments() {
    let Command::FetchHtlcPayments { payment_hash } = parse_ok("fetch-htlc-payments cafebabe")
    else {
        panic!("expected FetchHtlcPayments");
    };
    assert_eq!(payment_hash, "cafebabe");
    parse_err("fetch-htlc-payments");
}

#[test]
fn claim_deposit() {
    let Command::ClaimDeposit {
        txid,
        vout,
        fee_sat,
        sat_per_vbyte,
        recommended_fee_leeway,
        proportional_ppm,
    } = parse_ok("claim-deposit tx1 0 --fee-sat 500")
    else {
        panic!("expected ClaimDeposit");
    };
    assert_eq!(txid, "tx1");
    assert_eq!(vout, 0);
    assert_eq!(fee_sat, Some(500));
    assert!(sat_per_vbyte.is_none());
    assert!(recommended_fee_leeway.is_none());
    assert!(proportional_ppm.is_none());

    let Command::ClaimDeposit {
        sat_per_vbyte,
        recommended_fee_leeway,
        ..
    } = parse_ok("claim-deposit tx1 1 --sat-per-vbyte 2 --recommended-fee-leeway 3")
    else {
        panic!("expected ClaimDeposit");
    };
    assert_eq!(sat_per_vbyte, Some(2));
    assert_eq!(recommended_fee_leeway, Some(3));

    let Command::ClaimDeposit {
        proportional_ppm, ..
    } = parse_ok("claim-deposit tx1 1 --sat-per-vbyte 2 --proportional-ppm 750")
    else {
        panic!("expected ClaimDeposit");
    };
    assert_eq!(proportional_ppm, Some(750));

    let Command::ClaimDeposit {
        fee_sat,
        sat_per_vbyte,
        ..
    } = parse_ok("claim-deposit tx1 0 --sat-per-vbyte 1 --fee-sat 500")
    else {
        panic!("expected ClaimDeposit");
    };
    assert_eq!(sat_per_vbyte, Some(1));
    assert_eq!(fee_sat, Some(500));

    parse_err("claim-deposit tx1");
    parse_err("claim-deposit tx1 notanumber");
}

#[test]
fn claim_max_fee_fee_sat_alone_is_onchain_fixed() {
    let max_fee = super::claim_max_fee(Some(500), None, None, None)
        .unwrap()
        .unwrap();
    assert_eq!(max_fee.onchain, MaxOnchainFee::Fixed { amount: 500 });
    assert_eq!(max_fee.fixed_sats, None);
}

#[test]
fn claim_max_fee_adds_fee_sat_to_a_rate() {
    let max_fee = super::claim_max_fee(Some(500), Some(1), None, Some(750))
        .unwrap()
        .unwrap();
    assert_eq!(max_fee.onchain, MaxOnchainFee::Rate { sat_per_vbyte: 1 });
    assert_eq!(max_fee.fixed_sats, Some(500));
    assert_eq!(max_fee.proportional_ppm, Some(750));
}

#[test]
fn claim_max_fee_adds_fee_sat_to_a_leeway() {
    let max_fee = super::claim_max_fee(Some(500), None, Some(2), None)
        .unwrap()
        .unwrap();
    assert_eq!(
        max_fee.onchain,
        MaxOnchainFee::NetworkRecommended {
            leeway_sat_per_vbyte: 2
        }
    );
    assert_eq!(max_fee.fixed_sats, Some(500));
}

#[test]
fn claim_max_fee_rejects_rate_with_leeway_and_ppm_alone() {
    assert!(super::claim_max_fee(None, Some(1), Some(2), None).is_err());
    assert!(super::claim_max_fee(None, None, None, Some(750)).is_err());
    assert!(
        super::claim_max_fee(None, None, None, None)
            .unwrap()
            .is_none()
    );
}

#[test]
fn fetch_claim_deposit_quote() {
    let Command::FetchClaimDepositQuote { txid, vout } =
        parse_ok("fetch-claim-deposit-quote tx1 3")
    else {
        panic!("expected FetchClaimDepositQuote");
    };
    assert_eq!(txid, "tx1");
    assert_eq!(vout, 3);

    parse_err("fetch-claim-deposit-quote tx1");
    parse_err("fetch-claim-deposit-quote tx1 notanumber");
}

#[test]
fn parse_input() {
    let Command::Parse { input } = parse_ok("parse lnbc1...") else {
        panic!("expected Parse");
    };
    assert_eq!(input, "lnbc1...");
    parse_err("parse");
}

#[test]
fn refund_deposit() {
    let Command::RefundDeposit {
        txid,
        vout,
        destination_address,
        fee_sat,
        sat_per_vbyte,
    } = parse_ok("refund-deposit tx1 0 bcrt1qaddr --sat-per-vbyte 5")
    else {
        panic!("expected RefundDeposit");
    };
    assert_eq!(txid, "tx1");
    assert_eq!(vout, 0);
    assert_eq!(destination_address, "bcrt1qaddr");
    assert!(fee_sat.is_none());
    assert_eq!(sat_per_vbyte, Some(5));

    parse_err("refund-deposit tx1 0");
}

#[test]
fn list_unclaimed_deposits() {
    assert!(matches!(
        parse_ok("list-unclaimed-deposits"),
        Command::ListUnclaimedDeposits
    ));
}

#[test]
fn buy_bitcoin() {
    let Command::BuyBitcoin {
        provider,
        amount_sat,
        amount,
        fees_included,
        source_amount,
        source_currency,
        redirect_url,
    } = parse_ok("buy-bitcoin")
    else {
        panic!("expected BuyBitcoin");
    };
    assert_eq!(provider, "moonpay");
    assert!(amount_sat.is_none());
    assert!(amount.is_none());
    assert!(!fees_included);
    assert!(source_amount.is_none());
    assert!(source_currency.is_none());
    assert!(redirect_url.is_none());

    let Command::BuyBitcoin {
        provider,
        amount_sat,
        redirect_url,
        ..
    } = parse_ok("buy-bitcoin --provider cashapp --amount-sat 10000 --redirect-url https://x.com")
    else {
        panic!("expected BuyBitcoin");
    };
    assert_eq!(provider, "cashapp");
    assert_eq!(amount_sat, Some(10000));
    assert_eq!(redirect_url.as_deref(), Some("https://x.com"));

    let Command::BuyBitcoin {
        amount_sat,
        amount,
        fees_included,
        ..
    } = parse_ok("buy-bitcoin --amount 25000000 --fees-included")
    else {
        panic!("expected BuyBitcoin");
    };
    assert!(amount_sat.is_none());
    assert_eq!(amount, Some(25_000_000));
    assert!(fees_included);

    parse_err("buy-bitcoin --amount 25000000 --amount-sat 10000");
    parse_err("buy-bitcoin --fees-included");

    let Command::BuyBitcoin {
        provider,
        source_amount,
        source_currency,
        ..
    } = parse_ok("buy-bitcoin --provider mtpelerin --source-amount 100 --source-currency EUR")
    else {
        panic!("expected BuyBitcoin");
    };
    assert_eq!(provider, "mtpelerin");
    assert_eq!(source_amount, Some(100));
    assert_eq!(source_currency.as_deref(), Some("EUR"));

    parse_err("buy-bitcoin --source-amount 100");
    parse_err("buy-bitcoin --source-currency EUR");
    parse_err("buy-bitcoin --source-amount 100 --source-currency EUR --amount-sat 10000");
}

#[test]
fn sell_bitcoin() {
    let Command::SellBitcoin {
        amount,
        redirect_url,
    } = parse_ok("sell-bitcoin --amount 25000000 --redirect-url https://x.com")
    else {
        panic!("expected SellBitcoin");
    };
    assert_eq!(amount, 25_000_000);
    assert_eq!(redirect_url, "https://x.com");

    parse_err("sell-bitcoin --amount 25000000");
    parse_err("sell-bitcoin --redirect-url https://x.com");
}

#[test]
fn bridge_from_cash_app() {
    let Command::Bridging(BridgingCommand::FromCashApp {
        recipient,
        amount,
        refund_address,
        fees_included,
        max_slippage_bps,
    }) = parse_ok("bridging from-cash-app 0xabc --amount 1000000")
    else {
        panic!("expected bridging from-cash-app");
    };
    assert_eq!(recipient, "0xabc");
    assert_eq!(amount, Some(1_000_000));
    assert!(refund_address.is_none());
    assert!(!fees_included);
    assert!(max_slippage_bps.is_none());

    let Command::Bridging(BridgingCommand::FromCashApp {
        refund_address,
        fees_included,
        max_slippage_bps,
        ..
    }) = parse_ok(
        "bridging from-cash-app 0xabc --amount 500000 --refund-address $alice --fees-included \
         --max-slippage-bps 1000",
    )
    else {
        panic!("expected bridging from-cash-app");
    };
    assert_eq!(refund_address.as_deref(), Some("$alice"));
    assert!(fees_included);
    assert_eq!(max_slippage_bps, Some(1000));
}

#[test]
fn bridge_to_cash_app() {
    let Command::Bridging(BridgingCommand::ToCashApp {
        recipient,
        amount,
        refund_address,
        fees_included,
        max_slippage_bps,
    }) = parse_ok("bridging to-cash-app $alice --amount 1000000 --refund-address 0xabc")
    else {
        panic!("expected bridging to-cash-app");
    };
    assert_eq!(recipient, "$alice");
    assert_eq!(amount, 1_000_000);
    assert_eq!(refund_address, "0xabc");
    assert!(!fees_included);
    assert!(max_slippage_bps.is_none());

    let Command::Bridging(BridgingCommand::ToCashApp {
        fees_included,
        max_slippage_bps,
        ..
    }) = parse_ok(
        "bridging to-cash-app $alice --amount 500000 --refund-address 0xabc --fees-included \
         --max-slippage-bps 1000",
    )
    else {
        panic!("expected bridging to-cash-app");
    };
    assert!(fees_included);
    assert_eq!(max_slippage_bps, Some(1000));
}

#[test]
fn lightning_address() {
    let Command::CheckLightningAddressAvailable { username } =
        parse_ok("check-lightning-address-available alice")
    else {
        panic!("expected CheckLightningAddressAvailable");
    };
    assert_eq!(username, "alice");

    assert!(matches!(
        parse_ok("get-lightning-address"),
        Command::GetLightningAddress
    ));

    let Command::RegisterLightningAddress {
        username,
        description,
    } = parse_ok("register-lightning-address alice \"my address\"")
    else {
        panic!("expected RegisterLightningAddress");
    };
    assert_eq!(username, "alice");
    assert_eq!(description.as_deref(), Some("my address"));

    let Command::RegisterLightningAddress { description, .. } =
        parse_ok("register-lightning-address alice")
    else {
        panic!("expected RegisterLightningAddress");
    };
    assert!(description.is_none());

    assert!(matches!(
        parse_ok("delete-lightning-address"),
        Command::DeleteLightningAddress
    ));
}

#[test]
fn lightning_address_transfer() {
    let Command::AuthorizeLightningAddressTransfer { transferee_pubkey } =
        parse_ok("authorize-lightning-address-transfer 02aa")
    else {
        panic!("expected AuthorizeLightningAddressTransfer");
    };
    assert_eq!(transferee_pubkey, "02aa");

    let Command::ClaimLightningAddressTransfer {
        username,
        description,
        from_pubkey,
        from_signature,
        from_domain,
        from_timestamp,
    } = parse_ok(
        "claim-lightning-address-transfer alice --from-pubkey 02aa --from-signature 3044... \
         --from-domain lnurl.example.com --from-timestamp 1752000000",
    )
    else {
        panic!("expected ClaimLightningAddressTransfer");
    };
    assert_eq!(username, "alice");
    assert!(description.is_none());
    assert_eq!(from_pubkey, "02aa");
    assert_eq!(from_signature, "3044...");
    assert_eq!(from_domain, "lnurl.example.com");
    assert_eq!(from_timestamp, 1_752_000_000);

    // Every part of the authorization is required: the domain and the timestamp
    // are covered by the signature, so a claim missing either cannot verify.
    parse_err("claim-lightning-address-transfer alice --from-pubkey 02aa");
    parse_err(
        "claim-lightning-address-transfer alice --from-pubkey 02aa --from-signature 3044... \
         --from-domain lnurl.example.com",
    );
}

#[test]
fn fiat() {
    assert!(matches!(
        parse_ok("list-fiat-currencies"),
        Command::ListFiatCurrencies
    ));
    assert!(matches!(
        parse_ok("list-fiat-rates"),
        Command::ListFiatRates
    ));
}

#[test]
fn recommended_fees() {
    assert!(matches!(
        parse_ok("recommended-fees"),
        Command::RecommendedFees
    ));
}

#[test]
fn get_tokens_metadata() {
    let Command::GetTokensMetadata { token_identifiers } = parse_ok("get-tokens-metadata t1 t2")
    else {
        panic!("expected GetTokensMetadata");
    };
    assert_eq!(token_identifiers, vec!["t1", "t2"]);
}

#[test]
fn fetch_conversion_limits() {
    let Command::FetchConversionLimits {
        from_bitcoin,
        token_identifier,
    } = parse_ok("fetch-conversion-limits -f tok1")
    else {
        panic!("expected FetchConversionLimits");
    };
    assert!(from_bitcoin);
    assert_eq!(token_identifier, "tok1");

    let Command::FetchConversionLimits { from_bitcoin, .. } =
        parse_ok("fetch-conversion-limits tok1")
    else {
        panic!("expected FetchConversionLimits");
    };
    assert!(!from_bitcoin);
}

#[test]
fn user_settings() {
    assert!(matches!(
        parse_ok("get-user-settings"),
        Command::GetUserSettings
    ));
    let Command::SetUserSettings {
        spark_private_mode_enabled,
        master_key,
        clear_master_key,
    } = parse_ok("set-user-settings -p true")
    else {
        panic!("expected SetUserSettings");
    };
    assert_eq!(spark_private_mode_enabled, Some(true));
    assert_eq!(master_key, None);
    assert!(!clear_master_key);

    let Command::SetUserSettings {
        master_key,
        clear_master_key,
        ..
    } = parse_ok("set-user-settings -m 02a1b2")
    else {
        panic!("expected SetUserSettings");
    };
    assert_eq!(master_key.as_deref(), Some("02a1b2"));
    assert!(!clear_master_key);

    let Command::SetUserSettings {
        master_key,
        clear_master_key,
        ..
    } = parse_ok("set-user-settings --clear-master-key")
    else {
        panic!("expected SetUserSettings");
    };
    assert_eq!(master_key, None);
    assert!(clear_master_key);

    parse_err("set-user-settings -m 02a1b2 --clear-master-key");
}

#[test]
fn get_spark_status() {
    assert!(matches!(
        parse_ok("get-spark-status"),
        Command::GetSparkStatus
    ));
}

#[test]
fn issuer_subcommands() {
    assert!(matches!(
        parse_ok("issuer token-balance"),
        Command::Issuer(IssuerCommand::TokenBalance)
    ));
    assert!(matches!(
        parse_ok("issuer token-metadata"),
        Command::Issuer(IssuerCommand::TokenMetadata)
    ));

    let Command::Issuer(IssuerCommand::CreateToken {
        name,
        ticker,
        decimals,
        is_freezable,
        max_supply,
        extra_metadata,
    }) = parse_ok("issuer create-token MyToken MTK 6 -f 1000000")
    else {
        panic!("expected CreateToken");
    };
    assert_eq!(name, "MyToken");
    assert_eq!(ticker, "MTK");
    assert_eq!(decimals, 6);
    assert!(is_freezable);
    assert_eq!(max_supply, 1_000_000);
    assert_eq!(extra_metadata, None);

    let Command::Issuer(IssuerCommand::CreateToken { extra_metadata, .. }) =
        parse_ok(r#"issuer create-token MyToken MTK 6 1000000 -e '{"icon":"x"}'"#)
    else {
        panic!("expected CreateToken");
    };
    assert_eq!(extra_metadata.as_deref(), Some(r#"{"icon":"x"}"#));

    assert!(matches!(
        parse_ok("issuer mint-token 500"),
        Command::Issuer(IssuerCommand::MintToken { amount: 500 })
    ));
    assert!(matches!(
        parse_ok("issuer burn-token 100"),
        Command::Issuer(IssuerCommand::BurnToken { amount: 100 })
    ));
    assert!(matches!(
        parse_ok("issuer freeze-token addr1"),
        Command::Issuer(IssuerCommand::FreezeToken { .. })
    ));
    assert!(matches!(
        parse_ok("issuer unfreeze-token addr1"),
        Command::Issuer(IssuerCommand::UnfreezeToken { .. })
    ));

    parse_err("issuer");
    parse_err("issuer unknown-sub");
}

#[test]
fn contacts_subcommands() {
    let Command::Contacts(ContactCommand::Add {
        name,
        payment_identifier,
    }) = parse_ok("contacts add Alice alice@domain.com")
    else {
        panic!("expected Contacts Add");
    };
    assert_eq!(name, "Alice");
    assert_eq!(payment_identifier, "alice@domain.com");

    assert!(matches!(
        parse_ok("contacts update id1 Bob bob@domain.com"),
        Command::Contacts(ContactCommand::Update { .. })
    ));
    assert!(matches!(
        parse_ok("contacts delete id1"),
        Command::Contacts(ContactCommand::Delete { .. })
    ));
    assert!(matches!(
        parse_ok("contacts list"),
        Command::Contacts(ContactCommand::List {
            offset: None,
            limit: None
        })
    ));
    assert!(matches!(
        parse_ok("contacts list 5 20"),
        Command::Contacts(ContactCommand::List {
            offset: Some(5),
            limit: Some(20)
        })
    ));
}

#[test]
fn webhooks_subcommands() {
    let Command::Webhooks(WebhookCommand::Register {
        url,
        secret,
        events,
    }) = parse_ok("webhooks register https://hook.example s3cret lightning-receive static-deposit")
    else {
        panic!("expected Webhooks Register");
    };
    assert_eq!(url, "https://hook.example");
    assert_eq!(secret, "s3cret");
    assert!(matches!(
        events.as_slice(),
        [
            WebhookEventTypeArg::LightningReceive,
            WebhookEventTypeArg::StaticDeposit
        ]
    ));

    assert!(matches!(
        parse_ok("webhooks unregister wh1"),
        Command::Webhooks(WebhookCommand::Unregister { .. })
    ));
    assert!(matches!(
        parse_ok("webhooks list"),
        Command::Webhooks(WebhookCommand::List)
    ));

    parse_err("webhooks register https://hook.example s3cret");
    parse_err("webhooks register https://hook.example s3cret not-an-event");
}

#[test]
fn stable_balance_subcommands() {
    assert!(matches!(
        parse_ok("stable-balance get"),
        Command::StableBalance(StableBalanceCommand::Get)
    ));
    let Command::StableBalance(StableBalanceCommand::Set { label }) =
        parse_ok("stable-balance set USDB")
    else {
        panic!("expected StableBalance Set");
    };
    assert_eq!(label, "USDB");
    assert!(matches!(
        parse_ok("stable-balance unset"),
        Command::StableBalance(StableBalanceCommand::Unset)
    ));
}

#[test]
fn advanced_recover_funds() {
    let Command::Advanced(AdvancedCommand::RecoverFunds {
        fee_rate,
        funding_kind,
        funding_strategy,
        destination,
        all,
        leaf_ids,
        output_file,
    }) = parse_ok("advanced recover-funds --fee-rate 5 --destination bcrt1qdest")
    else {
        panic!("expected Advanced RecoverFunds");
    };
    assert_eq!(fee_rate, 5);
    assert!(matches!(funding_kind, FundingKindArg::P2tr));
    assert!(matches!(funding_strategy, FundingStrategyArg::PerBranch));
    assert_eq!(destination, "bcrt1qdest");
    assert!(!all);
    assert!(leaf_ids.is_empty());
    assert!(output_file.is_none());

    let Command::Advanced(AdvancedCommand::RecoverFunds { all, .. }) =
        parse_ok("advanced recover-funds --fee-rate 5 --destination bcrt1qdest --all")
    else {
        panic!("expected Advanced RecoverFunds");
    };
    assert!(all);

    let Command::Advanced(AdvancedCommand::RecoverFunds {
        funding_kind,
        leaf_ids,
        output_file,
        ..
    }) = parse_ok(
        "advanced recover-funds --fee-rate 1 --destination bcrt1qdest \
         --funding-kind p2wpkh --leaf leaf-1 --leaf leaf-2 --output-file recovery.json",
    )
    else {
        panic!("expected Advanced RecoverFunds");
    };
    assert!(matches!(funding_kind, FundingKindArg::P2wpkh));
    assert_eq!(leaf_ids, ["leaf-1", "leaf-2"]);
    assert_eq!(output_file.as_deref(), Some(Path::new("recovery.json")));

    let Command::Advanced(AdvancedCommand::RecoverFunds {
        funding_strategy, ..
    }) = parse_ok(
        "advanced recover-funds --fee-rate 5 --destination bcrt1qdest \
         --funding-strategy per-node",
    )
    else {
        panic!("expected Advanced RecoverFunds");
    };
    assert!(matches!(funding_strategy, FundingStrategyArg::PerNode));

    parse_err("advanced recover-funds --destination bcrt1qdest");
    parse_err("advanced recover-funds --fee-rate 5");
    parse_err(
        "advanced recover-funds --fee-rate 5 --destination bcrt1qdest --funding-strategy per-leaf",
    );
    parse_err("advanced recover-funds --fee-rate 5 --destination bcrt1qdest --funding-kind p2sh");
    parse_err("advanced recover-funds --fee-rate 5 --destination bcrt1qdest --all --leaf leaf-1");
}

#[test]
fn advanced_check_recover_funds() {
    let Command::Advanced(AdvancedCommand::CheckRecoverFunds {
        input_file,
        output_file,
    }) = parse_ok("advanced check-recover-funds --input-file recovery.json")
    else {
        panic!("expected Advanced CheckRecoverFunds");
    };
    assert_eq!(input_file, Path::new("recovery.json"));
    assert!(output_file.is_none());

    let Command::Advanced(AdvancedCommand::CheckRecoverFunds { output_file, .. }) = parse_ok(
        "advanced check-recover-funds --input-file recovery.json --output-file checked.json",
    ) else {
        panic!("expected Advanced CheckRecoverFunds");
    };
    assert_eq!(output_file.as_deref(), Some(Path::new("checked.json")));

    parse_err("advanced check-recover-funds");
}

#[test]
fn advanced_exit_state_files() {
    let Command::Advanced(AdvancedCommand::ExportUnilateralExitState { output_file }) =
        parse_ok("advanced export-unilateral-exit-state --output-file state.json")
    else {
        panic!("expected Advanced ExportUnilateralExitState");
    };
    assert_eq!(output_file, Path::new("state.json"));

    let Command::Advanced(AdvancedCommand::ImportUnilateralExitState { input_file }) =
        parse_ok("advanced import-unilateral-exit-state --input-file state.json")
    else {
        panic!("expected Advanced ImportUnilateralExitState");
    };
    assert_eq!(input_file, Path::new("state.json"));

    parse_err("advanced export-unilateral-exit-state");
    parse_err("advanced import-unilateral-exit-state");
}

#[test]
fn unknown_command() {
    let err = parse_err("definitely-not-a-command");
    assert!(
        err.contains("unrecognized subcommand"),
        "unexpected error: {err}"
    );
}

#[test]
fn token_allowance_commands() {
    let Command::TokenAllowances(TokenAllowanceCommand::Create {
        spender_address,
        token_identifier,
        expiry_time,
        max_per_payment,
        max_total,
        allowed_recipients,
    }) = parse_ok(
        "token-allowances create 02aa btkn1x 4102444800 --max-per-payment 5 --max-total 10 \
         -r 03bb -r 03cc",
    )
    else {
        panic!("expected TokenAllowances Create");
    };
    assert_eq!(spender_address, "02aa");
    assert_eq!(token_identifier, "btkn1x");
    assert_eq!(expiry_time, 4_102_444_800);
    assert_eq!(
        TokenAllowanceLimit::from(max_per_payment),
        TokenAllowanceLimit::Amount { amount: 5 }
    );
    assert_eq!(
        TokenAllowanceLimit::from(max_total),
        TokenAllowanceLimit::Amount { amount: 10 }
    );
    assert_eq!(
        allowed_recipients,
        vec!["03bb".to_string(), "03cc".to_string()]
    );

    let Command::TokenAllowances(TokenAllowanceCommand::Create {
        max_per_payment,
        max_total,
        allowed_recipients,
        ..
    }) = parse_ok(
        "token-allowances create 02aa btkn1x 4102444800 --max-per-payment 5 \
         --max-total unlimited",
    )
    else {
        panic!("expected TokenAllowances Create");
    };
    assert_eq!(
        TokenAllowanceLimit::from(max_per_payment),
        TokenAllowanceLimit::Amount { amount: 5 }
    );
    assert_eq!(
        TokenAllowanceLimit::from(max_total),
        TokenAllowanceLimit::Unlimited
    );
    assert!(allowed_recipients.is_empty());
    parse_err("token-allowances create 02aa btkn1x 4102444800 --max-per-payment 5");
    parse_err("token-allowances create 02aa btkn1x 4102444800 --max-total unlimited");
    parse_err(
        "token-allowances create 02aa btkn1x 4102444800 --max-per-payment five \
         --max-total unlimited",
    );

    assert!(matches!(
        parse_ok("token-allowances revoke some-id"),
        Command::TokenAllowances(TokenAllowanceCommand::Revoke { allowance_id })
            if allowance_id == "some-id"
    ));
    assert!(matches!(
        parse_ok("token-allowances list spender --include-inactive true"),
        Command::TokenAllowances(TokenAllowanceCommand::List {
            role: TokenAllowanceRole::Spender,
            include_inactive: Some(true),
            ..
        })
    ));
    assert!(matches!(
        parse_ok("token-allowances list"),
        Command::TokenAllowances(TokenAllowanceCommand::List {
            role: TokenAllowanceRole::Owner,
            ..
        })
    ));

    let Command::PullPayment { receivers, .. } =
        parse_ok("pull-payment 02aa btkn1x -r 100 -r 03bb:50")
    else {
        panic!("expected PullPayment");
    };
    assert_eq!(receivers.len(), 2);
    parse_err("pull-payment 02aa btkn1x");
}

#[test]
fn bridging_create() {
    let Command::Bridging(BridgingCommand::Create {
        recipient,
        amount,
        refund_address,
        fees_included,
        max_slippage_bps,
    }) = parse_ok(
        "bridging create spark1abc --amount 1000000 --refund-address 0xabc --fees-included \
         --max-slippage-bps 50",
    )
    else {
        panic!("expected bridging create");
    };
    assert_eq!(recipient, "spark1abc");
    assert_eq!(amount, Some(1_000_000));
    assert_eq!(refund_address.as_deref(), Some("0xabc"));
    assert!(fees_included);
    assert_eq!(max_slippage_bps, Some(50));

    let Command::Bridging(BridgingCommand::Create {
        refund_address,
        fees_included,
        ..
    }) = parse_ok("bridging create 0xabc --amount 1")
    else {
        panic!("expected bridging create");
    };
    assert_eq!(refund_address, None);
    assert!(!fees_included);

    // Without an amount, the route's requested amount is paid.
    let Command::Bridging(BridgingCommand::Create { amount, .. }) =
        parse_ok("bridging create spark1abc")
    else {
        panic!("expected bridging create");
    };
    assert_eq!(amount, None);
}

#[test]
fn bridging_status() {
    let Command::Bridging(BridgingCommand::Status {
        bridge_id,
        status_token,
    }) = parse_ok("bridging status q_1 --status-token rt_1")
    else {
        panic!("expected bridging status");
    };
    assert_eq!(bridge_id, "q_1");
    assert_eq!(status_token.as_deref(), Some("rt_1"));
}

#[test]
fn bridging_sell_usdc() {
    let Command::Bridging(BridgingCommand::SellUsdc {
        chain,
        redirect_url,
        amount,
        refund_address,
        fiat_currency,
    }) = parse_ok(
        "bridging sell-usdc base --redirect-url https://x.com --amount 25000000 \
         --refund-address 0xabc --fiat-currency eur",
    )
    else {
        panic!("expected bridging sell-usdc");
    };
    assert_eq!(chain, "base");
    assert_eq!(redirect_url, "https://x.com");
    assert_eq!(amount, Some(25_000_000));
    assert_eq!(refund_address.as_deref(), Some("0xabc"));
    assert_eq!(fiat_currency.as_deref(), Some("eur"));

    let Command::Bridging(BridgingCommand::SellUsdc {
        amount,
        refund_address,
        fiat_currency,
        ..
    }) = parse_ok("bridging sell-usdc solana --redirect-url https://x.com")
    else {
        panic!("expected bridging sell-usdc");
    };
    assert_eq!(amount, None);
    assert_eq!(refund_address, None);
    assert_eq!(fiat_currency, None);

    assert!(parse_err("bridging sell-usdc base").contains("--redirect-url"));
}
