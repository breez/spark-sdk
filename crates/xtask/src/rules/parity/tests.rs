use super::*;

const STORE: &str = r##"
#[wasm_bindgen(typescript_custom_section)]
const STORE_INTERFACE: &'static str = r#"export interface Store {
    /** Saves `amount`. */
    save: (key: string, amount: number) => Promise<void>;
    load(key: string): Promise<string>;
    isFast?(): boolean;
    stale: () => void;
}"#;

#[wasm_bindgen]
extern "C" {
    #[wasm_bindgen(typescript_type = "Store")]
    pub type Store;

    #[wasm_bindgen(structural, method, js_name = save, catch)]
    pub fn save(this: &Store, key: String, amount: u64) -> Result<Promise, JsValue>;

    #[wasm_bindgen(structural, method, js_name = "load", catch)]
    pub fn load(
        this: &Store,
        key: String,
        cache: Option<HashMap<String, u32>>,
    ) -> Result<Promise, JsValue>;

    #[wasm_bindgen(structural, method, js_name = flush, catch)]
    pub fn flush(this: &Store) -> Result<Promise, JsValue>;
}

fn is_fast(store: &Store) -> bool {
    js_sys::Reflect::get(store, &JsValue::from_str("isFast")).is_ok()
}
"##;

#[test]
fn interfaces_and_externs_are_read_with_their_parameters() {
    let interfaces = ts_interfaces_in(STORE);
    let (name, members) = &interfaces[0];
    assert_eq!(name, "Store");
    assert_eq!(
        members.keys().collect::<Vec<_>>(),
        ["isFast", "load", "save", "stale"]
    );
    assert_eq!(members["save"].line, 5);
    assert_eq!(
        members["save"].params.as_deref().unwrap(),
        [
            ("key".to_string(), "string".to_string()),
            ("amount".to_string(), "number".to_string())
        ]
    );

    let externs = extern_methods_in(STORE);
    let (name, imported) = &externs[0];
    assert_eq!(name, "Store");
    assert_eq!(
        imported.keys().collect::<Vec<_>>(),
        ["flush", "load", "save"]
    );
    assert_eq!(imported["load"].params.as_ref().unwrap().len(), 2);
    assert!(reflected_names(STORE).contains("isFast"));
}

#[test]
fn a_wide_integer_needs_bigint_and_counts_must_match() {
    let ts = &ts_interfaces_in(STORE)[0].1;
    let rust = &extern_methods_in(STORE)[0].1;
    let save = compare_params("Store", "save", "f.rs", &rust["save"], "f.rs", &ts["save"]);
    assert_eq!(save.len(), 1);
    assert!(save[0].contains("declare it `bigint`"), "{}", save[0]);
    let load = compare_params("Store", "load", "f.rs", &rust["load"], "f.rs", &ts["load"]);
    assert!(load[0].contains("takes 1 parameter(s)"), "{}", load[0]);
    assert_eq!(rust_kind("Option<u128>"), Kind::Wide);
    assert_eq!(rust_kind("u32"), Kind::Narrow);
    assert_eq!(rust_kind("String"), Kind::Other);
}

#[test]
fn impl_blocks_carry_their_attributes() {
    let text = "\
#[cfg_attr(
    feature = \"uniffi\",
    uniffi::export(async_runtime = \"tokio\")
)]
impl Sdk {
    pub async fn get_info(&self) {}
    pub(crate) fn internal(&self) {}
}

impl Sdk {
    pub fn rust_only(&self) {}
}
";
    let blocks = impl_blocks(text, "Sdk");
    assert_eq!(blocks.len(), 2);
    assert!(blocks[0].0.contains("uniffi::export"));
    assert_eq!(blocks[0].1, [("get_info".to_string(), 6)]);
    assert!(!blocks[1].0.contains("uniffi::export"));
    assert_eq!(blocks[1].1, [("rust_only".to_string(), 11)]);
}

#[test]
fn the_arrow_of_a_callback_closes_no_bracket() {
    assert_eq!(
        split_top_level("cb: (x: number) => void, n: Map<string, number>", ','),
        ["cb: (x: number) => void", " n: Map<string, number>"]
    );
}
