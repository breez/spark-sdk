//! The amount rule. In the crates the SDK ships, an added line may not convert between
//! sats and millisats by hand, nor read a missing amount as zero.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;

use anyhow::Result;
use regex_lite::Regex;

use super::layers;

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
                    "{file}:{n}: reads a missing amount as zero with `unwrap_or(0)`.\n  Fix: \
                     decide what a missing amount means and handle it: return an error, or \
                     match the `None`. Where zero is right, say why in a `{MARKER} <why>` \
                     comment on the line or above it."
                ),
            });
        }
    }
    Ok(failures)
}

fn is_test_file(file: &str) -> bool {
    file.contains("/tests/") || file.ends_with("/tests.rs") || file.ends_with("_tests.rs")
}

/// The added lines of `text`, above its first `#[cfg(test)]`, that break the rule.
fn findings(text: &str, added: &BTreeSet<usize>) -> Vec<(usize, Finding)> {
    let conversion = Regex::new(
        r"(?:[/*]\s*1_?000\b)|(?:\b(?:div_ceil|(?:checked|saturating|wrapping)_(?:mul|div))\(\s*1_?000\s*\))",
    )
    .unwrap();
    let zero_default = Regex::new(r"\.unwrap_or\(\s*0\s*\)").unwrap();
    let amount = Regex::new(r"(?i)sat|amount|fee|sendable|withdrawable").unwrap();
    let comment = Regex::new(r"//.*").unwrap();

    let lines: Vec<&str> = text.lines().collect();
    let mut out = Vec::new();
    for (i, raw) in lines.iter().enumerate() {
        if raw.trim_start().starts_with("#[cfg(test)]") {
            break;
        }
        let n = i + 1;
        let previous = i.checked_sub(1).map_or("", |p| lines[p]);
        if !added.contains(&n) || raw.contains(MARKER) || previous.contains(MARKER) {
            continue;
        }
        let code = comment.replace(raw, "");
        let continuation = code.trim_start().starts_with(['/', '*', '.']);
        let names_amount = amount.is_match(&code)
            || (continuation && amount.is_match(&comment.replace(previous, "")));
        if !names_amount {
            continue;
        }
        if conversion.is_match(&code) {
            out.push((n, Finding::Conversion));
        } else if zero_default.is_match(&code) {
            out.push((n, Finding::ZeroDefault));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn all(text: &str) -> Vec<(usize, Finding)> {
        findings(text, &(1..=text.lines().count()).collect())
    }

    #[test]
    fn hand_conversions_of_amounts_fail() {
        for line in [
            "let sats = amount_msat / 1000;",
            "let sats = amount_msat.div_ceil(1000);",
            "let msat = amount_sats.saturating_mul(1_000);",
            "let msat = fee_sat * 1000;",
            "let msat = max_sendable.checked_div(1000);",
        ] {
            assert_eq!(all(line), vec![(1, Finding::Conversion)], "{line}");
        }
    }

    #[test]
    fn a_continued_chain_reads_the_line_above() {
        let text = "let sats = request\n    .amount_msat\n    / 1000;";
        assert_eq!(all(text), vec![(3, Finding::Conversion)]);
    }

    #[test]
    fn a_missing_amount_read_as_zero_fails() {
        assert_eq!(
            all("let fee = r.fee.as_sats().unwrap_or(0);"),
            vec![(1, Finding::ZeroDefault)]
        );
        let text = "let fee = fee_sat\n    .unwrap_or(0);";
        assert_eq!(all(text), vec![(2, Finding::ZeroDefault)]);
    }

    #[test]
    fn other_units_comments_markers_and_tests_pass() {
        for text in [
            "let secs = now_millis()? / 1000;",
            "let n = count.unwrap_or(0);",
            "let big = amount_sats * 1_000_000;",
            "let x = amount_sats * 10000;",
            "// amount_msat / 1000 rounds down",
            "let per_kvb = fee_sats.saturating_mul(1000); // amount: sat per kvB",
            "// amount: sat per kvB\nlet per_kvb = fee_sats.saturating_mul(1000);",
            "#[cfg(test)]\nlet sats = amount_msat / 1000;",
        ] {
            assert_eq!(all(text), vec![], "{text}");
        }
    }

    #[test]
    fn only_added_lines_count() {
        let text = "let sats = amount_msat / 1000;\nlet msat = amount_sats * 1000;";
        assert_eq!(
            findings(text, &BTreeSet::from([2])),
            vec![(2, Finding::Conversion)]
        );
    }
}
