//! Private Unix-domain transport for changing the running proxy's provider.
use crate::{application::Application, config::PROVIDERS, private_state::private_open};
use anyhow::{Context, Result, bail, ensure};
use std::{
    fs::{self, File, Permissions, TryLockError},
    io::ErrorKind,
    os::unix::{
        fs::{FileTypeExt, PermissionsExt},
        net::{SocketAddr, UnixListener as StdUnixListener},
    },
    path::{Path, PathBuf},
    time::Duration,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{UnixListener, UnixStream},
    time::timeout,
};

const SOCKET: &str = "proxy.sock";
const MAX_COMMAND_BYTES: u64 = 16;
const TIMEOUT: Duration = Duration::from_secs(2);

struct SocketPath {
    path: PathBuf,
    _lock: File,
}

impl Drop for SocketPath {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

pub(crate) struct Control {
    listener: UnixListener,
    _socket_path: SocketPath,
}

impl Control {
    pub async fn bind(directory: PathBuf) -> Result<Option<Self>> {
        let path = directory.join(SOCKET);
        if SocketAddr::from_pathname(&path).is_err() {
            tracing::warn!(event = "proxy_control_path_too_long");
            return Ok(None);
        }
        let (listener, socket_path) = tokio::task::spawn_blocking(move || {
            let lock = private_open(&directory.join("proxy.lock"))?;
            match lock.try_lock() {
                Ok(()) => {}
                Err(TryLockError::WouldBlock) => bail!("Another proxy serves this state directory"),
                Err(TryLockError::Error(error)) => return Err(error.into()),
            }

            match fs::symlink_metadata(&path) {
                Ok(metadata) if metadata.file_type().is_socket() => fs::remove_file(&path)?,
                Ok(_) => bail!("Proxy control path is occupied by a non-socket file"),
                Err(error) if error.kind() == ErrorKind::NotFound => {}
                Err(error) => return Err(error.into()),
            }

            let listener =
                StdUnixListener::bind(&path).context("Cannot bind proxy control socket")?;
            let socket_path = SocketPath { path, _lock: lock };
            fs::set_permissions(&socket_path.path, Permissions::from_mode(0o600))?;
            listener.set_nonblocking(true)?;
            Ok((listener, socket_path))
        })
        .await??;
        Ok(Some(Self {
            listener: UnixListener::from_std(listener)?,
            _socket_path: socket_path,
        }))
    }

    pub async fn serve(&self, application: Application) -> Result<()> {
        loop {
            let (mut stream, _) = self.listener.accept().await?;
            let _ = timeout(TIMEOUT, async {
                stream.write_u8(1).await?;
                let mut bytes = Vec::with_capacity(MAX_COMMAND_BYTES as usize);
                (&mut stream)
                    .take(MAX_COMMAND_BYTES)
                    .read_to_end(&mut bytes)
                    .await?;
                let selected = std::str::from_utf8(&bytes)
                    .ok()
                    .filter(|provider| PROVIDERS.contains(provider))
                    .is_some_and(|provider| application.select_provider(provider).is_ok());
                stream.write_all(&[u8::from(selected)]).await
            })
            .await;
        }
    }

    pub async fn close(self) -> Result<()> {
        tokio::task::spawn_blocking(move || drop(self)).await?;
        Ok(())
    }
}

pub(crate) async fn select_provider(directory: &Path, provider: &str) -> Result<()> {
    ensure!(
        PROVIDERS.contains(&provider),
        "Unknown provider '{provider}'"
    );
    let path = directory.join(SOCKET);
    SocketAddr::from_pathname(&path)
        .context("State path is too long for live provider switching")?;
    let mut stream = timeout(TIMEOUT * 2, async {
        let mut stream = UnixStream::connect(path)
            .await
            .context("Cannot reach a running proxy for this state directory")?;
        ensure!(
            stream.read_u8().await? == 1,
            "Running proxy control socket is unavailable"
        );
        Ok::<_, anyhow::Error>(stream)
    })
    .await
    .context("Timed out connecting to the running proxy")??;
    timeout(TIMEOUT, async {
        stream.write_all(provider.as_bytes()).await?;
        stream.shutdown().await?;
        ensure!(
            stream.read_u8().await? == 1,
            "Running proxy rejected provider '{provider}'"
        );
        Ok(())
    })
    .await
    .context("Timed out waiting for provider acknowledgment; check the running proxy's health")?
}
