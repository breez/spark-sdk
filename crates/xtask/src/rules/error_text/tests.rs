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
