//! Silent check of the HDMI handoff between Atmosify apps (DESIGN §14.4): one process holds the
//! device streaming digital silence, a second asks for it.
//!
//! ```sh
//! cargo run --release -p atmosify-engine --example handoff -- hold hw:0,7 &
//! cargo run --release -p atmosify-engine --example handoff -- take hw:0,7
//! ```
//! `hold` prints when it was evicted; `take` prints how long the handoff took. Nothing is played:
//! both stream digital silence (2 ch, FL/FR), like `atmosify check-output`.

use std::time::{Duration, Instant};

use anyhow::Result;
use atmosify_engine::handoff;
use atmosify_engine::playback::{OutputDevice, Player};

fn main() -> Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let (mode, pcm) = (args.first().map(String::as_str).unwrap_or("take"), args.get(1).cloned().unwrap_or_else(|| "hw:0,7".into()));
    let dev = OutputDevice::Hw { pcm: pcm.clone(), chmap: vec!["FL".into(), "FR".into()] };
    match mode {
        "hold" => {
            let p = Player::open(dev, 2, 48_000)?;
            p.release_on_request();
            println!("hold: holding {pcm} (silence)");
            let t = Instant::now();
            while !p.evicted() && t.elapsed() < Duration::from_secs(30) {
                std::thread::sleep(Duration::from_millis(20));
            }
            println!("hold: {} after {:.1} s", if p.evicted() { "evicted" } else { "never asked" }, t.elapsed().as_secs_f32());
        }
        _ => {
            let t = Instant::now();
            let p = handoff::open_with_handoff(|| Player::open(dev.clone(), 2, 48_000))?;
            println!("take: opened {pcm} after {} ms", t.elapsed().as_millis());
            std::thread::sleep(Duration::from_millis(300));
            drop(p);
        }
    }
    Ok(())
}
