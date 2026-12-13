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

fn is_test_file(file: &str) -> bool {
    file.contains("/tests/") || file.ends_with("/tests.rs") || file.ends_with("_tests.rs")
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
fn test_module_lines(lines: &[&str]) -> BTreeSet<usize> {
    let mut inside = BTreeSet::new();
    let mut i = 0;
    while i < lines.len() {
        if is_test_cfg(lines[i]) {
            let mut j = i + 1;
            while j < lines.len() && lines[j].trim_start().starts_with("#[") {
                j += 1;
            }
            let opens_module = lines.get(j).is_some_and(|l| {
                let l = l.trim_start();
                (l.starts_with("mod ")
                    || l.starts_with("pub mod ")
                    || l.starts_with("pub(crate) mod "))
                    && l.contains('{')
            });
            if opens_module {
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
            "let sats = amount_msat / 1000u64;",
            "let msat = fee_sat * 1_000_u64;",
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
        assert_eq!(
            all("let msat = invoice.amount_milli_satoshis().unwrap_or_default();"),
            vec![(1, Finding::ZeroDefault)]
        );
    }

    #[test]
    fn other_units_comments_markers_and_tests_pass() {
        for text in [
            "let secs = now_millis()? / 1000;",
            "let ms = secs.saturating_mul(1000);",
            "let at = spendable_at.unwrap_or(0).max(height.saturating_add(blocks));",
            "let n = count.unwrap_or(0);",
            "let big = amount_sats * 1_000_000;",
            "let x = amount_sats * 10000;",
            "// amount_msat / 1000 rounds down",
            "let per_kvb = fee_sats.saturating_mul(1000); // amount: sat per kvB",
            "// amount: sat per kvB\nlet per_kvb = fee_sats.saturating_mul(1000);",
            "#[cfg(test)]\nmod tests {\n    let sats = amount_msat / 1000;\n}",
            "#[cfg(all(test, feature = \"x\"))]\nmod tests {\n    let s = amount_msat / 1000;\n}",
            "let fee_policy = request.fee_policy.unwrap_or_default();",
            "let leaves = fee_leaves.unwrap_or_default();",
        ] {
            assert_eq!(all(text), vec![], "{text}");
        }
    }

    #[test]
    fn a_test_item_outside_a_test_module_does_not_end_the_scan() {
        let text = "#[cfg(test)]\nuse x::y;\nlet sats = amount_msat / 1000;\n\
                    #[cfg(test)]\nmod tests {\n    fn f() {}\n}\nlet fee = fee_sat.unwrap_or(0);";
        assert_eq!(
            all(text),
            vec![(3, Finding::Conversion), (8, Finding::ZeroDefault)]
        );
    }

    #[test]
    fn a_module_built_outside_tests_is_checked() {
        for cfg in [
            "#[cfg(any(test, feature = \"x\"))]",
            "#[cfg(all(not(test), feature = \"x\"))]",
        ] {
            let text = format!("{cfg}\nmod m {{\n    let s = amount_msat / 1000;\n}}");
            assert_eq!(all(&text), vec![(3, Finding::Conversion)], "{cfg}");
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
