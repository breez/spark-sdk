use std::sync::atomic::{AtomicUsize, Ordering};

use macros::async_test_all;

use super::*;

/// Counts `headers` vs `headers_refresh` calls and tags its emitted header
/// with `name`, so tests can assert which method ran and how the merge
/// resolves collisions.
#[derive(Default)]
struct CountingProvider {
    name: String,
    headers_calls: AtomicUsize,
    refresh_calls: AtomicUsize,
}

impl CountingProvider {
    fn new(name: &str) -> Self {
        Self {
            name: name.to_string(),
            ..Default::default()
        }
    }
}

#[macros::async_trait]
impl HeaderProvider for CountingProvider {
    async fn headers(&self) -> Result<HashMap<String, String>, HeaderProviderError> {
        self.headers_calls.fetch_add(1, Ordering::SeqCst);
        Ok(HashMap::from([("x-who".to_string(), self.name.clone())]))
    }
}

#[async_test_all]
async fn default_headers_refresh_delegates_to_headers() {
    let provider = CountingProvider::new("a");
    provider.headers_refresh().await.unwrap();
    assert_eq!(provider.headers_calls.load(Ordering::SeqCst), 1);
    assert_eq!(provider.refresh_calls.load(Ordering::SeqCst), 0);
}

#[async_test_all]
async fn combined_headers_refresh_fans_out_to_children() {
    let a = Arc::new(CountingProvider::new("a"));
    let b = Arc::new(CountingProvider::new("b"));
    let combined = CombinedHeaderProvider::new(vec![a.clone(), b.clone()]);

    combined.headers_refresh().await.unwrap();

    // Neither child overrides headers_refresh, so each falls back to headers.
    assert_eq!(a.headers_calls.load(Ordering::SeqCst), 1);
    assert_eq!(b.headers_calls.load(Ordering::SeqCst), 1);
}
