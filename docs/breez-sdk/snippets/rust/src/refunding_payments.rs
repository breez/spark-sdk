use anyhow::Result;
use breez_sdk_spark::*;
use log::info;

async fn list_unclaimed_deposits(sdk: &BreezSdk) -> Result<()> {
    // ANCHOR: list-unclaimed-deposits
    let request = ListUnclaimedDepositsRequest {};
    let response = sdk.list_unclaimed_deposits(request).await?;

    for deposit in response.deposits {
        info!("Unclaimed deposit: {}:{}", deposit.txid, deposit.vout);
        info!("Amount: {} sats", deposit.amount_sats);

        if let Some(claim_error) = &deposit.claim_error {
            match claim_error {
                DepositClaimError::MaxDepositClaimFeeExceeded {
                    max_fee_sats,
                    required_fee_sats,
                    ..
                } => {
                    let max_fee =
                        max_fee_sats.map_or("none".to_string(), |sats| format!("{sats} sats"));
                    info!(
                        "Max claim fee exceeded. Max: {max_fee}, Required: {required_fee_sats} sats"
                    );
                }
                DepositClaimError::MissingUtxo { .. } => {
                    info!("UTXO not found when claiming deposit");
                }
                DepositClaimError::DepositTooSmall { .. } => {
                    info!("Deposit too small to claim");
                }
                DepositClaimError::Generic { message } => {
                    info!("Claim failed: {}", message);
                }
            }
        }
    }
    // ANCHOR_END: list-unclaimed-deposits
    Ok(())
}

async fn list_pending_deposits(sdk: &BreezSdk) -> Result<()> {
    // ANCHOR: list-pending-deposits
    let request = ListUnclaimedDepositsRequest {};
    let response = sdk.list_unclaimed_deposits(request).await?;

    let pending_deposits: Vec<&DepositInfo> =
        response.deposits.iter().filter(|d| !d.is_mature).collect();

    for deposit in pending_deposits {
        info!("Pending deposit: {}:{}", deposit.txid, deposit.vout);
        info!("Amount: {} sats", deposit.amount_sats);
    }
    // ANCHOR_END: list-pending-deposits
    Ok(())
}

async fn handle_fee_exceeded(sdk: &BreezSdk, deposit: &DepositInfo) -> Result<()> {
    // ANCHOR: handle-fee-exceeded
    if let Some(DepositClaimError::MaxDepositClaimFeeExceeded {
        required_fee_sats, ..
    }) = &deposit.claim_error
    {
        // Show UI to user with the required fee and get approval
        let user_approved = true; // Replace with actual user approval logic

        if user_approved {
            let request = ClaimDepositRequest {
                txid: deposit.txid.clone(),
                vout: deposit.vout,
                max_fee: Some(MaxFee {
                    onchain: MaxOnchainFee::Fixed {
                        amount: *required_fee_sats,
                    },
                    proportional_ppm: None,
                    fixed_sats: None,
                }),
            };
            sdk.claim_deposit(request).await?;
        }
    }
    // ANCHOR_END: handle-fee-exceeded
    Ok(())
}

async fn fetch_claim_deposit_quote(sdk: &BreezSdk, deposit: &DepositInfo) -> Result<()> {
    // ANCHOR: fetch-claim-deposit-quote
    let quote = sdk
        .fetch_claim_deposit_quote(FetchClaimDepositQuoteRequest {
            txid: deposit.txid.clone(),
            vout: deposit.vout,
        })
        .await?;

    // The standard claim, and how many blocks away it is.
    let blocks_to_wait = quote
        .mature
        .confirmations_required
        .saturating_sub(quote.confirmations);
    info!(
        "Wait {} blocks and pay {} sats",
        blocks_to_wait, quote.mature.fee_sats
    );

    // An instant or expedited claim, when the provider offers one.
    if let Some(instant) = &quote.instant {
        let blocks_to_wait = instant
            .confirmations_required
            .saturating_sub(quote.confirmations);
        info!(
            "Or wait {} blocks and pay {} sats",
            blocks_to_wait, instant.fee_sats
        );
    }
    // ANCHOR_END: fetch-claim-deposit-quote
    Ok(())
}

async fn refund_deposit(sdk: &BreezSdk) -> Result<()> {
    // ANCHOR: refund-deposit
    let txid = "your_deposit_txid".to_string();
    let vout = 0;
    let destination_address = "bc1qexample...".to_string(); // Your Bitcoin address

    // Set the fee for the refund transaction using the half-hour feerate
    let recommended_fees = sdk.recommended_fees().await?;
    let fee = Fee::Rate {
        sat_per_vbyte: recommended_fees.half_hour_fee,
    };
    // or using a fixed amount
    //let fee = Fee::Fixed { amount: 500 };
    //

    let request = RefundDepositRequest {
        txid,
        vout,
        destination_address,
        fee,
    };

    let response = sdk.refund_deposit(request).await?;
    info!("Refund transaction created:");
    info!("Transaction ID: {}", response.tx_id);
    info!("Transaction hex: {}", response.tx_hex);
    // ANCHOR_END: refund-deposit
    Ok(())
}

async fn set_max_fee_to_recommended_fees() -> Result<()> {
    // ANCHOR: set-max-fee-to-recommended-fees
    // Create the default config
    let mut config = default_config(Network::Mainnet);
    config.api_key = Some("<breez api key>".to_string());

    // Set the maximum fee to the fastest network recommended fee at the time of claim
    // with a leeway of 1 sats/vbyte, plus 0.1% of the deposit amount
    config.max_deposit_claim_fee = Some(MaxFee {
        onchain: MaxOnchainFee::NetworkRecommended {
            leeway_sat_per_vbyte: 1,
        },
        proportional_ppm: Some(1_000),
        fixed_sats: None,
    });
    // ANCHOR_END: set-max-fee-to-recommended-fees
    info!("Config: {:?}", config);
    Ok(())
}

async fn custom_claim_logic(sdk: &BreezSdk, deposit: &DepositInfo) -> Result<()> {
    // ANCHOR: custom-claim-logic
    if let Some(DepositClaimError::MaxDepositClaimFeeExceeded {
        required_fee_sats, ..
    }) = &deposit.claim_error
    {
        // Accept up to 1% of the deposit amount, but never more than 5,000 sats
        let max_fee_sats = (deposit.amount_sats / 100).min(5_000);
        if *required_fee_sats <= max_fee_sats {
            let request = ClaimDepositRequest {
                txid: deposit.txid.clone(),
                vout: deposit.vout,
                max_fee: Some(MaxFee {
                    onchain: MaxOnchainFee::Fixed {
                        amount: *required_fee_sats,
                    },
                    proportional_ppm: None,
                    fixed_sats: None,
                }),
            };
            sdk.claim_deposit(request).await?;
        }
    }
    // ANCHOR_END: custom-claim-logic
    Ok(())
}

async fn recommended_fees(sdk: &BreezSdk) -> Result<()> {
    // ANCHOR: recommended-fees
    let response = sdk.recommended_fees().await?;
    info!("Fastest fee: {} sats/vByte", response.fastest_fee);
    info!("Half-hour fee: {} sats/vByte", response.half_hour_fee);
    info!("Hour fee: {} sats/vByte", response.hour_fee);
    info!("Economy fee: {} sats/vByte", response.economy_fee);
    info!("Minimum fee: {} sats/vByte", response.minimum_fee);
    // ANCHOR_END: recommended-fees
    Ok(())
}
