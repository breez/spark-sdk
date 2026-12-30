use spark_postgres::deadpool_postgres::Pool;

use crate::repository::shared_tests;
use crate::test_support::test_pool;

/// Seed `a.com` with an api key the way admins do: allowlist it, then set its
/// key in the attribution table.
async fn seed_domain_with_api_key(pool: &Pool) {
    let client = pool.get().await.unwrap();
    client
        .execute("INSERT INTO allowed_domains (domain) VALUES ('a.com')", &[])
        .await
        .unwrap();
    client
        .execute(
            "INSERT INTO domain_attribution (domain, api_key) VALUES ('a.com', 'key-a')",
            &[],
        )
        .await
        .unwrap();
}

#[tokio::test]
async fn list_domains_surfaces_api_keys() {
    let pool = test_pool().await;
    seed_domain_with_api_key(&pool).await;
    let db = super::LnurlRepository::new(pool);
    shared_tests::list_domains_surfaces_api_keys(&db).await;
}

#[tokio::test]
async fn list_domains_surfaces_fee_quoting() {
    let pool = test_pool().await;
    seed_domain_with_api_key(&pool).await;
    pool.get()
        .await
        .unwrap()
        .execute(
            "UPDATE domain_attribution SET quote_receives = TRUE WHERE domain = 'a.com'",
            &[],
        )
        .await
        .unwrap();
    let db = super::LnurlRepository::new(pool);
    shared_tests::list_domains_surfaces_fee_quoting(&db).await;
}

#[tokio::test]
async fn set_domain_jwt_round_trips() {
    let pool = test_pool().await;
    seed_domain_with_api_key(&pool).await;
    let db = super::LnurlRepository::new(pool);
    shared_tests::set_domain_jwt_round_trips(&db).await;
}

#[tokio::test]
async fn a_user_without_a_description_is_stored_without_one() {
    let pool = test_pool().await;
    let db = super::LnurlRepository::new(pool);
    shared_tests::a_user_without_a_description_is_stored_without_one(&db).await;
}

#[tokio::test]
async fn list_domain_aliases_reports_names_under_a_domain() {
    use crate::repository::LnurlRepository;

    let pool = test_pool().await;
    let db = super::LnurlRepository::new(pool.clone());
    assert!(db.list_domain_aliases().await.unwrap().is_empty());

    pool.get()
        .await
        .unwrap()
        .batch_execute(
            "INSERT INTO allowed_domains (domain) VALUES ('target.com');
                 INSERT INTO domain_aliases (domain, target_domain)
                 VALUES ('empty.com', 'target.com'),
                        ('used.com', 'target.com'),
                        ('held.com', 'target.com');",
        )
        .await
        .unwrap();
    shared_tests::list_domain_aliases_reports_names_under_a_domain(&db).await;
}

#[tokio::test]
async fn the_database_refuses_an_alias_the_server_cannot_serve() {
    let pool = test_pool().await;
    let client = pool.get().await.unwrap();
    client
        .batch_execute("INSERT INTO allowed_domains (domain) VALUES ('target.com'), ('Target.com')")
        .await
        .unwrap();

    for (domain, target_domain, accepted) in [
        ("a.com", "missing.com", false),
        ("A.com", "target.com", false),
        ("a.com", "Target.com", false),
        ("a.com", "target.com", true),
    ] {
        let inserted = client
            .execute(
                "INSERT INTO domain_aliases (domain, target_domain) VALUES ($1, $2)",
                &[&domain, &target_domain],
            )
            .await;
        assert_eq!(
            inserted.is_ok(),
            accepted,
            "an alias '{domain}' of '{target_domain}': {inserted:?}"
        );
    }
}

#[tokio::test]
async fn metadata_names_the_address_an_invoice_was_requested_for() {
    let pool = test_pool().await;
    let db = super::LnurlRepository::new(pool);
    shared_tests::metadata_names_the_address_an_invoice_was_requested_for(&db).await;
}

#[tokio::test]
async fn registering_taken_name_with_other_pubkey_is_rejected() {
    let pool = test_pool().await;
    let db = super::LnurlRepository::new(pool);
    shared_tests::registering_taken_name_with_other_pubkey_is_rejected(&db).await;
}

#[tokio::test]
async fn deleting_a_name_the_pubkey_no_longer_holds_is_a_no_op() {
    let pool = test_pool().await;
    let db = super::LnurlRepository::new(pool);
    shared_tests::deleting_a_name_the_pubkey_no_longer_holds_is_a_no_op(&db).await;
}

#[tokio::test]
async fn a_statement_is_claimable_once() {
    let pool = test_pool().await;
    let db = super::LnurlRepository::new(pool);
    shared_tests::a_statement_is_claimable_once(&db).await;
}

#[tokio::test]
async fn a_transfer_runs_once() {
    let pool = test_pool().await;
    let db = super::LnurlRepository::new(pool);
    shared_tests::a_transfer_runs_once(&db).await;
}

#[tokio::test]
async fn a_failed_transfer_stays_retryable() {
    let pool = test_pool().await;
    let db = super::LnurlRepository::new(pool);
    shared_tests::a_failed_transfer_stays_retryable(&db).await;
}

#[tokio::test]
async fn pruning_removes_only_expired_claims() {
    let pool = test_pool().await;
    let db = super::LnurlRepository::new(pool);
    shared_tests::pruning_removes_only_expired_claims(&db).await;
}

#[tokio::test]
async fn a_transfer_pair_is_spendable_once_across_domains() {
    let pool = test_pool().await;
    let db = super::LnurlRepository::new(pool);
    shared_tests::a_transfer_pair_is_spendable_once_across_domains(&db).await;
}

#[tokio::test]
async fn a_released_name_is_held_for_the_pubkey_that_released_it() {
    let pool = test_pool().await;
    let db = super::LnurlRepository::new(pool);
    shared_tests::a_released_name_is_held_for_the_pubkey_that_released_it(&db).await;
}

#[tokio::test]
async fn registering_another_name_holds_the_one_left_behind() {
    let pool = test_pool().await;
    let db = super::LnurlRepository::new(pool);
    shared_tests::registering_another_name_holds_the_one_left_behind(&db).await;
}

#[tokio::test]
async fn registering_twice_at_once_holds_the_name_that_loses() {
    let pool = test_pool().await;
    let db = super::LnurlRepository::new(pool);
    shared_tests::registering_twice_at_once_holds_the_name_that_loses(&db).await;
}

#[tokio::test]
async fn a_transfer_holds_the_name_the_target_gave_up() {
    let pool = test_pool().await;
    let db = super::LnurlRepository::new(pool);
    shared_tests::a_transfer_holds_the_name_the_target_gave_up(&db).await;
}

#[tokio::test]
async fn the_registration_limit_bounds_name_changes() {
    let pool = test_pool().await;
    let db = super::LnurlRepository::new(pool);
    shared_tests::the_registration_limit_bounds_name_changes(&db).await;
}

#[tokio::test]
async fn re_registering_the_held_name_is_not_counted() {
    let pool = test_pool().await;
    let db = super::LnurlRepository::new(pool);
    shared_tests::re_registering_the_held_name_is_not_counted(&db).await;
}

#[tokio::test]
async fn registrations_outside_the_window_do_not_count() {
    let pool = test_pool().await;
    let db = super::LnurlRepository::new(pool);
    shared_tests::registrations_outside_the_window_do_not_count(&db).await;
}

#[tokio::test]
async fn a_refused_registration_does_not_consume_quota() {
    let pool = test_pool().await;
    let db = super::LnurlRepository::new(pool);
    shared_tests::a_refused_registration_does_not_consume_quota(&db).await;
}

#[tokio::test]
async fn reclaiming_a_reserved_name_consumes_quota() {
    let pool = test_pool().await;
    let db = super::LnurlRepository::new(pool);
    shared_tests::reclaiming_a_reserved_name_consumes_quota(&db).await;
}

#[tokio::test]
async fn a_transfer_ignores_the_registration_limit() {
    let pool = test_pool().await;
    let db = super::LnurlRepository::new(pool);
    shared_tests::a_transfer_ignores_the_registration_limit(&db).await;
}

#[tokio::test]
async fn pruning_removes_only_old_registrations() {
    let pool = test_pool().await;
    let db = super::LnurlRepository::new(pool);
    shared_tests::pruning_removes_only_old_registrations(&db).await;
}

/// A hold whose `reclaimable_from` has passed stops standing in anyone's
/// way. Nothing writes a non-NULL `reclaimable_from` yet, so the row is
/// seeded directly: the read side is what a cooldown policy would build on.
#[tokio::test]
async fn a_lapsed_hold_lets_anyone_register_the_name() {
    use crate::repository::{LnurlRepository, NameStatus};

    let pool = test_pool().await;
    let db = super::LnurlRepository::new(pool.clone());
    let domain = "lapsed.com";

    pool.get()
        .await
        .unwrap()
        .execute(
            "INSERT INTO released_names (domain, name, pubkey, released_at, reclaimable_from)
                 VALUES ($1, 'jane', 'jjjj', 0, 1)",
            &[&domain],
        )
        .await
        .unwrap();

    assert_eq!(
        db.name_status(domain, "jane", None).await.unwrap(),
        NameStatus::Free,
        "a hold whose time has passed must read as free"
    );
    db.upsert_user(
        &crate::user::User {
            domain: domain.into(),
            pubkey: "kkkk".into(),
            name: "jane".into(),
            description: Some("jane".into()),
        },
        None,
    )
    .await
    .expect("a lapsed hold must not refuse the registration");
    assert_eq!(
        db.get_user_by_name(domain, "jane")
            .await
            .unwrap()
            .map(|u| u.pubkey),
        Some("kkkk".to_string())
    );
}
