use super::*;

#[test]
fn added_lines_follow_hunk_headers() {
    let diff = "+++ b/a.rs\n@@ -1,0 +3,2 @@\n+x\n+y\n@@ -9 +12 @@\n+z\n+++ /dev/null\n";
    let added = parse_added_lines(diff);
    assert_eq!(added["a.rs"], BTreeSet::from([3, 4, 12]));
    assert_eq!(added.len(), 1);
}

#[test]
fn deleted_hunks_add_no_lines() {
    let added = parse_added_lines("+++ b/a.rs\n@@ -4,2 +3,0 @@\n");
    assert!(added["a.rs"].is_empty());
}

#[test]
fn crate_roots_need_no_declaration() {
    for root in [
        "crates/a/src/lib.rs",
        "crates/a/src/main.rs",
        "crates/a/src/bin/tool.rs",
        "crates/a/src/bin/tool/main.rs",
        "crates/a/tests/suite.rs",
        "crates/a/build.rs",
    ] {
        assert!(!needs_declaration(root), "{root}");
    }
    assert!(needs_declaration("crates/a/src/bin/tool/args.rs"));
    assert!(needs_declaration("crates/a/src/x/y.rs"));
}

#[test]
fn mod_path_and_include_declare_files() {
    let text = "mod a;\npub(crate) mod r#b;\n#[cfg_attr(wasm, path = \"c_wasm.rs\")]\nmod c;\n\
                include!(\"../gen/d.rs\");\n// mod e;\n";
    let declared = files_declared_by("crates/x/src/m/mod.rs", text);
    for file in [
        "crates/x/src/m/a.rs",
        "crates/x/src/m/b/mod.rs",
        "crates/x/src/m/c.rs",
        "crates/x/src/m/c_wasm.rs",
        "crates/x/src/gen/d.rs",
    ] {
        assert!(declared.contains(&PathBuf::from(file)), "{file}");
    }
    assert!(!declared.contains(&PathBuf::from("crates/x/src/m/e.rs")));
}

#[test]
fn a_file_other_than_mod_rs_keeps_submodules_in_its_own_folder() {
    let declared = files_declared_by("crates/x/src/m.rs", "mod a;\n");
    assert!(declared.contains(&PathBuf::from("crates/x/src/m/a.rs")));
}

#[test]
fn a_test_module_inside_the_file_it_tests_fails() {
    let inline = "fn a() {}\n\n#[cfg(test)]\n#[allow(x)]\nmod unit {\n    fn b() {}\n}\n";
    let failure = inline_test_module("crates/x/src/m.rs", inline).unwrap();
    assert!(
        failure.starts_with("crates/x/src/m.rs:5: the test module `unit`"),
        "{failure}"
    );
    assert!(failure.contains("mod unit_tests;"), "{failure}");
    assert!(
        failure.contains("crates/x/src/m/unit_tests.rs"),
        "{failure}"
    );

    for module in ["mod tests {", "pub(super) mod tests {", "pub mod tests {"] {
        let inline = format!("#[cfg(all(test, unix))]\n{module}\n}}\n");
        let failure = inline_test_module("crates/x/src/m/mod.rs", &inline).unwrap();
        assert!(failure.contains("crates/x/src/m/tests.rs"), "{failure}");
    }
}

#[test]
fn a_test_module_in_its_own_file_or_a_test_only_item_passes() {
    let text = "#[cfg(test)]\nmod tests;\n\n#[cfg(test)]\nfn helper() {\n}\n\nmod b {\n}\n";
    assert_eq!(inline_test_module("crates/x/src/m.rs", text), None);
}

#[test]
fn dashes_fail_only_on_added_lines() {
    let text = "a\nb \u{2014} c\nd \u{2013} e\n";
    let failure = dashes_in_file("a.md", text, &BTreeSet::from([2])).unwrap();
    assert!(failure.starts_with("a.md: an em-dash or en-dash on line 2."));
    assert_eq!(dashes_in_file("a.md", text, &BTreeSet::from([1])), None);
}

#[test]
fn en_dashes_fail_too() {
    let failure = dashes_in_file("a.rs", "3 \u{2013} 5\n", &BTreeSet::from([1]));
    assert!(failure.is_some());
}

#[test]
fn a_long_list_of_lines_is_summarized() {
    let text = "\u{2014}\n".repeat(12);
    let failure = dashes_in_file("a.md", &text, &(1..=12).collect()).unwrap();
    assert!(failure.contains("lines 1, 2, 3, 4, 5, 6, 7, 8, 9, 10 and 2 more."));
}

#[test]
fn pr_text_with_a_dash_fails() {
    assert!(pr_text_dashes("Fix sync \u{2014} again").is_some());
    assert_eq!(pr_text_dashes("Fix sync: again"), None);
}

#[test]
fn a_harness_runs_tests_by_path_or_in_a_list() {
    let suite =
        "pub async fn test_a(s: &S) {}\npub async fn test_b(s: &S) {}\npub async fn helper() {}\n";
    assert!(tests_not_run(suite, "shared::test_a(&s).await;\ntest_b,\n").is_empty());
}

#[test]
fn a_wrapper_without_the_call_does_not_run_the_test() {
    let suite = "pub async fn test_a(s: &S) {}\n";
    let harness = "async fn test_a() {\n    let s = store();\n}\n";
    assert_eq!(tests_not_run(suite, harness), vec!["test_a".to_string()]);
}

#[test]
fn a_test_named_only_in_a_string_or_comment_is_not_run() {
    let suite = "pub async fn test_a(s: &S) {}\n";
    let harness = "async fn test_a() {\n    let s = store(\"test_a\"); // test_a\n}\n";
    assert_eq!(tests_not_run(suite, harness), vec!["test_a".to_string()]);
}

#[test]
fn snippet_paths_follow_the_preprocessor() {
    let source = include_str!("../../../../docs/breez-sdk/snippets-processor/src/main.rs");
    let start = source.find("fn get_language_paths").unwrap();
    let body = &source[start..];
    let body = &body[..body[3..].find("fn ").unwrap()];
    let entry = Regex::new(r#"(?s)\("([^"]+)",\s*"[^"]+",\s*vec!\[(.*?)\]\)"#).unwrap();
    let path =
        Regex::new(r#"format!\("snippets/([^"]+)",\s*(capitalize_first\(file_base\)|file_base)\)"#)
            .unwrap();
    let read: Vec<(String, Vec<String>)> = entry
        .captures_iter(body)
        .map(|e| {
            let paths = path
                .captures_iter(&e[2])
                .map(|p| {
                    let name = if &p[2] == "file_base" {
                        "buying_bitcoin"
                    } else {
                        "BuyingBitcoin"
                    };
                    format!("{SNIPPETS}{}", p[1].replace("{}", name))
                })
                .collect();
            (e[1].to_string(), paths)
        })
        .collect();
    let ours: Vec<(String, Vec<String>)> = snippet_paths("buying_bitcoin")
        .into_iter()
        .map(|(lang, paths)| (lang.to_string(), paths))
        .collect();
    assert_eq!(read.len(), 9);
    assert_eq!(ours, read);
}
