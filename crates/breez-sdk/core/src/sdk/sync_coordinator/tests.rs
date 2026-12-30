use macros::async_test_all;
use platform_utils::time::Duration;

use super::*;

#[cfg(feature = "browser-tests")]
wasm_bindgen_test::wasm_bindgen_test_configure!(run_in_browser);

#[async_test_all]
async fn a_caller_dropped_mid_sync_does_not_block_later_syncs() {
    let coordinator = SyncCoordinator::new();
    let (release, held) = oneshot::channel::<()>();
    // Stands in for the runtime loop: holds the first sync until released,
    // and replies to the rest at once.
    let mut requests = coordinator.subscribe();
    platform_utils::spawn(async move {
        let mut held = Some(held);
        while let Ok(request) = requests.recv().await {
            if let Some(held) = held.take() {
                let _ = held.await;
            }
            request.reply(None).await;
        }
    });

    let dropped = tokio::time::timeout(
        Duration::from_millis(50),
        coordinator.trigger_sync_and_wait(SyncType::Full, true),
    )
    .await;
    assert!(dropped.is_err(), "the held sync outlasts the timeout");
    release.send(()).unwrap();

    tokio::time::timeout(
        Duration::from_secs(2),
        coordinator.trigger_sync_and_wait(SyncType::Full, true),
    )
    .await
    .expect("a sync after the dropped caller completes")
    .unwrap();
}
