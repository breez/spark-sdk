# Changing the SDK interface

## Updating SDK Interfaces

When changing the SDK's public interface, update these files:

1. **crates/breez-sdk/core/src/models/mod.rs** - Add UniFFI macros to interface types
2. **crates/breez-sdk/wasm/src/models/mod.rs** - Update exported structs/enums
3. **crates/breez-sdk/wasm/src/sdk.rs** - Update WASM interface

`cargo xtask check-rules` holds the wasm package to core. Each method core exports
through UniFFI on `BreezSdk`, `SdkBuilder` or `TokenIssuer` needs a wrapper in
`sdk.rs`, `sdk_builder.rs` or `issuer.rs`. Each TypeScript interface for a type
JavaScript implements, such as `Storage`, must list the members its extern block
calls, with the same parameters, and `bigint` for a 64 or 128 bit integer.

Flutter's Dart bindings are generated from the UniFFI annotations by uniffi-dart (`just codegen` in `packages/flutter`), so they need no hand-written changes. The exception is a new `Config` field: add it to `copyWith` in `packages/flutter/lib/src/config_extensions.dart`.

## Mirrored types and secrets

`#[macros::derive_from(Source)]` converts every field of `Source`, so a field added to
`Source` fails the build until the mirror has it. A mirror that leaves a field out on
purpose names it: `#[macros::derive_from(Source, ignore(field))]`.

A derived `Debug` prints every field, so a type in a shipped crate that holds a password,
key, token or mnemonic implements `Debug` by hand and redacts it. In core,
`debug_redacted!` (`crates/breez-sdk/core/src/utils/redact.rs`) does it. `cargo xtask
check-rules` fails on a derived `Debug` over a field with a secret's name.

## Adding SdkError Variants

Every `SdkError` variant (`crates/breez-sdk/core/src/error.rs`) has a section on the guide's errors page, `docs/breez-sdk/src/guide/errors.md`, whose id is the variant name in kebab-case (`<h3 id="deposit-too-small">`). A test fails when a variant has no section.

When adding a variant:

1. Add it to the enum.
2. Add its section to `errors.md`: what it means, when it happens and what to do, linking to the feature's guide page when there is one.
3. If the section tells developers how to resolve the error, give the variant a `docs_url: String` field that links to the section:
   - declare the link in the `docs_url` module with `errors_page!("<kebab-id>")`
   - add a `pub(crate)` constructor in `impl SdkError` that sets it, and build the error only through that constructor
   - add the variant to `SdkError::docs_url()` and to `linked_errors()` in `docs_url_tests`, which checks that each link points at the variant's own section
4. Keep the URL out of the `#[error(...)]` message. Apps show messages to end users. Bindings read the field, and JavaScript receives it as the `docsUrl` property of the thrown `Error`.

Section ids are permanent once released, because older SDKs keep linking to them. Adding a field to a released variant breaks callers that match every field (Swift, Dart, Rust patterns without `..`), so give the PR the "Breaking change" label. Don't add `docs_url` to unit variants (that turns Kotlin objects into classes) or to `DepositClaimError` (it is persisted with each deposit).
