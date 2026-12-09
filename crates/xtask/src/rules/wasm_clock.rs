//! The wasm clock rule. `std::time::Instant` and `SystemTime` panic on
//! wasm32-unknown-unknown, so the crates the wasm package builds read the clock
//! through `platform_utils::time`, which is `web_time` there and `std::time` natively.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use cargo_metadata::{DependencyKind, Metadata, Package};
use regex_lite::Regex;

const WASM_PACKAGE: &str = "breez-sdk-spark-wasm";
/// Defines `platform_utils::time`.
const EXEMPT: &[&str] = &["platform-utils"];

pub fn wasm_clock() -> Result<Vec<String>> {
    let meta = cargo_metadata::MetadataCommand::new().no_deps().exec()?;
    let mut failures = Vec::new();
    for package in wasm_packages(&meta).into_values() {
        let Some(dir) = package.manifest_path.parent() else {
            continue;
        };
        let mut files = Vec::new();
        rust_files(dir.join("src").as_std_path(), &mut files)?;
        for file in files {
            let text = fs::read_to_string(&file)?;
            let shown = file
                .strip_prefix(meta.workspace_root.as_std_path())
                .unwrap_or(&file)
                .display()
                .to_string();
            failures.extend(clock_lines(&text).into_iter().map(|line| {
                format!(
                    "{shown}:{line}: `std::time`'s clock panics on wasm32-unknown-unknown, which \
                     `{}` builds for.\n  Fix: use the same name from `platform_utils::time`.",
                    package.name
                )
            }));
        }
    }
    Ok(failures)
}

/// The lines in `text` that name `std::time`'s clock, in a path or a `use` tree.
fn clock_lines(text: &str) -> Vec<usize> {
    let std_clock = Regex::new(
        r"(?s)std::time::(?:Instant|SystemTime|UNIX_EPOCH)\b|std::time::\{[^}]*\b(?:Instant|SystemTime|UNIX_EPOCH)\b|use std::\{[^;]*\btime::(?:\{[^}]*\b)?(?:Instant|SystemTime|UNIX_EPOCH)\b",
    )
    .unwrap();
    std_clock
        .find_iter(text)
        .map(|m| text[..m.end()].matches('\n').count() + 1)
        .collect()
}

/// The workspace crates the wasm package builds for wasm: its non-optional
/// dependencies, less the native-only ones and proc macros, which run on the host.
fn wasm_packages(meta: &Metadata) -> BTreeMap<&str, &Package> {
    let members: BTreeMap<&str, &Package> = meta
        .workspace_packages()
        .into_iter()
        .map(|p| (p.name.as_str(), p))
        .collect();
    let mut found = BTreeMap::new();
    let mut stack = vec![WASM_PACKAGE];
    while let Some(name) = stack.pop() {
        let Some(package) = members.get(name) else {
            continue;
        };
        if found.insert(name, *package).is_some() {
            continue;
        }
        stack.extend(
            package
                .dependencies
                .iter()
                .filter(|d| d.kind == DependencyKind::Normal && d.path.is_some() && !d.optional)
                .filter(|d| {
                    d.target
                        .as_ref()
                        .is_none_or(|t| !t.to_string().starts_with("cfg(not("))
                })
                .map(|d| d.name.as_str()),
        );
    }
    found.retain(|name, package| {
        !EXEMPT.contains(name)
            && !package
                .targets
                .iter()
                .any(|t| t.kind.iter().any(|k| k == "proc-macro"))
    });
    found
}

fn rust_files(dir: &Path, out: &mut Vec<PathBuf>) -> Result<()> {
    for entry in fs::read_dir(dir).with_context(|| format!("cannot read {}", dir.display()))? {
        let path = entry?.path();
        if path.is_dir() {
            rust_files(&path, out)?;
        } else if path.extension().is_some_and(|e| e == "rs") {
            out.push(path);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_std_clock_in_paths_and_use_trees() {
        let text = "use platform_utils::time::{Instant, SystemTime};\n\
                    let a = std::time::Instant::now();\n\
                    use std::time::{Duration, UNIX_EPOCH};\n\
                    use std::{\n    io,\n    time::{Duration, SystemTime},\n};\n\
                    use std::time::Duration;\n\
                    use std::{collections::HashMap, time::Duration};\n";
        assert_eq!(clock_lines(text), [2, 3, 6]);
    }
}
