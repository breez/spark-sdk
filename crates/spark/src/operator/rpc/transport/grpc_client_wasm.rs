use std::task::{Context, Poll};

use http::HeaderValue;
use platform_utils::ProxyConfig;
use tower_service::Service;

use crate::{default_user_agent, operator::rpc::OperatorRpcError};

#[derive(Clone)]
pub struct Transport {
    inner: tonic_web_wasm_client::Client,
    user_agent: HeaderValue,
}

impl Service<http::Request<tonic::body::BoxBody>> for Transport {
    type Response = http::Response<tonic_web_wasm_client::ResponseBody>;
    type Error = tonic_web_wasm_client::Error;
    type Future =
        <tonic_web_wasm_client::Client as Service<http::Request<tonic::body::BoxBody>>>::Future;

    fn poll_ready(&mut self, cx: &mut Context<'_>) -> Poll<Result<(), Self::Error>> {
        self.inner.poll_ready(cx)
    }

    fn call(&mut self, mut req: http::Request<tonic::body::BoxBody>) -> Self::Future {
        // Set both `User-Agent` and `X-User-Agent`. Chrome silently drops any
        // script-set `User-Agent` on Fetch requests (crbug.com/571722), so we
        // also send `X-User-Agent` to ensure the value reaches the server
        // cross-browser. Firefox and Safari honor `User-Agent`.
        req.headers_mut()
            .insert("User-Agent", self.user_agent.clone());
        req.headers_mut()
            .insert("X-User-Agent", self.user_agent.clone());
        self.inner.call(req)
    }
}

#[derive(Clone)]
pub(crate) struct GrpcClient {
    inner: Transport,
}

impl GrpcClient {
    /// `proxy` must be `None` here: browser fetch offers no proxy control, so a
    /// proxied channel cannot be built. Callers are expected to have rejected
    /// the config already; this is the backstop that keeps an unhonoured proxy
    /// from turning into silent direct traffic.
    pub(crate) fn new(
        url: String,
        _ca_cert: Option<Vec<u8>>,
        user_agent: Option<String>,
        proxy: Option<&ProxyConfig>,
    ) -> Result<Self, OperatorRpcError> {
        if proxy.is_some() {
            return Err(OperatorRpcError::Transport(
                "a SOCKS5 proxy cannot be honoured on WASM: fetch exposes no proxy control"
                    .to_string(),
            ));
        }
        let user_agent = user_agent.unwrap_or_else(default_user_agent);
        let user_agent = HeaderValue::from_str(&user_agent)
            .map_err(|e| OperatorRpcError::Transport(e.to_string()))?;

        Ok(Self {
            inner: Transport {
                inner: tonic_web_wasm_client::Client::new(url),
                user_agent,
            },
        })
    }

    pub(crate) fn into_inner(self) -> Transport {
        self.inner
    }
}
