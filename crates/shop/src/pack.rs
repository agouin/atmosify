//! WAV/AIFF → FLAC, bit-exact (docs/shop-design.md §4.6). DJ stores sell WAV, which carries
//! little or no tagging and is ~40% bigger; FLAC holds the same samples plus proper tags and
//! cover art. The packed file is decoded and its PCM hash compared with the source's before the
//! WAV is ever deleted.

use std::path::Path;
use std::process::Command;

use anyhow::{Context, Result, bail};

use crate::tags::Tags;

/// PCM codecs FLAC holds exactly: 16- and 24-bit integer, either byte order.
pub fn can_pack(codec: &str) -> bool {
    matches!(codec, "pcm_s16le" | "pcm_s16be" | "pcm_s24le" | "pcm_s24be")
}

/// SHA-256 of the decoded samples of the first audio stream (ffmpeg's `hash` muxer). FLAC and
/// WAV of the same samples decode to the same sample format (s16, or s32 for 24-bit), so equal
/// hashes mean equal audio.
pub fn pcm_hash(path: &Path) -> Result<String> {
    let out = Command::new("ffmpeg")
        .args(["-nostdin", "-hide_banner", "-loglevel", "error", "-i"])
        .arg(path)
        .args(["-map", "0:a:0", "-f", "hash", "-hash", "sha256", "-"])
        .output()
        .context("running ffmpeg")?;
    if !out.status.success() {
        bail!("hashing {}: {}", path.display(), String::from_utf8_lossy(&out.stderr).trim());
    }
    let s = String::from_utf8_lossy(&out.stdout).trim().to_string();
    if !s.starts_with("SHA256=") {
        bail!("unexpected ffmpeg hash output: {s}");
    }
    Ok(s)
}

/// Encode `src` to FLAC at `dst` with `tags` (and `cover`, else the source's own picture, if
/// any), then check the samples are identical. On any failure `dst` is removed.
pub fn to_flac(src: &Path, dst: &Path, tags: &Tags, cover: Option<&Path>) -> Result<()> {
    let run = |with_pic: bool| -> Result<std::process::Output> {
        let mut c = Command::new("ffmpeg");
        c.args(["-nostdin", "-hide_banner", "-loglevel", "error", "-y", "-i"]).arg(src);
        if with_pic && let Some(img) = cover {
            c.arg("-i").arg(img);
        }
        c.args(["-map", "0:a:0"]);
        if with_pic {
            match cover {
                Some(_) => c.args(["-map", "1:v:0"]),
                None => c.args(["-map", "0:v?"]),
            };
            c.args(["-c:v", "copy", "-disposition:v", "attached_pic"]);
        }
        c.args(["-map_metadata", "0", "-c:a", "flac", "-compression_level", "8"]);
        for (k, v) in tags.ffmpeg_metadata() {
            c.arg("-metadata").arg(format!("{k}={v}"));
        }
        c.arg(dst);
        Ok(c.output()?)
    };
    let mut o = run(true)?;
    if !o.status.success() {
        tracing::warn!("FLAC with cover art failed ({}); retrying without", String::from_utf8_lossy(&o.stderr).trim());
        o = run(false)?;
    }
    if !o.status.success() {
        let _ = std::fs::remove_file(dst);
        bail!("ffmpeg FLAC encode failed: {}", String::from_utf8_lossy(&o.stderr).trim());
    }
    let check = (|| -> Result<()> {
        let (a, b) = (pcm_hash(src)?, pcm_hash(dst)?);
        if a != b {
            bail!("FLAC samples differ from {} ({a} vs {b})", src.display());
        }
        Ok(())
    })();
    if check.is_err() {
        let _ = std::fs::remove_file(dst);
    }
    check
}

#[cfg(test)]
mod tests {
    use super::*;

    fn make_wav(path: &Path, codec: &str) {
        // Two different noise channels (anoisesrc seeds; aevalsrc random() repeats per channel).
        let st = Command::new("ffmpeg")
            .args(["-nostdin", "-hide_banner", "-loglevel", "error", "-y"])
            .args(["-f", "lavfi", "-i", "anoisesrc=d=1.5:c=pink:r=44100:a=0.3:s=1"])
            .args(["-f", "lavfi", "-i", "anoisesrc=d=1.5:c=white:r=44100:a=0.3:s=2"])
            .args(["-filter_complex", "[0][1]amerge=inputs=2[a]", "-map", "[a]", "-c:a", codec])
            .args(["-metadata", "title=Test Tone"])
            .arg(path)
            .status()
            .unwrap();
        assert!(st.success());
    }

    #[test]
    fn packs_16_and_24_bit_exactly_with_tags() {
        let d = std::env::temp_dir().join(format!("atmosify-shop-pack-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        for codec in ["pcm_s16le", "pcm_s24le"] {
            let wav = d.join(format!("{codec}.wav"));
            let flac = d.join(format!("{codec}.flac"));
            make_wav(&wav, codec);
            let tags = Tags { artist: Some("Bad Computer".into()), title: Some("Riddle".into()), isrc: Some("CA6D22000057".into()), ..Default::default() };
            to_flac(&wav, &flac, &tags, None).unwrap();
            let t = crate::tags::read(&flac).unwrap();
            assert_eq!(t.artist.as_deref(), Some("Bad Computer"));
            assert_eq!(t.isrc.as_deref(), Some("CA6D22000057"));
            // Our title wins over the WAV's own.
            assert_eq!(t.title.as_deref(), Some("Riddle"));
            let p = atmosify_engine::ingest::probe(&flac).unwrap();
            assert_eq!(p.codec, "flac");
            assert_eq!(p.bits, Some(if codec == "pcm_s16le" { 16 } else { 24 }));
        }
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn hash_differs_when_samples_differ() {
        let d = std::env::temp_dir().join(format!("atmosify-shop-hash-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        let (a, b) = (d.join("a.wav"), d.join("b.wav"));
        make_wav(&a, "pcm_s16le");
        make_wav(&b, "pcm_s24le");
        assert_ne!(pcm_hash(&a).unwrap(), pcm_hash(&b).unwrap());
        let _ = std::fs::remove_dir_all(&d);
    }
}
