//! Clipboard via wl-clipboard-rs (wlr-data-control). The crate's API is blocking, so every call
//! runs on tokio's blocking pool (`spawn_blocking`).
//!
//! "Empty" conditions (no seats, empty clipboard, no text MIME type) are reported as `None`,
//! not as errors.

use std::future::Future;
use std::io::Read;
use std::time::Duration;
use wl_clipboard_rs::{copy, paste};

/// Default wait for the game to fill the clipboard after the copy keystroke.
pub const ITEM_TIMEOUT: Duration = Duration::from_millis(400);
/// Default poll interval while waiting.
pub const ITEM_POLL: Duration = Duration::from_millis(15);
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
    let res = paste::get_contents(
        paste::ClipboardType::Regular,
        paste::Seat::Unspecified,
        paste::MimeType::Text,
    );
    match res {
        Ok((mut pipe, _mime)) => {
            let mut buf = Vec::new();
            pipe.read_to_end(&mut buf).map_err(|e| ClipError::Paste(e.to_string()))?;
            Ok(Some(String::from_utf8_lossy(&buf).into_owned()))
        }
        Err(paste::Error::NoSeats | paste::Error::ClipboardEmpty | paste::Error::NoMimeType) => {
            Ok(None)
        }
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

/// Clear the regular clipboard (all seats).
pub async fn clear() -> Result<(), ClipError> {
    let task = tokio::task::spawn_blocking(|| {
        match copy::clear(copy::ClipboardType::Regular, copy::Seat::All) {
            Ok(()) | Err(copy::Error::NoSeats) => Ok(()),
            Err(e) => Err(ClipError::Copy(e.to_string())),
        }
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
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
            async move {
                if i == 0 { Err(ClipError::Paste("busy".into())) } else { Ok(None) }
            }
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
}
