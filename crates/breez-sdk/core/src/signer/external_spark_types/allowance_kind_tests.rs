use super::ExternalTokenTransactionKind;

#[test]
fn allowance_kinds_map_to_external_kinds() {
    assert!(matches!(
        ExternalTokenTransactionKind::from_kind(
            &spark_wallet::TokenTransactionKind::AllowanceGrant
        ),
        ExternalTokenTransactionKind::AllowanceGrant
    ));
    assert!(matches!(
        ExternalTokenTransactionKind::from_kind(
            &spark_wallet::TokenTransactionKind::AllowanceRevoke
        ),
        ExternalTokenTransactionKind::AllowanceRevoke
    ));
    assert!(matches!(
        ExternalTokenTransactionKind::from_kind(
            &spark_wallet::TokenTransactionKind::AllowanceSpend
        ),
        ExternalTokenTransactionKind::AllowanceSpend
    ));
}
