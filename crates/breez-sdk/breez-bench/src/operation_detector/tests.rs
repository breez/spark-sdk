use super::*;

#[test]
fn test_operation_detection_guard() {
    let flag = create_operation_flag();
    let guard = OperationDetectionGuard::new(flag.clone());

    assert!(!guard.had_operation());

    flag.store(true, Ordering::SeqCst);
    assert!(guard.had_operation());

    let guard = OperationDetectionGuard::new(flag.clone());
    assert!(!guard.had_operation());
}
