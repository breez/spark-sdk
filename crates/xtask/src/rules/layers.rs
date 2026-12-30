//! The crate layer rule. The table in docs/dev/architecture.md puts each workspace
//! crate on a layer, and a crate depends only on crates on a lower one.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;

use anyhow::{Context, Result, bail};
use cargo_metadata::{DependencyKind, Package};

const ARCHITECTURE: &str = "docs/dev/architecture.md";
const TABLE_HEADING: &str = "## Crate layers";

/// Edges the layer order allows and the design does not: the first crate reaches the
/// second only through the third.
const INDIRECT: &[(&str, &str, &str)] = &[("breez-sdk-spark", "spark", "spark-wallet")];

#[derive(Debug, PartialEq, Eq, Clone, Copy)]
enum Layer {
    /// Ships with the SDK.
    Shipped(u32),
    /// A tool or a test crate.
    Tool,
}

pub fn crate_layers() -> Result<Vec<String>> {
    let text =
        fs::read_to_string(ARCHITECTURE).with_context(|| format!("cannot read {ARCHITECTURE}"))?;
    let (table, mut failures) = parse_table(&text);
    let meta = cargo_metadata::MetadataCommand::new().no_deps().exec()?;
    let members: BTreeMap<&str, &Package> = meta
        .workspace_packages()
        .into_iter()
        .map(|p| (p.name.as_str(), p))
        .collect();
    for name in members.keys().filter(|n| !table.contains_key(**n)) {
        failures.push(format!(
            "{ARCHITECTURE}: the workspace crate `{name}` has no row in the crate layer table.\n  \
             Fix: add one, with the layer of its highest dependency plus one, or `tool` if it does \
             not ship."
        ));
    }
    for name in table.keys().filter(|n| !members.contains_key(n.as_str())) {
        failures.push(format!(
            "{ARCHITECTURE}: the crate layer table lists `{name}`, which is not a workspace \
             crate.\n  Fix: remove its row."
        ));
    }
    for (name, package) in &members {
        let manifest = package
            .manifest_path
            .strip_prefix(&meta.workspace_root)
            .unwrap_or(&package.manifest_path);
        failures.extend(edges(name, manifest.as_str(), package, &table));
    }
    Ok(failures)
}

fn edges(
    name: &str,
    manifest: &str,
    package: &Package,
    table: &BTreeMap<String, Layer>,
) -> Vec<String> {
    let Some(&Layer::Shipped(layer)) = table.get(name) else {
        return Vec::new();
    };
    let dependencies: BTreeSet<&str> = package
        .dependencies
        .iter()
        .filter(|d| d.kind != DependencyKind::Development && d.path.is_some())
        .map(|d| d.name.as_str())
        .collect();
    let mut failures = Vec::new();
    for dependency in dependencies {
        let at = format!("`{name}` (layer {layer}) depends on `{dependency}`");
        match table.get(dependency) {
            Some(Layer::Tool) => failures.push(format!(
                "{manifest}: {at}, a tool or test crate, which does not ship.\n  Fix: move what \
                 it needs into a crate that ships, or drop the dependency."
            )),
            Some(&Layer::Shipped(theirs)) if theirs >= layer => failures.push(format!(
                "{manifest}: {at} (layer {theirs}), and a crate depends only on lower layers.\n  \
                 Fix: move the code both need down a layer. If the layering itself changed, \
                 change the table in {ARCHITECTURE}."
            )),
            _ => {}
        }
        if let Some((_, _, via)) = INDIRECT
            .iter()
            .find(|(from, to, _)| *from == name && *to == dependency)
        {
            failures.push(format!(
                "{manifest}: `{name}` depends on `{dependency}` directly, and reaches it only \
                 through `{via}`.\n  Fix: use what `{via}` re-exports, adding the re-export \
                 there if it is missing, and drop the dependency."
            ));
        }
    }
    failures
}

/// The directories of the crates the SDK ships, from the crate layer table.
pub fn shipped_directories() -> Result<Vec<String>> {
    let text =
        fs::read_to_string(ARCHITECTURE).with_context(|| format!("cannot read {ARCHITECTURE}"))?;
    let directories = shipped_directories_in(&text);
    if directories.is_empty() {
        bail!("{ARCHITECTURE}: the crate layer table lists no shipped crate with a directory");
    }
    Ok(directories)
}

fn shipped_directories_in(text: &str) -> Vec<String> {
    let (table, _) = parse_table(text);
    table_rows(text)
        .into_iter()
        .flatten()
        .filter_map(|cells| {
            let name = cells.first()?.trim_matches('`');
            let dir = cells.get(2)?.trim_matches('`');
            matches!(table.get(name), Some(Layer::Shipped(_))).then(|| format!("{dir}/"))
        })
        .collect()
}

/// The cells of each body row of the crate layer table, or `None` without its heading.
fn table_rows(text: &str) -> Option<impl Iterator<Item = Vec<&str>>> {
    let (_, section) = text.split_once(TABLE_HEADING)?;
    Some(
        section
            .lines()
            .skip_while(|l| !l.starts_with('|'))
            .take_while(|l| l.starts_with('|'))
            .skip(2)
            .map(|row| row.trim_matches('|').split('|').map(str::trim).collect()),
    )
}

/// The crate layer table: one row per crate, `| `name` | layer | role |`.
fn parse_table(text: &str) -> (BTreeMap<String, Layer>, Vec<String>) {
    let mut table = BTreeMap::new();
    let mut failures = Vec::new();
    let Some(rows) = table_rows(text) else {
        failures.push(format!(
            "{ARCHITECTURE}: no `{TABLE_HEADING}` section.\n  Fix: restore it: check-rules reads \
             the crate layers from it."
        ));
        return (table, failures);
    };
    for cells in rows {
        let name = cells[0].trim_matches('`');
        let layer = match cells.get(1) {
            Some(&"tool") => Some(Layer::Tool),
            Some(cell) => cell.parse().ok().map(Layer::Shipped),
            None => None,
        };
        match layer {
            Some(_) if table.contains_key(name) => failures.push(format!(
                "{ARCHITECTURE}: the crate layer table lists `{name}` twice.\n  Fix: keep one row."
            )),
            Some(layer) => {
                table.insert(name.to_string(), layer);
            }
            None => failures.push(format!(
                "{ARCHITECTURE}: the crate layer row for `{name}` has no layer.\n  Fix: give it a \
                 number, or `tool` for a crate that does not ship."
            )),
        }
    }
    (table, failures)
}

#[cfg(test)]
mod tests;
