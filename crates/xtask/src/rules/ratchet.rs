//! Clippy lints that hold new shipped code only. Each has hundreds of hits in code
//! written before it, so `cargo xtask clippy` turns them on from the command line and
//! fails only a hit on a line added since the merge base, in shipped code outside its
//! tests. Every other warning fails wherever it is, as `-D warnings` would.

use std::collections::{BTreeMap, BTreeSet};

use anyhow::{Result, bail};
use serde_json::Value;

use super::{added_since, shipped};

pub const LINTS: &[&str] = &[
    "clippy::wildcard_enum_match_arm",
    "clippy::as_conversions",
    "clippy::map_err_ignore",
    "clippy::let_underscore_must_use",
    "clippy::allow_attributes_without_reason",
    "clippy::iter_over_hash_type",
];

/// Clippy's arguments, after `--`, that turn the lints on as warnings.
pub fn lint_args() -> Vec<String> {
    LINTS
        .iter()
        .flat_map(|lint| ["-W".to_string(), (*lint).to_string()])
        .collect()
}

/// Reads clippy's JSON messages over every pass and keeps what fails.
pub struct Judge {
    new_code: BTreeMap<String, BTreeSet<usize>>,
    failures: Vec<Failure>,
    seen: BTreeSet<String>,
}

struct Failure {
    /// The clippy pass that found it, since some passes build code others leave out.
    pass: String,
    rendered: String,
    lint: bool,
}

impl Judge {
    pub fn new(base: &str) -> Result<Self> {
        Ok(Self::over(shipped::shipped_lines(&added_since(base)?)?))
    }

    fn over(new_code: BTreeMap<String, BTreeSet<usize>>) -> Self {
        Self {
            new_code,
            failures: Vec::new(),
            seen: BTreeSet::new(),
        }
    }

    /// Takes the stdout of `cargo clippy --message-format=json` for `pass`.
    pub fn read(&mut self, pass: &str, stdout: &str) {
        for line in stdout.lines() {
            let Ok(message) = serde_json::from_str::<Value>(line) else {
                continue;
            };
            if message["reason"] != "compiler-message" {
                continue;
            }
            let diagnostic = &message["message"];
            let Some(rendered) = diagnostic["rendered"].as_str() else {
                continue;
            };
            if self.fails(diagnostic) && self.seen.insert(rendered.to_string()) {
                let code = diagnostic["code"]["code"].as_str().unwrap_or_default();
                self.failures.push(Failure {
                    pass: pass.to_string(),
                    rendered: rendered.to_string(),
                    lint: LINTS.contains(&code),
                });
            }
        }
    }

    fn fails(&self, diagnostic: &Value) -> bool {
        match diagnostic["level"].as_str() {
            Some("error") => return true,
            Some("warning") => {}
            _ => return false,
        }
        let code = diagnostic["code"]["code"].as_str().unwrap_or_default();
        if !LINTS.contains(&code) {
            return true;
        }
        let Some(span) = diagnostic["spans"]
            .as_array()
            .and_then(|spans| spans.iter().find(|s| s["is_primary"] == true))
        else {
            return false;
        };
        let file = span["file_name"].as_str().unwrap_or_default();
        // A cast's span starts with the expression it casts, which can begin lines
        // above the `as`. The other lints start their span where the problem is.
        let at = if code == "clippy::as_conversions" {
            "line_end"
        } else {
            "line_start"
        };
        let line = span[at].as_u64().unwrap_or_default();
        usize::try_from(line).is_ok_and(|line| {
            self.new_code
                .get(file)
                .is_some_and(|lines| lines.contains(&line))
        })
    }

    /// Prints what failed, once, and fails if anything did.
    pub fn finish(&mut self) -> Result<()> {
        if self.failures.is_empty() {
            return Ok(());
        }
        let failures = std::mem::take(&mut self.failures);
        for failure in &failures {
            eprintln!("clippy {}:\n{}", failure.pass, failure.rendered);
        }
        let mut summary = format!("clippy: {} failure(s).", failures.len());
        if failures.iter().any(|f| f.lint) {
            summary.push_str(&format!(
                "\n  {} fail only on lines added in shipped code. \
                 Where one is right, allow it on the item with a reason: \
                 #[allow(clippy::<lint>, reason = \"...\")]. Not `expect`: a plain `cargo \
                 clippy` runs without these lints and would warn that the expectation is \
                 unfulfilled.",
                LINTS.join(", ")
            ));
        }
        bail!(summary)
    }
}

#[cfg(test)]
mod tests {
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
}
