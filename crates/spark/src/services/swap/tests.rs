use chrono::DateTime;
use macros::test_all;

use super::{Swap, incoming_transfer_id};
use crate::services::TransferId;
use crate::ssp::{
    BitcoinNetwork, CurrencyAmount, LeavesSwapRequest, SparkLeavesSwapRequestStatus, SspTransfer,
    SspUserRequest, Transfer,
};

#[cfg(all(target_family = "wasm", target_os = "unknown"))]
wasm_bindgen_test::wasm_bindgen_test_configure!(run_in_browser);

fn swap_request(inbound_transfer_id: Option<&str>) -> SspUserRequest {
    SspUserRequest::LeavesSwapRequest(LeavesSwapRequest {
        id: "swap-request".to_string(),
        created_at: DateTime::UNIX_EPOCH,
        updated_at: DateTime::UNIX_EPOCH,
        network: BitcoinNetwork::Regtest,
        swap_status: SparkLeavesSwapRequestStatus::Created,
        total_amount: CurrencyAmount::default(),
        target_amount: CurrencyAmount::default(),
        fee: CurrencyAmount::default(),
        inbound_transfer: inbound_transfer_id.map(|id| Transfer {
            total_amount: CurrencyAmount::default(),
            spark_id: Some(id.to_string()),
            user_request: None,
        }),
        swap_leaves: None,
        outbound_transfer: None,
        swap_expired_at: None,
    })
}

fn ssp_transfer(id: &TransferId, user_request: Option<SspUserRequest>) -> SspTransfer {
    SspTransfer {
        total_amount: CurrencyAmount::default(),
        spark_id: Some(id.to_string()),
        user_request,
    }
}

#[test_all]
fn reservation_id_becomes_the_transfer_id() {
    for id in [
        "01a2bd4b-017d-7282-ab1f-324d31c2c8f7",
        "95c1f9b4-51f1-4426-8cc4-177b210273cc",
    ] {
        let transfer_id = Swap::reservation_transfer_id(id).unwrap();
        assert_eq!(transfer_id.to_string(), id);
    }
}

#[test_all]
fn a_reservation_id_that_is_no_uuid_names_no_transfer() {
    assert_eq!(Swap::reservation_transfer_id("fake-reservation-id"), None);
}

#[test_all]
fn the_swap_request_names_the_incoming_transfer() {
    let our_id = TransferId::generate();
    let transfer = ssp_transfer(&our_id, Some(swap_request(Some("incoming"))));
    assert_eq!(
        incoming_transfer_id(&[transfer], &our_id),
        Some("incoming".to_string())
    );

    let upper_case = SspTransfer {
        spark_id: Some(our_id.to_string().to_uppercase()),
        ..ssp_transfer(&our_id, Some(swap_request(Some("incoming"))))
    };
    assert_eq!(
        incoming_transfer_id(&[upper_case], &our_id),
        Some("incoming".to_string())
    );
}

#[test_all]
fn an_answer_without_a_swap_request_names_no_transfer() {
    let our_id = TransferId::generate();
    let other_id = TransferId::generate();
    for answer in [
        vec![],
        vec![ssp_transfer(
            &other_id,
            Some(swap_request(Some("incoming"))),
        )],
        vec![ssp_transfer(&our_id, None)],
        vec![ssp_transfer(&our_id, Some(swap_request(None)))],
    ] {
        assert_eq!(incoming_transfer_id(&answer, &our_id), None);
    }
}
