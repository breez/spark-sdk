//! The amount rule. In the crates the SDK ships, an added line may not convert between
//! sats and millisats by hand, nor read a missing amount as zero.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;

use anyhow::Result;
use regex_lite::Regex;

use super::layers;
use super::shipped::{is_test_file, test_module_lines};

/// Where the conversions live, so the only file allowed to write them out.
const HELPERS: &str = "crates/utils/src/amount.rs";
/// A comment carrying this, on the line or the one above, exempts the line.
const MARKER: &str = "// amount:";

#[derive(Debug, PartialEq, Eq)]
enum Finding {
    Conversion,
    ZeroDefault,
}

pub fn amount_conversions(added: &BTreeMap<String, BTreeSet<usize>>) -> Result<Vec<String>> {
    let shipped = layers::shipped_directories()?;
    let mut failures = Vec::new();
    for (file, lines) in added {
        let in_shipped_src = shipped
            .iter()
            .any(|dir| file.starts_with(dir.as_str()) && file[dir.len()..].starts_with("src/"));
        if !in_shipped_src || !file.ends_with(".rs") || file == HELPERS || is_test_file(file) {
            continue;
        }
        let Ok(text) = fs::read_to_string(file) else {
            continue;
        };
        for (n, finding) in findings(&text, lines) {
            failures.push(match finding {
                Finding::Conversion => format!(
                    "{file}:{n}: converts between sats and millisats by hand.\n  Fix: use \
                     `msat_to_sat_floor`, `msat_to_sat_ceil` or `sat_to_msat` from \
                     `utils::amount`, which name the rounding. If the 1000 is another unit, \
                     such as a feerate per kvB, say so in a `{MARKER} <unit>` comment on the \
                     line or above it."
                ),
                Finding::ZeroDefault => format!(
                    "{file}:{n}: reads a missing amount as zero with `unwrap_or(0)` or \
                     `unwrap_or_default()`.\n  Fix: \
                     decide what a missing amount means and handle it: return an error, or \
                     match the `None`. Where zero is right, say why in a `{MARKER} <why>` \
                     comment on the line or above it."
                ),
            });
        }
    }
    Ok(failures)
}

/// The added lines of `text`, outside its `#[cfg(test)]` modules, that break the rule.
fn findings(text: &str, added: &BTreeSet<usize>) -> Vec<(usize, Finding)> {
    let conversion = Regex::new(
        r"(?:[/*]\s*1_?000(?:_?[ui](?:8|16|32|64|128|size))?\b)|(?:\b(?:div_ceil|(?:checked|saturating|wrapping)_(?:mul|div))\(\s*1_?000(?:_?[ui](?:8|16|32|64|128|size))?\s*\))",
    )
    .unwrap();
    let zero_default =
        Regex::new(r"\.unwrap_or\(\s*0(?:_?[ui](?:8|16|32|64|128|size))?\s*\)").unwrap();
    let default = Regex::new(r"\.unwrap_or_default\(\)").unwrap();
    let amount = Regex::new(r"(?i)sat|amount|fee|sendable|withdrawable").unwrap();
    // `unwrap_or_default` also fits lists and policies, so it needs a unit in the name.
    let amount_unit =
        Regex::new(r"(?i)sats?\b|satoshis|msat|amount|sendable|withdrawable").unwrap();
    // `saturating_mul` and the like name no amount, though they contain "sat".
    let saturating = Regex::new(r"saturating_\w+").unwrap();
    let comment = Regex::new(r"//.*").unwrap();
    let names = |pattern: &Regex, line: &str| {
        pattern.is_match(&saturating.replace_all(&comment.replace(line, ""), ""))
    };

    let lines: Vec<&str> = text.lines().collect();
    let test_lines = test_module_lines(&lines);
    let mut out = Vec::new();
    for (i, raw) in lines.iter().enumerate() {
        let n = i + 1;
        let previous = i.checked_sub(1).map_or("", |p| lines[p]);
        if !added.contains(&n)
            || test_lines.contains(&n)
            || raw.contains(MARKER)
            || previous.contains(MARKER)
        {
            continue;
        }
        let code = comment.replace(raw, "");
        let continuation = code.trim_start().starts_with(['/', '*', '.']);
        let named =
            |pattern: &Regex| names(pattern, raw) || (continuation && names(pattern, previous));
        if !named(&amount) {
            continue;
        }
        if conversion.is_match(&code) {
            out.push((n, Finding::Conversion));
        } else if zero_default.is_match(&code) || (default.is_match(&code) && named(&amount_unit)) {
            out.push((n, Finding::ZeroDefault));
        }
    }
    out
}

#[cfg(test)]
mod tests;
