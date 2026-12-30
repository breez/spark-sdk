use super::*;

#[test]
fn a_swap_answers_with_its_counter_transfer() {
    let user_transfer_id = "01a2bd4a-ff45-7fc0-8d65-95928de5ec32";
    let counter_transfer_id = "01a2bd4b-0850-7e52-9db4-bbedf1183d1a";
    let record = SwapRecord {
        id: "01a2bd4b-0000-7000-8000-000000000000".to_string(),
        user_identity_public_key: vec![2; 33],
        user_transfer_id: user_transfer_id.parse::<TransferId>().unwrap(),
        counter_transfer_id: counter_transfer_id.parse::<TransferId>().unwrap(),
        total_amount_sats: 5000,
        target_amount_sats: 4900,
        fee_sats: 100,
    };

    let transfer = swap_transfer_to_type(&record, BitcoinNetwork::Regtest);

    let spark_id = |transfer: &Transfer| transfer.spark_id.unwrap().to_string();
    assert_eq!(spark_id(&transfer), user_transfer_id);
    assert_eq!(transfer.total_amount.original_value.0, 5000);
    let Some(UserRequest::LeavesSwapRequest(request)) = transfer.user_request.map(|r| *r) else {
        panic!("not a swap request");
    };
    let inbound = request.inbound_transfer.unwrap();
    assert_eq!(spark_id(&inbound), counter_transfer_id);
    assert_eq!(inbound.total_amount.original_value.0, 4900);
    let outbound = request.outbound_transfer.unwrap();
    assert_eq!(spark_id(&outbound), user_transfer_id);
    assert_eq!(outbound.total_amount.original_value.0, 5000);
    assert_eq!(
        request.status,
        SparkLeavesSwapRequestStatus::OutboundTransferSent
    );
    assert_eq!(request.total_amount.original_value.0, 5000);
    assert_eq!(request.target_amount.original_value.0, 4900);
    assert_eq!(request.fee.original_value.0, 100);
}
