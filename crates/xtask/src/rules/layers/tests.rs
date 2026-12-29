use super::*;

const DOC: &str = "\
# Architecture

## Crate layers

Some prose.

| Crate | Layer | Role |
|---|---|---|
| `spark` | 2 | The protocol |
| `breez-sdk-spark` | 5 | The SDK |
| `cli` | tool | The Rust CLI |
| `spark` | 3 | Again |
| `broken` | ? | No layer |

## Next
";

#[test]
fn shipped_directories_skip_tools() {
    let doc = "## Crate layers\n\n| Crate | Layer | Directory | Role |\n|---|---|---|---|\n\
               | `spark` | 2 | `crates/spark` | Protocol |\n\
               | `xtask` | tool | `crates/xtask` | Build |\n";
    assert_eq!(
        shipped_directories_in(doc),
        vec!["crates/spark/".to_string()]
    );
}

#[test]
fn the_table_gives_each_crate_a_layer() {
    let (table, failures) = parse_table(DOC);
    assert_eq!(table["spark"], Layer::Shipped(2));
    assert_eq!(table["breez-sdk-spark"], Layer::Shipped(5));
    assert_eq!(table["cli"], Layer::Tool);
    assert_eq!(failures.len(), 2);
    assert!(failures[0].contains("`spark` twice"));
    assert!(failures[1].contains("has no layer"));
}

fn package(name: &str, dependencies: &[(&str, DependencyKind)]) -> Package {
    let deps: Vec<serde_json::Value> = dependencies
        .iter()
        .map(|(d, kind)| {
            serde_json::json!({
                "name": d, "source": null, "req": "*", "kind": kind, "rename": null,
                "optional": false, "uses_default_features": true, "features": [],
                "target": null, "registry": null, "path": format!("/w/{d}"),
            })
        })
        .collect();
    serde_json::from_value(serde_json::json!({
        "name": name, "version": "0.1.0", "id": format!("{name} 0.1.0"),
        "dependencies": deps, "targets": [], "features": {},
        "manifest_path": format!("/w/{name}/Cargo.toml"),
    }))
    .unwrap()
}

#[test]
fn an_edge_up_a_layer_into_a_tool_or_forbidden_fails() {
    let (table, _) = parse_table(DOC);
    let core = package(
        "breez-sdk-spark",
        &[
            ("spark", DependencyKind::Normal),
            ("cli", DependencyKind::Normal),
            ("cli", DependencyKind::Development),
        ],
    );
    let failures = edges("breez-sdk-spark", "core/Cargo.toml", &core, &table);
    assert_eq!(failures.len(), 2, "{failures:#?}");
    assert!(failures[0].contains("a tool or test crate"));
    assert!(failures[1].contains("through `spark-wallet`"));

    let spark = package("spark", &[("breez-sdk-spark", DependencyKind::Build)]);
    let failures = edges("spark", "spark/Cargo.toml", &spark, &table);
    assert!(failures[0].contains("(layer 5)"), "{failures:#?}");

    let cli = package("cli", &[("breez-sdk-spark", DependencyKind::Normal)]);
    assert!(edges("cli", "cli/Cargo.toml", &cli, &table).is_empty());
}
