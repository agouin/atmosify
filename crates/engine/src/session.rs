//! A loaded track (decoded audio, QA, layers) and rendering it for an output target, with the
//! loudness-matched A (original) for instant A/B (DESIGN §14.1).

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Instant;

use anyhow::Result;
use atmosify_core::analysis::{ANALYSIS_VERSION, Analysis};
use atmosify_core::geom::db_to_lin;
use atmosify_core::{EngineKind, Layout, PROJECT_RATE, ParamValues, RoomProfile, Scene};
use atmosify_dsp::binaural::{self, VirtualSpeaker};
use atmosify_dsp::loudness;

use crate::decompose::{self, LayerSet};
use crate::ingest::{self, Probe, Stereo};
use crate::placement::{self, SceneCtx};
use crate::progress::Progress;
use crate::qa::{self, Overview, SourceQa};
use crate::render;

pub struct Track {
    pub path: PathBuf,
    pub hash: String,
    pub probe: Probe,
    pub audio: Arc<Stereo>,
    pub qa: SourceQa,
    pub overview: Overview,
    pub layers: Arc<LayerSet>,
    pub analysis: Analysis,
}

impl Track {
    pub fn load(path: &Path, progress: &Progress) -> Result<Track> {
        progress.stage("Probing");
        let probe = ingest::probe(path)?;
        progress.stage("Hashing");
        let hash = ingest::hash_file(path)?;
        progress.check()?;
        let audio = ingest::load_stereo(path, &hash, PROJECT_RATE, probe.duration_s, progress)?;
        progress.check()?;
        progress.stage("Source QA");
        let qa = qa::assess(&audio, &probe);
        let overview = qa::overview(&audio, 4000);
        let layers = decompose::decompose(&audio, progress)?;
        let analysis = Analysis {
            version: ANALYSIS_VERSION,
            duration_s: audio.duration_s(),
            integrated_lufs: Some(qa.integrated_lufs),
            true_peak_dbtp: Some(qa.true_peak_db),
            ..Default::default()
        };
        Ok(Track { path: path.to_path_buf(), hash, probe, audio: Arc::new(audio), qa, overview, layers: Arc::new(layers), analysis })
    }

    pub fn display_name(&self) -> String {
        match (&self.probe.artist, &self.probe.title) {
            (Some(a), Some(t)) => format!("{a} - {t}"),
            (None, Some(t)) => t.clone(),
            _ => self.path.file_stem().unwrap_or_default().to_string_lossy().into_owned(),
        }
    }

    pub fn rate(&self) -> u32 {
        self.audio.rate
    }
}

/// What a render is for.
#[derive(Clone, Debug, PartialEq)]
pub enum Target {
    /// Speaker feeds for a layout (resolved against the room profile).
    Speakers(Layout),
    /// Headphones: a virtual 7.1.4 through the spherical-head virtualizer.
    Binaural,
}

impl Target {
    pub fn name(&self) -> String {
        match self {
            Target::Speakers(l) => l.name.clone(),
            Target::Binaural => "Binaural".into(),
        }
    }

    pub fn from_id(id: &str) -> Option<Target> {
        match id.to_ascii_lowercase().as_str() {
            "binaural" | "headphones" => Some(Target::Binaural),
            other => Layout::builtin(other).map(Target::Speakers),
        }
    }
}

#[derive(Clone, Debug, Default)]
pub struct RenderReport {
    pub target_lufs: f32,
    pub b_lufs: f32,
    pub b_true_peak_db: f32,
    pub limiter_gr_db: f32,
    pub a_lufs: f32,
    pub a_gain_db: f32,
    /// Per output channel RMS (dBFS).
    pub channel_rms_db: Vec<f32>,
    pub ms: u64,
    pub objects: usize,
}

pub struct Rendered {
    pub target: Target,
    /// Channel labels/positions of `b` and `a` (2.0 for binaural).
    pub out_layout: Layout,
    /// The layout the scene was rendered to (7.1.4 for binaural).
    pub scene_layout: Layout,
    pub b: Vec<Vec<f32>>,
    pub a: Vec<Vec<f32>>,
    pub scene: Scene,
    pub report: RenderReport,
}

pub fn target_lufs(p: &ParamValues, source_lufs: f32) -> Option<f32> {
    match p.choice("loudness_target").as_str() {
        "-18 LUFS" => Some(-18.0),
        "-14 LUFS" => Some(-14.0),
        "Custom" => Some(p.f("loudness_custom")),
        _ if source_lufs > -70.0 => Some(source_lufs),
        _ => None,
    }
}

/// Build the scene and render it to speaker feeds before the remaster/master stages.
pub fn render_raw(track: &Track, p: &ParamValues, engine: EngineKind, layout: &Layout, progress: Option<&Progress>) -> Result<(Scene, Vec<Vec<f32>>)> {
    let ctx = SceneCtx { layout, rate: track.rate(), len: track.layers.len as u64 };
    let scene = placement::build_scene(&ctx, p, engine);
    let chans = render::render_scene(&scene, &track.layers, layout, progress)?;
    Ok((scene, chans))
}

/// Full render for a target: scene → speakers → room finishing → (binaural) → remaster →
/// master, plus the loudness-matched original for A/B.
pub fn render_for(track: &Track, p: &ParamValues, engine: EngineKind, target: &Target, room: &RoomProfile, progress: &Progress) -> Result<Rendered> {
    let t0 = Instant::now();
    let rate = track.rate();
    progress.stage(format!("Rendering {}", target.name()));
    let scene_layout = match target {
        Target::Speakers(l) => room.resolve(l),
        Target::Binaural => Layout::builtin("7.1.4").unwrap(),
    };
    let (scene, mut chans) = render_raw(track, p, engine, &scene_layout, Some(progress))?;
    let out_layout = match target {
        Target::Speakers(_) => {
            render::finish_speakers(&mut chans, &scene_layout, rate);
            scene_layout.clone()
        }
        Target::Binaural => {
            let refs: Vec<&[f32]> = chans.iter().map(|c| c.as_slice()).collect();
            let spk: Vec<VirtualSpeaker> = scene_layout
                .speakers
                .iter()
                .map(|s| VirtualSpeaker { azimuth: s.azimuth(), elevation: s.elevation(), lfe: s.lfe })
                .collect();
            let [l, r] = binaural::render(&refs, &spk, rate);
            chans = vec![l, r];
            Layout::builtin("2.0").unwrap()
        }
    };
    progress.check()?;
    progress.stage("Mastering");
    render::remaster(&mut chans, &out_layout, p, rate);
    let tgt = target_lufs(p, track.qa.integrated_lufs);
    let ceiling = p.f("true_peak");
    let m = render::master(&mut chans, &out_layout, rate, tgt, ceiling, p.b("preserve_dynamics"));

    // A: the original stereo on L/R, gain-matched to B (no limiter: turned down if needed).
    let mut a = vec![vec![0f32; track.layers.len]; out_layout.channels()];
    let (il, ir) = (out_layout.index_of("L").unwrap_or(0), out_layout.index_of("R").unwrap_or(1));
    a[il].copy_from_slice(&track.audio.l);
    a[ir].copy_from_slice(&track.audio.r);
    let a_lufs_raw = render::loudness(&a, &out_layout, rate);
    let tp_a = 20.0 * loudness::true_peak_multi(&[&track.audio.l, &track.audio.r]).max(1e-9).log10();
    let mut a_gain = if a_lufs_raw > -70.0 && m.lufs > -70.0 { m.lufs - a_lufs_raw } else { 0.0 };
    a_gain = a_gain.min(ceiling - tp_a).min(24.0);
    if a_gain != 0.0 {
        let g = db_to_lin(a_gain);
        for c in [il, ir] {
            a[c].iter_mut().for_each(|v| *v *= g);
        }
    }
    let channel_rms_db = chans.iter().map(|c| 20.0 * atmosify_dsp::rms(c).max(1e-9).log10()).collect();
    let report = RenderReport {
        target_lufs: tgt.unwrap_or(m.lufs),
        b_lufs: m.lufs,
        b_true_peak_db: m.true_peak_db,
        limiter_gr_db: m.limiter_gr_db,
        a_lufs: a_lufs_raw + a_gain,
        a_gain_db: a_gain,
        channel_rms_db,
        ms: t0.elapsed().as_millis() as u64,
        objects: scene.objects.len(),
    };
    Ok(Rendered { target: target.clone(), out_layout, scene_layout, b: chans, a, scene, report })
}

/// Null test (§16.1): Immersion 0 must reproduce the original on L/R and silence elsewhere.
/// Returns the worst residual in dBFS (≤ −90 dB passes).
pub fn null_test(track: &Track, layout: &Layout, p: &ParamValues, engine: EngineKind) -> Result<f32> {
    let mut q = p.clone();
    q.set("immersion", atmosify_core::Value::Num(0.0));
    let (_, chans) = render_raw(track, &q, engine, layout, None)?;
    let (il, ir) = (layout.index_of("L").unwrap_or(0), layout.index_of("R").unwrap_or(1));
    let mut worst = 0f32;
    for (c, buf) in chans.iter().enumerate() {
        let reference: Option<&[f32]> = if c == il { Some(&track.audio.l) } else if c == ir { Some(&track.audio.r) } else { None };
        for (i, v) in buf.iter().enumerate() {
            let d = (v - reference.map_or(0.0, |r| r[i])).abs();
            worst = worst.max(d);
        }
    }
    Ok(20.0 * worst.max(1e-12).log10())
}
