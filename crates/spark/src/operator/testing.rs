//! Test helpers for code that holds an [`OperatorPool`].

use std::sync::Arc;

use frost_secp256k1_tr::Identifier;

use super::rpc::DefaultConnectionManager;
use super::{OperatorConfig, OperatorPool, OperatorPoolConfig};
use crate::session_store::InMemorySessionStore;
use crate::signer::SparkSigner;

/// A pool whose one operator listens nowhere, for code that needs a pool to
/// exist but is tested without calling it.
pub(crate) async fn unroutable_operator_pool(
    spark_signer: &Arc<dyn SparkSigner>,
) -> Arc<OperatorPool> {
    let config = OperatorPoolConfig::new(
        0,
        vec![OperatorConfig {
            id: 0,
            identifier: Identifier::try_from(1u16).unwrap(),
            address: "http://127.0.0.1:1".to_string(),
            ca_cert: None,
            identity_public_key: spark_signer.get_identity_public_key().await.unwrap(),
            user_agent: None,
        }],
    )
    .unwrap();
    Arc::new(
        OperatorPool::connect(
            &config,
            Arc::new(DefaultConnectionManager::new()),
            Arc::new(InMemorySessionStore::default()),
            Arc::clone(spark_signer),
            None,
        )
        .await
        .unwrap(),
    )
}

#[cfg(all(
    feature = "tokens",
    not(all(target_family = "wasm", target_os = "unknown"))
))]
pub(crate) mod failing {
    use std::sync::{Arc, Mutex};

    use bytes::Bytes;
    use frost_secp256k1_tr::Identifier;
    use futures::future::BoxFuture;
    use http_body_util::BodyExt;
    use tonic::Status;

    use crate::operator::rpc::DefaultConnectionManager;
    use crate::operator::{OperatorConfig, OperatorPool, OperatorPoolConfig};
    use crate::session_store::{InMemorySessionStore, Session, SessionStore};
    use crate::signer::SparkSigner;

    /// The gRPC path and request body of each call to a [`failing_operator_pool`]
    /// operator, in order.
    pub(crate) type Calls = Arc<Mutex<Vec<(String, Bytes)>>>;

    /// A pool whose one operator answers every token service call with `status`,
    /// recording each call. The session is pre-seeded, so no call authenticates.
    pub(crate) async fn failing_operator_pool(
        spark_signer: &Arc<dyn SparkSigner>,
        status: Status,
    ) -> (Arc<OperatorPool>, Calls) {
        let calls = Calls::default();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = format!("http://{}", listener.local_addr().unwrap());
        let incoming = futures::stream::unfold(listener, |listener| async move {
            Some((listener.accept().await.map(|(stream, _)| stream), listener))
        });
        platform_utils::spawn(
            tonic::transport::Server::builder()
                .add_service(FailingOperator {
                    status,
                    calls: Arc::clone(&calls),
                })
                .serve_with_incoming(incoming),
        );

        let identity_public_key = spark_signer.get_identity_public_key().await.unwrap();
        let session_store = Arc::new(InMemorySessionStore::default());
        let expiration = platform_utils::time::SystemTime::now()
            .duration_since(platform_utils::time::UNIX_EPOCH)
            .unwrap()
            .as_secs()
            + 3600;
        session_store
            .set_session(
                &identity_public_key,
                Session {
                    token: "session".to_string(),
                    expiration,
                    refresh_token: None,
                    refresh_token_expiration: None,
                },
            )
            .await
            .unwrap();

        let config = OperatorPoolConfig::new(
            0,
            vec![OperatorConfig {
                id: 0,
                identifier: Identifier::try_from(1u16).unwrap(),
                address,
                ca_cert: None,
                identity_public_key,
                user_agent: None,
            }],
        )
        .unwrap();
        let pool = OperatorPool::connect(
            &config,
            Arc::new(DefaultConnectionManager::new()),
            session_store,
            Arc::clone(spark_signer),
            None,
        )
        .await
        .unwrap();
        (Arc::new(pool), calls)
    }

    #[derive(Clone)]
    struct FailingOperator {
        status: Status,
        calls: Calls,
    }

    impl tower_service::Service<http::Request<tonic::body::BoxBody>> for FailingOperator {
        type Response = http::Response<tonic::body::BoxBody>;
        type Error = std::convert::Infallible;
        type Future = BoxFuture<'static, Result<Self::Response, Self::Error>>;

        fn poll_ready(
            &mut self,
            _cx: &mut std::task::Context<'_>,
        ) -> std::task::Poll<Result<(), Self::Error>> {
            std::task::Poll::Ready(Ok(()))
        }

        fn call(&mut self, request: http::Request<tonic::body::BoxBody>) -> Self::Future {
            let Self { status, calls } = self.clone();
            Box::pin(async move {
                let (head, body) = request.into_parts();
                let body = body.collect().await.unwrap().to_bytes();
                calls
                    .lock()
                    .unwrap()
                    .push((head.uri.path().to_string(), body));
                Ok(status.into_http())
            })
        }
    }

    // The router dispatches on this name, so the operator only serves the token
    // service. Calls to any other service get Unimplemented from the router.
    impl tonic::server::NamedService for FailingOperator {
        const NAME: &'static str = "spark_token.SparkTokenService";
    }
}
