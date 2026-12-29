use super::*;

const REPORT: &str = "\
running 3 tests
test a ... ok
test db::b ... FAILED
test c ... FAILED

failures:

---- db::b stdout ----
thread 'db::b' panicked at src/db.rs:9:5:
Failed to start PostgreSQL container: Client(Init(SocketNotFoundError(\"/xtask-no-docker/docker.sock\")))

---- c stdout ----
thread 'c' panicked at src/lib.rs:3:5:
assertion failed: 1 == 2


failures:
    c
    db::b

test result: FAILED. 1 passed; 2 failed; 1 ignored; 0 measured; 4 filtered out; finished in 0.01s

running 1 test
test d ... ok

test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.00s
";

#[test]
fn a_report_adds_up_across_binaries() {
    let tally = read_report(REPORT, false);
    assert_eq!(
        tally,
        Tally {
            passed: 2,
            failed: 2,
            ignored: 1,
            filtered_out: 4,
            need_docker: 0,
            unfinished: 0,
        }
    );
    assert_eq!(
        tally.summary(false),
        "test summary: 2 passed, 2 failed, 1 ignored, 4 filtered out"
    );
}

#[test]
fn without_docker_a_container_failure_is_left_out_not_failed() {
    let tally = read_report(REPORT, true);
    assert_eq!((tally.failed, tally.need_docker), (1, 1));
    assert!(
        tally
            .summary(true)
            .contains("1 left out because they need Docker")
    );
    let real: Vec<String> = failures(REPORT)
        .into_iter()
        .filter(|f| !f.contains(NO_DOCKER_MARKER))
        .collect();
    assert_eq!(real.len(), 1);
    assert!(real[0].starts_with("---- c stdout ----"));
}

#[test]
fn a_binary_without_a_result_is_unfinished() {
    let tally = read_report("running 2 tests\ntest a ... ok\n", false);
    assert_eq!(tally.unfinished, 1);
    assert!(tally.verdict(false).is_err());
}

#[test]
fn a_run_where_no_test_ran_fails() {
    let report = "running 0 tests\n\ntest result: ok. 0 passed; 0 failed; 0 ignored; \
                  0 measured; 1273 filtered out; finished in 0.00s\n";
    let tally = read_report(report, false);
    let error = tally.verdict(false).unwrap_err().to_string();
    assert!(error.starts_with("no test ran."));
}
