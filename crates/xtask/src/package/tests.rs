use super::*;

/// The WASM crate directory, resolved from this crate's manifest so the test
/// reads the real tree-store JS packages that shipping copies from.
fn wasm_crate_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .expect("workspace root")
        .join("crates/breez-sdk/wasm")
}

fn temp_out(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "breez-xtask-pkg-test-{}-{name}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("create temp out dir");
    dir
}

/// Guards the Node.js packaging wiring for the default tree store: the
/// better-sqlite3 store is copied in, the entry point exposes
/// `createDefaultTreeStore` backed by it, and the package ships the directory.
/// Without this a default Node SDK silently falls back to an in-memory tree.
#[test]
fn nodejs_packaging_wires_the_default_tree_store() {
    let crate_dir = wasm_crate_dir();
    let out = temp_out("node");

    copy_nodejs_tree_store_files(&crate_dir, &out).expect("copy node tree store");
    create_nodejs_entry_point(&out).expect("create node entry point");
    fs::write(
        out.join("package.json"),
        r#"{"name":"t","version":"1.0.0"}"#,
    )
    .expect("seed package.json");
    update_nodejs_package_json(&out).expect("update node package.json");

    assert!(
        out.join("tree-store/index.cjs").exists(),
        "node tree store was not copied into the package"
    );
    let entry = fs::read_to_string(out.join("index.js")).expect("read node entry");
    assert!(
        entry.contains("global[name] = factories[name];"),
        "node entry does not expose its storage factories as globals"
    );
    assert!(
        entry.contains("registerFactories('./tree-store/index.cjs', ['createDefaultTreeStore']);"),
        "node entry does not back createDefaultTreeStore with the tree store"
    );
    let pkg = fs::read_to_string(out.join("package.json")).expect("read node package.json");
    assert!(
        pkg.contains("tree-store/"),
        "node package.json does not ship the tree-store directory"
    );

    let _ = fs::remove_dir_all(&out);
}

/// Guards the browser packaging wiring for the default tree store: the
/// IndexedDB store is copied in, the entry point exposes
/// `createDefaultTreeStore` backed by it, and the package ships and exports
/// the directory.
#[test]
fn web_packaging_wires_the_default_tree_store() {
    let crate_dir = wasm_crate_dir();
    let out = temp_out("web");

    copy_web_tree_store_files(&crate_dir, &out).expect("copy web tree store");
    create_web_entry_point(&out).expect("create web entry point");
    fs::write(
        out.join("package.json"),
        r#"{"name":"t","version":"1.0.0"}"#,
    )
    .expect("seed package.json");
    update_web_package_json(&out).expect("update web package.json");

    assert!(
        out.join("tree-store/index.js").exists(),
        "web tree store was not copied into the package"
    );
    let entry = fs::read_to_string(out.join("index.js")).expect("read web entry");
    assert!(
        entry.contains("globalThis.createDefaultTreeStore"),
        "web entry does not expose createDefaultTreeStore"
    );
    assert!(
        entry.contains("./tree-store/index.js") && entry.contains("createWebTreeStore"),
        "web entry does not back createDefaultTreeStore with the tree store"
    );
    let pkg = fs::read_to_string(out.join("package.json")).expect("read web package.json");
    assert!(
        pkg.contains("tree-store/") && pkg.contains("./tree-store"),
        "web package.json does not ship and export the tree-store directory"
    );

    let _ = fs::remove_dir_all(&out);
}
