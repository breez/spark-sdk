# Itest operator and local regtest

## Itest Operator

The itests and `regtest/local` run Lightspark's current operator, whose code is not public, from the private image `ghcr.io/breez/spark-operator`. It is built from Breez's private mirror, github.com/breez/spark-breez (see its `breez/README.md`), and `crates/spark-itest/docker/spark-so-private.dockerfile` and `migrations-private.dockerfile` pin it by mirror commit. Building from Lightspark's public code instead, for when they update their public repository again, is in git history.

Never put the private code or an image built from it anywhere public. That includes CI caches and artifacts, which forks can read: CI builds the operator images in every job instead of caching them, and encrypts the itest state snapshot, whose operator dumps hold the private migrations, with the `ITEST_SNAPSHOT_KEY` secret. The snapshot's database image holds those dumps restored, so xtask builds it in every job too, and CI never caches it.

## Local Regtest Environment

`regtest/local/` runs the services the local itests use as a standing
environment, for development on this repository: `docker compose up` (also
`make local-env-up`) and, natively, `nix run .#local-env`. Both take the scripts
in `regtest/local/scripts/`, so a change there reaches both. It is documented in
`regtest/local/README.md`.

Keep both setups in step when changing:

- **A dockerfile pin** (`ARG VERSION` in `crates/spark-itest/docker/spark-so-private.dockerfile`
  or `ldk-server.dockerfile`). The flake reads the pin itself, but the
  `vendorHash` and `cargoHash` in `regtest/local/nix/packages.nix` move with it:
  build the package, then copy the hash the failure prints.
- **`DATA_SYNC_VERSION` in `regtest/local/.env`.** Docker builds the commit it
  names, and `packages.nix` reads it from the same line; its `vendorHash` moves
  with it.
- **A git dependency in `Cargo.lock`**. `outputHashes` in `packages.nix` names
  every git source the workspace resolves; a new or moved one needs its hash.
- **sspd's flags, the SSP's pool shape, or a service's configuration.** They are
  written twice, in `regtest/local/docker-compose.yml` and in
  `regtest/local/nix/local-env.nix`.
- **A knob in `crates/spark-itest/docker/so.config.yaml`.** Each setup edits its
  own copy: docker in `crates/spark-itest/docker/entrypoint.sh`, nix in
  `regtest/local/nix/operator.sh`.
- **A published port or another setting.** Every one is an environment variable
  with a default. Add new ones to both setups, and to the settings table in
  `regtest/local/README.md`.

Both still load:

```bash
docker compose -f regtest/local/docker-compose.yml config --quiet
nix build .#local-env
```
