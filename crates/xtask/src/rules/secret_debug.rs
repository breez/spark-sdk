//! The secret `Debug` rule. A derived `Debug` prints every field, so a type in a shipped
//! crate that holds a password, key or mnemonic writes its `Debug` by hand and redacts it.

use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use syn::ext::IdentExt;
use syn::punctuated::Punctuated;
use syn::visit::{self, Visit};

/// Field names that hold a secret. A field whose own type redacts it, such as a `Seed`,
/// goes by another name and is not listed.
const SECRET_FIELDS: &[&str] = &[
    "access_token",
    "api_key",
    "mnemonic",
    "passphrase",
    "password",
    "private_key",
    "refresh_token",
    "secret",
    "secret_key",
];

pub fn secret_debug() -> Result<Vec<String>> {
    let meta = cargo_metadata::MetadataCommand::new().no_deps().exec()?;
    let mut failures = Vec::new();
    for package in super::shipped_packages(&meta).values() {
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
            failures.extend(hits(&text).with_context(|| format!("cannot parse {shown}"))?.into_iter().map(
                |(ty, field)| {
                    format!(
                        "{shown}: `{ty}` derives `Debug` over `{field}`, so a log line can print \
                         the secret.\n  Fix: write the `Debug` impl by hand and redact the field, \
                         as `Seed` does in crates/breez-sdk/core/src/models/mod.rs \
                         (docs/dev/sdk-interface.md)."
                    )
                },
            ));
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

/// Each type in `text` that derives `Debug`, with the first secret field it holds.
fn hits(text: &str) -> Result<Vec<(String, String)>> {
    let mut finder = Finder::default();
    finder.visit_file(&syn::parse_file(text)?);
    Ok(finder.hits)
}

#[derive(Default)]
struct Finder {
    hits: Vec<(String, String)>,
}

impl Finder {
    fn check<'a>(&mut self, ty: &syn::Ident, fields: impl Iterator<Item = &'a syn::Field>) {
        let secret = fields
            .filter_map(|f| f.ident.as_ref().map(|i| i.unraw().to_string()))
            .find(|name| SECRET_FIELDS.contains(&name.as_str()));
        if let Some(field) = secret {
            self.hits.push((ty.to_string(), field));
        }
    }
}

impl<'ast> Visit<'ast> for Finder {
    fn visit_item_mod(&mut self, item: &'ast syn::ItemMod) {
        if !is_cfg_test(&item.attrs) {
            visit::visit_item_mod(self, item);
        }
    }

    fn visit_item_struct(&mut self, item: &'ast syn::ItemStruct) {
        if derives_debug(&item.attrs) {
            self.check(&item.ident, item.fields.iter());
        }
        visit::visit_item_struct(self, item);
    }

    fn visit_item_enum(&mut self, item: &'ast syn::ItemEnum) {
        if derives_debug(&item.attrs) {
            self.check(
                &item.ident,
                item.variants.iter().flat_map(|v| v.fields.iter()),
            );
        }
        visit::visit_item_enum(self, item);
    }
}

fn derives_debug(attrs: &[syn::Attribute]) -> bool {
    attrs
        .iter()
        .filter(|a| a.path().is_ident("derive"))
        .any(|a| {
            a.parse_args_with(Punctuated::<syn::Path, syn::Token![,]>::parse_terminated)
                .is_ok_and(|paths| {
                    paths
                        .iter()
                        .any(|p| p.segments.last().is_some_and(|s| s.ident == "Debug"))
                })
        })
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

    #[test]
    fn flags_a_derived_debug_over_a_secret() {
        let text = "
            #[derive(Clone, std::fmt::Debug)]
            pub struct Proxy { pub host: String, pub password: Option<String> }

            #[derive(Debug)]
            enum Auth { Basic { user: String, r#secret: String }, None }

            #[derive(Debug)]
            struct Plain { host: String }

            #[derive(Clone)]
            struct Redacted { api_key: String }

            #[cfg(test)]
            mod tests {
                #[derive(Debug)]
                struct Fixture { mnemonic: String }
            }
        ";
        let found = hits(text).unwrap();
        assert_eq!(
            found,
            [
                ("Proxy".to_string(), "password".to_string()),
                ("Auth".to_string(), "secret".to_string()),
            ]
        );
    }
}
