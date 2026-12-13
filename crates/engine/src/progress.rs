//! Progress reporting and cancellation shared between workers and the UI (DESIGN §14.1:
//! "progress shown per stage, with cancel").

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};

use parking_lot::Mutex;

#[derive(Default)]
pub struct Progress {
    stage: Mutex<String>,
    frac: AtomicU32,
    cancel: AtomicBool,
}

impl Progress {
    pub fn new() -> Arc<Progress> {
        Arc::new(Progress::default())
    }

    pub fn stage(&self, s: impl Into<String>) {
        *self.stage.lock() = s.into();
        self.set(0.0);
    }

    pub fn set(&self, f: f32) {
        self.frac.store(f.clamp(0.0, 1.0).to_bits(), Ordering::Relaxed);
    }

    pub fn get(&self) -> (String, f32) {
        (self.stage.lock().clone(), f32::from_bits(self.frac.load(Ordering::Relaxed)))
    }

    pub fn cancel(&self) {
        self.cancel.store(true, Ordering::Relaxed);
    }

    pub fn cancelled(&self) -> bool {
        self.cancel.load(Ordering::Relaxed)
    }

    pub fn cancel_flag(&self) -> &AtomicBool {
        &self.cancel
    }

    pub fn check(&self) -> anyhow::Result<()> {
        if self.cancelled() { Err(anyhow::anyhow!(Cancelled)) } else { Ok(()) }
    }
}

#[derive(Debug, thiserror::Error)]
#[error("cancelled")]
pub struct Cancelled;
