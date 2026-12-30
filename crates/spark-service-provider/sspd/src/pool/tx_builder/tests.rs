use super::*;
use bitcoin::{Network, OutPoint, Txid, hashes::Hash, key::Secp256k1};

const ONE_SAT_PER_VB: FeeRate = FeeRate::from_sat_per_vb_u32(1);

fn test_utxo(value: u64, index: u8) -> Utxo {
    let secp = Secp256k1::new();
    let sk = SecretKey::from_slice(&[index.saturating_add(1); 32]).unwrap();
    let pk = sk.public_key(&secp);
    let addr = Address::p2tr(&secp, pk.x_only_public_key().0, None, Network::Regtest);
    Utxo {
        outpoint: OutPoint {
            txid: Txid::from_byte_array([index; 32]),
            vout: 0,
        },
        value,
        block_height: 100,
        address: addr,
    }
}

fn key_fn(
    secp: &Secp256k1<bitcoin::secp256k1::All>,
) -> impl Fn(&Address) -> Result<SecretKey, TxBuildError> + '_ {
    move |addr: &Address| {
        for i in 1..=10u8 {
            let sk = SecretKey::from_slice(&[i; 32]).unwrap();
            let a = Address::p2tr(
                secp,
                sk.public_key(secp).x_only_public_key().0,
                None,
                Network::Regtest,
            );
            if a == *addr {
                return Ok(sk);
            }
        }
        Err(TxBuildError::Signing("unknown address".into()))
    }
}

fn make_addr(secp: &Secp256k1<bitcoin::secp256k1::All>, byte: u8) -> Address {
    let sk = SecretKey::from_slice(&[byte; 32]).unwrap();
    Address::p2tr(
        secp,
        sk.public_key(secp).x_only_public_key().0,
        None,
        Network::Regtest,
    )
}

#[test]
fn a_funding_tx_pays_each_destination_and_the_change() {
    let secp = Secp256k1::new();
    let inputs = vec![test_utxo(10_000, 1)];
    let destinations = vec![DepositOutput {
        address: make_addr(&secp, 0xAA),
        amount: 5000,
    }];
    let change_addr = make_addr(&secp, 0xCC);

    let tx = build_funding_tx(
        &inputs,
        &destinations,
        &change_addr,
        ONE_SAT_PER_VB,
        &key_fn(&secp),
    )
    .unwrap();

    assert_eq!(tx.output[0].value.to_sat(), 5000);
    let fee = 10_000 - tx.output.iter().map(|o| o.value.to_sat()).sum::<u64>();
    assert_eq!(
        fee,
        fees::fee_sats(ONE_SAT_PER_VB, fees::p2tr_tx_weight(1, 2))
    );
}

#[test]
fn a_funding_tx_keeps_a_change_output_when_the_coins_only_just_cover_it() {
    let secp = Secp256k1::new();
    let destinations = vec![DepositOutput {
        address: make_addr(&secp, 0xAA),
        amount: 5000,
    }];
    let need = funding_need(&destinations, 1, ONE_SAT_PER_VB);
    let tx = build_funding_tx(
        &[test_utxo(need, 1)],
        &destinations,
        &make_addr(&secp, 0xCC),
        ONE_SAT_PER_VB,
        &key_fn(&secp),
    )
    .unwrap();

    assert_eq!(tx.output.len(), 2);
    assert_eq!(tx.output[1].value.to_sat(), fees::P2TR_DUST_SATS);
}

#[test]
fn a_bump_pays_for_its_parent_to_reach_the_rate() {
    let rate = FeeRate::from_sat_per_vb_u32(10);
    let parent_weight = fees::p2tr_tx_weight(1, 2);
    let parent_fee = fees::fee_sats(ONE_SAT_PER_VB, parent_weight);

    let fee = bump_fee(rate, parent_weight, parent_fee, bump_tx_weight(1), None);

    assert_eq!(
        parent_fee + fee,
        fees::fee_sats(rate, parent_weight.checked_add(bump_tx_weight(1)).unwrap())
    );
}

#[test]
fn a_bump_is_due_once_the_rate_wanted_is_a_sat_per_vbyte_higher() {
    let paid = FeeRate::from_sat_per_vb_u32(10);
    let a_sat_per_vbyte_more = FeeRate::from_sat_per_vb_u32(11);
    let just_short = FeeRate::from_sat_per_kwu(a_sat_per_vbyte_more.to_sat_per_kwu() - 1);

    assert!(!bump_due(paid, just_short));
    assert!(bump_due(paid, a_sat_per_vbyte_more));
}

#[test]
fn a_bump_replacing_another_pays_more_than_it() {
    let parent_weight = fees::p2tr_tx_weight(1, 2);
    let parent_fee = fees::fee_sats(ONE_SAT_PER_VB, parent_weight);
    let earlier = ReplacedChild {
        fee_sats: bump_fee(
            FeeRate::from_sat_per_vb_u32(10),
            parent_weight,
            parent_fee,
            bump_tx_weight(1),
            None,
        ),
        weight: bump_tx_weight(1),
    };

    let fee = bump_fee(
        FeeRate::from_sat_per_vb_u32(10),
        parent_weight,
        parent_fee,
        bump_tx_weight(1),
        Some(earlier),
    );

    assert!(fee >= earlier.fee_sats + fees::fee_sats(fees::MIN_FEE_RATE, bump_tx_weight(1)));
}

#[test]
fn a_heavier_bump_replacing_another_pays_a_higher_rate_than_it() {
    let parent_weight = fees::p2tr_tx_weight(1, 2);
    let parent_fee = fees::fee_sats(ONE_SAT_PER_VB, parent_weight);
    let earlier = ReplacedChild {
        fee_sats: bump_fee(
            FeeRate::from_sat_per_vb_u32(200),
            parent_weight,
            parent_fee,
            bump_tx_weight(1),
            None,
        ),
        weight: bump_tx_weight(1),
    };
    let weight = bump_tx_weight(5);

    let fee = bump_fee(
        FeeRate::from_sat_per_vb_u32(20),
        parent_weight,
        parent_fee,
        weight,
        Some(earlier),
    );

    let rate = |fee: u64, weight: Weight| fee * 1000 / weight.to_vbytes_ceil();
    assert!(rate(fee, weight) > rate(earlier.fee_sats, earlier.weight));
}

#[test]
fn a_bump_spends_the_change_and_extra_coins_to_one_output() {
    let secp = Secp256k1::new();
    let change = test_utxo(2_000, 1);
    let extra = [test_utxo(3_000, 2)];

    let tx = build_bump_tx(
        &change,
        &extra,
        &make_addr(&secp, 0xDD),
        700,
        &key_fn(&secp),
    )
    .unwrap();

    assert_eq!(tx.input.len(), 2);
    assert_eq!(tx.input[0].previous_output, change.outpoint);
    assert_eq!(tx.output.len(), 1);
    assert_eq!(tx.output[0].value.to_sat(), 4_300);
}

#[test]
fn test_insufficient_funds() {
    let secp = Secp256k1::new();
    let inputs = vec![test_utxo(1000, 1)];
    let destinations = vec![DepositOutput {
        address: make_addr(&secp, 0xAA),
        amount: 5000,
    }];
    let change_addr = make_addr(&secp, 0xCC);
    let result = build_funding_tx(
        &inputs,
        &destinations,
        &change_addr,
        ONE_SAT_PER_VB,
        &key_fn(&secp),
    );
    assert!(matches!(
        result,
        Err(TxBuildError::InsufficientFunds { .. })
    ));
}
