use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::task::JoinHandle;

use super::*;

/// Filler byte the oversized bodies are built from.
const FILL: u8 = b'a';

#[test]
fn loggable_url_drops_query_and_fragment() {
    assert_eq!(
        loggable_url("https://x.com/cb?k1=secret&pr=lnbc1#frag"),
        "https://x.com/cb"
    );
    assert_eq!(loggable_url("https://x.com/cb#frag"), "https://x.com/cb");
    assert_eq!(loggable_url("https://x.com/cb"), "https://x.com/cb");
}

/// Size of each body write the one-shot server makes.
const BLOCK: usize = 64 * 1024;

/// How the one-shot server frames the body it writes.
enum Body {
    /// Exact bytes, written as-is.
    Literal(Vec<u8>),
    /// `len` filler bytes, unframed.
    Filler(usize),
    /// `len` filler bytes in HTTP/1.1 `chunked` framing.
    ChunkedFiller(usize),
    /// Exact bytes, one `chunked` frame per entry, so a test can choose
    /// where the chunk boundaries fall.
    ChunkedLiteral(Vec<Vec<u8>>),
}

/// Serves exactly one request: writes `head` verbatim, then `body`, giving
/// up early if the client hangs up.
///
/// Returns the URL it is bound to and a handle yielding the number of body
/// bytes it managed to write, which is how the tests observe that the
/// client stopped reading rather than buffering everything on offer.
async fn serve_body_once(head: String, body: Body) -> (String, JoinHandle<usize>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let url = format!("http://{}/", listener.local_addr().expect("local addr"));

    let handle = tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.expect("accept");

        // Drain the request head so the client's send completes.
        let mut request = Vec::new();
        let mut byte = [0u8; 1];
        while !request.ends_with(b"\r\n\r\n") {
            match socket.read(&mut byte).await {
                Ok(0) | Err(_) => return 0,
                Ok(_) => request.push(byte[0]),
            }
        }

        if socket.write_all(head.as_bytes()).await.is_err() {
            return 0;
        }

        let (total, chunked) = match body {
            Body::Literal(bytes) => {
                return match socket.write_all(&bytes).await {
                    Ok(()) => bytes.len(),
                    Err(_) => 0,
                };
            }
            Body::ChunkedLiteral(chunks) => {
                let mut written = 0usize;
                for chunk in chunks {
                    let mut frame = format!("{:x}\r\n", chunk.len()).into_bytes();
                    frame.extend_from_slice(&chunk);
                    frame.extend_from_slice(b"\r\n");
                    if socket.write_all(&frame).await.is_err() {
                        return written;
                    }
                    written = written.saturating_add(chunk.len());
                }
                let _ = socket.write_all(b"0\r\n\r\n").await;
                return written;
            }
            Body::Filler(len) => (len, false),
            Body::ChunkedFiller(len) => (len, true),
        };

        let mut written = 0usize;
        while written < total {
            let len = BLOCK.min(total.saturating_sub(written));
            let payload = vec![FILL; len];
            let frame = if chunked {
                let mut frame = format!("{len:x}\r\n").into_bytes();
                frame.extend_from_slice(&payload);
                frame.extend_from_slice(b"\r\n");
                frame
            } else {
                payload
            };
            if socket.write_all(&frame).await.is_err() {
                break;
            }
            written = written.saturating_add(len);
        }
        if chunked && written == total {
            let _ = socket.write_all(b"0\r\n\r\n").await;
        }
        let _ = socket.flush().await;
        written
    });

    (url, handle)
}

fn client() -> ReqwestHttpClient {
    ReqwestHttpClient::new(None).expect("build client")
}

fn assert_too_large(err: &HttpError) {
    assert!(
        matches!(err, HttpError::Body(message) if message.contains("byte limit")),
        "expected the body-limit error, got {err:?}"
    );
}

#[macros::async_test_not_wasm]
async fn rejects_oversized_content_length() {
    let declared = MAX_RESPONSE_BYTES.saturating_mul(10);
    let (url, server) = serve_body_once(
        format!("HTTP/1.1 200 OK\r\nContent-Length: {declared}\r\n\r\n"),
        Body::Filler(declared),
    )
    .await;

    assert_too_large(&client().get(url, None).await.expect_err("should refuse"));

    // Refused on the advertised length alone, so the body is never read:
    // the server only gets as far as the socket buffers let it.
    let written = server.await.expect("server task");
    assert!(
        written < MAX_RESPONSE_BYTES,
        "server wrote {written} bytes, so the client was still reading"
    );
}

#[macros::async_test_not_wasm]
async fn rejects_oversized_chunked_body() {
    let offered = MAX_RESPONSE_BYTES.saturating_mul(10);
    let (url, server) = serve_body_once(
        "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n".to_string(),
        Body::ChunkedFiller(offered),
    )
    .await;

    assert_too_large(&client().get(url, None).await.expect_err("should refuse"));

    // No Content-Length to reject on, so the running total is what stops
    // it: the server is cut off near the cap, not at what it offered.
    let written = server.await.expect("server task");
    assert!(
        written < MAX_RESPONSE_BYTES.saturating_mul(2),
        "server wrote {written} bytes of the {offered} it offered"
    );
}

#[macros::async_test_not_wasm]
async fn rejects_oversized_error_body() {
    let (url, server) = serve_body_once(
        "HTTP/1.1 500 Internal Server Error\r\nTransfer-Encoding: chunked\r\n\r\n".to_string(),
        Body::ChunkedFiller(MAX_RESPONSE_BYTES.saturating_mul(10)),
    )
    .await;

    assert_too_large(&client().get(url, None).await.expect_err("should refuse"));
    server.await.expect("server task");
}

#[macros::async_test_not_wasm]
async fn rejects_chunked_body_one_byte_over_the_cap() {
    let (url, server) = serve_body_once(
        "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n".to_string(),
        Body::ChunkedFiller(MAX_RESPONSE_BYTES.saturating_add(1)),
    )
    .await;

    assert_too_large(&client().get(url, None).await.expect_err("should refuse"));
    server.await.expect("server task");
}

#[macros::async_test_not_wasm]
async fn accepts_chunked_body_at_the_cap() {
    let (url, server) = serve_body_once(
        "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n".to_string(),
        Body::ChunkedFiller(MAX_RESPONSE_BYTES),
    )
    .await;

    let response = client().get(url, None).await.expect("should accept");
    assert_eq!(response.status, 200);
    assert_eq!(response.body.len(), MAX_RESPONSE_BYTES);
    server.await.expect("server task");
}

/// Builds a fixed-length 200 response head for `body`.
fn head_for(content_type: &str, body: &[u8]) -> String {
    format!(
        "HTTP/1.1 200 OK\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\n\r\n",
        body.len()
    )
}

/// Serves `body` under `content_type` and returns the decoded text.
async fn decoded(content_type: &str, body: Vec<u8>) -> String {
    let (url, server) = serve_body_once(head_for(content_type, &body), Body::Literal(body)).await;
    let response = client().get(url, None).await.expect("should accept");
    server.await.expect("server task");
    response.body
}

#[macros::async_test_not_wasm]
async fn caps_post_and_delete_as_well_as_get() {
    // All three share one read path; this fails if any is reverted to
    // reading the body without the cap.
    let offered = MAX_RESPONSE_BYTES.saturating_mul(10);
    let head = "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n";

    let (url, server) = serve_body_once(head.to_string(), Body::ChunkedFiller(offered)).await;
    assert_too_large(
        &client()
            .post(url, None, Some("{}".to_string()))
            .await
            .expect_err("post should refuse"),
    );
    server.await.expect("server task");

    let (url, server) = serve_body_once(head.to_string(), Body::ChunkedFiller(offered)).await;
    assert_too_large(
        &client()
            .delete(url, None, None)
            .await
            .expect_err("delete should refuse"),
    );
    server.await.expect("server task");
}

#[macros::async_test_not_wasm]
async fn accepts_fixed_length_body_at_the_cap() {
    // Guards the `>` in the Content-Length fast path: a body of exactly the
    // cap is allowed, not refused off by one.
    let (url, server) = serve_body_once(
        format!("HTTP/1.1 200 OK\r\nContent-Length: {MAX_RESPONSE_BYTES}\r\n\r\n"),
        Body::Filler(MAX_RESPONSE_BYTES),
    )
    .await;

    let response = client().get(url, None).await.expect("should accept");
    assert_eq!(response.body.len(), MAX_RESPONSE_BYTES);
    server.await.expect("server task");
}

#[macros::async_test_not_wasm]
async fn decodes_a_character_split_across_chunk_boundaries() {
    // `é` is 0xC3 0xA9, deliberately straddling two chunks. Decoding has to
    // happen once the whole body is buffered: a per-chunk decode would
    // yield replacement characters here.
    let (url, server) = serve_body_once(
        "HTTP/1.1 200 OK\r\nContent-Type: text/plain; charset=utf-8\r\nTransfer-Encoding: chunked\r\n\r\n"
            .to_string(),
        Body::ChunkedLiteral(vec![vec![b'C', b'a', b'f', 0xC3], vec![0xA9, b'!']]),
    )
    .await;

    let response = client().get(url, None).await.expect("should accept");
    assert_eq!(response.body, "Café!");
    server.await.expect("server task");
}

#[macros::async_test_not_wasm]
async fn falls_back_to_utf8_when_the_charset_is_unusable() {
    let utf8 = "né".as_bytes().to_vec();
    // Unknown label, and a Content-Type that is not a MIME type at all.
    assert_eq!(
        decoded("text/plain; charset=no-such-charset", utf8.clone()).await,
        "né"
    );
    assert_eq!(decoded("not a mime type", utf8.clone()).await, "né");
    assert_eq!(decoded("application/json", utf8).await, "né");
}

#[macros::async_test_not_wasm]
async fn honours_a_quoted_charset_param() {
    assert_eq!(
        decoded("text/plain; charset=\"iso-8859-1\"", vec![b'n', 0xE9]).await,
        "né"
    );
}

#[macros::async_test_not_wasm]
async fn replaces_invalid_bytes_instead_of_failing() {
    // Parity with `Response::text`, which decodes lossily rather than
    // erroring, so a malformed body still surfaces its status to the caller.
    assert_eq!(decoded("text/plain", vec![b'n', 0xFF]).await, "n\u{FFFD}");
}

#[macros::async_test_not_wasm]
async fn sniffs_a_utf16_bom() {
    // `Encoding::decode` picks the encoding from a leading BOM whatever
    // `Content-Type` claims, matching `Response::text`. 0xFF 0xFE is the
    // UTF-16LE BOM, so these bytes are text, not invalid UTF-8.
    let body = vec![0xFF, 0xFE, b'n', 0x00];
    assert_eq!(decoded("text/plain; charset=utf-8", body).await, "n");
}

#[macros::async_test_not_wasm]
async fn strips_a_utf8_bom() {
    // `Encoding::decode` sniffs the BOM, as `Response::text` does. Leaving
    // it in place would break `serde_json` on the first byte.
    let body = vec![0xEF, 0xBB, 0xBF, b'{', b'}'];
    assert_eq!(decoded("application/json", body).await, "{}");
}

#[macros::async_test_not_wasm]
async fn reads_an_empty_body() {
    let (url, server) = serve_body_once(
        "HTTP/1.1 204 No Content\r\nContent-Length: 0\r\n\r\n".to_string(),
        Body::Literal(Vec::new()),
    )
    .await;

    let response = client().get(url, None).await.expect("should accept");
    assert_eq!(response.status, 204);
    assert!(response.body.is_empty());
    server.await.expect("server task");
}

#[macros::async_test_not_wasm]
async fn decodes_declared_charset() {
    // 0xE9 is `é` in ISO-8859-1 and not valid UTF-8, so a plain lossy
    // decode would drop it. Guards parity with `Response::text`.
    let body = vec![b'C', b'a', b'f', 0xE9];
    let (url, server) = serve_body_once(
        format!(
            "HTTP/1.1 200 OK\r\nContent-Type: text/plain; charset=iso-8859-1\r\n\
             Content-Length: {}\r\n\r\n",
            body.len()
        ),
        Body::Literal(body),
    )
    .await;

    let response = client().get(url, None).await.expect("should accept");
    assert_eq!(response.body, "Café");
    server.await.expect("server task");
}

#[macros::async_test_not_wasm]
async fn reads_an_ordinary_body_unchanged() {
    let body = br#"{"status":"OK"}"#.to_vec();
    let (url, server) = serve_body_once(
        format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n",
            body.len()
        ),
        Body::Literal(body),
    )
    .await;

    let response = client().get(url, None).await.expect("should accept");
    assert_eq!(response.status, 200);
    assert_eq!(response.body, r#"{"status":"OK"}"#);
    assert_eq!(response.header("content-type"), Some("application/json"));
    server.await.expect("server task");
}

/// One-shot HTTP server answering the first connection with `response`.
fn serve_once(response: String) -> std::net::SocketAddr {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    std::thread::spawn(move || {
        if let Ok((mut stream, _)) = listener.accept() {
            use std::io::{Read, Write};
            let mut buf = [0u8; 1024];
            let _ = stream.read(&mut buf);
            let _ = stream.write_all(response.as_bytes());
        }
    });
    addr
}

fn serve_redirect_once(location: &str) -> String {
    let addr = serve_once(format!(
        "HTTP/1.1 301 Moved Permanently\r\nLocation: {location}\r\n\
         Content-Length: 0\r\nConnection: close\r\n\r\n"
    ));
    format!("http://{addr}/start")
}

#[tokio::test]
async fn filtered_client_refuses_a_hop_with_the_filter_reason() {
    let url = serve_redirect_once("http://example.com/next");
    let client = ReqwestHttpClient::with_proxy_and_redirect_filter(
        None,
        None,
        Arc::new(|_, _| Err("not allowed".to_string())),
    )
    .unwrap();
    let err = client.get(url, None).await.unwrap_err();
    match err {
        HttpError::Redirect(msg) => {
            assert!(msg.contains("http://example.com/next"), "{msg}");
            assert!(msg.contains("not allowed"), "{msg}");
        }
        other => panic!("expected redirect error, got {other:?}"),
    }
}

#[tokio::test]
async fn filtered_client_follows_an_allowed_hop() {
    let target = serve_once(
        "HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok".to_string(),
    );
    let url = serve_redirect_once(&format!("http://{target}/final"));
    let client = ReqwestHttpClient::with_proxy_and_redirect_filter(
        None,
        None,
        Arc::new(|next, original| {
            assert!(next.path().ends_with("/final"));
            assert!(original.path().ends_with("/start"));
            Ok(())
        }),
    )
    .unwrap();
    let response = client.get(url, None).await.unwrap();
    assert_eq!(response.status, 200);
    assert_eq!(response.body, "ok");
}

/// Serves HTTP/2 without TLS. The server holds the first connection open
/// and never answers on it, which is how a dead server or network path
/// looks to the client. On every later connection it answers each request
/// with `ok`. Returns the URL and the count of connections accepted.
async fn serve_h2_after_a_dead_connection() -> (String, Arc<AtomicUsize>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let url = format!("http://{}/", listener.local_addr().expect("local addr"));
    let accepted = Arc::new(AtomicUsize::new(0));
    let counter = Arc::clone(&accepted);
    tokio::spawn(async move {
        let mut dead = Vec::new();
        while let Ok((socket, _)) = listener.accept().await {
            if counter.fetch_add(1, Ordering::SeqCst) == 0 {
                dead.push(socket);
                continue;
            }
            tokio::spawn(async move {
                let mut conn = h2::server::handshake(socket).await.expect("h2 handshake");
                while let Some(Ok((_, mut respond))) = conn.accept().await {
                    let mut body = respond
                        .send_response(http::Response::new(()), false)
                        .expect("send headers");
                    body.send_data(bytes::Bytes::from_static(b"ok"), true)
                        .expect("send body");
                }
            });
        }
    });
    (url, accepted)
}

/// Talks HTTP/2 to a server without TLS. It pings a connection after 100
/// ms without a frame from the server and drops the connection when the
/// ping goes 1 second unanswered, where production clients wait 30 and 10
/// seconds.
fn h2_client() -> reqwest::Client {
    reqwest::Client::builder()
        .http2_prior_knowledge()
        .http2_keep_alive_interval(Duration::from_millis(100))
        .http2_keep_alive_timeout(Duration::from_secs(1))
        .http2_keep_alive_while_idle(true)
        .build()
        .expect("build client")
}

#[macros::async_test_not_wasm]
async fn reports_an_unanswered_keep_alive_ping_as_a_lost_connection() {
    let (url, accepted) = serve_h2_after_a_dead_connection().await;
    let client = ReqwestHttpClient {
        client: h2_client(),
    };

    let err = client
        .get(url.clone(), None)
        .await
        .expect_err("the dead connection never answers");
    assert!(
        matches!(&err, HttpError::Request(message) if message.contains("keep-alive timed out")),
        "expected a lost connection, got {err:?}"
    );

    // hyper dropped the dead connection, so the client sends the same
    // request on a new one, and the server answers it there.
    let response = client.get(url, None).await.expect("a new connection");
    assert_eq!(response.body, "ok");
    assert_eq!(accepted.load(Ordering::SeqCst), 2);
}

#[macros::async_test_not_wasm]
async fn reports_the_request_time_limit_as_a_timeout() {
    let (url, _) = serve_h2_after_a_dead_connection().await;

    // The time limit runs out before hyper even sends the keep-alive ping.
    let err = h2_client()
        .get(url)
        .timeout(Duration::from_millis(50))
        .send()
        .await
        .expect_err("the dead connection never answers");
    let err = HttpError::from(err);
    assert!(
        matches!(err, HttpError::Timeout(_)),
        "expected a timeout, got {err:?}"
    );
}
