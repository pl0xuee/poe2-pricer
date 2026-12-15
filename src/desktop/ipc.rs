//! Unix socket $XDG_RUNTIME_DIR/poe-pc.sock: newline-delimited JSON `protocol::Command` in,
//! `protocol::Reply` out. Several commands per connection are allowed; `poe-pc trigger` sends
//! one and exits.

use crate::protocol::{Command, Reply};
use std::os::unix::fs::{FileTypeExt, MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::{UnixListener, UnixStream};
use tokio::sync::{mpsc, oneshot};

/// Timeout used by `poe-pc trigger`.
pub const TRIGGER_TIMEOUT: Duration = Duration::from_secs(2);
/// Largest accepted request line (CheckText carries a whole item, a few KiB).
pub const MAX_LINE: usize = 1024 * 1024;
/// An idle connection is dropped after this long without a complete line.
const IDLE_TIMEOUT: Duration = Duration::from_secs(10);

/// A command received by the server, with the channel to answer on.
pub type Request = (Command, oneshot::Sender<Reply>);

#[derive(Debug, thiserror::Error)]
pub enum IpcError {
    /// Nothing listens on the socket (no file, or connection refused).
    #[error("poe-pc daemon is not running ({path}: {source})")]
    NotRunning {
        path: String,
        #[source]
        source: std::io::Error,
    },
    #[error("poe-pc daemon did not answer within {0:?}")]
    Timeout(Duration),
    #[error("socket error: {0}")]
    Io(#[from] std::io::Error),
    #[error("bad reply from daemon: {0}")]
    Protocol(String),
    #[error("another poe-pc daemon is already running on {0}")]
    AlreadyRunning(String),
    #[error("{0} exists and is not a socket; refusing to remove it")]
    NotASocket(String),
}

/// Default socket path: `$XDG_RUNTIME_DIR/poe-pc.sock`, or `/tmp/poe-pc-<uid>.sock` when
/// XDG_RUNTIME_DIR is unset.
pub fn socket_path() -> PathBuf {
    match std::env::var_os("XDG_RUNTIME_DIR").filter(|v| !v.is_empty()) {
        Some(dir) => PathBuf::from(dir).join("poe-pc.sock"),
        None => {
            let uid = std::fs::metadata("/proc/self").map(|m| m.uid()).unwrap_or(0);
            PathBuf::from(format!("/tmp/poe-pc-{uid}.sock"))
        }
    }
}

/// Send one command and wait for its reply.
pub async fn send(path: &Path, cmd: &Command, timeout: Duration) -> Result<Reply, IpcError> {
    let fut = async {
        let stream = UnixStream::connect(path).await.map_err(|e| match e.kind() {
            std::io::ErrorKind::NotFound | std::io::ErrorKind::ConnectionRefused => {
                IpcError::NotRunning { path: path.display().to_string(), source: e }
            }
            _ => IpcError::Io(e),
        })?;
        let (rd, mut wr) = stream.into_split();
        let mut line = serde_json::to_string(cmd).map_err(|e| IpcError::Protocol(e.to_string()))?;
        line.push('\n');
        wr.write_all(line.as_bytes()).await?;
        let mut reader = BufReader::new(rd);
        let mut resp = String::new();
        let n = (&mut reader).take(MAX_LINE as u64).read_line(&mut resp).await?;
        if n == 0 {
            return Err(IpcError::Protocol("connection closed without a reply".into()));
        }
        serde_json::from_str::<Reply>(resp.trim()).map_err(|e| IpcError::Protocol(e.to_string()))
    };
    tokio::time::timeout(timeout, fut).await.map_err(|_| IpcError::Timeout(timeout))?
}

/// `poe-pc trigger`: send to the default socket with the 2 s timeout.
pub async fn trigger(cmd: &Command) -> Result<Reply, IpcError> {
    send(&socket_path(), cmd, TRIGGER_TIMEOUT).await
}

/// Listening socket. The socket file is removed when the server is dropped.
pub struct IpcServer {
    listener: UnixListener,
    path: PathBuf,
}

impl IpcServer {
    /// Bind `path`. An existing socket file is probed first: if a daemon answers Ping we
    /// refuse to start, otherwise the stale file is removed. Non-socket files are never
    /// removed.
    pub async fn bind(path: &Path) -> Result<Self, IpcError> {
        match std::fs::symlink_metadata(path) {
            Ok(meta) => {
                if !meta.file_type().is_socket() {
                    return Err(IpcError::NotASocket(path.display().to_string()));
                }
                match send(path, &Command::Ping, Duration::from_secs(1)).await {
                    // Any reply at all means a live daemon owns the socket.
                    Ok(_) => {
                        return Err(IpcError::AlreadyRunning(path.display().to_string()));
                    }
                    Err(e) => {
                        tracing::info!("removing stale socket {} ({e})", path.display());
                        match std::fs::remove_file(path) {
                            Ok(()) => {}
                            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                            Err(e) => return Err(e.into()),
                        }
                    }
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(e.into()),
        }
        let listener = UnixListener::bind(path)?;
        // Only the owner may talk to the daemon (it can send keystrokes to windows).
        if let Err(e) = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600)) {
            tracing::warn!("cannot restrict permissions of {}: {e}", path.display());
        }
        Ok(Self { listener, path: path.to_path_buf() })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Accept connections forever, forwarding each command to `requests`. Returns only when
    /// accepting fails fatally. Drop the future (or the server) to stop.
    pub async fn serve(&self, requests: mpsc::Sender<Request>) -> std::io::Result<()> {
        loop {
            let (stream, _) = match self.listener.accept().await {
                Ok(c) => c,
                Err(e) => {
                    // EMFILE and friends are transient; back off a little and keep going.
                    tracing::warn!("accept on {} failed: {e}", self.path.display());
                    tokio::time::sleep(Duration::from_millis(100)).await;
                    continue;
                }
            };
            let tx = requests.clone();
            tokio::spawn(async move {
                if let Err(e) = handle_conn(stream, tx).await {
                    tracing::debug!("ipc connection ended: {e}");
                }
            });
        }
    }
}

impl Drop for IpcServer {
    fn drop(&mut self) {
        // Only remove the file if it is still a socket (it is ours: a second daemon refuses
        // to bind while we answer Ping).
        if let Ok(meta) = std::fs::symlink_metadata(&self.path)
            && meta.file_type().is_socket()
        {
            let _ = std::fs::remove_file(&self.path);
        }
    }
}

async fn handle_conn(stream: UnixStream, requests: mpsc::Sender<Request>) -> std::io::Result<()> {
    let (rd, mut wr) = stream.into_split();
    let mut reader = BufReader::new(rd);
    loop {
        let mut buf = Vec::new();
        let mut limited = (&mut reader).take(MAX_LINE as u64 + 1);
        let read = limited.read_until(b'\n', &mut buf);
        let n = match tokio::time::timeout(IDLE_TIMEOUT, read).await {
            Err(_) => return Ok(()),
            Ok(r) => r?,
        };
        if n == 0 {
            return Ok(());
        }
        if buf.len() > MAX_LINE {
            let reply = Reply { ok: false, message: Some("request too large".into()) };
            write_reply(&mut wr, &reply).await?;
            return Ok(());
        }
        let line = String::from_utf8_lossy(&buf);
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let reply = match serde_json::from_str::<Command>(line) {
            Err(e) => Reply { ok: false, message: Some(format!("invalid command: {e}")) },
            Ok(cmd) => {
                let (tx, rx) = oneshot::channel();
                if requests.send((cmd, tx)).await.is_err() {
                    Reply { ok: false, message: Some("daemon is shutting down".into()) }
                } else {
                    rx.await.unwrap_or(Reply {
                        ok: false,
                        message: Some("daemon dropped the request".into()),
                    })
                }
            }
        };
        write_reply(&mut wr, &reply).await?;
    }
}

async fn write_reply(
    wr: &mut tokio::net::unix::OwnedWriteHalf,
    reply: &Reply,
) -> std::io::Result<()> {
    let mut s = serde_json::to_string(reply).map_err(std::io::Error::other)?;
    s.push('\n');
    wr.write_all(s.as_bytes()).await
}

#[cfg(test)]
mod tests {
    use super::*;

    fn spawn_echo_core(mut rx: mpsc::Receiver<Request>) {
        tokio::spawn(async move {
            while let Some((cmd, reply)) = rx.recv().await {
                let message = match cmd {
                    Command::Ping => Some("pong".to_string()),
                    Command::CheckText { text } => Some(format!("len {}", text.len())),
                    other => Some(format!("{other:?}")),
                };
                let _ = reply.send(Reply { ok: true, message });
            }
        });
    }

    #[tokio::test]
    async fn roundtrip() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("poe-pc.sock");
        let server = IpcServer::bind(&path).await.unwrap();
        let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
        let (tx, rx) = mpsc::channel(8);
        spawn_echo_core(rx);
        let srv = tokio::spawn(async move {
            let _ = server.serve(tx).await;
            drop(server);
        });
        let r = send(&path, &Command::Ping, TRIGGER_TIMEOUT).await.unwrap();
        assert_eq!(r, Reply { ok: true, message: Some("pong".into()) });
        let r = send(&path, &Command::Check, TRIGGER_TIMEOUT).await.unwrap();
        assert_eq!(r.message.as_deref(), Some("Check"));
        let text = "Item Class: Rings\n".repeat(200);
        let r = send(&path, &Command::CheckText { text: text.clone() }, TRIGGER_TIMEOUT)
            .await
            .unwrap();
        assert_eq!(r.message, Some(format!("len {}", text.len())));

        // A second server must refuse while the first answers.
        let err = IpcServer::bind(&path).await.err().unwrap();
        assert!(matches!(err, IpcError::AlreadyRunning(_)), "{err}");

        srv.abort();
        let _ = srv.await;
        // Dropping the server removed the socket file.
        assert!(!path.exists());
    }

    #[tokio::test]
    async fn invalid_and_multiple_lines() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("s.sock");
        let server = IpcServer::bind(&path).await.unwrap();
        let (tx, rx) = mpsc::channel(8);
        spawn_echo_core(rx);
        tokio::spawn(async move { server.serve(tx).await });
        let s = UnixStream::connect(&path).await.unwrap();
        let (rd, mut wr) = s.into_split();
        wr.write_all(b"not json\n{\"cmd\":\"ping\"}\n\n{\"cmd\":\"close\"}\n").await.unwrap();
        let mut lines = BufReader::new(rd).lines();
        let r: Reply = serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
        assert!(!r.ok);
        assert!(r.message.unwrap().starts_with("invalid command"));
        let r: Reply = serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
        assert_eq!(r.message.as_deref(), Some("pong"));
        let r: Reply = serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
        assert_eq!(r.message.as_deref(), Some("Close"));
    }

    #[tokio::test]
    async fn stale_socket_is_replaced() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("s.sock");
        // A bound-then-dropped std listener leaves a socket file nobody listens on.
        drop(std::os::unix::net::UnixListener::bind(&path).unwrap());
        assert!(path.exists());
        let err = send(&path, &Command::Ping, TRIGGER_TIMEOUT).await.unwrap_err();
        assert!(matches!(err, IpcError::NotRunning { .. }), "{err}");
        let _server = IpcServer::bind(&path).await.unwrap();
    }

    #[tokio::test]
    async fn regular_file_is_not_removed() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("s.sock");
        std::fs::write(&path, "keep me").unwrap();
        assert!(matches!(IpcServer::bind(&path).await, Err(IpcError::NotASocket(_))));
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "keep me");
    }

    #[tokio::test]
    async fn not_running_and_timeout() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("missing.sock");
        assert!(matches!(
            send(&path, &Command::Ping, TRIGGER_TIMEOUT).await,
            Err(IpcError::NotRunning { .. })
        ));
        // A listener that never answers → timeout.
        let path = dir.path().join("mute.sock");
        let _l = UnixListener::bind(&path).unwrap();
        let err = send(&path, &Command::Ping, Duration::from_millis(100)).await.unwrap_err();
        assert!(matches!(err, IpcError::Timeout(_)), "{err}");
    }

    #[test]
    fn wire_format() {
        assert_eq!(serde_json::to_string(&Command::Check).unwrap(), r#"{"cmd":"check"}"#);
        assert_eq!(
            serde_json::from_str::<Command>(r#"{"cmd":"check_text","text":"x"}"#).unwrap(),
            Command::CheckText { text: "x".into() }
        );
        let r: Reply = serde_json::from_str(r#"{"ok":true}"#).unwrap();
        assert_eq!(r, Reply { ok: true, message: None });
    }
}
