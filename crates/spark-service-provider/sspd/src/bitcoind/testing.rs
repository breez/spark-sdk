use std::sync::Arc;

use bitcoin::consensus::encode::deserialize_hex;
use bitcoin::{Address, Block, Transaction};
use serde_json::json;
use testcontainers::core::wait::LogWaitStrategy;
use testcontainers::core::{ContainerPort, WaitFor};
use testcontainers::runners::AsyncRunner;
use testcontainers::{ContainerAsync, GenericImage, ImageExt};

use super::BitcoindClient;

type BoxError = Box<dyn std::error::Error + Send + Sync>;

const IMAGE: &str = "bitcoin/bitcoin";
const VERSION: &str = "31.0";
const RPC_PORT: u16 = 18443;
const RPC_USER: &str = "sspd";
const RPC_PASSWORD: &str = "sspd";

/// Docker Desktop on macOS gives a container a host port without checking
/// what the host listens on. Now and then a container gets no port, or the
/// test reaches another program on that port.
const ATTEMPTS: u32 = 3;

/// A regtest bitcoind without a wallet, which validates what a test broadcasts.
pub(crate) struct TestBitcoind {
    pub(crate) client: Arc<BitcoindClient>,
    _container: ContainerAsync<GenericImage>,
}

impl TestBitcoind {
    pub(crate) async fn new() -> Self {
        for _ in 1..ATTEMPTS {
            match Self::start().await {
                Ok(bitcoind) => return bitcoind,
                Err(e) => eprintln!("no bitcoind for the test, trying again: {e}"),
            }
        }
        Self::start()
            .await
            .unwrap_or_else(|e| panic!("no bitcoind for the test: {e}"))
    }

    async fn start() -> Result<Self, BoxError> {
        let container = GenericImage::new(IMAGE, VERSION)
            .with_exposed_port(ContainerPort::Tcp(RPC_PORT))
            .with_wait_for(WaitFor::Log(LogWaitStrategy::stdout(
                "init message: Done loading",
            )))
            .with_cmd([
                "-regtest".to_string(),
                "-disablewallet".to_string(),
                "-rpcbind=0.0.0.0".to_string(),
                "-rpcallowip=0.0.0.0/0".to_string(),
                format!("-rpcuser={RPC_USER}"),
                format!("-rpcpassword={RPC_PASSWORD}"),
            ])
            .start()
            .await?;
        let port = container.get_host_port_ipv4(RPC_PORT).await?;
        let client = BitcoindClient::new(
            format!("http://127.0.0.1:{port}/"),
            RPC_USER.to_string(),
            RPC_PASSWORD.to_string(),
        )?;
        let _: u64 = client.call("getblockcount", json!([])).await?;
        Ok(Self {
            client: Arc::new(client),
            _container: container,
        })
    }

    /// Mines `count` blocks whose coinbases pay `address`, and returns the coinbases.
    pub(crate) async fn mine_to(
        &self,
        count: u64,
        address: &Address,
    ) -> Result<Vec<Transaction>, BoxError> {
        let hashes: Vec<String> = self
            .client
            .call("generatetoaddress", json!([count, address.to_string()]))
            .await?;
        let mut coinbases = Vec::with_capacity(hashes.len());
        for hash in hashes {
            let hex: String = self.client.call("getblock", json!([hash, 0])).await?;
            let block: Block = deserialize_hex(&hex)?;
            coinbases.extend(block.txdata.into_iter().next());
        }
        Ok(coinbases)
    }
}
