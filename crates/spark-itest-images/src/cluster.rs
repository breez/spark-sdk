//! What a local cluster consists of, as far as its state snapshot records it.

pub const NUM_OPERATORS: usize = 3;
/// The signing threshold.
pub const MIN_SIGNERS: usize = 2;

pub const POSTGRES_IMAGE: &str = "postgres";
/// The operators' migrations need 13 or later.
pub const POSTGRES_VERSION: &str = "16-alpine";

// Official Bitcoin Core image from Docker Hub (pulled by testcontainers, warmed
// by `cargo xtask itest`). Pinned to 31.0, which supports the `submitpackage`
// 1p1c relay and TRUC/v3 policy the unilateral exit packages rely on. Its
// entrypoint prepends `bitcoind` to the `-`-prefixed args the fixture passes,
// appends `-datadir=$BITCOIN_DATA`, and runs it as the `bitcoin` user.
pub const BITCOIND_IMAGE: &str = "bitcoin/bitcoin";
pub const BITCOIND_VERSION: &str = "31.0";

pub const SSPD_DATABASE: &str = "sspd";

pub fn operator_database(index: usize) -> String {
    format!("operator_{index}")
}

pub const LEAVES_PER_DENOMINATION: u32 = 8;

pub const MAX_DENOMINATION_POWER: u32 = 16;

/// Fixed because the state snapshot's leaf pool is stored against the identity
/// this seed derives.
pub const SSPD_WALLET_SEED_HEX: &str =
    "0505050505050505050505050505050505050505050505050505050505050505";
