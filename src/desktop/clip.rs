//! Clipboard via wl-clipboard-rs (wlr-data-control). The crate's API is blocking, so every call
//! runs on tokio's blocking pool (`spawn_blocking`).
//!
//! "Empty" conditions (no seats, empty clipboard, no text MIME type) are reported as `None`,
//! not as errors.
//!
//! Also copy-watch (`trigger_mode = "copy"`): [`CopyWatch`] starts a check whenever item text
//! lands on any [`Clipboard`], and [`CopyFilter`] decides which texts count.
//! [`WlClipboard::watch`] follows the data-control selection events, so it sees every copy,
//! the same text again included.

use crate::desktop::backend::{BackendError, BackendResult, BoxFuture, ClipContent, Clipboard, HotkeySource};
use crate::desktop::daemon::CLIPBOARD_SENTINEL;
use crate::protocol::Command;
use std::collections::HashSet;
use std::future::Future;
use std::io::Read;
use std::os::fd::OwnedFd;
use std::sync::Arc;
use std::time::Duration;
use tokio::io::AsyncReadExt;
use tokio::sync::mpsc;
use tokio::time::Instant;
use wl_clipboard_rs::watch::{ClipboardEvent, Watcher};
use wl_clipboard_rs::{copy, paste, utils, watch};

/// Default wait for the game to fill the clipboard after the copy keystroke.
pub const ITEM_TIMEOUT: Duration = Duration::from_millis(400);
/// Default poll interval while waiting.
pub const ITEM_POLL: Duration = Duration::from_millis(15);
/// Copy-watch ignores the item it just checked when it is copied again within this time.
pub const COPY_DEBOUNCE: Duration = Duration::from_secs(1);
/// Toast when `restore_clipboard` could not put the old clipboard back.
pub const NOT_RESTORED: &str = "Clipboard not restored: it held an image or files";
/// Upper bound for reading the clipboard once (the owner writes into a pipe; a hung owner
/// must not hang the caller).
const READ_TIMEOUT: Duration = Duration::from_millis(500);

#[derive(Debug, thiserror::Error)]
pub enum ClipError {
    #[error("clipboard paste failed: {0}")]
    Paste(String),
    #[error("clipboard copy failed: {0}")]
    Copy(String),
    #[error("reading the clipboard timed out")]
    Timeout,
    #[error("clipboard worker failed: {0}")]
    Join(String),
}

fn read_text_blocking() -> Result<Option<String>, ClipError> {
    let res =
        paste::get_contents(paste::ClipboardType::Regular, paste::Seat::Unspecified, paste::MimeType::Text);
    match res {
        Ok((mut pipe, _mime)) => {
            let mut buf = Vec::new();
            pipe.read_to_end(&mut buf).map_err(|e| ClipError::Paste(e.to_string()))?;
            Ok(Some(String::from_utf8_lossy(&buf).into_owned()))
        }
        Err(paste::Error::NoSeats | paste::Error::ClipboardEmpty | paste::Error::NoMimeType) => Ok(None),
        Err(e) => Err(ClipError::Paste(e.to_string())),
    }
}

/// Read the regular clipboard as text. `None` = empty / no text.
pub async fn read_text() -> Result<Option<String>, ClipError> {
    let task = tokio::task::spawn_blocking(read_text_blocking);
    match tokio::time::timeout(READ_TIMEOUT, task).await {
        Err(_) => Err(ClipError::Timeout),
        Ok(Err(e)) => Err(ClipError::Join(e.to_string())),
        Ok(Ok(r)) => r,
    }
}

fn mime_types_blocking() -> Result<HashSet<String>, ClipError> {
    match paste::get_mime_types(paste::ClipboardType::Regular, paste::Seat::Unspecified) {
        Ok(types) => Ok(types),
        Err(paste::Error::NoSeats | paste::Error::ClipboardEmpty) => Ok(HashSet::new()),
        Err(e) => Err(ClipError::Paste(e.to_string())),
    }
}

/// What the regular clipboard holds: empty, text, or only other types (images, files).
pub async fn content() -> Result<ClipContent, ClipError> {
    let task = tokio::task::spawn_blocking(mime_types_blocking);
    let types = match tokio::time::timeout(READ_TIMEOUT, task).await {
        Err(_) => return Err(ClipError::Timeout),
        Ok(Err(e)) => return Err(ClipError::Join(e.to_string())),
        Ok(Ok(r)) => r?,
    };
    if types.is_empty() {
        return Ok(ClipContent::Empty);
    }
    if !types.iter().any(|t| utils::is_text(t)) {
        return Ok(ClipContent::Other);
    }
    Ok(read_text().await?.map_or(ClipContent::Empty, ClipContent::Text))
}

/// Clear the regular clipboard (all seats).
pub async fn clear() -> Result<(), ClipError> {
    let task =
        tokio::task::spawn_blocking(|| match copy::clear(copy::ClipboardType::Regular, copy::Seat::All) {
            Ok(()) | Err(copy::Error::NoSeats) => Ok(()),
            Err(e) => Err(ClipError::Copy(e.to_string())),
        });
    task.await.map_err(|e| ClipError::Join(e.to_string()))?
}

/// Put text on the regular clipboard (all seats). wl-clipboard-rs serves paste requests from
/// a background thread until another client takes the selection.
pub async fn write_text(text: String) -> Result<(), ClipError> {
    let task = tokio::task::spawn_blocking(move || {
        let opts = copy::Options::new();
        match opts.copy(copy::Source::Bytes(text.into_bytes().into()), copy::MimeType::Text) {
            Ok(()) | Err(copy::Error::NoSeats) => Ok(()),
            Err(e) => Err(ClipError::Copy(e.to_string())),
        }
    });
    task.await.map_err(|e| ClipError::Join(e.to_string()))?
}

/// If `text` (after a leading BOM and whitespace) starts with `header`, return that trimmed
/// text.
pub fn match_item_header<'a>(text: &'a str, header: &str) -> Option<&'a str> {
    let t = text.trim_start_matches(|c: char| c == '\u{feff}' || c.is_whitespace());
    let header = header.trim();
    if !header.is_empty() && t.starts_with(header) { Some(t) } else { None }
}

/// Poll `read` until it yields text starting with `header` or `timeout` elapses.
///
/// Returns `Ok(Some(text))` on success, `Ok(None)` on timeout, and `Err` only when every read
/// failed with a real error (e.g. the compositor lacks data-control), so the caller can tell
/// "nothing under the cursor" from "clipboard unusable".
pub async fn wait_for_item_with<F, Fut>(
    mut read: F,
    header: &str,
    timeout: Duration,
    poll: Duration,
) -> Result<Option<String>, ClipError>
where
    F: FnMut() -> Fut,
    Fut: Future<Output = Result<Option<String>, ClipError>>,
{
    let deadline = tokio::time::Instant::now() + timeout;
    let mut last_err: Option<ClipError> = None;
    let mut any_ok = false;
    loop {
        let now = tokio::time::Instant::now();
        if now >= deadline {
            break;
        }
        match tokio::time::timeout_at(deadline, read()).await {
            Err(_) => break,
            Ok(Ok(Some(text))) => {
                any_ok = true;
                if let Some(t) = match_item_header(&text, header) {
                    return Ok(Some(t.to_string()));
                }
            }
            Ok(Ok(None)) => any_ok = true,
            Ok(Err(e)) => {
                tracing::debug!("clipboard read failed while waiting: {e}");
                last_err = Some(e);
            }
        }
        let next = tokio::time::Instant::now() + poll;
        if next >= deadline {
            // One last read right at the deadline would be pointless; stop.
            break;
        }
        tokio::time::sleep_until(next).await;
    }
    match last_err {
        Some(e) if !any_ok => Err(e),
        _ => Ok(None),
    }
}

/// Wait for copied item text on the real clipboard (see `wait_for_item_with`).
pub async fn wait_for_item(
    header: &str,
    timeout: Duration,
    poll: Duration,
) -> Result<Option<String>, ClipError> {
    wait_for_item_with(read_text, header, timeout, poll).await
}

/// Follow the selection with `watcher` and send a pipe with the text of every new selection
/// that has text. The selection from before the watch started is skipped. Ends when `pipes`
/// is closed (noticed at the next selection) or the watcher is cancelled.
fn watch_selection(mut watcher: Watcher, pipes: mpsc::UnboundedSender<OwnedFd>) {
    match watcher.next_event() {
        Ok(Some(_)) => {}
        Ok(None) => return,
        Err(e) => {
            tracing::warn!("watching the clipboard failed: {e}");
            return;
        }
    }
    loop {
        match watcher.next_event() {
            Ok(Some(ClipboardEvent::Changed { mime_types, mut offer, .. })) => {
                let Some(mime) = text_mime(&mime_types) else { continue };
                match offer.receive(mime) {
                    Ok(pipe) => {
                        if pipes.send(pipe.into()).is_err() {
                            return;
                        }
                    }
                    Err(e) => tracing::debug!("reading the new clipboard failed: {e}"),
                }
            }
            Ok(Some(ClipboardEvent::Cleared { .. })) => {}
            Ok(None) => return,
            Err(e) => {
                tracing::warn!("watching the clipboard stopped: {e}");
                return;
            }
        }
    }
}

/// The MIME type to read text in: UTF-8 plain text if offered, else any text type.
fn text_mime(types: &[String]) -> Option<&str> {
    types
        .iter()
        .find(|t| *t == "text/plain;charset=utf-8")
        .or_else(|| types.iter().find(|t| utils::is_text(t)))
        .map(String::as_str)
}

/// Read a selection pipe to the end, giving up after [`READ_TIMEOUT`].
async fn read_pipe(pipe: OwnedFd) -> Result<String, ClipError> {
    let mut pipe =
        tokio::net::unix::pipe::Receiver::from_owned_fd(pipe).map_err(|e| ClipError::Paste(e.to_string()))?;
    let mut buf = Vec::new();
    match tokio::time::timeout(READ_TIMEOUT, pipe.read_to_end(&mut buf)).await {
        Err(_) => Err(ClipError::Timeout),
        Ok(Err(e)) => Err(ClipError::Paste(e.to_string())),
        Ok(Ok(_)) => Ok(String::from_utf8_lossy(&buf).into_owned()),
    }
}

fn backend_error(e: ClipError) -> BackendError {
    BackendError::Failed(e.to_string())
}

/// The Wayland clipboard through wlr-data-control.
#[derive(Debug, Clone, Copy, Default)]
pub struct WlClipboard;

impl Clipboard for WlClipboard {
    fn read(&self) -> BoxFuture<'_, BackendResult<Option<String>>> {
        Box::pin(async { read_text().await.map_err(backend_error) })
    }

    fn write(&self, text: String) -> BoxFuture<'_, BackendResult<()>> {
        Box::pin(async { write_text(text).await.map_err(backend_error) })
    }

    fn clear(&self) -> BoxFuture<'_, BackendResult<()>> {
        Box::pin(async { clear().await.map_err(backend_error) })
    }

    fn wait_for_item<'a>(&'a self, header: &'a str) -> BoxFuture<'a, BackendResult<Option<String>>> {
        Box::pin(async move { wait_for_item(header, ITEM_TIMEOUT, ITEM_POLL).await.map_err(backend_error) })
    }

    fn content(&self) -> BoxFuture<'_, BackendResult<ClipContent>> {
        Box::pin(async { content().await.map_err(backend_error) })
    }

    /// None when the compositor has no data-control protocol.
    fn watch(&self) -> Option<mpsc::Receiver<String>> {
        let runtime = tokio::runtime::Handle::try_current().ok()?;
        let watcher = match Watcher::new(watch::ClipboardType::Regular, paste::Seat::Unspecified) {
            Ok(watcher) => watcher,
            Err(e) => {
                tracing::warn!("cannot watch the clipboard: {e}");
                return None;
            }
        };
        let cancel = watcher.cancel_handle();
        let (pipes_tx, mut pipes) = mpsc::unbounded_channel();
        if let Err(e) = std::thread::Builder::new()
            .name("clipboard-watch".into())
            .spawn(move || watch_selection(watcher, pipes_tx))
        {
            tracing::warn!("cannot start watching the clipboard: {e}");
            return None;
        }
        let (tx, rx) = mpsc::channel(8);
        runtime.spawn(async move {
            loop {
                let pipe = tokio::select! {
                    pipe = pipes.recv() => pipe,
                    () = tx.closed() => None,
                };
                let Some(pipe) = pipe else { break };
                match read_pipe(pipe).await {
                    Ok(text) => {
                        if tx.send(text).await.is_err() {
                            break;
                        }
                    }
                    Err(e) => tracing::debug!("reading the new clipboard failed: {e}"),
                }
            }
            cancel.cancel();
        });
        Some(rx)
    }
}

/// What to do with the clipboard after the copy round-trip.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Restore {
    /// Leave the copied item text there.
    Keep,
    /// Empty it.
    Clear,
    /// Put this text back.
    Text(String),
}

/// What to put back after the copy round-trip. `saved` is the clipboard from before, None when
/// `restore_clipboard` is off or it could not be read. Without saved text the copied item
/// stays, and our placeholder is cleared when nothing was copied. Non-text content can't be
/// put back, so the item stays and the caller shows [`NOT_RESTORED`].
pub fn restore_after_copy(saved: Option<ClipContent>, got_item: bool) -> Restore {
    match saved {
        Some(ClipContent::Text(text)) => Restore::Text(text),
        Some(ClipContent::Empty) => Restore::Clear,
        Some(ClipContent::Other) | None if got_item => Restore::Keep,
        Some(ClipContent::Other) | None => Restore::Clear,
    }
}

/// Put the clipboard back after the copy round-trip, as [`restore_after_copy`] decides. Returns
/// [`NOT_RESTORED`] when the saved content could not be put back.
pub async fn restore(
    clipboard: &dyn Clipboard,
    saved: Option<ClipContent>,
    got_item: bool,
) -> Option<&'static str> {
    let lost = saved == Some(ClipContent::Other);
    let done = match restore_after_copy(saved, got_item) {
        Restore::Keep => Ok(()),
        Restore::Clear => clipboard.clear().await,
        Restore::Text(text) => clipboard.write(text).await,
    };
    if let Err(e) = done {
        tracing::warn!("restoring clipboard failed: {e}");
    }
    lost.then_some(NOT_RESTORED)
}

/// Decides which clipboard texts start a check in copy-watch mode.
#[derive(Debug)]
pub struct CopyFilter {
    header: String,
    last: Option<(String, Instant)>,
}

impl CopyFilter {
    pub fn new(item_header: &str) -> CopyFilter {
        CopyFilter { header: item_header.to_string(), last: None }
    }

    /// The item text to check, or None for our own clipboard placeholder, text that is not
    /// an item, and the last accepted item when it comes again within [`COPY_DEBOUNCE`].
    pub fn accept(&mut self, text: &str, now: Instant) -> Option<String> {
        if text.starts_with(CLIPBOARD_SENTINEL) {
            return None;
        }
        let item = match_item_header(text, &self.header)?;
        if let Some((last, at)) = &self.last
            && last == item
            && now.saturating_duration_since(*at) < COPY_DEBOUNCE
        {
            return None;
        }
        self.last = Some((item.to_string(), now));
        Some(item.to_string())
    }
}

/// Copy-watch: starts a check (`Command::CheckText`) whenever item text lands on the
/// clipboard, e.g. after the game's own Ctrl+Alt+C. It never sends a key.
pub struct CopyWatch {
    clipboard: Arc<dyn Clipboard>,
    item_header: String,
}

impl CopyWatch {
    pub fn new(clipboard: Arc<dyn Clipboard>, item_header: &str) -> CopyWatch {
        CopyWatch { clipboard, item_header: item_header.to_string() }
    }
}

impl HotkeySource for CopyWatch {
    /// Needs a tokio runtime. Unsupported when the clipboard can't be watched.
    fn start(&self, tx: mpsc::UnboundedSender<Command>) -> BackendResult<()> {
        let runtime =
            tokio::runtime::Handle::try_current().map_err(|e| BackendError::Failed(e.to_string()))?;
        let mut texts = self.clipboard.watch().ok_or(BackendError::Unsupported)?;
        let mut filter = CopyFilter::new(&self.item_header);
        runtime.spawn(async move {
            while let Some(text) = texts.recv().await {
                if let Some(text) = filter.accept(&text, Instant::now())
                    && tx.send(Command::CheckText { text }).is_err()
                {
                    break;
                }
            }
        });
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[test]
    fn header_matching() {
        assert_eq!(match_item_header("Item Class: Rings\n", "Item Class:"), Some("Item Class: Rings\n"));
        assert_eq!(
            match_item_header("\u{feff}\r\n  Item Class: Rings", "Item Class:"),
            Some("Item Class: Rings")
        );
        assert_eq!(match_item_header("hello", "Item Class:"), None);
        assert_eq!(match_item_header("", "Item Class:"), None);
        // An empty header must not match everything.
        assert_eq!(match_item_header("anything", "  "), None);
    }

    #[tokio::test(start_paused = true)]
    async fn waits_until_item_appears() {
        let n = Arc::new(AtomicUsize::new(0));
        let n2 = n.clone();
        let read = move || {
            let i = n2.fetch_add(1, Ordering::SeqCst);
            async move {
                Ok(match i {
                    0 => None,
                    1 => Some("old clipboard text".to_string()),
                    _ => Some("Item Class: Rings\nRarity: Rare".to_string()),
                })
            }
        };
        let r = wait_for_item_with(read, "Item Class:", ITEM_TIMEOUT, ITEM_POLL).await.unwrap();
        assert_eq!(r.as_deref(), Some("Item Class: Rings\nRarity: Rare"));
        assert_eq!(n.load(Ordering::SeqCst), 3);
    }

    #[tokio::test(start_paused = true)]
    async fn times_out_with_none() {
        let n = Arc::new(AtomicUsize::new(0));
        let n2 = n.clone();
        let start = tokio::time::Instant::now();
        let read = move || {
            n2.fetch_add(1, Ordering::SeqCst);
            async { Ok(Some("not an item".to_string())) }
        };
        let r = wait_for_item_with(read, "Item Class:", ITEM_TIMEOUT, ITEM_POLL).await.unwrap();
        assert_eq!(r, None);
        let elapsed = start.elapsed();
        assert!(elapsed <= ITEM_TIMEOUT, "{elapsed:?}");
        // ~400/15 polls
        let polls = n.load(Ordering::SeqCst);
        assert!((20..=28).contains(&polls), "{polls}");
    }

    #[tokio::test(start_paused = true)]
    async fn hard_errors_surface() {
        let read = || async { Err(ClipError::Paste("missing protocol".into())) };
        let r = wait_for_item_with(read, "Item Class:", ITEM_TIMEOUT, ITEM_POLL).await;
        assert!(matches!(r, Err(ClipError::Paste(_))));
    }

    #[tokio::test(start_paused = true)]
    async fn transient_errors_are_ignored() {
        let n = Arc::new(AtomicUsize::new(0));
        let n2 = n.clone();
        let read = move || {
            let i = n2.fetch_add(1, Ordering::SeqCst);
            async move { if i == 0 { Err(ClipError::Paste("busy".into())) } else { Ok(None) } }
        };
        let r = wait_for_item_with(read, "Item Class:", ITEM_TIMEOUT, ITEM_POLL).await.unwrap();
        assert_eq!(r, None);
    }

    #[tokio::test(start_paused = true)]
    async fn hung_read_is_bounded() {
        let start = tokio::time::Instant::now();
        let read = || std::future::pending::<Result<Option<String>, ClipError>>();
        let r = wait_for_item_with(read, "Item Class:", ITEM_TIMEOUT, ITEM_POLL).await.unwrap();
        assert_eq!(r, None);
        assert_eq!(start.elapsed(), ITEM_TIMEOUT);
    }

    const ITEM: &str = "Item Class: Rings\nRarity: Rare\nTest Ring\n";

    #[tokio::test(start_paused = true)]
    async fn copy_filter() {
        let mut f = CopyFilter::new("Item Class:");
        let t0 = Instant::now();
        assert_eq!(f.accept(&format!("{CLIPBOARD_SENTINEL}1734567890"), t0), None);
        assert_eq!(f.accept("some notes", t0), None);
        assert_eq!(f.accept(&format!("\u{feff}{ITEM}"), t0).as_deref(), Some(ITEM));
        // The same item again: ignored for a second, then checked again.
        assert_eq!(f.accept(ITEM, t0 + Duration::from_millis(900)), None);
        assert_eq!(f.accept(ITEM, t0 + COPY_DEBOUNCE).as_deref(), Some(ITEM));
        // Another item is checked at once.
        let other = ITEM.replace("Test Ring", "Other Ring");
        assert_eq!(f.accept(&other, t0 + COPY_DEBOUNCE).as_deref(), Some(other.as_str()));
        assert_eq!(f.accept(ITEM, t0 + COPY_DEBOUNCE).as_deref(), Some(ITEM));
    }

    #[test]
    fn restore_decision() {
        let text = || Some(ClipContent::Text("notes".into()));
        assert_eq!(restore_after_copy(text(), true), Restore::Text("notes".into()));
        assert_eq!(restore_after_copy(text(), false), Restore::Text("notes".into()));
        assert_eq!(restore_after_copy(Some(ClipContent::Empty), true), Restore::Clear);
        // An image can't be put back: keep the item rather than clearing everything.
        assert_eq!(restore_after_copy(Some(ClipContent::Other), true), Restore::Keep);
        assert_eq!(restore_after_copy(Some(ClipContent::Other), false), Restore::Clear);
        // Restore off: the item stays, the placeholder goes.
        assert_eq!(restore_after_copy(None, true), Restore::Keep);
        assert_eq!(restore_after_copy(None, false), Restore::Clear);
    }

    #[tokio::test]
    async fn restore_puts_back_what_it_can() {
        #[derive(Default)]
        struct Fake(std::sync::Mutex<Vec<String>>);
        impl Clipboard for Fake {
            fn write(&self, text: String) -> BoxFuture<'_, BackendResult<()>> {
                self.0.lock().unwrap().push(format!("write {text}"));
                Box::pin(async { Ok(()) })
            }
            fn clear(&self) -> BoxFuture<'_, BackendResult<()>> {
                self.0.lock().unwrap().push("clear".into());
                Box::pin(async { Ok(()) })
            }
        }
        let calls = |saved, got_item| async move {
            let clipboard = Fake::default();
            let toast = restore(&clipboard, saved, got_item).await;
            (clipboard.0.into_inner().unwrap(), toast)
        };
        assert_eq!(
            calls(Some(ClipContent::Text("notes".into())), true).await,
            (vec!["write notes".into()], None)
        );
        assert_eq!(calls(Some(ClipContent::Empty), true).await, (vec!["clear".into()], None));
        assert_eq!(calls(None, true).await, (vec![], None));
        assert_eq!(calls(None, false).await, (vec!["clear".into()], None));
        // An image: the item stays, and the user is told.
        assert_eq!(calls(Some(ClipContent::Other), true).await, (vec![], Some(NOT_RESTORED)));
        assert_eq!(calls(Some(ClipContent::Other), false).await, (vec!["clear".into()], Some(NOT_RESTORED)));
    }

    #[test]
    fn text_mime_prefers_utf8() {
        let types = |t: &[&str]| t.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        let utf8 = "text/plain;charset=utf-8";
        assert_eq!(text_mime(&types(&["image/png", "TEXT", utf8])), Some(utf8));
        assert_eq!(text_mime(&types(&["image/png", "UTF8_STRING"])), Some("UTF8_STRING"));
        assert_eq!(text_mime(&types(&["image/png"])), None);
    }

    /// Needs a Wayland compositor with a data-control protocol in `WAYLAND_DISPLAY`.
    #[tokio::test(flavor = "multi_thread")]
    #[ignore = "needs a Wayland compositor"]
    async fn wayland_watch_sees_every_copy() {
        write_text("before".into()).await.unwrap();
        let mut texts = WlClipboard.watch().expect("data-control");
        async fn next(texts: &mut mpsc::Receiver<String>) -> Option<String> {
            tokio::time::timeout(Duration::from_secs(2), texts.recv()).await.unwrap()
        }
        write_text(ITEM.into()).await.unwrap();
        assert_eq!(next(&mut texts).await.as_deref(), Some(ITEM));
        // The same text copied again is a new selection.
        write_text(ITEM.into()).await.unwrap();
        assert_eq!(next(&mut texts).await.as_deref(), Some(ITEM));
        clear().await.unwrap();
        write_text("after".into()).await.unwrap();
        assert_eq!(next(&mut texts).await.as_deref(), Some("after"));
    }

    #[tokio::test]
    async fn copy_watch_sends_check_text() {
        struct Fake(std::sync::Mutex<Option<mpsc::Receiver<String>>>);
        impl Clipboard for Fake {
            fn watch(&self) -> Option<mpsc::Receiver<String>> {
                self.0.lock().unwrap().take()
            }
        }
        let (texts, rx) = mpsc::channel(8);
        let watch = CopyWatch::new(Arc::new(Fake(std::sync::Mutex::new(Some(rx)))), "Item Class:");
        let (tx, mut cmds) = mpsc::unbounded_channel();
        watch.start(tx.clone()).unwrap();
        for text in ["hello", ITEM, ITEM] {
            texts.send(text.to_string()).await.unwrap();
        }
        drop(texts);
        assert_eq!(cmds.recv().await, Some(Command::CheckText { text: ITEM.into() }));
        drop(tx);
        assert_eq!(cmds.recv().await, None);
        // A clipboard that can't be watched.
        assert_eq!(watch.start(mpsc::unbounded_channel().0), Err(BackendError::Unsupported));
    }
}
