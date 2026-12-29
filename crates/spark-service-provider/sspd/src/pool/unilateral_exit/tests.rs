use bitcoin::hashes::Hash;
use bitcoin::key::Secp256k1;
use bitcoin::secp256k1::{Message, SecretKey};
use bitcoin::sighash::{Prevouts, SighashCache, TapSighashType};
use bitcoin::{
    Address, Amount, ScriptBuf, TxIn, TxOut, XOnlyPublicKey, absolute::LockTime,
    transaction::Version,
};

use super::*;

fn anchor() -> TxOut {
    TxOut {
        value: Amount::ZERO,
        script_pubkey: ScriptBuf::from(vec![0x51, 0x02, 0x4e, 0x73]),
    }
}

fn p2tr(key: &SecretKey) -> Address {
    let secp = Secp256k1::new();
    let (xonly, _) = key.public_key(&secp).x_only_public_key();
    Address::p2tr(&secp, xonly, None, bitcoin::Network::Regtest)
}

fn exit_tx(value: u64) -> Transaction {
    let script = p2tr(&SecretKey::from_slice(&[9; 32]).unwrap()).script_pubkey();
    Transaction {
        version: Version::non_standard(3),
        lock_time: LockTime::ZERO,
        input: vec![TxIn {
            previous_output: OutPoint::null(),
            sequence: Sequence::from_height(2_000),
            ..Default::default()
        }],
        output: vec![
            TxOut {
                value: Amount::from_sat(value),
                script_pubkey: script,
            },
            anchor(),
        ],
    }
}

fn mature(
    timelock: u32,
    direct_timelock: Option<u32>,
    input_confirmation_height: u64,
) -> MatureTransaction {
    MatureTransaction {
        transaction: exit_tx(1_000),
        timelock,
        input_confirmation_height,
        direct_timelock,
        leaves: Vec::new(),
        value: 1_000,
        remaining: Vec::new(),
    }
}

fn coin(key: &SecretKey) -> Utxo {
    Utxo {
        outpoint: OutPoint {
            txid: Txid::from_byte_array([1; 32]),
            vout: 0,
        },
        value: 50_000,
        block_height: 1,
        address: p2tr(key),
    }
}

fn cpfp_child(parent: &Transaction, coin: &Utxo, key: SecretKey, fee: u64) -> Transaction {
    tx_builder::build_cpfp_child(parent, std::slice::from_ref(coin), fee, &|_| Ok(key)).unwrap()
}

#[test]
fn the_blocks_left_end_where_the_watchtower_broadcasts() {
    // The refund can confirm from block 2001, and the direct refund from block 2051.
    let refund = mature(1_900, Some(1_950), 101);
    let deadline = |tip: u64| deadline(&refund, tip).unwrap();

    assert_eq!(
        deadline(2_000),
        Deadline {
            blocks_left: 50,
            window: 50
        }
    );
    assert_eq!(deadline(2_049).blocks_left, 1);
    assert_eq!(deadline(2_050).blocks_left, 0);
    assert_eq!(deadline(2_500).blocks_left, 0);
}

#[test]
fn the_blocks_left_end_where_the_previous_refund_matures() {
    // The refund before this one has a timelock of 2000, so it can confirm
    // from block 2101.
    assert_eq!(
        deadline(&mature(1_900, None, 101), 2_000),
        Some(Deadline {
            blocks_left: 100,
            window: 100
        })
    );
}

#[test]
fn a_transaction_without_a_timelock_has_lost_a_block_of_its_window() {
    // The transaction could have confirmed in the same block as the
    // transaction above it.
    assert_eq!(
        deadline(&mature(0, Some(50), 100), 100),
        Some(Deadline {
            blocks_left: 49,
            window: 50
        })
    );
}

#[test]
fn a_transaction_nothing_else_can_replace_has_no_deadline() {
    // A transaction at the initial timelock, or without a timelock, has no
    // earlier transaction with the same input.
    assert_eq!(next_timelock(&mature(2_000, None, 100)), None);
    assert_eq!(next_timelock(&mature(0, None, 100)), None);
    assert_eq!(next_timelock(&mature(0, Some(50), 100)), Some(50));
}

#[test]
fn the_fee_rate_rises_as_the_blocks_left_run_out() {
    let deadline = |blocks_left: u64| {
        Some(Deadline {
            blocks_left,
            window: 50,
        })
    };
    assert_eq!(confirmation_target(None), 144);
    assert_eq!(confirmation_target(deadline(50)), 50);
    assert_eq!(confirmation_target(deadline(3)), 3);
    assert_eq!(confirmation_target(deadline(0)), 1);
    assert_eq!(
        confirmation_target(Some(Deadline {
            blocks_left: 10_000,
            window: 10_000
        })),
        144
    );

    let rate = FeeRate::from_sat_per_kwu;
    assert_eq!(projected(rate(1_000), None), rate(1_000));
    assert_eq!(projected(rate(1_000), deadline(50)), rate(1_000));
    assert_eq!(projected(rate(1_000), deadline(40)), rate(1_200));
    assert_eq!(projected(rate(1_000), deadline(1)), rate(1_980));
    assert_eq!(projected(rate(1_000), deadline(0)), rate(2_000));
}

#[test]
fn a_leaf_is_exited_unilaterally_only_when_it_covers_the_fees() {
    let (node, refund) = (exit_tx(65_536), exit_tx(65_536));
    let rate = fees::MIN_FEE_RATE;

    assert!(worth_unilateral_exit(
        65_536,
        &[node.clone(), refund.clone()],
        rate
    ));
    assert!(!worth_unilateral_exit(256, &[node, refund], rate));
    assert!(!worth_unilateral_exit(64, &[], rate));
}

#[test]
fn bitcoind_refuses_a_cpfp_child_for_its_fee_or_for_another_reason() {
    assert!(refused_for_its_fee(
        "insufficient fee, rejecting replacement"
    ));
    assert!(refused_for_its_fee("min relay fee not met, 100 < 141"));
    assert!(!refused_for_its_fee("bad-txns-inputs-missingorspent"));
    assert!(!refused_for_its_fee("transaction failed"));
}

#[test]
fn a_cpfp_child_spends_the_anchor_and_signs_its_coins() {
    let parent = exit_tx(10_000);
    let key = SecretKey::from_slice(&[3; 32]).unwrap();
    let coin = coin(&key);
    let fee = cpfp_child_fee(&parent, 1, fees::MIN_FEE_RATE);

    let child = cpfp_child(&parent, &coin, key, fee);

    let anchor_input = child.input.last().unwrap();
    assert_eq!(
        anchor_input.previous_output,
        OutPoint::new(parent.compute_txid(), 1)
    );
    assert!(anchor_input.witness.is_empty());
    let prevouts = [
        TxOut {
            value: Amount::from_sat(coin.value),
            script_pubkey: coin.address.script_pubkey(),
        },
        anchor(),
    ];
    let sighash = SighashCache::new(&child)
        .taproot_key_spend_signature_hash(0, &Prevouts::All(&prevouts), TapSighashType::Default)
        .unwrap();
    let output_key =
        XOnlyPublicKey::from_slice(&prevouts[0].script_pubkey.as_bytes()[2..]).unwrap();
    let signature =
        bitcoin::secp256k1::schnorr::Signature::from_slice(&child.input[0].witness[0]).unwrap();
    Secp256k1::verification_only()
        .verify_schnorr(
            &signature,
            &Message::from_digest(*sighash.as_byte_array()),
            &output_key,
        )
        .unwrap();
    let paid = coin.value - child.output[0].value.to_sat();
    assert!(paid >= fee);
    assert!(paid <= fee + 2);
    assert!(package_weight(&parent, 1) >= parent.weight() + child.weight());
}

#[test]
fn a_replacement_pays_what_bitcoin_core_requires_of_it() {
    let parent = exit_tx(10_000);
    let key = SecretKey::from_slice(&[3; 32]).unwrap();
    let coin = coin(&key);
    let rate = fees::MIN_FEE_RATE;
    let stored = cpfp_child(&parent, &coin, key, cpfp_child_fee(&parent, 1, rate));
    let earlier = ReplacedChild {
        fee_sats: coin.value - stored.output[0].value.to_sat(),
        weight: stored.weight(),
    };
    let weight = cpfp_child_weight(1);
    let relay = fees::fee_sats(rate, weight);
    let replacement = |rate: FeeRate| bump_fee(rate, parent.weight(), 0, weight, Some(earlier));

    // At a rate barely above that of the stored CPFP child, Bitcoin Core
    // requires more than the fee at that rate.
    let barely_above = FeeRate::from_sat_per_kwu(rate.to_sat_per_kwu() + 1);
    let triple = rate.checked_mul(3).unwrap();
    assert_eq!(replacement(barely_above), earlier.fee_sats + relay);
    assert_eq!(replacement(triple), cpfp_child_fee(&parent, 1, triple));
}

struct Stored {
    unilateral_exit_store: PostgresUnilateralExitStore,
    chain: ChainRepository,
    pool: Arc<deadpool_postgres::Pool>,
    _database: crate::postgresql::testing::TestDatabase,
}

impl Stored {
    async fn new() -> Self {
        let database = crate::postgresql::testing::TestDatabase::new().await;
        let pool = Arc::clone(&database.pool);
        Self {
            unilateral_exit_store: PostgresUnilateralExitStore::new(Arc::clone(&pool)),
            chain: ChainRepository::new(Arc::clone(&pool), bitcoin::Network::Regtest),
            pool,
            _database: database,
        }
    }

    async fn block(&self, height: u8, outputs: &[OutPoint], spends: &[(OutPoint, Txid)]) {
        use crate::chain::{AddressUtxo, BlockHeader, SpentTxo, Txo};
        let key = SecretKey::from_slice(&[2; 32]).unwrap();
        let outputs: Vec<AddressUtxo> = outputs
            .iter()
            .map(|outpoint| AddressUtxo {
                address: p2tr(&key),
                utxo: Txo {
                    block_height: u64::from(height),
                    outpoint: *outpoint,
                    tx_out: TxOut {
                        value: Amount::from_sat(100_000),
                        script_pubkey: p2tr(&key).script_pubkey(),
                    },
                },
            })
            .collect();
        let spends: Vec<SpentTxo> = spends
            .iter()
            .map(|(outpoint, spender)| SpentTxo {
                outpoint: *outpoint,
                spending_tx: *spender,
                spending_input_index: 0,
            })
            .collect();
        let header = BlockHeader {
            hash: bitcoin::BlockHash::from_byte_array([height; 32]),
            height: u64::from(height),
        };
        self.chain
            .add_block(&header, &outputs, &spends)
            .await
            .unwrap();
    }

    async fn cpfp_child(&self, parent: &Transaction) -> (OutPoint, Transaction) {
        let wallet_output = OutPoint::new(Txid::from_byte_array([7; 32]), 0);
        self.block(1, &[wallet_output], &[]).await;
        let mut child = exit_tx(500);
        child.input = vec![
            TxIn {
                previous_output: wallet_output,
                ..Default::default()
            },
            TxIn {
                previous_output: OutPoint::new(parent.compute_txid(), 1),
                ..Default::default()
            },
        ];
        self.unilateral_exit_store
            .set_cpfp_child(&parent.compute_txid(), &child)
            .await
            .unwrap();
        (wallet_output, child)
    }

    async fn settle(&self, mature: &[Txid], tip_height: u64) -> HashMap<Txid, Transaction> {
        let mature = mature.iter().copied().collect();
        settle_cpfp_children(
            &self.unilateral_exit_store,
            &self.chain,
            &mature,
            tip_height,
        )
        .await
        .unwrap()
    }

    async fn recorded_spends(&self) -> i64 {
        let client = self.pool.get().await.unwrap();
        let sql = "SELECT COUNT(*) FROM brz_ssp_onchain_wallet_spends";
        let row = crate::postgresql::query_one(&client, sql, &[]).await;
        row.unwrap().get(0)
    }
}

#[tokio::test]
async fn a_transaction_keeps_the_cpfp_child_stored_for_it() {
    let stored = Stored::new().await;
    let parent = exit_tx(1_000);
    let txid = parent.compute_txid();
    let (wallet_output, child) = stored.cpfp_child(&parent).await;

    assert!(
        stored
            .unilateral_exit_store
            .set_cpfp_child(&txid, &child)
            .await
            .is_err()
    );
    let to_broadcast = stored.settle(&[txid], 1).await;
    assert_eq!(to_broadcast, [(txid, child.clone())].into_iter().collect());
    assert_eq!(stored.recorded_spends().await, 1);

    let mut replacement = child.clone();
    replacement.output[0].value = Amount::from_sat(400);
    let unknown = Txid::from_byte_array([0xee; 32]);
    let unilateral_exit_store = &stored.unilateral_exit_store;
    assert!(
        unilateral_exit_store
            .replace_cpfp_child(&txid, &unknown, &replacement)
            .await
            .is_err()
    );
    unilateral_exit_store
        .replace_cpfp_child(&txid, &child.compute_txid(), &replacement)
        .await
        .unwrap();
    let to_broadcast = stored.settle(&[txid], 1).await;
    assert_eq!(
        to_broadcast,
        [(txid, replacement.clone())].into_iter().collect()
    );
    let client = stored.pool.get().await.unwrap();
    let sql = "SELECT spending_txid FROM brz_ssp_onchain_wallet_spends";
    let rows = crate::postgresql::query(&client, sql, &[]).await.unwrap();
    let spending_txids: Vec<String> = rows.iter().map(|row| row.get(0)).collect();
    assert_eq!(spending_txids, [replacement.compute_txid().to_string()]);
    assert_eq!(replacement.input[0].previous_output, wallet_output);
}

#[tokio::test]
async fn a_cpfp_child_is_deleted_once_its_transaction_is_not_among_the_mature_transactions() {
    let stored = Stored::new().await;
    let parent = exit_tx(1_000);
    stored.cpfp_child(&parent).await;

    // The transaction's input is spent: the transaction confirmed with
    // another CPFP child, or another transaction with the same input
    // confirmed.
    assert!(stored.settle(&[], 1).await.is_empty());

    assert!(
        stored
            .unilateral_exit_store
            .cpfp_children()
            .await
            .unwrap()
            .is_empty()
    );
    assert_eq!(stored.recorded_spends().await, 0);
}

#[tokio::test]
async fn a_cpfp_child_is_deleted_once_another_transaction_spent_its_wallet_output() {
    let stored = Stored::new().await;
    let parent = exit_tx(1_000);
    let (wallet_output, _) = stored.cpfp_child(&parent).await;

    let another = Txid::from_byte_array([0xee; 32]);
    stored.block(2, &[], &[(wallet_output, another)]).await;

    assert!(stored.settle(&[parent.compute_txid()], 2).await.is_empty());
    assert_eq!(stored.recorded_spends().await, 0);
}

#[tokio::test]
async fn a_cpfp_child_is_deleted_once_its_wallet_output_left_the_chain() {
    let stored = Stored::new().await;
    // The chain record's first block, which the chain monitor never undoes.
    stored.block(0, &[], &[]).await;
    let parent = exit_tx(1_000);
    stored.cpfp_child(&parent).await;

    let block = bitcoin::BlockHash::from_byte_array([1; 32]);
    stored.chain.undo_block(block).await.unwrap();

    assert!(stored.settle(&[parent.compute_txid()], 0).await.is_empty());
    assert_eq!(stored.recorded_spends().await, 0);
}

#[tokio::test]
async fn a_cpfp_child_that_confirmed_is_kept_until_no_reorg_undoes_it() {
    let stored = Stored::new().await;
    let parent = exit_tx(1_000);
    let (wallet_output, child) = stored.cpfp_child(&parent).await;
    stored
        .block(2, &[], &[(wallet_output, child.compute_txid())])
        .await;

    // The transaction confirmed with this CPFP child, so the transaction is
    // not among `mature`.
    assert!(stored.settle(&[], 2).await.is_empty());
    assert_eq!(
        stored
            .unilateral_exit_store
            .cpfp_children()
            .await
            .unwrap()
            .len(),
        1
    );
    assert_eq!(stored.recorded_spends().await, 1);

    let deep = 2 + CONFLICT_CONFIRMATIONS.cast_unsigned() - 1;
    assert!(stored.settle(&[], deep).await.is_empty());
    assert!(
        stored
            .unilateral_exit_store
            .cpfp_children()
            .await
            .unwrap()
            .is_empty()
    );
}

#[test]
fn a_cpfp_child_stays_within_the_weight_bitcoin_core_relays() {
    let most = max_cpfp_child_inputs();
    assert!(most >= 1);
    assert!(cpfp_child_weight(most) <= Weight::from_vb_unchecked(1000));
    assert!(cpfp_child_weight(most + 1) > Weight::from_vb_unchecked(1000));
}
