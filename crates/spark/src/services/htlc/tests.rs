use std::future;
use std::sync::Mutex;

use bitcoin::secp256k1::{Secp256k1, SecretKey};
use macros::async_test_all;

use super::{TRANSFER_IDS_PER_REQUEST, decode_payment_hashes, query_in_batches};
use crate::operator::rpc::spark::PreimageRequestRole;
use crate::services::{PreimageRequestStatus, QueryHtlcFilter, ServiceError};
use crate::utils::paging::PagingResult;

fn filter_of(transfer_ids: Vec<String>) -> QueryHtlcFilter {
    QueryHtlcFilter {
        transfer_ids,
        payment_hashes: vec!["a".repeat(64)],
        identity_public_key: SecretKey::from_slice(&[1; 32])
            .unwrap()
            .public_key(&Secp256k1::new()),
        status: Some(PreimageRequestStatus::WaitingForPreimage),
        match_role: PreimageRequestRole::ReceiverAndSender,
    }
}

#[async_test_all]
async fn transfer_ids_are_queried_in_batches() {
    let rest_of = |filter: &QueryHtlcFilter| {
        let QueryHtlcFilter {
            transfer_ids: _,
            payment_hashes,
            identity_public_key,
            status,
            match_role,
        } = filter.clone();
        (payment_hashes, identity_public_key, status, match_role)
    };

    for (count, queries) in [
        (0, 1),
        (TRANSFER_IDS_PER_REQUEST, 1),
        (2 * TRANSFER_IDS_PER_REQUEST + 1, 3),
    ] {
        let transfer_ids: Vec<String> = (0..count).map(|n| n.to_string()).collect();
        let filter = filter_of(transfer_ids.clone());
        let queried = Mutex::new(Vec::new());

        let found = query_in_batches(filter.clone(), |batch| {
            let mut queried = queried.lock().unwrap();
            let answer = format!("answer {}", queried.len());
            queried.push(batch);
            future::ready(Ok(PagingResult::complete(vec![answer])))
        })
        .await
        .unwrap();

        let queried = queried.into_inner().unwrap();
        assert_eq!(queried.len(), queries, "{count} ids");
        let mut queried_ids = Vec::new();
        for batch in queried {
            assert!(batch.transfer_ids.len() <= TRANSFER_IDS_PER_REQUEST);
            assert_eq!(rest_of(&batch), rest_of(&filter), "{count} ids");
            queried_ids.extend(batch.transfer_ids);
        }
        assert_eq!(queried_ids, transfer_ids, "{count} ids");
        let answers: Vec<String> = (0..queries).map(|n| format!("answer {n}")).collect();
        assert_eq!(found.items, answers, "{count} ids");
        assert!(found.next.is_none());
    }
}

#[async_test_all]
async fn a_failed_batch_fails_the_whole_query() {
    let transfer_ids = (0..3 * TRANSFER_IDS_PER_REQUEST).map(|n| n.to_string());
    let queries = Mutex::new(0);

    let result = query_in_batches(filter_of(transfer_ids.collect()), |_| {
        let mut queries = queries.lock().unwrap();
        *queries += 1;
        future::ready(if *queries == 2 {
            Err(ServiceError::Generic("second batch".to_string()))
        } else {
            Ok(PagingResult::complete(vec!["answer"]))
        })
    })
    .await;

    assert!(matches!(result, Err(ServiceError::Generic(e)) if e == "second batch"));
    assert_eq!(queries.into_inner().unwrap(), 2);
}

#[test]
fn decodes_hex_payment_hashes() {
    let hash = "a".repeat(64);
    assert_eq!(
        decode_payment_hashes(std::slice::from_ref(&hash)).unwrap(),
        vec![hex::decode(&hash).unwrap()]
    );
}

#[test]
fn rejects_a_non_hex_payment_hash() {
    assert!(matches!(
        decode_payment_hashes(&["zz".to_string()]),
        Err(ServiceError::InvalidPaymentHash(h)) if h == "zz"
    ));
}

#[test]
fn rejects_an_odd_length_payment_hash() {
    assert!(matches!(
        decode_payment_hashes(&["abc".to_string()]),
        Err(ServiceError::InvalidPaymentHash(_))
    ));
}
