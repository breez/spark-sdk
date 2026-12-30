use tonic::{Code, Status};

use super::*;

#[test]
fn only_an_unreachable_or_busy_operator_is_unavailable() {
    assert!(OperatorRpcError::Transport("refused".to_string()).is_unavailable());
    for code in [
        Code::Unavailable,
        Code::DeadlineExceeded,
        Code::Cancelled,
        Code::Unknown,
    ] {
        assert!(OperatorRpcError::from(Status::new(code, "")).is_unavailable());
    }
    assert!(!OperatorRpcError::from(Status::internal("")).is_unavailable());
    assert!(!OperatorRpcError::from(Status::permission_denied("")).is_unavailable());
    assert!(!OperatorRpcError::Authentication("bad signature".to_string()).is_unavailable());
}
