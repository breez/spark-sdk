//! Rules from `docs/dev/` that a machine can check. Each failure says how to fix it.
//!
//! Line rules look only at lines added since the merge base with `--base`, so code
//! written before a rule existed never fails it. The PR text rule runs only when CI
//! passes the PR's title and body with `--pr-text`.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::Path;
use std::process::Command;

use anyhow::{Context, Result, bail};
use regex_lite::Regex;

const SHARED_STORAGE_TESTS: &str = "crates/breez-sdk/core/src/persist/tests.rs";

const STORAGE_HARNESSES: &[&str] = &[
    "crates/breez-sdk/core/src/persist/sqlite.rs",
    "crates/breez-sdk/core/src/persist/postgres/storage.rs",
    "crates/breez-sdk/core/src/persist/mysql/storage.rs",
    "crates/breez-sdk/wasm/src/persist/tests/web.rs",
    "crates/breez-sdk/wasm/src/persist/tests/node.rs",
    "crates/breez-sdk/wasm/src/persist/tests/postgres.rs",
    "crates/breez-sdk/wasm/src/persist/tests/mysql.rs",
];

/// Where the SDK creates Postgres and MySQL schema objects that share a database
/// with the integrator's own tables.
const SHARED_DB_SCHEMA_PREFIXES: &[&str] = &[
    "crates/breez-sdk/core/src/persist/postgres/",
    "crates/breez-sdk/core/src/persist/mysql/",
    "crates/spark-postgres/",
    "crates/spark-mysql/",
    "crates/breez-sdk/wasm/js/postgres-",
    "crates/breez-sdk/wasm/js/mysql-",
];

const SNIPPETS: &str = "docs/breez-sdk/snippets/";
const SNIPPET_MAX_COLUMNS: usize = 100;
/// A token this long is an invoice, address or LNURL literal, which must not be split.
const UNBREAKABLE_TOKEN: usize = 60;

const DASHES: [char; 2] = ['\u{2014}', '\u{2013}'];
/// Files a tool writes, whose text no author chose.
const DASH_EXEMPT_SUFFIXES: &[&str] = &[".lock", "package-lock.json", ".svg"];

const LANGUAGE_CLIS: &str = "crates/breez-sdk/bindings/examples/cli/langs/";

/// How many line numbers or paths one failure lists before it summarizes the rest.
const LISTED: usize = 10;

pub fn check_rules_cmd(
    base: &str,
    pr_text: Option<&Path>,
    allow_language_clis: bool,
) -> Result<()> {
    let merge_base = git(&["merge-base", base, "HEAD"])
        .with_context(|| format!("no merge base with `{base}`: fetch it, or pass --base"))?;
    let merge_base = merge_base.trim();
    let added = added_lines(merge_base)?;
    let mut failures = Vec::new();
    failures.extend(storage_test_parity()?);
    failures.extend(shared_db_prefix(&added)?);
    failures.extend(snippet_line_length(&added)?);
    failures.extend(no_dashes(&added));
    if let Some(path) = pr_text {
        let text = fs::read_to_string(path)
            .with_context(|| format!("cannot read the PR text in {}", path.display()))?;
        failures.extend(pr_text_dashes(&text));
    }
    if !allow_language_clis {
        let changed = git(&["diff", "--name-only", "--no-renames", merge_base])?;
        failures.extend(language_cli_changes(changed.lines()));
    }

    if failures.is_empty() {
        println!("check-rules: all rules hold");
        return Ok(());
    }
    for failure in &failures {
        eprintln!("{failure}\n");
    }
    bail!("check-rules: {} rule violation(s)", failures.len())
}

/// Lines added in the working tree since `merge_base`, by file.
fn added_lines(merge_base: &str) -> Result<BTreeMap<String, BTreeSet<usize>>> {
    let diff = git(&[
        "diff",
        "--unified=0",
        "--no-color",
        "--no-renames",
        merge_base,
    ])?;
    Ok(parse_added_lines(&diff))
}

fn parse_added_lines(diff: &str) -> BTreeMap<String, BTreeSet<usize>> {
    let hunk = Regex::new(r"^@@ -\S+ \+(\d+)(?:,(\d+))? @@").unwrap();
    let mut added: BTreeMap<String, BTreeSet<usize>> = BTreeMap::new();
    let mut file: Option<String> = None;
    for line in diff.lines() {
        if let Some(path) = line.strip_prefix("+++ ") {
            file = path.strip_prefix("b/").map(str::to_string);
        } else if let (Some(f), Some(c)) = (&file, hunk.captures(line)) {
            let start: usize = c[1].parse().unwrap_or(0);
            let count: usize = c.get(2).map_or(1, |m| m.as_str().parse().unwrap_or(0));
            added
                .entry(f.clone())
                .or_default()
                .extend(start..start + count);
        }
    }
    added
}

fn git(args: &[&str]) -> Result<String> {
    let out = Command::new("git").args(args).output()?;
    if !out.status.success() {
        bail!(
            "git {}: {}",
            args.join(" "),
            String::from_utf8_lossy(&out.stderr)
        );
    }
    Ok(String::from_utf8(out.stdout)?)
}

fn storage_test_parity() -> Result<Vec<String>> {
    let shared = fs::read_to_string(SHARED_STORAGE_TESTS)?;
    let test_fn = Regex::new(r"(?m)^pub async fn (\w+)").unwrap();
    let tests: Vec<&str> = test_fn
        .captures_iter(&shared)
        .map(|c| c.get(1).unwrap().as_str())
        .collect();
    let mut failures = Vec::new();
    for harness in STORAGE_HARNESSES {
        let text = fs::read_to_string(harness)?;
        for test in &tests {
            let call = Regex::new(&format!(r"tests::{test}\b")).unwrap();
            if !call.is_match(&text) {
                failures.push(format!(
                    "{harness}: does not run the shared storage test `{test}`.\n  \
                     Fix: add a test in its test module that calls `{test}` from \
                     {SHARED_STORAGE_TESTS}, like the other shared tests there. Every \
                     storage implementation runs the whole suite (docs/dev/storage.md)."
                ));
            }
        }
    }
    Ok(failures)
}

fn shared_db_prefix(added: &BTreeMap<String, BTreeSet<usize>>) -> Result<Vec<String>> {
    let create = Regex::new(
        r#"(?i)\bCREATE\s+(?:UNIQUE\s+)?(TABLE|INDEX)\s+(?:IF\s+NOT\s+EXISTS\s+)?[`"]?(\w+)"#,
    )
    .unwrap();
    let constraint = Regex::new(r#"(?i)(?:^|\bADD\s+|,\s*)CONSTRAINT\s+[`"]?(\w+)"#).unwrap();
    let mut failures = Vec::new();
    for (file, lines) in added {
        if !SHARED_DB_SCHEMA_PREFIXES
            .iter()
            .any(|p| file.starts_with(p))
        {
            continue;
        }
        let Ok(text) = fs::read_to_string(file) else {
            continue;
        };
        for (n, line) in text.lines().enumerate().map(|(i, l)| (i + 1, l)) {
            if file.ends_with(".rs") && line.trim_start().starts_with("#[cfg(test)]") {
                break;
            }
            if !lines.contains(&n) {
                continue;
            }
            let mut names: Vec<(&str, &str)> = create
                .captures_iter(line)
                .map(|c| (c.get(1).unwrap().as_str(), c.get(2).unwrap().as_str()))
                .collect();
            names.extend(
                constraint
                    .captures_iter(line.trim_start())
                    .map(|c| ("CONSTRAINT", c.get(1).unwrap().as_str())),
            );
            for (kind, name) in names {
                if !name.starts_with("brz_") {
                    failures.push(format!(
                        "{file}:{n}: {kind} `{name}` has no `brz_` prefix.\n  \
                         Fix: name it `brz_{name}` here and in every query that uses it, \
                         add it to the store's SCHEMA_RENAMES, and mirror the change in the \
                         JS package's migrations.cjs (docs/dev/storage.md)."
                    ));
                }
            }
        }
    }
    Ok(failures)
}

fn snippet_line_length(added: &BTreeMap<String, BTreeSet<usize>>) -> Result<Vec<String>> {
    let mut failures = Vec::new();
    for (file, lines) in added {
        if !file.starts_with(SNIPPETS) {
            continue;
        }
        let Ok(text) = fs::read_to_string(file) else {
            continue;
        };
        let mut depth = 0usize;
        for (n, line) in text.lines().enumerate().map(|(i, l)| (i + 1, l)) {
            if line.contains("ANCHOR_END:") {
                depth = depth.saturating_sub(1);
                continue;
            }
            if line.contains("ANCHOR:") {
                depth += 1;
                continue;
            }
            let columns = line.chars().count();
            if depth == 0 || columns <= SNIPPET_MAX_COLUMNS || !lines.contains(&n) {
                continue;
            }
            if line
                .split_whitespace()
                .any(|t| t.chars().count() >= UNBREAKABLE_TOKEN)
            {
                continue;
            }
            failures.push(format!(
                "{file}:{n}: {columns} columns inside a doc anchor, over {SNIPPET_MAX_COLUMNS}.\n  \
                 Fix: run the language's formatter, then split long strings with concatenation, \
                 put one argument per line, or move a trailing comment above the line \
                 (docs/dev/guide-docs.md)."
            ));
        }
    }
    Ok(failures)
}

fn no_dashes(added: &BTreeMap<String, BTreeSet<usize>>) -> Vec<String> {
    let mut failures = Vec::new();
    for (file, lines) in added {
        if DASH_EXEMPT_SUFFIXES.iter().any(|s| file.ends_with(s)) {
            continue;
        }
        let Ok(text) = fs::read_to_string(file) else {
            continue;
        };
        failures.extend(dashes_in_file(file, &text, lines));
    }
    failures
}

fn dashes_in_file(file: &str, text: &str, added: &BTreeSet<usize>) -> Option<String> {
    let lines: Vec<String> = text
        .lines()
        .enumerate()
        .map(|(i, line)| (i + 1, line))
        .filter(|(n, line)| added.contains(n) && line.contains(DASHES))
        .map(|(n, _)| n.to_string())
        .collect();
    if lines.is_empty() {
        return None;
    }
    Some(format!(
        "{file}: an em-dash or en-dash on {} {}.\n  \
         Fix: use a colon, a period, a comma and a conjunction, parentheses, or \"to\" \
         for a range. Where the character itself is the point, as in a test of text \
         handling, write it as an escape such as \\u{{2014}} (docs/dev/comment-style.md).",
        if lines.len() == 1 { "line" } else { "lines" },
        listed(&lines)
    ))
}

fn pr_text_dashes(text: &str) -> Option<String> {
    text.contains(DASHES).then(|| {
        "The PR title or body has an em-dash or en-dash.\n  \
         Fix: edit the PR to use a colon, a period, a comma and a conjunction, \
         parentheses, or \"to\" for a range, then re-run this job \
         (docs/dev/comment-style.md)."
            .to_string()
    })
}

fn language_cli_changes<'a>(changed: impl Iterator<Item = &'a str>) -> Option<String> {
    let touched: Vec<String> = changed
        .filter(|f| f.starts_with(LANGUAGE_CLIS))
        .map(str::to_string)
        .collect();
    if touched.is_empty() {
        return None;
    }
    Some(format!(
        "{}: changes to the language CLIs.\n  \
         Fix: undo them and change the Rust CLI in crates/breez-sdk/cli/ instead; the CLI \
         sync workflow ports it to every language. A fix for the CLI matrix or Flutter CI \
         jobs is the exception: add the `cli-langs` label to the PR and re-run this job, \
         or pass --allow-language-clis locally (docs/dev/generated-code-and-clis.md).",
        listed(&touched)
    ))
}

fn listed(items: &[String]) -> String {
    let shown = items
        .iter()
        .take(LISTED)
        .cloned()
        .collect::<Vec<_>>()
        .join(", ");
    match items.len().checked_sub(LISTED) {
        Some(rest) if rest > 0 => format!("{shown} and {rest} more"),
        _ => shown,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn added_lines_follow_hunk_headers() {
        let diff = "+++ b/a.rs\n@@ -1,0 +3,2 @@\n+x\n+y\n@@ -9 +12 @@\n+z\n+++ /dev/null\n";
        let added = parse_added_lines(diff);
        assert_eq!(added["a.rs"], BTreeSet::from([3, 4, 12]));
        assert_eq!(added.len(), 1);
    }

    #[test]
    fn deleted_hunks_add_no_lines() {
        let added = parse_added_lines("+++ b/a.rs\n@@ -4,2 +3,0 @@\n");
        assert!(added["a.rs"].is_empty());
    }

    #[test]
    fn dashes_fail_only_on_added_lines() {
        let text = "a\nb \u{2014} c\nd \u{2013} e\n";
        let failure = dashes_in_file("a.md", text, &BTreeSet::from([2])).unwrap();
        assert!(failure.starts_with("a.md: an em-dash or en-dash on line 2."));
        assert_eq!(dashes_in_file("a.md", text, &BTreeSet::from([1])), None);
    }

    #[test]
    fn en_dashes_fail_too() {
        let failure = dashes_in_file("a.rs", "3 \u{2013} 5\n", &BTreeSet::from([1]));
        assert!(failure.is_some());
    }

    #[test]
    fn a_long_list_of_lines_is_summarized() {
        let text = "\u{2014}\n".repeat(12);
        let failure = dashes_in_file("a.md", &text, &(1..=12).collect()).unwrap();
        assert!(failure.contains("lines 1, 2, 3, 4, 5, 6, 7, 8, 9, 10 and 2 more."));
    }

    #[test]
    fn pr_text_with_a_dash_fails() {
        assert!(pr_text_dashes("Fix sync \u{2014} again").is_some());
        assert_eq!(pr_text_dashes("Fix sync: again"), None);
    }

    #[test]
    fn language_cli_changes_fail() {
        let changed = [
            "crates/breez-sdk/cli/src/main.rs",
            "crates/breez-sdk/bindings/examples/cli/langs/swift/main.swift",
        ];
        let failure = language_cli_changes(changed.into_iter()).unwrap();
        assert!(failure.starts_with(
            "crates/breez-sdk/bindings/examples/cli/langs/swift/main.swift: changes to the language CLIs."
        ));
    }

    #[test]
    fn rust_cli_changes_pass() {
        let changed = ["crates/breez-sdk/cli/src/main.rs"];
        assert_eq!(language_cli_changes(changed.into_iter()), None);
    }
}
