//! Hand the HDMI output between Atmosify apps (DESIGN §14.4). The GUI's live preview and the
//! Player both open the receiver's PCM exclusively (bit-perfect, D8), so only one can hold it.
//! An app that finds the device busy leaves a request in the runtime directory; an app holding
//! the device checks for a request newer than its own claim, pauses and lets go. The asker
//! retries for a few seconds meanwhile. When something else holds the device (PipeWire, another
//! player), nobody answers and the asker reports the busy error as before.
//!
//! Holders watch on their own thread ([`watch`], `Player::release_on_request`), not from their
//! UI loop: a minimised window may not redraw at all on Wayland.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use anyhow::Result;

use crate::playback::is_busy;

const FILE: &str = "atmosify-hdmi-request";

/// How long an asker waits for the holder to let go.
pub const WAIT: Duration = Duration::from_secs(3);

/// How often a holder should look for requests.
pub const POLL: Duration = Duration::from_millis(400);

fn dir() -> PathBuf {
    std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from).filter(|d| d.is_dir()).unwrap_or_else(std::env::temp_dir)
}

fn ms(t: SystemTime) -> u128 {
    t.duration_since(UNIX_EPOCH).map_or(0, |d| d.as_millis())
}

/// Ask whoever holds the HDMI output to let go.
pub fn request() {
    request_in(&dir(), std::process::id());
}

pub fn request_in(dir: &Path, pid: u32) {
    if let Err(e) = std::fs::write(dir.join(FILE), format!("{pid} {}", ms(SystemTime::now()))) {
        tracing::warn!("HDMI handoff request: {e}");
    }
}

/// Another process asked for the device after `since` (when this process opened it).
pub fn requested_since(since: SystemTime) -> bool {
    requested_in(&dir(), std::process::id(), since)
}

pub fn requested_in(dir: &Path, own_pid: u32, since: SystemTime) -> bool {
    let Ok(text) = std::fs::read_to_string(dir.join(FILE)) else { return false };
    let mut it = text.split_whitespace();
    let (Some(pid), Some(at)) = (it.next().and_then(|p| p.parse::<u32>().ok()), it.next().and_then(|m| m.parse::<u128>().ok())) else {
        return false;
    };
    // Since the Library became a tab, one process can hold the output in one part (the Atmosify
    // tab's preview) and ask for it from another (the Library). A part's own request is written
    // before it retries the open, so it is always older than its own claim: own-process requests
    // count only when strictly newer than the claim.
    if pid == own_pid { at > ms(since) } else { at >= ms(since) }
}

/// While a bitstream runs: when another app asks for the device, set `evicted` and `stop` (the
/// stream ends and frees it). The watcher thread ends once `stop` is set, either way.
pub fn watch(stop: Arc<AtomicBool>, evicted: Arc<AtomicBool>) {
    let since = SystemTime::now();
    let spawned = std::thread::Builder::new().name("atmosify-handoff".into()).spawn(move || {
        while !stop.load(Ordering::Relaxed) {
            std::thread::sleep(POLL);
            if !stop.load(Ordering::Relaxed) && requested_since(since) {
                evicted.store(true, Ordering::Relaxed);
                stop.store(true, Ordering::Relaxed);
            }
        }
    });
    if let Err(e) = spawned {
        tracing::warn!("handoff watcher: {e}");
    }
}

/// Run `open` until it succeeds, fails for another reason than a busy device, or [`WAIT`]
/// passes; on the first busy failure, ask the holder to let go. Blocks: call from a worker.
pub fn open_with_handoff<T>(mut open: impl FnMut() -> Result<T>) -> Result<T> {
    let start = Instant::now();
    let mut asked = false;
    loop {
        match open() {
            Err(e) if is_busy(&e) && start.elapsed() < WAIT => {
                if !asked {
                    request();
                    asked = true;
                }
                std::thread::sleep(Duration::from_millis(100));
            }
            r => return r,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_request_reaches_holders_that_claimed_before_it() {
        let dir = std::env::temp_dir().join(format!("atmosify-handoff-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let opened = SystemTime::now() - Duration::from_millis(5);
        assert!(!requested_in(&dir, 1, opened), "no request yet");
        request_in(&dir, 2);
        assert!(requested_in(&dir, 1, opened), "the holder sees another app's request");
        assert!(requested_in(&dir, 2, opened), "another part of the same app asking after the claim counts");
        let claimed_after = SystemTime::now() + Duration::from_millis(5);
        assert!(!requested_in(&dir, 2, claimed_after), "an app never answers the request it made before its claim");
        let later = SystemTime::now() + Duration::from_secs(1);
        assert!(!requested_in(&dir, 1, later), "a request older than the claim is stale");
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn non_busy_errors_return_at_once() {
        let mut n = 0;
        let r: Result<()> = open_with_handoff(|| {
            n += 1;
            anyhow::bail!("no such device")
        });
        assert!(r.is_err());
        assert_eq!(n, 1);
    }
}
