use breez_sdk_spark::{
    CooperativeRecoveryError, CooperativeRecoveryFailure, RecoverFundsLeaf, RecoveryMethod,
    RecoveryTransaction, RecoveryTxKind,
};

use super::*;

fn transaction(
    kind: RecoveryTxKind,
    node_id: Option<&str>,
    txid: &str,
    cpfp: Option<&str>,
    status: ExitTransactionStatus,
) -> RecoveryTransaction {
    RecoveryTransaction {
        kind,
        node_id: node_id.map(ToString::to_string),
        txid: txid.to_string(),
        tx_hex: format!("02{txid}"),
        cpfp_tx_hex: cpfp.map(ToString::to_string),
        csv_timelock_blocks: None,
        depends_on: vec![],
        status,
    }
}

fn failure(leaf_id: &str, error: CooperativeRecoveryError) -> CooperativeRecoveryFailure {
    CooperativeRecoveryFailure {
        leaf_id: leaf_id.to_string(),
        output_txid: "99".to_string(),
        output_vout: 1,
        error,
    }
}

/// One of every kind and status, and each optional field set and unset.
fn sample_transactions() -> Vec<RecoveryTransaction> {
    let mut refund = transaction(
        RecoveryTxKind::Refund,
        Some("leaf-2"),
        "dd",
        Some("0302"),
        ExitTransactionStatus::WaitingForTimelock {
            spendable_at_height: Some(245),
        },
    );
    refund.csv_timelock_blocks = Some(2016);
    refund.depends_on = vec!["cc".to_string()];
    let mut sweep = transaction(
        RecoveryTxKind::Sweep,
        None,
        "ee",
        None,
        ExitTransactionStatus::WaitingForDependencies,
    );
    sweep.depends_on = vec!["dd".to_string()];
    vec![
        transaction(
            RecoveryTxKind::Cooperative,
            Some("leaf-1"),
            "aa",
            None,
            ExitTransactionStatus::Ready,
        ),
        transaction(
            RecoveryTxKind::FanOut,
            None,
            "bb",
            None,
            ExitTransactionStatus::Confirmed {
                block_height: Some(240),
            },
        ),
        transaction(
            RecoveryTxKind::Node,
            Some("node-1"),
            "cc",
            Some("0301"),
            ExitTransactionStatus::Confirmed { block_height: None },
        ),
        refund,
        sweep,
        transaction(
            RecoveryTxKind::Node,
            Some("node-2"),
            "ff",
            Some("0303"),
            ExitTransactionStatus::Unverified,
        ),
        transaction(
            RecoveryTxKind::Refund,
            Some("leaf-3"),
            "gg",
            Some("0304"),
            ExitTransactionStatus::WaitingForTimelock {
                spendable_at_height: None,
            },
        ),
    ]
}

/// Covers both recovery methods, every failure and funding input kind, and
/// the transactions of [`sample_transactions`], so a field that stops
/// round-tripping is caught here.
fn sample_recovery() -> RecoverFundsResponse {
    RecoverFundsResponse {
        recoverable_value_sats: 150_000,
        total_fee_sats: 2_755,
        cooperative_fee_sats: 300,
        cpfp_fee_sats: 900,
        fanout_fee_sats: 400,
        refund_fee_sats: 955,
        sweep_fee_sats: 200,
        leaves: vec![
            RecoverFundsLeaf {
                leaf_id: "leaf-1".to_string(),
                value_sats: 50_000,
                method: RecoveryMethod::Cooperative,
            },
            RecoverFundsLeaf {
                leaf_id: "leaf-2".to_string(),
                value_sats: 100_000,
                method: RecoveryMethod::Unilateral,
            },
        ],
        failed: vec![
            failure(
                "leaf-3",
                CooperativeRecoveryError::ReplacementFeeTooLow {
                    required_fee_sats: 500,
                    required_fee_rate_sat_per_vbyte: 4,
                },
            ),
            failure(
                "leaf-4",
                CooperativeRecoveryError::OperatorsUnavailable {
                    message: "unreachable".to_string(),
                },
            ),
            failure(
                "leaf-5",
                CooperativeRecoveryError::Generic {
                    message: "refused".to_string(),
                },
            ),
        ],
        transactions: sample_transactions(),
        funding_inputs: vec![
            CpfpInput::P2tr {
                txid: "11".to_string(),
                vout: 0,
                value_sats: 5_000,
                pubkey: "02ab".to_string(),
            },
            CpfpInput::P2wpkh {
                txid: "12".to_string(),
                vout: 1,
                value_sats: 6_000,
                pubkey: "03cd".to_string(),
            },
            CpfpInput::Custom {
                txid: "13".to_string(),
                vout: 2,
                value_sats: 7_000,
                script_pubkey_hex: "0020ff".to_string(),
                signed_input_weight: 272,
            },
        ],
        fee_rate_sat_per_vbyte: 2,
        destination: "bcrt1q...".to_string(),
    }
}

/// What `recover-funds` writes is what `check-recover-funds` reads.
#[test]
fn recovery_file_round_trips() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("recovery.json");
    let recovery = sample_recovery();

    write_recovery(&path, &recovery).expect("write");
    let read_back = read_recovery(&path).expect("read");

    assert_eq!(format!("{recovery:?}"), format!("{read_back:?}"));
}

#[test]
fn the_flags_pick_the_selection() {
    assert!(matches!(
        recovery_selection(true, Vec::new()),
        ExitLeafSelection::All
    ));
    assert!(matches!(
        recovery_selection(false, Vec::new()),
        ExitLeafSelection::RecoverableOnly
    ));
    assert!(matches!(
        recovery_selection(false, vec!["leaf-1".to_string()]),
        ExitLeafSelection::Specific { leaf_ids } if leaf_ids == ["leaf-1"]
    ));
}

#[test]
fn a_funding_utxo_parses_per_kind() {
    assert!(matches!(
        parse_cpfp_input("11:0:5000:02ab", FundingKindArg::P2tr).unwrap(),
        CpfpInput::P2tr {
            txid,
            vout: 0,
            value_sats: 5_000,
            pubkey,
        } if txid == "11" && pubkey == "02ab"
    ));
    assert!(matches!(
        parse_cpfp_input("12:1:6000:03cd", FundingKindArg::P2wpkh).unwrap(),
        CpfpInput::P2wpkh {
            txid,
            vout: 1,
            value_sats: 6_000,
            pubkey,
        } if txid == "12" && pubkey == "03cd"
    ));
    assert!(parse_cpfp_input("11:x:6000:03cd", FundingKindArg::P2tr).is_err());
    assert!(parse_cpfp_input("11:0:6000", FundingKindArg::P2tr).is_err());
}
