//! The secret `Debug` rule. A derived `Debug` prints every field, so a type in a shipped
//! crate with a field named in `SECRET_FIELDS` derives `macros::RedactedDebug` and marks
//! that field `#[redact]`, or writes its `Debug` by hand.

use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use syn::ext::IdentExt;
use syn::punctuated::Punctuated;
use syn::visit::{self, Visit};

/// Field names that hold a secret.
const SECRET_FIELDS: &[&str] = &[
    "access_token",
    "api_key",
    "api_private_key",
    "connection_string",
    "mnemonic",
    "passphrase",
    "password",
    "private_key",
    "quote_read_token",
    "read_token",
    "refresh_token",
    "secret",
    "secret_key",
    "session_token",
];

/// Types whose own `Debug` redacts them, so a secret field of that type is safe.
const SELF_REDACTING: &[&str] = &["ReadToken"];

const FIX: &str = "derive `macros::RedactedDebug` in place of `Debug` and mark the field \
                   `#[redact]`. An enum writes its `Debug` by hand, as `Seed` does in \
                   crates/breez-sdk/core/src/models/mod.rs (docs/dev/sdk-interface.md).";

pub fn secret_debug() -> Result<Vec<String>> {
    let meta = cargo_metadata::MetadataCommand::new().no_deps().exec()?;
    let mut failures = Vec::new();
    let mut scanned = Vec::new();
    let mut test_only = Vec::new();
    for package in super::shipped_packages(&meta).values() {
        let Some(dir) = package.manifest_path.parent() else {
            continue;
        };
        let mut files = Vec::new();
        rust_files(dir.join("src").as_std_path(), &mut files)?;
        for file in files {
            let shown = file
                .strip_prefix(meta.workspace_root.as_std_path())
                .unwrap_or(&file)
                .display()
                .to_string();
            let text = fs::read_to_string(&file)?;
            match syn::parse_file(&text) {
                Ok(ast) => {
                    let mut finder = Finder::default();
                    finder.visit_file(&ast);
                    let children = child_dir(&file);
                    test_only.extend(finder.test_mods.iter().map(|m| children.join(m)));
                    scanned.push((file, shown, finder.hits));
                }
                Err(e) => failures.push(format!(
                    "{shown}: cannot parse it ({e}), so the secret Debug rule could not check it."
                )),
            }
        }
    }
    for (file, shown, hits) in scanned {
        let in_test_module = test_only
            .iter()
            .any(|m| file.starts_with(m) || file == m.with_extension("rs"));
        if !in_test_module {
            failures.extend(
                hits.into_iter()
                    .map(|hit| format!("{shown}: {hit}\n  Fix: {FIX}")),
            );
        }
    }
    Ok(failures)
}

/// The `.rs` files under `dir`, leaving out test modules kept in their own files.
fn rust_files(dir: &Path, out: &mut Vec<PathBuf>) -> Result<()> {
    for entry in fs::read_dir(dir).with_context(|| format!("cannot read {}", dir.display()))? {
        let path = entry?.path();
        let name = path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or_default();
        if path.is_dir() {
            if name != "tests" {
                rust_files(&path, out)?;
            }
        } else if name.ends_with(".rs") && name != "tests.rs" && !name.ends_with("_tests.rs") {
            out.push(path);
        }
    }
    Ok(())
}

/// The directory that holds the files of the modules `file` declares.
fn child_dir(file: &Path) -> PathBuf {
    let parent = file.parent().unwrap_or(Path::new(""));
    match file.file_stem().and_then(|s| s.to_str()) {
        Some("lib" | "main" | "mod") | None => parent.to_path_buf(),
        Some(stem) => parent.join(stem),
    }
}

#[derive(Default)]
struct Finder {
    hits: Vec<String>,
    /// Modules declared `#[cfg(test)] mod name;`, whose files hold no shipped code.
    test_mods: Vec<String>,
}

impl Finder {
    fn check<'a>(
        &mut self,
        ty: &syn::Ident,
        attrs: &[syn::Attribute],
        fields: impl Iterator<Item = &'a syn::Field>,
    ) {
        let derives = derives(attrs);
        let debug = derives.iter().any(|d| d == "Debug");
        let redacted = derives.iter().any(|d| d == "RedactedDebug");
        for field in fields {
            let Some(name) = field.ident.as_ref().map(|i| i.unraw().to_string()) else {
                continue;
            };
            if !SECRET_FIELDS.contains(&name.as_str()) || redacts_itself(&field.ty) {
                continue;
            }
            if debug {
                self.hits.push(format!(
                    "`{ty}` derives `Debug` over `{name}`, so a log line can print the secret."
                ));
                return;
            }
            if redacted && !field.attrs.iter().any(|a| a.path().is_ident("redact")) {
                self.hits.push(format!(
                    "`{ty}` derives `RedactedDebug` but does not mark `{name}` `#[redact]`."
                ));
            }
        }
    }
}

impl<'ast> Visit<'ast> for Finder {
    fn visit_item_mod(&mut self, item: &'ast syn::ItemMod) {
        if !is_cfg_test(&item.attrs) {
            visit::visit_item_mod(self, item);
        } else if item.content.is_none() {
            self.test_mods.push(item.ident.unraw().to_string());
        }
    }

    fn visit_item_struct(&mut self, item: &'ast syn::ItemStruct) {
        if !is_cfg_test(&item.attrs) {
            self.check(&item.ident, &item.attrs, item.fields.iter());
            visit::visit_item_struct(self, item);
        }
    }

    fn visit_item_enum(&mut self, item: &'ast syn::ItemEnum) {
        if !is_cfg_test(&item.attrs) {
            let fields = item.variants.iter().flat_map(|v| v.fields.iter());
            self.check(&item.ident, &item.attrs, fields);
            visit::visit_item_enum(self, item);
        }
    }
}

/// The last path segment of every derive, `cfg_attr` ones included.
fn derives(attrs: &[syn::Attribute]) -> Vec<String> {
    let mut out = Vec::new();
    for attr in attrs {
        if attr.path().is_ident("derive") {
            derive_names(&attr.meta, &mut out);
        } else if attr.path().is_ident("cfg_attr")
            && let Ok(metas) =
                attr.parse_args_with(Punctuated::<syn::Meta, syn::Token![,]>::parse_terminated)
        {
            for meta in metas.iter().skip(1) {
                if meta.path().is_ident("derive") {
                    derive_names(meta, &mut out);
                }
            }
        }
    }
    out
}

fn derive_names(meta: &syn::Meta, out: &mut Vec<String>) {
    if let Ok(list) = meta.require_list()
        && let Ok(paths) =
            list.parse_args_with(Punctuated::<syn::Path, syn::Token![,]>::parse_terminated)
    {
        out.extend(
            paths
                .iter()
                .filter_map(|p| p.segments.last())
                .map(|s| s.ident.to_string()),
        );
    }
}

fn redacts_itself(ty: &syn::Type) -> bool {
    struct Names(bool);
    impl<'ast> Visit<'ast> for Names {
        fn visit_path_segment(&mut self, segment: &'ast syn::PathSegment) {
            self.0 |= SELF_REDACTING.iter().any(|name| segment.ident == name);
            visit::visit_path_segment(self, segment);
        }
    }
    let mut names = Names(false);
    names.visit_type(ty);
    names.0
}

fn is_cfg_test(attrs: &[syn::Attribute]) -> bool {
    attrs.iter().any(|a| {
        a.path().is_ident("cfg")
            && a.meta
                .require_list()
                .is_ok_and(|list| list.tokens.to_string() == "test")
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn find(text: &str) -> Finder {
        let mut finder = Finder::default();
        finder.visit_file(&syn::parse_file(text).unwrap());
        finder
    }

    #[test]
    fn flags_a_debug_that_prints_a_secret() {
        let finder = find(
            "
            #[derive(Clone, std::fmt::Debug)]
            pub struct Proxy { pub host: String, pub password: Option<String> }

            #[cfg_attr(feature = \"x\", derive(Debug))]
            enum Auth { Basic { user: String, r#secret: String }, None }

            #[derive(macros::RedactedDebug)]
            struct Missed { #[redact] api_key: String, read_token: String }

            #[derive(macros::RedactedDebug)]
            struct Redacted { #[redact] api_key: String }

            #[derive(Debug)]
            struct Plain { host: String, read_token: Option<ReadToken> }

            #[cfg(test)]
            #[derive(Debug)]
            struct Fixture { mnemonic: String }

            #[cfg(test)]
            mod tests {
                #[derive(Debug)]
                struct Fixture { mnemonic: String }
            }

            #[cfg(test)]
            mod testing;
        ",
        );
        assert_eq!(finder.hits.len(), 3, "{:?}", finder.hits);
        assert!(finder.hits[0].starts_with("`Proxy` derives `Debug` over `password`"));
        assert!(finder.hits[1].starts_with("`Auth` derives `Debug` over `secret`"));
        assert!(finder.hits[2].starts_with("`Missed` derives `RedactedDebug`"));
        assert_eq!(finder.test_mods, ["testing"]);
    }

    #[test]
    fn finds_the_files_of_declared_modules() {
        assert_eq!(child_dir(Path::new("a/src/lib.rs")), Path::new("a/src"));
        assert_eq!(child_dir(Path::new("a/src/x/mod.rs")), Path::new("a/src/x"));
        assert_eq!(child_dir(Path::new("a/src/x.rs")), Path::new("a/src/x"));
    }
}
