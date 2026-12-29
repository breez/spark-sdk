use super::*;
use bitcoin::{
    Amount, OutPoint, ScriptBuf, Sequence, Transaction, TxIn, TxOut, Txid, Witness,
    absolute::LockTime, transaction::Version,
};

fn test_secret_key_bytes() -> Vec<u8> {
    vec![1u8; 32]
}

fn signer_p2wpkh_script() -> ScriptBuf {
    let secp = Secp256k1::new();
    let sk = SecretKey::from_slice(&test_secret_key_bytes()).unwrap();
    let cpk = bitcoin::CompressedPublicKey(sk.public_key(&secp));
    ScriptBuf::new_p2wpkh(&cpk.wpubkey_hash())
}

fn dummy_txin(vout: u32) -> TxIn {
    TxIn {
        previous_output: OutPoint {
            txid: Txid::all_zeros(),
            vout,
        },
        script_sig: ScriptBuf::new(),
        sequence: Sequence::ENABLE_RBF_NO_LOCKTIME,
        witness: Witness::new(),
    }
}

fn empty_psbt(n: u32) -> bitcoin::Psbt {
    let tx = Transaction {
        version: Version::TWO,
        lock_time: LockTime::ZERO,
        input: (0..n).map(dummy_txin).collect(),
        output: vec![TxOut {
            value: Amount::from_sat(1_000),
            script_pubkey: signer_p2wpkh_script(),
        }],
    };
    bitcoin::Psbt::from_unsigned_tx(tx).unwrap()
}

fn set_finalized_anchor(input: &mut bitcoin::psbt::Input) {
    input.witness_utxo = Some(TxOut {
        value: Amount::ZERO,
        script_pubkey: ScriptBuf::from(vec![0x51, 0x02, 0x4e, 0x73]),
    });
    input.final_script_witness = Some(Witness::new());
}

#[macros::async_test_all]
async fn single_key_missing_witness_utxo_errors() {
    let psbt = empty_psbt(1);
    let signer = SingleKeySigner::new(test_secret_key_bytes()).unwrap();
    let res = signer.sign_psbt(psbt.serialize()).await;
    assert!(res.is_err(), "expected error for missing witness_utxo");
}

#[macros::async_test_all]
async fn single_key_unsupported_script_type_errors() {
    let mut psbt = empty_psbt(1);
    let p2wsh = ScriptBuf::new_p2wsh(&bitcoin::WScriptHash::from_byte_array([2u8; 32]));
    psbt.inputs[0].witness_utxo = Some(TxOut {
        value: Amount::from_sat(5_000),
        script_pubkey: p2wsh,
    });
    let signer = SingleKeySigner::new(test_secret_key_bytes()).unwrap();
    let res = signer.sign_psbt(psbt.serialize()).await;
    assert!(res.is_err(), "expected error for unsupported script type");
}

#[macros::async_test_all]
async fn single_key_signs_p2wpkh_and_skips_anchor() {
    let mut psbt = empty_psbt(2);
    psbt.inputs[0].witness_utxo = Some(TxOut {
        value: Amount::from_sat(10_000),
        script_pubkey: signer_p2wpkh_script(),
    });
    set_finalized_anchor(&mut psbt.inputs[1]);

    let signer = SingleKeySigner::new(test_secret_key_bytes()).unwrap();
    let signed_bytes = signer.sign_psbt(psbt.serialize()).await.unwrap();
    let out_psbt = bitcoin::Psbt::deserialize(&signed_bytes).unwrap();

    let funding_witness = out_psbt.inputs[0]
        .final_script_witness
        .as_ref()
        .expect("funding input should be finalized");
    assert_eq!(funding_witness.len(), 2, "P2WPKH witness is [sig, pubkey]");
    assert!(out_psbt.inputs[1].final_script_witness.is_some());
}
