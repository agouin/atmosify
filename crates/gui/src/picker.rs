//! File choosers off the UI thread. rfd's blocking dialogs, called from the UI, stop the window
//! from answering the desktop, which then reports "Atmosify is not responding".

use std::path::PathBuf;

use crossbeam_channel::{Receiver, TryRecvError, bounded};
use eframe::egui;

/// At most one chooser at a time; `K` says what its answer is for.
pub struct Picker<K> {
    open: Option<(K, Receiver<Vec<PathBuf>>)>,
}

impl<K> Default for Picker<K> {
    fn default() -> Self {
        Picker { open: None }
    }
}

impl<K> Picker<K> {
    /// Show a chooser: `run` blocks on its own thread. False when one is already open.
    pub fn show(&mut self, ctx: &egui::Context, what: K, run: impl FnOnce() -> Option<Vec<PathBuf>> + Send + 'static) -> bool {
        if self.open.is_some() {
            return false;
        }
        let (tx, rx) = bounded(1);
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            // Dropped without an answer when cancelled.
            if let Some(paths) = run() {
                let _ = tx.send(paths);
            }
            drop(tx);
            ctx.request_repaint();
        });
        self.open = Some((what, rx));
        true
    }

    /// The answer, once there is one. Cancelling just closes it.
    pub fn poll(&mut self) -> Option<(K, Vec<PathBuf>)> {
        let answer = match self.open.as_ref()?.1.try_recv() {
            Err(TryRecvError::Empty) => return None,
            Ok(paths) => Some(paths),
            Err(TryRecvError::Disconnected) => None,
        };
        let (what, _) = self.open.take()?;
        answer.filter(|p| !p.is_empty()).map(|p| (what, p))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};

    fn wait<K>(p: &mut Picker<K>) -> Option<(K, Vec<PathBuf>)> {
        let t = Instant::now();
        while p.open.is_some() && t.elapsed() < Duration::from_secs(5) {
            if let Some(r) = p.poll() {
                return Some(r);
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        None
    }

    #[test]
    fn never_blocks_and_one_at_a_time() {
        let ctx = egui::Context::default();
        let mut p = Picker::default();
        let (go, hold) = bounded::<()>(1);
        assert!(p.show(&ctx, 1, move || {
            let _ = hold.recv();
            Some(vec!["/a".into()])
        }));
        assert!(p.poll().is_none(), "still open");
        assert!(!p.show(&ctx, 2, || None), "one at a time");
        go.send(()).unwrap();
        assert_eq!(wait(&mut p), Some((1, vec![PathBuf::from("/a")])));
        // Cancelled: no answer, and the next one can open.
        assert!(p.show(&ctx, 3, || None));
        assert_eq!(wait(&mut p), None);
        assert!(p.show(&ctx, 4, || None));
    }
}
