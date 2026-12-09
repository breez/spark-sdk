mod async_trait;
mod derive_from;
mod derive_into;
mod instance_span;
mod testing;
mod wasm_bindgen;

use proc_macro::TokenStream;

/// Attribute macro switch `async_trait` usage depending on WASM target
#[proc_macro_attribute]
pub fn async_trait(args: TokenStream, input: TokenStream) -> TokenStream {
    async_trait::async_trait(args, input)
}

/// Attribute macro to mirror the external struct/enum in WASM
///
/// ```rust,ignore
/// #[macros::extern_wasm_bindgen(sdk_common::prelude::RouteHint)]
/// pub struct RouteHint {
///     pub hops: Vec<RouteHintHop>,
/// }
/// ```
/// Generates in WASM typescript:
/// ```typescript
/// export interface RouteHint {
///     hops: RouteHintHop[];
/// }
/// ```
#[proc_macro_attribute]
pub fn extern_wasm_bindgen(args: TokenStream, input: TokenStream) -> TokenStream {
    wasm_bindgen::extern_wasm_bindgen(args, input)
}

/// Implements `From<Source>` for the annotated type, converting each field with `Into`.
/// Every source field needs a target field of the same name, so a field added to the
/// source fails the build instead of being dropped. A target that leaves source fields
/// out on purpose names them in `ignore`:
///
/// ```
/// mod source {
///     pub struct Invoice { pub id: String, pub internal: u64 }
/// }
///
/// #[macros::derive_from(source::Invoice, ignore(internal))]
/// struct Invoice { id: String }
/// ```
///
/// Without `ignore`, the unmapped field is a compile error:
///
/// ```compile_fail,E0027
/// mod source {
///     pub struct Invoice { pub id: String, pub internal: u64 }
/// }
///
/// #[macros::derive_from(source::Invoice)]
/// struct Invoice { id: String }
/// ```
#[proc_macro_attribute]
pub fn derive_from(attr: TokenStream, item: TokenStream) -> TokenStream {
    derive_from::derive_from(attr, item)
}

#[proc_macro_attribute]
pub fn derive_into(attr: TokenStream, item: TokenStream) -> TokenStream {
    derive_into::derive_into(attr, item)
}

/// Runs each public method of a `BreezSdk` impl block in a span carrying the
/// instance's identifier, so every log line it emits can be attributed to the
/// instance.
#[proc_macro_attribute]
pub fn instance_span(args: TokenStream, input: TokenStream) -> TokenStream {
    instance_span::instance_span(args, input)
}

/// Attribute macro to async test only non-WASM targets
#[proc_macro_attribute]
pub fn async_test_not_wasm(args: TokenStream, input: TokenStream) -> TokenStream {
    testing::async_test_not_wasm(args, input)
}

/// Attribute macro to async test only WASM targets
#[proc_macro_attribute]
pub fn async_test_wasm(args: TokenStream, input: TokenStream) -> TokenStream {
    testing::async_test_wasm(args, input)
}

/// Attribute macro to async test all targets
#[proc_macro_attribute]
pub fn async_test_all(args: TokenStream, input: TokenStream) -> TokenStream {
    testing::async_test_all(args, input)
}

/// Attribute macro to test only non-WASM targets
#[proc_macro_attribute]
pub fn test_not_wasm(args: TokenStream, input: TokenStream) -> TokenStream {
    testing::test_not_wasm(args, input)
}

/// Attribute macro to test only WASM targets
#[proc_macro_attribute]
pub fn test_wasm(args: TokenStream, input: TokenStream) -> TokenStream {
    testing::test_wasm(args, input)
}

/// Attribute macro to test all targets
#[proc_macro_attribute]
pub fn test_all(args: TokenStream, input: TokenStream) -> TokenStream {
    testing::test_all(args, input)
}
