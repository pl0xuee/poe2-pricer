//! sway: the IPC client (`$SWAYSOCK`, i3-ipc framing) and the parts of the backend sway
//! provides itself: the focused window (`GET_TREE`), a card anchor on the focused output
//! (`GET_OUTPUTS`; sway has no cursor query) and modal keys through binding modes.
//!
//! The modes are defined in the file `poe2-pricer setup` writes (`~/.config/sway/poe2-pricer`)
//! and switched with `RUN_COMMAND mode ...`.

use super::{
    Backend, BackendError, BackendResult, BoxFuture, Focus, Modal, Mode, Pointer, WindowInfo, WindowRef,
};
use crate::desktop::backend::hyprland::{SUBMAP, SUBMAP_DETAILS};
use crate::protocol::Anchor;
use serde::Deserialize;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::UnixStream;

const MAGIC: &[u8; 6] = b"i3-ipc";
const RUN_COMMAND: u32 = 0;
const GET_OUTPUTS: u32 = 3;
const GET_TREE: u32 = 4;
/// Replies larger than this are refused (a tree is a few hundred KiB at most).
const MAX_REPLY: usize = 16 * 1024 * 1024;
const REQUEST_TIMEOUT: Duration = Duration::from_secs(2);

#[derive(Debug, thiserror::Error)]
pub enum SwayError {
    #[error("sway IPC ({path}): {source}")]
    Io {
        path: String,
        #[source]
        source: std::io::Error,
    },
    #[error("sway IPC request timed out")]
    Timeout,
    #[error("unexpected sway IPC reply: {0}")]
    Decode(String),
    #[error("sway refused {command:?}: {error}")]
    Refused { command: String, error: String },
}

impl From<SwayError> for BackendError {
    fn from(e: SwayError) -> BackendError {
        BackendError::Failed(e.to_string())
    }
}

/// Frame one request: magic, payload length and type (native byte order), payload.
pub fn encode(kind: u32, payload: &str) -> Vec<u8> {
    let mut buf = Vec::with_capacity(14 + payload.len());
    buf.extend_from_slice(MAGIC);
    buf.extend_from_slice(&(payload.len() as u32).to_ne_bytes());
    buf.extend_from_slice(&kind.to_ne_bytes());
    buf.extend_from_slice(payload.as_bytes());
    buf
}

/// Header of a reply: (payload length, type).
fn decode_header(header: &[u8; 14]) -> Result<(usize, u32), SwayError> {
    if &header[..6] != MAGIC {
        return Err(SwayError::Decode("bad magic".into()));
    }
    let len = u32::from_ne_bytes(header[6..10].try_into().unwrap_or_default()) as usize;
    let kind = u32::from_ne_bytes(header[10..14].try_into().unwrap_or_default());
    if len > MAX_REPLY {
        return Err(SwayError::Decode(format!("reply of {len} bytes")));
    }
    Ok((len, kind))
}

/// A node of `GET_TREE` (only the fields used here).
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct Node {
    pub id: i64,
    /// Window title for windows.
    pub name: Option<String>,
    #[serde(rename = "type")]
    pub kind: String,
    pub focused: bool,
    /// Wayland app id; null for Xwayland windows.
    pub app_id: Option<String>,
    /// "xdg_shell" or "xwayland".
    pub shell: Option<String>,
    pub window_properties: Option<WindowProperties>,
    pub nodes: Vec<Node>,
    pub floating_nodes: Vec<Node>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct WindowProperties {
    pub class: Option<String>,
    pub title: Option<String>,
}

impl Node {
    /// A window (as opposed to a workspace, output or split container).
    fn is_window(&self) -> bool {
        matches!(self.kind.as_str(), "con" | "floating_con")
            && (self.app_id.is_some() || self.shell.is_some())
    }

    fn window(&self) -> WindowInfo {
        let props = self.window_properties.as_ref();
        let class = self.app_id.clone().or_else(|| props.and_then(|p| p.class.clone()));
        let title = self.name.clone().or_else(|| props.and_then(|p| p.title.clone()));
        WindowInfo {
            id: WindowRef::SwayCon(self.id),
            class: class.unwrap_or_default(),
            title: title.unwrap_or_default(),
            xwayland: self.shell.as_deref() == Some("xwayland"),
        }
    }

    fn walk<'a>(&'a self, out: &mut Vec<&'a Node>) {
        out.push(self);
        for n in self.nodes.iter().chain(&self.floating_nodes) {
            n.walk(out);
        }
    }

    /// Every window in the tree.
    pub fn windows(&self) -> Vec<WindowInfo> {
        let mut all = Vec::new();
        self.walk(&mut all);
        all.into_iter().filter(|n| n.is_window()).map(Node::window).collect()
    }

    /// The focused window; None when a workspace (or nothing) has focus.
    pub fn focused_window(&self) -> Option<WindowInfo> {
        let mut all = Vec::new();
        self.walk(&mut all);
        all.into_iter().find(|n| n.focused).filter(|n| n.is_window()).map(Node::window)
    }
}

/// One entry of `GET_OUTPUTS`.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct Output {
    pub name: String,
    pub active: bool,
    pub focused: bool,
    /// Layout (logical) geometry.
    pub rect: Rect,
}

#[derive(Debug, Clone, Copy, Default, Deserialize)]
#[serde(default)]
pub struct Rect {
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
}

/// Anchor in the middle of the focused output (else the first active one).
pub fn centre_of_focused(outputs: &[Output]) -> Option<Anchor> {
    let active = || outputs.iter().filter(|o| o.active);
    let o = active().find(|o| o.focused).or_else(|| active().next())?;
    let (w, h) = (o.rect.width, o.rect.height);
    Some(Anchor { monitor: Some(o.name.clone()), x: w / 2, y: h / 2, monitor_width: w, monitor_height: h })
}

#[derive(Deserialize)]
struct CommandOutcome {
    success: bool,
    #[serde(default)]
    error: Option<String>,
}

/// sway IPC client.
#[derive(Debug, Clone)]
pub struct Sway {
    socket: PathBuf,
}

impl Sway {
    /// The sway of this session (`$SWAYSOCK`).
    pub fn from_env() -> Option<Sway> {
        let socket = std::env::var_os("SWAYSOCK").filter(|s| !s.is_empty())?;
        Some(Sway::with_socket(socket))
    }

    pub fn with_socket(socket: impl Into<PathBuf>) -> Sway {
        Sway { socket: socket.into() }
    }

    pub fn socket_path(&self) -> &Path {
        &self.socket
    }

    /// Send one message and return the reply payload.
    pub async fn request(&self, kind: u32, payload: &str) -> Result<String, SwayError> {
        let io = |source| SwayError::Io { path: self.socket.display().to_string(), source };
        let fut = async {
            let mut s = UnixStream::connect(&self.socket).await.map_err(io)?;
            s.write_all(&encode(kind, payload)).await.map_err(io)?;
            let mut header = [0u8; 14];
            s.read_exact(&mut header).await.map_err(io)?;
            let (len, reply_kind) = decode_header(&header)?;
            if reply_kind != kind {
                return Err(SwayError::Decode(format!("reply type {reply_kind} to request type {kind}")));
            }
            let mut body = vec![0u8; len];
            s.read_exact(&mut body).await.map_err(io)?;
            Ok(String::from_utf8_lossy(&body).into_owned())
        };
        tokio::time::timeout(REQUEST_TIMEOUT, fut).await.map_err(|_| SwayError::Timeout)?
    }

    /// Run a sway command; an error when sway reports it failed.
    pub async fn run(&self, command: &str) -> Result<(), SwayError> {
        let reply = self.request(RUN_COMMAND, command).await?;
        let outcomes: Vec<CommandOutcome> =
            serde_json::from_str(&reply).map_err(|e| SwayError::Decode(e.to_string()))?;
        match outcomes.into_iter().find(|o| !o.success) {
            None => Ok(()),
            Some(o) => Err(SwayError::Refused {
                command: command.to_string(),
                error: o.error.unwrap_or_else(|| "failed".into()),
            }),
        }
    }

    pub async fn tree(&self) -> Result<Node, SwayError> {
        let reply = self.request(GET_TREE, "").await?;
        serde_json::from_str(&reply).map_err(|e| SwayError::Decode(e.to_string()))
    }

    pub async fn outputs(&self) -> Result<Vec<Output>, SwayError> {
        let reply = self.request(GET_OUTPUTS, "").await?;
        serde_json::from_str(&reply).map_err(|e| SwayError::Decode(e.to_string()))
    }

    /// Reload the config (after `setup` changed it).
    pub async fn reload(&self) -> Result<(), SwayError> {
        self.run("reload").await
    }
}

/// The sway command that switches to the key handling for `mode`.
pub fn mode_command(mode: Mode) -> String {
    match mode {
        Mode::Off => "mode default".into(),
        Mode::Card => format!("mode \"{SUBMAP}\""),
        Mode::Details => format!("mode \"{SUBMAP_DETAILS}\""),
    }
}

/// What sway itself provides to the backend.
pub struct SwayBackend {
    ipc: Sway,
}

impl SwayBackend {
    pub fn new(ipc: Sway) -> SwayBackend {
        SwayBackend { ipc }
    }

    /// A backend with focus, pointer and modal keys from sway; nothing else.
    pub fn backend(ipc: Sway) -> Backend {
        let sway = Arc::new(SwayBackend::new(ipc));
        Backend {
            focus: sway.clone(),
            pointer: sway.clone(),
            modal: sway,
            ..Backend::unsupported(super::DesktopKind::Sway)
        }
    }
}

impl Focus for SwayBackend {
    fn focused(&self) -> BoxFuture<'_, BackendResult<Option<WindowInfo>>> {
        Box::pin(async { Ok(self.ipc.tree().await?.focused_window()) })
    }
}

impl Pointer for SwayBackend {
    fn anchor(&self) -> BoxFuture<'_, Option<Anchor>> {
        Box::pin(async { centre_of_focused(&self.ipc.outputs().await.ok()?) })
    }
}

impl Modal for SwayBackend {
    fn set(&self, mode: Mode) -> BoxFuture<'_, BackendResult<()>> {
        Box::pin(async move { Ok(self.ipc.run(&mode_command(mode)).await?) })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;
    use tokio::net::UnixListener;

    /// A synthetic tree: one output, one workspace with a terminal and the game (Xwayland),
    /// plus a floating window.
    const TREE: &str = r#"{
        "id": 1, "type": "root", "name": "root", "focused": false,
        "nodes": [{
            "id": 3, "type": "output", "name": "DP-1", "focused": false,
            "nodes": [{
                "id": 4, "type": "workspace", "name": "1", "focused": false,
                "nodes": [
                    {"id": 7, "type": "con", "name": "~", "focused": false,
                     "app_id": "foot", "shell": "xdg_shell", "nodes": [], "floating_nodes": []},
                    {"id": 9, "type": "con", "name": "Path of Exile 2", "focused": true,
                     "app_id": null, "shell": "xwayland",
                     "window_properties": {"class": "steam_app_2694490", "title": "Path of Exile 2"},
                     "nodes": [], "floating_nodes": []}
                ],
                "floating_nodes": [
                    {"id": 11, "type": "floating_con", "name": "poe2-pricer", "focused": false,
                     "app_id": "dev.poe2-pricer.App", "shell": "xdg_shell", "nodes": [], "floating_nodes": []}
                ]
            }],
            "floating_nodes": []
        }],
        "floating_nodes": []
    }"#;

    #[test]
    fn focused_window_from_the_tree() {
        let tree: Node = serde_json::from_str(TREE).unwrap();
        let w = tree.focused_window().unwrap();
        assert_eq!(w.id, WindowRef::SwayCon(9));
        assert_eq!(
            (w.class.as_str(), w.title.as_str(), w.xwayland),
            ("steam_app_2694490", "Path of Exile 2", true)
        );
        assert!(w.is_game(&crate::config::Config::default()));

        let classes: Vec<String> = tree.windows().into_iter().map(|w| w.class).collect();
        assert_eq!(classes, ["foot", "steam_app_2694490", "dev.poe2-pricer.App"]);

        // A focused empty workspace is no window.
        let tree: Node = serde_json::from_str(
            r#"{"id":1,"type":"root","nodes":[{"id":4,"type":"workspace","name":"2","focused":true}]}"#,
        )
        .unwrap();
        assert!(tree.focused_window().is_none());
    }

    #[test]
    fn anchor_in_the_middle_of_the_focused_output() {
        let outputs: Vec<Output> = serde_json::from_str(
            r#"[{"name":"HDMI-A-1","active":true,"focused":false,"rect":{"x":0,"y":0,"width":1920,"height":1080}},
                {"name":"DP-1","active":true,"focused":true,"rect":{"x":1920,"y":0,"width":2560,"height":1440}},
                {"name":"DP-2","active":false,"focused":false,"rect":{"x":0,"y":0,"width":0,"height":0}}]"#,
        )
        .unwrap();
        let a = centre_of_focused(&outputs).unwrap();
        assert_eq!(
            a,
            Anchor {
                monitor: Some("DP-1".into()),
                x: 1280,
                y: 720,
                monitor_width: 2560,
                monitor_height: 1440
            }
        );
        assert_eq!(centre_of_focused(&outputs[..1]).unwrap().monitor.as_deref(), Some("HDMI-A-1"));
        assert_eq!(centre_of_focused(&outputs[2..]), None);
    }

    #[test]
    fn framing() {
        let msg = encode(RUN_COMMAND, "reload");
        assert_eq!(&msg[..6], b"i3-ipc");
        let header: [u8; 14] = msg[..14].try_into().unwrap();
        assert_eq!(decode_header(&header).unwrap(), (6, RUN_COMMAND));
        assert_eq!(&msg[14..], b"reload");
        let mut bad = header;
        bad[0] = b'x';
        assert!(decode_header(&bad).is_err());
    }

    #[test]
    fn mode_commands() {
        assert_eq!(mode_command(Mode::Off), "mode default");
        assert_eq!(mode_command(Mode::Card), "mode \"poe2-pricer\"");
        assert_eq!(mode_command(Mode::Details), "mode \"poe2-pricer-details\"");
    }

    /// A fake sway answering each request with `reply`, recording the requests.
    async fn fake_sway(reply: &'static str) -> (tempfile::TempDir, Sway, Arc<Mutex<Vec<(u32, String)>>>) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("sway-ipc.sock");
        let listener = UnixListener::bind(&path).unwrap();
        let seen = Arc::new(Mutex::new(Vec::new()));
        let log = seen.clone();
        tokio::spawn(async move {
            while let Ok((mut s, _)) = listener.accept().await {
                let mut header = [0u8; 14];
                s.read_exact(&mut header).await.unwrap();
                let (len, kind) = decode_header(&header).unwrap();
                let mut body = vec![0u8; len];
                s.read_exact(&mut body).await.unwrap();
                log.lock().unwrap().push((kind, String::from_utf8(body).unwrap()));
                s.write_all(&encode(kind, reply)).await.unwrap();
            }
        });
        (dir, Sway::with_socket(path), seen)
    }

    #[tokio::test]
    async fn modal_runs_mode_commands() {
        let (_dir, sway, seen) = fake_sway(r#"[{"success":true}]"#).await;
        let backend = SwayBackend::backend(sway);
        backend.modal.set(Mode::Card).await.unwrap();
        backend.modal.set(Mode::Off).await.unwrap();
        let seen = seen.lock().unwrap().clone();
        assert_eq!(
            seen,
            [(RUN_COMMAND, "mode \"poe2-pricer\"".into()), (RUN_COMMAND, "mode default".into())]
        );
    }

    #[tokio::test]
    async fn failed_commands_are_errors() {
        let (_dir, sway, _) = fake_sway(r#"[{"success":false,"error":"Unknown mode"}]"#).await;
        let err = sway.run("mode \"poe2-pricer\"").await.unwrap_err();
        assert_eq!(err.to_string(), "sway refused \"mode \\\"poe2-pricer\\\"\": Unknown mode");
    }

    #[tokio::test]
    async fn focus_over_ipc() {
        let (_dir, sway, seen) = fake_sway(TREE).await;
        let w = SwayBackend::backend(sway).focus.focused().await.unwrap().unwrap();
        assert_eq!(w.id, WindowRef::SwayCon(9));
        assert_eq!(seen.lock().unwrap()[0], (GET_TREE, String::new()));
    }

    #[tokio::test]
    async fn missing_socket_is_an_error() {
        let sway = Sway::with_socket("/nonexistent/sway-ipc.sock");
        assert!(matches!(sway.tree().await, Err(SwayError::Io { .. })));
    }
}
