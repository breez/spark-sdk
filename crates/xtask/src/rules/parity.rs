//! Rules that hold the wasm package to its two sources of truth: each TypeScript
//! interface for a type JavaScript implements matches the extern block Rust calls it
//! through, and the wasm wrappers expose the methods core exports through UniFFI.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use regex_lite::Regex;

const WASM_SRC: &str = "crates/breez-sdk/wasm/src";
const CORE_SRC: &str = "crates/breez-sdk/core/src";

/// The core types the wasm package wraps, with the file that holds each wrapper.
const WRAPPED_TYPES: &[(&str, &str)] = &[
    ("BreezSdk", "sdk.rs"),
    ("SdkBuilder", "sdk_builder.rs"),
    ("TokenIssuer", "issuer.rs"),
];

/// Public in core for Rust callers only. Both take internal types that UniFFI and
/// wasm cannot pass (`LnurlServerClient`, `SparkWallet`).
const RUST_ONLY_METHODS: &[(&str, &str)] = &[
    ("SdkBuilder", "with_lnurl_server_client"),
    ("SdkBuilder", "with_partner_jwt"),
    ("TokenIssuer", "new"),
];

/// A member of a TypeScript interface, or a method an extern block imports.
#[derive(Debug)]
struct Member {
    line: usize,
    /// `None` for a TypeScript property that is not a function.
    params: Option<Vec<(String, String)>>,
}

#[derive(Debug, PartialEq, Eq, Clone, Copy)]
enum Kind {
    /// A 64 or 128 bit integer, which JavaScript holds as a `bigint`.
    Wide,
    /// Any other Rust number, which JavaScript holds as a `number`.
    Narrow,
    Other,
}

/// Each TypeScript interface in the wasm crate against the extern block of the type
/// with the same `typescript_type`: the same member names, parameter counts and
/// `bigint` positions.
pub fn ts_interfaces() -> Result<Vec<String>> {
    let mut interfaces = BTreeMap::new();
    let mut externs: BTreeMap<String, (String, BTreeMap<String, Member>)> = BTreeMap::new();
    let mut reflected: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    for path in rust_files(Path::new(WASM_SRC))? {
        let file = path.display().to_string();
        if file.contains("/tests/") || file.ends_with("/tests.rs") {
            continue;
        }
        let text = fs::read_to_string(&path)?;
        for (name, members) in ts_interfaces_in(&text) {
            interfaces.insert(name, (file.clone(), members));
        }
        for (name, members) in extern_methods_in(&text) {
            externs
                .entry(name)
                .or_insert_with(|| (file.clone(), BTreeMap::new()))
                .1
                .extend(members);
        }
        reflected
            .entry(file)
            .or_default()
            .extend(reflected_names(&text));
    }

    let mut failures = Vec::new();
    for (name, (file, imported)) in &externs {
        let Some((ts_file, declared)) = interfaces.get(name) else {
            failures.push(format!(
                "{file}: Rust imports methods of `{name}` and no TypeScript interface declares it.\n  \
                 Fix: add `export interface {name}` in a `typescript_custom_section` beside the \
                 extern block."
            ));
            continue;
        };
        let read = &reflected[ts_file];
        for (member, ts) in declared {
            if !imported.contains_key(member) && !read.contains(member) {
                failures.push(format!(
                    "{ts_file}:{}: `{name}.{member}` is in the TypeScript interface, and Rust \
                     never calls it.\n  Fix: remove it from the interface, or import it in the \
                     extern block (a name read through `js_sys::Reflect` counts).",
                    ts.line
                ));
            }
        }
        for (member, rust) in imported {
            let Some(ts) = declared.get(member) else {
                failures.push(format!(
                    "{file}:{}: Rust calls `{name}.{member}`, and the TypeScript interface in \
                     {ts_file} does not declare it.\n  Fix: add it to the interface, with the \
                     parameters the extern block passes.",
                    rust.line
                ));
                continue;
            };
            failures.extend(compare_params(name, member, file, rust, ts_file, ts));
        }
    }
    Ok(failures)
}

fn compare_params(
    name: &str,
    member: &str,
    file: &str,
    rust: &Member,
    ts_file: &str,
    ts: &Member,
) -> Vec<String> {
    let (Some(rust_params), Some(ts_params)) = (&rust.params, &ts.params) else {
        return Vec::new();
    };
    if rust_params.len() != ts_params.len() {
        return vec![format!(
            "{ts_file}:{}: `{name}.{member}` takes {} parameter(s) in the TypeScript interface, \
             and Rust passes {} ({file}:{}).\n  Fix: make the interface list the parameters the \
             extern block passes, in order.",
            ts.line,
            ts_params.len(),
            rust_params.len(),
            rust.line
        )];
    }
    let mut failures = Vec::new();
    for ((rust_name, rust_ty), (ts_name, ts_ty)) in rust_params.iter().zip(ts_params) {
        let rust_kind = rust_kind(rust_ty);
        let ts_bigint = ts_ty
            .split(|c: char| !c.is_alphanumeric())
            .any(|w| w == "bigint");
        let fix = match rust_kind {
            Kind::Wide if !ts_bigint => "declare it `bigint` in the interface",
            Kind::Narrow if ts_bigint => "declare it `number` in the interface",
            _ => continue,
        };
        failures.push(format!(
            "{ts_file}:{}: `{name}.{member}` declares `{ts_name}: {ts_ty}`, and Rust passes \
             `{rust_name}: {rust_ty}`, which JavaScript receives as a {}.\n  Fix: {fix}.",
            ts.line,
            if rust_kind == Kind::Wide {
                "bigint"
            } else {
                "number"
            }
        ));
    }
    failures
}

fn rust_kind(ty: &str) -> Kind {
    let ty = ty.trim().trim_start_matches('&');
    let ty = ty
        .strip_prefix("Option<")
        .and_then(|t| t.strip_suffix('>'))
        .unwrap_or(ty);
    match ty.trim() {
        "u64" | "i64" | "u128" | "i128" => Kind::Wide,
        "u8" | "u16" | "u32" | "i8" | "i16" | "i32" | "f32" | "f64" | "usize" | "isize" => {
            Kind::Narrow
        }
        _ => Kind::Other,
    }
}

/// `export interface X { .. }` declarations in the TypeScript text of a Rust file.
fn ts_interfaces_in(text: &str) -> Vec<(String, BTreeMap<String, Member>)> {
    let interface =
        Regex::new(r"(?s)export interface (\w+)(?:\s+extends\s+[^{]+)?\s*\{(.*?)\n\}").unwrap();
    let comment = Regex::new(r"(?s)/\*.*?\*/|//[^\n]*").unwrap();
    let member = Regex::new(r"(?s)^\s*(\w+)\??\s*(.*)$").unwrap();
    interface
        .captures_iter(text)
        .map(|c| {
            let body_start = c.get(2).unwrap().start();
            // Blank comments out instead of removing them, so offsets keep their lines.
            let body = comment.replace_all(&c[2], |m: &regex_lite::Captures| {
                m[0].replace(|ch: char| ch != '\n', " ")
            });
            let mut members = BTreeMap::new();
            let mut offset = 0;
            for statement in split_top_level(&body, ';') {
                let start = offset + statement.len() - statement.trim_start().len();
                offset += statement.len() + 1;
                let Some(m) = member.captures(statement) else {
                    continue;
                };
                let rest = m[2].trim_start();
                let signature = rest.strip_prefix(':').map_or(rest, str::trim_start);
                let params = signature
                    .starts_with('(')
                    .then(|| parenthesized(signature))
                    .flatten()
                    .map(|p| parse_params(p, true));
                members.insert(
                    m[1].to_string(),
                    Member {
                        line: line_of(text, body_start + start),
                        params,
                    },
                );
            }
            (c[1].to_string(), members)
        })
        .collect()
}

/// The methods each `extern "C"` block imports, by the type's TypeScript name.
fn extern_methods_in(text: &str) -> Vec<(String, BTreeMap<String, Member>)> {
    let block = Regex::new(r#"(?s)extern "C" \{(.*?)\n\}"#).unwrap();
    let ts_type =
        Regex::new(r#"typescript_type\s*=\s*"(\w+)"[^\]]*\)\]\s*pub type (\w+);"#).unwrap();
    let method = Regex::new(
        r"(?s)#\[wasm_bindgen\(([^\]]*)\)\]\s*(?:pub(?:\([a-z]+\))?\s+)?fn\s+(\w+)\s*\(",
    )
    .unwrap();
    let js_name = Regex::new(r#"js_name\s*=\s*"?(\w+)"?"#).unwrap();
    let this = Regex::new(r"^\s*this\s*:\s*&\s*(\w+)").unwrap();
    let mut by_type: BTreeMap<String, BTreeMap<String, Member>> = BTreeMap::new();
    for b in block.captures_iter(text) {
        let body = b.get(1).unwrap();
        let names: BTreeMap<&str, &str> = ts_type
            .captures_iter(body.as_str())
            .map(|c| (c.get(2).unwrap().as_str(), c.get(1).unwrap().as_str()))
            .collect();
        for m in method.captures_iter(body.as_str()) {
            let attrs = &m[1];
            if !attrs.split(',').any(|a| a.trim() == "method") {
                continue;
            }
            let after = &body.as_str()[m.get(0).unwrap().end() - 1..];
            let Some(params) = parenthesized(after) else {
                continue;
            };
            let Some(rust_type) = this.captures(params).map(|c| c[1].to_string()) else {
                continue;
            };
            let Some(ts_name) = names.get(rust_type.as_str()) else {
                continue;
            };
            let name = js_name
                .captures(attrs)
                .map_or_else(|| m[2].to_string(), |c| c[1].to_string());
            let mut params = parse_params(params, false);
            params.remove(0);
            by_type.entry((*ts_name).to_string()).or_default().insert(
                name,
                Member {
                    line: line_of(text, body.start() + m.get(0).unwrap().start()),
                    params: Some(params),
                },
            );
        }
    }
    by_type.into_iter().collect()
}

/// Property names Rust reads off a JavaScript object with `js_sys::Reflect`.
fn reflected_names(text: &str) -> BTreeSet<String> {
    Regex::new(r#"Reflect::(?:get|has)\([^;]*?"(\w+)""#)
        .unwrap()
        .captures_iter(text)
        .map(|c| c[1].to_string())
        .collect()
}

/// The text inside the parentheses that `text` starts with.
fn parenthesized(text: &str) -> Option<&str> {
    let mut depth = 0usize;
    for (i, c) in text.char_indices() {
        match c {
            '(' => depth += 1,
            ')' => {
                depth -= 1;
                if depth == 0 {
                    return Some(&text[1..i]);
                }
            }
            _ => {}
        }
    }
    None
}

/// `name: type` pairs of a parameter list. TypeScript marks optional ones `name?`.
fn parse_params(list: &str, typescript: bool) -> Vec<(String, String)> {
    split_top_level(list, ',')
        .into_iter()
        .map(str::trim)
        .filter(|p| !p.is_empty())
        .map(|p| {
            let (name, ty) = p.split_once(':').unwrap_or((p, ""));
            let name = if typescript {
                name.trim().trim_end_matches('?')
            } else {
                name.trim()
            };
            (
                name.to_string(),
                ty.split_whitespace().collect::<Vec<_>>().join(" "),
            )
        })
        .collect()
}

/// Splits on `separator` outside brackets. The `>` of `=>` and `->` closes nothing.
fn split_top_level(text: &str, separator: char) -> Vec<&str> {
    let mut parts = Vec::new();
    let mut depth = 0i32;
    let mut start = 0;
    let mut previous = ' ';
    for (i, c) in text.char_indices() {
        match c {
            '(' | '[' | '{' | '<' => depth += 1,
            '>' if previous == '=' || previous == '-' => {}
            ')' | ']' | '}' | '>' => depth -= 1,
            c if c == separator && depth == 0 => {
                parts.push(&text[start..i]);
                start = i + c.len_utf8();
            }
            _ => {}
        }
        previous = c;
    }
    parts.push(&text[start..]);
    parts
}

fn line_of(text: &str, offset: usize) -> usize {
    text[..offset].matches('\n').count() + 1
}

/// The methods of `BreezSdk`, `SdkBuilder` and `TokenIssuer` that core exports through
/// UniFFI against the ones the wasm wrappers expose.
pub fn sdk_methods() -> Result<Vec<String>> {
    let core_files: Vec<(String, String)> = rust_files(Path::new(CORE_SRC))?
        .into_iter()
        .map(|path| Ok((path.display().to_string(), fs::read_to_string(&path)?)))
        .collect::<Result<_>>()?;
    let mut failures = Vec::new();
    for (ty, wrapper) in WRAPPED_TYPES {
        let mut exported = BTreeMap::new();
        let mut rust_only = BTreeMap::new();
        for (file, text) in &core_files {
            for (attrs, methods) in impl_blocks(text, ty) {
                let target = if attrs.contains("uniffi::export") {
                    &mut exported
                } else {
                    &mut rust_only
                };
                for (method, line) in methods {
                    target.insert(method, format!("{file}:{line}"));
                }
            }
        }
        let wrapper = format!("{WASM_SRC}/{wrapper}");
        let text =
            fs::read_to_string(&wrapper).with_context(|| format!("cannot read {wrapper}"))?;
        let wrapped: BTreeMap<String, usize> = impl_blocks(&text, ty)
            .into_iter()
            .filter(|(attrs, _)| attrs.contains("wasm_bindgen"))
            .flat_map(|(_, methods)| methods)
            .collect();

        for (method, at) in &exported {
            if !wrapped.contains_key(method) {
                failures.push(format!(
                    "{at}: `{ty}::{method}` is exported through UniFFI and has no wrapper in \
                     {wrapper}.\n  Fix: add the wrapper (docs/dev/sdk-interface.md)."
                ));
            }
        }
        for (method, line) in &wrapped {
            if !exported.contains_key(method) {
                failures.push(format!(
                    "{wrapper}:{line}: `{ty}::{method}` has a wasm wrapper, and core does not \
                     export it through UniFFI.\n  Fix: put it in a core `impl {ty}` block that \
                     carries `uniffi::export`, or remove the wrapper."
                ));
            }
        }
        for (method, at) in &rust_only {
            if !RUST_ONLY_METHODS.contains(&(ty, method.as_str())) && !exported.contains_key(method)
            {
                failures.push(format!(
                    "{at}: `{ty}::{method}` is public in core, outside every block UniFFI \
                     exports.\n  Fix: export it and wrap it in wasm (docs/dev/sdk-interface.md), \
                     make it `pub(crate)`, or, for a method only Rust callers should have, add it \
                     to RUST_ONLY_METHODS in crates/xtask/src/rules/parity.rs."
                ));
            }
        }
    }
    for (ty, method) in RUST_ONLY_METHODS {
        let still_rust_only = core_files.iter().any(|(_, text)| {
            impl_blocks(text, ty).iter().any(|(attrs, methods)| {
                !attrs.contains("uniffi::export") && methods.iter().any(|(m, _)| m == method)
            })
        });
        if !still_rust_only {
            failures.push(format!(
                "crates/xtask/src/rules/parity.rs: RUST_ONLY_METHODS lists `{ty}::{method}`, which \
                 is no longer a Rust-only method of core.\n  Fix: remove it from the list."
            ));
        }
    }
    Ok(failures)
}

/// The attributes and public methods (name, line) of each top-level `impl <ty> {`.
fn impl_blocks(text: &str, ty: &str) -> Vec<(String, Vec<(String, usize)>)> {
    let start = Regex::new(&format!(r"^impl {ty}\s*\{{")).unwrap();
    let method = Regex::new(r"^    pub (?:async )?fn (\w+)").unwrap();
    let lines: Vec<&str> = text.lines().collect();
    let mut blocks = Vec::new();
    let mut i = 0;
    while i < lines.len() {
        if !start.is_match(lines[i]) {
            i += 1;
            continue;
        }
        let mut first = i;
        while first > 0 {
            let above = lines[first - 1];
            if above.starts_with("#[") || above.starts_with(")]") || above.starts_with("    ") {
                first -= 1;
            } else {
                break;
            }
        }
        let attrs = lines[first..i].join("\n");
        let mut methods = Vec::new();
        i += 1;
        while i < lines.len() && lines[i] != "}" {
            if let Some(c) = method.captures(lines[i]) {
                methods.push((c[1].to_string(), i + 1));
            }
            i += 1;
        }
        blocks.push((attrs, methods));
    }
    blocks
}

fn rust_files(dir: &Path) -> Result<Vec<PathBuf>> {
    let mut files = Vec::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(dir) = stack.pop() {
        for entry in fs::read_dir(&dir).with_context(|| format!("cannot read {}", dir.display()))? {
            let path = entry?.path();
            if path.is_dir() {
                stack.push(path);
            } else if path.extension().is_some_and(|e| e == "rs") {
                files.push(path);
            }
        }
    }
    files.sort();
    Ok(files)
}

#[cfg(test)]
mod tests {
    use super::*;

    const STORE: &str = r##"
#[wasm_bindgen(typescript_custom_section)]
const STORE_INTERFACE: &'static str = r#"export interface Store {
    /** Saves `amount`. */
    save: (key: string, amount: number) => Promise<void>;
    load(key: string): Promise<string>;
    isFast?(): boolean;
    stale: () => void;
}"#;

#[wasm_bindgen]
extern "C" {
    #[wasm_bindgen(typescript_type = "Store")]
    pub type Store;

    #[wasm_bindgen(structural, method, js_name = save, catch)]
    pub fn save(this: &Store, key: String, amount: u64) -> Result<Promise, JsValue>;

    #[wasm_bindgen(structural, method, js_name = "load", catch)]
    pub fn load(
        this: &Store,
        key: String,
        cache: Option<HashMap<String, u32>>,
    ) -> Result<Promise, JsValue>;

    #[wasm_bindgen(structural, method, js_name = flush, catch)]
    pub fn flush(this: &Store) -> Result<Promise, JsValue>;
}

fn is_fast(store: &Store) -> bool {
    js_sys::Reflect::get(store, &JsValue::from_str("isFast")).is_ok()
}
"##;

    #[test]
    fn interfaces_and_externs_are_read_with_their_parameters() {
        let interfaces = ts_interfaces_in(STORE);
        let (name, members) = &interfaces[0];
        assert_eq!(name, "Store");
        assert_eq!(
            members.keys().collect::<Vec<_>>(),
            ["isFast", "load", "save", "stale"]
        );
        assert_eq!(members["save"].line, 5);
        assert_eq!(
            members["save"].params.as_deref().unwrap(),
            [
                ("key".to_string(), "string".to_string()),
                ("amount".to_string(), "number".to_string())
            ]
        );

        let externs = extern_methods_in(STORE);
        let (name, imported) = &externs[0];
        assert_eq!(name, "Store");
        assert_eq!(
            imported.keys().collect::<Vec<_>>(),
            ["flush", "load", "save"]
        );
        assert_eq!(imported["load"].params.as_ref().unwrap().len(), 2);
        assert!(reflected_names(STORE).contains("isFast"));
    }

    #[test]
    fn a_wide_integer_needs_bigint_and_counts_must_match() {
        let ts = &ts_interfaces_in(STORE)[0].1;
        let rust = &extern_methods_in(STORE)[0].1;
        let save = compare_params("Store", "save", "f.rs", &rust["save"], "f.rs", &ts["save"]);
        assert_eq!(save.len(), 1);
        assert!(save[0].contains("declare it `bigint`"), "{}", save[0]);
        let load = compare_params("Store", "load", "f.rs", &rust["load"], "f.rs", &ts["load"]);
        assert!(load[0].contains("takes 1 parameter(s)"), "{}", load[0]);
        assert_eq!(rust_kind("Option<u128>"), Kind::Wide);
        assert_eq!(rust_kind("u32"), Kind::Narrow);
        assert_eq!(rust_kind("String"), Kind::Other);
    }

    #[test]
    fn impl_blocks_carry_their_attributes() {
        let text = "\
#[cfg_attr(
    feature = \"uniffi\",
    uniffi::export(async_runtime = \"tokio\")
)]
impl Sdk {
    pub async fn get_info(&self) {}
    pub(crate) fn internal(&self) {}
}

impl Sdk {
    pub fn rust_only(&self) {}
}
";
        let blocks = impl_blocks(text, "Sdk");
        assert_eq!(blocks.len(), 2);
        assert!(blocks[0].0.contains("uniffi::export"));
        assert_eq!(blocks[0].1, [("get_info".to_string(), 6)]);
        assert!(!blocks[1].0.contains("uniffi::export"));
        assert_eq!(blocks[1].1, [("rust_only".to_string(), 11)]);
    }

    #[test]
    fn the_arrow_of_a_callback_closes_no_bracket() {
        assert_eq!(
            split_top_level("cb: (x: number) => void, n: Map<string, number>", ','),
            ["cb: (x: number) => void", " n: Map<string, number>"]
        );
    }
}
