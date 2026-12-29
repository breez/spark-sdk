default: check

build:
	cargo xtask build

build-wasm:
	cargo xtask build --target wasm32-unknown-unknown

# This adds a make command to install a target, e.g. `make install-target-wasm32-unknown-unknown`
install-target-%:
	$(CLANG_PREFIX) rustup target add $*

build-target-%: install-target-%
	cargo xtask build --target $*

build-release:
	cargo xtask build --release

check: check-static clippy-check wasm-js-lint wasm-js-test test flutter-check

# Every check that runs no tests and needs no Flutter, including three that CI
# runs as jobs of their own. Run it before pushing.
check-static: check-rules deps-check docs-lint fmt-check workflow-scripts-test passkey-core-check rn-post-ubrn-check

# The tests of the Python scripts the GitHub workflows run. They need PyYAML.
workflow-scripts-test:
	python3 -m unittest discover -s .github/scripts/tests

# The copies of CredentialManagerPrfCore match the canonical file.
passkey-core-check:
	cargo xtask sync-passkey-core --check

# The generated React Native files hold the edits post-ubrn.js re-applies.
rn-post-ubrn-check:
	cd packages/react-native && node ./scripts/post-ubrn.js --check

check-rules:
	cargo xtask check-rules

# The tools deps-check and docs-lint run, at the versions CI runs. A missing or
# different version is installed with cargo on first use.
CARGO_MACHETE_VERSION := 0.9.1
CARGO_DENY_VERSION := 0.22.3
TYPOS_VERSION := 1.53.0
LYCHEE_VERSION := 0.24.2
MARKDOWNLINT_VERSION := 0.18.1

# $(1) crate, $(2) binary, $(3) version
define cargo-tool
	@$(2) --version 2>/dev/null | grep -qw '$(3)' || cargo install $(1) --version $(3) --locked
endef

deps-tools:
	$(call cargo-tool,cargo-machete,cargo-machete,$(CARGO_MACHETE_VERSION))
	$(call cargo-tool,cargo-deny,cargo-deny,$(CARGO_DENY_VERSION))

docs-tools:
	$(call cargo-tool,typos-cli,typos,$(TYPOS_VERSION))
	$(call cargo-tool,lychee,lychee,$(LYCHEE_VERSION))

deps-check: deps-tools
	cargo metadata --locked --format-version 1 > /dev/null
	cargo machete
	cargo deny check sources

# markdownlint runs through npx, so it needs Node.
docs-lint: docs-tools
	typos
	npx --yes markdownlint-cli2@$(MARKDOWNLINT_VERSION)
	lychee --no-progress --root-dir "$(CURDIR)/docs/breez-sdk/src" 'docs/**/*.md' '*.md'

clippy-fix: cargo-clippy-fix wasm-clippy-fix

cargo-clippy-fix:
	cargo xtask clippy --fix

wasm-clippy-fix:
	cargo xtask wasm-clippy --fix

clippy-check: cargo-clippy-check wasm-clippy-check

cargo-clippy-check:
	cargo xtask clippy

wasm-clippy-check:
	cargo xtask wasm-clippy

fix: fmt-fix clippy-fix

fmt-fix:
	cargo xtask fmt

fmt-check:
	cargo xtask fmt --check

test: cargo-test wasm-test

# NEXTEST=1 runs cargo-test and breez-itest with cargo-nextest, which runs the
# test binaries in parallel rather than one after another, as CI does.
CARGO_NEXTEST_VERSION := 0.9.152
NEXTEST_ARG = $(if $(NEXTEST),--nextest)

nextest-tool:
	$(if $(NEXTEST),$(call cargo-tool,cargo-nextest,cargo nextest,$(CARGO_NEXTEST_VERSION)))

cargo-test: nextest-tool
	cargo xtask test $(NEXTEST_ARG)

# Mutates the functions changed since MUTANTS_BASE, committed or not, in the files
# `.cargo/mutants.toml` lists, and lists the mutants no unit test catches. Only files
# git tracks count, so `git add` a new file first. It works on a copy of the tree,
# which each run builds from scratch.
CARGO_MUTANTS_VERSION := 27.1.0
MUTANTS_BASE ?= origin/main

mutants-tool:
	$(call cargo-tool,cargo-mutants,cargo mutants,$(CARGO_MUTANTS_VERSION))

mutants: mutants-tool
	mkdir -p target
	base=$$(git merge-base $(MUTANTS_BASE) HEAD) && \
	git diff --no-ext-diff --no-color --src-prefix=a/ --dst-prefix=b/ "$$base" > target/mutants.diff
	cargo mutants --in-diff target/mutants.diff

wasm-test: wasm-test-browser wasm-test-node wasm-test-mysql-timezone wasm-test-js-ssl-mode

wasm-test-browser:
	cargo xtask wasm-test

wasm-test-node:
	cargo xtask wasm-test --node

# Regression test for the JS mysql-{token,tree}-store TZ-handling bug. Runs
# the spent-marker / spent-leaf scenarios under several host TZs (positive
# and negative offsets) so the bug surfaces on any CI runner regardless of
# system clock. Depends on wasm-test-node for the upstream `npm install` of
# mysql-storage / mysql-{token,tree}-store deps that these tests reuse.
wasm-test-mysql-timezone: wasm-test-node
	cd crates/breez-sdk/wasm/js/mysql-token-store && npm test
	cd crates/breez-sdk/wasm/js/mysql-tree-store && npm test

# Unit tests for the JS storage TLS translation: `ssl-mode` in createMysqlPool
# and `sslmode` in createPostgresPool. Pure unit tests: they need `npm install`
# in the package dirs, but no database.
wasm-test-js-ssl-mode:
	cd crates/breez-sdk/wasm/js/mysql-storage && npm install && npm test
	cd crates/breez-sdk/wasm/js/postgres-storage && npm install && npm test

wasm-js-lint:
	cd crates/breez-sdk/wasm/js && npm ci && ESLINT_USE_FLAT_CONFIG=false npm run lint

# Tests of the JS stores that need no database or npm install, such as the leaf
# selection each tree store carries.
wasm-js-test:
	cd crates/breez-sdk/wasm/js && node --test tests/*.test.cjs

# tsc type-checks the packed npm package under Node and browser project
# settings, on TypeScript 5, 6 and 7, with skipLibCheck off. Run
# `cargo xtask package wasm::all` first to build the package.
wasm-typecheck:
	cd crates/breez-sdk/wasm/typecheck && rm -rf node_modules \
		&& npm install --no-package-lock --ignore-scripts --no-audit --no-fund \
		&& for ts in typescript typescript6 typescript7; do \
			for config in tsconfig.*.json; do \
				echo "$$ts $$config" && node node_modules/$$ts/bin/tsc -p $$config || exit 1; \
			done; \
		done

flutter-check:
	cargo xtask flutter-check

# SHARD=<name> runs one part of the suites, as CI does (see breez-itest/local-suites.txt
# and spark-itest/suites.txt).
ITEST_SHARD_ARG = $(if $(SHARD),--shard $(SHARD))

itest:
	cargo xtask itest $(ITEST_SHARD_ARG)

# Only spark-itest's suites read the backend switch, so these run its shard alone.
spark-itest-pg:
	USE_POSTGRES_BACKEND=true cargo xtask itest --shard spark

spark-itest-mysql:
	USE_MYSQL_BACKEND=true cargo xtask itest --shard spark

# The spark-itest suites that reach the deployed regtest, which needs no cluster.
deployed-itest:
	cargo xtask deployed-itest

deployed-itest-pg:
	USE_POSTGRES_BACKEND=true cargo xtask deployed-itest

deployed-itest-mysql:
	USE_MYSQL_BACKEND=true cargo xtask deployed-itest

# Build the images a local cluster runs, skipping those already present. `make itest`
# also builds the two that hold the state snapshot.
itest-images:
	cargo xtask itest-images

# Rebuild the state snapshot local operator clusters restore from
# (crates/spark-itest/state-snapshot/).
capture-itest-state:
	cargo xtask capture-itest-state

# Cross-version signer compatibility tests: links the previous SDK release
# (git tag pinned in spark-compat-itest's Cargo.toml) next to the current
# build and continues flows across versions. Requires Docker.
compat-itest:
	cargo xtask compat-itest

# Behavioral scenarios driven through the Rust CLI REPL against the remote
# regtest network (see crates/breez-sdk/cli/tests/scenarios/README.md).
# Soft-skips without FAUCET_USERNAME/FAUCET_PASSWORD; lnurl scenarios also
# need Docker. Two threads to bound faucet pressure.
cli-itest:
	cargo xtask test --package cli --test scenarios -- --include-ignored --test-threads=2

# WASM binding e2e tests: the shared CLI scenarios driven through the wasm
# CLI port, plus an npm-API smoke suite. Builds the local npm package first,
# with the web target, which holds the passkey-prf-provider sub-export.
# Same gating as cli-itest. Requires Node 22 or later. Test files run one at a time:
# parallel files would race on the faucet and the lnurl image build.
wasm-itest:
	$(MAKE) -C crates/breez-sdk/bindings/examples/cli/langs/wasm setup
	$(MAKE) -C packages/wasm build-web
	cd packages/wasm/itest && npm install && npm test

# Swift binding e2e tests: the shared CLI scenarios driven through the swift
# CLI port (macOS only). Same gating as cli-itest; the lnurl scenario skips
# where docker is unavailable (macOS CI runners).
swift-itest:
	$(MAKE) -C crates/breez-sdk/bindings/examples/cli/langs/swift setup build
	SCENARIO_CLI="$(CURDIR)/crates/breez-sdk/bindings/examples/cli/langs/swift/.build/debug/breez-cli" \
		cargo xtask test --package cli --test scenarios -- --include-ignored --test-threads=2

# Kotlin binding e2e tests: the shared CLI scenarios driven through the
# kotlin-multiplatform CLI port's JVM target, which shares the generated
# uniffi binding surface with Android. Same gating as cli-itest.
kotlin-itest:
	$(MAKE) -C crates/breez-sdk/bindings/examples/cli/langs/kotlin-multiplatform setup
	cd crates/breez-sdk/bindings/examples/cli/langs/kotlin-multiplatform && ./gradlew jar -q --console=plain
	SCENARIO_CLI="java -jar $(CURDIR)/crates/breez-sdk/bindings/examples/cli/langs/kotlin-multiplatform/build/libs/breez-sdk-spark-cli-1.0-SNAPSHOT.jar" \
		cargo xtask test --package cli --test scenarios -- --include-ignored --test-threads=2

# Flutter binding e2e tests: the shared CLI scenarios driven through the Dart
# CLI port, run with `dart run` (the port uses dart:mirrors, so it stays on the
# JIT). Setup builds the native library through the package's build hook. Same
# gating as cli-itest. Needs Flutter 3.38 or later.
flutter-itest:
	$(MAKE) -C crates/breez-sdk/bindings/examples/cli/langs/flutter setup
	SCENARIO_CLI="dart run $(CURDIR)/crates/breez-sdk/bindings/examples/cli/langs/flutter/bin/breez_cli.dart" \
		cargo xtask test --package cli --test scenarios -- --include-ignored --test-threads=2

breez-itest: nextest-tool
	cargo xtask test $(NEXTEST_ARG) --package breez-sdk-itest -- --test-threads=8

breez-itest-pg-tree-store:
	USE_POSTGRES_TREE_STORE=true cargo xtask test --package breez-sdk-itest -- --test-threads=8

breez-itest-mysql-tree-store:
	USE_MYSQL_TREE_STORE=true cargo xtask test --package breez-sdk-itest -- --test-threads=8

# Mainnet conversion tests (token_conversion + stable_balance). Selects only
# those test binaries and runs single-threaded, since they share the one
# env-funded test wallet. They skip automatically unless MAINNET_TEST_MNEMONIC
# and BREEZ_API_KEY are set, so this is a no-op without those secrets.
breez-itest-mainnet:
	cargo xtask test --package breez-sdk-itest --test mainnet_token_conversion -- --test-threads=1
	cargo xtask test --package breez-sdk-itest --test mainnet_stable_balance -- --test-threads=1
	cargo xtask test --package breez-sdk-itest --test mainnet_server_mode_conversion -- --test-threads=1
	cargo xtask test --package breez-sdk-itest --test mainnet_cross_chain -- --test-threads=1

# Mainnet teardown: drains the deterministic Bob wallet back to the test account,
# converting tokens to sats. Run last (e.g. as an always() CI step) so funds are
# recovered even when the conversion tests fail. No-op without the secrets above.
breez-itest-mainnet-teardown:
	cargo xtask test --package breez-sdk-itest --test mainnet_teardown -- --test-threads=1

open-core-rustdocs:
	cd crates/breez-sdk/core && cargo doc --no-deps --open

update-lockfiles:
	./scripts/update-lock-files.sh

# A Spark regtest environment of your own, in docker (regtest/local/).
# `docker compose -f regtest/local/docker-compose.yml up` runs it in the
# foreground; these targets run it in the background.
LOCAL_ENV = docker compose -f regtest/local/docker-compose.yml

# `up` returns only once the operators hold their keyshares, so the service
# that reports readiness starts first and its progress shows while `up` waits.
# Its exit code is this target's. `--wait` is not used: it fails when any
# container exits, which that service does.
local-env-up:
	$(LOCAL_ENV) up --no-start --build --scale ready=0
	@reporter=$$($(LOCAL_ENV) --progress quiet run --detach --no-deps \
		-e SPARK_CONFIG_PATH=$(CURDIR)/regtest/local/data/spark-config.json ready) || exit 1; \
	trap 'docker rm --force $$reporter >/dev/null 2>&1' EXIT INT TERM; \
	docker logs --follow $$reporter & \
	$(LOCAL_ENV) --progress quiet up --detach --scale ready=0 || exit 1; \
	code=$$(docker wait $$reporter); wait; exit $$code

local-env-down:
	$(LOCAL_ENV) down

# Deletes the chain and every wallet's funds with it.
local-env-reset:
	$(LOCAL_ENV) down --volumes
	$(LOCAL_ENV) run --rm --no-deps -T --entrypoint sh init -c 'rm -rf /out/*'

local-env-logs:
	$(LOCAL_ENV) logs --follow

# make local-env-fund ADDRESS=bcrt1... AMOUNT_SATS=100000
local-env-fund:
	$(LOCAL_ENV) exec -T miner /scripts/fund.sh $(ADDRESS) $(AMOUNT_SATS)

# make local-env-mine BLOCKS=6
local-env-mine:
	$(LOCAL_ENV) exec -T miner /scripts/mine.sh $(BLOCKS)

# make local-env-block-interval SECONDS=0 leaves mining to local-env-mine, until
# the environment restarts.
local-env-block-interval:
	$(LOCAL_ENV) exec -T miner /scripts/block-interval.sh $(SECONDS)
