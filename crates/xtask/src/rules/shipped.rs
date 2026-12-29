//! The shipped code a change adds: lines added under `src` in a crate the SDK ships,
//! outside its test files and test modules.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;

use anyhow::Result;
use regex_lite::Regex;

use super::layers;

/// `added` narrowed to shipped code.
pub fn shipped_lines(
    added: &BTreeMap<String, BTreeSet<usize>>,
) -> Result<BTreeMap<String, BTreeSet<usize>>> {
    let shipped = layers::shipped_directories()?;
    let mut out = BTreeMap::new();
    for (file, lines) in added {
        let in_shipped_src = shipped
            .iter()
            .any(|dir| file.starts_with(dir.as_str()) && file[dir.len()..].starts_with("src/"));
        if !in_shipped_src || !file.ends_with(".rs") || is_test_file(file) {
            continue;
        }
        let Ok(text) = fs::read_to_string(file) else {
            continue;
        };
        let tests = test_module_lines(&text.lines().collect::<Vec<_>>());
        let kept: BTreeSet<usize> = lines.difference(&tests).copied().collect();
        if !kept.is_empty() {
            out.insert(file.clone(), kept);
        }
    }
    Ok(out)
}

/// Whether the path names test code: a `tests` folder, or a file named as
/// `docs/dev/build-and-test.md` says.
pub fn is_test_file(file: &str) -> bool {
    let name = file.rsplit('/').next().unwrap_or(file);
    file.contains("/tests/")
        || ["test.rs", "tests.rs", "test_helpers.rs"].contains(&name)
        || name.ends_with("_tests.rs")
        || name.ends_with("_fixtures.rs")
}

/// Whether `line` is a `cfg` that compiles only under test: `test`, or `all(..)` naming it.
fn is_test_cfg(line: &str) -> bool {
    let negated = Regex::new(r"not\([^()]*\)").unwrap();
    let Some(args) = line.trim_start().strip_prefix("#[cfg(") else {
        return false;
    };
    args.starts_with("test)")
        || (args.starts_with("all(")
            && Regex::new(r"\btest\b")
                .unwrap()
                .is_match(&negated.replace_all(args, "")))
}

/// The line numbers inside each test-only `mod` block. A test `cfg` on any other
/// item covers that item only, so the lines after it are still checked.
pub fn test_module_lines(lines: &[&str]) -> BTreeSet<usize> {
    let module = Regex::new(r"^\s*(?:pub(?:\([^)]*\))?\s+)?mod\s[^;]*\{").unwrap();
    let mut inside = BTreeSet::new();
    let mut i = 0;
    while i < lines.len() {
        if is_test_cfg(lines[i]) {
            let mut j = i + 1;
            while j < lines.len() && lines[j].trim_start().starts_with("#[") {
                j += 1;
            }
            if lines.get(j).is_some_and(|l| module.is_match(l)) {
                let mut depth = 0i64;
                for (k, line) in lines.iter().enumerate().skip(j) {
                    inside.insert(k + 1);
                    depth += line.matches('{').count() as i64 - line.matches('}').count() as i64;
                    if depth <= 0 {
                        i = k;
                        break;
                    }
                    i = k;
                }
            }
        }
        i += 1;
    }
    inside
}
