# Atmosify

Stereo songs → immersive, Atmos-style multichannel playback and masters, rendered **live** from
the Linux PC to the RX-V6A over HDMI (`5.1.2-RH`), or exported to any layout from 2.0 to 9.1.6
plus binaural. The design lives in [`DESIGN.md`](DESIGN.md); this README covers building,
running, and what is implemented so far.

## Build

Rust ≥ 1.95 (edition 2024), `alsa-lib-devel`, and `ffmpeg`/`ffprobe` on `PATH` (Fedora: `ffmpeg-free`).

```sh
cargo build --release            # target/release/atmosify and atmosify-gui
cargo test --workspace           # includes the sum-preservation null tests (DSP and stems)
```

The build downloads ONNX Runtime 1.31 (CUDA 13 build) via the `ort` crate and places its
provider libraries next to the binaries in `target/release/`.

### Stems: install a separation model (one time)

Neural stems (Phase 2) use HTDemucs v4. Weights are never bundled: the converter downloads
Meta's official safetensors from the Hugging Face hub (`adefossez/HTDemucs*`, sha256-pinned in
`models/manifest.toml`), exports the network core to ONNX, checks ONNX Runtime against PyTorch
and writes reference vectors for the Rust tests. Python is needed only for this step.

```sh
python3 -m venv ~/.local/share/atmosify/export-venv
~/.local/share/atmosify/export-venv/bin/pip install torch demucs onnx onnxruntime onnxscript \
    --extra-index-url https://download.pytorch.org/whl/cpu
for m in htdemucs htdemucs_ft htdemucs_6s; do
  ~/.local/share/atmosify/export-venv/bin/python -I tools/export-demucs-onnx.py $m
done                                               # → ~/.local/share/atmosify/models/<id>/
atmosify models                                    # what's installed; quality → model mapping
```

Optional GPU: NVIDIA's CUDA 13 runtime, cuBLAS, cuFFT, cuRAND, NVRTC and cuDNN 9 wheels in a
folder Atmosify searches (nothing system-wide):

```sh
~/.local/share/atmosify/export-venv/bin/pip install --target ~/.local/share/atmosify/cuda \
    'nvidia-cuda-runtime==13.*' 'nvidia-cublas==13.*' 'nvidia-cufft==12.*' 'nvidia-curand==10.*' \
    'nvidia-cuda-nvrtc==13.*' 'nvidia-cudnn-cu13==9.*'
```

`auto` (the default) uses CUDA when those libraries load *and* the GPU has ≥ 8 GB free
(`ATMOSIFY_GPU_MEM_GB`), else the CPU; `--sep-device cpu|cuda` or `ATMOSIFY_DEVICE` forces one.

## Run

```sh
atmosify-gui [song.flac | Song.atmosify.toml]      # the GUI (drag-and-drop works too)

atmosify info song.flac                            # probe + source QA
atmosify play song.flac --preset balanced          # live 5.1.2-RH to the AVR (Ctrl-C to stop)
atmosify play song.flac --original                 # the loudness-matched original instead
atmosify play "Song [5.1.2-RH].flac"               # play an exported multichannel file as-is
atmosify render song.flac --preset max-wow --set immersion=0.8 --set center=focused \
         --layouts 5.1.2-rh,7.1.4,9.1.6,binaural,stereo --out ./out
atmosify render Song.atmosify.toml --layouts 5.1.4 # a saved project: preset, edits, per-layer overrides, accents
atmosify separate song.flac --quality High --write ./stems   # stems (cached) + timing; FLACs optional
atmosify models                                    # separation models: installed, how to install
atmosify scene --stems --preset in-the-band --layout 7.1.4   # stem scene preview (no audio)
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
Click an object in the room view to open its stem in the per-layer panel; with that stem's
*Position* override on, drag in the room (top view) to place it.

## Workspace (DESIGN §15.1)

| Crate | What's in it |
|---|---|
| `crates/core` | Layout registry + wire mappings (Appendix A), room profiles, the full §12 parameter schema, presets + Character anchors (`at(t)` interpolation), scene (objects with groups), per-layer overrides, accent rules, analysis, project, provenance |
| `crates/dsp` | √Hann STFT engine (segment-parallel, COLA-checked), RBJ biquads / LR4, velvet-noise decorrelator, BS.1770-4 loudness + 4× true peak, offline linked TP limiter, glue, punch, split-band de-esser, TPDF dither, pink noise, binaural virtualizer |
| `crates/engine` | ffprobe/ffmpeg ingest + rubato resampling + decode cache, source QA, configurable sum-preserving splitter (PAE, pan slices, HPSS pads, bands), **neural separation** (`separate/`: model registry, HTDemucs via ONNX Runtime, CUDA/CPU, stem cache), **stems** (Wiener consistency, residual, per-stem splits, activity, crash events), allocentric panner, placement engine (DSP-only + stems, element accents, overrides) + Classic Matrix, chunk-parallel renderer, remaster/master, ALSA hw playback with chmap set/readback, HDMI/ELD detection, export (FLAC/WAV + sidecar), QC, testgen, knob journal + snapshots |
| `crates/cli` | `atmosify` |
| `crates/gui` | `atmosify-gui` (egui/eframe 0.38, wgpu, Wayland) |
| `presets/` | `anchors.toml` (Max Faithful / Balanced / Max Wow), `catalog.toml` (the strategy list), `accents.toml` (accent rules) — embedded at build time; user presets go in `~/.config/atmosify/presets/` |
| `rooms/` | `living-room-v6a.toml` (RP II positions, height HPF, live = 5.1.2-RH on the S90H/V6A link) |
| `models/` | `manifest.toml`: separation models, upstream weights + sha256 (no weights in the repo) |
| `tools/` | `export-demucs-onnx.py` (one-time model conversion), `s1-speaker-check.sh`, `dd-check.sh` |

Data: `~/.cache/atmosify/<blake3>/` (decoded audio, `stems/<model>-<fingerprint>-s<shifts>-o<overlap>/`),
`~/.local/share/atmosify/{models/, cuda/, export-venv/, journal.jsonl, snapshots/}`.

## Status: Phase 2 (stems)

Working and tested (on top of Phase 1, below):

- **Separation**: HTDemucs v4 (`htdemucs`, the fine-tuned bag `htdemucs_ft`, `htdemucs_6s`),
  exported from the official weights and run through ONNX Runtime. The STFT/iSTFT, segmenting
  (7.8 s, 25 % overlap, triangular overlap-add), shifts and bag weighting are ports of Demucs 4.1;
  tests compare against PyTorch reference vectors (STFT > 100 dB, model and `apply_model` > 50 dB
  SNR; real music agrees to 72–86 dB). *Separation quality*: Draft = `htdemucs` 1 pass,
  High = `htdemucs_ft` 2 shifts, Max = `htdemucs_ft` 5 shifts at 50 % overlap. Stems are cached
  per song and plan.
- **Speed (CPU, 48 threads, 3:22 song):** Draft 14 s (15× real time), High 96 s. A pool of
  ONNX Runtime sessions (6 × 8 threads) is 2.8× faster than one 48-thread session; ~30 GB peak
  RAM. CUDA: wired up with TF32 off and an 8 GB cap, **not yet benchmarked** (the GPU was busy);
  `auto` skips a GPU with less free memory than that.
- **Wiener consistency + residual**: per-bin masks over the stems and the raw residual make
  the stems sum to the mix; *Separation character* blends the network's own stems (Clean) with
  the consistent ones; the residual (mix − Σ stems) stays at the front pair. Immersion 0 nulls
  at about −120 dB for every preset with stems (real song and CI test).
- **Per-stem decomposition** (§8.4): vocals → ambience + 3 slices; drums → low, ambience,
  3 slices, cymbals (> 6 kHz); bass whole; other → low, ambience, 5 slices, pads (HPSS), air.
- **Placement with stems**: pinning (lead vocal, bass, kick/snare center slice), *Stem anchor*
  as a spill at the original position (level-correct whether the copies coincide or not),
  *Center Discrete* (vocal stem to C), lifts (vocal reverb, cymbals, pads → heights), de-essed
  vocal sends, Mirror of the instruments only, derived LFE.
- **Element accents** (`presets/accents.toml`): instrumental bloom (pads up when the vocal rests
  ≥ 4 s), crash lift (cymbal crashes detected in the drum stem), vocal entry (reverb up); section
  accents are listed but wait for Phase 3. Rendered as gain automation with fades.
- **Per-layer panel** per stem (or DSP group): gain, mute/solo, size, decorrelation, delay,
  HPF/LPF; with stems also anchor and position/width (drag in the room view). Saved in projects,
  sidecars and snapshots; `atmosify render Song.atmosify.toml` uses them.
- **GUI**: stems lane (per-stem activity + crash ticks), separation progress/cancel (the DSP-only
  render plays meanwhile), models dialog, stem-coloured room view, accent rules list.
- Presets tuned for stems: Stage, In the Band, Vocal Spotlight, Dome, Mirror + Accents.
- Re-render after a knob change with stems: ~1.0–1.2 s for 3:22 (≈ 140 objects);
  changing *Separation character* rebuilds the stem layers (~2.4 s).

Not yet:

- The GPU path is untested on hardware; listening tests with stems in the room are pending.
- Per-layer 4-band EQ, compressor and reverb send (§12) are not in the panel yet.
- Director, motion and section accents (Phase 3); BS-/Mel-RoFormer vocals, ensembles across
  model families; MUSDB18 separation regression.

## Phase 1 (live MVP, DSP-only)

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

- Structure/Director/motion/section accents (Phase 3): their knobs exist, are saved with
  presets/projects, and are marked `P3` in the GUI; they don't change the sound yet.
- Binaural uses a spherical-head model, not SOFA HRIRs. No MKV bundle, RF64 (> 4 GiB), 96 kHz
  project rate, D-Bus device reservation, or SCHED_FIFO yet. The AWS Atmos export (§13.3) is
  shown but disabled in the GUI.
- Knob edits re-render the whole song (debounced 150 ms), not the playhead region first.
- One audio thread reads straight from the in-memory render (no streamer + `rtrb` ring).

Debugging aids: `ATMOSIFY_SCREENSHOT=/tmp/x.ppm atmosify-gui song.flac` captures the window once
loading, separation and rendering settle (`ATMOSIFY_SHOT_PRESET`, `ATMOSIFY_SHOT_SIDE=1`,
`ATMOSIFY_SHOT_DIALOG=settings|qa|snapshot|models`, `ATMOSIFY_SHOT_LAYER=vocals`,
`ATMOSIFY_SHOT_OPEN=per-layer`); `cargo run --release -p atmosify-engine --example layers --
song.flac stage 5.1.4 --stems` prints per-layer and per-object levels;
`--example separate -- song.flac htdemucs_ft 2` times a separation without the cache.
