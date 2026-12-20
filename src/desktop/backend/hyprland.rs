//! Hyprland: focus, cursor, key presses, submaps and exec through the request socket; the
//! clipboard through wl-clipboard-rs. Hotkeys are binds in the Hyprland config
//! (`poe2-pricer setup`), so there is no daemon-side hotkey source.

use super::{
    Backend, BackendError, BackendResult, BoxFuture, Capabilities, Clipboard, DesktopKind, Focus,
    HotkeySource, Keys, Modal, Mode, Opener, OverlayKind, Pointer, WindowInfo, WindowRef,
};
use crate::desktop::hypr::{self, ActiveWindow, Hypr, HyprError};
use crate::desktop::{clip, setup};
use crate::keycombo::KeyCombo;
use crate::protocol::Anchor;
use std::sync::Arc;

/// Submap while a price card is shown (written by `poe2-pricer setup`).
pub const SUBMAP: &str = "poe2-pricer";
/// Submap while the details view has the keyboard: only the mouse-click and hotkey binds.
pub const SUBMAP_DETAILS: &str = "poe2-pricer-details";

/// What Hyprland can do for the daemon.
pub const CAPABILITIES: Capabilities = Capabilities {
    modal_keys: true,
    click_outside: true,
    cursor: true,
    overlay: OverlayKind::LayerShell,
    copy_needs_consent: false,
    can_forward: true,
};

/// The Hyprland session of this process (`HYPRLAND_INSTANCE_SIGNATURE`). When it can't be
/// found every call fails with the reason.
pub fn backend() -> Backend {
    let hypr = Hypr::from_env().map_err(|e| e.to_string());
    if let Err(e) = &hypr {
        tracing::warn!("{e}; hotkey checks will not work");
    }
    with_hypr(hypr)
}

/// Backend for this Hyprland client (or for the reason there is none).
pub fn with_hypr(hypr: Result<Hypr, String>) -> Backend {
    let h = Arc::new(HyprlandBackend { hypr });
    Backend {
        desktop: DesktopKind::Hyprland,
        caps: CAPABILITIES,
        focus: h.clone(),
        pointer: h.clone(),
        keys: h.clone(),
        clipboard: Arc::new(WaylandClipboard),
        modal: h.clone(),
        hotkeys: h.clone(),
        opener: h,
    }
}

struct HyprlandBackend {
    hypr: Result<Hypr, String>,
}

impl HyprlandBackend {
    fn hypr(&self) -> BackendResult<&Hypr> {
        self.hypr.as_ref().map_err(|e| BackendError::Failed(e.clone()))
    }
}

fn failed(e: HyprError) -> BackendError {
    BackendError::Failed(e.to_string())
}

/// The window as the backends describe it.
pub fn window_info(w: ActiveWindow) -> WindowInfo {
    WindowInfo { id: WindowRef::Hypr(w.address), class: w.class, title: w.title, xwayland: w.xwayland }
}

/// Submap name for a mode.
pub fn submap_for(mode: Mode) -> &'static str {
    match mode {
        Mode::Off => "reset",
        Mode::Card => SUBMAP,
        Mode::Details => SUBMAP_DETAILS,
    }
}

impl Focus for HyprlandBackend {
    fn focused(&self) -> BoxFuture<'_, BackendResult<Option<WindowInfo>>> {
        Box::pin(async move {
            let w = self.hypr()?.active_window().await.map_err(failed)?;
            Ok(w.map(window_info))
        })
    }
}

impl Pointer for HyprlandBackend {
    fn anchor(&self) -> BoxFuture<'_, Option<Anchor>> {
        Box::pin(async move {
            let h = match self.hypr() {
                Ok(h) => h,
                Err(e) => {
                    tracing::warn!("cursor position unknown: {e}");
                    return None;
                }
            };
            let (cursor, monitors) = match tokio::join!(h.cursor_pos(), h.monitors()) {
                (Ok(c), Ok(m)) => (c, m),
                (Err(e), _) | (_, Err(e)) => {
                    tracing::warn!("cursor position unknown: {e}");
                    return None;
                }
            };
            hypr::anchor_for(cursor, &monitors)
        })
    }
}

impl Keys for HyprlandBackend {
    fn send<'a>(&'a self, combo: &'a KeyCombo, target: &'a WindowRef) -> BoxFuture<'a, BackendResult<()>> {
        Box::pin(async move {
            let WindowRef::Hypr(address) = target else {
                return Err(BackendError::Failed(format!("{target:?} is not a Hyprland window")));
            };
            let (mods, key) = hypr::split_hotkey(&combo.hyprlang())
                .ok_or_else(|| BackendError::Failed(format!("cannot send {combo} through Hyprland")))?;
            self.hypr()?.send_shortcut(&mods, &key, address).await.map_err(failed)
        })
    }
}

impl Modal for HyprlandBackend {
    fn set(&self, mode: Mode) -> BoxFuture<'_, BackendResult<()>> {
        Box::pin(async move { self.hypr()?.submap(submap_for(mode)).await.map_err(failed) })
    }
}

impl HotkeySource for HyprlandBackend {}

impl Opener for HyprlandBackend {
    /// Through Hyprland's exec, so the browser belongs to the session and not to the
    /// daemon's service; `xdg-open` directly when that fails.
    fn open_url<'a>(&'a self, url: &'a str) -> BoxFuture<'a, BackendResult<()>> {
        Box::pin(async move {
            let cmd = format!("xdg-open {}", setup::shell_quote(url));
            match self.hypr() {
                Ok(h) => match h.exec(&cmd).await {
                    Ok(()) => return Ok(()),
                    Err(e) => tracing::debug!("exec through Hyprland failed ({e}); running xdg-open"),
                },
                Err(e) => tracing::debug!("{e}; running xdg-open"),
            }
            super::xdg_open(url)
        })
    }
}

/// The Wayland clipboard (wl-clipboard-rs).
struct WaylandClipboard;

fn clip_failed(e: clip::ClipError) -> BackendError {
    BackendError::Failed(e.to_string())
}

impl Clipboard for WaylandClipboard {
    fn read(&self) -> BoxFuture<'_, BackendResult<Option<String>>> {
        Box::pin(async { clip::read_text().await.map_err(clip_failed) })
    }
    fn write(&self, text: String) -> BoxFuture<'_, BackendResult<()>> {
        Box::pin(async { clip::write_text(text).await.map_err(clip_failed) })
    }
    fn clear(&self) -> BoxFuture<'_, BackendResult<()>> {
        Box::pin(async { clip::clear().await.map_err(clip_failed) })
    }
    fn wait_for_item<'a>(&'a self, header: &'a str) -> BoxFuture<'a, BackendResult<Option<String>>> {
        Box::pin(async move {
            clip::wait_for_item(header, clip::ITEM_TIMEOUT, clip::ITEM_POLL).await.map_err(clip_failed)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::UnixListener;

    /// A Hyprland request socket that records requests and answers with `reply(request)`.
    fn fake_hypr(
        dir: &std::path::Path,
        reply: fn(&str) -> String,
    ) -> (Hypr, tokio::sync::mpsc::UnboundedReceiver<String>) {
        let path = dir.join(".socket.sock");
        let listener = UnixListener::bind(&path).unwrap();
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
        tokio::spawn(async move {
            while let Ok((mut s, _)) = listener.accept().await {
                let mut buf = Vec::new();
                let mut chunk = [0u8; 4096];
                let n = s.read(&mut chunk).await.unwrap();
                buf.extend_from_slice(&chunk[..n]);
                let req = String::from_utf8(buf).unwrap();
                let _ = s.write_all(reply(&req).as_bytes()).await;
                let _ = tx.send(req);
            }
        });
        (Hypr::with_socket(path), rx)
    }

    fn answer(req: &str) -> String {
        match req {
            "j/version" => r#"{"version": "0.57.2"}"#.into(),
            "j/activewindow" => r#"{"address": "0xa1", "class": "steam_app_2694490",
                "title": "Path of Exile 2", "initialClass": "steam_app_2694490",
                "initialTitle": "Path of Exile 2", "at": [0, 0], "size": [2560, 1440],
                "fullscreen": 0, "xwayland": true, "pid": 7, "monitor": 0}"#
                .into(),
            _ => "ok".into(),
        }
    }

    #[tokio::test]
    async fn backend_speaks_hyprland_ipc() {
        let dir = tempfile::tempdir().unwrap();
        let (h, mut seen) = fake_hypr(dir.path(), answer);
        let b = with_hypr(Ok(h));
        assert_eq!(b.desktop, DesktopKind::Hyprland);
        let w = b.focus.focused().await.unwrap().unwrap();
        assert_eq!(w.id, WindowRef::Hypr("0xa1".into()));
        assert!(w.xwayland);
        assert_eq!(seen.recv().await.unwrap(), "j/activewindow");
        b.keys.send(&super::super::copy_combo(), &w.id).await.unwrap();
        b.modal.set(Mode::Card).await.unwrap();
        b.modal.set(Mode::Off).await.unwrap();
        let mut requests = Vec::new();
        while let Ok(r) = seen.try_recv() {
            requests.push(r);
        }
        assert_eq!(
            requests,
            [
                "j/version",
                r#"dispatch hl.dsp.send_shortcut({mods = "CTRL ALT", key = "C", window = "address:0xa1"})"#,
                r#"dispatch hl.dsp.submap("poe2-pricer")"#,
                r#"dispatch hl.dsp.submap("reset")"#,
            ]
        );
    }

    #[tokio::test]
    async fn missing_session_explains_itself() {
        let b = with_hypr(Err("Hyprland is not running".into()));
        let err = b.focus.focused().await.unwrap_err();
        assert_eq!(err, BackendError::Failed("Hyprland is not running".into()));
        assert_eq!(b.pointer.anchor().await, None);
        let w = WindowRef::X11(5);
        assert!(b.keys.send(&super::super::copy_combo(), &w).await.is_err());
    }

    #[test]
    fn modes_map_to_submaps() {
        assert_eq!(submap_for(Mode::Off), "reset");
        assert_eq!(submap_for(Mode::Card), "poe2-pricer");
        assert_eq!(submap_for(Mode::Details), "poe2-pricer-details");
    }
}
