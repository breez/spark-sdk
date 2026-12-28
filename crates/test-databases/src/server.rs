use std::os::unix::process::CommandExt;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Duration;

use testcontainers::core::IntoContainerPort;
use testcontainers::runners::AsyncRunner;
use testcontainers::{ContainerAsync, ContainerRequest, Image, ImageExt};
use tokio::sync::{OnceCell, oneshot};
use uuid::Uuid;

use crate::BoxError;

/// Docker Desktop on macOS gives a container a host port without checking what the
/// host listens on. Now and then a container gets no port, or the port leads to
/// another program.
const ATTEMPTS: u32 = 3;

/// The database clients wait forever for a program that accepts the connection and
/// never answers.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);

/// A database server in a container, which starts once and serves the whole process.
pub struct Server {
    /// The server's port on the host, or why there is none. Every test that needs the
    /// server fails with that text: `cargo xtask test --no-docker` looks for it.
    port: OnceCell<Result<u16, String>>,
    databases: AtomicU32,
}

impl Server {
    pub const fn new() -> Self {
        Self {
            port: OnceCell::const_new(),
            databases: AtomicU32::new(0),
        }
    }

    /// The server's port on the host. The first call starts the server, and `connect`
    /// tells whether a host port leads to it.
    pub async fn port<I: Image + 'static>(
        &self,
        port: u16,
        request: impl Fn() -> ContainerRequest<I> + Send + 'static,
        connect: impl AsyncFn(u16) -> Result<(), BoxError> + Send + 'static,
    ) -> u16 {
        self.port
            .get_or_init(|| start(port, request, connect))
            .await
            .clone()
            .unwrap_or_else(|e| panic!("no database server for the tests: {e}"))
    }

    /// A name that no other database on this server has.
    pub fn database_name(&self) -> String {
        format!("test_{}", self.databases.fetch_add(1, Ordering::Relaxed))
    }
}

/// Starts the container on a thread that keeps it, and the runtime its Docker client
/// runs on, until the process ends. The runtime of the test that got here first ends
/// with that test.
#[expect(
    clippy::disallowed_methods,
    reason = "a thread that outlives every test's runtime, in a crate no WASM build has"
)]
async fn start<I: Image + 'static>(
    port: u16,
    request: impl Fn() -> ContainerRequest<I> + Send + 'static,
    connect: impl AsyncFn(u16) -> Result<(), BoxError> + Send + 'static,
) -> Result<u16, String> {
    let (started, result) = oneshot::channel();
    std::thread::spawn(move || {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("a runtime for the database server");
        runtime.block_on(async {
            let mut attempts = 1;
            let server = loop {
                match try_start(port, request(), &connect).await {
                    Err(_) if attempts < ATTEMPTS => attempts += 1,
                    server => break server,
                }
            };
            match server {
                Ok((_container, _remover, host_port)) => {
                    let _ = started.send(Ok(host_port));
                    std::future::pending::<()>().await;
                }
                Err(e) => {
                    let _ = started.send(Err(format!("{e:?}")));
                }
            }
        });
    });
    result
        .await
        .unwrap_or_else(|_| Err("the thread that starts it panicked".to_string()))
}

async fn try_start<I: Image>(
    port: u16,
    request: ContainerRequest<I>,
    connect: &impl AsyncFn(u16) -> Result<(), BoxError>,
) -> Result<(ContainerAsync<I>, Option<Child>, u16), BoxError> {
    let name = format!("test-database-{}", Uuid::new_v4());
    let remover = remove_at_exit(&name)?;
    let container = request.with_container_name(&name).start().await?;
    let host_port = container.get_host_port_ipv4(port.tcp()).await?;
    tokio::time::timeout(CONNECT_TIMEOUT, connect(host_port))
        .await
        .map_err(|_| format!("no database answered on host port {host_port}"))??;
    let seen = Command::new("docker")
        .args(["container", "inspect", &name])
        .output()
        .map_err(|e| {
            format!("cannot run `docker`, which removes the container after the tests: {e}")
        })?;
    if !seen.status.success() {
        return Err(format!(
            "the docker command does not see the container it has to remove after the tests. \
             Set DOCKER_HOST to the Docker that `docker` uses. {}",
            String::from_utf8_lossy(&seen.stderr)
        )
        .into());
    }
    Ok((container, remover, host_port))
}

/// Starts a process that removes the container when this one ends, however it ends:
/// it waits for the end of its input, which this process holds open. Rust drops no
/// static or detached thread, and a signal skips even an exit handler.
fn remove_at_exit(container: &str) -> Result<Option<Child>, BoxError> {
    if std::env::var("TESTCONTAINERS_COMMAND").is_ok_and(|command| command == "keep") {
        return Ok(None);
    }
    let remover = Command::new("sh")
        .args(["-c", "cat; docker rm --force --volumes \"$0\"", container])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        // A Ctrl-C in the terminal goes to this process's group.
        .process_group(0)
        .spawn()?;
    Ok(Some(remover))
}
