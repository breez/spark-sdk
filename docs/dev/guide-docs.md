# Guide docs and snippets

## Documentation Inline Syntax

In mdbook docs under `docs/breez-sdk/src/`, reference every Rust identifier (functions, methods, types, struct fields, parameters, enum variants) via the preprocessor macros below. They render the identifier in the case convention of the reader's selected language tab.

- `{{#name identifier}}`: functions, methods, types, struct fields, parameters
  - Rust/Python: `get_info` (snake_case)
  - Swift/Kotlin/JS/Flutter: `getInfo` (camelCase)
  - Go/C#: `GetInfo` (PascalCase)

- `{{#enum Type::Variant}}`: enum variants
  - Rust: `SdkEvent::Synced`
  - Python: `SdkEvent.SYNCED`
  - Swift/Flutter: `SdkEvent.synced`
  - Go: `SdkEventSynced`
  - Others: `SdkEvent.Synced`

Example:

```markdown
Call {{#name get_info}} after each {{#enum SdkEvent::Synced}} event.
```

See [snippets-processor/src/main.rs](../breez-sdk/snippets-processor/src/main.rs) for transformation rules.

## Snippets in Every Language

`{{#tabs file:anchor}}` shows the anchored region from each language's snippet file,
and silently leaves out a language that lacks it. Add every snippet in all nine
languages. When a platform cannot do it, say so in the guide and list the language in
`SNIPPET_GAPS` in `crates/xtask/src/rules.rs`. `cargo xtask check-rules` fails on any
other missing anchor.

## Snippet Line Length

Anchored snippet regions (the code between `// ANCHOR:` and `// ANCHOR_END:`) render verbatim in the docs and clip on narrow viewports past ~100 columns. Keep those lines within ~100 cols. Helper code outside anchors is not rendered and may run long.

Native formatters only get you part of the way. `cargo fmt`, `dart format`, and `swift format` wrap code structure (call chains, argument and collection literals), so run them and let them handle that. But they will NOT split a string literal or reflow a comment, and `gofmt`, `dotnet format`, and eslint do not wrap at all. Since many long snippet lines are log/print message strings, wrap those by hand on a best-effort basis in every language: split a long string with the language's concatenation (`+` or adjacent string literals), break object/argument lists one element per line, move a trailing comment above its statement. Never break a single long token (an LNURL, invoice, or address literal): leave it as-is.
