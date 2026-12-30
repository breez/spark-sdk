use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Matched untagged, in order. `Error` comes before `Response` because Bitcoin
/// Core sets both `result` and `error` on every reply, so an error reply would
/// otherwise match `Response` with a null result.
#[derive(Debug, Deserialize)]
#[serde(untagged)]
pub enum RpcReply {
    Error { error: RpcError },
    Response { result: Value },
}

#[derive(Debug, Serialize)]
pub struct RpcRequest<TParams> {
    pub id: &'static str,
    pub jsonrpc: &'static str,
    pub method: String,
    pub params: TParams,
}

#[derive(Debug, Deserialize)]
pub struct RpcError {
    pub code: i64,
    pub message: String,
}

#[cfg(test)]
mod tests;
