//! What a test runs against: the deployed regtest, or a stack of its own.
//!
//! A test takes one [`Environment`] and creates every wallet it needs from it, so
//! the wallets of a test share operators, an SSP and a faucet, whichever the build
//! runs against.

use std::str::FromStr;
use std::sync::Arc;

use anyhow::{Context, Result, bail};
use bitcoin::{Transaction, Txid};
use breez_sdk_spark::{
    BitcoinChainService, Config, LeafOptimizationConfig, MaxFee, MaxOnchainFee, Network,
    default_config, default_server_config,
};
use rstest::fixture;
use spark_itest::mempool::MempoolClient;
use tempfile::TempDir;

use crate::SdkInstance;
use crate::faucet::{FaucetConfig, RegtestFaucet};
use crate::fixtures::{lnurl::LnurlFixture, random_mnemonic, stable_balance_config};
use crate::helpers::regtest::{
    build_sdk_with_custom_config, build_sdk_with_dir, build_sdk_with_dir_and_chain_service,
    build_sdk_with_external_signer, default_regtest_chain_service, selects_sqlite_backend,
};
use crate::local_sdk::{BlockHold, LocalIdentity, LocalStack};

/// What a test needs its environment to run besides the operators, the daemon
/// and bitcoind. Each one costs time to start, so a test asks for what it uses.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Needs {
    /// The lightning node the SSP pays through, for a test that pays or receives
    /// over lightning.
    Lightning,
}

/// The environment this build's tests run against, running what `needs` names.
/// A test asks for more with `#[with(&[Needs::Lightning])]` on the argument.
#[fixture]
pub async fn env(#[default(&[])] needs: &'static [Needs]) -> Result<Environment> {
    Environment::new(needs).await
}

pub enum Environment {
    /// The shared regtest the SDK is released against.
    Deployed,
    /// This test's own operators, sspd and bitcoind.
    Local(Box<LocalStack>),
}

impl Environment {
    /// The environment this build runs against: a local stack running what
    /// `needs` names under `local-itest`, the deployed regtest otherwise, which
    /// runs everything already.
    pub async fn new(needs: &[Needs]) -> Result<Self> {
        #[cfg(feature = "local-itest")]
        {
            Ok(Self::Local(Box::new(LocalStack::start(needs).await?)))
        }
        #[cfg(not(feature = "local-itest"))]
        {
            let _ = needs;
            Ok(Self::Deployed)
        }
    }

    /// This test's local stack, for a test that reads what only a local SSP shows.
    /// Panics on the deployed environment, which such a test cannot run against.
    pub fn local(&self) -> &LocalStack {
        match self {
            Environment::Local(stack) => stack,
            Environment::Deployed => {
                panic!("this test needs a local stack; it runs under the local-itest feature")
            }
        }
    }

    /// Stops a local stack's background mining until the hold is dropped. The
    /// deployed regtest mines on its own, so there it returns `None`.
    pub async fn hold_blocks(&self) -> Option<BlockHold> {
        match self {
            Environment::Deployed => None,
            Environment::Local(stack) => Some(stack.hold_blocks().await),
        }
    }

    /// The faucet that funds this environment's wallets.
    pub fn faucet(&self) -> Result<RegtestFaucet> {
        RegtestFaucet::with_config(self.faucet_config())
    }

    fn faucet_config(&self) -> FaucetConfig {
        match self {
            Environment::Deployed => FaucetConfig::default(),
            Environment::Local(stack) => {
                FaucetConfig::for_local_stack(&stack.ssp_base_url(), Arc::clone(stack.fixtures()))
            }
        }
    }

    /// The transaction `txid`, as this environment's chain has it.
    pub async fn transaction(&self, txid: &str) -> Result<Transaction> {
        match self {
            Environment::Deployed => MempoolClient::new()?.get_transaction(txid).await,
            Environment::Local(stack) => {
                stack
                    .fixtures()
                    .bitcoind
                    .get_transaction(&Txid::from_str(txid)?)
                    .await
            }
        }
    }

    /// A wallet with a fresh identity and temporary storage.
    pub async fn create_wallet(&self) -> Result<SdkInstance> {
        match self {
            Environment::Deployed => {
                let dir = tempfile::Builder::new()
                    .prefix("breez-sdk-wallet")
                    .tempdir()?;
                let path = dir.path().to_string_lossy().to_string();
                build_sdk_with_dir(path, rand::random(), Some(dir)).await
            }
            Environment::Local(stack) => {
                stack
                    .create_wallet(LocalIdentity::Seed(rand::random()), false, |_cfg| {})
                    .await
            }
        }
    }

    /// A wallet whose chain service is `wrap` applied to the one it would have
    /// had otherwise, for a test that controls what the chain service answers.
    pub async fn create_wallet_with_chain_service(
        &self,
        wrap: impl FnOnce(Arc<dyn BitcoinChainService>) -> Arc<dyn BitcoinChainService> + Send,
    ) -> Result<SdkInstance> {
        match self {
            Environment::Deployed => {
                let dir = tempfile::Builder::new()
                    .prefix("breez-sdk-wallet")
                    .tempdir()?;
                let path = dir.path().to_string_lossy().to_string();
                let chain_service = wrap(default_regtest_chain_service().await?);
                build_sdk_with_dir_and_chain_service(
                    path,
                    rand::random(),
                    Some(dir),
                    Some(chain_service),
                )
                .await
            }
            Environment::Local(stack) => {
                stack
                    .create_wallet_with_chain_service(
                        LocalIdentity::Seed(rand::random()),
                        wrap,
                        |_cfg| {},
                    )
                    .await
            }
        }
    }

    /// A wallet with `configure` applied to its config last.
    pub async fn create_wallet_with(
        &self,
        configure: impl FnOnce(&mut Config) + Send,
    ) -> Result<SdkInstance> {
        self.create_configured_wallet(rand::random(), false, configure)
            .await
    }

    /// [`Self::create_wallet_with`] for the identity `seed`, so several instances
    /// can share one wallet.
    pub async fn create_wallet_from_seed(
        &self,
        seed: [u8; 32],
        configure: impl FnOnce(&mut Config) + Send,
    ) -> Result<SdkInstance> {
        self.create_configured_wallet(seed, false, configure).await
    }

    /// Whether this environment's wallets keep their storage across a restart. A
    /// local stack's are always on SQLite.
    pub fn can_restart_wallets(&self) -> bool {
        match self {
            Environment::Deployed => selects_sqlite_backend(),
            Environment::Local(_) => true,
        }
    }

    /// Disconnects `wallet` and opens the identity `seed` again on its storage,
    /// with `configure` applied to a new config. The new wallet is seed-based with
    /// default options, whatever the original was. Fails unless
    /// [`Self::can_restart_wallets`]: other backends would start from an empty database.
    pub async fn restart_wallet(
        &self,
        wallet: SdkInstance,
        seed: [u8; 32],
        configure: impl FnOnce(&mut Config) + Send,
    ) -> Result<SdkInstance> {
        if !self.can_restart_wallets() {
            bail!("restarting a wallet needs SQLite storage: unset USE_*_TREE_STORE");
        }
        let SdkInstance { sdk, temp_dir, .. } = wallet;
        let dir = temp_dir.context("the wallet has no storage directory to restart on")?;
        sdk.disconnect().await?;
        drop(sdk);
        match self {
            Environment::Deployed => build_deployed_wallet(dir, seed, false, configure).await,
            Environment::Local(stack) => {
                stack
                    .reopen_wallet(dir, LocalIdentity::Seed(seed), configure)
                    .await
            }
        }
    }

    /// An LNURL server that issues invoices for this environment's wallets.
    pub async fn lnurl_server(&self) -> Result<LnurlFixture> {
        match self {
            Environment::Deployed => LnurlFixture::new().await,
            Environment::Local(stack) => stack.lnurl_server().await,
        }
    }

    /// A wallet that runs no background tasks, as a server deployment does.
    pub async fn create_server_wallet_with(
        &self,
        configure: impl FnOnce(&mut Config) + Send,
    ) -> Result<SdkInstance> {
        self.create_configured_wallet(rand::random(), true, configure)
            .await
    }

    /// A wallet whose keys live behind the external signer interface.
    pub async fn create_external_signer_wallet(&self) -> Result<SdkInstance> {
        match self {
            Environment::Deployed => {
                let dir = tempfile::Builder::new()
                    .prefix("breez-sdk-ext-signer")
                    .tempdir()?;
                let path = dir.path().to_string_lossy().to_string();
                build_sdk_with_external_signer(path, random_mnemonic()?, Some(dir)).await
            }
            Environment::Local(stack) => {
                stack
                    .create_wallet(
                        LocalIdentity::ExternalMnemonic(random_mnemonic()?),
                        false,
                        |_cfg| {},
                    )
                    .await
            }
        }
    }

    /// [`Self::create_wallet_with`] for a wallet that sees a deposit while it is
    /// unconfirmed, as every wallet on the deployed regtest does. Other local
    /// wallets do not: the local SSP's early-claim spread fits under their fee
    /// ceiling, so they would claim a deposit early where a deployed wallet waits
    /// for it to mature.
    pub async fn create_wallet_seeing_mempool(
        &self,
        configure: impl FnOnce(&mut Config) + Send,
    ) -> Result<SdkInstance> {
        match self {
            Environment::Deployed => self.create_wallet_with(configure).await,
            Environment::Local(stack) => {
                stack
                    .create_wallet_seeing_mempool(LocalIdentity::Seed(rand::random()), configure)
                    .await
            }
        }
    }

    /// A wallet that refuses no deposit claim fee.
    pub async fn create_wallet_without_claim_fee_ceiling(&self) -> Result<SdkInstance> {
        self.create_wallet_with(|cfg| cfg.max_deposit_claim_fee = None)
            .await
    }

    /// A wallet that refuses any deposit claim fee, so nothing claims for it.
    pub async fn create_wallet_refusing_claim_fees(&self) -> Result<SdkInstance> {
        self.create_wallet_with(|cfg| {
            cfg.max_deposit_claim_fee = Some(MaxFee {
                onchain: MaxOnchainFee::Fixed { amount: 0 },
                proportional_ppm: None,
                fixed_sats: None,
            })
        })
        .await
    }

    /// A wallet whose leaf optimization only runs when the test asks for it, with a
    /// target multiplicity high enough that the planner produces real swaps.
    pub async fn create_wallet_optimizing_on_demand(&self) -> Result<SdkInstance> {
        self.create_wallet_with(manual_optimization).await
    }

    /// [`Self::create_wallet_optimizing_on_demand`] on the server runtime.
    pub async fn create_server_wallet_optimizing_on_demand(&self) -> Result<SdkInstance> {
        self.create_server_wallet_with(manual_optimization).await
    }

    /// A wallet whose leaf set changes only through what the test does.
    pub async fn create_wallet_without_auto_optimization(&self) -> Result<SdkInstance> {
        self.create_wallet_with(|cfg| cfg.leaf_optimization_config.auto_enabled = false)
            .await
    }

    /// A wallet holding its balance in a stable token.
    pub async fn create_wallet_with_stable_balance(&self) -> Result<SdkInstance> {
        self.create_wallet_with(|cfg| cfg.stable_balance_config = Some(stable_balance_config()))
            .await
    }

    async fn create_configured_wallet(
        &self,
        seed: [u8; 32],
        server_mode: bool,
        configure: impl FnOnce(&mut Config) + Send,
    ) -> Result<SdkInstance> {
        match self {
            Environment::Deployed => {
                let dir = tempfile::Builder::new()
                    .prefix("breez-sdk-wallet")
                    .tempdir()?;
                build_deployed_wallet(dir, seed, server_mode, configure).await
            }
            Environment::Local(stack) => {
                stack
                    .create_wallet(LocalIdentity::Seed(seed), server_mode, configure)
                    .await
            }
        }
    }
}

async fn build_deployed_wallet(
    dir: TempDir,
    seed: [u8; 32],
    server_mode: bool,
    configure: impl FnOnce(&mut Config) + Send,
) -> Result<SdkInstance> {
    let path = dir.path().to_string_lossy().to_string();
    let mut config = if server_mode {
        default_server_config(Network::Regtest)
    } else {
        default_config(Network::Regtest)
    };
    config.sync_interval_secs = 5;
    config.real_time_sync_server_url = None;
    config.lnurl_domain = None;
    configure(&mut config);
    build_sdk_with_custom_config(path, seed, config, Some(dir), false).await
}

fn manual_optimization(config: &mut Config) {
    config.leaf_optimization_config = LeafOptimizationConfig {
        auto_enabled: false,
        multiplicity: 15,
    };
}
