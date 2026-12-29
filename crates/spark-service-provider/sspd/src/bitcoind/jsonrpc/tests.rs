use crate::bitcoind::jsonrpc::RpcReply;

#[test]
fn test_deserialize_response() {
    let json = r#"{"id":"test","result":{}}"#;
    let reply = serde_json::from_str::<RpcReply>(json).unwrap();
    assert!(matches!(reply, RpcReply::Response { .. }));
}

#[test]
fn test_deserialize_error() {
    let json = r#"{"id":"test","error":{"code":1,"message":"test","data":{}}}"#;
    let reply = serde_json::from_str::<RpcReply>(json).unwrap();
    assert!(matches!(reply, RpcReply::Error { .. }));
}

#[test]
fn test_deserialize_response_with_null_error() {
    let json = r#"{"id":"test","result":"abc","error":null}"#;
    let reply = serde_json::from_str::<RpcReply>(json).unwrap();
    assert!(matches!(reply, RpcReply::Response { .. }));
}

#[test]
fn test_deserialize_error_with_null_result() {
    let json =
        r#"{"id":"test","result":null,"error":{"code":-26,"message":"txn-already-in-mempool"}}"#;
    let reply = serde_json::from_str::<RpcReply>(json).unwrap();
    let RpcReply::Error { error } = reply else {
        panic!("expected an error body");
    };
    assert_eq!(error.code, -26);
    assert_eq!(error.message, "txn-already-in-mempool");
}
