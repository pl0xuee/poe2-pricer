//! Hyprland IPC over $XDG_RUNTIME_DIR/hypr/$HYPRLAND_INSTANCE_SIGNATURE/.socket.sock
//! (fallback /tmp/hypr/... for older Hyprland). Requests: "j/activewindow", "j/cursorpos",
//! "j/monitors", "j/version" and dispatches.
//!
//! Dispatch syntax depends on the Hyprland version (`Flavor`). Up to 0.56 (hyprlang config)
//! the IPC takes "dispatch submap poe2-pricer" / "dispatch sendshortcut CTRL ALT, C, address:0x...".
//! From 0.57 on (Lua-only config) `dispatch X` evaluates `return hl.dispatch(X)` as Lua, so
//! the request is `dispatch hl.dsp.submap("poe2-pricer")` etc. The flavor is detected once per
//! client from `j/version`; a hyprlang dispatch answered with Hyprland's "syntax might need to
//! be updated" hint switches to Lua and is retried.
//!
//! One connection per request: connect, write the request, read the reply to EOF (Hyprland
//! closes the connection after answering).

use crate::keycombo::KeyCombo;
use crate::protocol::Anchor;
use serde::{Deserialize, Deserializer};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU8, Ordering};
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
    Some(Anchor { monitor: Some(m.name.clone()), x: lx, y: ly, monitor_width: w, monitor_height: h })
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

/// Split a hotkey into Hyprland (mods, key). The "MODS, KEY" form (e.g. "CTRL ALT, D" or
/// ", F5") is taken as written; "Ctrl+Alt+D" becomes ("CTRL ALT", "D"). None when the hotkey
/// is in neither form.
pub fn split_hotkey(hotkey: &str) -> Option<(String, String)> {
    let Some((mods, key)) = hotkey.split_once(',') else {
        let combo: KeyCombo = hotkey.parse().ok()?;
        return split_hotkey(&combo.hyprlang());
    };
    let key = key.trim();
    if key.is_empty() || key.contains(',') {
        return None;
    }
    Some((mods.split_whitespace().collect::<Vec<_>>().join(" "), key.to_string()))
}

fn normalize_address(address: &str) -> String {
    let addr = address.trim();
    if addr.starts_with("0x") { addr.to_string() } else { format!("0x{addr}") }
}

/// Text of a hyprlang `sendshortcut` dispatch: "dispatch sendshortcut CTRL ALT, C, address:0x...".
pub fn sendshortcut_request(mods: &str, key: &str, address: &str) -> String {
    format!("dispatch sendshortcut {}, {}, address:{}", mods.trim(), key.trim(), normalize_address(address))
}

/// Config and dispatch language of the running Hyprland.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Flavor {
    /// hyprlang `hyprland.conf`, `dispatch <name> <args>` (Hyprland up to 0.56).
    Hyprlang,
    /// Lua `hyprland.lua`, `dispatch <lua expression>` (Hyprland 0.57 and later).
    Lua,
}

/// First Hyprland version that only understands Lua (config and IPC dispatch).
pub const LUA_ONLY_SINCE: (u32, u32) = (0, 57);

/// Part of Hyprland's reply when a dispatch is not valid Lua on a Lua-config Hyprland.
pub const LUA_SYNTAX_HINT: &str = "syntax might need to be updated";

/// (major, minor, patch) from a `j/version` reply: the "version" field ("0.57.2"), or the
/// git "tag" ("v0.45.0-b") on versions without it.
pub fn parse_version(reply: &str) -> Option<(u32, u32, u32)> {
    let v: serde_json::Value = serde_json::from_str(reply.trim()).ok()?;
    let field = |k: &str| v.get(k).and_then(|s| s.as_str()).map(str::trim).filter(|s| !s.is_empty());
    let text = field("version").or_else(|| field("tag"))?;
    let mut nums = text
        .trim_start_matches('v')
        .split(|c: char| !c.is_ascii_digit())
        .take(3)
        .map(|n| n.parse::<u32>().ok());
    let major = nums.next()??;
    let minor = nums.next()??;
    let patch = nums.next().flatten().unwrap_or(0);
    Some((major, minor, patch))
}

pub fn flavor_for_version(v: (u32, u32, u32)) -> Flavor {
    if (v.0, v.1) >= LUA_ONLY_SINCE { Flavor::Lua } else { Flavor::Hyprlang }
}

/// A Lua string literal for `s` (double quotes, backslash escapes).
pub fn lua_str(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for c in s.chars() {
        match c {
            '\\' => out.push_str(r"\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str(r"\n"),
            '\r' => out.push_str(r"\r"),
            '\t' => out.push_str(r"\t"),
            c if (c as u32) < 0x20 || c as u32 == 0x7f => out.push_str(&format!("\\{:03}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// A dispatch used by the daemon and setup, independent of the dispatch language.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Dispatch<'a> {
    /// Enter a submap; "reset" leaves any submap.
    Submap(&'a str),
    /// Send a key combo to the window with this address.
    SendShortcut { mods: &'a str, key: &'a str, address: &'a str },
    /// Run a shell command.
    Exec(&'a str),
}

impl Dispatch<'_> {
    /// The IPC request text in `flavor` syntax.
    pub fn request(&self, flavor: Flavor) -> String {
        match (flavor, *self) {
            (Flavor::Hyprlang, Dispatch::Submap(name)) => format!("dispatch submap {}", name.trim()),
            (Flavor::Hyprlang, Dispatch::SendShortcut { mods, key, address }) => {
                sendshortcut_request(mods, key, address)
            }
            (Flavor::Hyprlang, Dispatch::Exec(cmd)) => format!("dispatch exec {}", cmd.trim()),
            (Flavor::Lua, Dispatch::Submap(name)) => {
                format!("dispatch hl.dsp.submap({})", lua_str(name.trim()))
            }
            (Flavor::Lua, Dispatch::SendShortcut { mods, key, address }) => format!(
                "dispatch hl.dsp.send_shortcut({{mods = {}, key = {}, window = {}}})",
                lua_str(&mods.split_whitespace().collect::<Vec<_>>().join(" ")),
                lua_str(key.trim()),
                lua_str(&format!("address:{}", normalize_address(address)))
            ),
            (Flavor::Lua, Dispatch::Exec(cmd)) => {
                format!("dispatch hl.dsp.exec_cmd({})", lua_str(cmd.trim()))
            }
        }
    }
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

const FLAVOR_UNKNOWN: u8 = 0;
const FLAVOR_HYPRLANG: u8 = 1;
const FLAVOR_LUA: u8 = 2;

/// Hyprland request-socket client. Cheap to clone; clones share the detected `Flavor`.
#[derive(Debug, Clone)]
pub struct Hypr {
    socket: PathBuf,
    flavor: Arc<AtomicU8>,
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
        Ok(Self::with_socket(socket))
    }

    pub fn with_socket(socket: impl Into<PathBuf>) -> Self {
        Self { socket: socket.into(), flavor: Arc::new(AtomicU8::new(FLAVOR_UNKNOWN)) }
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

    fn set_flavor(&self, f: Flavor) {
        let v = match f {
            Flavor::Hyprlang => FLAVOR_HYPRLANG,
            Flavor::Lua => FLAVOR_LUA,
        };
        self.flavor.store(v, Ordering::Relaxed);
    }

    /// Dispatch language of the running Hyprland, detected once from `j/version`. An
    /// unreadable version means hyprlang; when the request itself fails hyprlang is assumed
    /// for now and detection is retried next time.
    pub async fn flavor(&self) -> Flavor {
        match self.flavor.load(Ordering::Relaxed) {
            FLAVOR_HYPRLANG => return Flavor::Hyprlang,
            FLAVOR_LUA => return Flavor::Lua,
            _ => {}
        }
        let reply = match self.request("j/version").await {
            Ok(r) => r,
            Err(e) => {
                tracing::debug!("cannot read the Hyprland version: {e}");
                return Flavor::Hyprlang;
            }
        };
        let f = match parse_version(&reply) {
            Some(v) => {
                let f = flavor_for_version(v);
                tracing::debug!("Hyprland {}.{}.{}: {f:?} dispatch syntax", v.0, v.1, v.2);
                f
            }
            None => Flavor::Hyprlang,
        };
        self.set_flavor(f);
        f
    }

    /// Run a dispatch in the running Hyprland's syntax. A hyprlang dispatch refused with the
    /// Lua hint (or a Lua one refused as an invalid dispatcher) is retried in the other
    /// syntax, which is then remembered.
    pub async fn dispatch(&self, d: Dispatch<'_>) -> Result<(), HyprError> {
        let flavor = self.flavor().await;
        let err = match self.expect_ok(&d.request(flavor)).await {
            Ok(()) => return Ok(()),
            Err(e) => e,
        };
        let other = match (&err, flavor) {
            (HyprError::Refused { reply, .. }, Flavor::Hyprlang) if reply.contains(LUA_SYNTAX_HINT) => {
                Flavor::Lua
            }
            (HyprError::Refused { reply, .. }, Flavor::Lua) if reply.starts_with("Invalid dispatcher") => {
                Flavor::Hyprlang
            }
            _ => return Err(err),
        };
        tracing::debug!("{err}; retrying as {other:?}");
        self.expect_ok(&d.request(other)).await?;
        self.set_flavor(other);
        Ok(())
    }

    /// Send a key combo to a specific window (`sendshortcut` / `hl.dsp.send_shortcut`).
    pub async fn send_shortcut(&self, mods: &str, key: &str, address: &str) -> Result<(), HyprError> {
        self.dispatch(Dispatch::SendShortcut { mods, key, address }).await
    }

    /// Enter a submap; "reset" leaves any submap.
    pub async fn submap(&self, name: &str) -> Result<(), HyprError> {
        self.dispatch(Dispatch::Submap(name)).await
    }

    /// Run a shell command through Hyprland (`exec` / `hl.dsp.exec_cmd`).
    pub async fn exec(&self, cmd: &str) -> Result<(), HyprError> {
        self.dispatch(Dispatch::Exec(cmd)).await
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
        assert_eq!(split_hotkey("Ctrl+Alt+d"), Some(("CTRL ALT".into(), "D".into())));
        assert_eq!(split_hotkey("F5"), Some(("".into(), "F5".into())));
        assert_eq!(split_hotkey("Ctrl+"), None);
        assert_eq!(
            sendshortcut_request("CTRL ALT", "C", "0x5a1b2c3d4e50"),
            "dispatch sendshortcut CTRL ALT, C, address:0x5a1b2c3d4e50"
        );
        assert_eq!(sendshortcut_request("", "F5", "5a1b"), "dispatch sendshortcut , F5, address:0x5a1b");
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
        h.submap("poe2-pricer").await.unwrap();
        rx.recv().await.unwrap();
        rx.recv().await.unwrap();
        // First dispatch detects the version (unreadable here → hyprlang, remembered).
        assert_eq!(rx.recv().await.unwrap(), "j/version");
        assert_eq!(rx.recv().await.unwrap(), "dispatch submap poe2-pricer");
        h.reload().await.unwrap();
        assert_eq!(rx.recv().await.unwrap(), "reload");
        let err = h.send_shortcut("CTRL ALT", "C", "0x1").await.unwrap_err();
        assert!(matches!(err, HyprError::Refused { .. }), "{err}");
        assert_eq!(rx.recv().await.unwrap(), "dispatch sendshortcut CTRL ALT, C, address:0x1");
    }

    /// What Hyprland 0.57.2 answers to a hyprlang dispatch (src/ipc/s1/Commands.cpp).
    const LUA_REFUSAL: &str = "error: [string \"return hl.dispatch(submap poe2-pricer)\"]:1: ')' expected near 'poe'\n\n → Note: dispatch in lua is a shorthand for hl.dispatch(...), your syntax might need to be updated.";

    /// Fake Hyprland 0.57: only Lua dispatches are accepted.
    fn lua_hyprland(version_reply: &'static str) -> impl Fn(&str) -> String + Send + 'static {
        move |req: &str| match req {
            "j/version" => version_reply.to_string(),
            r if r.starts_with("dispatch hl.dsp.") => "ok".to_string(),
            r if r.starts_with("dispatch ") => LUA_REFUSAL.to_string(),
            _ => "unknown request".to_string(),
        }
    }

    #[test]
    fn versions_and_flavors() {
        let v057 =
            r#"{"branch": "", "commit": "abc", "version": "0.57.2", "dirty": false, "tag": "v0.57.2"}"#;
        assert_eq!(parse_version(v057), Some((0, 57, 2)));
        assert_eq!(parse_version(r#"{"tag": "v0.45.0-b", "commit": "x"}"#), Some((0, 45, 0)));
        assert_eq!(parse_version(r#"{"version": "", "tag": "v0.54.3"}"#), Some((0, 54, 3)));
        assert_eq!(parse_version(r#"{"version": "1.0"}"#), Some((1, 0, 0)));
        assert_eq!(parse_version("unknown request"), None);
        assert_eq!(parse_version(r#"{"tag": "unknown"}"#), None);
        assert_eq!(flavor_for_version((0, 56, 9)), Flavor::Hyprlang);
        assert_eq!(flavor_for_version((0, 57, 0)), Flavor::Lua);
        assert_eq!(flavor_for_version((1, 2, 0)), Flavor::Lua);
    }

    #[test]
    fn lua_requests_are_quoted() {
        assert_eq!(lua_str(r#"a "b" \c"#), r#""a \"b\" \\c""#);
        assert_eq!(lua_str("x\ny\u{1}"), r#""x\ny\001""#);
        assert_eq!(
            Dispatch::Submap("poe2-pricer").request(Flavor::Lua),
            r#"dispatch hl.dsp.submap("poe2-pricer")"#
        );
        assert_eq!(Dispatch::Submap("reset").request(Flavor::Hyprlang), "dispatch submap reset");
        assert_eq!(
            Dispatch::SendShortcut { mods: "CTRL  ALT", key: "C", address: "5a1b" }.request(Flavor::Lua),
            r#"dispatch hl.dsp.send_shortcut({mods = "CTRL ALT", key = "C", window = "address:0x5a1b"})"#
        );
        assert_eq!(
            Dispatch::Exec("'/a b/poe2-pricer' daemon").request(Flavor::Lua),
            r#"dispatch hl.dsp.exec_cmd("'/a b/poe2-pricer' daemon")"#
        );
        assert_eq!(
            Dispatch::Exec("poe2-pricer daemon").request(Flavor::Hyprlang),
            "dispatch exec poe2-pricer daemon"
        );
    }

    #[tokio::test]
    async fn hyprland_057_gets_lua_dispatches() {
        let dir = tempfile::tempdir().unwrap();
        let (h, mut rx) =
            fake_hypr(dir.path(), lua_hyprland(r#"{"version": "0.57.2", "tag": "v0.57.2"}"#)).await;
        h.submap("poe2-pricer").await.unwrap();
        assert_eq!(rx.recv().await.unwrap(), "j/version");
        assert_eq!(rx.recv().await.unwrap(), r#"dispatch hl.dsp.submap("poe2-pricer")"#);
        h.send_shortcut("CTRL ALT", "C", "0x5a1b").await.unwrap();
        assert_eq!(
            rx.recv().await.unwrap(),
            r#"dispatch hl.dsp.send_shortcut({mods = "CTRL ALT", key = "C", window = "address:0x5a1b"})"#
        );
        h.exec("poe2-pricer daemon").await.unwrap();
        assert_eq!(rx.recv().await.unwrap(), r#"dispatch hl.dsp.exec_cmd("poe2-pricer daemon")"#);
        // Clones share the detected flavor: no second version request.
        h.clone().submap("reset").await.unwrap();
        assert_eq!(rx.recv().await.unwrap(), r#"dispatch hl.dsp.submap("reset")"#);
    }

    #[tokio::test]
    async fn lua_hint_switches_syntax_when_version_is_unknown() {
        let dir = tempfile::tempdir().unwrap();
        // A build whose version can't be read: hyprlang first, then Lua after the hint.
        let (h, mut rx) = fake_hypr(dir.path(), lua_hyprland("garbage")).await;
        h.send_shortcut("CTRL", "D", "0xf1").await.unwrap();
        assert_eq!(rx.recv().await.unwrap(), "j/version");
        assert_eq!(rx.recv().await.unwrap(), "dispatch sendshortcut CTRL, D, address:0xf1");
        assert_eq!(
            rx.recv().await.unwrap(),
            r#"dispatch hl.dsp.send_shortcut({mods = "CTRL", key = "D", window = "address:0xf1"})"#
        );
        assert_eq!(h.flavor().await, Flavor::Lua);
        h.submap("poe2-pricer").await.unwrap();
        assert_eq!(rx.recv().await.unwrap(), r#"dispatch hl.dsp.submap("poe2-pricer")"#);
    }

    #[tokio::test]
    async fn lua_refusal_without_retry_is_an_error() {
        let dir = tempfile::tempdir().unwrap();
        // Lua Hyprland where the dispatcher itself fails (e.g. window gone).
        let (h, _rx) = fake_hypr(dir.path(), |req: &str| match req {
            "j/version" => r#"{"version": "0.57.2"}"#.to_string(),
            _ => "warning: ?:?: send_shortcut: window not found".to_string(),
        })
        .await;
        let err = h.send_shortcut("CTRL ALT", "C", "0x1").await.unwrap_err();
        assert!(
            matches!(&err, HyprError::Refused { reply, .. } if reply.contains("window not found")),
            "{err}"
        );
    }

    #[tokio::test]
    async fn missing_socket_is_io_error() {
        let dir = tempfile::tempdir().unwrap();
        let h = Hypr::with_socket(dir.path().join("nope.sock"));
        assert!(matches!(h.active_window().await, Err(HyprError::Io { .. })));
    }
}
