# Atmosify

Stereo songs → immersive, Atmos-style multichannel playback and masters, rendered **live** from
the Linux PC to the RX-V6A over HDMI (`5.1.2-RH`), or exported to any layout from 2.0 to 9.1.6
plus binaural. The design lives in [`DESIGN.md`](DESIGN.md); this README covers building,
running, and what is implemented so far.

## Build

Rust ≥ 1.95 (edition 2024), `alsa-lib-devel`, and `ffmpeg`/`ffprobe` on `PATH` (Fedora: `ffmpeg-free`).

```sh
cargo build --release            # target/release/atmosify, atmosify-gui (+ --checkout) and atmosify-player
cargo test --workspace           # includes the sum-preservation null tests (DSP and stems)
```

The build downloads ONNX Runtime 1.31 (CUDA 13 build) via the `ort` crate and places its
provider libraries next to the binaries in `target/release/`.

### Install (or update)

```sh
tools/install.sh               # build this tree (release) and install it for your user
tools/install.sh --no-build    # install what target/release already holds
tools/install.sh --uninstall   # remove it (settings, models, caches and renders stay)
```

It installs `atmosify-gui` (the app, with its Studio, Store and Library tabs), `atmosify-player`
(the Library in a window of its own) and the `atmosify` CLI. Run it again after every
change: each run builds the current source and replaces the whole install, so there's only ever
one version. Nothing needs sudo:

- `~/.local/lib/atmosify/`: the binaries, ONNX Runtime's provider libraries (copied out of ort's
  cache) and `VERSION`.
- `~/.local/bin/`: launchers.
- Menu entries *Atmosify* and *Atmosify Player*, with icons.

A failed build leaves the installed version untouched. `PREFIX=/some/where tools/install.sh`
installs elsewhere. It warns about any other copy on your `PATH` and about running instances, which
keep the old version until you restart them.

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

### The everyday flow: Atmosify a song, play it in the Library

```sh
atmosify-gui                                       # tabs: ✦ Studio · 🛒 Store · ▶ Library
atmosify-player [folder]                           # the Library tab on its own (optional)
```

1. In the **✦ Studio** tab (Simple mode, the default), the **Atmosify folder** at the top is where
   renders go (`~/Music/atmosify` by default; click to change it). Drop a song on the window or
   click to pick one, and move the **Faithful ↔ Wow** slider. *Preview*
   plays it live on the AVR, re-rendered as you move the slider; *Original / Atmosified* is the A/B.
2. Choose what to **Make**: *Dolby Atmos (AWS)* (the default: ≈ $0.01 per minute of audio, shown on
   the button), *5.1.2-RH lossless* (FLAC, free and local), or *Both*. Press **✦ Atmosify**. If the
   stems are still separating it waits for them, then renders into the Atmosify folder.
3. The **▶ Library** tab (the player; it plays the Atmosify folder, `~/Music/atmosify`, and its
   📁 button changes the same folder; ▶ Play under a finished render opens it) lists the render the moment it finishes
   (*NEW*, selected). Double-click the song to play its best version for the output, or click a
   version: Atmos `.mp4`s are bitstreamed to the AVR (expect "Dolby Atmos"), PCM renders go out as
   8-ch HDMI, and *System default* plays a stereo downmix. Pick the output at the top right; the
   Cast devices on the network are listed there too.

**Advanced ▸** (top right) is the full editor: every knob, the timeline, per-layer edits, all export
formats. It shares everything with Simple mode; changes there show as *Custom (Advanced)* next to the
slider, with *Back to the slider*.

**Levels in the Player:** the AVR plays Atmos files at their dialnorm (≈ −31 LUFS), about 20 dB
below the PCM renders at the same volume. *Match levels* (on by default) turns PCM down to the same
level, so switching versions never jumps. With it off PCM is bit-perfect, and a version more than
10 dB louder than the last one asks before playing.

**One HDMI output, two apps:** the GUI's preview and the Player both open the receiver exclusively.
Press play in either one and the other pauses and hands the output over (within half a second, even
if its window is minimised).

**Casting (v0.14):** the Output menu's *Cast* section lists the Google Cast devices on the network
(⟳ searches again). The render goes to the device **as it is**, with nothing downmixed: the device
fetches it from the Player and decodes it, or a TV on eARC with its digital audio output on
*Pass-through/Auto* hands the Atmos stream to the AVR. Play, pause, seek, *Continue* and the device's
volume work as usual; *Match levels* doesn't apply. Devices that would need a stereo downmix are not
offered, which leaves out the Yamahas' DLNA/AirPlay inputs. Needs `avahi-browse` (Fedora:
`avahi-tools`), and the device must reach the Player's port: a free one, or `ATMOSIFY_CAST_PORT`.

Player keys: `Space` play/pause · `Enter` play the selected song · `↑` `↓` select · `←` `→` ±10 s.

### Buy a song: the 🛒 Store tab (docs/shop-design.md)

1. **Search** in the Store tab. Each song lists every store's lossless offer: **Bandcamp** with its real
   price (FLAC, WAV, AIFF, ALAC), **Beatport**, **Qobuz** and **Traxsource** as links, and
   **SoundScout** for Monstercat songs (a subscription). A Beatport price you have seen on its page
   shows up in later searches too (*seen*). ★ *best* marks the cheapest definite lossless price.
   ▶ on the cover plays a preview.
2. **Buy** (or **Open**) shows the store's own page in the **panel on the right** of the Store tab
   (an embedded browser). Sign in once per store (it remembers you), pay on the store's page
   (Atmosify never sees it; the address above the page shows where you are) and download the
   **lossless** file. On Beatport the listed price is the MP3: add the FLAC/WAV upgrade.
   The panel is an X11 window inside the app's, so the app runs through **XWayland** (crisp with
   GNOME's native XWayland scaling). `ATMOSIFY_WAYLAND=1 atmosify-gui` keeps native Wayland; store
   pages then open in a separate checkout window (`atmosify-gui --checkout`).
3. The download comes straight back: filed under `~/Music/<Artist>/<Album>/` (WAV/AIFF packed to
   FLAC, checked bit-exact; the purchase names an untagged file), then atmosified with the recipe at
   the top (**Atmosify as** Max Faithful / Balanced / Max Wow, **Make** Dolby Atmos (AWS) /
   5.1.2-RH / Both; the same setting as the Studio's slider and *Make*) into `~/Music/atmosify`.
   **Activity** shows each stage; **▶ Play** switches to the Library and plays it. Songs already in
   your library get **✦ Atmosify** instead of Buy.

While the app is open it also files and atmosifies lossless downloads that land in `~/Downloads`
(from any store or browser), and renders what's queued. Quitting mid-render asks first; the render
runs again next time. Real Atmos renders stop at `aws_monthly_cap_usd` (default $5/month) and wait
for *Render anyway*.

The same pipeline works without the app: `atmosify inbox watch` (or `atmosify inbox service
--install`, a systemd user unit) files and atmosifies lossless downloads that land in `~/Downloads`
from any store and any browser; `atmosify import FILE|ZIP…` does it by hand; `atmosify search …`
is the Store's search in a terminal. Settings: `~/.config/atmosify/shop.toml`.

### Everything else

```sh
atmosify-gui [song.flac | Song.atmosify.toml]      # the GUI (drag-and-drop works too)

atmosify info song.flac                            # probe + source QA
atmosify play song.flac --preset balanced          # live 5.1.2-RH to the AVR (Ctrl-C to stop)
atmosify play song.flac --original                 # the loudness-matched original instead
atmosify play "Song [5.1.2-RH].flac"               # play an exported multichannel file as-is
atmosify play "Song [Atmos 5.1.2-FH].mp4"          # bitstream Dolby Atmos (or any AC-3/E-AC-3/TrueHD) to the AVR
atmosify cast list                                 # Google Cast devices on the network
atmosify cast status "77\" OLED"                   # read-only: what it's running, its volume
atmosify cast play "Song [Atmos 5.1.2-FH].mp4" --to "77\" OLED"   # cast the file as it is (Ctrl-C stops the device)
atmosify render song.flac --preset max-wow --set immersion=0.8 --set center=focused \
         --layouts 5.1.2-rh,7.1.4,9.1.6,binaural,stereo --out ./out
atmosify render Song.atmosify.toml --layouts 5.1.4 # a saved project: preset, edits, per-layer overrides, accents
atmosify render song.flac --layouts atmos,5.1.2-rh   # + real Dolby Atmos via AWS MediaConvert (asks first; see below)
atmosify separate song.flac --quality High --write ./stems   # stems (cached) + timing; FLACs optional
atmosify models                                    # separation models: installed, how to install
atmosify scene --stems --preset in-the-band --layout 7.1.4   # stem scene preview (no audio)
atmosify testgen --layout 5.1.2-rh                 # channel-ID pink noise through the live path
atmosify testgen --layout 7.1.4 --kind fly-around --out fly.wav
atmosify check-output                              # open HDMI, set + verify the chmap, stream digital silence
atmosify analyze song.flac                         # tempo, beats, bars, sections, events (uses cached stems)
atmosify analyze song.flac --json --out song.analysis.json   # the structure as JSON (re-importable)
atmosify analyze song.flac --import allin1.json    # All-In-One / SongFormer JSON or Audacity labels
atmosify render song.flac --analysis song.analysis.json --layouts 5.1.2-rh   # your structure drives the Director
atmosify devices | layouts | presets | params      # inspect
atmosify scene --preset stage --layout 5.1.4       # dump objects, positions and speaker gains
atmosify null song.flac                            # Immersion 0 ≡ original (≤ −90 dB) for every preset
atmosify qc "out/Song [5.1.2-RH].flac"             # loudness, true peak, NaN/clip/DC, energy map, combing flags
atmosify bench song.flac                           # time the knob-change re-render path
```

### Real Dolby Atmos (AWS MediaConvert, DESIGN §13.3)

The only way to light the front heights from the PC (and all four on an A6A). Dolby's licensed
encoder runs as a MediaConvert job in **your** AWS account; Atmosify drives it with the AWS CLI
(`aws`, already configured: it handles credentials, and Atmosify never reads or stores them).

```sh
atmosify atmos setup                  # one time: finds the atmosify-atmos-* bucket + atmosify-mediaconvert-role
                                      #   (--create makes them; --bitrate 1024; --keep-remote true) → ~/.config/atmosify/atmos.toml
atmosify atmos status                 # credentials, bucket, role, leftovers, and the commands that revoke it all
atmosify render song.flac --layouts atmos      # the room's Atmos feed → "Song [Atmos 5.1.2-FH].mp4" (DD+JOC, 768 kbit/s)
atmosify render song.flac --layouts atmos-5.1.4  # a fixed feed (also atmos-7.1.4, atmos-9.1.6)
atmosify atmos encode "Song [7.1.4].wav"       # an existing 5.1.4 / 7.1.4 / 9.1.6 (or 5.1.2-RH/-FH) export
atmosify play "Song [Atmos 5.1.2-FH].mp4"      # IEC 61937 to the AVR: expect "Dolby Atmos", any sound mode
```

The `atmos` feed is the room profile's `atmos_layout`: **5.1.2-FH** in the living room, the
speakers the V6A lights from a bitstream. A 5.1.4 feed would put overhead-rear content on the
top-rear channels, which the V6A folds onto the front heights. Set `atmos_layout = "5.1.4"` in
`rooms/living-room-v6a.toml` when the A6A arrives.

What a job does: render → 16 mono 48 kHz / 24-bit WAVs in MediaConvert's 9.1.6 order (silent
slots share one file) → `s3://<bucket>/jobs/<content hash>/` → `EAC3_ATMOS` → poll → download →
ffprobe must report `Dolby Digital Plus + Dolby Atmos` → the job's S3 files are deleted. A 3:22
song takes about 1.5 min (292 MB up) and costs about **$0.03**; the estimate (≤ $0.0097 per output
minute, 10 s minimum) is shown and must be confirmed first (`--yes` skips the prompt). In the GUI,
tick *Real Atmos (AWS)* in Export, confirm the cost, then ▶ AVR next to the `.mp4` bitstreams it.

**Level:** MediaConvert sets dialnorm from the measured loudness, and the AVR plays every Dolby
stream at its dialnorm. So the Atmos file sounds **much quieter** than the live PCM render at the
same volume. That is normal Dolby behaviour, not a fault: turn up gradually, and back down before
switching to PCM. For the same reason, Atmos feeds master *Match source* to −18 LUFS (Dolby's music
level, no limiting); a loud master would only be turned down further.

Keep the V6A in **Straight** for discrete 5.1.2-RH (DSur/Neural:X move the amp pair to front
presence and upmix). Volume stays on the AVR; Atmosify outputs at unity.

### GUI keys (Advanced mode; Simple mode has Space and A/B)

`Space` play/pause · `A` / `B` original / immersive (loudness-matched, crossfaded) · `S` solo the
hovered speaker · `P` snapshot. Click a speaker to solo, right-click to mute. Right-drag on the
waveform to set the preview loop. Double-click a knob's label to reset it to the preset.
Click an object in the room view to open its stem in the per-layer panel; with that stem's
*Position* override on, drag in the room (top view) to place it. The room view follows the
Director and motion at the playhead.

**Sections lane:** click a section to edit it (*Sections & motion*: label, cluster, bounds, Director
off, per-knob delta overrides, motion), double-click to play from it, drag a boundary to move it
(snaps to downbeats; Shift: beats; Alt: free), right-click for label / split / merge / delete.
Hatched = the analysis is unsure. *Import… / Export… / Reset* sit above the section editor.

## Workspace (DESIGN §15.1)

| Crate | What's in it |
|---|---|
| `crates/core` | Layout registry + wire mappings (Appendix A), room profiles, the full §12 parameter schema, presets + Character anchors (`at(t)` interpolation), scene (objects with groups and automation lookups), per-layer overrides, accent rules, analysis (sections, editing helpers), Director rules, project, provenance |
| `crates/dsp` | √Hann STFT engine (segment-parallel, COLA-checked), RBJ biquads / LR4, velvet-noise decorrelator, BS.1770-4 loudness + 4× true peak, offline linked TP limiter, glue, punch, split-band de-esser, TPDF dither, pink noise, binaural virtualizer |
| `crates/engine` | **structure analysis** (`analysis/`: features, rhythm, structure, events, import), the **Director** and motion (`director`), **real Atmos** (`atmos`: AWS MediaConvert via the AWS CLI) and IEC 61937 **bitstream** playback, ffprobe/ffmpeg ingest + rubato resampling + decode cache, source QA, configurable sum-preserving splitter (PAE, pan slices, HPSS pads, bands), the render **library** (sidecar-indexed, for the Player), the HDMI **handoff** between apps, **Google Cast** output (`cast/`: Avahi discovery, token-guarded range HTTP server, Cast v2 client), **neural separation** (`separate/`: model registry, HTDemucs via ONNX Runtime, CUDA/CPU, stem cache), **stems** (Wiener consistency, residual, per-stem splits, activity, crash events), allocentric panner, placement engine (DSP-only + stems, element accents, overrides) + Classic Matrix, chunk-parallel renderer, remaster/master, ALSA hw playback with chmap set/readback, HDMI/ELD detection, export (FLAC/WAV + sidecar), QC, testgen, knob journal + snapshots |
| `crates/cli` | `atmosify` |
| `crates/gui` | `atmosify-gui` (egui/eframe 0.38, wgpu, Wayland): the **Atmosify** tab (Simple + Advanced modes), the **Store** tab (`store_tab`), the **Library** tab (`player/`, also the standalone `atmosify-player`), and the checkout window (`checkout/`: tao + wry/WebKitGTK, `atmosify-gui --checkout`, with the Beatport page reader) |
| `crates/shop` | Store search (iTunes metadata, Bandcamp prices, store links, prices seen on pages), Wants, the Downloads inbox (polling, safe unzip, lossless gate, WAV → FLAC bit-exact, tags), the source library, the render queue (Simple mode's recipe, monthly AWS cap) |
| `presets/` | `anchors.toml` (Max Faithful / Balanced / Max Wow), `catalog.toml` (the strategy list), `accents.toml` (accent rules), `director.toml` (per-section deltas, motion, attacks) — embedded at build time; user presets go in `~/.config/atmosify/presets/` |
| `rooms/` | `living-room-v6a.toml` (RP II positions, height HPF, live = 5.1.2-RH on the S90H/V6A link) |
| `models/` | `manifest.toml`: separation models, upstream weights + sha256 (no weights in the repo) |
| `tools/` | `install.sh` (install / update / uninstall the apps), `export-demucs-onnx.py` (one-time model conversion), `s1-speaker-check.sh`, `dd-check.sh` (the S6/S7 spikes; `atmosify play` now bitstreams natively) |
| `packaging/linux/` | App icons (the menu entries are written by `install.sh`) |

Data: `~/.cache/atmosify/<blake3>/` (decoded audio, `stems/<model>-<fingerprint>-s<shifts>-o<overlap>/`),
`~/.local/share/atmosify/{models/, cuda/, export-venv/, journal.jsonl, snapshots/}`,
`~/.config/atmosify/{atmos.toml, shop.toml, presets/}`, the shop's state in
`~/.local/share/atmosify/shop/` (library, wants, queue, prices, AWS ledger, `incoming/`) and the
Store browser's profile (cookies, so stores remember you) in `~/.local/share/atmosify/store-web/`.

## Status: the Player casts, v0.14

Working and tested:

- **Cast output** in the Player and `atmosify cast` (DESIGN §14.4, D23), in `crates/engine/src/cast/`:
  Avahi discovery, the token-guarded range HTTP server, and a hand-written Cast v2 client (TLS +
  protobuf framing + the Default Media Receiver).
  - **On the hardware (2026-12-21):** `atmosify cast play` of an `[Atmos 5.1.2-FH].mp4` to the
    77" OLED (S90H) played, and the V6A showed **DD+ Atmos**: the TV passes the stream to the AVR
    over eARC untouched. The TV took about 20 s to start its receiver the first time.
  - Unit-tested: frames split across reads, Avahi's escaping, byte ranges, and over loopback that the
    server serves published files with ranges and refuses everything else.
  - `cast list` finds 77" OLED (S90HD), Garage (E55-E1) and Gym (V435-G0).
  - The Player lists the Cast devices and selects one (screenshot hook `ATMOSIFY_SHOT_DEVICE=NAME`).

Not yet:

- Pause, seek, *Continue* and the volume slider haven't been tried from the Player GUI (the hardware
  test was the CLI, which loads and plays).
- Whether the TV's Cast volume (it reads 0 % while passing audio to the AVR) does anything.

## Status: Simple mode + Atmosify Player, v0.13

Working and tested:

- **Simple mode** is the default view (DESIGN §14.2); the existing view is *Advanced*. The slider
  is the anchors' `at(t)` and snaps to Max Faithful / Balanced / Max Wow. Its position persists,
  starting at Max Wow.
- **Export waits for the stems** when they're still separating, in both modes (before, a quick
  Render produced the DSP-only version).
- **Atmosify Player** (§14.4). Tested end to end without the AVR: the GUI Atmosified a song into a
  watched folder, and the Player listed it as *NEW* about a second later.
  - The library scanner is unit-tested: sidecar-gated listing, grouping, deletes, titles.
  - Bitstream seek (`ffmpeg -ss` + `spdif` copy) cuts at the right place on a real Atmos file.
  - The PCM path is tested: a 5.1.2-RH file round-trips to its speakers.
- **HDMI handoff** (D22) tested between two processes (`--example handoff`, silent): the holder let
  go and the taker opened the device in 0.2 s.
- File names no longer double the artist when the title tag already has it (`Bad Computer - Bad
  Computer - …`). The Player also tidies older names.

Not yet:

- Nobody has played through the Player into the AVR yet. It was off during testing: the handoff was
  checked on the monitor's HDMI port with digital silence.
- One render per layout per song: Atmosifying a song again at another slider position overwrites the
  previous version.

## Status: Phase 3 (structure-aware), v0.12

Working and tested (DESIGN §7.6, §9.5):

- **Analysis** at load, re-run when the stems arrive (vocal activity is the strongest
  verse/chorus cue). It covers tempo, beats, downbeats (4/4), sections with repetition clusters
  and confidences, and events (drop, build, hit, stop, vocal). A 3:22 song takes under a second.
  - Both local test songs: 128 BPM with regular 1.875 s bars. *New Dawn* comes out as Intro →
    Verse → Pre-chorus → Chorus → Breakdown → Bridge → Verse → Chorus → Outro; without stems the
    loud parts are labelled Drop.
  - A synthetic test song with known bars and sections: tempo within 2 %, beats within 20 ms,
    downbeats on the bar lines, every boundary within a bar, the choruses in one cluster.
- **Director** (`presets/director.toml`): per-section knob deltas × *Director depth*.
  Transitions glide over *Transition length* and land on the section's first downbeat; builds
  and outros ramp; drops hit. Measured on a Max Wow render of *Can't Heal You* against Director 0:
  verse heights −2.5 dB, chorus heights +2.7 dB, breakdown ambience moved from the surrounds to
  the heights.
- **Motion**: drift, orbit, fly-over, lift and bloom, tempo-synced (8-bar periods) and
  slew-limited. Pinned stems, the low band, ambience, spill and the residual never move.
  Excursions scale with Motion × Immersion.
- **Null test**: Immersion 0 nulls at ≈ −120 dB with the Director and motion at 100 % (unit
  test, and `atmosify null` on a real song for every preset).
- **Accents**: section and event accents are live, for the stem and the DSP-only layers.
  - *Chorus lift* now **moves** the vocal reverb to the front heights instead of adding a copy.
    On 5.1.2-RH, which has no front heights, it doesn't fire.
  - New *Drop: cymbals overhead*.
  - Accents read the gain at each window, so they ride on the Director's automation.
- **Timeline editor** and section panel (see GUI keys). The edited or imported structure is
  saved in projects. Sidecars record which structure drove the render (`structure`: source,
  tempo, sections).
- **Import**: Atmosify JSON, All-In-One, SongFormer-style segment lists, Audacity label tracks.
- **Cost**: scene building 5 ms. Max Wow on a 3:22 song makes ~60k automation blocks, which
  add ~90 ms to a 430 ms render.

Not yet:

- Nobody has listened to it: whether the labels and the motion work in the room is open
  question 10. Max Wow's bridge orbit/fly-over swings up to ±180°.
- Meters other than 4/4, tempo changes, painted-range accents, neural analysers in-process
  (they come in through the import).

## Status: v0.11 tuning after the first real-Atmos listen

- The V6A showed DD+/Atmos and lit the front heights. Max Wow was "pretty good"; the asks were
  more separation and no added reverb.
- **Wrap fix:** at high Azimuth warp, hard-left and hard-right parts used to meet behind you,
  both played by both surrounds. Past the side walls the wrap is now compressed into the rear
  corners (Balanced/Faithful unchanged).
- **Stem spread** knob (Stems & separation): drums stay a wide front kit, the other instruments
  take the sides and rear, and their centre goes up to the front heights.
- **Max Wow:** ambience 100% (was 150%), no Mirror, no anchor spill, Stem spread 100%. The
  "Vocal entry: reverb up" accent is off by default.
- **Room-aware Atmos feed:** `atmos` renders 5.1.2-FH for the V6A (see above).

## Status: real Atmos export (Phase 5 helper, brought forward)

Working and tested on AWS (2026-12-13):

- `atmos` export target (CLI and GUI) and `atmosify atmos setup|status|encode`. A 5.1.4
  channel-ID feed comes back with each bed channel on its own core channel (> 65 dB apart) and
  the heights folded into the 5.1 core at −3 dB, as JOC does. A 3:22 song: 1:37 from render to
  verified `.mp4`, S3 cleaned up afterwards.
- `CODING_MODE_5_1_4` takes the 16-slot input; silent slots share one file (less upload).
- Native IEC 61937 playback (`atmosify play`, GUI ▶ AVR) on `hdmi:CARD=NVidia,DEV=1`, verified
  with a silent DD+ stream. The V6A's display for an app-made Atmos song still needs a listen.

Not yet: object-based (ADM) input to MediaConvert; `--create` setup is written but untested,
since the account already had the bucket and role.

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
  ≥ 4 s), crash lift (cymbal crashes detected in the drum stem), vocal entry (reverb up; off by
  default since v0.11); section
  accents arrived with Phase 3. Rendered as gain automation with fades.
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
- BS-/Mel-RoFormer vocals, ensembles across model families; MUSDB18 separation regression.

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

- Binaural uses a spherical-head model, not SOFA HRIRs. No MKV bundle, RF64 (> 4 GiB), 96 kHz
  project rate, D-Bus device reservation, or SCHED_FIFO yet.
- Knob edits re-render the whole song (debounced 150 ms), not the playhead region first.
- One audio thread reads straight from the in-memory render (no streamer + `rtrb` ring).

Debugging aids: `ATMOSIFY_SCREENSHOT=/tmp/x.ppm atmosify-gui song.flac` captures the window once
loading, separation and rendering settle (`ATMOSIFY_SHOT_MODE=simple|advanced`,
`ATMOSIFY_SHOT_FOLDER=/dir`, `ATMOSIFY_SHOT_OUTPUT=pcm|atmos|both`, `ATMOSIFY_SHOT_EXPORT=1`: press
Atmosify and capture when it's done; `ATMOSIFY_SHOT_PRESET`, `ATMOSIFY_SHOT_SIDE=1`,
`ATMOSIFY_SHOT_DIALOG=settings|qa|snapshot|models`, `ATMOSIFY_SHOT_LAYER=vocals`,
`ATMOSIFY_SHOT_OPEN=per-layer`, `ATMOSIFY_SHOT_SECTION=3`, `ATMOSIFY_SHOT_SEEK=70`);
`cargo run --release -p atmosify-engine --example layers -- song.flac stage 5.1.4 --stems` prints
per-layer and per-object levels; `--example separate -- song.flac htdemucs_ft 2` times a
separation without the cache; `--example structure -- song.flac` prints the per-bar novelty,
stem activity, segment similarities and clusters behind the sections; `--example director --
song.flac max-wow` times the directed scene (set `AT=80` to list the sends at 80 s). The Player has
the same screenshot hook (`ATMOSIFY_SHOT_WAIT_NEW=1`: capture once a new render lands, for the
GUI → Player flow; `ATMOSIFY_SHOT_NEW=1`, `ATMOSIFY_SHOT_SELECT=1`). `--example handoff -- hold hw:C,D &`
then `-- take hw:C,D` checks the HDMI handoff with digital silence.
