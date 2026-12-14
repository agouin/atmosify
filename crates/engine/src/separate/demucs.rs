//! HTDemucs v4 through ONNX Runtime.
//!
//! The ONNX graph is the network core (see `tools/export-demucs-onnx.py`); everything around it
//! is ported from Demucs 4.1 so the result matches PyTorch:
//!
//! - `_spec`: reflect-pad by 3·hop/2 (+ round up to a hop multiple), periodic Hann
//!   STFT (n = 4096, hop = 1024, `normalized=True`), drop the Nyquist bin, keep frames 2..2+T.
//!   Fed to the net as CaC channels `[2·c + (re, im)]`.
//! - `_ispec`: re-add a zero Nyquist bin and two zero frames each side, iSTFT with the same
//!   window (divided by the overlap-added w² envelope), crop. Plus the time branch.
//! - `apply_model`: normalise by the mono mix's mean/std, cut 7.8 s segments with 25 % overlap
//!   (centred zero padding at the edges, reading real context where it exists), triangular
//!   overlap-add weights, optional random "shifts" (≤ 0.5 s) averaged, and bag weighting
//!   (`htdemucs_ft` takes each stem from its specialist).

use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};

use anyhow::{Context, Result, anyhow, bail};
use atmosify_dsp::XorShift;
use atmosify_dsp::stft::Complex32;
use ort::session::Session;
use ort::session::builder::GraphOptimizationLevel;
use ort::value::Tensor;
use parking_lot::Mutex;
use rayon::prelude::*;
use realfft::{ComplexToReal, RealFftPlanner, RealToComplex};

use super::{Device, InstalledModel, SubModel, verify};
use crate::ingest::Stereo;
use crate::progress::Progress;

fn ort_err<E: std::fmt::Display>(e: E) -> anyhow::Error {
    anyhow!("ONNX Runtime: {e}")
}

static ENV: OnceLock<std::result::Result<ort::environment::Environment, String>> = OnceLock::new();

fn environment() -> Result<&'static ort::environment::Environment> {
    ENV.get_or_init(|| ort::init().with_name("atmosify").build().map_err(|e| e.to_string())).as_ref().map_err(|e| anyhow!("ONNX Runtime init: {e}"))
}

/// Directories searched for the CUDA 13 runtime, cuBLAS, cuFFT, cuRAND and cuDNN 9:
/// `$ATMOSIFY_CUDA_LIBS` (colon-separated), `~/.local/share/atmosify/cuda/**/lib` (NVIDIA's pip
/// wheels installed with `pip install --target`), `/usr/local/cuda/lib64`, `/usr/lib64`.
fn cuda_dirs() -> Vec<PathBuf> {
    let mut dirs: Vec<PathBuf> = vec![];
    if let Some(v) = std::env::var_os("ATMOSIFY_CUDA_LIBS") {
        dirs.extend(std::env::split_paths(&v));
    }
    if let Some(root) = crate::ingest::data_dir().map(|d| d.join("cuda")) {
        let mut stack = vec![root];
        while let Some(d) = stack.pop() {
            let Ok(rd) = std::fs::read_dir(&d) else { continue };
            for e in rd.flatten() {
                let p = e.path();
                if p.is_dir() {
                    if p.file_name().is_some_and(|n| n == "lib") {
                        dirs.push(p.clone());
                    }
                    stack.push(p);
                }
            }
        }
    }
    dirs.push("/usr/local/cuda/lib64".into());
    dirs.push("/usr/lib64".into());
    dirs
}

static CUDA: OnceLock<std::result::Result<(), String>> = OnceLock::new();

/// Preload CUDA + cuDNN so ONNX Runtime's CUDA provider resolves them without `LD_LIBRARY_PATH`.
fn cuda_ready() -> std::result::Result<(), String> {
    CUDA.get_or_init(|| {
        let dirs = cuda_dirs();
        let find = |name: &str| dirs.iter().map(|d| d.join(name)).find(|p| p.exists());
        let mut missing = vec![];
        for lib in ort::ep::cuda::CUDA_DYLIBS.iter().chain(ort::ep::cuda::CUDNN_DYLIBS) {
            match find(lib) {
                Some(p) => {
                    if let Err(e) = ort::util::preload_dylib(&p) {
                        return Err(format!("loading {}: {e}", p.display()));
                    }
                }
                None => missing.push(*lib),
            }
        }
        if missing.is_empty() { Ok(()) } else { Err(format!("CUDA libraries not found: {}", missing.join(", "))) }
    })
    .clone()
}

/// GPU memory the separator may use: `$ATMOSIFY_GPU_MEM_GB`, default 8 GB.
fn gpu_mem_limit_mib() -> usize {
    std::env::var("ATMOSIFY_GPU_MEM_GB").ok().and_then(|s| s.parse::<f64>().ok()).map_or(8 * 1024, |g| (g * 1024.0) as usize)
}

/// Free memory on GPU 0 (MiB) per `nvidia-smi`, if it is available.
pub fn gpu_free_mib() -> Option<u64> {
    let out = std::process::Command::new("nvidia-smi").args(["--query-gpu=memory.free", "--format=csv,noheader,nounits", "-i", "0"]).output().ok()?;
    String::from_utf8_lossy(&out.stdout).trim().parse().ok()
}

fn session(path: &Path, cuda: bool, threads: usize) -> Result<Session> {
    let env = environment()?;
    let mut b = Session::builder(env)
        .map_err(ort_err)?
        .with_optimization_level(GraphOptimizationLevel::Level3)
        .map_err(ort_err)?
        .with_intra_threads(threads)
        .map_err(ort_err)?;
    if cuda {
        // Full fp32 (TF32 would cost ~60 dB SNR), and a bounded arena so other GPU users keep theirs.
        let ep = ort::ep::CUDA::default().with_tf32(false).with_memory_limit(gpu_mem_limit_mib() << 20);
        b = b.with_execution_providers([ep.build().error_on_failure()]).map_err(ort_err)?;
    }
    b.commit_from_file(path).map_err(ort_err)
}

/// Periodic Hann (torch.hann_window default).
fn hann(n: usize) -> Vec<f32> {
    (0..n).map(|k| (0.5 - 0.5 * (2.0 * std::f64::consts::PI * k as f64 / n as f64).cos()) as f32).collect()
}

/// HTDemucs `_spec` / `_ispec` for a fixed segment length.
pub struct SpecTools {
    pub n: usize,
    pub hop: usize,
    /// Segment length (samples) and frame count `T = ⌈len / hop⌉`.
    pub len: usize,
    pub frames: usize,
    win: Vec<f32>,
    /// 1 / Σ w² (overlap-added), per position mod hop (constant in the cropped region).
    env_inv: Vec<f32>,
    fwd: Arc<dyn RealToComplex<f32>>,
    inv: Arc<dyn ComplexToReal<f32>>,
}

impl SpecTools {
    pub fn new(n: usize, hop: usize, len: usize) -> SpecTools {
        assert_eq!(hop * 4, n, "HTDemucs uses hop = nfft / 4");
        let mut planner = RealFftPlanner::<f32>::new();
        let win = hann(n);
        let env_inv = (0..hop).map(|t| 1.0 / (0..n / hop).map(|m| win[t + m * hop].powi(2)).sum::<f32>()).collect();
        SpecTools { n, hop, len, frames: len.div_ceil(hop), win, env_inv, fwd: planner.plan_fft_forward(n), inv: planner.plan_fft_inverse(n) }
    }

    pub fn bins(&self) -> usize {
        self.n / 2
    }

    /// Left pad (3·hop/2), in samples of the original segment.
    fn pad(&self) -> usize {
        self.hop / 2 * 3
    }

    /// `_spec` + `_magnitude` (CaC) of one stereo segment into `out` = `[4][bins][frames]`.
    pub fn spec(&self, ch: [&[f32]; 2], out: &mut [f32]) {
        let (n, hop, t_n, bins) = (self.n, self.hop, self.frames, self.bins());
        assert_eq!(out.len(), 4 * bins * t_n);
        let pad = self.pad();
        let right = pad + t_n * hop - self.len;
        let scale = 1.0 / (n as f32).sqrt();
        for (c, x) in ch.iter().enumerate() {
            assert_eq!(x.len(), self.len);
            assert!(pad < x.len() && right < x.len());
            // torch reflect padding (edge sample not repeated).
            let xp: Vec<f32> = (0..pad + self.len + right)
                .map(|i| {
                    let j = i as isize - pad as isize;
                    let l = self.len as isize;
                    let k = if j < 0 { -j } else if j >= l { 2 * (l - 1) - j } else { j };
                    x[k as usize]
                })
                .collect();
            let frames: Vec<Vec<Complex32>> = (0..t_n)
                .into_par_iter()
                .map_init(
                    || (self.fwd.make_input_vec(), self.fwd.make_scratch_vec()),
                    |(buf, scratch), f| {
                        let s = f * hop;
                        for (k, v) in buf.iter_mut().enumerate() {
                            *v = xp[s + k] * self.win[k];
                        }
                        let mut o = self.fwd.make_output_vec();
                        self.fwd.process_with_scratch(buf, &mut o, scratch).expect("fft");
                        o
                    },
                )
                .collect();
            let (re, im) = out[2 * c * bins * t_n..(2 * c + 2) * bins * t_n].split_at_mut(bins * t_n);
            for (f, o) in frames.iter().enumerate() {
                for k in 0..bins {
                    re[k * t_n + f] = o[k].re * scale;
                    im[k * t_n + f] = o[k].im * scale;
                }
            }
        }
    }

    /// `_ispec` of one stem's CaC spectrum `z` = `[4][bins][frames]`, **added** to `dst`.
    pub fn ispec_add(&self, z: &[f32], dst: [&mut [f32]; 2]) {
        let (n, hop, t_n, bins) = (self.n, self.hop, self.frames, self.bins());
        let pad = self.pad() as isize;
        let scale = 1.0 / (n as f32).sqrt();
        for (c, out) in dst.into_iter().enumerate() {
            let (re, im) = z[2 * c * bins * t_n..(2 * c + 2) * bins * t_n].split_at(bins * t_n);
            // Frames in parallel, then a sequential overlap-add (frames overlap 4×).
            let frames: Vec<Vec<f32>> = (0..t_n)
                .into_par_iter()
                .map_init(
                    || (self.inv.make_input_vec(), self.inv.make_scratch_vec()),
                    |(spec, scratch), f| {
                        for k in 0..bins {
                            spec[k] = Complex32::new(re[k * t_n + f], im[k * t_n + f]);
                        }
                        spec[0].im = 0.0;
                        spec[bins] = Complex32::new(0.0, 0.0);
                        let mut y = self.inv.make_output_vec();
                        self.inv.process_with_scratch(spec, &mut y, scratch).expect("ifft");
                        for (v, w) in y.iter_mut().zip(&self.win) {
                            *v *= w * scale;
                        }
                        y
                    },
                )
                .collect();
            let mut acc = vec![0f32; self.len];
            for (f, y) in frames.iter().enumerate() {
                let start = (f * hop) as isize - pad;
                for (k, v) in y.iter().enumerate() {
                    let t = start + k as isize;
                    if t >= 0 && (t as usize) < self.len {
                        acc[t as usize] += v;
                    }
                }
            }
            for (t, (d, a)) in out.iter_mut().zip(&acc).enumerate() {
                *d += a * self.env_inv[(t + pad as usize) % hop];
            }
        }
    }
}

struct Net {
    sub: SubModel,
    path: PathBuf,
}

/// One segment's estimate: `[stem][channel][sample]` (unused stems empty).
type SegEst = Vec<[Vec<f32>; 2]>;

/// Sessions for one net, created while it runs and dropped after (each CPU session holds a few
/// GB of activations in its arena). On the CPU, several sessions with a share of the cores run
/// segments concurrently: one session can't keep 48 cores busy (measured: 6 × 8 threads is
/// 2.8× faster than 1 × 48). On CUDA, one session.
struct Pool {
    sessions: Vec<Mutex<Session>>,
    cuda: bool,
}

pub struct Demucs {
    pub model: InstalledModel,
    nets: Vec<Net>,
    spec: SpecTools,
    device: Device,
    want_cuda: bool,
    workers: usize,
    batch: Option<usize>,
    /// What actually ran (for the UI / provenance).
    used: Mutex<Option<bool>>,
}

/// A stereo signal viewed through a window `[off, off + len)` of a base buffer; reads outside the
/// base are zeros (Demucs `TensorChunk`).
struct View<'a> {
    base: [&'a [f32]; 2],
    off: isize,
    len: usize,
}

impl View<'_> {
    /// `TensorChunk.padded(target)`: centred, with real context from the base where it exists.
    fn padded(&self, target: usize) -> [Vec<f32>; 2] {
        let delta = target - self.len;
        let start = self.off - (delta / 2) as isize;
        self.base.map(|b| {
            (0..target)
                .map(|i| {
                    let t = start + i as isize;
                    if t >= 0 && (t as usize) < b.len() { b[t as usize] } else { 0.0 }
                })
                .collect()
        })
    }
}

fn cores() -> usize {
    std::thread::available_parallelism().map_or(8, |n| n.get())
}

impl Demucs {
    /// Verify the model files and decide the device. Sessions are created per net when it runs.
    pub fn load(model: &InstalledModel, device: Device) -> Result<Demucs> {
        let first = model.models.first().context("empty model")?;
        if first.audio_channels != 2 {
            bail!("{}: expected a stereo model", model.id);
        }
        let want_cuda = match device {
            Device::Cpu => false,
            Device::Cuda => {
                cuda_ready().map_err(|e| anyhow!("CUDA requested but unavailable: {e}"))?;
                true
            }
            // Auto also leaves a busy GPU alone (e.g. another app holding most of its memory).
            Device::Auto => match (cuda_ready(), gpu_free_mib()) {
                (Ok(()), Some(free)) if free as usize >= gpu_mem_limit_mib() => true,
                (Ok(()), Some(free)) => {
                    tracing::info!("separation on the CPU: the GPU has only {:.1} GB free", free as f64 / 1024.0);
                    false
                }
                (Ok(()), None) => true,
                (Err(e), _) => {
                    tracing::info!("separation on the CPU: {e}");
                    false
                }
            },
        };
        let mut nets = vec![];
        for sub in &model.models {
            let path = model.dir.join(&sub.file);
            verify(&path, &sub.sha256)?;
            nets.push(Net { sub: sub.clone(), path });
        }
        let env_usize = |k: &str| std::env::var(k).ok().and_then(|s| s.parse::<usize>().ok()).filter(|v| *v > 0);
        Ok(Demucs {
            model: model.clone(),
            spec: SpecTools::new(first.nfft, first.hop, first.segment_samples),
            nets,
            device,
            want_cuda,
            workers: env_usize("ATMOSIFY_SEP_WORKERS").unwrap_or((cores() / 8).clamp(1, 6)),
            batch: env_usize("ATMOSIFY_SEP_BATCH"),
            used: Mutex::new(None),
        })
    }

    fn pool(&self, mi: usize, allow_cuda: bool) -> Result<Pool> {
        let path = &self.nets[mi].path;
        if allow_cuda && self.want_cuda {
            match session(path, true, 4) {
                Ok(s) => return Ok(Pool { sessions: vec![Mutex::new(s)], cuda: true }),
                Err(e) if self.device == Device::Cuda => return Err(e),
                Err(e) => tracing::warn!("CUDA session failed, using the CPU: {e:#}"),
            }
        }
        let threads = (cores() / self.workers).max(1);
        let sessions = std::thread::scope(|sc| {
            let hs: Vec<_> = (0..self.workers).map(|_| sc.spawn(|| session(path, false, threads))).collect();
            hs.into_iter().map(|h| h.join().unwrap_or_else(|_| Err(anyhow!("session thread panicked"))).map(Mutex::new)).collect::<Result<Vec<_>>>()
        })?;
        Ok(Pool { sessions, cuda: false })
    }

    fn batch_for(&self, pool: &Pool) -> usize {
        self.batch.unwrap_or(if pool.cuda { 4 } else { 1 })
    }

    pub fn device_name(&self) -> String {
        let cpu = format!("CPU ({}×{} threads)", self.workers, (cores() / self.workers).max(1));
        match *self.used.lock() {
            Some(true) => "CUDA".into(),
            Some(false) => cpu,
            None if self.want_cuda => "CUDA".into(),
            None => cpu,
        }
    }

    pub fn sources(&self) -> &[String] {
        &self.model.sources
    }

    /// Run net `mi` on a batch of segments (each exactly `segment_samples` long). Returns, per
    /// segment, per *used* stem, the stereo estimate (unused stems are left empty).
    fn infer(&self, pool: &Pool, mi: usize, worker: usize, segs: &[[Vec<f32>; 2]], used: &[usize]) -> Result<Vec<SegEst>> {
        let net = &self.nets[mi];
        let (l, t_n, bins) = (self.spec.len, self.spec.frames, self.spec.bins());
        let b = segs.len();
        let s_n = net.sub.sources.len();
        let mut mix = vec![0f32; b * 2 * l];
        let mut mag = vec![0f32; b * 4 * bins * t_n];
        for (i, seg) in segs.iter().enumerate() {
            for c in 0..2 {
                mix[(i * 2 + c) * l..(i * 2 + c + 1) * l].copy_from_slice(&seg[c]);
            }
            self.spec.spec([&seg[0], &seg[1]], &mut mag[i * 4 * bins * t_n..(i + 1) * 4 * bins * t_n]);
        }
        let mix_t = Tensor::from_array(([b, 2, l], mix)).map_err(ort_err)?;
        let mag_t = Tensor::from_array(([b, 4, bins, t_n], mag)).map_err(ort_err)?;
        let (spec, wave) = {
            let mut sess = pool.sessions[worker % pool.sessions.len()].lock();
            let outs = sess.run(ort::inputs!["mix" => mix_t, "mag" => mag_t]).map_err(ort_err)?;
            let (_, spec) = outs["spec"].try_extract_tensor::<f32>().map_err(ort_err)?;
            let (_, wave) = outs["wave"].try_extract_tensor::<f32>().map_err(ort_err)?;
            (spec.to_vec(), wave.to_vec())
        };
        let zlen = 4 * bins * t_n;
        if spec.len() != b * s_n * zlen || wave.len() != b * s_n * 2 * l {
            bail!("unexpected output shape from {}", net.sub.file);
        }
        Ok((0..b)
            .map(|i| {
                (0..s_n)
                    .map(|s| {
                        if !used.contains(&s) {
                            return [vec![], vec![]];
                        }
                        let w0 = ((i * s_n + s) * 2) * l;
                        let mut out = [wave[w0..w0 + l].to_vec(), wave[w0 + l..w0 + 2 * l].to_vec()];
                        let z0 = (i * s_n + s) * zlen;
                        let [a, c] = &mut out;
                        self.spec.ispec_add(&spec[z0..z0 + zlen], [a.as_mut_slice(), c.as_mut_slice()]);
                        out
                    })
                    .collect()
            })
            .collect())
    }

    /// `apply_model(split=True)` on a view: returns `[stem][ch][len]` (used stems only).
    fn apply_split(&self, pool: &Pool, mi: usize, v: &View, overlap: f32, used: &[usize], tick: &mut dyn FnMut() -> Result<()>) -> Result<Vec<[Vec<f32>; 2]>> {
        let seg = self.spec.len;
        let s_n = self.nets[mi].sub.sources.len();
        let stride = ((1.0 - overlap as f64) * seg as f64) as usize;
        let half = seg / 2;
        let weight: Vec<f32> = (1..=half).chain((1..=seg - half).rev()).map(|w| w as f32 / half.max(seg - half) as f32).collect();
        let mut out: Vec<[Vec<f32>; 2]> = (0..s_n).map(|s| if used.contains(&s) { [vec![0f32; v.len], vec![0f32; v.len]] } else { [vec![], vec![]] }).collect();
        let mut sum_w = vec![0f32; v.len];
        let offsets: Vec<usize> = (0..v.len).step_by(stride.max(1)).collect();
        let groups: Vec<&[usize]> = offsets.chunks(self.batch_for(pool)).collect();
        let workers = pool.sessions.len();
        // Run the batches on the session pool, `workers` at a time, then overlap-add in order
        // (deterministic regardless of scheduling).
        for wave in groups.chunks(workers) {
            let results: Vec<Result<Vec<SegEst>>> = std::thread::scope(|sc| {
                let handles: Vec<_> = wave
                    .iter()
                    .enumerate()
                    .map(|(w, group)| {
                        sc.spawn(move || {
                            let inputs: Vec<[Vec<f32>; 2]> = group
                                .iter()
                                .map(|&o| View { base: v.base, off: v.off + o as isize, len: seg.min(v.len - o) }.padded(seg))
                                .collect();
                            self.infer(pool, mi, w, &inputs, used)
                        })
                    })
                    .collect();
                handles.into_iter().map(|h| h.join().unwrap_or_else(|_| Err(anyhow!("separation worker panicked")))).collect()
            });
            for (group, res) in wave.iter().zip(results) {
            let res = res?;
            for (&o, est) in group.iter().zip(res) {
                let sub_len = seg.min(v.len - o);
                let trim = (seg - sub_len) / 2; // center_trim: extra sample comes off the right
                for &s in used {
                    for c in 0..2 {
                        let dst = &mut out[s][c][o..o + sub_len];
                        for (i, d) in dst.iter_mut().enumerate() {
                            *d += weight[i] * est[s][c][trim + i];
                        }
                    }
                }
                for (i, w) in sum_w[o..o + sub_len].iter_mut().enumerate() {
                    *w += weight[i];
                }
                tick()?;
            }
            }
        }
        for s in used {
            for ch in out[*s].iter_mut() {
                ch.iter_mut().zip(&sum_w).for_each(|(x, w)| *x /= *w);
            }
        }
        Ok(out)
    }

    fn segments(&self, len: usize, overlap: f32) -> usize {
        let stride = ((1.0 - overlap as f64) * self.spec.len as f64) as usize;
        len.div_ceil(stride.max(1))
    }

    /// Separate a stereo mix at the model's rate. Returns one stereo stem per source
    /// (`self.sources()` order). Deterministic for a given `seed`.
    pub fn separate(&self, mix: &Stereo, shifts: usize, overlap: f32, seed: u64, progress: &Progress) -> Result<Vec<Stereo>> {
        let rate = self.model.rate();
        if mix.rate != rate {
            bail!("separator expects {rate} Hz input, got {}", mix.rate);
        }
        let n = mix.len();
        let s_n = self.model.sources.len();
        if n == 0 {
            return Ok((0..s_n).map(|_| Stereo { rate, ..Default::default() }).collect());
        }
        // api.py: normalise by the mono reference's mean and (unbiased) std.
        let mono: Vec<f64> = mix.l.iter().zip(&mix.r).map(|(a, b)| (*a as f64 + *b as f64) / 2.0).collect();
        let mean = mono.iter().sum::<f64>() / n as f64;
        let var = mono.iter().map(|v| (v - mean).powi(2)).sum::<f64>() / (n.max(2) - 1) as f64;
        let std = var.sqrt() + 1e-8;
        let norm = |x: &[f32]| -> Vec<f32> { x.iter().map(|v| ((*v as f64 - mean) / std) as f32).collect() };
        let x = [norm(&mix.l), norm(&mix.r)];

        let max_shift = (0.5 * rate as f64) as usize;
        let passes = shifts.max(1);
        let total = self.nets.len() * passes * self.segments(n + if shifts > 0 { max_shift } else { 0 }, overlap);
        let done = std::cell::Cell::new(0usize);
        let label = format!("Separating stems ({}, {})", self.model.id, self.device_name());
        progress.stage(&label);
        let mut tick = || -> Result<()> {
            done.set(done.get() + 1);
            progress.set(done.get() as f32 / total.max(1) as f32);
            progress.check()
        };

        let mut est: Vec<[Vec<f64>; 2]> = (0..s_n).map(|_| [vec![0f64; n], vec![0f64; n]]).collect();
        let mut totals = vec![0f64; s_n];
        let mut rng = XorShift::new(seed as u32 ^ 0x9E37_79B9);
        for mi in 0..self.nets.len() {
            let w = &self.model.weights[mi];
            let used: Vec<usize> = (0..s_n).filter(|&s| w.get(s).copied().unwrap_or(0.0) > 0.0).collect();
            let mut pool = self.pool(mi, true)?;
            *self.used.lock() = Some(pool.cuda);
            let rng_at_start = rng.clone();
            let done_at_start = done.get();
            let run = |pool: &Pool, rng: &mut XorShift, tick: &mut dyn FnMut() -> Result<()>| -> Result<Vec<[Vec<f32>; 2]>> {
            Ok(if shifts > 0 {
                let padded: [Vec<f32>; 2] = x.clone().map(|c| {
                    let mut p = vec![0f32; max_shift];
                    p.extend_from_slice(&c);
                    p.resize(n + 2 * max_shift, 0.0);
                    p
                });
                let mut acc: Vec<[Vec<f32>; 2]> = (0..s_n).map(|s| if used.contains(&s) { [vec![0f32; n], vec![0f32; n]] } else { [vec![], vec![]] }).collect();
                for _ in 0..shifts {
                    let offset = (rng.next_u64() % (max_shift as u64 + 1)) as usize;
                    let v = View { base: [&padded[0], &padded[1]], off: offset as isize, len: n + max_shift - offset };
                    let r = self.apply_split(pool, mi, &v, overlap, &used, tick)?;
                    for &s in &used {
                        for c in 0..2 {
                            for (a, b) in acc[s][c].iter_mut().zip(&r[s][c][max_shift - offset..]) {
                                *a += b;
                            }
                        }
                    }
                }
                for &s in &used {
                    for ch in acc[s].iter_mut() {
                        ch.iter_mut().for_each(|v| *v /= shifts as f32);
                    }
                }
                acc
            } else {
                let v = View { base: [&x[0], &x[1]], off: 0, len: n };
                self.apply_split(pool, mi, &v, overlap, &used, tick)?
            })
            };
            let out = match run(&pool, &mut rng, &mut tick) {
                Ok(o) => o,
                // CUDA can still fail at run time (out of GPU memory): redo this net on the CPU.
                Err(e) if pool.cuda && self.device == Device::Auto && !progress.cancelled() => {
                    tracing::warn!("CUDA run failed, retrying on the CPU: {e:#}");
                    drop(pool);
                    pool = self.pool(mi, false)?;
                    *self.used.lock() = Some(false);
                    rng = rng_at_start;
                    done.set(done_at_start);
                    run(&pool, &mut rng, &mut tick)?
                }
                Err(e) => return Err(e),
            };
            drop(pool);
            for &s in &used {
                for c in 0..2 {
                    for (e, o) in est[s][c].iter_mut().zip(&out[s][c]) {
                        *e += *o as f64 * w[s] as f64;
                    }
                }
                totals[s] += w[s] as f64;
            }
        }
        Ok(est
            .into_iter()
            .zip(totals)
            .map(|([l, r], t)| {
                let f = |c: Vec<f64>| -> Vec<f32> { c.into_iter().map(|v| (v / t.max(1e-12) * std + mean) as f32).collect() };
                Stereo { rate, l: f(l), r: f(r) }
            })
            .collect())
    }

    /// The raw model on one segment (exactly `segment_samples` long): `[stem][ch][len]`, all stems.
    pub fn model_forward(&self, mi: usize, seg: [Vec<f32>; 2]) -> Result<Vec<[Vec<f32>; 2]>> {
        let all: Vec<usize> = (0..self.nets[mi].sub.sources.len()).collect();
        let pool = self.pool(mi, true)?;
        Ok(self.infer(&pool, mi, 0, &[seg], &all)?.remove(0))
    }

    pub fn spec_tools(&self) -> &SpecTools {
        &self.spec
    }
}

#[cfg(test)]
mod tests {
    //! Parity with PyTorch, against the reference vectors the exporter writes. Skipped (with a
    //! note) when no model is installed.
    use super::*;
    use crate::separate::installed;

    fn load_f32(path: &Path) -> Vec<f32> {
        std::fs::read(path).unwrap().as_chunks::<4>().0.iter().map(|b| f32::from_le_bytes(*b)).collect()
    }

    fn snr_db(got: &[f32], want: &[f32]) -> f64 {
        let (mut p, mut e) = (0f64, 0f64);
        for (g, w) in got.iter().zip(want) {
            p += (*w as f64).powi(2);
            e += (*g as f64 - *w as f64).powi(2);
        }
        10.0 * (p / e.max(1e-30)).log10()
    }

    fn model() -> Option<InstalledModel> {
        let m = installed("htdemucs");
        if m.is_none() {
            eprintln!("skipped: htdemucs not installed (tools/export-demucs-onnx.py htdemucs)");
        }
        m
    }

    #[test]
    fn spec_matches_torch() {
        let Some(m) = model() else { return };
        let (mix_p, mix_shape) = m.testvec_path("mix").unwrap();
        let (mag_p, _) = m.testvec_path("mag").unwrap();
        let mix = load_f32(&mix_p);
        let want = load_f32(&mag_p);
        let l = mix_shape[1];
        let sub = &m.models[0];
        let st = SpecTools::new(sub.nfft, sub.hop, sub.segment_samples);
        let mut got = vec![0f32; want.len()];
        st.spec([&mix[..l], &mix[l..]], &mut got);
        let snr = snr_db(&got, &want);
        assert!(snr > 100.0, "STFT differs from torch: {snr:.1} dB");
    }

    #[test]
    fn ispec_inverts_spec() {
        let st = SpecTools::new(4096, 1024, 343_980);
        let mut rng = XorShift::new(9);
        let x: Vec<f32> = (0..st.len).map(|i| (i as f32 * 0.01).sin() * 0.5 + 0.1 * (rng.uniform() - 0.5)).collect();
        let y: Vec<f32> = x.iter().rev().copied().collect();
        let mut z = vec![0f32; 4 * st.bins() * st.frames];
        st.spec([&x, &y], &mut z);
        let mut a = vec![0f32; st.len];
        let mut b = vec![0f32; st.len];
        st.ispec_add(&z, [&mut a, &mut b]);
        // `_spec` drops the two frames at each end, so HTDemucs's own pair doesn't reconstruct
        // the first/last ~1.5k samples (segment overlap-add hides that). Inside, only the
        // dropped Nyquist bin is lost.
        let (i0, i1) = (2 * st.n, st.len - 2 * st.n);
        let (sa, sb) = (snr_db(&a[i0..i1], &x[i0..i1]), snr_db(&b[i0..i1], &y[i0..i1]));
        assert!(sa > 60.0 && sb > 60.0, "{sa} {sb}");
    }

    #[test]
    fn forward_matches_torch() {
        let Some(m) = model() else { return };
        let (mix_p, mix_shape) = m.testvec_path("mix").unwrap();
        let (full_p, _) = m.testvec_path("full").unwrap();
        let mix = load_f32(&mix_p);
        let want = load_f32(&full_p);
        let l = mix_shape[1];
        let net = Demucs::load(&m, Device::Cpu).unwrap();
        let out = net.model_forward(0, [mix[..l].to_vec(), mix[l..].to_vec()]).unwrap();
        let got: Vec<f32> = out.iter().flat_map(|[a, b]| a.iter().chain(b.iter()).copied()).collect();
        let snr = snr_db(&got, &want);
        assert!(snr > 50.0, "forward differs from torch: {snr:.1} dB");
    }

    #[test]
    fn apply_model_matches_torch() {
        let Some(m) = model() else { return };
        let (song_p, song_shape) = m.testvec_path("song").unwrap();
        let (sep_p, _) = m.testvec_path("song_sep").unwrap();
        let song = load_f32(&song_p);
        let want = load_f32(&sep_p);
        let n = song_shape[1];
        let net = Demucs::load(&m, Device::Cpu).unwrap();
        // The reference ran apply_model directly (no api.py normalisation): undo ours.
        let x = Stereo { rate: m.rate(), l: song[..n].to_vec(), r: song[n..].to_vec() };
        let v = View { base: [&x.l, &x.r], off: 0, len: n };
        let used: Vec<usize> = (0..4).collect();
        let pool = net.pool(0, false).unwrap();
        let out = net.apply_split(&pool, 0, &v, 0.25, &used, &mut || Ok(())).unwrap();
        let got: Vec<f32> = out.iter().flat_map(|[a, b]| a.iter().chain(b.iter()).copied()).collect();
        let snr = snr_db(&got, &want);
        assert!(snr > 50.0, "apply_model differs from torch: {snr:.1} dB");
    }
}
