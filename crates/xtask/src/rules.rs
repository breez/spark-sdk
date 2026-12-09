//! Rules from `docs/dev/` that a machine can check. Each failure says how to fix it.
//!
//! Line rules look only at lines added since the merge base with `--base`, so code
//! written before a rule existed never fails it. A file git does not track yet counts
//! as added whole. The PR text rule runs only when CI passes the PR's title and body
//! with `--pr-text`.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Component, Path, PathBuf};
use std::process::Command;

use anyhow::{Context, Result, bail};
use regex_lite::Regex;

mod layers;
mod parity;
mod wasm_clock;

/// A shared test suite, and the test module of every implementation that runs it.
struct SharedSuite {
    tests: &'static str,
    harnesses: &'static [&'static str],
}

const SHARED_SUITES: &[SharedSuite] = &[
    SharedSuite {
        tests: "crates/breez-sdk/core/src/persist/tests.rs",
        harnesses: &[
            "crates/breez-sdk/core/src/persist/sqlite.rs",
            "crates/breez-sdk/core/src/persist/postgres/storage.rs",
            "crates/breez-sdk/core/src/persist/mysql/storage.rs",
            "crates/breez-sdk/wasm/src/persist/tests/web.rs",
            "crates/breez-sdk/wasm/src/persist/tests/node.rs",
            "crates/breez-sdk/wasm/src/persist/tests/postgres.rs",
            "crates/breez-sdk/wasm/src/persist/tests/mysql.rs",
        ],
    },
    SharedSuite {
        tests: "crates/spark/src/tree/tests.rs",
        harnesses: &[
            "crates/spark/src/tree/store.rs",
            "crates/spark-sqlite/src/lib.rs",
            "crates/spark-postgres/src/tree_store.rs",
            "crates/spark-mysql/src/tree_store.rs",
            "crates/breez-sdk/wasm/src/tree_store/tests/web.rs",
            "crates/breez-sdk/wasm/src/tree_store/tests/node.rs",
            "crates/breez-sdk/wasm/src/tree_store/tests/postgres.rs",
            "crates/breez-sdk/wasm/src/tree_store/tests/mysql.rs",
        ],
    },
    SharedSuite {
        tests: "crates/spark/src/token/tests.rs",
        harnesses: &[
            "crates/spark/src/token/store/tests.rs",
            "crates/spark-postgres/src/token_store.rs",
            "crates/spark-mysql/src/token_store.rs",
            "crates/breez-sdk/wasm/src/token_store/tests/postgres.rs",
            "crates/breez-sdk/wasm/src/token_store/tests/mysql.rs",
        ],
    },
    SharedSuite {
        tests: "crates/spark/src/session_store/tests.rs",
        harnesses: &[
            "crates/spark/src/session_store/mod.rs",
            "crates/spark-postgres/src/session_store.rs",
            "crates/spark-mysql/src/session_store.rs",
            "crates/breez-sdk/wasm/src/persist/tests/postgres.rs",
            "crates/breez-sdk/wasm/src/persist/tests/mysql.rs",
        ],
    },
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
const GUIDE: &str = "docs/breez-sdk/src/";
/// Snippets a language leaves out on purpose, as `(file:anchor, languages)`. The guide
/// says why next to each.
const SNIPPET_GAPS: &[(&str, &[&str])] = &[
    // Fetch exposes no proxy control.
    ("config:config-proxy", &["Javascript"]),
    // Server storage is not offered on mobile, and React Native and Flutter build apps,
    // not the services that server mode and a treasury run in. The guide says so.
    (
        "sdk_building:init-sdk-postgres",
        &["React Native", "Flutter"],
    ),
    ("sdk_building:init-sdk-mysql", &["React Native", "Flutter"]),
    ("sdk_building:init-sdk-server", &["React Native", "Flutter"]),
    (
        "sdk_building:server-mode-provisioning",
        &["React Native", "Flutter"],
    ),
    (
        "sdk_building:server-mode-request-handler",
        &["React Native", "Flutter"],
    ),
    (
        "sdk_building:init-sdk-treasury",
        &["React Native", "Flutter"],
    ),
];

/// The crates the SDK ships. They and every workspace crate they depend on build
/// with the workspace MSRV.
const SHIPPED_CRATES: &[&str] = &["breez-sdk-spark-bindings", "breez-sdk-spark-wasm"];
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
    let untracked = untracked_files()?;
    let added = added_lines(merge_base, &untracked)?;
    let mut failures = Vec::new();
    failures.extend(undeclared_source_files()?);
    failures.extend(storage_test_parity()?);
    failures.extend(snippet_anchors()?);
    failures.extend(shipped_crates_msrv()?);
    failures.extend(shipped_crates_lints()?);
    failures.extend(wasm_clock::wasm_clock()?);
    failures.extend(layers::crate_layers()?);
    failures.extend(parity::ts_interfaces()?);
    failures.extend(parity::sdk_methods()?);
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
        failures.extend(language_cli_changes(
            changed.lines().chain(untracked.iter().map(String::as_str)),
        ));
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

/// Lines added in the working tree since `merge_base`, by file. `git diff` leaves out
/// files git does not track, so each of those counts as added whole.
fn added_lines(
    merge_base: &str,
    untracked: &[String],
) -> Result<BTreeMap<String, BTreeSet<usize>>> {
    let diff = git(&[
        "diff",
        "--unified=0",
        "--no-color",
        "--no-renames",
        merge_base,
    ])?;
    let mut added = parse_added_lines(&diff);
    for file in untracked {
        if let Ok(text) = fs::read_to_string(file) {
            added.insert(file.clone(), (1..=text.lines().count()).collect());
        }
    }
    Ok(added)
}

/// Files in the working tree that git neither tracks nor ignores.
fn untracked_files() -> Result<Vec<String>> {
    Ok(git(&["ls-files", "--others", "--exclude-standard"])?
        .lines()
        .map(str::to_string)
        .collect())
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

/// Source files under a `src` folder that no module declares. The compiler, clippy and
/// the tests never read such a file, so every check passes whatever it holds.
fn undeclared_source_files() -> Result<Vec<String>> {
    let listed = git(&[
        "ls-files",
        "--cached",
        "--others",
        "--exclude-standard",
        "--",
        "*.rs",
    ])?;
    let files: Vec<&str> = listed.lines().filter(|f| Path::new(f).is_file()).collect();
    let mut declared = BTreeSet::new();
    for file in &files {
        let text = fs::read_to_string(file).unwrap_or_default();
        declared.extend(files_declared_by(file, &text));
    }
    Ok(files
        .into_iter()
        .filter(|f| needs_declaration(f) && !declared.contains(Path::new(f)))
        .map(|file| {
            let (name, parent) = declaring_module(file);
            format!(
                "{file}: no module declares this file, so the compiler, clippy and the tests \
                 never see it.\n  Fix: add `mod {name};` to {parent}, or delete the file if \
                 nothing needs it."
            )
        })
        .collect())
}

/// A file under `src` other than a crate root: `lib.rs`, `main.rs` or a binary.
fn needs_declaration(file: &str) -> bool {
    let Some((_, in_src)) = file.split_once("/src/") else {
        return false;
    };
    let in_bin = in_src.strip_prefix("bin/");
    !(in_src == "lib.rs"
        || in_src == "main.rs"
        || in_bin.is_some_and(|b| !b.contains('/') || b.ends_with("/main.rs")))
}

/// The files `text`, read from `file`, pulls into the build: through `mod` declarations,
/// `path` attributes and `include!`.
fn files_declared_by(file: &str, text: &str) -> Vec<PathBuf> {
    // Line comments only: a block comment opener also appears in glob strings.
    let comments = Regex::new(r"//[^\n]*").unwrap();
    let module = Regex::new(r"\bmod\s+(?:r#)?(\w+)\s*;").unwrap();
    let path = Regex::new(r#"\bpath\s*=\s*"([^"]+)""#).unwrap();
    let include = Regex::new(r#"\binclude(?:_str)?!\(\s*"([^"]+)""#).unwrap();
    let code = comments.replace_all(text, "");
    let file = Path::new(file);
    let dir = file.parent().unwrap_or(Path::new(""));
    // A crate root or `mod.rs` keeps its submodules beside it, any other file in a folder
    // named after it. Both are accepted, which only matters for a file in both places.
    let own_dir = dir.join(file.file_stem().unwrap_or_default());
    let mut declared = Vec::new();
    for c in module.captures_iter(&code) {
        for base in [dir, own_dir.as_path()] {
            declared.push(normalized(&base.join(format!("{}.rs", &c[1]))));
            declared.push(normalized(&base.join(&c[1]).join("mod.rs")));
        }
    }
    for c in path
        .captures_iter(&code)
        .chain(include.captures_iter(&code))
    {
        declared.push(normalized(&dir.join(&c[1])));
    }
    declared
}

/// `path` with `.` and `..` resolved without touching the file system.
fn normalized(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for part in path.components() {
        match part {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            other => out.push(other),
        }
    }
    out
}

/// The module name a file would be declared under, and the file that would declare it.
fn declaring_module(file: &str) -> (String, String) {
    let path = Path::new(file);
    let (name, folder) = if path.file_name().is_some_and(|n| n == "mod.rs") {
        let folder = path.parent().unwrap_or(Path::new(""));
        (folder.file_name(), folder.parent())
    } else {
        (path.file_stem(), path.parent())
    };
    let name = name.unwrap_or_default().to_string_lossy().to_string();
    let folder = folder.unwrap_or(Path::new(""));
    let parent = ["mod.rs", "lib.rs", "main.rs"]
        .iter()
        .map(|root| folder.join(root))
        .chain(std::iter::once(folder.with_extension("rs")))
        .find(|candidate| candidate.is_file())
        .map_or_else(
            || "its parent module".to_string(),
            |p| p.display().to_string(),
        );
    (name, parent)
}

fn storage_test_parity() -> Result<Vec<String>> {
    let mut failures = Vec::new();
    for suite in SHARED_SUITES {
        let shared = fs::read_to_string(suite.tests)?;
        for harness in suite.harnesses {
            let text = fs::read_to_string(harness)?;
            for test in tests_not_run(&shared, &text) {
                failures.push(format!(
                    "{harness}: does not run the shared storage test `{test}`.\n  \
                     Fix: add a test in its test module that calls `{test}` from {}, \
                     like the other shared tests there. Every storage implementation runs \
                     the whole suite (docs/dev/storage.md).",
                    suite.tests
                ));
            }
        }
    }
    Ok(failures)
}

/// The suite's tests that `harness` never names, other than as the name of its own
/// wrapper function.
fn tests_not_run(suite: &str, harness: &str) -> Vec<String> {
    let test_fn = Regex::new(r"(?m)^pub async fn (test_\w+)").unwrap();
    // A test's name in a string, such as the database a wrapper names after it, is not a call.
    let strings_and_comments = Regex::new(r#""(?:[^"\\\n]|\\.)*"|//[^\n]*"#).unwrap();
    let harness = strings_and_comments.replace_all(harness, "");
    test_fn
        .captures_iter(suite)
        .map(|c| c[1].to_string())
        .filter(|test| {
            let named = Regex::new(&format!(r"\b{test}\b")).unwrap();
            let defined = Regex::new(&format!(r"\bfn\s+{test}\b")).unwrap();
            named.find_iter(&harness).count() == defined.find_iter(&harness).count()
        })
        .collect()
}

/// Every `{{#tabs file:anchor}}` in the guide, defined in every language. The guide
/// drops a language that lacks the anchor without a word.
fn snippet_anchors() -> Result<Vec<String>> {
    let tabs = Regex::new(r"\{\{#tabs\s+([^:]+):([\w-]+)\}\}").unwrap();
    let mut pages = Vec::new();
    markdown_files(Path::new(GUIDE), &mut pages)?;
    pages.sort();
    let mut failures = Vec::new();
    let mut seen = BTreeSet::new();
    for page in pages {
        let text = fs::read_to_string(&page)?;
        for c in tabs.captures_iter(&text) {
            let (file, anchor) = (c[1].trim(), &c[2]);
            let snippet = format!("{file}:{anchor}");
            if !seen.insert(snippet.clone()) {
                continue;
            }
            let gaps = SNIPPET_GAPS
                .iter()
                .find(|(s, _)| *s == snippet)
                .map_or(&[][..], |(_, langs)| *langs);
            let missing: Vec<String> = snippet_paths(file)
                .into_iter()
                .filter(|(lang, _)| !gaps.contains(lang))
                .filter(|(_, paths)| !paths.iter().any(|p| defines_anchor(p, anchor)))
                .map(|(lang, paths)| format!("{lang} ({})", paths[0]))
                .collect();
            if !missing.is_empty() {
                failures.push(format!(
                    "{}: the snippet `{snippet}` is missing in {}.\n  \
                     Fix: add the `ANCHOR: {anchor}` region to each, like the other \
                     languages have it, or list the language in SNIPPET_GAPS in \
                     crates/xtask/src/rules.rs when the platform cannot do it and the \
                     guide says so (docs/dev/guide-docs.md).",
                    page.display(),
                    missing.join(", ")
                ));
            }
        }
    }
    Ok(failures)
}

fn markdown_files(dir: &Path, out: &mut Vec<std::path::PathBuf>) -> Result<()> {
    for entry in fs::read_dir(dir)? {
        let path = entry?.path();
        if path.is_dir() {
            markdown_files(&path, out)?;
        } else if path.extension().is_some_and(|e| e == "md") {
            out.push(path);
        }
    }
    Ok(())
}

/// Where each language keeps the snippets of `file`, as the guide's preprocessor
/// (`get_language_paths` in docs/breez-sdk/snippets-processor) looks them up.
fn snippet_paths(file: &str) -> Vec<(&'static str, Vec<String>)> {
    let pascal: String = file
        .split('_')
        .map(|w| {
            let mut c = w.chars();
            c.next()
                .map(|f| f.to_uppercase().chain(c).collect::<String>())
                .unwrap_or_default()
        })
        .collect();
    let kotlin = "kotlin_mpp_lib/shared/src";
    let kotlin_pkg = "kotlin/com/example/kotlinmpplib";
    vec![
        ("Rust", vec![format!("{SNIPPETS}rust/src/{file}.rs")]),
        (
            "Swift",
            vec![format!(
                "{SNIPPETS}swift/BreezSdkSnippets/Sources/{pascal}.swift"
            )],
        ),
        (
            "Kotlin",
            vec![
                format!("{SNIPPETS}{kotlin}/commonMain/{kotlin_pkg}/{pascal}.kt"),
                format!("{SNIPPETS}{kotlin}/androidMain/{kotlin_pkg}/{pascal}.kt"),
            ],
        ),
        ("C#", vec![format!("{SNIPPETS}csharp/{pascal}.cs")]),
        ("Javascript", vec![format!("{SNIPPETS}wasm/{file}.ts")]),
        (
            "React Native",
            vec![format!("{SNIPPETS}react-native/{file}.ts")],
        ),
        (
            "Flutter",
            vec![format!("{SNIPPETS}flutter/lib/{file}.dart")],
        ),
        ("Python", vec![format!("{SNIPPETS}python/src/{file}.py")]),
        ("Go", vec![format!("{SNIPPETS}go/{file}.go")]),
    ]
}

fn defines_anchor(path: &str, anchor: &str) -> bool {
    let Ok(text) = fs::read_to_string(path) else {
        return false;
    };
    let start = Regex::new(&format!(r"(?m)(//|#) ANCHOR: {anchor}\s*$")).unwrap();
    let end = Regex::new(&format!(r"(?m)(//|#) ANCHOR_END: {anchor}\s*$")).unwrap();
    start.is_match(&text) && end.is_match(&text)
}

/// The shipped crates and the workspace crates they depend on, by name.
fn shipped_packages(meta: &cargo_metadata::Metadata) -> BTreeMap<&str, &cargo_metadata::Package> {
    let members: BTreeMap<&str, &cargo_metadata::Package> = meta
        .workspace_packages()
        .into_iter()
        .map(|p| (p.name.as_str(), p))
        .collect();
    let mut shipped = BTreeMap::new();
    let mut stack: Vec<&str> = SHIPPED_CRATES.to_vec();
    while let Some(name) = stack.pop() {
        let Some(package) = members.get(name) else {
            continue;
        };
        if shipped.insert(name, *package).is_some() {
            continue;
        }
        stack.extend(
            package
                .dependencies
                .iter()
                .filter(|d| d.kind != cargo_metadata::DependencyKind::Development)
                .filter(|d| d.path.is_some())
                .map(|d| d.name.as_str()),
        );
    }
    shipped
}

/// Shipped crates, and the workspace crates they depend on, that do not build with
/// the workspace MSRV.
fn shipped_crates_msrv() -> Result<Vec<String>> {
    let meta = cargo_metadata::MetadataCommand::new().no_deps().exec()?;
    let root = fs::read_to_string(meta.workspace_root.join("Cargo.toml"))?;
    let msrv = Regex::new(r#"(?m)^rust-version\s*=\s*"([^"]+)""#)
        .unwrap()
        .captures(&root)
        .map(|c| c[1].to_string())
        .context("no rust-version in the workspace Cargo.toml")?;
    Ok(shipped_packages(&meta)
        .into_iter()
        .filter_map(|(name, package)| {
            let declared = package.rust_version.as_ref().map(ToString::to_string);
            let matches = declared
                .as_deref()
                .is_some_and(|v| v == msrv || v.strip_suffix(".0") == Some(msrv.as_str()));
            (!matches).then(|| {
                format!(
                    "{}: `{name}` ships with the SDK but does not build with the workspace \
                     MSRV {msrv}.\n  Fix: add `rust-version.workspace = true` under \
                     [package] (docs/dev/architecture.md).",
                    package
                        .manifest_path
                        .strip_prefix(&meta.workspace_root)
                        .unwrap_or(&package.manifest_path)
                )
            })
        })
        .collect())
}

/// Shipped crates, and the workspace crates they depend on, that leave out the
/// workspace lints.
fn shipped_crates_lints() -> Result<Vec<String>> {
    let meta = cargo_metadata::MetadataCommand::new().no_deps().exec()?;
    let inherits = Regex::new(r"(?m)^\[lints\]\s*\n\s*workspace\s*=\s*true\s*$").unwrap();
    let mut failures = Vec::new();
    for (name, package) in shipped_packages(&meta) {
        let manifest = fs::read_to_string(&package.manifest_path)?;
        if !inherits.is_match(&manifest) {
            failures.push(format!(
                "{}: `{name}` ships with the SDK but does not inherit the workspace lints.\n  \
                 Fix: add `[lints]` with `workspace = true` (docs/dev/architecture.md).",
                package
                    .manifest_path
                    .strip_prefix(&meta.workspace_root)
                    .unwrap_or(&package.manifest_path)
            ));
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
    fn crate_roots_need_no_declaration() {
        for root in [
            "crates/a/src/lib.rs",
            "crates/a/src/main.rs",
            "crates/a/src/bin/tool.rs",
            "crates/a/src/bin/tool/main.rs",
            "crates/a/tests/suite.rs",
            "crates/a/build.rs",
        ] {
            assert!(!needs_declaration(root), "{root}");
        }
        assert!(needs_declaration("crates/a/src/bin/tool/args.rs"));
        assert!(needs_declaration("crates/a/src/x/y.rs"));
    }

    #[test]
    fn mod_path_and_include_declare_files() {
        let text = "mod a;\npub(crate) mod r#b;\n#[cfg_attr(wasm, path = \"c_wasm.rs\")]\nmod c;\n\
                    include!(\"../gen/d.rs\");\n// mod e;\n";
        let declared = files_declared_by("crates/x/src/m/mod.rs", text);
        for file in [
            "crates/x/src/m/a.rs",
            "crates/x/src/m/b/mod.rs",
            "crates/x/src/m/c.rs",
            "crates/x/src/m/c_wasm.rs",
            "crates/x/src/gen/d.rs",
        ] {
            assert!(declared.contains(&PathBuf::from(file)), "{file}");
        }
        assert!(!declared.contains(&PathBuf::from("crates/x/src/m/e.rs")));
    }

    #[test]
    fn a_file_other_than_mod_rs_keeps_submodules_in_its_own_folder() {
        let declared = files_declared_by("crates/x/src/m.rs", "mod a;\n");
        assert!(declared.contains(&PathBuf::from("crates/x/src/m/a.rs")));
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
    fn a_harness_runs_tests_by_path_or_in_a_list() {
        let suite = "pub async fn test_a(s: &S) {}\npub async fn test_b(s: &S) {}\npub async fn helper() {}\n";
        assert!(tests_not_run(suite, "shared::test_a(&s).await;\ntest_b,\n").is_empty());
    }

    #[test]
    fn a_wrapper_without_the_call_does_not_run_the_test() {
        let suite = "pub async fn test_a(s: &S) {}\n";
        let harness = "async fn test_a() {\n    let s = store();\n}\n";
        assert_eq!(tests_not_run(suite, harness), vec!["test_a".to_string()]);
    }

    #[test]
    fn a_test_named_only_in_a_string_or_comment_is_not_run() {
        let suite = "pub async fn test_a(s: &S) {}\n";
        let harness = "async fn test_a() {\n    let s = store(\"test_a\"); // test_a\n}\n";
        assert_eq!(tests_not_run(suite, harness), vec!["test_a".to_string()]);
    }

    #[test]
    fn snippet_paths_follow_the_preprocessor() {
        let source = include_str!("../../../docs/breez-sdk/snippets-processor/src/main.rs");
        let start = source.find("fn get_language_paths").unwrap();
        let body = &source[start..];
        let body = &body[..body[3..].find("fn ").unwrap()];
        let entry = Regex::new(r#"(?s)\("([^"]+)",\s*"[^"]+",\s*vec!\[(.*?)\]\)"#).unwrap();
        let path = Regex::new(
            r#"format!\("snippets/([^"]+)",\s*(capitalize_first\(file_base\)|file_base)\)"#,
        )
        .unwrap();
        let read: Vec<(String, Vec<String>)> = entry
            .captures_iter(body)
            .map(|e| {
                let paths = path
                    .captures_iter(&e[2])
                    .map(|p| {
                        let name = if &p[2] == "file_base" {
                            "buying_bitcoin"
                        } else {
                            "BuyingBitcoin"
                        };
                        format!("{SNIPPETS}{}", p[1].replace("{}", name))
                    })
                    .collect();
                (e[1].to_string(), paths)
            })
            .collect();
        let ours: Vec<(String, Vec<String>)> = snippet_paths("buying_bitcoin")
            .into_iter()
            .map(|(lang, paths)| (lang.to_string(), paths))
            .collect();
        assert_eq!(read.len(), 9);
        assert_eq!(ours, read);
    }

    #[test]
    fn rust_cli_changes_pass() {
        let changed = ["crates/breez-sdk/cli/src/main.rs"];
        assert_eq!(language_cli_changes(changed.into_iter()), None);
    }
}
