use bitcoin::secp256k1::{Message, XOnlyPublicKey, schnorr::Signature};
use bitcoin::{Network, Txid};
use spark::signer::{DefaultSigner, SparkSignerAdapter};

use super::*;

fn signer() -> SparkSignerAdapter {
    let signer = DefaultSigner::new(&[7; 32], spark::Network::Regtest).unwrap();
    SparkSignerAdapter::new(Arc::new(signer))
}

async fn refund_output(
    signer: &dyn SparkSigner,
    leaf: &str,
    paid: &str,
    value: u64,
) -> RefundOutput {
    let key = signer
        .get_public_key_for_leaf(&paid.parse().unwrap())
        .await
        .unwrap();
    let script_pubkey = ScriptBuf::new_p2tr(&Secp256k1::new(), key.x_only_public_key().0, None);
    RefundOutput {
        node_id: leaf.parse().unwrap(),
        outpoint: OutPoint::new(Txid::hash(leaf.as_bytes()), 0),
        output: TxOut {
            value: Amount::from_sat(value),
            script_pubkey,
        },
        height: 100,
    }
}

fn destination() -> Address {
    let key = XOnlyPublicKey::from_slice(&[2; 32]).unwrap();
    Address::p2tr(&Secp256k1::new(), key, None, Network::Regtest)
}

#[tokio::test]
async fn a_sweep_signs_for_each_output_with_its_leafs_signing_key() {
    let signer = signer();
    let claimed = refund_output(&signer, "claimed", "claimed", 10_000).await;
    let pooled = refund_output(&signer, "pooled", "deposit", 20_000).await;
    let elsewhere = refund_output(&signer, "stray", "another", 30_000).await;

    // The SSP signs for the leaf `pooled` with the key derived from `deposit`,
    // and for every other leaf with the key derived from its own id.
    let ids = HashMap::from([("pooled".to_string(), "deposit".to_string())]);
    let mut inputs = Vec::new();
    for output in [&claimed, &pooled] {
        let id = signing_id(&signer, &ids, output).await.unwrap().unwrap();
        inputs.push((output.clone(), id));
    }
    assert_eq!(inputs[0].1, "claimed".parse().unwrap());
    assert_eq!(inputs[1].1, "deposit".parse().unwrap());
    assert_eq!(signing_id(&signer, &ids, &elsewhere).await.unwrap(), None);

    let rate = fees::MIN_FEE_RATE;
    let (value, fee) = swept_value(&inputs, rate).unwrap();
    let mut transaction = sweep_transaction(&inputs, &destination(), value);
    sign(&signer, &mut transaction, &inputs).await.unwrap();

    assert_eq!(fee, fees::fee_sats(rate, transaction.weight()));
    assert_eq!(value, 30_000 - fee);
    let prevouts: Vec<TxOut> = inputs.iter().map(|(o, _)| o.output.clone()).collect();
    let mut sighashes = SighashCache::new(&transaction);
    for (index, prevout) in prevouts.iter().enumerate() {
        let sighash = sighashes
            .taproot_key_spend_signature_hash(
                index,
                &Prevouts::All(&prevouts),
                TapSighashType::Default,
            )
            .unwrap();
        let key = XOnlyPublicKey::from_slice(&prevout.script_pubkey.as_bytes()[2..]).unwrap();
        let signature = Signature::from_slice(&transaction.input[index].witness[0]).unwrap();
        Secp256k1::verification_only()
            .verify_schnorr(
                &signature,
                &Message::from_digest(*sighash.as_byte_array()),
                &key,
            )
            .unwrap();
    }
}

#[tokio::test]
async fn an_output_is_swept_only_when_it_is_worth_the_fee() {
    let signer = signer();
    let rate = fees::MIN_FEE_RATE;
    let small = refund_output(&signer, "small", "small", 50).await;
    let large = refund_output(&signer, "large", "large", 10_000).await;
    assert!(!pays_for_itself(&small, rate));
    assert!(pays_for_itself(&large, rate));

    // The output is worth more than the fee for its input, but a sweep of it
    // alone would have an output below dust.
    let alone = refund_output(&signer, "alone", "alone", 200).await;
    assert!(pays_for_itself(&alone, rate));
    let inputs = [(alone, "alone".parse().unwrap())];
    assert!(swept_value(&inputs, rate).is_none());
}
