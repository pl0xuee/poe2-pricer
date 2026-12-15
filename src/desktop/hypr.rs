//! Hyprland IPC over $XDG_RUNTIME_DIR/hypr/$HYPRLAND_INSTANCE_SIGNATURE/.socket.sock
//! (fallback /tmp/hypr/... for older Hyprland). Requests: "j/activewindow", "j/cursorpos",
//! "j/monitors", "dispatch sendshortcut CTRL ALT, C, address:0x...", "dispatch submap poe-pc".
//!
//! One connection per request: connect, write the request, read the reply to EOF (Hyprland
//! closes the connection after answering).

use crate::protocol::Anchor;
use serde::{Deserialize, Deserializer};
use std::path::{Path, PathBuf};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::UnixStream;

/// Upper bound for one request (connect + write + read). Hyprland answers in microseconds;
/// a hung compositor must not hang the daemon.
const REQUEST_TIMEOUT: Duration = Duration::from_millis(1000);

#[derive(Debug, thiserror::Error)]
pub enum HyprError {
    #[error("Hyprland is not running (HYPRLAND_INSTANCE_SIGNATURE is not set)")]
    NotRunning,
    #[error("Hyprland IPC {path}: {source}")]
    Io {
        path: String,
        #[source]
        source: std::io::Error,
    },
    #[error("Hyprland IPC request {request:?} timed out")]
    Timeout { request: String },
    #[error("unexpected Hyprland reply to {request:?}: {message}")]
    Decode { request: String, message: String },
    #[error("Hyprland refused {request:?}: {reply}")]
    Refused { request: String, reply: String },
}

/// Reply of `j/activewindow` (only the fields we use; unknown fields are ignored).
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct ActiveWindow {
    /// "0x55d5c8b3b1a0"
    pub address: String,
    #[serde(default)]
    pub class: String,
    #[serde(default)]
    pub title: String,
    #[serde(default, rename = "initialClass")]
    pub initial_class: String,
    #[serde(default, rename = "initialTitle")]
    pub initial_title: String,
    /// Global logical position of the window's top-left corner.
    #[serde(default)]
    pub at: [i32; 2],
    #[serde(default)]
    pub size: [i32; 2],
    /// 0 = not fullscreen, 1 = maximized, 2 = fullscreen (Hyprland ≥ 0.42 uses a number;
    /// older versions a bool, mapped to 0/2).
    #[serde(default, deserialize_with = "de_fullscreen")]
    pub fullscreen: u8,
    #[serde(default)]
    pub xwayland: bool,
    #[serde(default)]
    pub pid: i64,
    #[serde(default)]
    pub monitor: i64,
}

fn de_fullscreen<'de, D: Deserializer<'de>>(d: D) -> Result<u8, D::Error> {
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Fs {
        Bool(bool),
        Num(u64),
    }
    Ok(match Fs::deserialize(d)? {
        Fs::Bool(true) => 2,
        Fs::Bool(false) => 0,
        Fs::Num(n) => u8::try_from(n).unwrap_or(u8::MAX),
    })
}

/// Reply of `j/cursorpos`: global logical coordinates.
#[derive(Debug, Clone, Copy, PartialEq, Deserialize)]
pub struct CursorPos {
    #[serde(deserialize_with = "de_round_i32")]
    pub x: i32,
    #[serde(deserialize_with = "de_round_i32")]
    pub y: i32,
}

fn de_round_i32<'de, D: Deserializer<'de>>(d: D) -> Result<i32, D::Error> {
    let v = f64::deserialize(d)?;
    if !v.is_finite() {
        return Err(serde::de::Error::custom("coordinate is not finite"));
    }
    Ok(v.round().clamp(i32::MIN as f64, i32::MAX as f64) as i32)
}

/// One entry of `j/monitors`.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct Monitor {
    /// Connector name, e.g. "DP-1".
    pub name: String,
    /// Global logical position.
    pub x: i32,
    pub y: i32,
    /// Mode size in physical pixels (before scale and transform).
    pub width: i32,
    pub height: i32,
    #[serde(default = "one")]
    pub scale: f64,
    /// wl_output transform 0..7; 1, 3, 5, 7 rotate by 90°/270°.
    #[serde(default)]
    pub transform: u8,
    #[serde(default)]
    pub focused: bool,
}

fn one() -> f64 {
    1.0
}

impl Monitor {
    /// Size in logical (layout) pixels: physical size / scale, swapped for 90°/270° transforms.
    pub fn logical_size(&self) -> (i32, i32) {
        let scale = if self.scale.is_finite() && self.scale > 0.0 { self.scale } else { 1.0 };
        let w = (f64::from(self.width) / scale).round() as i32;
        let h = (f64::from(self.height) / scale).round() as i32;
        if self.transform % 2 == 1 { (h, w) } else { (w, h) }
    }

    /// Whether the global logical point lies on this monitor.
    pub fn contains(&self, x: i32, y: i32) -> bool {
        let (w, h) = self.logical_size();
        let (x, y, mx, my) = (i64::from(x), i64::from(y), i64::from(self.x), i64::from(self.y));
        x >= mx && x < mx + i64::from(w) && y >= my && y < my + i64::from(h)
    }
}

/// The monitor containing a global logical point.
pub fn monitor_at(monitors: &[Monitor], x: i32, y: i32) -> Option<&Monitor> {
    monitors.iter().find(|m| m.contains(x, y))
}

/// Overlay anchor for a cursor position: monitor-local logical coordinates of the monitor
/// under the cursor. Falls back to the focused (then first) monitor with the point clamped
/// onto it. None when there are no monitors.
pub fn anchor_for(cursor: CursorPos, monitors: &[Monitor]) -> Option<Anchor> {
    let m = monitor_at(monitors, cursor.x, cursor.y)
        .or_else(|| monitors.iter().find(|m| m.focused))
        .or_else(|| monitors.first())?;
    let (w, h) = m.logical_size();
    let lx = cursor.x.saturating_sub(m.x).clamp(0, (w - 1).max(0));
    let ly = cursor.y.saturating_sub(m.y).clamp(0, (h - 1).max(0));
    Some(Anchor {
        monitor: Some(m.name.clone()),
        x: lx,
        y: ly,
        monitor_width: w,
        monitor_height: h,
    })
}

/// Decode `j/activewindow`. Hyprland answers "{}" when no window is focused.
pub fn parse_active_window(reply: &str) -> Result<Option<ActiveWindow>, String> {
    let v: serde_json::Value = serde_json::from_str(reply.trim()).map_err(|e| e.to_string())?;
    match &v {
        serde_json::Value::Object(map) if map.is_empty() => return Ok(None),
        serde_json::Value::Object(map) => {
            // No address (or the null address) also means "nothing focused".
            match map.get("address").and_then(|a| a.as_str()) {
                None | Some("") | Some("0x0") => return Ok(None),
                Some(_) => {}
            }
        }
        _ => return Err("expected a JSON object".into()),
    }
    serde_json::from_value(v).map(Some).map_err(|e| e.to_string())
}

pub fn parse_cursor_pos(reply: &str) -> Result<CursorPos, String> {
    serde_json::from_str(reply.trim()).map_err(|e| e.to_string())
}

pub fn parse_monitors(reply: &str) -> Result<Vec<Monitor>, String> {
    serde_json::from_str(reply.trim()).map_err(|e| e.to_string())
}

/// Split a Hyprland key description "MODS, KEY" (e.g. "CTRL ALT, D" or ", F5") into
/// (mods, key). None when there is no comma or no key.
pub fn split_hotkey(hotkey: &str) -> Option<(String, String)> {
    let (mods, key) = hotkey.split_once(',')?;
    let key = key.trim();
    if key.is_empty() || key.contains(',') {
        return None;
    }
    Some((mods.split_whitespace().collect::<Vec<_>>().join(" "), key.to_string()))
}

/// Text of a `sendshortcut` dispatch: "dispatch sendshortcut CTRL ALT, C, address:0x...".
pub fn sendshortcut_request(mods: &str, key: &str, address: &str) -> String {
    let addr = address.trim();
    let addr = if addr.starts_with("0x") { addr.to_string() } else { format!("0x{addr}") };
    format!("dispatch sendshortcut {}, {}, address:{}", mods.trim(), key.trim(), addr)
}

/// Candidate request-socket paths, in preference order.
pub fn socket_candidates(runtime_dir: Option<&Path>, signature: &str) -> Vec<PathBuf> {
    let mut v = Vec::new();
    if let Some(rt) = runtime_dir {
        v.push(rt.join("hypr").join(signature).join(".socket.sock"));
    }
    v.push(PathBuf::from("/tmp/hypr").join(signature).join(".socket.sock"));
    v
}

/// Hyprland request-socket client. Cheap to clone; holds only the socket path.
#[derive(Debug, Clone)]
pub struct Hypr {
    socket: PathBuf,
}

impl Hypr {
    /// Locate the socket from HYPRLAND_INSTANCE_SIGNATURE / XDG_RUNTIME_DIR.
    pub fn from_env() -> Result<Self, HyprError> {
        let sig = std::env::var("HYPRLAND_INSTANCE_SIGNATURE")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .ok_or(HyprError::NotRunning)?;
        let rt = std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from);
        let candidates = socket_candidates(rt.as_deref(), sig.trim());
        let socket = candidates
            .iter()
            .find(|p| p.exists())
            .or_else(|| candidates.first())
            .cloned()
            .ok_or(HyprError::NotRunning)?;
        Ok(Self { socket })
    }

    pub fn with_socket(socket: impl Into<PathBuf>) -> Self {
        Self { socket: socket.into() }
    }

    pub fn socket_path(&self) -> &Path {
        &self.socket
    }

    /// Send one raw request and return the full reply.
    pub async fn request(&self, request: &str) -> Result<String, HyprError> {
        let io = |source| HyprError::Io { path: self.socket.display().to_string(), source };
        let fut = async {
            let mut s = UnixStream::connect(&self.socket).await.map_err(io)?;
            // Like hyprctl: write the request without a terminator and keep the write half
            // open; Hyprland answers and closes the connection.
            s.write_all(request.as_bytes()).await.map_err(io)?;
            let mut buf = Vec::new();
            s.read_to_end(&mut buf).await.map_err(io)?;
            Ok(String::from_utf8_lossy(&buf).into_owned())
        };
        tokio::time::timeout(REQUEST_TIMEOUT, fut)
            .await
            .map_err(|_| HyprError::Timeout { request: request.to_string() })?
    }

    fn decode_err(request: &str, message: String) -> HyprError {
        HyprError::Decode { request: request.to_string(), message }
    }

    pub async fn active_window(&self) -> Result<Option<ActiveWindow>, HyprError> {
        let req = "j/activewindow";
        let reply = self.request(req).await?;
        parse_active_window(&reply).map_err(|e| Self::decode_err(req, e))
    }

    pub async fn cursor_pos(&self) -> Result<CursorPos, HyprError> {
        let req = "j/cursorpos";
        let reply = self.request(req).await?;
        parse_cursor_pos(&reply).map_err(|e| Self::decode_err(req, e))
    }

    pub async fn monitors(&self) -> Result<Vec<Monitor>, HyprError> {
        let req = "j/monitors";
        let reply = self.request(req).await?;
        parse_monitors(&reply).map_err(|e| Self::decode_err(req, e))
    }

    /// Run a request that answers "ok" on success (dispatch, reload, keyword).
    async fn expect_ok(&self, request: &str) -> Result<(), HyprError> {
        let reply = self.request(request).await?;
        if reply.trim() == "ok" {
            Ok(())
        } else {
            Err(HyprError::Refused { request: request.to_string(), reply: reply.trim().to_string() })
        }
    }

    /// `dispatch <cmd>`, e.g. `dispatch("submap reset")`.
    pub async fn dispatch(&self, cmd: &str) -> Result<(), HyprError> {
        self.expect_ok(&format!("dispatch {}", cmd.trim())).await
    }

    /// Send a key combo to a specific window: `sendshortcut MODS, KEY, address:0x...`.
    pub async fn send_shortcut(&self, mods: &str, key: &str, address: &str) -> Result<(), HyprError> {
        self.expect_ok(&sendshortcut_request(mods, key, address)).await
    }

    /// Enter a submap; "reset" leaves any submap.
    pub async fn submap(&self, name: &str) -> Result<(), HyprError> {
        self.dispatch(&format!("submap {}", name.trim())).await
    }

    /// Reload the Hyprland config (same as `hyprctl reload`).
    pub async fn reload(&self) -> Result<(), HyprError> {
        self.expect_ok("reload").await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ACTIVE_NEW: &str = r#"{
    "address": "0x5a1b2c3d4e50",
    "mapped": true,
    "hidden": false,
    "at": [0, 0],
    "size": [2560, 1440],
    "workspace": {"id": 3, "name": "3"},
    "floating": false,
    "pseudo": false,
    "monitor": 0,
    "class": "steam_app_2694490",
    "title": "Path of Exile 2",
    "initialClass": "steam_app_2694490",
    "initialTitle": "Path of Exile 2",
    "pid": 48211,
    "xwayland": true,
    "pinned": false,
    "fullscreen": 2,
    "fullscreenClient": 2,
    "grouped": [],
    "tags": [],
    "swallowing": "0x0",
    "focusHistoryID": 0,
    "inhibitingIdle": false
}"#;

    #[test]
    fn active_window_new_format() {
        let w = parse_active_window(ACTIVE_NEW).unwrap().unwrap();
        assert_eq!(w.address, "0x5a1b2c3d4e50");
        assert_eq!(w.class, "steam_app_2694490");
        assert_eq!(w.title, "Path of Exile 2");
        assert_eq!(w.at, [0, 0]);
        assert_eq!(w.size, [2560, 1440]);
        assert_eq!(w.fullscreen, 2);
        assert!(w.xwayland);
        assert_eq!(w.pid, 48211);
    }

    #[test]
    fn active_window_old_bool_fullscreen() {
        let old = r#"{"address":"0x1","at":[10,20],"size":[800,600],"class":"kitty",
            "title":"~","fullscreen":false,"fullscreenMode":0,"fakeFullscreen":false}"#;
        let w = parse_active_window(old).unwrap().unwrap();
        assert_eq!(w.fullscreen, 0);
        assert_eq!(w.at, [10, 20]);
        let old = r#"{"address":"0x1","class":"a","title":"b","fullscreen":true}"#;
        assert_eq!(parse_active_window(old).unwrap().unwrap().fullscreen, 2);
    }

    #[test]
    fn active_window_none() {
        assert_eq!(parse_active_window("{}").unwrap(), None);
        assert_eq!(parse_active_window("{}\n").unwrap(), None);
        assert!(parse_active_window("unknown request").is_err());
        assert!(parse_active_window("[]").is_err());
    }

    #[test]
    fn cursor() {
        let c = parse_cursor_pos("{\n    \"x\": 1234,\n    \"y\": 567\n}").unwrap();
        assert_eq!(c, CursorPos { x: 1234, y: 567 });
        // tolerate fractional coordinates
        let c = parse_cursor_pos(r#"{"x": 10.6, "y": -3.2}"#).unwrap();
        assert_eq!(c, CursorPos { x: 11, y: -3 });
    }

    const MONITORS: &str = r#"[{
    "id": 0,
    "name": "DP-1",
    "description": "Dell Inc. DELL S2721DGF",
    "make": "Dell Inc.",
    "model": "DELL S2721DGF",
    "serial": "ABC123",
    "width": 2560,
    "height": 1440,
    "refreshRate": 164.99900,
    "x": 0,
    "y": 0,
    "activeWorkspace": {"id": 1, "name": "1"},
    "specialWorkspace": {"id": 0, "name": ""},
    "reserved": [0, 30, 0, 0],
    "scale": 1.00,
    "transform": 0,
    "focused": true,
    "dpmsStatus": true,
    "vrr": false,
    "solitary": "0x0",
    "activelyTearing": false,
    "disabled": false,
    "currentFormat": "XRGB8888",
    "mirrorOf": "none",
    "availableModes": ["2560x1440@165.00Hz", "1920x1080@60.00Hz"]
},{
    "id": 1,
    "name": "HDMI-A-1",
    "description": "LG",
    "width": 3840,
    "height": 2160,
    "refreshRate": 60.0,
    "x": 2560,
    "y": 0,
    "scale": 1.50,
    "transform": 1,
    "focused": false
}]"#;

    #[test]
    fn monitors_and_logical_size() {
        let m = parse_monitors(MONITORS).unwrap();
        assert_eq!(m.len(), 2);
        assert_eq!(m[0].name, "DP-1");
        assert!(m[0].focused);
        assert_eq!(m[0].logical_size(), (2560, 1440));
        // 3840x2160 @1.5 = 2560x1440, rotated 90° → 1440x2560
        assert_eq!(m[1].logical_size(), (1440, 2560));
        assert_eq!(m[1].transform, 1);
        assert_eq!(monitor_at(&m, 100, 100).unwrap().name, "DP-1");
        assert_eq!(monitor_at(&m, 2559, 1439).unwrap().name, "DP-1");
        assert_eq!(monitor_at(&m, 2560, 2000).unwrap().name, "HDMI-A-1");
        assert!(monitor_at(&m, 2560 + 1440, 0).is_none());
        assert!(monitor_at(&m, 100, 1500).is_none());
    }

    #[test]
    fn transforms_swap() {
        let mut m = Monitor {
            name: "X".into(),
            x: 0,
            y: 0,
            width: 1920,
            height: 1080,
            scale: 1.0,
            transform: 0,
            focused: false,
        };
        for t in 0..8u8 {
            m.transform = t;
            let expect = if t % 2 == 1 { (1080, 1920) } else { (1920, 1080) };
            assert_eq!(m.logical_size(), expect, "transform {t}");
        }
        m.transform = 0;
        m.scale = 0.0; // bogus scale → treated as 1
        assert_eq!(m.logical_size(), (1920, 1080));
        m.scale = 1.25;
        assert_eq!(m.logical_size(), (1536, 864));
    }

    #[test]
    fn anchor() {
        let m = parse_monitors(MONITORS).unwrap();
        let a = anchor_for(CursorPos { x: 2600, y: 300 }, &m).unwrap();
        assert_eq!(a.monitor.as_deref(), Some("HDMI-A-1"));
        assert_eq!((a.x, a.y, a.monitor_width, a.monitor_height), (40, 300, 1440, 2560));
        // Outside every monitor → focused one, clamped.
        let a = anchor_for(CursorPos { x: 100, y: 5000 }, &m).unwrap();
        assert_eq!(a.monitor.as_deref(), Some("DP-1"));
        assert_eq!((a.x, a.y), (100, 1439));
        assert!(anchor_for(CursorPos { x: 0, y: 0 }, &[]).is_none());
    }

    #[test]
    fn hotkeys_and_requests() {
        assert_eq!(split_hotkey("CTRL, D"), Some(("CTRL".into(), "D".into())));
        assert_eq!(split_hotkey("CTRL  ALT ,  D "), Some(("CTRL ALT".into(), "D".into())));
        assert_eq!(split_hotkey(", F5"), Some(("".into(), "F5".into())));
        assert_eq!(split_hotkey("CTRL D"), None);
        assert_eq!(split_hotkey("CTRL,"), None);
        assert_eq!(
            sendshortcut_request("CTRL ALT", "C", "0x5a1b2c3d4e50"),
            "dispatch sendshortcut CTRL ALT, C, address:0x5a1b2c3d4e50"
        );
        assert_eq!(
            sendshortcut_request("", "F5", "5a1b"),
            "dispatch sendshortcut , F5, address:0x5a1b"
        );
    }

    #[test]
    fn socket_paths() {
        let c = socket_candidates(Some(Path::new("/run/user/1000")), "abc_123");
        assert_eq!(
            c,
            vec![
                PathBuf::from("/run/user/1000/hypr/abc_123/.socket.sock"),
                PathBuf::from("/tmp/hypr/abc_123/.socket.sock"),
            ]
        );
        assert_eq!(socket_candidates(None, "s"), vec![PathBuf::from("/tmp/hypr/s/.socket.sock")]);
    }

    /// Fake Hyprland: answers each connection from a closure, records requests.
    async fn fake_hypr(
        dir: &Path,
        answer: impl Fn(&str) -> String + Send + 'static,
    ) -> (Hypr, tokio::sync::mpsc::UnboundedReceiver<String>) {
        let path = dir.join(".socket.sock");
        let listener = tokio::net::UnixListener::bind(&path).unwrap();
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
        tokio::spawn(async move {
            loop {
                let Ok((mut s, _)) = listener.accept().await else { break };
                let mut buf = vec![0u8; 4096];
                // Like Hyprland: one read, answer, close.
                let n = s.read(&mut buf).await.unwrap();
                let req = String::from_utf8_lossy(&buf[..n]).into_owned();
                let reply = answer(&req);
                let _ = tx.send(req);
                s.write_all(reply.as_bytes()).await.unwrap();
            }
        });
        (Hypr::with_socket(path), rx)
    }

    #[tokio::test]
    async fn client_roundtrip() {
        let dir = tempfile::tempdir().unwrap();
        let (h, mut rx) = fake_hypr(dir.path(), |req| match req {
            "j/activewindow" => ACTIVE_NEW.to_string(),
            "j/cursorpos" => r#"{"x": 5, "y": 6}"#.to_string(),
            "j/monitors" => MONITORS.to_string(),
            r if r.starts_with("dispatch submap") => "ok".to_string(),
            "reload" => "ok".to_string(),
            _ => "Invalid dispatcher".to_string(),
        })
        .await;
        let w = h.active_window().await.unwrap().unwrap();
        assert_eq!(w.class, "steam_app_2694490");
        assert_eq!(rx.recv().await.unwrap(), "j/activewindow");
        assert_eq!(h.cursor_pos().await.unwrap(), CursorPos { x: 5, y: 6 });
        assert_eq!(h.monitors().await.unwrap().len(), 2);
        h.submap("poe-pc").await.unwrap();
        rx.recv().await.unwrap();
        rx.recv().await.unwrap();
        assert_eq!(rx.recv().await.unwrap(), "dispatch submap poe-pc");
        h.reload().await.unwrap();
        assert_eq!(rx.recv().await.unwrap(), "reload");
        let err = h.send_shortcut("CTRL ALT", "C", "0x1").await.unwrap_err();
        assert!(matches!(err, HyprError::Refused { .. }), "{err}");
        assert_eq!(rx.recv().await.unwrap(), "dispatch sendshortcut CTRL ALT, C, address:0x1");
    }

    #[tokio::test]
    async fn missing_socket_is_io_error() {
        let dir = tempfile::tempdir().unwrap();
        let h = Hypr::with_socket(dir.path().join("nope.sock"));
        assert!(matches!(h.active_window().await, Err(HyprError::Io { .. })));
    }
}
