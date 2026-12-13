# Atmosify

Stereo songs → immersive, Atmos-style multichannel playback and masters, rendered **live** from
the Linux PC to the RX-V6A over HDMI (`5.1.2-RH`), or exported to any layout from 2.0 to 9.1.6
plus binaural. The design lives in [`DESIGN.md`](DESIGN.md); this README covers building,
running, and what is implemented so far.

## Build

Rust ≥ 1.95 (edition 2024), `alsa-lib-devel`, and `ffmpeg`/`ffprobe` on `PATH` (Fedora: `ffmpeg-free`).

```sh
cargo build --release            # target/release/atmosify and atmosify-gui
cargo test --workspace           # includes the sum-preservation null test
```

## Run

```sh
atmosify-gui [song.flac | Song.atmosify.toml]      # the GUI (drag-and-drop works too)

atmosify info song.flac                            # probe + source QA
atmosify play song.flac --preset balanced          # live 5.1.2-RH to the AVR (Ctrl-C to stop)
atmosify play song.flac --original                 # the loudness-matched original instead
atmosify play "Song [5.1.2-RH].flac"               # play an exported multichannel file as-is
atmosify render song.flac --preset max-wow --set immersion=0.8 --set center=focused \
         --layouts 5.1.2-rh,7.1.4,9.1.6,binaural,stereo --out ./out
atmosify testgen --layout 5.1.2-rh                 # channel-ID pink noise through the live path
atmosify testgen --layout 7.1.4 --kind fly-around --out fly.wav
atmosify check-output                              # open HDMI, set + verify the chmap, stream digital silence
atmosify devices | layouts | presets | params      # inspect
atmosify scene --preset stage --layout 5.1.4       # dump objects, positions and speaker gains
atmosify null song.flac                            # Immersion 0 ≡ original (≤ −90 dB) for every preset
atmosify qc "out/Song [5.1.2-RH].flac"             # loudness, true peak, NaN/clip/DC, energy map, combing flags
atmosify bench song.flac                           # time the knob-change re-render path
```

Keep the V6A in **Straight** for discrete 5.1.2-RH (DSur/Neural:X move the amp pair to front
presence and upmix). Volume stays on the AVR; Atmosify outputs at unity.

### GUI keys

`Space` play/pause · `A` / `B` original / immersive (loudness-matched, crossfaded) · `S` solo the
hovered speaker · `P` snapshot. Click a speaker to solo, right-click to mute. Right-drag on the
waveform to set the preview loop. Double-click a knob's label to reset it to the preset.

## Workspace (DESIGN §15.1)

| Crate | What's in it |
|---|---|
| `crates/core` | Layout registry + wire mappings (Appendix A), room profiles, the full §12 parameter schema, presets + Character anchors (`at(t)` interpolation), scene, analysis, project, provenance |
| `crates/dsp` | √Hann STFT engine (segment-parallel, COLA-checked), RBJ biquads / LR4, velvet-noise decorrelator, BS.1770-4 loudness + 4× true peak, offline linked TP limiter, glue, punch, TPDF dither, pink noise, binaural virtualizer |
| `crates/engine` | ffprobe/ffmpeg ingest + rubato resampling + decode cache, source QA, PAE decomposition, allocentric panner, placement engine + Classic Matrix, chunk-parallel renderer, remaster/master, ALSA hw playback with chmap set/readback, HDMI/ELD detection, export (FLAC/WAV + sidecar), QC, testgen, knob journal + snapshots |
| `crates/cli` | `atmosify` |
| `crates/gui` | `atmosify-gui` (egui/eframe 0.38, wgpu, Wayland) |
| `presets/` | `anchors.toml` (Max Faithful / Balanced / Max Wow), `catalog.toml` (the strategy list) — embedded at build time; user presets go in `~/.config/atmosify/presets/` |
| `rooms/` | `living-room-v6a.toml` (RP II positions, height HPF, live = 5.1.2-RH on the S90H/V6A link) |

Data: `~/.cache/atmosify/<blake3>/` (decoded audio), `~/.local/share/atmosify/{journal.jsonl,snapshots/}`.

## Status: Phase 1 (live MVP, DSP-only)

Working and tested:

- **Live 5.1.2-RH** over `hw:1,7`: auto-detected from the ELD (8-ch LPCM, monitor `S90H`), S32_LE
  (24-bit, TPDF-dithered) @ 48 kHz, chmap `FL,FR,FC,LFE,RL,RR,RLC,RRC` set after `prepare` and
  verified by readback (refuses to play on mismatch). Verified on the real link with digital
  silence (`atmosify check-output`); not yet listened to with music.
- **Sum-preserving decomposition** (low band, ambience, 7 pan-index direct slices, air band):
  Immersion 0 nulls to about −140 dB for every preset (`atmosify null`, unit test).
- One **parametric placement engine** (warp, width, center modes, elevation, height air,
  ambience share/envelopment/precedence, mirror modes, derived LFE) + Classic Matrix; all
  catalog presets; the Faithful ↔ Wow slider preview.
- Render → room finishing (height HPF, trims) → remaster (tilt/bass/presence/air, punch, glue)
  → master (BS.1770 trim to target, linked 4× TP limiter, preserve-dynamics) → instant
  loudness-matched A/B. Loudness agrees with `ebur128` within 0.05 LU (test).
- Export FLAC (≤ 8 ch, tags + cover carried over) / WAV-extensible (any), provenance sidecar.
- Re-render after a knob change: ~0.8 s for a 4-minute song (release, 48 threads).

Not yet (by design phase, or simplified for now):

- Stems (Phase 2), structure/Director/motion/accents (Phase 3): their knobs exist, are saved
  with presets/projects, and are marked `P2`/`P3` in the GUI; they don't change the sound yet.
- Binaural uses a spherical-head model, not SOFA HRIRs. No MKV bundle, RF64 (> 4 GiB), 96 kHz
  project rate, D-Bus device reservation, or SCHED_FIFO yet. The AWS Atmos export (§13.3) is
  shown but disabled in the GUI.
- Knob edits re-render the whole song (debounced 150 ms), not the playhead region first.
- One audio thread reads straight from the in-memory render (no streamer + `rtrb` ring).

Debugging aids: `ATMOSIFY_SCREENSHOT=/tmp/x.ppm atmosify-gui song.flac` captures the window once
rendering settles (`ATMOSIFY_SHOT_PRESET`, `ATMOSIFY_SHOT_SIDE=1`, `ATMOSIFY_SHOT_DIALOG=settings|qa|snapshot`);
`cargo run --release -p atmosify-engine --example layers -- song.flac stage 5.1.4` prints
per-layer and per-object levels.
