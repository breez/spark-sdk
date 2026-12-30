use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

use super::{MAX_DOH_RESPONSE_BYTES, build_client, send_query};

/// Size of each body write the one-shot server makes.
const BLOCK: usize = 16 * 1024;

/// Serves one response of `body_len` filler bytes, chunked so there is no
/// `Content-Length` for the cap to short-circuit on, and returns its URL.
async fn serve_once(body_len: usize) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let url = format!("http://{}/dns-query", listener.local_addr().expect("addr"));

    tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.expect("accept");
        let mut request = Vec::new();
        let mut byte = [0u8; 1];
        while !request.ends_with(b"\r\n\r\n") {
            match socket.read(&mut byte).await {
                Ok(0) | Err(_) => return,
                Ok(_) => request.push(byte[0]),
            }
        }
        let head = "HTTP/1.1 200 OK\r\nContent-Type: application/dns-message\r\n\
                    Transfer-Encoding: chunked\r\n\r\n";
        if socket.write_all(head.as_bytes()).await.is_err() {
            return;
        }
        let mut sent = 0usize;
        while sent < body_len {
            let len = BLOCK.min(body_len.saturating_sub(sent));
            let mut frame = format!("{len:x}\r\n").into_bytes();
            frame.extend_from_slice(&vec![b'a'; len]);
            frame.extend_from_slice(b"\r\n");
            if socket.write_all(&frame).await.is_err() {
                return;
            }
            sent = sent.saturating_add(len);
        }
        let _ = socket.write_all(b"0\r\n\r\n").await;
    });

    url
}

#[tokio::test]
async fn refuses_an_oversized_resolver_response() {
    let url = serve_once(MAX_DOH_RESPONSE_BYTES.saturating_mul(4)).await;
    let client = build_client(None).expect("client");

    let err = send_query(&client, &url, b"query")
        .await
        .expect_err("an oversized answer should be refused");
    assert!(
        format!("{err:?}").contains("byte limit"),
        "expected the body-limit error, got {err:?}"
    );
}

#[tokio::test]
async fn reads_a_response_within_the_cap() {
    let url = serve_once(1024).await;
    let client = build_client(None).expect("client");

    let body = send_query(&client, &url, b"query").await.expect("accepted");
    assert_eq!(body.len(), 1024);
}
