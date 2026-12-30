use bitcoin::address::NetworkUnchecked;
use bitcoin::{Address, Amount, BlockHash, Network, OutPoint, TxOut, Txid};

use super::*;
use crate::chain::{AddressUtxo, BlockHeader, ChainRepository as _, SpentTxo, Txo};
use crate::lightning::repository::scenarios::{self, new_send, preimage};
use crate::postgresql::ChainRepository;
use crate::postgresql::testing::TestDatabase;

struct Fixture {
    store: PostgresLightningStore,
    chain: ChainRepository,
    pool: Arc<Pool>,
    _database: TestDatabase,
}

impl Fixture {
    async fn new() -> Self {
        let database = TestDatabase::new().await;
        let pool = Arc::clone(&database.pool);
        Self {
            store: PostgresLightningStore::new(Arc::clone(&pool)),
            chain: ChainRepository::new(Arc::clone(&pool), Network::Regtest),
            pool,
            _database: database,
        }
    }

    async fn paid_send(&self, number: u8) -> LightningSendRecord {
        let send = new_send(number);
        self.store.insert_send(&send).await.unwrap();
        self.store
            .set_send_succeeded(&send.id, &preimage(number))
            .await
            .unwrap();
        send
    }

    async fn confirm_outputs(
        &self,
        height: u8,
        outputs: &[(&LightningSendRecord, OutPoint, u64)],
    ) -> BlockHash {
        let block = block(height);
        let outputs: Vec<AddressUtxo> = outputs
            .iter()
            .map(|(send, outpoint, sats)| {
                let address: Address<NetworkUnchecked> = send.htlc_address.parse().unwrap();
                let address = address.assume_checked();
                AddressUtxo {
                    utxo: Txo {
                        block_height: block.height,
                        outpoint: *outpoint,
                        tx_out: TxOut {
                            value: Amount::from_sat(*sats),
                            script_pubkey: address.script_pubkey(),
                        },
                    },
                    address,
                }
            })
            .collect();
        self.chain.add_block(&block, &outputs, &[]).await.unwrap();
        block.hash
    }

    async fn confirm_spend(&self, height: u8, spent: OutPoint, spender: Txid) -> BlockHash {
        let block = block(height);
        let input = SpentTxo {
            outpoint: spent,
            spending_tx: spender,
            spending_input_index: 0,
        };
        self.chain.add_block(&block, &[], &[input]).await.unwrap();
        block.hash
    }

    /// The function sorts the outpoints because the store lists them in no
    /// set order.
    async fn unswept(&self) -> Vec<OutPoint> {
        let outputs = self.store.unswept_htlc_outputs().await.unwrap();
        let mut outpoints: Vec<OutPoint> = outputs.iter().map(|output| output.outpoint).collect();
        outpoints.sort();
        outpoints
    }

    async fn watched_addresses(&self) -> Vec<String> {
        let client = self.pool.get().await.unwrap();
        let sql = "SELECT address FROM brz_ssp_chain_watch_addresses ORDER BY address";
        let rows = query(&client, sql, &[]).await.unwrap();
        rows.iter().map(|row| row.get(0)).collect()
    }
}

fn block(height: u8) -> BlockHeader {
    BlockHeader {
        hash: BlockHash::from_byte_array([height; 32]),
        height: u64::from(height),
    }
}

fn txid(number: u8) -> Txid {
    Txid::from_byte_array([number; 32])
}

#[tokio::test]
async fn a_send_reads_back_as_it_was_stored() {
    let fixture = Fixture::new().await;
    scenarios::a_send_reads_back_as_it_was_stored(&fixture.store).await;
}

#[tokio::test]
async fn a_new_send_is_pending_without_a_payment() {
    let fixture = Fixture::new().await;
    scenarios::a_new_send_is_pending_without_a_payment(&fixture.store).await;
}

#[tokio::test]
async fn the_store_sets_the_state_and_times_of_a_new_send() {
    let fixture = Fixture::new().await;
    scenarios::the_store_sets_the_state_and_times_of_a_new_send(&fixture.store).await;
}

#[tokio::test]
async fn a_send_is_found_by_its_idempotency_key() {
    let fixture = Fixture::new().await;
    scenarios::a_send_is_found_by_its_idempotency_key(&fixture.store).await;
}

#[tokio::test]
async fn a_send_is_found_by_the_transfer_that_paid_for_it() {
    let fixture = Fixture::new().await;
    scenarios::a_send_is_found_by_the_transfer_that_paid_for_it(&fixture.store).await;
}

#[tokio::test]
async fn a_send_is_found_by_its_payment_hash_unless_it_failed() {
    let fixture = Fixture::new().await;
    scenarios::a_send_is_found_by_its_payment_hash_unless_it_failed(&fixture.store).await;
}

#[tokio::test]
async fn a_send_reads_back_the_payment_made_for_it() {
    let fixture = Fixture::new().await;
    scenarios::a_send_reads_back_the_payment_made_for_it(&fixture.store).await;
}

#[tokio::test]
async fn a_paid_send_reads_back_its_preimage() {
    let fixture = Fixture::new().await;
    scenarios::a_paid_send_reads_back_its_preimage(&fixture.store).await;
}

#[tokio::test]
async fn a_paid_send_is_complete_once_its_leaves_are_claimed() {
    let fixture = Fixture::new().await;
    scenarios::a_paid_send_is_complete_once_its_leaves_are_claimed(&fixture.store).await;
}

#[tokio::test]
async fn a_failed_send_is_complete() {
    let fixture = Fixture::new().await;
    scenarios::a_failed_send_is_complete(&fixture.store).await;
}

#[tokio::test]
async fn the_pending_sends_are_those_that_are_not_complete() {
    let fixture = Fixture::new().await;
    scenarios::the_pending_sends_are_those_that_are_not_complete(&fixture.store).await;
}

#[tokio::test]
async fn pending_sends_are_listed_in_order_of_creation() {
    let fixture = Fixture::new().await;
    scenarios::pending_sends_are_listed_in_order_of_creation(&fixture.store).await;
}

#[tokio::test]
async fn a_second_send_with_a_stored_id_is_refused() {
    let fixture = Fixture::new().await;
    scenarios::a_second_send_with_a_stored_id_is_refused(&fixture.store).await;
}

#[tokio::test]
async fn a_second_send_for_a_transfer_is_refused() {
    let fixture = Fixture::new().await;
    scenarios::a_second_send_for_a_transfer_is_refused(&fixture.store).await;
}

#[tokio::test]
async fn a_second_send_with_a_stored_idempotency_key_is_refused() {
    let fixture = Fixture::new().await;
    scenarios::a_second_send_with_a_stored_idempotency_key_is_refused(&fixture.store).await;
}

#[tokio::test]
async fn sends_without_an_idempotency_key_do_not_collide() {
    let fixture = Fixture::new().await;
    scenarios::sends_without_an_idempotency_key_do_not_collide(&fixture.store).await;
}

#[tokio::test]
async fn a_second_send_of_an_invoice_is_refused_while_the_first_has_not_failed() {
    let fixture = Fixture::new().await;
    scenarios::a_second_send_of_an_invoice_is_refused_while_the_first_has_not_failed(
        &fixture.store,
    )
    .await;
}

#[tokio::test]
async fn an_invoice_can_be_sent_again_after_its_send_failed() {
    let fixture = Fixture::new().await;
    scenarios::an_invoice_can_be_sent_again_after_its_send_failed(&fixture.store).await;
}

#[tokio::test]
async fn no_transfer_ids_list_no_sends() {
    let fixture = Fixture::new().await;
    scenarios::no_transfer_ids_list_no_sends(&fixture.store).await;
}

#[tokio::test]
async fn one_transfer_id_lists_its_send() {
    let fixture = Fixture::new().await;
    scenarios::one_transfer_id_lists_its_send(&fixture.store).await;
}

#[tokio::test]
async fn several_transfer_ids_list_each_of_their_sends() {
    let fixture = Fixture::new().await;
    scenarios::several_transfer_ids_list_each_of_their_sends(&fixture.store).await;
}

#[tokio::test]
async fn a_transfer_id_without_a_send_lists_nothing() {
    let fixture = Fixture::new().await;
    scenarios::a_transfer_id_without_a_send_lists_nothing(&fixture.store).await;
}

#[tokio::test]
async fn a_repeated_transfer_id_lists_its_send_once() {
    let fixture = Fixture::new().await;
    scenarios::a_repeated_transfer_id_lists_its_send_once(&fixture.store).await;
}

#[tokio::test]
async fn a_send_is_listed_for_its_transfer_id_in_every_state() {
    let fixture = Fixture::new().await;
    scenarios::a_send_is_listed_for_its_transfer_id_in_every_state(&fixture.store).await;
}

#[tokio::test]
async fn a_write_to_one_send_leaves_another_as_it_was() {
    let fixture = Fixture::new().await;
    scenarios::a_write_to_one_send_leaves_another_as_it_was(&fixture.store).await;
}

#[tokio::test]
async fn a_write_to_a_send_the_store_does_not_have_stores_nothing() {
    let fixture = Fixture::new().await;
    scenarios::a_write_to_a_send_the_store_does_not_have_stores_nothing(&fixture.store).await;
}

#[tokio::test]
async fn each_write_to_a_send_moves_its_update_time_forward() {
    let fixture = Fixture::new().await;
    scenarios::each_write_to_a_send_moves_its_update_time_forward(&fixture.store).await;
}

#[tokio::test]
async fn a_paid_send_with_nothing_on_chain_has_no_htlc_output_to_sweep() {
    let fixture = Fixture::new().await;
    scenarios::a_paid_send_with_nothing_on_chain_has_no_htlc_output_to_sweep(&fixture.store).await;
}

#[tokio::test]
async fn a_send_and_a_receive_can_have_the_same_payment_hash() {
    let fixture = Fixture::new().await;
    scenarios::a_send_and_a_receive_can_have_the_same_payment_hash(&fixture.store).await;
}

#[tokio::test]
async fn a_receive_reads_back_as_it_was_stored() {
    let fixture = Fixture::new().await;
    scenarios::a_receive_reads_back_as_it_was_stored(&fixture.store).await;
}

#[tokio::test]
async fn a_receive_without_a_memo_reads_back_without_one() {
    let fixture = Fixture::new().await;
    scenarios::a_receive_without_a_memo_reads_back_without_one(&fixture.store).await;
}

#[tokio::test]
async fn a_new_receive_awaits_payment() {
    let fixture = Fixture::new().await;
    scenarios::a_new_receive_awaits_payment(&fixture.store).await;
}

#[tokio::test]
async fn the_store_sets_the_state_and_times_of_a_new_receive() {
    let fixture = Fixture::new().await;
    scenarios::the_store_sets_the_state_and_times_of_a_new_receive(&fixture.store).await;
}

#[tokio::test]
async fn a_receive_is_found_by_its_payment_hash() {
    let fixture = Fixture::new().await;
    scenarios::a_receive_is_found_by_its_payment_hash(&fixture.store).await;
}

#[tokio::test]
async fn a_receive_is_found_by_its_payment_hash_in_every_state() {
    let fixture = Fixture::new().await;
    scenarios::a_receive_is_found_by_its_payment_hash_in_every_state(&fixture.store).await;
}

#[tokio::test]
async fn a_second_receive_with_a_stored_id_is_refused() {
    let fixture = Fixture::new().await;
    scenarios::a_second_receive_with_a_stored_id_is_refused(&fixture.store).await;
}

#[tokio::test]
async fn a_second_receive_for_a_payment_hash_is_always_refused() {
    let fixture = Fixture::new().await;
    scenarios::a_second_receive_for_a_payment_hash_is_always_refused(&fixture.store).await;
}

#[tokio::test]
async fn a_receive_reads_back_its_handover() {
    let fixture = Fixture::new().await;
    scenarios::a_receive_reads_back_its_handover(&fixture.store).await;
}

#[tokio::test]
async fn a_cleared_handover_leaves_the_receive_awaiting_payment() {
    let fixture = Fixture::new().await;
    scenarios::a_cleared_handover_leaves_the_receive_awaiting_payment(&fixture.store).await;
}

#[tokio::test]
async fn a_receive_can_be_handed_over_again_after_its_handover_was_cleared() {
    let fixture = Fixture::new().await;
    scenarios::a_receive_can_be_handed_over_again_after_its_handover_was_cleared(&fixture.store)
        .await;
}

#[tokio::test]
async fn a_receive_with_a_preimage_is_ready_to_settle() {
    let fixture = Fixture::new().await;
    scenarios::a_receive_with_a_preimage_is_ready_to_settle(&fixture.store).await;
}

#[tokio::test]
async fn a_receive_reads_back_how_it_ended() {
    let fixture = Fixture::new().await;
    scenarios::a_receive_reads_back_how_it_ended(&fixture.store).await;
}

#[tokio::test]
async fn a_settled_receive_keeps_its_handover_and_preimage() {
    let fixture = Fixture::new().await;
    scenarios::a_settled_receive_keeps_its_handover_and_preimage(&fixture.store).await;
}

#[tokio::test]
async fn the_pending_receives_are_those_whose_invoice_is_pending() {
    let fixture = Fixture::new().await;
    scenarios::the_pending_receives_are_those_whose_invoice_is_pending(&fixture.store).await;
}

#[tokio::test]
async fn pending_receives_are_listed_in_order_of_creation() {
    let fixture = Fixture::new().await;
    scenarios::pending_receives_are_listed_in_order_of_creation(&fixture.store).await;
}

#[tokio::test]
async fn the_receives_handing_over_are_the_pending_ones_with_a_handover() {
    let fixture = Fixture::new().await;
    scenarios::the_receives_handing_over_are_the_pending_ones_with_a_handover(&fixture.store).await;
}

#[tokio::test]
async fn receives_handing_over_are_listed_in_order_of_creation() {
    let fixture = Fixture::new().await;
    scenarios::receives_handing_over_are_listed_in_order_of_creation(&fixture.store).await;
}

#[tokio::test]
async fn no_transfer_ids_list_no_receives() {
    let fixture = Fixture::new().await;
    scenarios::no_transfer_ids_list_no_receives(&fixture.store).await;
}

#[tokio::test]
async fn one_transfer_id_lists_its_receive() {
    let fixture = Fixture::new().await;
    scenarios::one_transfer_id_lists_its_receive(&fixture.store).await;
}

#[tokio::test]
async fn several_transfer_ids_list_each_of_their_receives() {
    let fixture = Fixture::new().await;
    scenarios::several_transfer_ids_list_each_of_their_receives(&fixture.store).await;
}

#[tokio::test]
async fn a_transfer_id_without_a_receive_lists_nothing() {
    let fixture = Fixture::new().await;
    scenarios::a_transfer_id_without_a_receive_lists_nothing(&fixture.store).await;
}

#[tokio::test]
async fn a_repeated_transfer_id_lists_its_receive_once() {
    let fixture = Fixture::new().await;
    scenarios::a_repeated_transfer_id_lists_its_receive_once(&fixture.store).await;
}

#[tokio::test]
async fn a_receive_is_listed_for_its_transfer_id_in_every_state() {
    let fixture = Fixture::new().await;
    scenarios::a_receive_is_listed_for_its_transfer_id_in_every_state(&fixture.store).await;
}

#[tokio::test]
async fn no_payment_hashes_list_no_unhanded_receives() {
    let fixture = Fixture::new().await;
    scenarios::no_payment_hashes_list_no_unhanded_receives(&fixture.store).await;
}

#[tokio::test]
async fn one_payment_hash_lists_its_unhanded_receive() {
    let fixture = Fixture::new().await;
    scenarios::one_payment_hash_lists_its_unhanded_receive(&fixture.store).await;
}

#[tokio::test]
async fn several_payment_hashes_list_each_of_their_unhanded_receives() {
    let fixture = Fixture::new().await;
    scenarios::several_payment_hashes_list_each_of_their_unhanded_receives(&fixture.store).await;
}

#[tokio::test]
async fn a_payment_hash_without_a_receive_lists_nothing() {
    let fixture = Fixture::new().await;
    scenarios::a_payment_hash_without_a_receive_lists_nothing(&fixture.store).await;
}

#[tokio::test]
async fn a_repeated_payment_hash_lists_its_receive_once() {
    let fixture = Fixture::new().await;
    scenarios::a_repeated_payment_hash_lists_its_receive_once(&fixture.store).await;
}

#[tokio::test]
async fn only_pending_receives_without_a_handover_are_listed_as_unhanded() {
    let fixture = Fixture::new().await;
    scenarios::only_pending_receives_without_a_handover_are_listed_as_unhanded(&fixture.store)
        .await;
}

#[tokio::test]
async fn only_a_receive_that_expired_before_the_time_is_listed() {
    let fixture = Fixture::new().await;
    scenarios::only_a_receive_that_expired_before_the_time_is_listed(&fixture.store).await;
}

#[tokio::test]
async fn only_pending_receives_without_a_handover_are_listed_as_expired() {
    let fixture = Fixture::new().await;
    scenarios::only_pending_receives_without_a_handover_are_listed_as_expired(&fixture.store).await;
}

#[tokio::test]
async fn no_more_expired_receives_are_listed_than_the_limit() {
    let fixture = Fixture::new().await;
    scenarios::no_more_expired_receives_are_listed_than_the_limit(&fixture.store).await;
}

#[tokio::test]
async fn expired_receives_are_listed_in_order_of_expiry() {
    let fixture = Fixture::new().await;
    scenarios::expired_receives_are_listed_in_order_of_expiry(&fixture.store).await;
}

#[tokio::test]
async fn a_limit_keeps_the_receives_that_expired_first() {
    let fixture = Fixture::new().await;
    scenarios::a_limit_keeps_the_receives_that_expired_first(&fixture.store).await;
}

#[tokio::test]
async fn a_write_to_one_receive_leaves_another_as_it_was() {
    let fixture = Fixture::new().await;
    scenarios::a_write_to_one_receive_leaves_another_as_it_was(&fixture.store).await;
}

#[tokio::test]
async fn a_write_to_a_receive_the_store_does_not_have_stores_nothing() {
    let fixture = Fixture::new().await;
    scenarios::a_write_to_a_receive_the_store_does_not_have_stores_nothing(&fixture.store).await;
}

#[tokio::test]
async fn each_write_to_a_receive_moves_its_update_time_forward() {
    let fixture = Fixture::new().await;
    scenarios::each_write_to_a_receive_moves_its_update_time_forward(&fixture.store).await;
}

#[tokio::test]
async fn an_amount_too_large_for_the_database_is_refused() {
    let fixture = Fixture::new().await;
    scenarios::an_amount_too_large_for_the_database_is_refused(&fixture.store).await;
}

#[tokio::test]
async fn the_htlc_address_of_a_send_is_watched() {
    let fixture = Fixture::new().await;
    let send = new_send(1);

    fixture.store.insert_send(&send).await.unwrap();

    assert_eq!(fixture.watched_addresses().await, [send.htlc_address]);
}

#[tokio::test]
async fn an_htlc_address_is_watched_once_for_two_sends() {
    let fixture = Fixture::new().await;
    let first = new_send(1);
    fixture.store.insert_send(&first).await.unwrap();
    fixture.store.set_send_failed(&first.id).await.unwrap();
    let second = LightningSendRecord {
        payment_hash: first.payment_hash,
        htlc_address: first.htlc_address.clone(),
        ..new_send(2)
    };

    fixture.store.insert_send(&second).await.unwrap();

    assert!(fixture.store.get_send(&second.id).await.unwrap().is_some());
    assert_eq!(fixture.watched_addresses().await, [first.htlc_address]);
}

#[tokio::test]
async fn the_htlc_address_of_a_refused_send_is_not_watched() {
    let fixture = Fixture::new().await;
    let first = new_send(1);
    fixture.store.insert_send(&first).await.unwrap();
    let refused = LightningSendRecord {
        user_transfer_id: first.user_transfer_id.clone(),
        ..new_send(2)
    };

    assert!(fixture.store.insert_send(&refused).await.is_err());

    assert_eq!(fixture.watched_addresses().await, [first.htlc_address]);
}

#[tokio::test]
async fn the_confirmed_htlc_output_of_a_paid_send_is_listed() {
    let fixture = Fixture::new().await;
    let send = fixture.paid_send(1).await;
    let output = OutPoint::new(txid(1), 3);
    fixture.confirm_outputs(1, &[(&send, output, 900)]).await;

    let listed = fixture.store.unswept_htlc_outputs().await.unwrap();

    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].send_id, send.id);
    assert_eq!(
        listed[0].user_identity_public_key,
        send.user_identity_public_key
    );
    assert_eq!(listed[0].preimage, preimage(1));
    assert_eq!(listed[0].sweep_address, None);
    assert_eq!(listed[0].outpoint, output);
    assert_eq!(listed[0].value_sats, 900);
}

#[tokio::test]
async fn an_htlc_output_is_listed_only_once_its_send_is_paid() {
    let fixture = Fixture::new().await;
    let send = new_send(1);
    fixture.store.insert_send(&send).await.unwrap();
    let output = OutPoint::new(txid(1), 0);
    fixture.confirm_outputs(1, &[(&send, output, 900)]).await;
    assert!(fixture.unswept().await.is_empty());

    fixture
        .store
        .set_send_succeeded(&send.id, &preimage(1))
        .await
        .unwrap();

    assert_eq!(fixture.unswept().await, [output]);
}

#[tokio::test]
async fn an_htlc_output_is_not_listed_once_its_block_is_undone() {
    let fixture = Fixture::new().await;
    let send = fixture.paid_send(1).await;
    let output = OutPoint::new(txid(1), 0);
    let block = fixture.confirm_outputs(1, &[(&send, output, 900)]).await;
    assert_eq!(fixture.unswept().await, [output]);

    fixture.chain.undo_block(block).await.unwrap();

    assert!(fixture.unswept().await.is_empty());
}

#[tokio::test]
async fn an_htlc_output_is_not_listed_once_a_confirmed_transaction_spent_it() {
    let fixture = Fixture::new().await;
    let send = fixture.paid_send(1).await;
    let (spent, unspent) = (OutPoint::new(txid(1), 0), OutPoint::new(txid(1), 1));
    fixture
        .confirm_outputs(1, &[(&send, spent, 900), (&send, unspent, 800)])
        .await;

    fixture.confirm_spend(2, spent, txid(2)).await;

    assert_eq!(fixture.unswept().await, [unspent]);
}

#[tokio::test]
async fn an_htlc_output_is_listed_again_once_the_block_of_its_spend_is_undone() {
    let fixture = Fixture::new().await;
    let send = fixture.paid_send(1).await;
    let output = OutPoint::new(txid(1), 0);
    fixture.confirm_outputs(1, &[(&send, output, 900)]).await;
    let block = fixture.confirm_spend(2, output, txid(2)).await;
    assert!(fixture.unswept().await.is_empty());

    fixture.chain.undo_block(block).await.unwrap();

    assert_eq!(fixture.unswept().await, [output]);
}

#[tokio::test]
async fn every_htlc_output_of_a_paid_send_is_listed() {
    let fixture = Fixture::new().await;
    let send = fixture.paid_send(1).await;
    let first = OutPoint::new(txid(1), 0);
    let second = OutPoint::new(txid(1), 1);
    let third = OutPoint::new(txid(2), 0);
    fixture
        .confirm_outputs(1, &[(&send, first, 900), (&send, second, 800)])
        .await;
    fixture.confirm_outputs(2, &[(&send, third, 700)]).await;

    let listed = fixture.store.unswept_htlc_outputs().await.unwrap();

    let mut listed: Vec<(OutPoint, u64)> = listed
        .iter()
        .map(|output| (output.outpoint, output.value_sats))
        .collect();
    listed.sort_unstable();
    assert_eq!(listed, [(first, 900), (second, 800), (third, 700)]);
}

#[tokio::test]
async fn an_htlc_output_is_listed_with_its_own_send() {
    let fixture = Fixture::new().await;
    let (first, second) = (fixture.paid_send(1).await, fixture.paid_send(2).await);
    let outputs = [OutPoint::new(txid(1), 0), OutPoint::new(txid(2), 0)];
    fixture
        .confirm_outputs(1, &[(&first, outputs[0], 900), (&second, outputs[1], 800)])
        .await;

    let mut listed = fixture.store.unswept_htlc_outputs().await.unwrap();

    listed.sort_by_key(|output| output.outpoint);
    assert_eq!(listed.len(), 2);
    for (output, (send, number)) in listed.iter().zip([(&first, 1), (&second, 2)]) {
        assert_eq!(output.send_id, send.id);
        assert_eq!(
            output.user_identity_public_key,
            send.user_identity_public_key
        );
        assert_eq!(output.preimage, preimage(number));
    }
}

#[tokio::test]
async fn an_output_at_no_sends_htlc_address_is_not_listed() {
    let fixture = Fixture::new().await;
    fixture.paid_send(1).await;

    fixture
        .confirm_outputs(1, &[(&new_send(2), OutPoint::new(txid(1), 0), 900)])
        .await;

    assert!(fixture.unswept().await.is_empty());
}

#[tokio::test]
async fn a_sweep_address_is_listed_with_every_htlc_output_of_its_send() {
    let fixture = Fixture::new().await;
    let send = fixture.paid_send(1).await;
    let outputs = [OutPoint::new(txid(1), 0), OutPoint::new(txid(1), 1)];
    fixture
        .confirm_outputs(1, &[(&send, outputs[0], 900), (&send, outputs[1], 800)])
        .await;

    fixture
        .store
        .set_htlc_sweep_address(&send.id, "bcrt1p-sweep")
        .await
        .unwrap();

    let listed = fixture.store.unswept_htlc_outputs().await.unwrap();
    assert_eq!(listed.len(), 2);
    for output in listed {
        assert_eq!(output.sweep_address.as_deref(), Some("bcrt1p-sweep"));
    }
}

#[tokio::test]
async fn the_sweep_address_of_a_send_is_set_once() {
    let fixture = Fixture::new().await;
    let send = fixture.paid_send(1).await;
    fixture
        .confirm_outputs(1, &[(&send, OutPoint::new(txid(1), 0), 900)])
        .await;
    let set = async |address: &str| {
        fixture
            .store
            .set_htlc_sweep_address(&send.id, address)
            .await
            .unwrap();
    };

    set("bcrt1p-first").await;
    set("bcrt1p-second").await;

    let listed = fixture.store.unswept_htlc_outputs().await.unwrap();
    assert_eq!(listed[0].sweep_address.as_deref(), Some("bcrt1p-first"));
}

#[tokio::test]
async fn a_sweep_address_is_set_for_the_send_it_names_only() {
    let fixture = Fixture::new().await;
    let (named, other) = (fixture.paid_send(1).await, fixture.paid_send(2).await);
    let outputs = [OutPoint::new(txid(1), 0), OutPoint::new(txid(2), 0)];
    fixture
        .confirm_outputs(1, &[(&named, outputs[0], 900), (&other, outputs[1], 800)])
        .await;

    fixture
        .store
        .set_htlc_sweep_address(&named.id, "bcrt1p-sweep")
        .await
        .unwrap();

    let mut listed = fixture.store.unswept_htlc_outputs().await.unwrap();
    listed.sort_by_key(|output| output.outpoint);
    assert_eq!(listed[0].sweep_address.as_deref(), Some("bcrt1p-sweep"));
    assert_eq!(listed[1].sweep_address, None);
}
