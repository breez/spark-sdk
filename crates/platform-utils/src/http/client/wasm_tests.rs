use wasm_bindgen::JsCast;
use wasm_bindgen::JsValue;
use wasm_bindgen_futures::JsFuture;
use wasm_bindgen_test::wasm_bindgen_test;

use super::{HttpClient, HttpError, MAX_RESPONSE_BYTES, ReqwestHttpClient};

// No `wasm_bindgen_test_configure!(run_in_browser)`: Node is the runner's
// default, and the flag is compiled into the binary rather than read from
// the environment, so leaving it out pins these to Node even under
// `make wasm-test-browser`. The fixture below needs `node:http`, and a
// browser could neither serve it nor reach it across origins.

/// One-shot HTTP fixture, evaluated rather than imported so this module
/// carries no static `node:http` dependency.
///
/// Takes a JSON spec and resolves to the URL it is listening on:
/// - `chunkedFiller`: `size` filler bytes, chunked, no `Content-Length`.
/// - `gzip`: `size` filler bytes gzipped, so `Content-Length` is the
///   compressed size and `fetch` inflates the body before we see it.
/// - `literal`: exact `bytes`, fixed length.
/// - `chunkedLiteral`: one chunk per entry in `chunks`.
const FIXTURE_JS: &str = r"(specJson) => new Promise((resolve) => {
        const spec = JSON.parse(specJson);
        const load = (m) =>
            process.getBuiltinModule ? process.getBuiltinModule(m) : process.mainModule.require(m);
        const http = load('node:http');
        const zlib = load('node:zlib');

        const server = http.createServer((req, res) => {
            const headers = {};
            if (spec.contentType) headers['Content-Type'] = spec.contentType;

            if (spec.mode === 'gzip') {
                const body = zlib.gzipSync(Buffer.alloc(spec.size, 0x61));
                headers['Content-Encoding'] = 'gzip';
                headers['Content-Length'] = String(body.length);
                res.writeHead(spec.status || 200, headers);
                res.end(body);
                return;
            }

            if (spec.mode === 'literal') {
                const body = Buffer.from(spec.bytes);
                headers['Content-Length'] = String(body.length);
                res.writeHead(spec.status || 200, headers);
                res.end(body);
                return;
            }

            if (spec.mode === 'chunkedLiteral') {
                res.writeHead(spec.status || 200, headers);
                for (const chunk of spec.chunks) res.write(Buffer.from(chunk));
                res.end();
                return;
            }

            // chunkedFiller: stream until the client hangs up or we run out.
            res.writeHead(spec.status || 200, headers);
            const BLOCK = 64 * 1024;
            let sent = 0;
            const pump = () => {
                while (sent < spec.size) {
                    if (res.destroyed || res.writableEnded) return;
                    const len = Math.min(BLOCK, spec.size - sent);
                    sent += len;
                    if (!res.write(Buffer.alloc(len, 0x61))) {
                        res.once('drain', pump);
                        return;
                    }
                }
                res.end();
            };
            res.on('error', () => {});
            pump();
        });

        server.unref();
        server.listen(0, '127.0.0.1', () => {
            resolve('http://127.0.0.1:' + server.address().port + '/');
        });
    })";

/// Starts the fixture described by `spec` and returns its URL.
async fn serve_once(spec: &str) -> String {
    let factory: js_sys::Function = js_sys::eval(FIXTURE_JS)
        .expect("evaluate fixture")
        .unchecked_into();
    let promise: js_sys::Promise = factory
        .call1(&JsValue::NULL, &JsValue::from_str(spec))
        .expect("start fixture")
        .unchecked_into();
    JsFuture::from(promise)
        .await
        .expect("fixture listening")
        .as_string()
        .expect("fixture url")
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

/// JSON array literal for `bytes`, so the fixture can rebuild them exactly.
fn json_bytes(bytes: &[u8]) -> String {
    let parts: Vec<String> = bytes.iter().map(ToString::to_string).collect();
    format!("[{}]", parts.join(","))
}

#[wasm_bindgen_test]
async fn rejects_oversized_chunked_body() {
    let offered = MAX_RESPONSE_BYTES.saturating_mul(4);
    let url = serve_once(&format!(r#"{{"mode":"chunkedFiller","size":{offered}}}"#)).await;

    assert_too_large(&client().get(url, None).await.expect_err("should refuse"));
}

#[wasm_bindgen_test]
async fn rejects_a_compressed_body_that_inflates_past_the_cap() {
    // The vector the cap exists for, and one only WASM can reach: native
    // reqwest is built without decompression, while `fetch` inflates the
    // body before it reaches us. `Content-Length` here is the compressed
    // size, a few KB, so only a cap on the decoded bytes catches it.
    let inflated = MAX_RESPONSE_BYTES.saturating_add(1);
    let url = serve_once(&format!(r#"{{"mode":"gzip","size":{inflated}}}"#)).await;

    assert_too_large(&client().get(url, None).await.expect_err("should refuse"));
}

#[wasm_bindgen_test]
async fn accepts_a_compressed_body_within_the_cap() {
    let url = serve_once(&format!(r#"{{"mode":"gzip","size":{MAX_RESPONSE_BYTES}}}"#)).await;

    let response = client().get(url, None).await.expect("should accept");
    assert_eq!(response.body.len(), MAX_RESPONSE_BYTES);
}

#[wasm_bindgen_test]
async fn accepts_chunked_body_at_the_cap() {
    let url = serve_once(&format!(
        r#"{{"mode":"chunkedFiller","size":{MAX_RESPONSE_BYTES}}}"#
    ))
    .await;

    let response = client().get(url, None).await.expect("should accept");
    assert_eq!(response.body.len(), MAX_RESPONSE_BYTES);
}

#[wasm_bindgen_test]
async fn decodes_declared_charset() {
    // `Response::text` delegates to the JS `Body.text()`, which always
    // decodes UTF-8 and would produce a replacement character here.
    let url = serve_once(&format!(
        r#"{{"mode":"literal","contentType":"text/plain; charset=iso-8859-1","bytes":{}}}"#,
        json_bytes(&[b'n', 0xE9])
    ))
    .await;

    let response = client().get(url, None).await.expect("should accept");
    assert_eq!(response.body, "né");
}

#[wasm_bindgen_test]
async fn decodes_a_character_split_across_chunk_boundaries() {
    let url = serve_once(&format!(
        r#"{{"mode":"chunkedLiteral","contentType":"text/plain; charset=utf-8","chunks":[{},{}]}}"#,
        json_bytes(&[b'C', b'a', b'f', 0xC3]),
        json_bytes(&[0xA9, b'!'])
    ))
    .await;

    let response = client().get(url, None).await.expect("should accept");
    assert_eq!(response.body, "Café!");
}

#[wasm_bindgen_test]
async fn reads_an_ordinary_body_unchanged() {
    let url = serve_once(&format!(
        r#"{{"mode":"literal","contentType":"application/json","bytes":{}}}"#,
        json_bytes(br#"{"status":"OK"}"#)
    ))
    .await;

    let response = client().get(url, None).await.expect("should accept");
    assert_eq!(response.status, 200);
    assert_eq!(response.body, r#"{"status":"OK"}"#);
}
