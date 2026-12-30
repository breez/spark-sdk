use super::*;

#[tokio::test]
async fn a_nudge_raised_before_the_wait_is_kept() {
    let wakeup = Wakeup::new();
    wakeup.wake();
    wakeup.waited().await;
}

#[tokio::test]
async fn nudges_coalesce() {
    let wakeup = Wakeup::new();
    wakeup.wake();
    wakeup.wake();
    wakeup.waited().await;
    assert!(
        tokio::time::timeout(std::time::Duration::from_millis(50), wakeup.waited())
            .await
            .is_err()
    );
}

#[tokio::test]
async fn a_clone_wakes_the_same_worker() {
    let wakeup = Wakeup::new();
    let waiter = wakeup.clone();
    let handle = tokio::spawn(async move { waiter.waited().await });
    for _ in 0..100 {
        wakeup.wake();
        if handle.is_finished() {
            break;
        }
        tokio::task::yield_now().await;
    }
    handle.await.expect("the clone's nudge woke the waiter");
}
