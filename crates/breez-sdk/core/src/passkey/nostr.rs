//! Minimal Nostr relay client covering what the passkey label store uses:
//! NIP-01 events and relay protocol, NIP-42 authentication and NIP-65 relay
//! lists.

use std::sync::LazyLock;

use bitcoin::hashes::{Hash, sha256};
use bitcoin::secp256k1::{All, Keypair, Message, Secp256k1, XOnlyPublicKey, rand, schnorr};
use futures::future::join_all;
use futures::{SinkExt, StreamExt};
use platform_utils::time::{Duration, SystemTime, UNIX_EPOCH};
use platform_utils::tokio::time::timeout;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tracing::{debug, info, warn};

#[cfg(not(all(target_family = "wasm", target_os = "unknown")))]
use tokio_tungstenite::tungstenite::Message as WsMessage;
#[cfg(all(target_family = "wasm", target_os = "unknown"))]
use tokio_tungstenite_wasm::Message as WsMessage;

#[cfg(not(all(target_family = "wasm", target_os = "unknown")))]
type WebSocket =
    tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;
#[cfg(all(target_family = "wasm", target_os = "unknown"))]
type WebSocket = tokio_tungstenite_wasm::WebSocketStream;

pub const KIND_TEXT_NOTE: u16 = 1;
pub const KIND_RELAY_LIST: u16 = 10002;
const KIND_AUTHENTICATION: u16 = 22242;

const WAIT_FOR_OK_TIMEOUT: Duration = Duration::from_secs(10);
const WAIT_FOR_AUTH_TIMEOUT: Duration = Duration::from_secs(7);
/// Largest relay message accepted. The events the label store reads are a few
/// KB, so anything near this is a misbehaving relay.
const MAX_MESSAGE_SIZE: usize = 512 * 1024;

static SECP: LazyLock<Secp256k1<All>> = LazyLock::new(Secp256k1::new);

pub fn keypair(secret_key: &bitcoin::secp256k1::SecretKey) -> Keypair {
    Keypair::from_secret_key(&SECP, secret_key)
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Event {
    pub id: sha256::Hash,
    pub pubkey: XOnlyPublicKey,
    pub created_at: u64,
    pub kind: u16,
    pub tags: Vec<Vec<String>>,
    pub content: String,
    pub sig: schnorr::Signature,
}

impl Event {
    pub fn sign(keys: &Keypair, kind: u16, tags: Vec<Vec<String>>, content: &str) -> Self {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or_default();
        Self::sign_at(keys, now, kind, tags, content)
    }

    fn sign_at(
        keys: &Keypair,
        created_at: u64,
        kind: u16,
        tags: Vec<Vec<String>>,
        content: &str,
    ) -> Self {
        let pubkey = keys.x_only_public_key().0;
        let id = event_id(&pubkey, created_at, kind, &tags, content);
        let sig = SECP.sign_schnorr_with_rng(
            &Message::from_digest(id.to_byte_array()),
            keys,
            &mut rand::thread_rng(),
        );
        Self {
            id,
            pubkey,
            created_at,
            kind,
            tags,
            content: content.to_string(),
            sig,
        }
    }

    /// Whether the id commits to the event fields and is signed by the author.
    pub fn verify(&self) -> bool {
        let id = event_id(
            &self.pubkey,
            self.created_at,
            self.kind,
            &self.tags,
            &self.content,
        );
        id == self.id
            && SECP
                .verify_schnorr(
                    &self.sig,
                    &Message::from_digest(id.to_byte_array()),
                    &self.pubkey,
                )
                .is_ok()
    }
}

/// NIP-01 event id: sha256 of the compact JSON array
/// `[0, pubkey, created_at, kind, tags, content]`. `serde_json` applies the
/// escaping NIP-01 prescribes, so ids match other implementations.
fn event_id(
    pubkey: &XOnlyPublicKey,
    created_at: u64,
    kind: u16,
    tags: &[Vec<String>],
    content: &str,
) -> sha256::Hash {
    let serialized = json!([0, pubkey.to_string(), created_at, kind, tags, content]).to_string();
    sha256::Hash::hash(serialized.as_bytes())
}

#[derive(Clone, Debug, Serialize)]
pub struct Filter {
    authors: [XOnlyPublicKey; 1],
    kinds: [u16; 1],
    #[serde(skip_serializing_if = "Option::is_none")]
    limit: Option<usize>,
}

impl Filter {
    pub fn new(author: XOnlyPublicKey, kind: u16, limit: Option<usize>) -> Self {
        Self {
            authors: [author],
            kinds: [kind],
            limit,
        }
    }

    fn matches(&self, event: &Event) -> bool {
        self.authors[0] == event.pubkey && self.kinds[0] == event.kind
    }
}

/// Renders a relay URL the way rust-nostr does (normalized by `url`, trailing
/// slash kept only when given), or `None` for anything but a `ws`/`wss` URL.
/// The rendered form is what lands in published NIP-65 lists.
pub fn normalize_relay_url(url: &str) -> Option<String> {
    if url.matches("://").count() > 1 {
        return None;
    }
    let parsed = url::Url::parse(url)
        .ok()
        .filter(|u| matches!(u.scheme(), "ws" | "wss"))?;
    let rendered = parsed.as_str();
    let rendered = if url.ends_with('/') {
        rendered
    } else {
        rendered.trim_end_matches('/')
    };
    Some(rendered.to_string())
}

/// NIP-65 relay list naming each relay for both reading and writing.
pub fn relay_list_tags(urls: &[String]) -> Vec<Vec<String>> {
    urls.iter()
        .map(|url| vec!["r".to_string(), url.clone()])
        .collect()
}

/// The relays listed in a NIP-65 event, read the way rust-nostr reads `r`
/// tags: a `ws`/`wss` URL, optionally followed by `read` or `write`.
pub fn relay_list_urls(event: &Event) -> Vec<String> {
    event
        .tags
        .iter()
        .filter_map(|tag| match tag.as_slice() {
            [name, url, rest @ ..]
                if name == "r"
                    && (url.starts_with("ws://") || url.starts_with("wss://"))
                    && rest.first().is_none_or(|m| m == "read" || m == "write") =>
            {
                normalize_relay_url(url)
            }
            _ => None,
        })
        .collect()
}

#[derive(Clone)]
pub struct RelayOptions {
    /// Answers the NIP-42 challenges of relays requiring authentication.
    pub auth_keys: Keypair,
    /// SOCKS5 proxy carrying the connections. Native only.
    pub proxy: Option<platform_utils::ProxyConfig>,
}

/// An open connection to one relay. NIP-42 challenges are answered whenever
/// the relay sends them.
pub struct Relay {
    url: String,
    socket: WebSocket,
    auth_keys: Keypair,
    auth_event: Option<sha256::Hash>,
    /// Outcome of the last authentication, once the relay acknowledged it.
    authenticated: Option<bool>,
}

impl Relay {
    async fn connect(url: &str, options: &RelayOptions) -> Result<Self, String> {
        Ok(Self {
            url: url.to_string(),
            socket: open_websocket(url, options.proxy.as_ref()).await?,
            auth_keys: options.auth_keys,
            auth_event: None,
            authenticated: None,
        })
    }

    /// Stored events matching `filter`, up to the relay's `EOSE`. Events that
    /// fail verification or do not match the filter are dropped.
    async fn fetch(&mut self, filter: &Filter) -> Result<Vec<Event>, String> {
        let subscription_id = format!("{:016x}", rand::random::<u64>());
        let req = json!(["REQ", subscription_id, filter]);
        self.send(&req).await?;

        let mut events = Vec::new();
        let mut retried = false;
        loop {
            let message = self.recv().await?;
            if field(&message, 1) != subscription_id.as_str() {
                continue;
            }
            match field(&message, 0).as_str() {
                Some("EVENT") => {
                    match serde_json::from_value::<Event>(field(&message, 2).clone()) {
                        Ok(event) if filter.matches(&event) && event.verify() => events.push(event),
                        _ => warn!(relay = %self.url, "Dropping an invalid event"),
                    }
                }
                Some("EOSE") => {
                    // The events are in hand: a failed CLOSE does not matter.
                    let _ = self.send(&json!(["CLOSE", subscription_id])).await;
                    return Ok(events);
                }
                Some("CLOSED") => {
                    let reason = field(&message, 2).as_str().unwrap_or_default();
                    if reason.starts_with("auth-required:") && !retried {
                        self.wait_for_auth().await?;
                        retried = true;
                        self.send(&req).await?;
                    } else if reason.is_empty() {
                        return Ok(events);
                    } else {
                        return Err(format!("subscription closed: {reason}"));
                    }
                }
                _ => {}
            }
        }
    }

    async fn publish(&mut self, event: &Event) -> Result<(), String> {
        let message = json!(["EVENT", event]);
        let id = event.id.to_string();
        let publish = async {
            self.send(&message).await?;
            let mut retried = false;
            loop {
                let reply = self.recv().await?;
                if field(&reply, 0) != "OK" || field(&reply, 1) != id.as_str() {
                    continue;
                }
                let reason = field(&reply, 3).as_str().unwrap_or_default();
                // A relay already holding the event has what we wanted.
                if field(&reply, 2) == true || reason.starts_with("duplicate:") {
                    return Ok(());
                }
                if retried || !reason.starts_with("auth-required:") {
                    return Err(format!("event rejected: {reason}"));
                }
                self.wait_for_auth().await?;
                retried = true;
                self.send(&message).await?;
            }
        };
        timeout(WAIT_FOR_OK_TIMEOUT, publish)
            .await
            .unwrap_or_else(|_| Err("timed out waiting for OK".to_string()))
    }

    async fn close(mut self) {
        let _ = timeout(Duration::from_secs(1), SinkExt::close(&mut self.socket)).await;
    }

    async fn send(&mut self, message: &Value) -> Result<(), String> {
        self.socket
            .send(WsMessage::text(message.to_string()))
            .await
            .map_err(|e| e.to_string())
    }

    /// The next relay message, answering NIP-42 challenges along the way.
    async fn recv(&mut self) -> Result<Value, String> {
        loop {
            let text = match self.socket.next().await {
                Some(Ok(WsMessage::Text(text))) => text,
                Some(Ok(WsMessage::Close(_))) | None => return Err("connection closed".into()),
                Some(Err(e)) => return Err(e.to_string()),
                // Natively, tungstenite answers pings itself.
                Some(Ok(_)) => continue,
            };
            // Natively tungstenite enforces this while reading; the browser does not.
            if text.len() > MAX_MESSAGE_SIZE {
                return Err(format!(
                    "relay message larger than {MAX_MESSAGE_SIZE} bytes"
                ));
            }
            let Ok(message) = serde_json::from_str::<Value>(text.as_str()) else {
                continue;
            };
            match field(&message, 0).as_str() {
                Some("AUTH") => {
                    let challenge = field(&message, 1).as_str().unwrap_or_default();
                    let tags = vec![
                        vec!["challenge".to_string(), challenge.to_string()],
                        vec!["relay".to_string(), self.url.clone()],
                    ];
                    let event = Event::sign(&self.auth_keys, KIND_AUTHENTICATION, tags, "");
                    self.auth_event = Some(event.id);
                    self.authenticated = None;
                    self.send(&json!(["AUTH", event])).await?;
                }
                Some("OK")
                    if self
                        .auth_event
                        .is_some_and(|id| *field(&message, 1) == id.to_string()) =>
                {
                    let accepted = field(&message, 2) == true;
                    if accepted {
                        info!(relay = %self.url, "Authenticated to relay");
                    } else {
                        warn!(relay = %self.url, "Relay authentication failed: {}", field(&message, 3));
                    }
                    self.authenticated = Some(accepted);
                    // Surfaced so a caller waiting on the outcome wakes up.
                    return Ok(message);
                }
                Some("NOTICE") => debug!(relay = %self.url, "Relay notice: {}", field(&message, 1)),
                _ => return Ok(message),
            }
        }
    }

    /// Waits for the relay to acknowledge our NIP-42 authentication. Messages
    /// arriving meanwhile are dropped: the caller's request was refused.
    async fn wait_for_auth(&mut self) -> Result<(), String> {
        let wait = async {
            loop {
                match self.authenticated {
                    Some(true) => return Ok(()),
                    Some(false) => return Err("relay authentication failed".to_string()),
                    None => {
                        self.recv().await?;
                    }
                }
            }
        };
        timeout(WAIT_FOR_AUTH_TIMEOUT, wait)
            .await
            .unwrap_or_else(|_| Err("timed out waiting for authentication".to_string()))
    }
}

/// Opens `url`, natively tunnelled through the SOCKS5 proxy at `proxy` when
/// given. The relay hostname is sent to the proxy as a name, so the proxy
/// resolves it.
#[cfg(not(all(target_family = "wasm", target_os = "unknown")))]
async fn open_websocket(
    url: &str,
    proxy: Option<&platform_utils::ProxyConfig>,
) -> Result<WebSocket, String> {
    let parsed = url::Url::parse(url).map_err(|e| format!("invalid relay url: {e}"))?;
    let host = match parsed.host() {
        Some(url::Host::Domain(domain)) => domain.to_string(),
        Some(url::Host::Ipv4(ip)) => ip.to_string(),
        Some(url::Host::Ipv6(ip)) => ip.to_string(),
        None => return Err("relay url has no host".to_string()),
    };
    let port = parsed
        .port_or_known_default()
        .ok_or("relay url has no port")?;
    let tcp = match proxy {
        None => connect_tcp(&host, port).await?,
        Some(proxy) => {
            let address = proxy.address();
            let target = (host, port);
            match proxy.credentials() {
                Some((username, password)) => {
                    tokio_socks::tcp::Socks5Stream::connect_with_password(
                        address.as_str(),
                        target,
                        username,
                        password,
                    )
                    .await
                }
                None => tokio_socks::tcp::Socks5Stream::connect(address.as_str(), target).await,
            }
            .map_err(|e| format!("SOCKS5 via {address} failed: {e}"))?
            .into_inner()
        }
    };
    let config = tokio_tungstenite::tungstenite::protocol::WebSocketConfig::default()
        .max_message_size(Some(MAX_MESSAGE_SIZE))
        .max_frame_size(Some(MAX_MESSAGE_SIZE));
    let (socket, _response) =
        tokio_tungstenite::client_async_tls_with_config(url, tcp, Some(config), None)
            .await
            .map_err(|e| e.to_string())?;
    Ok(socket)
}

/// Connects to whichever of `host`'s addresses answers first. Trying them in
/// turn would let an unreachable IPv6 route stall the relay until it times out.
#[cfg(not(all(target_family = "wasm", target_os = "unknown")))]
async fn connect_tcp(host: &str, port: u16) -> Result<tokio::net::TcpStream, String> {
    let attempts: Vec<_> = tokio::net::lookup_host((host, port))
        .await
        .map_err(|e| e.to_string())?
        .map(|address| Box::pin(tokio::net::TcpStream::connect(address)))
        .collect();
    if attempts.is_empty() {
        return Err(format!("{host} resolved to no address"));
    }
    futures::future::select_ok(attempts)
        .await
        .map(|(tcp, _pending)| tcp)
        .map_err(|e| e.to_string())
}

/// Opens `url` on the browser's `WebSocket`, which cannot be proxied.
#[cfg(all(target_family = "wasm", target_os = "unknown"))]
async fn open_websocket(
    url: &str,
    proxy: Option<&platform_utils::ProxyConfig>,
) -> Result<WebSocket, String> {
    if proxy.is_some() {
        return Err("a SOCKS5 proxy cannot be honoured on WASM".to_string());
    }
    tokio_tungstenite_wasm::connect(url)
        .await
        .map_err(|e| e.to_string())
}

/// Connects to every relay of `urls` and fetches `filter` from each, each
/// relay bounded by `timeout_after`. Returns the relays that answered, still
/// open, with their events merged newest first. Fails when none answered.
pub async fn fetch(
    urls: &[String],
    options: &RelayOptions,
    filter: &Filter,
    timeout_after: Duration,
) -> Result<(Vec<Relay>, Vec<Event>), String> {
    let results = join_all(urls.iter().map(|url| async move {
        let fetched = async {
            let mut relay = Relay::connect(url, options).await?;
            let events = relay.fetch(filter).await?;
            Ok((relay, events))
        };
        timeout(timeout_after, fetched)
            .await
            .unwrap_or_else(|_| Err("timed out".to_string()))
    }))
    .await;

    let (answered, mut events) = collect(urls, results)?.into_iter().fold(
        (Vec::new(), Vec::new()),
        |(mut relays, mut events), (relay, relay_events)| {
            relays.push(relay);
            events.extend(relay_events);
            (relays, events)
        },
    );
    events.sort_by(|a, b| b.created_at.cmp(&a.created_at).then(a.id.cmp(&b.id)));
    events.dedup_by(|a, b| a.id == b.id);
    Ok((answered, events))
}

/// Connects to every relay of `urls`, each bounded by `timeout_after`.
/// Fails when none could be reached.
pub async fn connect(
    urls: &[String],
    options: &RelayOptions,
    timeout_after: Duration,
) -> Result<Vec<Relay>, String> {
    let results = join_all(urls.iter().map(|url| async move {
        timeout(timeout_after, Relay::connect(url, options))
            .await
            .unwrap_or_else(|_| Err("timed out".to_string()))
    }))
    .await;
    collect(urls, results)
}

/// Publishes `event` to every relay. Fails when none accepted it.
pub async fn publish(relays: &mut [Relay], event: &Event) -> Result<(), String> {
    let results = join_all(relays.iter_mut().map(|relay| relay.publish(event))).await;
    let urls: Vec<String> = relays.iter().map(|relay| relay.url.clone()).collect();
    collect(&urls, results).map(|_| ())
}

pub async fn close(relays: Vec<Relay>) {
    join_all(relays.into_iter().map(Relay::close)).await;
}

/// The successes of a per-relay operation, or one error naming each relay
/// when there are none. Failures are logged when another relay succeeded,
/// since the caller then never sees them.
fn collect<T>(urls: &[String], results: Vec<Result<T, String>>) -> Result<Vec<T>, String> {
    let mut successes = Vec::new();
    let mut errors = Vec::new();
    for (url, result) in urls.iter().zip(results) {
        match result {
            Ok(value) => successes.push(value),
            Err(e) => errors.push(format!("{url}: {e}")),
        }
    }
    if successes.is_empty() {
        return Err(if errors.is_empty() {
            "no relays".to_string()
        } else {
            errors.join("; ")
        });
    }
    for error in errors {
        warn!("Relay failed: {error}");
    }
    Ok(successes)
}

/// Element `i` of a relay message, `Null` when the message is shorter.
fn field(message: &Value, i: usize) -> &Value {
    message.get(i).unwrap_or(&Value::Null)
}

#[cfg(test)]
mod tests;
