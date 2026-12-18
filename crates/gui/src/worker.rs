//! Background jobs (load, render, export) on their own threads, reporting back over a channel.
//! The UI thread never blocks on audio work.

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use atmosify_core::{EngineKind, Layout, ParamValues, RoomProfile, Scene};
use atmosify_engine::bitstream::{self, StreamInfo};
use atmosify_engine::export::{self, ExportOptions};
use atmosify_engine::playback::PlayBuf;
use atmosify_engine::separate::{Device, SepPlan};
use atmosify_engine::session::{self, RenderReport};
use atmosify_engine::stems::StemData;
use atmosify_engine::{Progress, SceneEdits, Target, Track};
use crossbeam_channel::{Receiver, Sender, unbounded};

/// A finished render, without its planar audio (moved into the play buffers).
pub struct RenderInfo {
    #[allow(dead_code)] // kept for the window title / future multi-output views
    pub target: Target,
    pub out_layout: Layout,
    pub scene_layout: Layout,
    pub scene: Scene,
    pub report: RenderReport,
    /// Rendered from stems (vs the DSP-only layers).
    pub stems: bool,
}

pub struct RenderDone {
    pub info: Arc<RenderInfo>,
    pub a: Arc<PlayBuf>,
    pub b: Arc<PlayBuf>,
}

pub enum Msg {
    Loaded { seq: u64, result: Result<Arc<Track>, String> },
    Rendered { seq: u64, result: Result<RenderDone, String> },
    Separated { seq: u64, result: Result<Arc<StemData>, String> },
    Exported(Result<Vec<PathBuf>, String>),
    /// A bitstream (Atmos .mp4 → AVR) ended or failed.
    Bitstreamed(Result<(), String>),
}

pub struct Worker {
    tx: Sender<Msg>,
    pub rx: Receiver<Msg>,
    ctx: eframe::egui::Context,
}

fn err_text(e: anyhow::Error) -> String {
    if e.downcast_ref::<atmosify_engine::progress::Cancelled>().is_some() { "cancelled".into() } else { format!("{e:#}") }
}

impl Worker {
    pub fn new(ctx: eframe::egui::Context) -> Worker {
        let (tx, rx) = unbounded();
        Worker { tx, rx, ctx }
    }

    pub fn load(&self, seq: u64, path: PathBuf, progress: Arc<Progress>) {
        let (tx, ctx) = (self.tx.clone(), self.ctx.clone());
        std::thread::spawn(move || {
            let result = Track::load(&path, &progress).map(Arc::new).map_err(err_text);
            let _ = tx.send(Msg::Loaded { seq, result });
            ctx.request_repaint();
        });
    }

    #[allow(clippy::too_many_arguments)]
    pub fn render(&self, seq: u64, track: Arc<Track>, params: ParamValues, engine: EngineKind, target: Target, room: RoomProfile, edits: SceneEdits, progress: Arc<Progress>) {
        let (tx, ctx) = (self.tx.clone(), self.ctx.clone());
        std::thread::spawn(move || {
            let stems = track.uses_stems(&params);
            let result = session::render_for(&track, &params, engine, &target, &room, &edits, &progress)
                .map(|mut r| {
                    let rate = track.rate();
                    let b = Arc::new(PlayBuf::from_planar(&std::mem::take(&mut r.b), rate));
                    let a = Arc::new(PlayBuf::from_planar(&std::mem::take(&mut r.a), rate));
                    RenderDone {
                        info: Arc::new(RenderInfo { target: r.target, out_layout: r.out_layout, scene_layout: r.scene_layout, scene: r.scene, report: r.report, stems }),
                        a,
                        b,
                    }
                })
                .map_err(err_text);
            let _ = tx.send(Msg::Rendered { seq, result });
            ctx.request_repaint();
        });
    }

    /// Separate the track into stems (or load them from the cache) in the background.
    pub fn separate(&self, seq: u64, track: Arc<Track>, plan: SepPlan, device: Device, progress: Arc<Progress>) {
        let (tx, ctx) = (self.tx.clone(), self.ctx.clone());
        std::thread::spawn(move || {
            let result = track.separate(&plan, device, &progress).map_err(err_text);
            let _ = tx.send(Msg::Separated { seq, result });
            ctx.request_repaint();
        });
    }

    /// IEC 61937 passthrough of an AC-3 / E-AC-3 (Atmos) / TrueHD file; `pos_ms` follows playback.
    pub fn bitstream(&self, info: StreamInfo, path: PathBuf, stop: Arc<AtomicBool>, evicted: Arc<AtomicBool>, pos_ms: Arc<AtomicU64>) {
        let (tx, ctx) = (self.tx.clone(), self.ctx.clone());
        std::thread::spawn(move || {
            use atmosify_engine::handoff;
            // If the Player holds the HDMI output, ask it to let go and retry for a moment; while
            // this plays, let go when the Player asks.
            handoff::watch(stop.clone(), evicted);
            let result = handoff::open_with_handoff(|| bitstream::play(&info, &path, 0.0, &stop, |t| pos_ms.store((t * 1000.0) as u64, Ordering::Relaxed)))
                .map_err(err_text);
            stop.store(true, Ordering::Relaxed);
            let _ = tx.send(Msg::Bitstreamed(result));
            ctx.request_repaint();
        });
    }

    pub fn export(&self, track: Arc<Track>, params: ParamValues, engine: EngineKind, opts: ExportOptions, progress: Arc<Progress>) {
        let (tx, ctx) = (self.tx.clone(), self.ctx.clone());
        std::thread::spawn(move || {
            let result = export::export(&track, &params, engine, &opts, &progress).map_err(err_text);
            let _ = tx.send(Msg::Exported(result));
            ctx.request_repaint();
        });
    }
}
