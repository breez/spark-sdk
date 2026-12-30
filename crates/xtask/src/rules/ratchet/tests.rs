use super::*;

fn message(level: &str, code: &str, file: &str, line: u64) -> String {
    spanning(level, code, file, line, line)
}

fn spanning(level: &str, code: &str, file: &str, start: u64, end: u64) -> String {
    serde_json::json!({
        "reason": "compiler-message",
        "message": {
            "level": level,
            "code": { "code": code },
            "rendered": format!("{level}: {code} at {file}:{start}"),
            "spans": [
                { "file_name": "other.rs", "line_start": 1, "line_end": 1, "is_primary": false },
                { "file_name": file, "line_start": start, "line_end": end, "is_primary": true },
            ],
        },
    })
    .to_string()
}

fn rendered(judge: &Judge) -> Vec<&str> {
    judge.failures.iter().map(|f| f.rendered.as_str()).collect()
}

fn judge() -> Judge {
    Judge::over(BTreeMap::from([(
        "crates/a/src/lib.rs".to_string(),
        BTreeSet::from([10]),
    )]))
}

#[test]
fn a_ratchet_lint_fails_only_on_new_shipped_code() {
    let mut judge = judge();
    judge.read(
        "--all-targets",
        &message(
            "warning",
            "clippy::as_conversions",
            "crates/a/src/lib.rs",
            10,
        ),
    );
    judge.read(
        "--all-targets",
        &message(
            "warning",
            "clippy::as_conversions",
            "crates/a/src/lib.rs",
            11,
        ),
    );
    judge.read(
        "--all-targets",
        &message(
            "warning",
            "clippy::wildcard_enum_match_arm",
            "crates/b/src/lib.rs",
            10,
        ),
    );
    assert_eq!(
        rendered(&judge),
        vec!["warning: clippy::as_conversions at crates/a/src/lib.rs:10"]
    );
    let summary = judge.finish().unwrap_err().to_string();
    assert!(summary.contains("fail only on lines added"), "{summary}");
}

#[test]
fn a_cast_counts_on_the_line_of_its_as() {
    let mut judge = judge();
    let cast = |start, end| {
        spanning(
            "warning",
            "clippy::as_conversions",
            "crates/a/src/lib.rs",
            start,
            end,
        )
    };
    judge.read("--all-targets", &cast(8, 10));
    judge.read("--all-targets", &cast(10, 12));
    assert_eq!(
        rendered(&judge),
        vec!["warning: clippy::as_conversions at crates/a/src/lib.rs:8"]
    );
}

#[test]
fn other_warnings_and_errors_fail_anywhere() {
    let mut judge = judge();
    judge.read(
        "--all-targets",
        &message("warning", "clippy::unwrap_used", "crates/b/src/lib.rs", 3),
    );
    judge.read(
        "--all-targets",
        &message("error", "E0308", "crates/b/src/lib.rs", 4),
    );
    judge.read(
        "--all-targets",
        &message("note", "", "crates/b/src/lib.rs", 5),
    );
    assert_eq!(judge.failures.len(), 2);
    let summary = judge.finish().unwrap_err().to_string();
    assert!(!summary.contains("allow"), "{summary}");
}

#[test]
fn a_hit_seen_in_two_passes_is_reported_once() {
    let mut judge = judge();
    let hit = message("warning", "unused_variables", "crates/a/src/lib.rs", 2);
    judge.read(
        "--all-targets",
        &format!("{hit}\n{{\"reason\":\"build-finished\"}}\n{hit}"),
    );
    assert_eq!(judge.failures.len(), 1);
}
