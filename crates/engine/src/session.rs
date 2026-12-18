//! A loaded track (decoded audio, QA, layers) and rendering it for an output target, with the
//! loudness-matched A (original) for instant A/B (DESIGN §14.1).

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Instant;

use anyhow::Result;
use atmosify_core::analysis::Analysis;
use atmosify_core::geom::db_to_lin;
use atmosify_core::{Accent, EngineKind, Layout, Overrides, PROJECT_RATE, ParamValues, RoomProfile, Scene};
use atmosify_dsp::binaural::{self, VirtualSpeaker};
use atmosify_dsp::loudness;
use parking_lot::{Mutex, RwLock};

use crate::analysis::{self, Features};
use crate::decompose::{self, LayerSet};
use crate::ingest::{self, Probe, Stereo};
use crate::placement::{self, Cues, SceneCtx};
use crate::progress::Progress;
use crate::qa::{self, Overview, SourceQa};
use crate::render;
use crate::separate::{self, Device, SepPlan};
use crate::stems::{self, StemData};

pub struct Track {
    pub path: PathBuf,
    pub hash: String,
    pub probe: Probe,
    pub audio: Arc<Stereo>,
    pub qa: SourceQa,
    pub overview: Overview,
    /// The DSP-only (Phase-1) layer set: always available.
    pub layers: Arc<LayerSet>,
    /// Frame features of the mix (structure analysis input; computed once).
    pub features: Arc<Features>,
    /// Atmosify's own structure analysis: DSP-only at load, re-run with the stems' activity
    /// once they arrive (Phase 3).
    analysis: RwLock<Arc<Analysis>>,
    /// Neural stems, once separated (Phase 2).
    stems: RwLock<Option<Arc<StemData>>>,
    /// The stem layer set for the last separation character used (rebuilt when it changes).
    stem_layers: Mutex<Option<(u32, Arc<LayerSet>)>>,
}

/// Per-layer overrides, accent rules and the edited structure: scene edits beyond the knobs.
#[derive(Clone, Debug, PartialEq)]
pub struct SceneEdits {
    pub overrides: Overrides,
    pub accents: Vec<Accent>,
    /// The structure as edited on the timeline or imported; `None` = the track's own analysis.
    pub analysis: Option<Arc<Analysis>>,
}

impl Default for SceneEdits {
    fn default() -> Self {
        SceneEdits { overrides: Overrides::default(), accents: atmosify_core::accents::builtin(), analysis: None }
    }
}

impl SceneEdits {
    /// The structure a render uses: the edited one, else the track's analysis.
    pub fn analysis_for(&self, track: &Track) -> Arc<Analysis> {
        self.analysis.clone().unwrap_or_else(|| track.analysis())
    }
}

/// Analyse features (+ stems), carrying over the source-QA loudness.
fn analysis_of(features: &Features, stems: Option<&StemData>, qa: &SourceQa) -> Analysis {
    let mut a = analysis::analyze(features, stems);
    a.integrated_lufs = Some(qa.integrated_lufs);
    a.true_peak_dbtp = Some(qa.true_peak_db);
    a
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
        progress.check()?;
        progress.stage("Analysing structure");
        let features = analysis::features::compute(&audio);
        let analysis = analysis_of(&features, None, &qa);
        Ok(Track {
            path: path.to_path_buf(),
            hash,
            probe,
            audio: Arc::new(audio),
            qa,
            overview,
            layers: Arc::new(layers),
            features: Arc::new(features),
            analysis: RwLock::new(Arc::new(analysis)),
            stems: RwLock::new(None),
            stem_layers: Mutex::new(None),
        })
    }

    /// A track from audio already in memory (tests, tools): no file, no source QA findings.
    pub fn from_audio(name: &str, audio: Stereo, progress: &Progress) -> Result<Track> {
        let probe = Probe { codec: "pcm_f32le".into(), sample_rate: audio.rate, channels: 2, duration_s: audio.duration_s(), title: Some(name.into()), ..Default::default() };
        let layers = decompose::decompose(&audio, progress)?;
        let overview = qa::overview(&audio, 4000);
        let qa = SourceQa { lossless: true, integrated_lufs: render::loudness(&[audio.l.clone(), audio.r.clone()], &Layout::builtin("2.0").unwrap(), audio.rate), ..Default::default() };
        let features = analysis::features::compute(&audio);
        let analysis = analysis_of(&features, None, &qa);
        Ok(Track {
            path: PathBuf::from(name),
            hash: "0".repeat(32),
            probe,
            audio: Arc::new(audio),
            qa,
            overview,
            layers: Arc::new(layers),
            features: Arc::new(features),
            analysis: RwLock::new(Arc::new(analysis)),
            stems: RwLock::new(None),
            stem_layers: Mutex::new(None),
        })
    }

    /// Atmosify's own analysis of the song (with stem activity once separated).
    pub fn analysis(&self) -> Arc<Analysis> {
        self.analysis.read().clone()
    }

    /// Re-run the structure analysis (with the stems, if separated).
    pub fn reanalyze(&self) -> Arc<Analysis> {
        let stems = self.stem_data();
        let a = Arc::new(analysis_of(&self.features, stems.as_deref(), &self.qa));
        *self.analysis.write() = a.clone();
        a
    }

    pub fn stem_data(&self) -> Option<Arc<StemData>> {
        self.stems.read().clone()
    }

    /// Keep separated stems; the structure analysis is re-run with their activity.
    pub fn set_stems(&self, data: StemData) {
        *self.stem_layers.lock() = None;
        *self.stems.write() = Some(Arc::new(data));
        self.reanalyze();
    }

    /// Separate this track per `plan` (or load the cached stems) and keep them.
    pub fn separate(&self, plan: &SepPlan, device: Device, progress: &Progress) -> Result<Arc<StemData>> {
        if let Some(d) = self.stem_data()
            && &d.plan == plan
        {
            return Ok(d);
        }
        let set = separate::separate_cached(&self.path, &self.hash, self.probe.duration_s, plan, device, progress)?;
        progress.check()?;
        let data = stems::prepare(&set, &self.audio, progress)?;
        self.set_stems(data);
        Ok(self.stem_data().unwrap())
    }

    /// Separate with the plan for the *Separation quality* knob, if a model is installed.
    /// `Ok(None)` when no separation model is installed.
    pub fn separate_for(&self, p: &ParamValues, device: Device, progress: &Progress) -> Result<Option<Arc<StemData>>> {
        match separate::plan_for(&p.choice("separation_quality")) {
            Some(plan) => self.separate(&plan, device, progress).map(Some),
            None => Ok(None),
        }
    }

    /// Whether these knobs render from stems (Use stems on and stems present).
    pub fn uses_stems(&self, p: &ParamValues) -> bool {
        p.b("use_stems") && self.stems.read().is_some()
    }

    /// The layer set for these knobs: the stem set (built for the current separation
    /// character, then cached) or the DSP-only set.
    pub fn layers_for(&self, p: &ParamValues, progress: Option<&Progress>) -> Result<Arc<LayerSet>> {
        let Some(data) = self.stem_data().filter(|_| p.b("use_stems")) else { return Ok(self.layers.clone()) };
        let key = (p.f("separation_character").clamp(0.0, 1.0) * 100.0).round() as u32;
        if let Some((k, l)) = &*self.stem_layers.lock()
            && *k == key
        {
            return Ok(l.clone());
        }
        let quiet = Progress::default();
        let set = Arc::new(stems::layers(&data, &self.audio, key as f32 / 100.0, progress.unwrap_or(&quiet))?);
        *self.stem_layers.lock() = Some((key, set.clone()));
        Ok(set)
    }

    /// Stem activity, drum crashes and the analysis events, for accents.
    pub fn cues(&self, analysis: &Analysis) -> Cues {
        let mut events = analysis.events.clone();
        let mut activity = Default::default();
        if let Some(d) = self.stem_data() {
            activity = d.names.iter().cloned().zip(d.activity.iter().cloned()).collect();
            events.extend(d.crashes.iter().cloned());
        }
        events.sort_by(|a, b| a.time_s.total_cmp(&b.time_s));
        Cues { activity, events }
    }

    pub fn display_name(&self) -> String {
        match (&self.probe.artist, &self.probe.title) {
            // Some taggers put the artist in the title too: no "A - A - Title".
            (Some(a), Some(t)) if t.starts_with(&format!("{a} - ")) => t.clone(),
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
pub fn render_raw(track: &Track, p: &ParamValues, engine: EngineKind, layout: &Layout, edits: &SceneEdits, progress: Option<&Progress>) -> Result<(Scene, Vec<Vec<f32>>)> {
    let layers = track.layers_for(p, progress)?;
    let analysis = edits.analysis_for(track);
    let cues = track.cues(&analysis);
    let ctx = SceneCtx {
        layout,
        rate: track.rate(),
        len: layers.len as u64,
        stems: layers.stems.as_ref(),
        cues: Some(&cues),
        overrides: &edits.overrides,
        accents: &edits.accents,
        analysis: Some(&analysis),
    };
    let scene = placement::build_scene(&ctx, p, engine);
    if let Some(pr) = progress {
        pr.stage(format!("Rendering {} ({} objects)", layout.name, scene.objects.len()));
    }
    let chans = render::render_scene(&scene, &layers, layout, progress)?;
    Ok((scene, chans))
}

/// Full render for a target: scene → speakers → room finishing → (binaural) → remaster →
/// master, plus the loudness-matched original for A/B.
pub fn render_for(track: &Track, p: &ParamValues, engine: EngineKind, target: &Target, room: &RoomProfile, edits: &SceneEdits, progress: &Progress) -> Result<Rendered> {
    let t0 = Instant::now();
    let rate = track.rate();
    progress.stage(format!("Rendering {}", target.name()));
    let scene_layout = match target {
        Target::Speakers(l) => room.resolve(l),
        Target::Binaural => Layout::builtin("7.1.4").unwrap(),
    };
    let (scene, mut chans) = render_raw(track, p, engine, &scene_layout, edits, Some(progress))?;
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
    let mut a = vec![vec![0f32; track.audio.len()]; out_layout.channels()];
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

/// Null test (§16.1): Immersion 0 must reproduce the original on L/R and silence elsewhere,
/// with the Director, motion and accents running on the song's sections.
/// Returns the worst residual in dBFS (≤ −90 dB passes).
pub fn null_test(track: &Track, layout: &Layout, p: &ParamValues, engine: EngineKind) -> Result<f32> {
    null_test_with(track, layout, p, engine, &SceneEdits::default())
}

pub fn null_test_with(track: &Track, layout: &Layout, p: &ParamValues, engine: EngineKind, edits: &SceneEdits) -> Result<f32> {
    let mut q = p.clone();
    q.set("immersion", atmosify_core::Value::Num(0.0));
    let (_, chans) = render_raw(track, &q, engine, layout, edits, None)?;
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::separate::StemSet;
    use atmosify_core::{PresetLibrary, Role};

    /// A synthetic song and made-up "stems" (deliberately not summing to the mix).
    fn track_with_stems() -> Track {
        let rate = 48_000u32;
        let n = rate as usize * 6;
        let mut rng = atmosify_dsp::XorShift::new(11);
        let mut l = vec![0f32; n];
        let mut r = vec![0f32; n];
        let mut vox = vec![0f32; n];
        let mut drums = vec![0f32; n];
        for i in 0..n {
            let t = i as f32 / rate as f32;
            let v = if t < 3.5 { 0.2 * (2.0 * std::f32::consts::PI * 330.0 * t).sin() } else { 0.0 };
            let d = if i % 12_000 < 200 { 0.6 * (rng.uniform() - 0.5) } else { 0.0 };
            let pad = 0.1 * (2.0 * std::f32::consts::PI * 220.0 * t).sin();
            vox[i] = v;
            drums[i] = d;
            l[i] = v + d + pad + 0.02 * (rng.uniform() - 0.5);
            r[i] = v + 0.8 * d + 0.7 * pad + 0.02 * (rng.uniform() - 0.5);
        }
        let mix = Stereo { rate, l: l.clone(), r: r.clone() };
        let track = Track::from_audio("synthetic", mix, &Progress::default()).unwrap();
        let st = |a: Vec<f32>, b: Vec<f32>| Stereo { rate, l: a, r: b };
        let other_l: Vec<f32> = (0..n).map(|i| l[i] - vox[i] - drums[i]).collect();
        let other_r: Vec<f32> = (0..n).map(|i| r[i] - vox[i] - 0.8 * drums[i]).collect();
        let set = StemSet {
            model: "test".into(),
            plan: SepPlan { model: "test".into(), shifts: 0, overlap: 0.25 },
            rate,
            names: vec!["drums".into(), "bass".into(), "other".into(), "vocals".into()],
            stems: vec![
                st(drums.iter().map(|v| v * 0.9).collect(), drums.iter().map(|v| v * 0.7).collect()),
                st(vec![0.0; n], vec![0.0; n]),
                st(other_l, other_r),
                st(vox.clone(), vox),
            ],
            device: "test".into(),
            seconds: 0.0,
        };
        let data = stems::prepare(&set, &track.audio, &Progress::default()).unwrap();
        track.set_stems(data);
        track
    }

    /// Sections over the 6-s synthetic song at 240 BPM (1-s bars): intro, chorus, bridge.
    fn sections() -> SceneEdits {
        use atmosify_core::analysis::{Section, SectionLabel};
        let mut a = Analysis { duration_s: 6.0, tempo_bpm: Some(240.0), source: "test".into(), ..Default::default() };
        a.beats = (0..24).map(|i| i as f64 * 0.25).collect();
        a.downbeats = (0..6).map(|i| i as f64).collect();
        a.sections = vec![
            Section::new(0.0, 2.0, SectionLabel::Intro),
            Section::new(2.0, 4.0, SectionLabel::Chorus),
            Section::new(4.0, 6.0, SectionLabel::Bridge),
        ];
        SceneEdits { analysis: Some(Arc::new(a)), ..Default::default() }
    }

    #[test]
    fn director_and_motion_keep_the_null_and_move_only_unpinned_parts() {
        let track = track_with_stems();
        let layout = RoomProfile::living_room().resolve(&Layout::builtin("7.1.4").unwrap());
        let mut p = PresetLibrary::builtin().get("max-wow").unwrap().resolve();
        for (k, v) in [("director_depth", 1.0), ("motion", 1.0)] {
            p.set(k, atmosify_core::Value::Num(v));
        }
        let edits = sections();
        let db = null_test_with(&track, &layout, &p, EngineKind::Parametric, &edits).unwrap();
        assert!(db <= -90.0, "null with Director + motion: {db:.1} dB");
        // Balanced (Immersion 50 %): the chorus is more immersive than the intro.
        let mut b = PresetLibrary::builtin().balanced().resolve();
        b.set("motion", atmosify_core::Value::Num(0.0));
        let (scene, _) = render_raw(&track, &b, EngineKind::Parametric, &layout, &edits, None).unwrap();
        let o = scene.objects.iter().find(|o| o.name == "Other d0 L").expect("other d0");
        let (intro, chorus) = (o.pos_at(48_000), o.pos_at(3 * 48_000 + 24_000));
        let front = |v: atmosify_core::Vec3| v.y;
        assert!(front(chorus) < front(intro) - 0.02, "chorus {chorus:?} vs intro {intro:?}");
        // With motion: unpinned instruments move; the pinned vocal and the low band don't.
        let (scene, chans) = render_raw(&track, &p, EngineKind::Parametric, &layout, &edits, None).unwrap();
        assert!(chans.iter().all(|c| c.iter().all(|v| v.is_finite())));
        let moving: Vec<&atmosify_core::AudioObject> = scene.objects.iter().filter(|o| o.blocks.len() > 8 && o.moves()).collect();
        assert!(moving.iter().any(|o| o.group == "other" && o.role == Role::Direct), "no moving instrument");
        assert!(!moving.iter().any(|o| o.group == "vocals" || o.group == "bass" || o.role == Role::Low || o.role == Role::Ambience));
        // The bridge flies the featured instrument (other) up toward the top.
        let fly = scene.objects.iter().filter(|o| o.group == "other" && o.role == Role::Direct).map(|o| o.pos_at(5 * 48_000).z).fold(0f32, f32::max);
        assert!(fly > 0.3, "fly-over height {fly}");
    }

    #[test]
    fn chorus_lift_moves_the_vocal_reverb_up() {
        let track = track_with_stems();
        let layout = RoomProfile::living_room().resolve(&Layout::builtin("5.1.2-fh").unwrap());
        let p = PresetLibrary::builtin().balanced().resolve();
        let edits = sections();
        let (scene, _) = render_raw(&track, &p, EngineKind::Parametric, &layout, &edits, None).unwrap();
        let lift: Vec<_> = scene.objects.iter().filter(|o| o.name.contains("✦ Chorus lift")).collect();
        assert!(!lift.is_empty(), "no chorus-lift copies");
        for o in &lift {
            assert!(o.gain_db_at(24_000) < -120.0 && o.gain_db_at(3 * 48_000) > -60.0, "{}: on only in the chorus", o.name);
            assert!(o.first_pos().z > 0.3);
        }
        // `move`: the vocal ambience at home is turned down in the chorus.
        let home = scene.objects.iter().find(|o| o.name == "Vocals amb L").unwrap();
        assert!(home.gain_db_at(3 * 48_000) < home.gain_db_at(24_000) - 1.0);
    }

    #[test]
    fn stems_null_test_passes_for_every_preset() {
        let track = track_with_stems();
        let lib = PresetLibrary::builtin();
        for id in ["5.1.2-rh", "7.1.4"] {
            let layout = RoomProfile::living_room().resolve(&Layout::builtin(id).unwrap());
            for preset in &lib.presets {
                let p = preset.resolve();
                assert!(track.uses_stems(&p) || preset.values.get("use_stems").is_some());
                let db = null_test(&track, &layout, &p, preset.engine).unwrap();
                assert!(db <= -90.0, "{} on {id}: {db:.1} dB", preset.name);
            }
        }
    }

    #[test]
    fn stems_render_and_accents_fire() {
        let track = track_with_stems();
        let lib = PresetLibrary::builtin();
        let layout = RoomProfile::living_room().resolve(&Layout::builtin("7.1.4").unwrap());
        let p = lib.get("max-wow").unwrap().resolve();
        // "Vocal entry: reverb up" is off by default (v0.11) …
        let (scene, _) = render_raw(&track, &p, EngineKind::Parametric, &layout, &SceneEdits::default(), None).unwrap();
        assert!(!scene.objects.iter().any(|o| o.name.contains("Vocal entry")));
        // … and fires when enabled.
        let mut edits = SceneEdits::default();
        edits.accents.iter_mut().filter(|a| a.id == "vocal-entry-air").for_each(|a| a.enabled = true);
        let (scene, chans) = render_raw(&track, &p, EngineKind::Parametric, &layout, &edits, None).unwrap();
        assert!(scene.objects.iter().any(|o| o.group == "vocals"));
        // Vocals sing for 3.5 s (≥ 2 s: "vocal entry" fires), then rest 2.5 s (< 4 s: no
        // "instrumental bloom").
        let entry: Vec<_> = scene.objects.iter().filter(|o| o.name.contains("Vocal entry")).collect();
        assert!(!entry.is_empty());
        assert!(entry.iter().all(|o| o.blocks.len() >= 3 && o.blocks[1].gain_db > -60.0 && o.blocks[0].gain_db < -120.0));
        assert!(!scene.objects.iter().any(|o| o.name.contains("Instrumental bloom")));
        assert!(chans.iter().all(|c| c.iter().all(|v| v.is_finite())));
        let heights: f32 = layout.speakers.iter().zip(&chans).filter(|(s, _)| s.is_height()).map(|(_, c)| atmosify_dsp::rms(c)).sum();
        assert!(heights > 1e-4, "heights silent");
    }
}
