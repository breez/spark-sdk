#![allow(clippy::wildcard_imports)]

use async_graphql::ID;
use chrono::Utc;
use spark::services::TransferId;
use uuid::Uuid;

use super::mutation::currency_amount_sats;
use super::types::*;
use crate::swap::repository::SwapRecord;

pub fn swap_transfer_to_type(record: &SwapRecord, network: BitcoinNetwork) -> Transfer {
    let total_sats = record.total_amount_sats.cast_unsigned();
    let target_sats = record.target_amount_sats.cast_unsigned();
    let request = swap_request_to_type(
        &record.id,
        total_sats,
        target_sats,
        record.fee_sats.cast_unsigned(),
        network,
        swap_transfer(&record.counter_transfer_id, target_sats, Vec::new()),
        Some(swap_transfer(
            &record.user_transfer_id,
            total_sats,
            Vec::new(),
        )),
    );
    Transfer {
        user_request: Some(Box::new(UserRequest::LeavesSwapRequest(request))),
        ..swap_transfer(&record.user_transfer_id, total_sats, Vec::new())
    }
}

pub fn swap_request_to_type(
    swap_id: &str,
    total_sats: u64,
    target_sats: u64,
    fee_sats: u64,
    network: BitcoinNetwork,
    inbound_transfer: Transfer,
    outbound_transfer: Option<Transfer>,
) -> LeavesSwapRequestType {
    let now = Utc::now();
    LeavesSwapRequestType {
        id: ID::from(swap_id),
        created_at: now,
        updated_at: now,
        network,
        request_status: Some(SparkUserRequestStatus::InProgress),
        status: SparkLeavesSwapRequestStatus::OutboundTransferSent,
        total_amount: currency_amount_sats(total_sats),
        target_amount: currency_amount_sats(target_sats),
        fee: currency_amount_sats(fee_sats),
        inbound_transfer: Some(inbound_transfer),
        outbound_transfer,
        expires_at: None,
        swap_leaves: None,
    }
}

pub fn swap_transfer(spark_id: &TransferId, amount_sats: u64, leaves: Vec<Leaf>) -> Transfer {
    Transfer {
        total_amount: currency_amount_sats(amount_sats),
        spark_id: Uuid::parse_str(&spark_id.to_string()).ok(),
        leaves: SparkTransferToLeavesConnection {
            count: i32::try_from(leaves.len()).unwrap_or(i32::MAX),
            page_info: PageInfo {
                has_next_page: Some(false),
                has_previous_page: Some(false),
                start_cursor: None,
                end_cursor: None,
            },
            entities: leaves,
        },
        user_request: None,
    }
}

#[cfg(test)]
mod tests {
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
        let Some(UserRequest::LeavesSwapRequest(request)) = transfer.user_request.map(|r| *r)
        else {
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
}
