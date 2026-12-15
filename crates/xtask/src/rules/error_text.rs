//! The error text rule. Shipped code may not decide what an error is by reading its
//! message: the message changes without notice, and the check then fails quietly.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;

use regex_lite::Regex;

/// A comment carrying this, on the line or the one above, exempts the line.
const MARKER: &str = "// error-text:";

/// `shipped` holds the added lines of shipped code, as `shipped::shipped_lines` gives them.
pub fn error_text_matching(shipped: &BTreeMap<String, BTreeSet<usize>>) -> Vec<String> {
    let mut failures = Vec::new();
    for (file, lines) in shipped {
        let Ok(text) = fs::read_to_string(file) else {
            continue;
        };
        for n in findings(&text, lines) {
            failures.push(format!(
                "{file}:{n}: decides what an error is by matching its text.\n  Fix: match \
                 the error's variant, the gRPC code (`status.code()`), or the reason the \
                 operators attach (`operator_error_reason` in spark-wallet). If the text is \
                 all the other side gives, say so in a `{MARKER} <why>` comment on the line \
                 or above it."
            ));
        }
    }
    failures
}

/// The added lines of `text` that read an error's message to tell errors apart.
fn findings(text: &str, added: &BTreeSet<usize>) -> Vec<usize> {
    // An error by name (`e`, `err`, `error`, `send_err`), or `unwrap_err()`.
    let error = r"(?:\b(?:e|\w*err\w*)\b|\.unwrap_err\(\)|\.err\(\)\??)";
    let message = format!(
        r#"(?:{error}\.to_string\(\)|format!\("\{{(?:e|\w*err\w*)(?::#?\?)?\}}"\)|\b(?:{error}|status)\.message\(\))"#
    );
    let compare = r"(?:\.to_(?:ascii_)?(?:lowercase|uppercase)\(\))?(?:\.as_str\(\))?(?:\.(?:contains|starts_with|ends_with|find)\(|\s*[=!]=)";
    let pattern = Regex::new(&format!("(?i){message}{compare}")).unwrap();
    let comment = Regex::new(r"//.*").unwrap();
    let lines: Vec<&str> = text.lines().collect();
    let mut out = Vec::new();
    let mut start = 0;
    // `cargo fmt` splits a long method chain over lines that start with `.`, so a chain
    // is read as one line and reported at its first.
    while start < lines.len() {
        let mut end = start + 1;
        while lines
            .get(end)
            .is_some_and(|l| l.trim_start().starts_with('.'))
        {
            end += 1;
        }
        let chain = &lines[start..end];
        let previous = start.checked_sub(1).map_or("", |p| lines[p]);
        let code: String = chain
            .iter()
            .map(|l| comment.replace(l, "").trim().to_string())
            .collect();
        if (start + 1..=end).any(|n| added.contains(&n))
            && !chain.iter().chain([&previous]).any(|l| l.contains(MARKER))
            && pattern.is_match(&code)
        {
            out.push(start + 1);
        }
        start = end;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn all(text: &str) -> Vec<usize> {
        findings(text, &(1..=text.lines().count()).collect())
    }

    #[test]
    fn matching_an_error_by_its_text_fails() {
        for line in [
            "err.to_string().contains(\"LOCKED\")",
            "error.to_string().contains(\"TRANSFER_LOCKED\")",
            "if e.to_string().to_lowercase().contains(\"timeout\") {",
            "send_err.to_string().starts_with(\"rate\")",
            "result.unwrap_err().to_string().contains(\"missing field\")",
            "format!(\"{err:?}\").contains(\"byte limit\")",
            "format!(\"{e}\").contains(\"x\")",
            "status.message().contains(needle)",
            "err.to_string() == \"closed\"",
            "e.to_string().as_str() != \"closed\"",
        ] {
            assert_eq!(all(line), vec![1], "{line}");
        }
    }

    #[test]
    fn other_text_comments_and_markers_pass() {
        for text in [
            "let label = name.to_string().contains(\"x\");",
            "let ok = status(404).to_string().contains(\"body\");",
            "let msg = err.to_string();",
            "// err.to_string().contains(\"x\") breaks when the message changes",
            "err.to_string().contains(\"x\") // error-text: the server sends no code",
            "// error-text: the server sends no code\nerr.to_string().contains(\"x\")",
            "matches!(err, Error::Locked)",
        ] {
            assert_eq!(all(text), Vec::<usize>::new(), "{text}");
        }
    }

    #[test]
    fn a_chain_split_over_lines_is_read_whole() {
        let text = "let locked = err\n    .to_string()\n    .contains(\"transfer is locked\");";
        assert_eq!(all(text), vec![1]);
        assert_eq!(findings(text, &BTreeSet::from([3])), vec![1]);
        let marked = format!("// error-text: the server sends no code\n{text}");
        assert_eq!(all(&marked), Vec::<usize>::new());
    }

    #[test]
    fn only_added_lines_count() {
        let text = "e.to_string().contains(\"a\")\ne.to_string().contains(\"b\")";
        assert_eq!(findings(text, &BTreeSet::from([2])), vec![2]);
    }
}
