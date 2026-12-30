use std::sync::Arc;

use macros::async_test_all;

use super::SynchronousTokenOutputService;
use crate::Network;
use crate::operator::testing::unroutable_operator_pool;
use crate::signer::{SparkSigner, SparkSignerAdapter, create_test_signer};
use crate::token::tests::{create_token_outputs, future_refresh_start};
use crate::token::{InMemoryTokenOutputStore, ReservationTarget, TokenOutputStore};

#[cfg(feature = "browser-tests")]
wasm_bindgen_test::wasm_bindgen_test_configure!(run_in_browser);

async fn service_over(store: Arc<InMemoryTokenOutputStore>) -> SynchronousTokenOutputService {
    let signer: Arc<dyn SparkSigner> =
        Arc::new(SparkSignerAdapter::new(Arc::new(create_test_signer())));
    let operator_pool = unroutable_operator_pool(&signer).await;
    SynchronousTokenOutputService::new(Network::Regtest, operator_pool, store, signer)
}

async fn short_token(service: &SynchronousTokenOutputService, amount: u128) -> Option<String> {
    let target = ReservationTarget::MinTotalValue(amount);
    service
        .first_unaffordable_target(&[("token-1".to_string(), target)])
        .await
        .unwrap()
}

#[async_test_all]
async fn a_token_the_wallet_holds_none_of_is_short() {
    let service = service_over(Arc::new(InMemoryTokenOutputStore::default())).await;

    assert_eq!(short_token(&service, 1).await.as_deref(), Some("token-1"));
}

#[async_test_all]
async fn a_token_is_short_only_above_its_balance() {
    let store = Arc::new(InMemoryTokenOutputStore::default());
    let refresh_start = future_refresh_start(store.as_ref()).await;
    store
        .set_tokens_outputs(&create_token_outputs(1, vec![2, 3]), refresh_start)
        .await
        .unwrap();
    let service = service_over(store).await;

    assert_eq!(short_token(&service, 5).await, None);
    assert_eq!(short_token(&service, 6).await.as_deref(), Some("token-1"));
}
