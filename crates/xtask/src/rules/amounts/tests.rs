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
