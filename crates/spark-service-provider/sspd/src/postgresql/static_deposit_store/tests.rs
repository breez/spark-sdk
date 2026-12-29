use std::sync::Arc;

use super::PostgresStaticDepositClaimStore;
use crate::postgresql::testing::TestDatabase;
use crate::static_deposit::repository::scenarios::claims as scenarios;

struct Fixture {
    store: PostgresStaticDepositClaimStore,
    _database: TestDatabase,
}

impl Fixture {
    async fn new() -> Self {
        let database = TestDatabase::new().await;
        Self {
            store: PostgresStaticDepositClaimStore::new(Arc::clone(&database.pool)),
            _database: database,
        }
    }
}

#[tokio::test]
async fn a_claim_reads_back_as_it_was_stored() {
    let fixture = Fixture::new().await;
    scenarios::a_claim_reads_back_as_it_was_stored(&fixture.store).await;
}

#[tokio::test]
async fn a_claim_the_store_was_never_given_is_not_found() {
    let fixture = Fixture::new().await;
    scenarios::a_claim_the_store_was_never_given_is_not_found(&fixture.store).await;
}

#[tokio::test]
async fn each_claim_is_found_by_its_own_deposit_output() {
    let fixture = Fixture::new().await;
    scenarios::each_claim_is_found_by_its_own_deposit_output(&fixture.store).await;
}

#[tokio::test]
async fn a_claim_with_the_id_of_a_stored_one_is_refused() {
    let fixture = Fixture::new().await;
    scenarios::a_claim_with_the_id_of_a_stored_one_is_refused(&fixture.store).await;
}

#[tokio::test]
async fn a_second_claim_of_a_deposit_output_is_refused() {
    let fixture = Fixture::new().await;
    scenarios::a_second_claim_of_a_deposit_output_is_refused(&fixture.store).await;
}

#[tokio::test]
async fn a_new_claim_is_stored_as_not_yet_credited() {
    let fixture = Fixture::new().await;
    scenarios::a_new_claim_is_stored_as_not_yet_credited(&fixture.store).await;
}

#[tokio::test]
async fn the_store_sets_the_times_of_a_new_claim() {
    let fixture = Fixture::new().await;
    scenarios::the_store_sets_the_times_of_a_new_claim(&fixture.store).await;
}

#[tokio::test]
async fn a_claim_with_a_pending_credit_is_pending() {
    let fixture = Fixture::new().await;
    scenarios::a_claim_with_a_pending_credit_is_pending(&fixture.store).await;
}

#[tokio::test]
async fn a_claim_with_no_credit_is_not_pending() {
    let fixture = Fixture::new().await;
    scenarios::a_claim_with_no_credit_is_not_pending(&fixture.store).await;
}

#[tokio::test]
async fn a_credited_claim_has_its_transfer_and_no_pending_credit() {
    let fixture = Fixture::new().await;
    scenarios::a_credited_claim_has_its_transfer_and_no_pending_credit(&fixture.store).await;
}

#[tokio::test]
async fn a_reserved_claim_has_its_transfer_and_swap_and_no_pending_credit() {
    let fixture = Fixture::new().await;
    scenarios::a_reserved_claim_has_its_transfer_and_swap_and_no_pending_credit(&fixture.store)
        .await;
}

#[tokio::test]
async fn a_claim_whose_spend_is_co_signed_has_its_transfer_and_signed_spend() {
    let fixture = Fixture::new().await;
    scenarios::a_claim_whose_spend_is_co_signed_has_its_transfer_and_signed_spend(&fixture.store)
        .await;
}

#[tokio::test]
async fn a_reserved_claim_keeps_its_swap_when_its_spend_is_co_signed() {
    let fixture = Fixture::new().await;
    scenarios::a_reserved_claim_keeps_its_swap_when_its_spend_is_co_signed(&fixture.store).await;
}

#[tokio::test]
async fn a_claim_reads_the_same_however_the_store_finds_it() {
    let fixture = Fixture::new().await;
    scenarios::a_claim_reads_the_same_however_the_store_finds_it(&fixture.store).await;
}

#[tokio::test]
async fn a_transfer_id_that_is_not_a_uuid_is_refused() {
    let fixture = Fixture::new().await;
    scenarios::a_transfer_id_that_is_not_a_uuid_is_refused(&fixture.store).await;
}

#[tokio::test]
async fn a_claim_stays_pending_until_its_spend_confirms() {
    let fixture = Fixture::new().await;
    scenarios::a_claim_stays_pending_until_its_spend_confirms(&fixture.store).await;
}

#[tokio::test]
async fn a_claim_whose_spend_was_broadcast_has_the_txid_of_the_spend() {
    let fixture = Fixture::new().await;
    scenarios::a_claim_whose_spend_was_broadcast_has_the_txid_of_the_spend(&fixture.store).await;
}

#[tokio::test]
async fn a_claim_whose_deposit_is_lost_is_no_longer_pending() {
    let fixture = Fixture::new().await;
    scenarios::a_claim_whose_deposit_is_lost_is_no_longer_pending(&fixture.store).await;
}

#[tokio::test]
async fn a_claim_no_longer_pending_is_still_found_by_its_output_and_transfer() {
    let fixture = Fixture::new().await;
    scenarios::a_claim_no_longer_pending_is_still_found_by_its_output_and_transfer(&fixture.store)
        .await;
}

#[tokio::test]
async fn the_pending_claims_are_those_the_record_calls_pending() {
    let fixture = Fixture::new().await;
    scenarios::the_pending_claims_are_those_the_record_calls_pending(&fixture.store).await;
}

#[tokio::test]
async fn pending_claims_are_listed_oldest_first() {
    let fixture = Fixture::new().await;
    scenarios::pending_claims_are_listed_oldest_first(&fixture.store).await;
}

#[tokio::test]
async fn no_claim_is_found_by_no_transfers() {
    let fixture = Fixture::new().await;
    scenarios::no_claim_is_found_by_no_transfers(&fixture.store).await;
}

#[tokio::test]
async fn a_credited_claim_is_found_by_its_transfer() {
    let fixture = Fixture::new().await;
    scenarios::a_credited_claim_is_found_by_its_transfer(&fixture.store).await;
}

#[tokio::test]
async fn claims_are_found_by_several_transfers_at_once() {
    let fixture = Fixture::new().await;
    scenarios::claims_are_found_by_several_transfers_at_once(&fixture.store).await;
}

#[tokio::test]
async fn a_transfer_of_no_claim_finds_no_claim() {
    let fixture = Fixture::new().await;
    scenarios::a_transfer_of_no_claim_finds_no_claim(&fixture.store).await;
}

#[tokio::test]
async fn a_transfer_given_twice_finds_its_claim_once() {
    let fixture = Fixture::new().await;
    scenarios::a_transfer_given_twice_finds_its_claim_once(&fixture.store).await;
}

#[tokio::test]
async fn a_claim_is_not_found_by_the_transfer_of_its_pending_credit() {
    let fixture = Fixture::new().await;
    scenarios::a_claim_is_not_found_by_the_transfer_of_its_pending_credit(&fixture.store).await;
}

#[tokio::test]
async fn no_credit_is_found_among_no_transfers() {
    let fixture = Fixture::new().await;
    scenarios::no_credit_is_found_among_no_transfers(&fixture.store).await;
}

#[tokio::test]
async fn a_pending_credit_is_found_among_transfers() {
    let fixture = Fixture::new().await;
    scenarios::a_pending_credit_is_found_among_transfers(&fixture.store).await;
}

#[tokio::test]
async fn a_made_credit_is_found_among_transfers() {
    let fixture = Fixture::new().await;
    scenarios::a_made_credit_is_found_among_transfers(&fixture.store).await;
}

#[tokio::test]
async fn every_credit_among_several_transfers_is_found() {
    let fixture = Fixture::new().await;
    scenarios::every_credit_among_several_transfers_is_found(&fixture.store).await;
}

#[tokio::test]
async fn a_transfer_that_is_no_claims_credit_is_left_out() {
    let fixture = Fixture::new().await;
    scenarios::a_transfer_that_is_no_claims_credit_is_left_out(&fixture.store).await;
}

#[tokio::test]
async fn a_transfer_given_twice_is_found_as_one_credit() {
    let fixture = Fixture::new().await;
    scenarios::a_transfer_given_twice_is_found_as_one_credit(&fixture.store).await;
}

#[tokio::test]
async fn a_pending_credit_is_forgotten_once_another_transfer_credits_its_claim() {
    let fixture = Fixture::new().await;
    scenarios::a_pending_credit_is_forgotten_once_another_transfer_credits_its_claim(
        &fixture.store,
    )
    .await;
}

#[tokio::test]
async fn a_deleted_claim_is_gone() {
    let fixture = Fixture::new().await;
    scenarios::a_deleted_claim_is_gone(&fixture.store).await;
}

#[tokio::test]
async fn the_deposit_output_of_a_deleted_claim_can_be_claimed_again() {
    let fixture = Fixture::new().await;
    scenarios::the_deposit_output_of_a_deleted_claim_can_be_claimed_again(&fixture.store).await;
}

#[tokio::test]
async fn a_write_to_one_claim_leaves_another_as_it_was() {
    let fixture = Fixture::new().await;
    scenarios::a_write_to_one_claim_leaves_another_as_it_was(&fixture.store).await;
}

#[tokio::test]
async fn a_write_to_a_claim_the_store_does_not_have_stores_nothing() {
    let fixture = Fixture::new().await;
    scenarios::a_write_to_a_claim_the_store_does_not_have_stores_nothing(&fixture.store).await;
}

#[tokio::test]
async fn a_claim_keeps_the_time_it_was_created() {
    let fixture = Fixture::new().await;
    scenarios::a_claim_keeps_the_time_it_was_created(&fixture.store).await;
}

#[tokio::test]
async fn each_write_to_a_claim_moves_the_time_it_last_changed() {
    let fixture = Fixture::new().await;
    scenarios::each_write_to_a_claim_moves_the_time_it_last_changed(&fixture.store).await;
}
