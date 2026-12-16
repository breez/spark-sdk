/// Configuration for the Flashnet Orchestra (cross-chain) API.
///
/// `base_url` and `api_key` are fetched at connect time from Breez server so
/// the key can be rotated and revoked without an SDK release. The key is
/// intentionally omitted from `Debug` output.
#[derive(Clone)]
pub struct OrchestraConfig {
    pub base_url: String,
    pub api_key: String,
}

impl std::fmt::Debug for OrchestraConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OrchestraConfig")
            .field("base_url", &self.base_url)
            .field("api_key", &"<redacted>")
            .finish()
    }
}
