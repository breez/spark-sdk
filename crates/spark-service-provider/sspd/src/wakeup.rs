use std::sync::Arc;

use tokio::sync::Notify;

#[derive(Clone, Debug, Default)]
pub struct Wakeup(Arc<Notify>);

impl Wakeup {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Wakes one waiter. With none waiting, it leaves a wake for the next `waited`
    /// to take, and further wakes before then add nothing.
    pub fn wake(&self) {
        self.0.notify_one();
    }

    pub async fn waited(&self) {
        self.0.notified().await;
    }
}

#[cfg(test)]
mod tests;
