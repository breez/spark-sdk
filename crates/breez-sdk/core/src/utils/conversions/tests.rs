use super::*;
use crate::{
    AmountAdjustmentReason, PaymentType, SparkHtlcDetails, SparkHtlcStatus,
    models::{PaymentMethod, PaymentStatus, PaymentTokenMetadata, TokenTransactionType},
};

fn test_token_metadata() -> PaymentTokenMetadata {
    PaymentTokenMetadata {
        identifier: "token123".to_string(),
        issuer_public_key: "02abcdef".to_string(),
        name: "USD Balance".to_string(),
        ticker: "USDB".to_string(),
        decimals: 6,
        max_supply: 21_000_000,
        is_freezable: false,
    }
}

fn amm_info(status: ConversionStatus, fee: u128) -> ConversionInfo {
    ConversionInfo::Amm {
        pool_id: "pool_1".to_string(),
        conversion_id: "conv_1".to_string(),
        status,
        fee: Some(fee),
        purpose: None,
        amount_adjustment: None,
        degradation: None,
    }
}

fn amm_info_with_adjustment(adjustment: AmountAdjustmentReason) -> ConversionInfo {
    ConversionInfo::Amm {
        pool_id: "pool_1".to_string(),
        conversion_id: "conv_1".to_string(),
        status: ConversionStatus::Completed,
        fee: Some(10),
        purpose: None,
        amount_adjustment: Some(adjustment),
        degradation: None,
    }
}

fn test_htlc_details() -> SparkHtlcDetails {
    SparkHtlcDetails {
        payment_hash: "hash123".to_string(),
        preimage: None,
        expiry_time: 0,
        status: SparkHtlcStatus::PreimageShared,
    }
}

fn token_payment(
    id: &str,
    ptype: PaymentType,
    amount: u128,
    fees: u128,
    info: ConversionInfo,
) -> Payment {
    Payment {
        id: id.to_string(),
        payment_type: ptype,
        status: PaymentStatus::Completed,
        amount,
        fees,
        timestamp: 1000,
        method: PaymentMethod::Token,
        details: Some(PaymentDetails::Token {
            metadata: test_token_metadata(),
            tx_hash: "tx_1".to_string(),
            tx_type: TokenTransactionType::Transfer,
            invoice_details: None,
            conversion_info: Some(info),
        }),
        conversion_details: None,
    }
}

fn spark_payment(
    id: &str,
    ptype: PaymentType,
    amount: u128,
    fees: u128,
    info: ConversionInfo,
) -> Payment {
    Payment {
        id: id.to_string(),
        payment_type: ptype,
        status: PaymentStatus::Completed,
        amount,
        fees,
        timestamp: 1000,
        method: PaymentMethod::Spark,
        details: Some(PaymentDetails::Spark {
            invoice_details: None,
            htlc_details: None,
            conversion_info: Some(info),
        }),
        conversion_details: None,
    }
}

fn lightning_payment_with_info(
    id: &str,
    amount: u128,
    fees: u128,
    info: ConversionInfo,
) -> Payment {
    Payment {
        id: id.to_string(),
        payment_type: PaymentType::Send,
        status: PaymentStatus::Completed,
        amount,
        fees,
        timestamp: 1000,
        method: PaymentMethod::Lightning,
        details: Some(PaymentDetails::Lightning {
            description: None,
            invoice: "lnbc1000n1p".to_string(),
            destination_pubkey: "02abc".to_string(),
            htlc_details: test_htlc_details(),
            lnurl_pay_info: None,
            lnurl_withdraw_info: None,
            lnurl_receive_metadata: None,
            conversion_info: Some(info),
        }),
        conversion_details: None,
    }
}

fn orchestra_info(status: ConversionStatus) -> ConversionInfo {
    ConversionInfo::Orchestra {
        order_id: "ord_1".to_string(),
        quote_id: "q_1".to_string(),
        chain: "base".to_string(),
        chain_id: Some("8453".to_string()),
        asset: "USDC".to_string(),
        recipient_address: "0x1234".to_string(),
        asset_amount_in: Some(100_000_000),
        estimated_out: 99_500_000,
        delivered_amount: None,
        external_tx_hash: None,
        refund_tx_hash: None,
        status,
        fee_amount: Some(500_000),
        service_fee_amount: Some(500),
        service_fee_asset: Some("USDC".to_string()),
        service_fee_asset_decimals: Some(6),
        read_token: None,
        asset_decimals: 6,
        asset_contract: Some("0xA0b86991c6218b36c1d19D4a2e9Eb0cE3606eB48".to_string()),
    }
}

fn boltz_info(delivered: Option<u128>, status: ConversionStatus) -> ConversionInfo {
    ConversionInfo::Boltz {
        swap_id: "swap_1".to_string(),
        chain: "solana".to_string(),
        chain_id: None,
        asset: "USDT".to_string(),
        recipient_address: "So1ana".to_string(),
        invoice: "lnbc1000n1p".to_string(),
        invoice_amount_sats: 100_000,
        asset_amount_in: Some(1_500_000),
        estimated_out: 1_450_000,
        delivered_amount: delivered,
        bridge_ref: None,
        status,
        fee_amount: Some(50_000),
        service_fee_amount: Some(1_500),
        service_fee_asset: None,
        max_slippage_bps: 100,
        quote_degraded: false,
        asset_decimals: 6,
        asset_contract: Some("Es9vMFrzaCERmJfrF4H2FYD4KCoNkY11McCe8BenwNYB".to_string()),
    }
}

// --- build_amm_conversion tests ---

#[test]
fn amm_token_to_btc() {
    let send = token_payment(
        "s1",
        PaymentType::Send,
        1_500_000,
        10,
        amm_info(ConversionStatus::Completed, 21),
    );
    let recv = spark_payment(
        "r1",
        PaymentType::Receive,
        1_500,
        0,
        amm_info(ConversionStatus::Completed, 0),
    );

    let conv = build_amm_conversion(&send, &recv).unwrap();
    assert_eq!(conv.provider, ConversionProvider::Amm);
    assert_eq!(conv.from.chain, ConversionChain::Spark);
    assert_eq!(conv.from.asset.ticker, "USDB");
    assert_eq!(
        conv.from.asset.identifier,
        Some("token123".to_string()),
        "Token side should carry the Spark token identifier"
    );
    assert_eq!(conv.from.amount, 1_500_000);
    assert_eq!(conv.from.fee, 31);
    assert_eq!(conv.from.asset.decimals, 6);
    assert_eq!(conv.to.chain, ConversionChain::Spark);
    assert_eq!(conv.to.asset.ticker, "BTC");
    assert_eq!(
        conv.to.asset.identifier, None,
        "BTC/sats side should have no identifier"
    );
    assert_eq!(conv.to.amount, 1_500);
    assert_eq!(conv.to.fee, 0);
    assert_eq!(conv.to.asset.decimals, 0);
    assert!(conv.amount_adjustment.is_none());
}

#[test]
fn amm_btc_to_token() {
    let send = spark_payment(
        "s1",
        PaymentType::Send,
        1_500,
        5,
        amm_info(ConversionStatus::Completed, 0),
    );
    let recv = token_payment(
        "r1",
        PaymentType::Receive,
        1_500_000,
        0,
        amm_info(ConversionStatus::Completed, 21),
    );

    let conv = build_amm_conversion(&send, &recv).unwrap();
    assert_eq!(conv.from.chain, ConversionChain::Spark);
    assert_eq!(conv.from.asset.ticker, "BTC");
    assert_eq!(conv.from.amount, 1_500);
    assert_eq!(conv.from.fee, 5);
    assert_eq!(conv.from.asset.decimals, 0);
    assert_eq!(conv.to.chain, ConversionChain::Spark);
    assert_eq!(conv.to.asset.ticker, "USDB");
    assert_eq!(conv.to.amount, 1_500_000);
    assert_eq!(conv.to.asset.decimals, 6);
}

#[test]
fn amm_with_amount_adjustment() {
    let send = token_payment(
        "s1",
        PaymentType::Send,
        1_500_000,
        0,
        amm_info_with_adjustment(AmountAdjustmentReason::FlooredToMinLimit),
    );
    let recv = spark_payment(
        "r1",
        PaymentType::Receive,
        1_500,
        0,
        amm_info(ConversionStatus::Completed, 0),
    );

    let conv = build_amm_conversion(&send, &recv).unwrap();
    assert_eq!(
        conv.amount_adjustment,
        Some(AmountAdjustmentReason::FlooredToMinLimit)
    );
}

#[test]
fn amm_fees_combined() {
    let send = token_payment(
        "s1",
        PaymentType::Send,
        1_000_000,
        10,
        amm_info(ConversionStatus::Completed, 21),
    );
    let recv = spark_payment(
        "r1",
        PaymentType::Receive,
        1_000,
        5,
        amm_info(ConversionStatus::Completed, 0),
    );

    let conv = build_amm_conversion(&send, &recv).unwrap();
    assert_eq!(conv.from.fee, 31);
    assert_eq!(conv.to.fee, 5);
}

// --- build_crosschain_conversion tests ---

#[test]
fn orchestra_from_spark() {
    let info = orchestra_info(ConversionStatus::Pending);
    let payment = spark_payment("p1", PaymentType::Send, 100_000, 0, info.clone());

    let conv = build_crosschain_conversion(&info, &payment).unwrap();
    assert_eq!(conv.provider, ConversionProvider::Orchestra);
    assert_eq!(conv.status, ConversionStatus::Pending);
    assert_eq!(conv.from.chain, ConversionChain::Spark);
    assert_eq!(conv.from.asset.ticker, "BTC");
    assert_eq!(conv.from.amount, 100_000);
    assert_eq!(conv.from.fee, 0);
    assert_eq!(
        conv.to.chain,
        ConversionChain::External {
            name: "base".to_string(),
            chain_id: Some("8453".to_string()),
        }
    );
    assert_eq!(conv.to.asset.ticker, "USDC");
    assert_eq!(
        conv.to.asset.identifier,
        Some("0xA0b86991c6218b36c1d19D4a2e9Eb0cE3606eB48".to_string()),
        "Cross-chain destination should carry the contract address as identifier"
    );
    assert_eq!(conv.to.amount, 99_500_000);
    // `to.fee` reflects the full user-visible fee in dest units
    // (= `ConversionInfo::Orchestra.fee_amount`). The provider-only
    // spread is exposed separately as `service_fee_amount`.
    assert_eq!(conv.to.fee, 500_000);
    assert_eq!(conv.to.asset.decimals, 6);
}

#[test]
fn orchestra_to_spark_on_receive() {
    // Receive: external (USDC on base) → Spark (BTC sats).
    // The payment row sits on the Spark side; its amount is what
    // landed (= delivered_amount). The external side carries the
    // source-asset deposit (asset_amount_in) and the fee.
    let info = orchestra_info(ConversionStatus::Completed);
    let mut payment = spark_payment("p1", PaymentType::Receive, 1_542, 0, info.clone());
    // Patch payment.amount to delivered_amount for realism.
    payment.amount = 1_542;
    let info = if let ConversionInfo::Orchestra { .. } = &info {
        ConversionInfo::Orchestra {
            order_id: "ord_1".to_string(),
            quote_id: "q_1".to_string(),
            chain: "base".to_string(),
            chain_id: Some("8453".to_string()),
            asset: "USDC".to_string(),
            recipient_address: "0x1234".to_string(),
            asset_amount_in: Some(1_000_000),
            estimated_out: 1_572,
            delivered_amount: Some(1_542),
            external_tx_hash: None,
            refund_tx_hash: None,
            status: ConversionStatus::Completed,
            fee_amount: Some(20_980),
            service_fee_amount: Some(20_980),
            service_fee_asset: Some("USDC".to_string()),
            service_fee_asset_decimals: Some(6),
            read_token: None,
            asset_decimals: 6,
            asset_contract: Some("0x833589fCD6eDb6E08f4c7C32D4f71b54bdA02913".to_string()),
        }
    } else {
        unreachable!()
    };

    let conv = build_crosschain_conversion(&info, &payment).unwrap();
    assert_eq!(conv.provider, ConversionProvider::Orchestra);
    assert_eq!(
        conv.from.chain,
        ConversionChain::External {
            name: "base".to_string(),
            chain_id: Some("8453".to_string()),
        }
    );
    assert_eq!(conv.from.asset.ticker, "USDC");
    assert_eq!(
        conv.from.asset.identifier,
        Some("0x833589fCD6eDb6E08f4c7C32D4f71b54bdA02913".to_string())
    );
    assert_eq!(conv.from.amount, 1_000_000);
    assert_eq!(conv.from.fee, 20_980);
    assert_eq!(conv.to.chain, ConversionChain::Spark);
    assert_eq!(conv.to.asset.ticker, "BTC");
    assert_eq!(conv.to.amount, 1_542);
    assert_eq!(conv.to.fee, 0);
}

#[test]
fn boltz_from_lightning() {
    let info = boltz_info(None, ConversionStatus::Completed);
    let payment = lightning_payment_with_info("p1", 100_000, 3, info.clone());

    let conv = build_crosschain_conversion(&info, &payment).unwrap();
    assert_eq!(conv.provider, ConversionProvider::Boltz);
    assert_eq!(conv.status, ConversionStatus::Completed);
    assert_eq!(conv.from.chain, ConversionChain::Lightning);
    assert_eq!(conv.from.asset.ticker, "BTC");
    assert_eq!(conv.from.amount, 100_000);
    assert_eq!(conv.from.fee, 0);
    assert_eq!(
        conv.to.chain,
        ConversionChain::External {
            name: "solana".to_string(),
            chain_id: None,
        }
    );
    assert_eq!(conv.to.asset.ticker, "USDT");
    assert_eq!(conv.to.amount, 1_450_000);
    assert_eq!(conv.to.fee, 50_000);
}

#[test]
fn boltz_with_delivered_amount() {
    let info = boltz_info(Some(1_440_000), ConversionStatus::Completed);
    let payment = lightning_payment_with_info("p1", 100_000, 3, info.clone());

    let conv = build_crosschain_conversion(&info, &payment).unwrap();
    assert_eq!(conv.to.amount, 1_440_000);
}

#[test]
fn amm_info_returns_none_for_crosschain() {
    let info = amm_info(ConversionStatus::Completed, 0);
    let payment = spark_payment("p1", PaymentType::Send, 1_000, 0, info.clone());

    assert!(build_crosschain_conversion(&info, &payment).is_none());
}

// --- build_conversions ordering tests ---
