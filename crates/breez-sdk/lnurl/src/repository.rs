use lnurl_models::ListMetadataMetadata;

use crate::user::User;
use crate::zap::Zap;

#[derive(Debug, thiserror::Error)]
pub enum LnurlRepositoryError {
    #[error("name taken")]
    NameTaken,
    /// The name is held for the pubkey that released it, and no one else may
    /// register it.
    #[error("name reserved")]
    NameReserved,
    #[error("source user does not own this username")]
    SourceNotOwner,
    /// The signed statement authorizing this request has already been acted on.
    #[error("statement already used")]
    StatementAlreadyUsed,
    /// The pubkey has registered as many addresses as its limit allows inside
    /// the counting window.
    #[error("registration limit exceeded")]
    RegistrationLimitExceeded,
    #[error("database error: {0}")]
    General(anyhow::Error),
}

/// A cap on the successful registrations one pubkey may perform in one domain
/// inside a rolling window.
#[derive(Debug, Clone, Copy)]
pub struct RegistrationLimit {
    pub max_per_window: u32,
    pub window_secs: u64,
}

impl RegistrationLimit {
    /// The production window: one rolling day.
    pub const DAY_SECS: u64 = 86_400;

    pub fn daily(max_per_window: u32) -> Self {
        Self {
            max_per_window,
            window_secs: Self::DAY_SECS,
        }
    }
}

pub struct LnurlSenderComment {
    pub comment: String,
    pub payment_hash: String,
    pub user_pubkey: String,
    pub updated_at: i64,
}

#[derive(Debug, Clone)]
pub struct Invoice {
    pub payment_hash: String,
    pub user_pubkey: String,
    pub invoice: String,
    pub preimage: Option<String>,
    pub invoice_expiry: i64,
    pub created_at: i64,
    pub updated_at: i64,
    /// The domain this invoice was created for, if any.
    pub domain: Option<String>,
    /// The domain the invoice was requested on. It is another domain than
    /// `domain` when the server rewrote the request.
    pub actual_domain: Option<String>,
    /// The username the invoice was requested for.
    pub username: Option<String>,
    /// Amount received in satoshis (from the HTLC). NULL when unknown.
    pub amount_received_sat: Option<i64>,
    /// The partner fee the invoice was priced with, which the user does not
    /// receive. NULL for an invoice priced without one.
    pub fee_sat: Option<i64>,
}

#[derive(Debug, Clone)]
pub struct PendingZapReceipt {
    pub payment_hash: String,
    pub created_at: i64,
    pub retry_count: i32,
    pub next_retry_at: i64,
}

#[derive(Debug, Clone)]
pub struct DomainConfig {
    pub domain: String,
    /// The domain's own Breez API key, if set.
    pub api_key: Option<String>,
    /// The cached partner JWT if one has been fetched and persisted.
    pub jwt: Option<String>,
    /// Hex SHA-256 of the api key `jwt` was fetched with. Unset for a token
    /// persisted without one.
    pub jwt_key_hash: Option<String>,
    /// Whether the domain's invoices carry its partner fee.
    pub quote_receives: bool,
}

#[derive(Debug, Clone)]
pub struct DomainAliasConfig {
    pub domain: String,
    /// The domain the server handles requests for `domain` as.
    pub target_domain: String,
    /// Whether usernames are registered or held under `domain` itself.
    pub has_names: bool,
}

/// How often expired signed-message claims are pruned.
const CLAIM_CLEANUP_INTERVAL: std::time::Duration = std::time::Duration::from_hours(1);

/// Start the background pruner for expired signed-message claims and for
/// registration-log rows that have aged out of the counting window.
///
/// A claim only needs to outlive the window in which its message's timestamp is
/// still accepted. Registration rows are pruned on `registration_limit`'s own
/// window: pruning sooner would hand back quota the count still charges for.
/// With no limit, nothing writes new rows, and the default window clears what
/// an earlier run left behind.
pub fn start_claim_cleanup_processor<DB>(db: DB, registration_limit: Option<RegistrationLimit>)
where
    DB: LnurlRepository + Send + Sync + 'static,
{
    let registration_window =
        registration_limit.map_or(RegistrationLimit::DAY_SECS, |limit| limit.window_secs);
    tokio::spawn(async move {
        let mut interval = tokio::time::interval(CLAIM_CLEANUP_INTERVAL);
        loop {
            interval.tick().await;
            let now = crate::time::now();
            match db.delete_expired_signed_messages(now).await {
                Ok(0) => {}
                Ok(count) => tracing::debug!("pruned {count} expired signed-message claims"),
                Err(e) => tracing::error!("failed to prune signed-message claims: {e}"),
            }
            // A window too long to express prunes nothing, which is the
            // side to fail on: the count keeps charging for every row.
            let cutoff = now.saturating_sub(i64::try_from(registration_window).unwrap_or(i64::MAX));
            match db.delete_old_registrations(cutoff).await {
                Ok(0) => {}
                Ok(count) => tracing::debug!("pruned {count} old registration-log rows"),
                Err(e) => tracing::error!("failed to prune the registration log: {e}"),
            }
        }
    });
}

/// The statement an action records as acted on, so the signature that
/// authorized it cannot authorize a second one.
pub struct StatementClaim<'a> {
    pub hash: &'a [u8],
    /// When the row may be pruned.
    pub expires_at: i64,
}

/// What stands between a name and whoever wants to register it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NameStatus {
    /// No one owns the name and no one holds it.
    Free,
    /// A pubkey owns the name now.
    Taken,
    /// The name is held for the pubkey that gave it up, who alone may register
    /// it again.
    Reserved,
}

/// Who a username moves between, and what the target's row says afterwards.
pub struct TransferRequest<'a> {
    pub domain: &'a str,
    pub from_pubkey: &'a str,
    pub to_pubkey: &'a str,
    pub username: &'a str,
    pub description: Option<&'a str>,
}

#[async_trait::async_trait]
pub trait LnurlRepository {
    /// Delete `pubkey`'s row in `domain`, but only while it still holds `name`,
    /// and hold `name` for it. Returns whether a row was removed.
    ///
    /// `name` is part of the condition so the caller's authorization check and
    /// the delete cannot disagree: a row that changed name in between is left
    /// alone rather than deleted on the strength of a stale read. The caller
    /// reads before deleting, so `false` means the row changed in between.
    async fn delete_user(
        &self,
        domain: &str,
        pubkey: &str,
        name: &str,
    ) -> Result<bool, LnurlRepositoryError>;
    async fn get_user_by_name(
        &self,
        domain: &str,
        name: &str,
    ) -> Result<Option<User>, LnurlRepositoryError>;
    async fn get_user_by_pubkey(
        &self,
        domain: &str,
        pubkey: &str,
    ) -> Result<Option<User>, LnurlRepositoryError>;

    /// Give `user.pubkey` the name it asks for, releasing whichever name it
    /// holds now.
    ///
    /// Returns [`LnurlRepositoryError::NameReserved`] if the name is held for
    /// another pubkey, and clears the reservation when `user.pubkey` is the one
    /// it is held for.
    ///
    /// With a `limit`, a registration that changes the held name counts against
    /// it and is refused with
    /// [`LnurlRepositoryError::RegistrationLimitExceeded`] once the pubkey has
    /// used up its window on this domain. Re-registering the held name (e.g. a
    /// description update) never counts, and a refused registration leaves no
    /// trace.
    async fn upsert_user(
        &self,
        user: &User,
        limit: Option<RegistrationLimit>,
    ) -> Result<(), LnurlRepositoryError>;

    /// Whether `name` in `domain` is owned, held, or free, answered for
    /// `asking_pubkey`: a hold that pubkey may still reclaim reads as
    /// [`NameStatus::Free`], since it is free for the one asking.
    ///
    /// `None` asks on nobody's behalf and every hold stands, which is the only
    /// answer a caller that cannot prove which pubkey is asking may have: the
    /// reply would otherwise say who a name is held for.
    async fn name_status(
        &self,
        domain: &str,
        name: &str,
        asking_pubkey: Option<&str>,
    ) -> Result<NameStatus, LnurlRepositoryError>;

    /// Atomically transfer ownership of `transfer.username` from the source
    /// pubkey to the target, replacing any existing row for the target and
    /// releasing the name that row held.
    /// Returns [`LnurlRepositoryError::SourceNotOwner`] if the source does not
    /// currently own the username in that domain.
    ///
    /// Claims `claim` in the same transaction and returns
    /// [`LnurlRepositoryError::StatementAlreadyUsed`] if it was already claimed.
    /// A transfer that fails leaves no claim behind, so the statement stays
    /// actionable.
    async fn transfer_username(
        &self,
        transfer: TransferRequest<'_>,
        claim: StatementClaim<'_>,
    ) -> Result<(), LnurlRepositoryError>;

    /// Claim `statement_hash` for `route`, returning whether this call claimed
    /// it. `false` means it was already claimed and must not be acted on again.
    /// `expires_at` is when the row may be pruned.
    ///
    /// The first caller to claim a statement wins, and the stored route is never
    /// overwritten.
    async fn claim_signed_message(
        &self,
        statement_hash: &[u8],
        route: &str,
        expires_at: i64,
    ) -> Result<bool, LnurlRepositoryError>;

    /// Delete claimed statements whose `expires_at` has passed.
    async fn delete_expired_signed_messages(&self, now: i64) -> Result<u64, LnurlRepositoryError>;

    /// Delete registration-log rows created before `cutoff`, returning how many
    /// were removed.
    async fn delete_old_registrations(&self, cutoff: i64) -> Result<u64, LnurlRepositoryError>;

    async fn upsert_zap(&self, zap: &Zap) -> Result<(), LnurlRepositoryError>;
    async fn insert_lnurl_sender_comment(
        &self,
        comment: &LnurlSenderComment,
    ) -> Result<(), LnurlRepositoryError>;
    async fn get_metadata_by_pubkey(
        &self,
        pubkey: &str,
        offset: u32,
        limit: u32,
        updated_after: Option<i64>,
    ) -> Result<Vec<ListMetadataMetadata>, LnurlRepositoryError>;

    /// Get all allowed domains and their optional Breez API keys.
    async fn list_domains(&self) -> Result<Vec<DomainConfig>, LnurlRepositoryError>;

    /// Insert a domain if it doesn't already exist
    async fn add_domain(&self, domain: &str) -> Result<(), LnurlRepositoryError>;

    /// Get the domains the server handles as another domain.
    async fn list_domain_aliases(&self) -> Result<Vec<DomainAliasConfig>, LnurlRepositoryError>;

    /// Store the cached partner JWT for a domain, with the hash of the api key
    /// it was fetched with.
    async fn set_domain_jwt(
        &self,
        domain: &str,
        jwt: &str,
        key_hash: &str,
    ) -> Result<(), LnurlRepositoryError>;

    /// Insert or update an invoice
    async fn upsert_invoice(&self, invoice: &Invoice) -> Result<(), LnurlRepositoryError>;

    /// Get an invoice by payment hash
    async fn get_invoice_by_payment_hash(
        &self,
        payment_hash: &str,
    ) -> Result<Option<Invoice>, LnurlRepositoryError>;

    /// Get both the zap and invoice for a payment hash in a single query
    async fn get_zap_and_invoice_by_payment_hash(
        &self,
        payment_hash: &str,
    ) -> Result<(Option<Zap>, Option<Invoice>), LnurlRepositoryError>;
    /// Insert a pending zap receipt into the queue
    async fn insert_pending_zap_receipt(
        &self,
        pending: &PendingZapReceipt,
    ) -> Result<(), LnurlRepositoryError>;

    /// Get pending zap receipts ready for processing (`next_retry_at` <= now),
    /// atomically claiming them. Items already claimed by another instance
    /// within the last 5 minutes are skipped.
    async fn take_pending_zap_receipts(
        &self,
        limit: u32,
    ) -> Result<Vec<PendingZapReceipt>, LnurlRepositoryError>;

    /// Update retry count and next retry time for a pending zap receipt
    async fn update_pending_zap_receipt_retry(
        &self,
        payment_hash: &str,
        retry_count: i32,
        next_retry_at: i64,
    ) -> Result<(), LnurlRepositoryError>;

    /// Delete a pending zap receipt from the queue
    async fn delete_pending_zap_receipt(
        &self,
        payment_hash: &str,
    ) -> Result<(), LnurlRepositoryError>;

    /// Get or create a setting. If the key doesn't exist, insert the default value.
    /// Returns the current value (either existing or newly inserted).
    async fn get_or_create_setting(
        &self,
        key: &str,
        default_value: &str,
    ) -> Result<String, LnurlRepositoryError>;

    /// Get data needed to build webhook payloads for the given payment hashes.
    /// Joins invoices, users, `sender_comments`, and `domain_webhooks`.
    /// Returns rows for invoices that have a domain and a preimage.
    async fn get_webhook_payloads(
        &self,
        payment_hashes: &[String],
    ) -> Result<Vec<WebhookPayloadData>, LnurlRepositoryError>;
}

/// Data returned by the webhook enqueue query.
pub struct WebhookPayloadData {
    pub payment_hash: String,
    pub user_pubkey: String,
    pub invoice: String,
    pub preimage: String,
    pub amount_received_sat: Option<i64>,
    pub fee_sat: Option<i64>,
    pub lightning_address: Option<String>,
    pub sender_comment: Option<String>,
    pub domain: String,
    pub nostr_zap_request: Option<String>,
}

/// Tests for the domain-attribution repository methods, generic over the
/// `LnurlRepository` implementation.
#[cfg(test)]
pub mod shared_tests;
