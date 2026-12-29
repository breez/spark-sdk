use super::*;
use bitcoin::{Transaction, consensus::encode::serialize_hex};

use macros::async_test_all;

#[cfg(feature = "browser-tests")]
wasm_bindgen_test::wasm_bindgen_test_configure!(run_in_browser);

/// Chain service that always answers `get_transaction_hex` with the same
/// hex. Every other method is unreachable in these tests.
struct FixedTxChainService {
    tx_hex: String,
}

#[macros::async_trait]
impl BitcoinChainService for FixedTxChainService {
    async fn get_address_utxos(&self, _address: String) -> Result<Vec<Utxo>, ChainServiceError> {
        unreachable!()
    }

    async fn get_address_txos(&self, _address: String) -> Result<Vec<Utxo>, ChainServiceError> {
        unreachable!()
    }

    async fn get_transaction_status(&self, _txid: String) -> Result<TxStatus, ChainServiceError> {
        unreachable!()
    }

    async fn get_transaction_hex(&self, _txid: String) -> Result<String, ChainServiceError> {
        Ok(self.tx_hex.clone())
    }

    async fn get_outspend(&self, _txid: String, _vout: u32) -> Result<Outspend, ChainServiceError> {
        unreachable!()
    }

    async fn broadcast_transaction(&self, _tx: String) -> Result<(), ChainServiceError> {
        unreachable!()
    }

    async fn recommended_fees(&self) -> Result<RecommendedFees, ChainServiceError> {
        unreachable!()
    }

    async fn tip_height(&self) -> Result<u32, ChainServiceError> {
        unreachable!()
    }
}

fn test_tx() -> Transaction {
    Transaction {
        version: bitcoin::transaction::Version::TWO,
        lock_time: bitcoin::absolute::LockTime::ZERO,
        input: vec![],
        output: vec![bitcoin::TxOut {
            value: bitcoin::Amount::from_sat(1234),
            script_pubkey: bitcoin::ScriptBuf::new(),
        }],
    }
}

fn validating_service(tx_hex: &str) -> ValidatingChainService {
    ValidatingChainService::new(Arc::new(FixedTxChainService {
        tx_hex: tx_hex.to_string(),
    }))
}

#[async_test_all]
async fn test_passes_through_a_matching_tx() {
    let tx = test_tx();
    let tx_hex = serialize_hex(&tx);
    let service = validating_service(&tx_hex);

    let result = service
        .get_transaction_hex(tx.compute_txid().to_string())
        .await
        .unwrap();
    assert_eq!(result, tx_hex);
}

#[async_test_all]
async fn test_rejects_a_substituted_tx() {
    let service = validating_service(&serialize_hex(&test_tx()));

    let other_txid = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    let err = service
        .get_transaction_hex(other_txid.to_string())
        .await
        .unwrap_err();
    assert!(
        matches!(&err, ChainServiceError::Generic(m) if m.contains("integrity")),
        "unexpected error: {err:?}"
    );
}

#[async_test_all]
async fn test_rejects_invalid_hex() {
    let service = validating_service("not-a-transaction");
    let err = service
        .get_transaction_hex(
            "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa".to_string(),
        )
        .await
        .unwrap_err();
    assert!(
        matches!(&err, ChainServiceError::Generic(m) if m.contains("invalid transaction hex")),
        "unexpected error: {err:?}"
    );
}
