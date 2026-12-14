//! Debug/bench: separate a file with a given model and print per-stem levels and timing.
//! `cargo run --release -p atmosify-engine --example separate -- song.flac [model] [shifts] [overlap]`
use atmosify_engine::separate::{self, Device, demucs::Demucs};
use atmosify_engine::{Progress, ingest};

fn db(x: &[f32]) -> f32 {
    20.0 * atmosify_dsp::rms(x).max(1e-9).log10()
}

fn main() -> anyhow::Result<()> {
    let args: Vec<String> = std::env::args().collect();
    let path = std::path::Path::new(&args[1]);
    let id = args.get(2).map(String::as_str).unwrap_or("htdemucs");
    let shifts: usize = args.get(3).and_then(|s| s.parse().ok()).unwrap_or(0);
    let overlap: f32 = args.get(4).and_then(|s| s.parse().ok()).unwrap_or(0.25);
    let m = separate::installed(id).expect("model not installed");
    let probe = ingest::probe(path)?;
    let hash = ingest::hash_file(path)?;
    let p = Progress::default();
    let audio = ingest::load_stereo(path, &hash, m.rate(), probe.duration_s, &p)?;
    let t0 = std::time::Instant::now();
    let net = Demucs::load(&m, Device::from_env())?;
    println!("load {} ms on {}", t0.elapsed().as_millis(), net.device_name());
    let t1 = std::time::Instant::now();
    let stems = net.separate(&audio, shifts, overlap, 1, &p)?;
    let secs = t1.elapsed().as_secs_f32();
    println!("separated {:.1} s of audio in {:.1} s ({:.1}× real time)", audio.duration_s(), secs, audio.duration_s() as f32 / secs);
    let mut sum_l = vec![0f32; audio.len()];
    for (n, s) in net.sources().iter().zip(&stems) {
        println!("{n:<8} L {:>6.1} dB  R {:>6.1} dB", db(&s.l), db(&s.r));
        sum_l.iter_mut().zip(&s.l).for_each(|(a, b)| *a += b);
    }
    let res: Vec<f32> = audio.l.iter().zip(&sum_l).map(|(a, b)| a - b).collect();
    println!("mix L {:.1} dB · residual (mix − Σ stems) L {:.1} dB", db(&audio.l), db(&res));
    Ok(())
}
