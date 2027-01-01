use super::*;

fn errors_page() -> String {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../../docs/breez-sdk/src/guide/errors.md");
    std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("cannot read {}: {e}", path.display()))
}

fn has_section(page: &str, id: &str) -> bool {
    page.contains(&format!("id=\"{id}\""))
}

/// `CrossChainDisabled` to `cross-chain-disabled`.
fn kebab_case(name: &str) -> String {
    let mut id = String::new();
    for c in name.chars() {
        if c.is_ascii_uppercase() && !id.is_empty() {
            id.push('-');
        }
        id.push(c.to_ascii_lowercase());
    }
    id
}

/// The `SdkError` definition in `error.rs`.
fn sdk_error_source() -> &'static str {
    let source = include_str!("../error.rs");
    let start = source
        .find("pub enum SdkError {")
        .expect("SdkError definition");
    let body = &source[start..];
    &body[..body.find("\n}\n").expect("end of SdkError")]
}

fn sdk_error_variants() -> Vec<String> {
    sdk_error_source()
        .lines()
        .filter_map(|line| {
            let name = line.strip_prefix("    ")?;
            let name: String = name
                .chars()
                .take_while(char::is_ascii_alphanumeric)
                .collect();
            name.starts_with(|c: char| c.is_ascii_uppercase())
                .then_some(name)
        })
        .collect()
}

/// One of each variant that links to the guide, from its constructor.
fn linked_errors() -> Vec<SdkError> {
    vec![
        SdkError::conversion_amount_out_of_range(String::new(), true, None),
        SdkError::cross_chain_amount_out_of_range(String::new(), true, None, None),
        SdkError::cross_chain_route_unavailable(String::new(), true),
        SdkError::cross_chain_disabled(),
        SdkError::fees_changed(),
        SdkError::quote_expired(),
        SdkError::max_deposit_claim_fee_exceeded(String::new(), 0, None, 0),
        SdkError::deposit_too_small(String::new(), 0),
        SdkError::deposit_claim_in_progress(String::new(), 0),
        SdkError::refund_replacement_fee_too_low(0, 0),
        SdkError::insufficient_cpfp_funds(0),
        SdkError::token_allowance(TokenAllowanceErrorReason::NotFound, String::new()),
    ]
}

#[test]
fn every_linked_variant_points_at_its_own_section_of_the_errors_page() {
    let page = errors_page();
    let errors = linked_errors();
    assert_eq!(
        errors.len(),
        sdk_error_source().matches("docs_url: String,").count(),
        "linked_errors() must list every variant with a docs_url field"
    );
    for err in errors {
        let name: String = format!("{err:?}")
            .chars()
            .take_while(char::is_ascii_alphanumeric)
            .collect();
        let url = err
            .docs_url()
            .unwrap_or_else(|| panic!("{name} has no docs_url"));
        let anchor = url
            .strip_prefix(docs_url::SECTION_PREFIX)
            .unwrap_or_else(|| panic!("{url} is not a section of the errors page"));
        assert_eq!(anchor, kebab_case(&name), "{name} links to another section");
        assert!(
            has_section(&page, anchor),
            "errors.md has no section #{anchor}"
        );
    }
}

#[test]
fn every_sdk_error_variant_has_a_section_on_the_errors_page() {
    let page = errors_page();
    let variants = sdk_error_variants();
    assert!(variants.contains(&"CrossChainDisabled".to_string()));
    let missing: Vec<String> = variants
        .iter()
        .map(|v| kebab_case(v))
        .filter(|id| !has_section(&page, id))
        .collect();
    assert!(
        missing.is_empty(),
        "errors.md has no section for: {missing:?}"
    );
}

/// The `SdkErrorKind` union the WASM package declares for TypeScript.
fn wasm_error_kinds() -> Vec<String> {
    let source = include_str!("../../../wasm/src/error.rs");
    let start = source
        .find("export type SdkErrorKind =")
        .expect("SdkErrorKind definition");
    let body = &source[start..];
    body[..body.find(';').expect("end of SdkErrorKind")]
        .split('"')
        .skip(1)
        .step_by(2)
        .map(str::to_string)
        .collect()
}

#[test]
fn every_sdk_error_variant_has_a_javascript_kind() {
    let kinds = wasm_error_kinds();
    let expected: Vec<String> = sdk_error_variants()
        .iter()
        .map(|v| {
            let mut chars = v.chars();
            chars.next().map_or_else(String::new, |first| {
                first.to_ascii_lowercase().to_string() + chars.as_str()
            })
        })
        .collect();
    assert_eq!(kinds, expected, "SdkErrorKind in wasm/src/error.rs");
}

#[test]
fn messages_leave_the_link_to_docs_url() {
    for err in linked_errors() {
        assert!(!err.to_string().contains("https://"), "{err:?}");
    }
}
