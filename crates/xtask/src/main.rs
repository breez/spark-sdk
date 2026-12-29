mod docs;
mod package;
mod rules;
mod test_run;

use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};

use anyhow::{Context, Result, bail};
use cargo_metadata::{Metadata, MetadataCommand, Package};
use clap::{Parser, Subcommand, ValueEnum};
use spark_itest_images::cluster::{
    BITCOIND_IMAGE, BITCOIND_VERSION, POSTGRES_IMAGE, POSTGRES_VERSION,
};
use spark_itest_images::{images as itest_images, snapshot as itest_snapshot};
use xshell::{Shell, cmd};

use crate::docs::{DocSnippetsPackage, check_doc_snippets_cmd};
use crate::package::{TargetPackage, package_cmd};
use crate::rules::check_rules_cmd;
use crate::rules::ratchet::{self, Judge};

/// Which features a package's extra clippy pass turns on.
enum ClippyFeatures {
    All,
    Only(&'static [&'static str]),
    /// `--no-default-features` plus the listed features, for code that only
    /// compiles with a default feature off.
    NoDefault(&'static [&'static str]),
}

/// Extra clippy passes, for the feature sets of a package the workspace passes
/// leave off: gated code they never build is neither compiled nor linted
/// there. Scoped per package on purpose: enabling everything workspace-wide
/// drags the wasm chain-service into the host build, which fails clippy's
/// `Send` checks.
const FEATURE_CLIPPY_PASSES: &[(&str, ClippyFeatures)] = &[
    // Every native feature. Not `--all-features`: `uniffi` compiles only against
    // `uniffi/tokio`, which breez-sdk-spark-bindings turns on.
    (
        "breez-sdk-spark",
        ClippyFeatures::Only(&[
            "turnkey",
            "turnkey-p256",
            "sqlite",
            "postgres",
            "mysql",
            "passkey",
            "span-trace",
            "test-utils",
            "db-storage-api",
            "secp-lowmemory",
            "release-max-level-debug",
        ]),
    ),
    // `fido2` hardware-key support.
    ("cli", ClippyFeatures::All),
    // `span-trace`.
    ("breez-sdk-spark-bindings", ClippyFeatures::All),
    // The React Native build: no database backends or their API.
    ("breez-sdk-spark-bindings", ClippyFeatures::NoDefault(&[])),
    // The iOS and Android builds: the storage API without the database backends.
    (
        "breez-sdk-spark-bindings",
        ClippyFeatures::NoDefault(&["db-storage-api"]),
    ),
    // The Turnkey harness and the local-operator-cluster cases.
    ("breez-sdk-itest", ClippyFeatures::All),
    // `dev`, which adds the flag for including the spark address in invoices.
    ("lnurl", ClippyFeatures::All),
    // Bitcoin and Lightning only: no token transactions.
    ("spark", ClippyFeatures::NoDefault(&[])),
    ("spark-wallet", ClippyFeatures::NoDefault(&[])),
];

/// Features no clippy pass builds, as `(package, feature)`. Each is compiled by
/// another target, so its code still cannot rot unnoticed.
const UNLINTED_FEATURES: &[(&str, &str)] = &[
    // `cfg(test)` compiles the same code, so the `--all-targets` and `--tests`
    // workspace passes already lint it.
    ("sspd", "test-utils"),
    // `cargo xtask test` runs the spark tests a second time with it on.
    ("spark", "test-arbitrary-precision"),
    // `cargo xtask wasm-test` passes it to wasm-pack.
    ("breez-sdk-spark", "browser-tests"),
    ("breez-sdk-common", "browser-tests"),
    ("breez-sdk-spark-wasm", "browser-tests"),
    ("platform-utils", "browser-tests"),
    ("spark", "browser-tests"),
    ("spark-wallet", "browser-tests"),
    ("flashnet", "browser-tests"),
];

#[derive(Parser, Debug)]
#[command(name = "xtask")]
#[command(about = "Workspace tasks")]
struct Cli {
    #[command(subcommand)]
    command: Commands,
}

#[derive(Subcommand, Debug)]
enum Commands {
    /// Run tests
    Test {
        /// Package name to test; defaults to all workspace members
        #[arg(short = 'p', long = "package")]
        package: Option<String>,

        /// Test to run; defaults to all tests
        #[arg(short = 't', long = "test")]
        test: Option<String>,

        /// Run only doctests
        #[arg(long)]
        doc: bool,

        /// Run the tests with cargo-nextest, which runs test binaries in
        /// parallel rather than one after another
        #[arg(long)]
        nextest: bool,

        /// Run without Docker: tests that need a container are counted as left out,
        /// not as failed
        #[arg(long)]
        no_docker: bool,

        /// Extra args passed after `--` to cargo test
        #[arg(last = true)]
        rest: Vec<String>,
    },

    /// Run wasm tests (node/browser) for crates that support wasm
    WasmTest {
        /// Package name to test; defaults to all wasm-capable packages
        #[arg(short = 'p', long = "package")]
        package: Option<String>,

        /// Browser to use for headless tests (firefox|chrome)
        #[arg(long, default_value = "firefox")]
        browser: String,

        /// Run node-based wasm tests instead of browser
        #[arg(long)]
        node: bool,

        /// Extra args passed after `--` to wasm test tool
        #[arg(last = true)]
        rest: Vec<String>,
    },

    /// Run clippy across the workspace
    Clippy {
        /// Apply fixes
        #[arg(long)]
        fix: bool,
        /// Where new code starts: the stricter lints fail only on lines added since
        /// the merge base with it
        #[arg(long, default_value = "origin/main")]
        base: String,
        /// Run only the workspace passes, not the passes for feature sets they leave
        /// off, which take most of the time
        #[arg(long)]
        no_feature_passes: bool,
        /// Additional args to pass to clippy after `--`
        #[arg(last = true)]
        rest: Vec<String>,
    },

    /// Run clippy for wasm target (wasm32-unknown-unknown)
    WasmClippy {
        /// Apply fixes
        #[arg(long)]
        fix: bool,
        /// Where new code starts: the stricter lints fail only on lines added since
        /// the merge base with it
        #[arg(long, default_value = "origin/main")]
        base: String,
        /// Additional args to pass to clippy after `--`
        #[arg(last = true)]
        rest: Vec<String>,
    },

    /// Check formatting
    Fmt {
        /// Check only, do not write changes
        #[arg(long)]
        check: bool,
    },

    /// Build workspace
    Build {
        /// Release build
        #[arg(long)]
        release: bool,
        /// Build for a specific target triple (e.g., wasm32-unknown-unknown)
        #[arg(long)]
        target: Option<String>,
        /// Build only a specific package (otherwise the whole workspace or wasm-only set)
        #[arg(short = 'p', long = "package")]
        package: Option<String>,
    },

    /// Prepares packages
    Package { package: Option<TargetPackage> },

    /// Check doc snippets
    CheckDocSnippets {
        #[arg(short = 'p', long = "package")]
        package: Option<DocSnippetsPackage>,
        #[arg(long, default_value_t = false, action = clap::ArgAction::SetTrue)]
        skip_build: bool,
    },

    /// Run integration tests (containers etc.)
    Itest {
        /// Run one part of the suites instead of all of them, so that CI can
        /// spread them over several runners.
        #[arg(long, value_enum)]
        shard: Option<ItestShard>,
    },

    /// Run the suites that reach the deployed regtest rather than a local cluster.
    DeployedItest {},

    /// Rebuild the state snapshot that local operator clusters restore from.
    CaptureItestState {},

    /// Print the cache key for the itest bootstrap snapshot.
    ItestBootstrapSnapshotKey {},

    /// Print `<image>=<tag>` for each image a local cluster runs, or for the
    /// images named.
    ItestImageTags { images: Vec<String> },

    /// Build the images a local cluster runs, skipping those already present.
    ItestImages {
        /// The images to build; every image when none is named.
        images: Vec<String>,
    },

    /// Run cross-version signer compatibility tests: flows started by the
    /// previous SDK release (git tag pinned in spark-compat-itest) are
    /// finished by the current build, and vice versa.
    CompatItest {},

    /// Check Flutter package (generate bindings and run its tests)
    FlutterCheck {},

    /// Sync the canonical native passkey cores into the Flutter and
    /// React Native plugin trees.
    ///
    /// Canonical sources: the Android core (CredentialManagerPrfCore.kt)
    /// in shared/android-passkey, and the iOS core (PasskeyAssertionCore.swift
    /// plus the ObjC PRF helper) in the Swift binding. Pub/npm packaging
    /// strips cross-repo paths, so Flutter and RN consume committed copies
    /// instead of a gradle srcDirs / SPM path share. Run this after editing
    /// a canonical file; CI runs it with `--check` and fails on drift.
    SyncPasskeyCore {
        /// Verify the copies are up to date without writing. Exit
        /// non-zero if any copy differs from the canonical source.
        #[arg(long)]
        check: bool,
    },

    /// Check the rules in `docs/dev/` that a machine can verify. Line rules
    /// look only at lines added since the merge base with `--base`.
    CheckRules {
        #[arg(long, default_value = "origin/main")]
        base: String,
        /// A file holding the PR's title and body, checked for dashes.
        #[arg(long)]
        pr_text: Option<PathBuf>,
    },
}

fn main() -> Result<()> {
    let cli = Cli::parse();
    match cli.command {
        Commands::Test {
            package,
            test,
            doc,
            nextest,
            no_docker,
            rest,
        } => test_cmd(package, test, doc, nextest, no_docker, rest),
        Commands::WasmTest {
            package,
            browser,
            node,
            rest,
        } => wasm_test_cmd(package, browser, node, rest),
        Commands::Clippy {
            fix,
            base,
            no_feature_passes,
            rest,
        } => clippy_cmd(fix, &base, no_feature_passes, rest),
        Commands::WasmClippy { fix, base, rest } => wasm_clippy_cmd(fix, &base, rest),
        Commands::Fmt { check } => fmt_cmd(check),
        Commands::Build {
            release,
            target,
            package,
        } => build_cmd(release, target, package),
        Commands::Package { package } => package_cmd(package),
        Commands::CheckDocSnippets {
            package,
            skip_build,
        } => check_doc_snippets_cmd(package, skip_build),
        Commands::Itest { shard } => itest_cmd(shard),
        Commands::DeployedItest {} => deployed_itest_cmd(),
        Commands::CaptureItestState {} => capture_itest_state_cmd(),
        Commands::ItestBootstrapSnapshotKey {} => itest_bootstrap_snapshot_key_cmd(),
        Commands::ItestImageTags { images } => itest_image_tags_cmd(&images),
        Commands::ItestImages { images } => itest_images_cmd(&images),
        Commands::CompatItest {} => compat_itest_cmd(),
        Commands::FlutterCheck {} => flutter_check_cmd(),
        Commands::SyncPasskeyCore { check } => sync_passkey_core_cmd(check),
        Commands::CheckRules { base, pr_text } => check_rules_cmd(&base, pr_text.as_deref()),
    }
}

/// Files that must be physically copied from the canonical source into
/// the Flutter and React Native package trees. Both plugins ship via
/// pub/npm, which strip cross-repo relative paths, so gradle srcDirs
/// sharing is not an option.
const PASSKEY_SYNC_FILES: &[(&str, &[&str])] = &[
    (
        // CredentialManagerPrfCore: WebAuthn / PRF / dual-salt logic.
        "crates/breez-sdk/bindings/langs/shared/android-passkey/src/main/kotlin/technology/breez/spark/passkey/core/CredentialManagerPrfCore.kt",
        &[
            "packages/flutter/android/src/main/kotlin/technology/breez/spark/passkey/core/CredentialManagerPrfCore.kt",
            // NOTE: Under `src/main/kotlin/`, NOT `src/main/java/`. The java tree is
            // owned by uniffi-bindgen-react-native (`yarn ubrn:clean` wipes it).
            "packages/react-native/android/src/main/kotlin/technology/breez/spark/passkey/core/CredentialManagerPrfCore.kt",
        ],
    ),
    (
        // PasskeyAssertionCore: WebAuthn / PRF / dual-salt logic on iOS+macOS.
        // Canonical is the Swift binding's own copy: SPM publishes source, so
        // the file must live in the Swift target's tree to compile there.
        // Flutter and React Native consume verbatim copies (pub/npm strip
        // cross-repo paths, same constraint as the Android core above).
        "crates/breez-sdk/bindings/langs/swift/Sources/BreezSdkSpark/PasskeyAssertionCore.swift",
        &[
            "packages/flutter/ios/Classes/PasskeyAssertionCore.swift",
            "packages/react-native/ios/PasskeyAssertionCore.swift",
        ],
    ),
    (
        // PasskeyPRFHelper.h: ObjC bridge header for NS_REFINED_FOR_SWIFT
        // PRF types. Flat layout (no `include/`) so the same file works
        // in the Swift target (publicHeadersPath: ".") and the Flutter /
        // React Native pods (which package files at the root).
        "crates/breez-sdk/bindings/langs/swift/Sources/PasskeyPRFHelperObjC/PasskeyPRFHelper.h",
        &[
            "packages/flutter/ios/Classes/PasskeyPRFHelper.h",
            "packages/react-native/ios/PasskeyPRFHelper.h",
        ],
    ),
    (
        // PasskeyPRFHelper.m: ObjC implementation matching the flat header layout.
        "crates/breez-sdk/bindings/langs/swift/Sources/PasskeyPRFHelperObjC/PasskeyPRFHelper.m",
        &[
            "packages/flutter/ios/Classes/PasskeyPRFHelper.m",
            "packages/react-native/ios/PasskeyPRFHelper.m",
        ],
    ),
];

fn sync_passkey_core_cmd(check: bool) -> Result<()> {
    let workspace_root = workspace_metadata()?.workspace_root;
    let mut drifted: Vec<PathBuf> = Vec::new();

    for (canonical_rel, mirrors) in PASSKEY_SYNC_FILES {
        let canonical_path = Path::new(workspace_root.as_str()).join(canonical_rel);
        let canonical = fs::read(&canonical_path).with_context(|| {
            format!(
                "Failed to read canonical {} at {}",
                Path::new(canonical_rel)
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_else(|| canonical_rel.to_string()),
                canonical_path.display()
            )
        })?;

        for rel in *mirrors {
            let dest = Path::new(workspace_root.as_str()).join(rel);
            let matches = match fs::read(&dest) {
                Ok(existing) => existing == canonical,
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => false,
                Err(err) => {
                    return Err(err).with_context(|| {
                        format!("Failed to read mirror copy at {}", dest.display())
                    });
                }
            };

            if matches {
                println!("passkey-core: up to date: {}", rel);
                continue;
            }

            if check {
                drifted.push(dest.clone());
                println!("passkey-core: DRIFT: {}", rel);
                continue;
            }

            if let Some(parent) = dest.parent() {
                fs::create_dir_all(parent)
                    .with_context(|| format!("Failed to create directory {}", parent.display()))?;
            }
            fs::write(&dest, &canonical)
                .with_context(|| format!("Failed to write mirror copy to {}", dest.display()))?;
            println!("passkey-core: wrote: {}", rel);
        }
    }

    if check && !drifted.is_empty() {
        bail!(
            "Passkey shared sources are out of sync in {} location(s). \
            Run `cargo xtask sync-passkey-core` and commit the diff.",
            drifted.len()
        );
    }

    Ok(())
}

fn workspace_metadata() -> Result<Metadata> {
    let meta = MetadataCommand::new().no_deps().exec()?;
    Ok(meta)
}

/// Returns workspace arguments that exclude WASM-only packages from non-WASM operations
fn workspace_exclude_wasm() -> Vec<String> {
    vec!["--exclude".to_string(), "breez-sdk-spark-wasm".to_string()]
}

fn test_cmd(
    package: Option<String>,
    test: Option<String>,
    doc: bool,
    nextest: bool,
    no_docker: bool,
    rest: Vec<String>,
) -> Result<()> {
    // breez-itest runs a local cluster only under `local-itest`, which this
    // command cannot enable.
    if package.as_deref() == Some("spark-itest") {
        prepare_itest_images(&itest_images::ALL, Output::All)?;
        ensure_itest_state(&Shell::new()?)?;
    }

    let mut scope: Vec<String> = Vec::new();
    if package.is_none() {
        scope.extend(
            [
                "--workspace",
                "--exclude",
                "spark-itest",
                "--exclude",
                "breez-sdk-itest",
            ]
            .map(String::from),
        );
        scope.extend(workspace_exclude_wasm());
    }
    if let Some(ref pkg) = package {
        scope.extend(["-p".to_string(), pkg.clone()]);
    }

    let by_nextest = nextest && !doc;
    let mut tally = test_run::Tally::default();
    if by_nextest {
        if no_docker {
            bail!(
                "--no-docker reads the report of cargo test, so it does not combine with --nextest"
            );
        }
        nextest_run(&scope, test.as_deref(), &rest)?;
        // nextest runs no doctests.
        if package.is_none() && test.is_none() {
            tally.add(run_cargo_test(&scope, true, None, &[], false)?);
        }
    } else {
        tally.add(run_cargo_test(
            &scope,
            doc,
            test.as_deref(),
            &rest,
            no_docker,
        )?);
    }

    // Run spark crate tests again with arbitrary_precision enabled to exercise
    // regression tests for serde-rs/json#505 (tagged enum + f64 deserialization).
    if package.is_none() {
        let mut c = Command::new("cargo");
        c.args([
            "test",
            "-p",
            "spark",
            "--features",
            "test-arbitrary-precision",
            "--no-fail-fast",
        ]);
        tally.add(test_run::run(c, no_docker)?);
    }

    if by_nextest {
        // nextest reported the tests it ran. This covers what cargo test ran after it.
        if tally == test_run::Tally::default() {
            return Ok(());
        }
        println!(
            "{} (doctests and the arbitrary_precision run)",
            tally.summary(false)
        );
    } else {
        println!("{}", tally.summary(no_docker));
    }
    tally.verdict(no_docker)
}

fn run_cargo_test(
    scope: &[String],
    doc: bool,
    test: Option<&str>,
    rest: &[String],
    no_docker: bool,
) -> Result<test_run::Tally> {
    let mut c = Command::new("cargo");
    c.args(["test", "--no-fail-fast"]).args(scope);
    if doc {
        c.arg("--doc");
    }
    if let Some(test) = test {
        c.args(["--test", test]);
    }
    if !rest.is_empty() {
        c.arg("--").args(rest);
    }
    test_run::run(c, no_docker)
}

/// Runs the tests with cargo-nextest. `rest` takes the libtest arguments the
/// make targets pass: `--test-threads=N` becomes nextest's own option, and the
/// others are test name filters.
fn nextest_run(scope: &[String], test: Option<&str>, rest: &[String]) -> Result<()> {
    let mut c = Command::new("cargo");
    c.args(["nextest", "run", "--no-fail-fast"]).args(scope);
    if let Some(test) = test {
        c.args(["--test", test]);
    }
    let mut filters = Vec::new();
    for arg in rest {
        match (arg.as_str(), arg.strip_prefix("--test-threads=")) {
            (_, Some(threads)) => {
                c.args(["--test-threads", threads]);
            }
            ("--include-ignored", _) => {
                c.args(["--run-ignored", "all"]);
            }
            ("--ignored", _) => {
                c.args(["--run-ignored", "only"]);
            }
            _ => filters.push(arg),
        }
    }
    if !filters.is_empty() {
        c.arg("--").args(filters);
    }
    let status = c
        .status()
        .with_context(|| "failed to run cargo nextest; is cargo-nextest installed?")?;
    if !status.success() {
        bail!("tests failed");
    }
    Ok(())
}

fn packages_with_wasm_tests(meta: &Metadata) -> Vec<Package> {
    meta.packages
        .iter()
        .filter(|p| {
            // Simple manifest content check to detect wasm-bindgen-test in any section
            let manifest = fs::read_to_string(&p.manifest_path).unwrap_or_default();
            manifest.contains("wasm-bindgen-test")
        })
        .cloned()
        .collect()
}

fn find_package<'a>(meta: &'a Metadata, name: &str) -> Result<&'a Package> {
    meta.packages
        .iter()
        .find(|p| p.name == name)
        .ok_or_else(|| anyhow::anyhow!("package '{}' not found", name))
}

fn wasm_test_cmd(
    package: Option<String>,
    browser: String,
    node: bool,
    rest: Vec<String>,
) -> Result<()> {
    let meta = workspace_metadata()?;
    let sh = Shell::new()?;

    // Ensure wasm target exists
    let _ = cmd!(sh, "rustup target add wasm32-unknown-unknown").run();

    // Ensure wasm-pack exists (preferred runner for wasm tests across crates)
    let _ = cmd!(sh, "cargo install wasm-pack --version 0.15.1 --locked").run();

    let packages: Vec<Package> = if let Some(p) = package {
        vec![find_package(&meta, &p)?.clone()]
    } else {
        packages_with_wasm_tests(&meta)
    };

    if packages.is_empty() {
        bail!("No packages with wasm tests found");
    }

    // Prefer cargo test with wasm-bindgen-test runner. Allow browser or node mode.
    let mut envs = vec![("RUSTFLAGS".to_string(), String::new())];
    if node {
        // Node is default for wasm-bindgen-test when browser env not set
    } else {
        // Configure headless browser
        let env_browser = match browser.as_str() {
            "firefox" => "firefox",
            "chrome" | "chromium" => "chrome",
            _ => "firefox",
        };
        envs.push((
            "WASM_BINDGEN_TEST_BROWSER".to_string(),
            format!("headless-{env_browser}"),
        ));
        // The runner gives a whole browser run 20 seconds by default, which the store suites
        // come close to on a slow runner.
        envs.push(("WASM_BINDGEN_TEST_TIMEOUT".to_string(), "120".to_string()));
    }

    for pkg in packages {
        // If this is the breez-sdk-spark-wasm package, let's install nodejs dependencies and rebuild native modules
        if pkg.name == "breez-sdk-spark-wasm" && node {
            let storage_path = Path::new("crates/breez-sdk/wasm/js/node-storage");

            if !storage_path.exists() {
                bail!(
                    "Native storage directory not found: {}",
                    storage_path.display()
                );
            }

            println!(
                "Installing npm dependencies in {}...",
                storage_path.display()
            );
            let current_dir = std::env::current_dir()?;
            sh.change_dir(storage_path);
            cmd!(sh, "npm install")
                .run()
                .with_context(|| "Failed to install npm dependencies. Ensure npm is installed.")?;

            println!("Rebuilding native modules for current Node.js version...");
            cmd!(sh, "npm rebuild")
                .run()
                .with_context(|| "Failed to rebuild native modules.")?;
            sh.change_dir(&current_dir);

            // Install node-tree-store dependencies (better-sqlite3 native module)
            let node_tree_store_path = Path::new("crates/breez-sdk/wasm/js/node-tree-store");
            if node_tree_store_path.exists() {
                println!(
                    "Installing npm dependencies in {}...",
                    node_tree_store_path.display()
                );
                sh.change_dir(node_tree_store_path);
                cmd!(sh, "npm install")
                    .run()
                    .with_context(|| "Failed to install node-tree-store npm dependencies.")?;
                cmd!(sh, "npm rebuild")
                    .run()
                    .with_context(|| "Failed to rebuild node-tree-store native modules.")?;
                sh.change_dir(&current_dir);
            }

            // Install postgres-storage dependencies
            let pg_storage_path = Path::new("crates/breez-sdk/wasm/js/postgres-storage");
            if pg_storage_path.exists() {
                println!(
                    "Installing npm dependencies in {}...",
                    pg_storage_path.display()
                );
                sh.change_dir(pg_storage_path);
                cmd!(sh, "npm install")
                    .run()
                    .with_context(|| "Failed to install postgres-storage npm dependencies.")?;
                sh.change_dir(&current_dir);
            }

            // Install postgres-tree-store dependencies
            let pg_tree_store_path = Path::new("crates/breez-sdk/wasm/js/postgres-tree-store");
            if pg_tree_store_path.exists() {
                println!(
                    "Installing npm dependencies in {}...",
                    pg_tree_store_path.display()
                );
                sh.change_dir(pg_tree_store_path);
                cmd!(sh, "npm install")
                    .run()
                    .with_context(|| "Failed to install postgres-tree-store npm dependencies.")?;
                sh.change_dir(&current_dir);
            }

            // Install postgres-token-store dependencies
            let pg_token_store_path = Path::new("crates/breez-sdk/wasm/js/postgres-token-store");
            if pg_token_store_path.exists() {
                println!(
                    "Installing npm dependencies in {}...",
                    pg_token_store_path.display()
                );
                sh.change_dir(pg_token_store_path);
                cmd!(sh, "npm install")
                    .run()
                    .with_context(|| "Failed to install postgres-token-store npm dependencies.")?;
                sh.change_dir(&current_dir);
            }

            let pg_session_store_path =
                Path::new("crates/breez-sdk/wasm/js/postgres-session-store");
            if pg_session_store_path.exists() {
                println!(
                    "Installing npm dependencies in {}...",
                    pg_session_store_path.display()
                );
                sh.change_dir(pg_session_store_path);
                cmd!(sh, "npm install").run().with_context(
                    || "Failed to install postgres-session-store npm dependencies.",
                )?;
                sh.change_dir(&current_dir);
            }

            // Install mysql-storage dependencies
            let my_storage_path = Path::new("crates/breez-sdk/wasm/js/mysql-storage");
            if my_storage_path.exists() {
                println!(
                    "Installing npm dependencies in {}...",
                    my_storage_path.display()
                );
                sh.change_dir(my_storage_path);
                cmd!(sh, "npm install")
                    .run()
                    .with_context(|| "Failed to install mysql-storage npm dependencies.")?;
                sh.change_dir(&current_dir);
            }

            // Install mysql-tree-store dependencies
            let my_tree_store_path = Path::new("crates/breez-sdk/wasm/js/mysql-tree-store");
            if my_tree_store_path.exists() {
                println!(
                    "Installing npm dependencies in {}...",
                    my_tree_store_path.display()
                );
                sh.change_dir(my_tree_store_path);
                cmd!(sh, "npm install")
                    .run()
                    .with_context(|| "Failed to install mysql-tree-store npm dependencies.")?;
                sh.change_dir(&current_dir);
            }

            // Install mysql-token-store dependencies
            let my_token_store_path = Path::new("crates/breez-sdk/wasm/js/mysql-token-store");
            if my_token_store_path.exists() {
                println!(
                    "Installing npm dependencies in {}...",
                    my_token_store_path.display()
                );
                sh.change_dir(my_token_store_path);
                cmd!(sh, "npm install")
                    .run()
                    .with_context(|| "Failed to install mysql-token-store npm dependencies.")?;
                sh.change_dir(&current_dir);
            }

            let my_session_store_path = Path::new("crates/breez-sdk/wasm/js/mysql-session-store");
            if my_session_store_path.exists() {
                println!(
                    "Installing npm dependencies in {}...",
                    my_session_store_path.display()
                );
                sh.change_dir(my_session_store_path);
                cmd!(sh, "npm install")
                    .run()
                    .with_context(|| "Failed to install mysql-session-store npm dependencies.")?;
                sh.change_dir(&current_dir);
            }
        }

        let package_dir = pkg
            .manifest_path
            .parent()
            .map(|p| p.to_path_buf())
            .expect("manifest has parent");

        let mut c = Command::new("wasm-pack");
        c.current_dir(&package_dir);
        c.arg("test");

        if node {
            c.arg("--node");
        } else {
            c.arg("--headless");
            match browser.as_str() {
                "firefox" => c.arg("--firefox"),
                "chrome" | "chromium" => c.arg("--chrome"),
                _ => c.arg("--firefox"),
            };
            // Enable browser-specific tests if gated behind a feature
            c.args(["--", "--features", "browser-tests"]);
        }
        // On macOS, auto-detect Homebrew LLVM and set CC/AR for wasm cross-compiles
        if cfg!(target_os = "macos")
            && let Some((clang_path, llvm_ar_path)) = detect_brew_llvm_paths(&sh)
        {
            c.env("CC_wasm32_unknown_unknown", &clang_path);
            c.env("AR_wasm32_unknown_unknown", &llvm_ar_path);
        }
        for (k, v) in &envs {
            c.env(k, v);
        }
        if !rest.is_empty() {
            c.args(["--"]).args(&rest);
        }
        let status = c
            .status()
            .with_context(|| "failed to start wasm tests via wasm-pack")?;
        if !status.success() {
            bail!("wasm tests failed");
        }
    }

    Ok(())
}

fn detect_brew_llvm_paths(sh: &Shell) -> Option<(String, String)> {
    let prefix = cmd!(sh, "brew --prefix llvm").read().ok()?;
    let prefix = prefix.trim();
    let clang_path = PathBuf::from(prefix).join("bin").join("clang");
    let llvm_ar_path = PathBuf::from(prefix).join("bin").join("llvm-ar");
    let clang = clang_path.to_str()?.to_string();
    let ar = llvm_ar_path.to_str()?.to_string();
    Some((clang, ar))
}

/// Heuristic to detect crates that are wasm-capable.
/// We consider a crate wasm-capable if its manifest contains either:
/// - A target-specific section for wasm (target_family = "wasm")
/// - Or common wasm-only dependencies present in any section
fn packages_wasm_capable(meta: &Metadata) -> Vec<Package> {
    let wasm_markers = [
        "target_family = \"wasm\"",
        "tonic-web-wasm-client",
        "tokio_with_wasm",
        "wasm-bindgen",
        "wasm-bindgen-futures",
        "wasm-bindgen-test",
    ];
    meta.packages
        .iter()
        .filter(|p| {
            let manifest = fs::read_to_string(&p.manifest_path).unwrap_or_default();
            wasm_markers.iter().any(|m| manifest.contains(m))
        })
        .cloned()
        .collect()
}

/// Fails when a workspace package declares a feature that no clippy pass builds.
/// Feature-gated code that compiles nowhere is free to rot: a signature change in
/// a lower crate breaks it and nothing notices until someone enables the feature.
fn check_feature_clippy_coverage() -> Result<()> {
    let meta = workspace_metadata()?;
    let members: Vec<&Package> = meta
        .packages
        .iter()
        .filter(|p| meta.workspace_members.contains(&p.id))
        .collect();

    let mut gaps = Vec::new();
    for pkg in &members {
        // A feature a dependent turns on is built whenever that dependent is.
        let mut enabled: Vec<String> = members
            .iter()
            .flat_map(|m| &m.dependencies)
            .filter(|dep| dep.name == pkg.name)
            .flat_map(|dep| dep.features.iter().cloned())
            .collect();
        enabled.push("default".to_string());
        for (_, features) in FEATURE_CLIPPY_PASSES
            .iter()
            .filter(|(package, _)| *package == pkg.name.as_str())
        {
            match features {
                ClippyFeatures::All => enabled.extend(pkg.features.keys().cloned()),
                ClippyFeatures::Only(list) | ClippyFeatures::NoDefault(list) => {
                    enabled.extend(list.iter().map(ToString::to_string));
                }
            }
        }
        let built = expand_features(pkg, enabled);
        gaps.extend(
            pkg.features
                .keys()
                .filter(|f| {
                    !built.contains(*f)
                        && !UNLINTED_FEATURES.contains(&(pkg.name.as_str(), f.as_str()))
                })
                .map(|f| format!("{}/{f}", pkg.name)),
        );
    }

    if !gaps.is_empty() {
        bail!(
            "no clippy pass builds these features: {}. Add them to \
             FEATURE_CLIPPY_PASSES, or to UNLINTED_FEATURES if another target \
             already compiles them.",
            gaps.join(", ")
        );
    }
    Ok(())
}

/// Expands `seeds` into every feature of `pkg` they enable, directly or through
/// another feature.
fn expand_features(pkg: &Package, seeds: Vec<String>) -> HashSet<String> {
    let mut queue = seeds;
    let mut enabled = HashSet::new();
    while let Some(feature) = queue.pop() {
        let Some(implied) = pkg.features.get(&feature) else {
            continue;
        };
        if enabled.insert(feature) {
            queue.extend(implied.iter().cloned());
        }
    }
    enabled
}

/// Runs one clippy pass. With a judge, clippy also runs the stricter lints and reports
/// in JSON, and the judge decides what fails. `--fix` runs without one.
fn run_clippy(
    mut c: Command,
    rest: &[String],
    judge: Option<&mut Judge>,
    what: &str,
) -> Result<()> {
    let Some(judge) = judge else {
        c.arg("--").arg("-D").arg("warnings").args(rest);
        let status = c
            .status()
            .with_context(|| format!("failed to run cargo clippy {what}"))?;
        if !status.success() {
            bail!("clippy {what} failed");
        }
        return Ok(());
    };
    c.arg("--message-format=json")
        .arg("--")
        .args(ratchet::lint_args())
        .args(rest)
        .stderr(Stdio::inherit());
    let out = c
        .output()
        .with_context(|| format!("failed to run cargo clippy {what}"))?;
    judge.read(what, &String::from_utf8_lossy(&out.stdout));
    if !out.status.success() {
        judge.finish()?;
        bail!("clippy {what} failed");
    }
    Ok(())
}

/// Moves to the workspace root, where the judge reads the changed files and the
/// paths in clippy's messages start. `cargo xtask` keeps the caller's directory.
fn enter_workspace_root() -> Result<()> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    std::env::set_current_dir(&root)
        .with_context(|| format!("cannot enter the workspace root {}", root.display()))
}

fn clippy_cmd(fix: bool, base: &str, no_feature_passes: bool, rest: Vec<String>) -> Result<()> {
    enter_workspace_root()?;
    check_feature_clippy_coverage()?;
    let mut judge = if fix { None } else { Some(Judge::new(base)?) };
    for target_type in ["--all-targets", "--tests"] {
        let mut c = Command::new("cargo");
        c.args(["clippy", "--workspace", target_type]);
        if fix {
            c.arg("--fix");
        }
        c.args(workspace_exclude_wasm());
        run_clippy(c, &rest, judge.as_mut(), target_type)?;
    }

    let feature_passes = if no_feature_passes {
        &[][..]
    } else {
        FEATURE_CLIPPY_PASSES
    };
    for (package, features) in feature_passes {
        let selection = match features {
            ClippyFeatures::All => vec!["--all-features".to_string()],
            ClippyFeatures::Only(list) => vec![format!("--features={}", list.join(","))],
            ClippyFeatures::NoDefault(list) => {
                let mut args = vec!["--no-default-features".to_string()];
                if !list.is_empty() {
                    args.push(format!("--features={}", list.join(",")));
                }
                args
            }
        };
        let selection_desc = selection.join(" ");
        let mut c = Command::new("cargo");
        c.arg("clippy")
            .args(["-p", package, "--all-targets"])
            .args(&selection);
        if fix {
            c.arg("--fix");
        }
        run_clippy(
            c,
            &rest,
            judge.as_mut(),
            &format!("-p {package} {selection_desc}"),
        )?;
    }
    judge.map_or(Ok(()), |mut judge| judge.finish())
}

fn fmt_cmd(check: bool) -> Result<()> {
    let mut c = Command::new("cargo");
    c.arg("fmt").arg("--all");
    if check {
        c.arg("--check");
    }

    let status = c
        .status()
        .with_context(|| "failed to run cargo fmt".to_string())?;

    if !status.success() {
        bail!("fmt failed");
    }

    Ok(())
}

fn build_cmd(release: bool, target: Option<String>, package: Option<String>) -> Result<()> {
    let sh = Shell::new()?;
    match target {
        None => match package {
            None => {
                let exclude_args = workspace_exclude_wasm();
                if release {
                    let mut c = Command::new("cargo");
                    c.arg("build");
                    c.arg("--workspace");
                    c.arg("--release");
                    c.args(&exclude_args);
                    let status = c
                        .status()
                        .with_context(|| "failed to run cargo build --workspace --release")?;
                    if !status.success() {
                        bail!("build --workspace --release failed");
                    }
                } else {
                    let mut c = Command::new("cargo");
                    c.arg("build");
                    c.arg("--workspace");
                    c.args(&exclude_args);
                    let status = c
                        .status()
                        .with_context(|| "failed to run cargo build --workspace")?;
                    if !status.success() {
                        bail!("build --workspace failed");
                    }
                }
            }
            Some(p) => {
                if release {
                    cmd!(sh, "cargo build -p {p} --release").run()?;
                } else {
                    cmd!(sh, "cargo build -p {p}").run()?;
                }
            }
        },
        Some(t) => {
            // Ensure target toolchain is installed
            let _ = cmd!(sh, "rustup target add {t}").run();

            // If building for wasm and no package specified, only build detected wasm-capable packages
            let packages_to_build: Vec<String> =
                if package.is_none() && t == "wasm32-unknown-unknown" {
                    let meta = workspace_metadata()?;
                    let wasm_pkgs = packages_wasm_capable(&meta);
                    if wasm_pkgs.is_empty() {
                        Vec::new()
                    } else {
                        wasm_pkgs.into_iter().map(|p| p.name).collect()
                    }
                } else {
                    match &package {
                        None => Vec::new(), // build whole workspace
                        Some(p) => vec![p.clone()],
                    }
                };

            if packages_to_build.is_empty() {
                // Build whole workspace for the target
                let mut c = Command::new("cargo");
                c.arg("build");
                c.arg("--workspace");
                c.args(workspace_exclude_wasm());
                c.arg("--target").arg(&t);
                if release {
                    c.arg("--release");
                }
                if cfg!(target_os = "macos")
                    && t == "wasm32-unknown-unknown"
                    && let Some((clang_path, llvm_ar_path)) = detect_brew_llvm_paths(&sh)
                {
                    c.env("CC_wasm32_unknown_unknown", &clang_path);
                    c.env("AR_wasm32_unknown_unknown", &llvm_ar_path);
                }
                let status = c
                    .status()
                    .with_context(|| "failed to run cargo build for target")?;
                if !status.success() {
                    bail!("build failed for target {t}");
                }
            } else {
                for p in packages_to_build {
                    let mut c = Command::new("cargo");
                    c.arg("build");
                    c.args(["-p", &p]);
                    c.arg("--target").arg(&t);
                    if release {
                        c.arg("--release");
                    }
                    if cfg!(target_os = "macos")
                        && t == "wasm32-unknown-unknown"
                        && let Some((clang_path, llvm_ar_path)) = detect_brew_llvm_paths(&sh)
                    {
                        c.env("CC_wasm32_unknown_unknown", &clang_path);
                        c.env("AR_wasm32_unknown_unknown", &llvm_ar_path);
                    }
                    let status = c
                        .status()
                        .with_context(|| format!("failed to build package {p} for target"))?;
                    if !status.success() {
                        bail!("build failed for package {p} target {t}");
                    }
                }
            }
        }
    }
    Ok(())
}

/// Bans that hold only on wasm32-unknown-unknown, where the `std::time` clocks panic.
/// Natively `platform_utils::time` is the std type, so they cannot go in `clippy.toml`.
const WASM_CLOCK_TYPES: &str = r#"
disallowed-types = [
  { path = "std::time::Instant", reason = "panics on wasm32: use platform_utils::time" },
  { path = "std::time::SystemTime", reason = "panics on wasm32: use platform_utils::time" },
]
"#;
const WASM_CLOCK_METHODS: &str = r#"  { path = "std::time::SystemTime::elapsed", reason = "panics on wasm32: use platform_utils::time" },
"#;

/// Writes the clippy config of the wasm pass, `clippy.toml` plus the wasm clock bans,
/// and returns its directory.
fn wasm_clippy_conf_dir(meta: &Metadata) -> Result<PathBuf> {
    let root = fs::read_to_string(meta.workspace_root.join("clippy.toml"))?;
    let methods = "disallowed-methods = [\n";
    if !root.contains(methods) {
        bail!("clippy.toml has no `disallowed-methods = [` line for the wasm clock bans");
    }
    let conf = root.replacen(methods, &format!("{methods}{WASM_CLOCK_METHODS}"), 1);
    let dir = meta
        .target_directory
        .join("wasm-clippy")
        .into_std_path_buf();
    fs::create_dir_all(&dir)?;
    fs::write(dir.join("clippy.toml"), format!("{conf}{WASM_CLOCK_TYPES}"))?;
    Ok(dir)
}

fn run_wasm_clippy_for_package(
    sh: &Shell,
    pkg_name: &str,
    target: &str,
    conf_dir: &Path,
    fix: bool,
    rest: &[String],
    judge: Option<&mut Judge>,
) -> Result<()> {
    let mut c = Command::new("cargo");
    c.env("CLIPPY_CONF_DIR", conf_dir);
    c.arg("clippy");
    c.args(["-p", pkg_name]);
    c.arg("--all-targets");
    c.arg("--target").arg(target);

    if fix {
        c.arg("--fix");
    }
    if cfg!(target_os = "macos")
        && let Some((clang_path, llvm_ar_path)) = detect_brew_llvm_paths(sh)
    {
        c.env("CC_wasm32_unknown_unknown", &clang_path);
        c.env("AR_wasm32_unknown_unknown", &llvm_ar_path);
    }
    run_clippy(c, rest, judge, &format!("for wasm target on {pkg_name}"))
}

fn wasm_clippy_cmd(fix: bool, base: &str, rest: Vec<String>) -> Result<()> {
    enter_workspace_root()?;
    let sh = Shell::new()?;
    // Ensure wasm target exists
    let target = "wasm32-unknown-unknown".to_string();
    let _ = cmd!(sh, "rustup target add {target}").run();

    // Detect wasm-capable workspace packages
    let meta = workspace_metadata()?;
    let wasm_packages = packages_wasm_capable(&meta);
    if wasm_packages.is_empty() {
        bail!("No wasm-capable packages detected in workspace");
    }
    let conf_dir = wasm_clippy_conf_dir(&meta)?;
    let mut judge = if fix { None } else { Some(Judge::new(base)?) };
    for pkg in wasm_packages.iter() {
        run_wasm_clippy_for_package(
            &sh,
            &pkg.name,
            &target,
            &conf_dir,
            fix,
            &rest,
            judge.as_mut(),
        )?;
    }
    judge.map_or(Ok(()), |mut judge| judge.finish())
}

/// A part of `make itest` that CI runs on a runner of its own. Each local suite
/// names its shard in its package's suite list.
#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
enum ItestShard {
    /// The spark-itest suites that run on a local cluster.
    Spark,
    /// The suites `local-suites.txt` puts in this shard.
    Exit,
    /// The suites `local-suites.txt` puts in this shard.
    #[value(name = "breez-1")]
    Breez1,
    /// The suites `local-suites.txt` puts in this shard.
    #[value(name = "breez-2")]
    Breez2,
}

/// Where a listed suite runs: in a shard of `make itest`, or in `make
/// deployed-itest`, for a spark-itest suite that reaches the deployed regtest.
#[derive(Clone, Copy, PartialEq, Eq)]
enum RunsIn {
    Shard(ItestShard),
    Deployed,
}

/// A test binary `make itest` or `make deployed-itest` runs.
struct Suite {
    name: String,
    runs_in: RunsIn,
}

const SPARK_ITEST: &str = "spark-itest";
const BREEZ_ITEST: &str = "breez-sdk-itest";

/// Each package's suite list, kept outside xtask so that adding a suite changes no
/// build code. breez-itest's names only the suites that take a local stack: the
/// rest of breez-itest runs in `make breez-itest`.
const SUITE_LISTS: [(&str, &str); 2] = [
    (SPARK_ITEST, "crates/spark-itest/suites.txt"),
    (BREEZ_ITEST, "crates/breez-sdk/breez-itest/local-suites.txt"),
];

fn itest_cmd(shard: Option<ItestShard>) -> Result<()> {
    // Read first, so that a mistake in a list fails before any build.
    let listed = listed_suites()?;
    let suites = shard_of(&listed, shard);
    // One runner runs the itest packages' own unit tests: the spark shard's.
    let runs_unit_tests = matches!(shard, None | Some(ItestShard::Spark));
    // Without a suite to name, cargo would run every test of both packages.
    if suites.is_empty() && !runs_unit_tests {
        let lists = SUITE_LISTS.map(|(_, path)| path).join(" nor ");
        bail!("neither {lists} names a suite for this shard");
    }
    let sh = Shell::new()?;
    require_docker(&sh)?;
    // xtask prepares the images while cargo compiles: Docker needs nothing cargo
    // builds.
    let mut compiling = start_building_suites(&sh, &suites, runs_unit_tests)?;
    let images = prepare_itest_images(&itest_images::ALL, Output::Failures)
        .and_then(|()| build_snapshot_images());
    let compiled = compiling.wait()?;
    images?;
    if !compiled.success() {
        bail!("compiling the suites failed with {compiled}");
    }
    ensure_itest_state(&sh)?;
    run_suites(&sh, &suites, runs_unit_tests)
}

fn deployed_itest_cmd() -> Result<()> {
    let listed = listed_suites()?;
    let deployed: Vec<&Suite> = listed
        .iter()
        .filter(|suite| suite.runs_in == RunsIn::Deployed)
        .collect();
    if deployed.is_empty() {
        bail!("spark-itest's suite list names no `deployed` suite");
    }
    let sh = Shell::new()?;
    run_suites(&sh, &deployed, false)
}

/// The local suites of one shard, or all of them when no shard is named.
fn shard_of(suites: &[Suite], shard: Option<ItestShard>) -> Vec<&Suite> {
    suites
        .iter()
        .filter(|suite| match suite.runs_in {
            RunsIn::Shard(own) => shard.is_none_or(|shard| shard == own),
            RunsIn::Deployed => false,
        })
        .collect()
}

/// The suite that checks and builds the state snapshot.
const SNAPSHOT_SUITE: &str = "capture_state_snapshot";

/// `cargo test` for the `tests` of both itest packages. One invocation, whichever
/// suites a run selects, so cargo resolves one set of features and compiles the
/// crates the two packages share once.
fn itest_cargo<'a>(sh: &'a Shell, tests: &[&str]) -> xshell::Cmd<'a> {
    let mut args = vec!["test"];
    args.extend(["--profile", "itest"]);
    args.extend(["-p", SPARK_ITEST, "-p", BREEZ_ITEST]);
    args.extend(["--features", "breez-sdk-itest/local-itest"]);
    for test in tests {
        args.extend(["--test", test]);
    }
    cmd!(sh, "cargo {args...}")
}

/// Starts cargo compiling `suites` and the snapshot's suite, and with
/// `runs_unit_tests` the packages' unit tests, without running them.
fn start_building_suites(sh: &Shell, suites: &[&Suite], runs_unit_tests: bool) -> Result<Child> {
    let mut tests: Vec<&str> = suites.iter().map(|suite| suite.name.as_str()).collect();
    tests.push(SNAPSHOT_SUITE);
    let mut cargo = itest_cargo(sh, &tests);
    if runs_unit_tests {
        cargo = cargo.arg("--lib");
    }
    let cargo = cargo.arg("--no-run");
    eprintln!("$ {cargo}");
    Ok(Command::from(cargo).spawn()?)
}

/// Runs the suites two tests at a time: every test stands up a bitcoind and
/// operator cluster of its own. With `runs_unit_tests`, cargo runs the packages'
/// own unit tests too.
fn run_suites(sh: &Shell, suites: &[&Suite], runs_unit_tests: bool) -> Result<()> {
    let tests: Vec<&str> = suites.iter().map(|suite| suite.name.as_str()).collect();
    let mut cargo = itest_cargo(sh, &tests);
    if runs_unit_tests {
        cargo = cargo.arg("--lib");
    }
    cargo
        .args(["--no-fail-fast", "--", "--test-threads=2"])
        .run()?;
    Ok(())
}

/// Every suite the packages' lists name. A line holds a suite's name and where it
/// runs: spark-itest's suites run in the spark shard, or in `make deployed-itest`
/// when they say `deployed`, and breez-itest's in one of the other shards. The
/// name must be a test in the package's tests folder, so a list can only choose
/// tests and cannot pass other arguments to cargo.
fn listed_suites() -> Result<Vec<Suite>> {
    let root = PathBuf::from(workspace_metadata()?.workspace_root.as_str());
    let mut suites = Vec::new();
    for (package, path) in SUITE_LISTS {
        let list = root.join(path);
        let tests = list.with_file_name("tests");
        let text =
            fs::read_to_string(&list).with_context(|| format!("reading {}", list.display()))?;
        for line in text.lines().map(str::trim) {
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let mut words = line.split_whitespace();
            let (Some(name), Some(place), None) = (words.next(), words.next(), words.next()) else {
                bail!(
                    "{}: {line:?} is not `<suite> <where it runs>`",
                    list.display()
                );
            };
            let plain = name
                .chars()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_');
            if !plain || !tests.join(format!("{name}.rs")).is_file() {
                bail!(
                    "{}: {name:?} is not a test in {}",
                    list.display(),
                    tests.display()
                );
            }
            let runs_in = match (package, ItestShard::from_str(place, false)) {
                (SPARK_ITEST, _) if place == "deployed" => RunsIn::Deployed,
                (SPARK_ITEST, Ok(ItestShard::Spark)) => RunsIn::Shard(ItestShard::Spark),
                (BREEZ_ITEST, Ok(shard)) if shard != ItestShard::Spark => RunsIn::Shard(shard),
                _ => bail!(
                    "{}: {name} names no {package} shard: {place:?}",
                    list.display()
                ),
            };
            suites.push(Suite {
                name: name.to_string(),
                runs_in,
            });
        }
    }
    Ok(suites)
}

fn itest_bootstrap_snapshot_key_cmd() -> Result<()> {
    println!("{}", itest_snapshot::bootstrap_key()?);
    Ok(())
}

fn itest_image_tags_cmd(images: &[String]) -> Result<()> {
    let named: Vec<&str> = images.iter().map(String::as_str).collect();
    let images = if named.is_empty() {
        &itest_images::ALL[..]
    } else {
        &named
    };
    for image in images {
        println!("{image}={}", itest_images::tag(image)?);
    }
    Ok(())
}

/// Captures the snapshot and checks it, so CI caches only one that passes.
fn capture_itest_state_cmd() -> Result<()> {
    prepare_itest_images(SNAPSHOT_IMAGES, Output::All)?;
    let sh = Shell::new()?;
    capture_itest_state(&sh)?;
    state_snapshot_is_ready(&sh)
}

/// Captures a new snapshot only when the one on disk is stale or missing. The
/// readiness test also starts a container and builds two images, so a failure
/// there does not show that the snapshot is wrong.
fn ensure_itest_state(sh: &Shell) -> Result<()> {
    if itest_snapshot::check().is_err() {
        capture_itest_state(sh)?;
        return state_snapshot_is_ready(sh);
    }
    state_snapshot_is_ready(sh).context(
        "the state snapshot failed its readiness test. If Docker failed, run again. If the \
         snapshot is wrong, bump BOOTSTRAP_EPOCH in crates/spark-itest-images/src/snapshot.rs \
         and run again: xtask then captures a new snapshot, and CI replaces its cached copy",
    )
}

fn state_snapshot_is_ready(sh: &Shell) -> Result<()> {
    itest_cargo(sh, &[SNAPSHOT_SUITE])
        .args(["state_snapshot_is_ready", "--", "--ignored", "--nocapture"])
        .run()?;
    Ok(())
}

fn capture_itest_state(sh: &Shell) -> Result<()> {
    itest_cargo(sh, &[SNAPSHOT_SUITE])
        .args(["capture_state_snapshot", "--", "--ignored", "--nocapture"])
        .run()?;

    println!("State snapshot written to crates/spark-itest/state-snapshot/.");
    Ok(())
}

fn compat_itest_cmd() -> Result<()> {
    // Some tests swap leaves with the daemon, and `ensure_itest_state` runs it
    // to capture a new snapshot when the current one is stale.
    prepare_itest_images(SNAPSHOT_IMAGES, Output::All)?;
    let sh = Shell::new()?;
    ensure_itest_state(&sh)?;

    // The compat crate is a standalone workspace (it links the previous SDK
    // release next to the current build), hence the manifest path.
    cmd!(
        sh,
        "cargo test --manifest-path crates/spark-compat-itest/Cargo.toml --no-fail-fast"
    )
    .run()?;
    Ok(())
}

/// What building the state snapshot runs: the operators and the daemon.
const SNAPSHOT_IMAGES: &[&str] = &[
    itest_images::SPARK_SO,
    itest_images::MIGRATIONS,
    itest_images::SSPD,
];

fn itest_images_cmd(images: &[String]) -> Result<()> {
    let named: Vec<&str> = images.iter().map(String::as_str).collect();
    let images = if named.is_empty() {
        &itest_images::ALL[..]
    } else {
        &named
    };
    prepare_itest_images(images, Output::All)
}

/// What a docker command shows of its output.
#[derive(Clone, Copy)]
enum Output {
    All,
    /// Only a failing command's output, for a caller that compiles meanwhile.
    Failures,
}

fn run_docker(cmd: xshell::Cmd<'_>, output: Output) -> Result<()> {
    if let Output::All = output {
        cmd.run()?;
        return Ok(());
    }
    let shown = cmd.to_string();
    let result = cmd.quiet().ignore_status().output()?;
    if !result.status.success() {
        eprint!(
            "{}{}",
            String::from_utf8_lossy(&result.stdout),
            String::from_utf8_lossy(&result.stderr)
        );
        bail!("`{shown}` failed with {}", result.status);
    }
    Ok(())
}

/// Fails unless the docker daemon answers.
fn require_docker(sh: &Shell) -> Result<()> {
    cmd!(sh, "docker info")
        .quiet()
        .ignore_stdout()
        .run()
        .with_context(
            || "docker is required for integration tests; please install and start Docker Desktop",
        )?;
    Ok(())
}

fn is_operator_image(image: &str) -> bool {
    image == itest_images::SPARK_SO || image == itest_images::MIGRATIONS
}

/// Pulls the base images and builds `images` where they are missing.
fn prepare_itest_images(images: &[&str], output: Output) -> Result<()> {
    let sh = Shell::new()?;
    require_docker(&sh)?;

    // testcontainers pulls these on demand; pulling them first only warms the
    // cache, so a failure is not fatal.
    for base in [
        format!("{POSTGRES_IMAGE}:{POSTGRES_VERSION}"),
        format!("{BITCOIND_IMAGE}:{BITCOIND_VERSION}"),
    ] {
        if let Err(e) = run_docker(cmd!(sh, "docker image pull {base}"), output) {
            println!(
                "Failed to pull {base}, continuing anyway, it might exist locally already: {e}"
            );
        }
    }

    let docker_dir = itest_images::docker_dir();
    for image in images {
        let reference = itest_images::reference(image)?;
        if cmd!(sh, "docker image inspect {reference}")
            .quiet()
            .ignore_stdout()
            .ignore_stderr()
            .run()
            .is_ok()
        {
            if let Output::All = output {
                println!("Image {reference} is already built.");
            }
            continue;
        }
        // sspd builds from the working tree, with the repository root as context.
        let (dockerfile, context) = match *image {
            itest_images::SPARK_SO => ("spark-so-private.dockerfile", docker_dir.clone()),
            itest_images::MIGRATIONS => ("migrations-private.dockerfile", docker_dir.clone()),
            itest_images::LDK_SERVER => ("ldk-server.dockerfile", docker_dir.clone()),
            itest_images::SSPD => ("sspd.dockerfile", PathBuf::from(".")),
            other => bail!("no build for itest image {other}"),
        };
        let dockerfile = docker_dir.join(dockerfile);
        println!("Building {reference}");
        let built = run_docker(
            cmd!(sh, "docker build -t {reference} -f {dockerfile} {context}"),
            output,
        );
        if is_operator_image(image) {
            built.context(
                "the operator images start from ghcr.io/breez/spark-operator, which is private. \
                 Build it locally with `breez/publish-image.sh --local` from \
                 github.com/breez/spark-breez at the commit spark-so-private.dockerfile pins, \
                 or `docker login ghcr.io` to pull it",
            )?;
        } else {
            built?;
        }
    }

    Ok(())
}

/// Builds the images a cluster starts from, when the snapshot on disk is current.
/// A stale or missing one is for `ensure_itest_state` to capture again, and the
/// readiness test after the capture builds these.
fn build_snapshot_images() -> Result<()> {
    if itest_snapshot::check().is_ok() {
        itest_snapshot::build_database_image()?;
        itest_snapshot::build_chain_image()?;
    }
    Ok(())
}

fn flutter_check_cmd() -> Result<()> {
    let workspace_root = std::env::current_dir()?;
    let flutter_dir = workspace_root.join("packages/flutter");

    println!("Checking Flutter package...");

    println!("Running Flutter codegen...");
    let status = Command::new("just")
        .arg("codegen")
        .current_dir(&flutter_dir)
        .status()
        .with_context(|| "failed to run `just codegen`. Make sure just is installed: cargo install just (or brew install just)")?;
    if !status.success() {
        bail!("Flutter check failed: just codegen failed");
    }

    // The package's build hook builds the host libraries for the tests.
    println!("Running Flutter tests...");
    let status = Command::new("flutter")
        .arg("test")
        .current_dir(&flutter_dir)
        .status()
        .with_context(
            || "failed to run `flutter test`. Make sure Flutter 3.38 or later is installed",
        )?;
    if !status.success() {
        bail!("Flutter check failed: flutter test failed");
    }

    println!("Flutter check completed successfully");
    Ok(())
}

#[cfg(test)]
mod itest_suite_tests {
    use super::listed_suites;

    #[test]
    fn no_suite_is_listed_twice() {
        let listed = listed_suites().unwrap();
        let mut names: Vec<&str> = listed.iter().map(|suite| suite.name.as_str()).collect();
        names.sort_unstable();
        let mut distinct = names.clone();
        distinct.dedup();
        assert_eq!(distinct, names, "a suite is listed twice");
    }

    /// A spark-itest suite runs only when it is listed, so a new one that is not
    /// would never run. The snapshot capture is run on its own.
    #[test]
    fn every_spark_itest_suite_is_listed() {
        let listed = listed_suites().unwrap();
        let listed: Vec<&str> = listed.iter().map(|suite| suite.name.as_str()).collect();
        let tests = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../spark-itest/tests");
        for entry in std::fs::read_dir(tests).unwrap() {
            let path = entry.unwrap().path();
            if path.extension().is_none_or(|extension| extension != "rs") {
                continue;
            }
            let name = path.file_stem().unwrap().to_str().unwrap();
            assert!(
                name == super::SNAPSHOT_SUITE || listed.contains(&name),
                "{name} is in no suite list, so it never runs"
            );
        }
    }
}
