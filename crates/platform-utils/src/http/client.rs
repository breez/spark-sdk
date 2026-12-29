//! HTTP client using reqwest for both native and WASM targets.

use std::collections::HashMap;
use std::time::Duration;

use futures::StreamExt;

use super::{
    HttpClient, HttpError, HttpResponse, MAX_RESPONSE_BYTES, REQUEST_TIMEOUT, RedirectFilter,
};
use crate::proxy::ProxyConfig;

/// Rejects the followable redirect statuses (301, 302, 303, 307, 308) with an
/// explicit error naming the target. These only surface as responses when
/// reqwest could not follow them (most reachably a redirect carrying no
/// usable `Location`); their empty body would otherwise reach callers as an
/// unrelated parse error.
fn check_redirect(status: u16, headers: &HashMap<String, String>) -> Result<(), HttpError> {
    if matches!(status, 301 | 302 | 303 | 307 | 308) {
        let location = headers
            .get("location")
            .map_or("<no location>", String::as_str);
        return Err(HttpError::Redirect(format!(
            "endpoint returned a {status} redirect to {location}, which this client does not follow"
        )));
    }
    Ok(())
}

/// Collects response headers into a map with lowercased names, skipping any
/// header whose value is not valid UTF-8.
fn collect_headers(headers: &reqwest::header::HeaderMap) -> HashMap<String, String> {
    headers
        .iter()
        .filter_map(|(name, value)| {
            value
                .to_str()
                .ok()
                .map(|v| (name.as_str().to_string(), v.to_string()))
        })
        .collect()
}

/// The charset declared in `Content-Type`, defaulting to UTF-8.
///
/// Mirrors `reqwest::Response::text`, which [`read_capped_text`] replaces: an
/// absent or unrecognised charset decodes as UTF-8.
fn body_encoding(headers: &reqwest::header::HeaderMap) -> &'static encoding_rs::Encoding {
    headers
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.parse::<mime::Mime>().ok())
        .and_then(|mime| {
            encoding_rs::Encoding::for_label(mime.get_param("charset")?.as_str().as_bytes())
        })
        .unwrap_or(encoding_rs::UTF_8)
}

/// Buffers the response body, refusing it once it passes `limit`.
///
/// For callers that build their own `reqwest::Client` because [`HttpClient`]
/// cannot serve them, so the cap reaches those responses too.
///
/// `Content-Length` is only a fast path. The running count over the streamed
/// bytes is the authority, because that header is absent on a chunked response
/// and on WASM reports the compressed size of a body the browser hands over
/// already decoded. Dropping the response cancels the transfer, so nothing is
/// read past the cap.
pub async fn read_capped_bytes(
    response: reqwest::Response,
    limit: usize,
) -> Result<Vec<u8>, HttpError> {
    let too_large = || HttpError::Body(format!("response exceeds the {limit} byte limit"));
    if response
        .content_length()
        .is_some_and(|len| len > limit as u64)
    {
        return Err(too_large());
    }

    let mut buf = Vec::new();
    let mut stream = std::pin::pin!(response.bytes_stream());
    while let Some(chunk) = stream.next().await {
        let chunk = chunk?;
        if buf.len().saturating_add(chunk.len()) > limit {
            return Err(too_large());
        }
        buf.extend_from_slice(&chunk);
    }
    Ok(buf)
}

/// Like [`read_capped_bytes`], decoding the body the way `Response::text` does.
pub async fn read_capped_text(
    response: reqwest::Response,
    limit: usize,
) -> Result<String, HttpError> {
    let encoding = body_encoding(response.headers());
    let buf = read_capped_bytes(response, limit).await?;
    Ok(encoding.decode(&buf).0.into_owned())
}

/// `url` without its query string or fragment, which can carry secrets
/// (LNURL `k1`, invoices, comments).
fn loggable_url(url: &str) -> &str {
    url.split(['?', '#']).next().unwrap_or(url)
}

/// Sends `req` and reads its response through the [`MAX_RESPONSE_BYTES`] cap.
async fn send(req: reqwest::RequestBuilder) -> Result<HttpResponse, HttpError> {
    let response = req.send().await?;
    let status = response.status().as_u16();
    let headers = collect_headers(response.headers());
    check_redirect(status, &headers)?;
    let body = read_capped_text(response, MAX_RESPONSE_BYTES).await?;
    tracing::debug!("Received response, status: {status}");

    Ok(HttpResponse {
        status,
        body,
        headers,
    })
}

/// HTTP client implementation backed by reqwest.
pub struct ReqwestHttpClient {
    client: reqwest::Client,
}

impl ReqwestHttpClient {
    /// Create a new `ReqwestHttpClient` with an optional user agent.
    ///
    /// Native targets layer HTTP/2 and TCP keepalives on top of reqwest's
    /// defaults (uncapped idle pool, 90s idle timeout, `TCP_NODELAY`) so a
    /// long-lived shared client survives intermediaries that reap idle HTTP/2
    /// flows, and apply the caller's user agent.
    ///
    /// On WASM both are skipped. The browser owns connection management, and a
    /// script-set `User-Agent` is not CORS-safelisted, so it turns an otherwise
    /// simple request into a preflighted one: Chrome silently drops the header
    /// (crbug.com/571722) while Firefox/Safari send it and then fail the
    /// preflight against an endpoint that doesn't allow it. The browser sends
    /// its own `User-Agent` regardless, so omitting it loses nothing.
    ///
    /// Fails when reqwest cannot assemble a client: an invalid `user_agent`
    /// (one that is not a valid header value), or a TLS backend or system
    /// resolver that will not initialise.
    pub fn new(user_agent: Option<String>) -> Result<Self, HttpError> {
        Self::with_proxy(user_agent, None)
    }

    /// Like [`Self::new`], but routes every request through `proxy`.
    ///
    /// Setting a proxy also switches reqwest off system-proxy autodetection, so
    /// no environment variable can redirect traffic around it. A proxy that
    /// can't be reached fails the request: there is no direct fallback.
    ///
    /// Fails when `proxy` does not form a usable proxy URL, which in practice
    /// means a `host` that cannot appear in a URL authority. Building a client
    /// anyway would connect directly, the one outcome a proxied client must
    /// never produce.
    ///
    /// A proxy is rejected on WASM. `fetch` exposes no proxy control, so
    /// honouring it is impossible and silently ignoring it would be worse.
    pub fn with_proxy(
        user_agent: Option<String>,
        proxy: Option<&ProxyConfig>,
    ) -> Result<Self, HttpError> {
        Self::build(user_agent, proxy, None)
    }

    /// Like [`Self::with_proxy`], but every redirect hop must pass `filter`
    /// before it is followed; a refused hop fails the request with the
    /// filter's reason. Intended for requests to hosts chosen by untrusted
    /// remote parties (LNURL), where an unvalidated redirect would bypass the
    /// checks done on the original URL. The hop limit (10) still applies.
    ///
    /// On WASM the platform `fetch` follows redirects on its own and exposes
    /// no control over it, so this behaves like [`Self::with_proxy`] there.
    pub fn with_proxy_and_redirect_filter(
        user_agent: Option<String>,
        proxy: Option<&ProxyConfig>,
        filter: RedirectFilter,
    ) -> Result<Self, HttpError> {
        Self::build(user_agent, proxy, Some(filter))
    }

    // `user_agent` and `redirect_filter` are intentionally unused on WASM
    // (see the docs above); the signature stays uniform across targets.
    #[cfg_attr(
        all(target_family = "wasm", target_os = "unknown"),
        expect(clippy::needless_pass_by_value, unused_variables)
    )]
    fn build(
        user_agent: Option<String>,
        proxy: Option<&ProxyConfig>,
        redirect_filter: Option<RedirectFilter>,
    ) -> Result<Self, HttpError> {
        // The sanctioned place to build one: the proxy is applied right below.
        #[allow(clippy::disallowed_methods)]
        let builder = reqwest::Client::builder();
        #[cfg(not(all(target_family = "wasm", target_os = "unknown")))]
        let builder = {
            let mut builder = builder;
            if let Some(ua) = user_agent {
                builder = builder.user_agent(ua);
            }
            if let Some(proxy) = proxy {
                builder = builder.proxy(reqwest::Proxy::all(proxy.reqwest_url())?);
            }
            if let Some(filter) = redirect_filter {
                builder = builder.redirect(reqwest::redirect::Policy::custom(move |attempt| {
                    // A custom policy replaces reqwest's default hop limit,
                    // so reimpose it.
                    if attempt.previous().len() > 10 {
                        return attempt.error("too many redirects");
                    }
                    // The original request URL anchors the filter's decision;
                    // an empty chain cannot happen (the policy only runs on a
                    // redirect), but refuse rather than assume.
                    let Some(original) = attempt.previous().first() else {
                        return attempt.error("redirect with no request history");
                    };
                    match filter(attempt.url(), original) {
                        Ok(()) => attempt.follow(),
                        Err(reason) => {
                            let target = attempt.url().clone();
                            attempt.error(format!("redirect to {target} refused: {reason}"))
                        }
                    }
                }));
            }
            builder
                .tcp_keepalive(Some(Duration::from_secs(60)))
                .http2_keep_alive_interval(Duration::from_secs(30))
                .http2_keep_alive_timeout(Duration::from_secs(10))
                .http2_keep_alive_while_idle(true)
        };
        #[cfg(all(target_family = "wasm", target_os = "unknown"))]
        if proxy.is_some() {
            return Err(HttpError::Builder(
                "a SOCKS5 proxy cannot be honoured on WASM: fetch exposes no proxy control"
                    .to_string(),
            ));
        }
        Ok(Self {
            client: builder.build()?,
        })
    }
}

#[macros::async_trait]
impl HttpClient for ReqwestHttpClient {
    async fn get(
        &self,
        url: String,
        headers: Option<HashMap<String, String>>,
    ) -> Result<HttpResponse, HttpError> {
        tracing::debug!("Making GET request to: {}", loggable_url(&url));
        let mut req = self
            .client
            .get(&url)
            .timeout(Duration::from_secs(REQUEST_TIMEOUT));

        if let Some(headers) = headers {
            for (key, value) in &headers {
                req = req.header(key, value);
            }
        }

        send(req).await
    }

    async fn post(
        &self,
        url: String,
        headers: Option<HashMap<String, String>>,
        body: Option<String>,
    ) -> Result<HttpResponse, HttpError> {
        tracing::debug!("Making POST request to: {}", loggable_url(&url));
        let mut req = self
            .client
            .post(&url)
            .timeout(Duration::from_secs(REQUEST_TIMEOUT));

        if let Some(headers) = headers {
            for (key, value) in &headers {
                req = req.header(key, value);
            }
        }
        if let Some(body) = body {
            req = req.body(body);
        }

        send(req).await
    }

    async fn delete(
        &self,
        url: String,
        headers: Option<HashMap<String, String>>,
        body: Option<String>,
    ) -> Result<HttpResponse, HttpError> {
        tracing::debug!("Making DELETE request to: {}", loggable_url(&url));
        let mut req = self
            .client
            .delete(&url)
            .timeout(Duration::from_secs(REQUEST_TIMEOUT));

        if let Some(headers) = headers {
            for (key, value) in &headers {
                req = req.header(key, value);
            }
        }
        if let Some(body) = body {
            req = req.body(body);
        }

        send(req).await
    }
}

#[cfg(test)]
#[cfg(not(all(target_family = "wasm", target_os = "unknown")))]
mod tests;

#[cfg(test)]
#[cfg(all(target_family = "wasm", target_os = "unknown"))]
mod wasm_tests;
