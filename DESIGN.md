# Atmosify: Design Document

> **Status:** Draft v0.14, for iteration · **Date:** 2026-12-21
> **One-liner:** A Linux desktop app (Rust) that turns stereo songs into immersive, Atmos-style multichannel playback and masters. It analyzes the song's structure, splits it into layers and places those layers in 3D using tunable presets that range from *Max Faithful* to *Max Wow*.

### Changelog

| Version | Changes |
|---|---|
| v0.14 | **The Player casts** (§14.4 *Cast*, D23): Google Cast devices on the network (found over mDNS through Avahi) are outputs next to HDMI and the system default. A render goes to the device **as it is**, fetched from a small token-guarded HTTP server in the Player: the Atmos `.mp4` stays DD+JOC for the TV to decode or pass to its AVR over eARC, and nothing is downmixed or transcoded. Devices that would need a stereo downmix (the Yamahas' DLNA/AirPlay network inputs are stereo, and they take no Dolby) are not offered. Play, pause, seek, continue and the device's volume work from the Player; *Match levels* doesn't apply. `atmosify cast list/status/play`. **Verified 2026-12-21** (open question 11): an `[Atmos 5.1.2-FH].mp4` cast to the S90H reached the V6A over eARC untouched, and the V6A showed **DD+ Atmos**. |
| v0.13 | **Simple mode is the default view** (§14.2): the song, the Faithful ↔ Wow slider (the anchors' `at(t)`, snapping to the three anchors), a preview, *Make: Dolby Atmos (AWS) / 5.1.2-RH lossless / Both*, and one **Atmosify** button that waits for the stems before rendering into the **Atmosify folder** (`~/Music/atmosify` by default, configurable, shared with Advanced mode's export, which no longer defaults to next to the song). The existing view is **Advanced** (one click away, same state; anything changed there shows as *Custom* in Simple mode). Brought ahead of the snapshot fit (D12 revised): the slider ships on the hand-tuned anchors and the fit can re-tune them later. **Atmosify Player** (§14.4, `atmosify-player`): watches the music folder and lists each render when its provenance sidecar lands (export writes it last), grouped by song; bitstreams Atmos `.mp4`s to the AVR (with seek and pause now: `bitstream::play` takes a start offset), plays PCM renders as multichannel HDMI, and downmixes to the system default device. **Level match** (default on): PCM is turned down to where the AVR puts Atmos (dialnorm → ≈ −31 LUFS), so switching versions never jumps ~20 dB; with it off, a > 10 dB jump asks first. **HDMI handoff** between the apps (D22): the exclusive receiver PCM passes to whichever app presses play, and the holder pauses. `Track::display_name` no longer doubles an artist that the title tag already carries. **`tools/install.sh`** installs the GUI, the Player and the CLI per user (`~/.local`, menu entries): every run builds and swaps in the whole install, so only the newest version exists. |
| v0.12 | **Phase 3 (structure-aware) built** (see `README.md`). **Analysis** (§7.6): SuperFlux-style onsets, chroma and MFCCs → tempo (onset autocorrelation comb, log-normal prior at 120 BPM) → Ellis DP beat tracker → downbeats by a Viterbi pass over the bar phase → bar-synchronous self-similarity, Foote novelty at 4 and 8 bars with a 4/8/16-bar phrase bonus → segment clustering → the §7.3 label heuristics (with stems, vocal activity is the strongest cue) → events (drop, build, hit, stop, vocal). Both local test songs come out at 128 BPM with regular bars; a 3:22 song analyses in under a second. **Director** (§9.5) is data, `presets/director.toml`: per-section knob deltas × *Director depth*, with glide / ramp / hit attacks that land on the downbeat. **Motion vocabulary** (drift, orbit, fly-over, lift, bloom) moves only unpinned parts, is slew-limited and scales with Immersion, so Immersion 0 still nulls (≈ −120 dB with Director and Motion at 100 %). Measured on a Max Wow render against the same render with Director 0: verse heights −2.5 dB, chorus heights +2.7 dB, breakdown ambience moved overhead. **Section accents** are live; *Chorus lift* now **moves** the vocal reverb up instead of copying it (no added reverb), and a new *Drop* accent moves the cymbals overhead. "Ambience ↑" in the §9.5 table moves ambience overhead (*ambience → heights*), it doesn't make it louder. **Timeline editor** (drag boundaries, relabel, split / merge / delete, per-section Director overrides), **import** (All-In-One, SongFormer-style JSON, Audacity labels), `atmosify analyze`, `render --analysis`; the edited structure is saved in projects and recorded in sidecars. New D19, D20. |
| v0.11 | **After the first real-Atmos listen** (open question 9: V6A showed DD+/Atmos, front heights lit, "great"; Max Wow "pretty good", wants more separation and no added reverb). **Wrap fix:** azimuths warped past ±90° are compressed into the rear corners (±135°). At full warp, hard-left and hard-right parts used to meet behind the listener, both played by both surrounds; one slice channel even crossed to the other side (§9.4). Below ±90° nothing changes, so Balanced and Faithful are unaffected. **New knob *Stem spread*** (§12): at 100% the drums keep a wide front kit and the other instruments take the sides and rear, with their centre lifted to the front heights. **Max Wow retuned** (§9.2): ambience 100% (was 150%), Mirror 0 (was 30%, decorrelated copies), stem anchor 0 (was 10%), Stem spread 100%. **"Vocal entry: reverb up" accent off by default.** **Room-aware Atmos feed:** the `atmos` target renders the room's `atmos_layout`, 5.1.2-FH in the living room. A 5.1.4 feed put overhead-rear content on Ltr/Rtr, which the V6A folds onto the front heights; switch to 5.1.4 with the A6A. |
| v0.10 | **Real Atmos export built** (§13.3, path B; Phase 5's AWS helper brought forward). `atmosify atmos setup/status/encode`, an `atmos` export target (CLI `render --layouts atmos`, GUI *Real Atmos (AWS)* with a cost confirmation), and native IEC 61937 bitstream playback (`atmosify play x.mp4`, GUI ▶ AVR). Verified on AWS: a 5.1.4 channel-ID feed lands exactly on its bed channels (heights fold into the 5.1 core at −3 dB); a 3:22 song renders → uploads 292 MB → encodes → downloads in 1:37, about $0.03. `CODING_MODE_5_1_4` takes the 16-slot input, and silent slots can share one silent WAV. **Finding:** MediaConvert sets dialnorm from the measured loudness (−7 dB for a −6.8 LUFS master), so the AVR plays it about 24 dB quieter than the same render as PCM. Atmos feeds therefore master *Match source* to −18 LUFS (D18). New D17: AWS through the CLI, not the SDK. |
| v0.9 | **Phase 2 (stems) built** (see `README.md`). **S4 done on the CPU:** HTDemucs v4 (`htdemucs`, `htdemucs_ft`, `htdemucs_6s`) is exported locally from Meta's official safetensors to ONNX (network core only; STFT/iSTFT, segmenting, shifts and bag weighting ported to Rust and checked against PyTorch) and run with `ort` 2.0-rc.15 / ONNX Runtime 1.31. CPU: Draft 15× real time, High (ft bag, 2 shifts) 2.1×; CUDA wired up but not benchmarked (GPU busy). Wiener consistency with the residual as a source, *Separation character* blend, per-stem splits (§8.4, HPSS pads), pinning, stem anchor/spill, Discrete center, lifts, de-esser, instruments-only Mirror, element accents (stem activity, cymbal crashes), per-layer overrides, stem presets, GUI stems lane / models dialog / per-layer panel. Immersion 0 still nulls (≈ −120 dB with stems). Open question 7 resolved: Python only as a one-time model converter (D4 accepted). New D16: stems stay sum-preserving. |
| v0.8 | **Phase 1 scaffold built** (see `README.md`): the five-crate workspace of §15.1, a DSP-only engine (PAE ambience + 7 pan-index direct slices + low/air bands, sum-preserving: Immersion 0 nulls at ≈ −140 dB), the parametric placement engine with every §12 knob + Classic Matrix, renderer/remaster/master, live 5.1.2-RH over `hw:1,7` (chmap set + readback verified with digital silence), export, QC, testgen, CLI, and the §14.1 Advanced-mode GUI (egui 0.38). Simplifications for now: one audio thread reading the in-memory render (no `rtrb` streamer), whole-song re-render on knob edits (~0.8 s / 4 min), spherical-head binaural instead of SOFA, no D-Bus reservation. |
| v0.7 | **Real Atmos chosen; AWS MediaConvert is now a committed dependency** (§13.3, path B), not a deferred one. Built the first real Atmos file end-to-end — 16-channel pink-noise source → S3 → MediaConvert `EAC3_ATMOS` → `out/atmos-check.mp4` (`profile=Dolby Digital Plus + Dolby Atmos`). Created a private S3 bucket + scoped IAM role in the user's account. Free home-grown TrueHD writer (S6) parked. |
| v0.6 | **S6 revived as a free test.** truehdd (2026-12-12) documents that TrueHD Atmos *Evolution frames* carry a truncated **HMAC-SHA-256 with a secret key over the whole access unit, audio included**. A free home-made TrueHD Atmos stream therefore only works if **the V6A ignores the HMAC on an unsigned stream** — the public/default protection an open encoder emits (we will not obtain, forge or reuse Dolby's key). That is settled by building our own minimal probe stream (T3), not by altering a genuine signed one. TrueHD passthrough (MAT, HBR 8 × 192 kHz) is verified on the Linux side; `tools/dd-check.sh thd51` is ready. `ddp51` confirmed working on hardware (DD+ shown, all channels). |
| v0.5 | **S7, the DD+ Atmos spike.** Prior art ([dolby-atmos-encoder](https://github.com/raress96/dolby-atmos-encoder)) shows open DD+ Atmos encoders can't engage Atmos on certified hardware, because the EMDF `emdf_protection` field is a **keyed MAC** (TS 102 366 §H.2.2) that only Dolby's licensed encoder can produce. ffmpeg's E-AC-3 core also appears to be rejected. So the Atmos channel check goes through **AWS MediaConvert** (licensed encoder), played via our new **IEC 61937 passthrough** (`tools/dd-check.sh`, Linux side verified). S6 (our own TrueHD+Atmos writer) is demoted: it likely hits the same wall. Rear heights are first-gen RP-500SA. |
| v0.4 | **S1 resolved (listening tests, 2026-12-13).** The V6A treats any HDMI PCM allocation outside the 7.1 it advertises as **2.0**, so PCM front heights are impossible. But **7.1 PCM in Straight plays its back pair on the surround-back terminals, where your *rear-height* 500SA IIs are wired** (Yamaha switches that amp pair between surround-back and front presence by signal/program). **Live layout is now `5.1.2-RH`** (5.1 + rear heights, as 7.1 PCM, lossless, no AVR reconfiguration). Front heights need a bitstream: added research spike **S6, a TrueHD+Atmos bitstream writer** (§3.2, §17). |
| v0.3 | Room facts settled: RP-500SA IIs high on the front wall (Front Presence = *Front Height*), R-120SW sub, A6A a few months out (§2). **Spike S1, Linux half done** (§16.3): HDMI-A-1 → V6A works, and the kernel accepts the 5.1.2-FH channel map. Two corrections. (1) ALSA names the HDMI front-height slots **`TFL/TFR`**, not `FLH/FRH`; the ALSA `FLH/FRH` names silently drop the heights. (2) **PipeWire can't route the heights** to this receiver, because the V6A's EDID advertises only 7.1. Live playback now opens the **ALSA hw device directly** (§4.1, §11.1, D8). Added `tools/s1-speaker-check.sh`. |
| v0.2 | Locked in **5.1.2 with front heights** on the RX-V6A as the current target. Added an RX-A6A upgrade analysis (§2.3) and a room profile for the Klipsch RP II system (§2.2). Live HDMI playback from the adjacent PC is now the **primary path**, with a detailed Spike S1. Real Atmos (AWS) is deferred. Strategies are now **presets over one parametric engine**, with **Character anchors** (Max Faithful / Balanced / Max Wow). The UI starts in Advanced mode with every knob, and has a plan to distill a single Faithful↔Wow slider later (§9, §12, §14). Roadmap and open questions updated. |
| v0.1 | Initial draft. |

---

## 0. TL;DR

- **Pipeline:** decode → **analyze** (loudness, beats/bars, sections, which instruments play when) → **decompose** into layers (neural stems, plus DSP splits such as direct/ambient and transient/tonal) → **place** the layers into a 3D scene (bed + moving objects, Atmos-compatible semantics) using one parametric engine → **render** live to your speakers or **export** to any layout/format → **QC report**.
- **Target today: two 5.1.2 flavors on the RX-V6A.** Its 7 amps drive 5.1 plus *one* height pair at a time, chosen by the AVR: **rear heights** for 7.1 PCM in Straight, **front heights** for Atmos bitstreams or its own upmixers. The scene is layout-agnostic, so 5.1.4, 7.1.4 and 9.1.6 work without design changes once the hardware allows.
- **Primary playback path (verified 2026-12-13):** the Linux PC sits next to the living room, so Atmosify renders **live** and sends **lossless 7.1 PCM over HDMI**: `FL FR FC LFE RL RR` + the rear-height feeds in the `RLC/RRC` back slots (CEA allocation 0x13, the only 8-ch allocation the V6A accepts). In Straight, the V6A plays those on the surround-back terminals, where the rear-height 500SA IIs are wired. Layout name: **`5.1.2-RH`**. It's a standard 7.1 stream, so exported files also play in any player.
- **Front heights from the PC** need an Atmos bitstream. The V6A rejected every PCM layout with heights in Spike S1. The lossless way is **S6: our own TrueHD+Atmos writer**, a research track. The lossy way is AWS DD+JOC.
- **Real Dolby Atmos** (AWS MediaConvert, or the S6 writer) is now the *only* way to reach the front heights from Atmosify, but it isn't needed for an Atmos-style 5.1.2-RH experience. ⚠️ **If you buy the RX-A6A** (5.1.4), it becomes the main way to light up all four heights from Atmosify, because HDMI PCM is capped at 8 channels and can only carry *front* heights (§2.3).
- **How you control it:**
  - Out of the box: **Balanced**, halfway between faithful and wow.
  - One click gives **Max Faithful** or **Max Wow**.
  - **Advanced mode exposes every knob** from day one.
  - After enough listening, saved snapshots and a local "knob journal" will tell us how to collapse everything into a single **Faithful ↔ Wow** slider plus a couple of knobs.

---

## 1. Goals and non-goals

**Goals**

| # | Goal |
|---|---|
| G1 | Input: stereo `mp3 wav ogg(vorbis/opus/flac) aac m4a(aac/alac) opus flac aiff`. Lossless sources give the best results. |
| G2 | "Intelligent": understand the song (sections, beats, instruments, energy) and use that to decide placement and how it changes over time. |
| G3 | **Every speaker in the room working**, live from the Linux PC, losslessly. *(Top priority.)* |
| G4 | Tunable from Max Faithful to Max Wow. Balanced by default; Advanced mode with every knob first, a simple mode later. |
| G5 | Output layouts from 2.0 to 9.1.6, plus binaural. Adaptive formats (ADM, IAMF, real Atmos) come later. |
| G6 | Audiophile quality: lossless, float internally, offline (non-realtime) processing where quality beats speed. |
| G7 | Simple Linux GUI, plus a CLI that shares the same engine. |
| G8 | No LLM required. Interfaces are designed so an LLM "director" could drive them later. |

**Non-goals (v1)**: real-time processing of live input; macOS/Windows; in-house Dolby-certified encoding; lossy delivery codecs; multichannel *input*; custom TV/AVR apps.

---

## 2. Your playback environment and what it implies

### 2.1 Current system

| Component | Relevant facts | Implication |
|---|---|---|
| **Yamaha RX-V6A** | 7.2-channel AVR with 7 amps. Decodes Atmos and DTS:X. Max **5.1.2 or 7.1** ([manual](https://manual.yamaha.com/av/20/rxv6a/en-US/448935819.html), [spec](https://mea.yamaha.com/en/business/audio/products/custom-installation/rx-v6a/index.html)) | **5.1.2 with front heights (front presence)** is today's target. The rear-height pair stays idle |
| **Samsung S90H 77"** | eARC on HDMI 3. Passes Dolby Atmos. **No DTS** ([RTINGS](https://www.rtings.com/tv/reviews/samsung/77s90h-oled)). Probably decodes Eclipsa/IAMF | Only a display for now. The TV-as-source paths are deferred |
| **Linux PC (next to the living room)** | Fedora 43 (kernel 7.3), PipeWire 1.4.11, `ffmpeg-free` 7.1.5 (decodes every requested format; encodes FLAC/WavPack/E-AC-3; has an IAMF muxer), **RTX 5090**, **rustc 1.100.1** ✓. The monitor (Odyssey G95NC) is on **DP-4**, so the **HDMI-A-1 port is free for the AVR** | HDMI goes straight from the 5090 to the V6A (**connected 2026-12-13**). Bonus: the V6A passes video to the S90H, so the TV becomes a second display and the Atmosify GUI can run on it ("couch mode", later) |
| **HDMI link as Linux sees it** | ALSA `hw:1,7` ("HDMI 1 [S90H]"). The name is the TV's, because the V6A passes the TV's EDID through, but the **audio block is the V6A's**: LPCM 8 ch up to 192 kHz/24-bit, plus AC-3, DTS, DSD, DD+, TrueHD and DTS-HD. **Speaker allocation is plain 7.1** (`FL/FR LFE FC RL/RR RC RLC/RRC`), with **no front-height bit**, even with Front Presence configured. PipeWire also lists an "RX-V6A" AirPlay sink. That's lossy-network stereo, not this path | The heights have to be requested explicitly (§11.1). PipeWire's HDMI profiles stop at 7.1, and its device for the TV link is `hdmi-*-extra1` |

### 2.2 Speakers: Klipsch Reference Premiere II, and the room profile

| Position | Model | Active on V6A | Notes for the design |
|---|---|---|---|
| Front L/R | RP-500M II (bookshelf) | ✅ | Horn-loaded tweeter. Run as "Small" (YPAO), with bass going to the sub |
| Center | RP-504C II | ✅ | |
| Surround L/R | RP-502S II | ✅ | **WDST**: dual horn tweeters at 90° give a wide, diffuse surround field ([spec sheet](https://www.henleyaudio.co.uk/wwwroot/Media/downloads/products/KLIKRP502S2/KLIKRP502S2_Product%20Info%20Sheet.pdf)) |
| Front height L/R | RP-500SA II | ⚠️ **Atmos bitstreams / V6A upmixers only.** Not reachable by PCM (S1) | **Mounted high on the front wall.** V6A *Front Presence* layout = **Front Height**. Small woofer |
| Rear height L/R | **RP-500SA** (first generation, not II) | ✅ **live, via 7.1 PCM** (wired to the V6A's *surround-back* terminals) | **High on the rear wall.** The V6A drives surround-back *or* front presence, never both, and picks by signal and sound program: 7.1 PCM in Straight → surround-back; Atmos or DSur → front presence. Starting position: azimuth ±140°, elevation +35° (x = ±1, y = −1, z ≈ 0.7) |
| Subwoofer | **Klipsch R-120SW** | ✅ | 12" copper-spun woofer, 200 W cont. / 400 W peak, **29–120 Hz ±3 dB** ([Crutchfield](https://www.crutchfield.com/S-YKJmYrtjiXh/p_714R12SW/Klipsch-Reference-R-12SW.html), [Abt](https://www.abt.com/Klipsch-R-120SW-Subwoofer-1065959/p/127761.html)). Bass management target |

**How the room profile changes the defaults** (these become the `Living room / RX-V6A 5.1.2 FH` profile):
- **Timbre-matched family** (same tweeter/horn lineage everywhere). The rear heights are the *first-generation* RP-500SA, a close but not identical voicing, so the room profile gets a per-speaker trim slot and the solo-speaker QC compares them with the front 500SA IIs. Sounds moving between speakers keep the same tonal color, so this system can take *more* motion and panning than a mismatched one.
- **Horn tweeters are efficient and revealing.** Separation artifacts, sibilance and lossy-codec garbage are *more* audible. So the de-esser on extracted vocals is on by default, "height air" starts conservative, and source-quality warnings matter more.
- **WDST surrounds are already diffuse.** Default surround decorrelation is lower, to avoid over-diffusing. Sounds placed discretely at the sides (e.g. *In the Band*) will image broader than they would on monopole speakers. That's fine for music.
- **RP-500SA II heights have limited bass.** Height feeds get a high-pass around 100–120 Hz, and the AVR's "Small" setting bass-manages the rest.
- **The R-120SW reaches about 29 Hz,** so the AVR's bass management can carry everything below the crossover, and **LFE stays off by default** (open question 3). *Max Wow*'s derived LFE (−6 dB) stays modest: it's a single 12" sub in a living room, and music doesn't need movie-style LFE. Bass is never panned (§9.4).
- **YPAO "Natural" is an EQ target, not a crossover.** *Natural* gently rolls off the treble relative to *Flat*. That suits the horn tweeters and means "height air" defaults can stay where they are. The **crossover** is a separate value (one frequency for all "Small" speakers on the V6A). *Still to read off:* Setup → Speaker → crossover Hz, and which speakers YPAO set to Small. Atmosify only needs it for the height HPF default: never cut the heights *above* the AVR's crossover.
- **Height position matters for rendering.** The Dolby 5.1.2 standard puts heights at *top-middle*, but yours are **front heights, high on the front wall**: direct radiators above and slightly outside the 500M IIs, firing at the listener. The renderer uses the room profile's real positions, and the layout registry has both `5.1.2` (top-middle) and `5.1.2-FH` (front-height) variants.
  - **Starting positions** (to measure later): azimuth ±35°, elevation +35°. In ADM Cartesian coordinates: x = ±1, y = +1, z ≈ 0.7. Dolby's front-height guidance is 30–55° elevation.
  - **Rendering consequence:** with only *front* heights, overhead and rear-overhead positions fold forward, so "Dome" and "ambience → heights" read as a *raised, tall front stage* more than as a ceiling. The presets are tuned for that. Pads and reverb going up-front sound great. Fly-overs front-to-back mostly fly *across the front* until the A6A adds the rear heights.
  - Wall-mounted heights aim at the seat with no ceiling bounce, so they image precisely. Small motion on them is very audible, and *Max Wow* motion depth reflects that.
  - **Live (`5.1.2-RH`), the only height pair is *behind* you.** "Up" is rendered as rear-high: ambience and reverb lift up and back, and the front stage stays at ear level. Front-to-back fly-overs work, going from the front speakers up to the rear heights. Elevated sounds placed in *front* fall back to the front ear-level speakers. Presets tuned for front heights get a `5.1.2-RH` variant, and the Director/Dome defaults are re-tuned for it.

**Evaluation baselines we must beat.** The V6A can already upmix stereo itself. Our renders should sound better than *B1 = stereo + V6A Dolby Surround upmixer* and *B2 = stereo + Neural:X*. When evaluating our renders, set the V6A to **Straight** mode so its DSP doesn't touch them.

### 2.3 RX-A6A upgrade analysis

- **Facts:** 9 amplified channels, 11.2-channel processing, pre-outs for 11 channels + 2 subs ([Yamaha](https://usa.yamaha.com/products/audio_visual/av_receivers_amps/rx-a6a/index.html), [hifi-wiki](https://hifi-wiki.com/index.php/Yamaha_RX-A6A)). That means **5.1.4 natively**, which is exactly your speaker set. 7.1.4 is possible with a 2-channel external amp if surround-backs are added later. *(Configuration details to verify in the A6A manual.)*
- **What changes for Atmos content** (streaming, Blu-ray, and any real Atmos we export): all 10 speakers light up. 
- **What does *not* change: the PC's live path is still capped at 8-channel LPCM.**
  - This is an HDMI limit common to all AVRs ([Dirac on 7.2.4 from a PC](https://helpdesk.dirac.com/en/dirac-room-correction/I-cant-use-for-example-my-7.2.4-setup-on-PC-using-a-HDMI-cable-to-the-AVR)).
  - CEA-861's 8-channel allocations only define *front-high / top-center / front-center-high* heights. So 8-channel PCM cannot carry rear heights.
  - With an A6A, live Atmosify is still limited to 8 channels. Which height pair 7.1 PCM reaches depends on how the A6A assigns its amps (re-run `tools/s1-speaker-check.sh` on arrival). All four heights need a bitstream (S6 or AWS).
- **To light all 10 speakers from Atmosify on an A6A, you need a real Atmos bitstream.**
  - The easiest route is **AWS MediaConvert → DD+JOC**. It accepts 5.1.4/7.1.4/9.1.6 *channel* WAVs directly ([docs](https://docs.aws.amazon.com/mediaconvert/latest/ug/feature-restrictions-for-dolby-atmos-encoding.html)), so we don't even need the ADM writer for a first version. It's lossy (DD+), paid per minute, and slow to iterate (render → upload → encode → play).
  - Hacky alternative (not recommended): drive the rear heights from a separate USB DAC + amp, clock-matched with PipeWire's adaptive resampling and delay-matched to the AVR. Those 2 channels lose room correction.
- **Verdict:** the software design is the same either way, and only the *roadmap order* changes: the AWS path moves up if the A6A arrives. Buy it if you want 5.1.4 for movies and streaming anyway. For Atmosify alone, lossless 5.1.2 live plus occasional DD+JOC encodes covers it.
- **Timing (decided v0.3):** the A6A is **a few months out**, which is roughly when Phases 1–3 should land. So the order stays: live 5.1.2 first, then stems, then structure. **Spike S3 (AWS DD+JOC)** runs late in Phase 3 so it's ready on arrival. Meanwhile every scene is already layout-agnostic, and binaural 5.1.4 auditions let you preview what the rear heights will add.

---

## 3. Background: how immersive formats work

### 3.1 Three paradigms

| Paradigm | What the file contains | Who adapts to your speakers | Examples |
|---|---|---|---|
| **Channel-based** | N discrete channels for one fixed layout | Nobody. One file per layout, or a downmix | WAV/FLAC 5.1, 7.1.4 PCM |
| **Object-based** | A *bed* (channels) plus *objects* (mono audio + 3D position over time) | **The renderer at playback** | Dolby Atmos, ADM BWF, MPEG-H |
| **Scene-based** | A sound field (ambisonics) | Decoder | IAMF ambisonics |

"The file holds every configuration and the player picks" is the **object-based** model, and it's better than storing N fixed mixes. The renderer doesn't pick a stored mix; it renders the scene for its actual layout. **Atmosify's internal master is an object scene, and Atmosify itself is the renderer** whenever the PC is the source.

### 3.2 How Dolby Atmos reaches the speakers (for later)

- **Bitstreams:** TrueHD+Atmos (lossless, Blu-ray), DD+JOC (lossy, streaming), AC-4. The AVR decodes them and renders to its configured speakers.
- **How open is each format?** (This matters for S6.)
  - **DD+JOC is publicly specified.** ETSI [TS 103 420](https://www.etsi.org/deliver/etsi_TS/103400_103499/103420/01.02.01_60/ts_103420v010201p.pdf) defines objects, JOC and object metadata on top of E-AC-3 (ETSI TS 102 366). Cavern decodes it. Lossy.
  - **TrueHD (MLP) is well understood.** ffmpeg has a decoder and an experimental encoder (≤ 8 ch). The original MLP patents (Meridian, 1990s) have expired.
  - **Atmos metadata is authenticated.** In both DD+JOC and (very likely) TrueHD Atmos, object metadata rides in EMDF containers whose `emdf_protection` bits are a **keyed authentication code**. The spec says the calculation is "implementation dependent and not defined" (ETSI TS 102 366 §H.2.2). Certified decoders validate it and fall back to Dolby Surround if it's wrong. **No open encoder can produce hardware-accepted Atmos**, and we won't try to defeat that. Licensed encoders (AWS MediaConvert, Dolby's tools) are the only route to real Atmos.
  - **The Atmos extension inside TrueHD is not public.** It was reverse-engineered for *decoding* by [truehdd](https://github.com/truehdd/truehdd) (Rust, Apache-2.0, 2025), which outputs a Dolby Atmos Master File set. No public *encoder* is known to work on certified hardware ([dolby-atmos-encoder](https://github.com/raress96/dolby-atmos-encoder) reportedly fails).
- **Encoding requires Dolby-licensed tools:**
  - Dolby Atmos Renderer exports MP4 DD+JOC.
  - Dolby Media Encoder / DEE produce TrueHD.
  - **AWS MediaConvert** produces DD+JOC from ADM BWF or 5.1.4/7.1.4/9.1.6 channel PCM.
  - The free Dolby Atmos Conversion Tool only converts between master formats.
- **Open source:**
  - Decoders and renderers exist ([Cavern](https://github.com/VoidXH/Cavern), [OpenJOC](https://github.com/chyinan/OpenJOC), `truehdd`). They're useful for *verifying* external encodes.
  - The experimental [dolby-atmos-encoder](https://github.com/raress96/dolby-atmos-encoder) is [reportedly rejected by certified hardware](https://www.aimusicpreneur.com/ai-music-industry/dolby-atmos-ai-encoder-certified-hardware-rejects/). Worth watching, but we won't depend on it.

### 3.3 ADM BWF: the open master ("Atmos-ready")
- ITU-R BS.2076 (ADM XML in an `axml` chunk) + BS.2088 (BW64/RF64) + a `chna` chunk, constrained by Dolby's *Atmos Master ADM Profile*: 48/96 kHz, 24-bit, ≤ 128 tracks, bed ≤ 7.1.2, Cartesian object positions.
- Accepted by Dolby tools, AWS, `iamf-tools` and the EBU [`ear`](https://github.com/ebu/ebu_adm_renderer) reference renderer.
- Lower priority now, but it's the natural on-disk form of our scene.

### 3.4 IAMF / Eclipsa Audio (for later)
- Open and royalty-free (AOMedia). Supports FLAC/LPCM. Scalable channel layers (2.0 → 5.1 → 5.1.2 → 5.1.4 → 7.1.4) and mix presentations; the decoder picks the layout ([Google](https://opensource.googleblog.com/2025/01/introducing-eclipsa-audio-immersive-audio-for-everyone.html), [iamf-tools](https://github.com/AOMediaCodec/iamf-tools)).
- On your system the TV would decode it and send PCM to the AVR, probably losing heights ([Audioholics](https://audioholics.com/news/samsung-eclipsa-audio)). Experimental.

### 3.5 Constraint cheat-sheet

| Constraint | Consequence |
|---|---|
| **HDMI LPCM: 8 channels max in practice** | Live PC playback maxes at 5.1.2 / 7.1 on *any* AVR |
| **8-ch CEA-861 allocations: heights are only FLH/FRH (front high), TC, FCH** | 8-channel PCM can carry 5.1.2 with *front* heights, but no rear heights |
| **The V6A's EDID advertises plain 7.1, with no FLH/FRH bit** (measured). The HDA ELD can't carry height bits anyway | Linux only *lists* 7.1-style channel maps, so PipeWire and mpv never pick heights. The kernel still *accepts* a manually set `TFL/TFR` map (CA 0x2F). Atmosify sets it itself on a direct ALSA hw handle |
| **ALSA's name for HDMI front-height is `TFL/TFR`** (kernel `hdmi_chmap.c`: `SNDRV_CHMAP_TFL → FLH`) | Use `TFL/TFR` everywhere on the Linux side. ALSA's own `FLH/FRH` names aren't mapped: the driver falls back to a 6-ch allocation and the heights go silent. ffmpeg's `5.1.2` also uses TFL/TFR, so files map 1:1 |
| FLAC/ALAC ≤ 8 channels | > 8-ch lossless files need WAV/RF64, WavPack, MKV/PCM or IAMF |
| WAV channel mask has no bits for wides or top-middle | 9.1.6 can't be fully labeled in WAV. Use a sidecar, ADM or IAMF |
| Atmos: bed ≤ 7.1.2, ≤ 128 tracks, 48/96 kHz | The scene model follows these limits. Internal rate defaults to 48 kHz |
| S90H: no DTS | Ignore DTS:X |

---

## 4. Output formats and playback paths

### 4.1 Paths, in priority order

```
A) LIVE, LOSSLESS (PRIMARY) — verified 2026-12-13
   Atmosify (renders scene → 5.1.2-RH) → ALSA hw:1,7 directly (exclusive, bit-perfect)
     → 5090 HDMI-A-1 → RX-V6A (Straight) → L C R, surrounds, REAR heights + sub
   8ch LPCM, chmap FL FR FC LFE RL RR RLC RRC → CEA allocation 0x13 (standard 7.1)
   The V6A plays RLC/RRC on its surround-back terminals = the rear-height 500SA IIs

A') SAME, FOR EXPORTED FILES
   5.1.2-RH is an ordinary 7.1 file (backs = rear heights) → any player:
   `atmosify play`, or mpv/PipeWire's stock "Digital Surround 7.1 (HDMI 2)" profile

F) FRONT HEIGHTS, FREE/LOSSLESS (PARKED, S6)
   Own TrueHD+Atmos writer. Parked: blocked by the Evolution-frame keyed HMAC unless the
   V6A ignores it, and the user chose the AWS path (B) instead. Passthrough of TrueHD Atmos
   content the user already owns still works losslessly today (tools/dd-check.sh play).

E) HEADPHONES
   Binaural render (virtual 5.1.2 / 7.1.4 / 9.1.6) to audition layouts you can't play yet

B) REAL DOLBY ATMOS via AWS MediaConvert (COMMITTED DEPENDENCY, v0.7)
   Atmosify → 5.1.4 (or 7.1.4 / 9.1.6) channel WAVs → S3 → MediaConvert EAC3_ATMOS
           → DD+JOC .mp4 → S3 → download → IEC 61937 passthrough (tools/dd-check.sh play)
           → HDMI → V6A renders Atmos to the front heights (5.1.2-FH; all 4 on an A6A)
   The user chose real Atmos over a free-but-uncertain home writer. Lossy (DD+), paid
   per output-minute (~cents/song), needs network + an AWS account. See §13.3.

C) TV AS SOURCE / IAMF (DEFERRED, EXPERIMENTAL)
   USB stick → S90H player → eARC → AVR   (what arrives is unverified; IAMF probably loses heights)
   Player → Google Cast → S90H → eARC → AVR (v0.14, §14.4): the DD+JOC .mp4 as it is. VERIFIED
   2026-12-21: the V6A shows DD+ Atmos (the S90H passes it through untouched)
```

### 4.2 Deliverables matrix

| Deliverable | Lossless | Plays on your setup | Phase |
|---|---|---|---|
| **Live render → HDMI 5.1.2-RH** (as 7.1 PCM) | ✅ | ✅ verified (S1) | 1 |
| Channel renders: FLAC (≤ 8 ch), WAV/RF64 (any) | ✅ | ✅ 5.1.2-RH / 7.1 / 5.1 in any player | 1 |
| MKV bundle (one labeled track per layout) | ✅ | ✅ PC players (5.1.2-RH track) | 1 |
| TrueHD+Atmos via our own writer (S6) | ✅ | 🔬 research. The V6A would render front heights | S6 |
| Binaural stereo | ✅ | headphones | 1 |
| **DD+JOC via AWS** (`atmos`: a 5.1.4 feed; also 7.1.4 / 9.1.6) | ❌ | ✅ AVR renders Atmos; bitstreamed by `atmosify play` | ✅ built (v0.10) |
| ADM BWF master + render-at-playback of saved masters | ✅ | ✅ PC as source | 5 (the Atmosify Player for finished renders is built, v0.13, §14.4) |
| IAMF | ✅ | experimental | 5 |

---

## 5. System overview

```
           ┌──────────────┐   ┌────────────────┐   ┌───────────────────────────────┐
 file ───▶ │ 1 Ingest     │──▶│ 2 Analysis     │──▶│ 3 Decomposition → layers      │
           │ ffprobe      │   │ loudness       │   │  NN stems ─┬─ spatial (PAE)   │
           │ ffmpeg→f32   │   │ beats/bars     │   │            ├─ HPSS            │
           │ resample 48k │   │ sections       │   │            └─ band split      │
           │ source QA    │   │ stem activity  │   │  residual = input − Σ parts   │
           └──────────────┘   │ events         │   └───────────────┬───────────────┘
                              └───────┬────────┘                   │
                                      │  (editable in GUI)         │
                                      ▼                            ▼
                ┌───────────────────────────────────────────────────────────────┐
                │ 4 Placement engine (one parametric engine)                    │
                │   params = preset (e.g. Balanced) + your edits + section deltas│
                │   layers × analysis → Scene (bed + objects + automation)      │
                └───────────────────────────────┬───────────────────────────────┘
                                                ▼
                ┌───────────────────────────────────────────────────────────────┐
                │ 5 Layer/scene DSP ("remaster": EQ, dynamics, de-ess, …)        │
                └──────┬─────────────────────────────┬──────────────────────┬───┘
                       ▼                             ▼                      ▼
            6a Live render (room profile)   6b Render per layout    6c (later) ADM BWF,
            → ALSA hw → HDMI 5.1.2-RH       2.0 … 9.1.6, binaural   AWS DD+JOC, IAMF
                                                     │
                                   7 Per-render master (trim, TP limiter, dither)
                                   8 Writers: FLAC · WAV/RF64 · WavPack · MKV bundle
                                   9 QC report: LUFS, true peak, downmix-null, correlation
```

**Cache boundaries:** decoded audio → stems (slow step) → analysis → layers. Steps 4–9 are fast and re-run whenever a knob changes. Target: under ~5 s to re-render a 4-minute song once the caches are warm, and near-instant for the region around the playhead.

---

## 6. Ingest

- **Probe:** `ffprobe -print_format json` gives codec, *profile* (e.g. HE-AAC v2), bitrate, sample rate, bit depth, duration, tags and cover art.
- **Decode:** an ffmpeg subprocess writes `f32le` stereo at the native rate. Resampling happens in Rust with `rubato` (sinc). The project rate is 48 kHz by default, with 96 kHz or "source" as options.
- **Why ffmpeg:** it covers Opus, HE-AAC (SBR/PS), ALAC and everything else, and it's already installed. A `Decoder` trait keeps pure-Rust Symphonia as an option.
- **Source quality assessment.** These checks matter *more* with horn tweeters:

  | Check | Why it matters | Response |
  |---|---|---|
  | Lossy codec / low bitrate | Joint-stereo quantizes the side (L−R) signal hard, and ambience extraction amplifies it | Warn. Reduce ambience extraction above the codec cutoff |
  | **HE-AAC v2 (Parametric Stereo)** | The stereo image is synthetic | Strong warning. Prefer stem-based placement |
  | "Fake lossless" (brick-wall cutoff at 16/19/20 kHz) | Transcoded from a lossy source | Warn |
  | Near-mono (correlation > 0.98) | Nothing for spatial decomposition to work with | Stems only |
  | Clipped / brick-wall master | Harshness multiplies across 8–16 speakers | Suggest gentler settings |

---

## 7. Analysis: "identify the sections of the song"

### 7.1 Features
- Computed per frame and aggregated per beat:
  - log-mel spectrum, chroma (CQT), MFCC
  - onset strength (SuperFlux)
  - RMS, spectral centroid and flatness
  - **stereo features:** width, coherence, pan-index histogram
- Once stems exist, per-stem RMS envelopes and activity (vocals on/off, "guitar dominant").

### 7.2 Rhythm
- **DSP baseline:** tempogram → tempo; dynamic-programming beat tracker (Ellis 2007); downbeats by scoring bar phase on kick/bass onsets and harmonic-change points.
- **Neural upgrade:** *Beat This!* (2024) or *All-In-One* (2023), exported to ONNX.

### 7.3 Structure
1. Build a beat-synchronous **self-similarity matrix** from chroma + MFCC + stem activity.
2. Find boundaries from Foote novelty.
3. Assign repetition labels (A/B/C) with Laplacian spectral clustering (McFee & Ellis 2014).
4. Snap boundaries to downbeats, preferring 4/8/16-bar phrases.
5. Assign functional labels with heuristics:

| Label | Cues |
|---|---|
| Intro | at the start; vocals absent or low; lower energy |
| Verse | vocals present; a repeated cluster; moderate energy; not the chorus cluster |
| Pre-chorus | a short (2–8 bar) segment right before a chorus; energy rising |
| Chorus | the most-repeated vocal cluster; highest energy and density; often the widest image |
| Bridge | appears once, usually after the 2nd chorus; a new harmonic cluster |
| Solo / instrumental | no vocals; one dominant instrument stem |
| Breakdown | energy drop of ≥ X dB; sparse stems |
| Build → Drop | rising energy, centroid and onset density, then a jump at a downbeat |
| Outro | at the end; decaying energy |

- **Neural upgrade:** [SongFormer](https://github.com/aslp-lab/songformer) (2025, labels) or [All-In-One](https://github.com/mir-aidj/all-in-one) (beats + segments).

### 7.4 Events
Drops, builds, crash/impact hits (onsets in the high band of the drums stem), fills, stops, vocal phrase starts. These trigger accents.

### 7.5 Output
- `analysis.json`: versioned, with a confidence value on every boundary and label.
- **Editable in the GUI timeline.** Low-confidence items are shown hatched.
- **Importable from external tools** (escape hatch).

### 7.6 As built (v0.12, `crates/engine/src/analysis/`)
- **Features** (`features.rs`), two STFT passes over the mono mix, normalised to −20 dBFS RMS:
  - n = 2048, hop 512: SuperFlux-style onset strength (80 log mel bands, positive flux against a band-max-filtered frame two hops back), the same below 150 Hz (kick/bass), RMS, centroid, flatness, 13 MFCCs, stereo width;
  - n = 8192, hop 2048: chroma (65 Hz–4.2 kHz).
- **Rhythm** (`rhythm.rs`):
  - Tempo: autocorrelation of the detrended onset envelope, a comb over 1, 2 and 4 beat periods, weighted by a log-normal prior at 120 BPM (0.9 octave).
  - Beats: Ellis DP (tightness 100), weak edge beats trimmed, each beat refined to its onset peak.
  - Downbeats (4/4): Viterbi over the bar position. Beat 1 is rewarded for kicks (low minus high onsets), chroma change and level rises. A phase switch costs about 8 bars of evidence; with a cheaper switch, four-on-the-floor passages flipped the bar phase.
- **Structure** (`structure.rs`):
  - Bars are the unit. The self-similarity is a product of RBF kernels over chroma, MFCCs, level/brightness/onset density and stem activity, each scaled by its median distance.
  - Novelty is Foote at 4 and 8 bars, plus level and stem-activity changes. Peaks on the phrase grid get a bonus, then greedy picking (≥ 4 bars and ≥ 6 s apart, one boundary per 12 s at most).
  - Clusters: best-aligned diagonal and mean similarity, average linkage at 0.65.
  - Labels: §7.3 heuristics (code comments). The leading instrumental run is the intro. Before the first chorus/drop there is no bridge or solo. Same-label neighbours merge.
- **Events** (`events.rs`): drop / build at those sections, hits (strong downbeat onset + ≥ 4 dB jump), stops (≥ 20 dB under the median for 0.12–3 s), vocal phrase starts (stems). The drum stem's crashes stay with the stems.
- **When:** at load (DSP-only), and again when stems arrive (with stem activity). It is fast (features < 1 s for 3:22), so nothing is cached on disk.
- **Import** (`import.rs`): Atmosify JSON, All-In-One JSON (`bpm`, `beats`, `downbeats`, `segments`), SongFormer-style segment lists, Audacity label tracks. Imported sections replace ours; imported beats too, when the file has them. Neural analysers stay external (D20).
- **Known limits:** 4/4 and a steady tempo; labels are heuristics (confidence shown, hatched below 50 %). On the two local EDM songs the boundaries are plausible and the loud parts cluster together. The labels need your ears (open question 10).

---

## 8. Decomposition: "how to split it up"

### 8.1 Core principle: sum-preserving decomposition
Every splitter partitions its input: **Σ parts = input**, with the last part defined as the residual. Two consequences follow:
- **Identity placement reproduces the original exactly** (a null test, which we can run in CI).
- **Separation artifacts cancel when parts play back from the same place,** and become audible as parts move apart.

So **Immersion** is a controlled move away from identity. It *is* the trade-off between wow and artifacts, which is why it's the backbone of the Faithful↔Wow axis.

### 8.2 Where FFT, neural nets and phase cancellation fit

| Technique | Role |
|---|---|
| **STFT (Fourier)** | Ambience/direct extraction, center extraction, pan-index re-panning (including azimuth warping *without* any NN), HPSS, Wiener refinement, and the domain most separators work in |
| **Neural nets** | Instrument stems. Later: lead vs backing vocals, de-reverb, beat and structure models |
| **Phase cancellation** | L−R is the 1970s special case of per-bin coherence analysis. Kept as the **Classic Matrix** reference engine |

### 8.3 Splitters (they compose into a tree)

**a) Neural stems**
- **Default: HTDemucs v4** (`htdemucs_ft` for 4 stems, `htdemucs_6s` adds guitar and piano) via ONNX. See [Mixxx GSoC 2025](https://mixxx.org/news/2025-10-27-gsoc2025-demucs-to-onnx-dhunstack/), [stem-splitter-core](https://docs.rs/crate/stem-splitter-core) and [demucs-rs](https://github.com/nikhilunni/demucs-rs).
- **High-quality vocals:** BS-/Mel-Band RoFormer (licenses vary).
- **Inference details:** chunked overlap-add plus "shifts". The 5090 makes **ensembles** cheap.
- **Wiener consistency refinement** (`norbert`-style masks on the mixture STFT, so the stems sum to the mix exactly). Exposed as the *Separation character* knob.
- **Model registry:** `models/manifest.toml` (id, URL, sha256, stems, rate, license). The user explicitly downloads models. **Weights are never bundled.**
- **As built (v0.9):**
  - *Source and export:* the Demucs author's safetensors on the Hugging Face hub (`adefossez/HTDemucs`, `-ft`, `-6s`; no pickles), sha256-pinned in the manifest. `tools/export-demucs-onnx.py` (one-time, in a private venv) exports the **network core** with inputs `mix [B,2,343980]` + `mag [B,4,2048,336]` (CaC spectrogram) and outputs the frequency-branch spectrum and time-branch wave, batch dynamic. It asserts `model(mix) = iSTFT(spec) + wave` exactly, checks ONNX Runtime against PyTorch per stem, and writes reference vectors. `model.json` records each ONNX file's sha256 (verified before loading).
  - *Runtime (Rust):* `_spec`/`_ispec`, `apply_model` (segments, centred padding with real context, triangular overlap-add, random shifts) and bag weighting are ports of Demucs 4.1; tests match PyTorch (STFT > 100 dB SNR; forward and `apply_model` > 50 dB; real music 72–86 dB per stem). CPU runs a pool of sessions (6 × 8 threads ≈ 2.8× one 48-thread session); CUDA (ONNX Runtime's CUDA 13 build, libraries from NVIDIA's pip wheels in `~/.local/share/atmosify/cuda`) runs with TF32 off and a memory cap, and `auto` skips a GPU that's busy.
  - *Quality:* Draft = `htdemucs`, 1 pass; High = `htdemucs_ft`, 2 shifts; Max = `htdemucs_ft`, 5 shifts, 50 % overlap.
  - *Consistency:* masks over the stems **plus the raw residual** (mix − Σ stems) as an extra source, so the consistent stems don't absorb what the network left out. *Separation character* c blends `(1 − c)·raw + c·consistent`; the residual is always mix − Σ stems and stays at the front pair, so the decomposition is sum-preserving at any c.

**b) Spatial decomposition (STFT, no NN).** For each bin, using smoothed Φ_LL, Φ_RR, Φ_LR:
- Coherence φ separates **ambience** (A = Γ(φ)·X) from **direct** sound (D = X − A). Start with the Avendano–Jot mask; upgrade to least-squares PAE (Faller 2006; Merimaa–Goodwin–Jot 2007).
- The **pan index** ψ of D gives azimuth. Direct sound is re-panned across L/C/R(/wides), with **azimuth warping** for wrap-around.
- Center-panned content (ψ ≈ 0) and the low band naturally stay put. That *pins* vocals, bass and kick even without stems.
- Frame 2048–4096 samples, 75% overlap, √Hann. Transients bypass this stage.

**c) HPSS** (harmonic / percussive / residual; median filtering, Fitzgerald 2010 / Driedger).
- Percussive parts feed accents and punch, and skip the STFT upmixer.
- Harmonic parts give pads and sustain. The noisy residual behaves like ambience.

**d) Band split** (Linkwitz-Riley / STFT bands).
- **Lows (< ~120 Hz) never move.**
- The "air" band (> ~8–10 kHz) can lift partly to the heights.

**e) Later:** dry/reverb split, lead/backing vocals.

### 8.4 Example decomposition tree (Balanced, with stems)
```
mix ─┬─ [NN] vocals ─┬─ [PAE] vocals.direct    → object "Lead Vox" (front center, pinned)
     │               └─ [PAE] vocals.ambient   → front heights + surrounds
     ├─ [NN] drums ──┬─ [band] drums.low       → front bed (never moves)
     │               ├─ [HPSS] drums.cymbals   → front L/R + partial front heights
     │               └─ [PAE] drums.ambient    → surrounds + heights
     ├─ [NN] bass                              → front bed (pinned)
     ├─ [NN] other ──┬─ [PAE] other.direct     → front stage, azimuth-warped by 0.25
     │               └─ [PAE] other.ambient    → surrounds + heights
     └─ residual = mix − Σ stems               → front L/R (anchor)
```

### 8.5 Artifact management
- **Anchor / spill:** keep x% of each moved layer at its original position.
- **Frequency-limited moves:** only content above ~150–200 Hz moves.
- **Wiener consistency.**
- **Lossy-source adaptations.**
- **Solo-speaker audition** in the GUI. Horn tweeters will reveal what hides in the surrounds and heights.

---

## 9. Placement engine, presets and Character

### 9.1 Concept: one engine, many presets
- **No separate per-strategy code paths.** There is a single **parametric placement engine** with one parameter set (§12). Every "strategy" in the list is a **preset**: a named point in that parameter space.
- **Consequences:**
  - Every preset uses the same knobs, so you can start from *Stage* and nudge it toward *In the Band*.
  - "Things in between" are literally interpolations between presets.
  - A future one-slider mode is just a path through parameter space (§9.6).
- **Exceptions:**
  - **Classic Matrix** is a separate *reference engine* (Pro Logic II–style), kept for A/B comparison.
  - **Manual** is the engine with per-layer overrides.
- **Immersion 0% always equals the original stereo** (sum-preserving).

### 9.2 Character anchors (the three one-click presets)

Initial guesses, to be tuned by listening:

| Parameter | **Max Faithful** | **Balanced** (default) | **Max Wow** |
|---|---|---|---|
| Base character | Room-fill upmix | Stage, with light section dynamics | In the Band + full Director |
| Immersion | 20% | 50% | 100% |
| Azimuth warp | 0 | 0.25 | 1.0 |
| Front width | 60° | 75° | 110° |
| Center | Phantom | Subtle | Focused |
| Surround level | −6 dB | −3 dB | 0 dB |
| Height level | −9 dB | −4 dB | 0 dB |
| Height air | 10% | 30% | 60% |
| Ambience | 80% | 110% | 100% (v0.11: was 150%; no added reverb) |
| Ambience → heights share | 25% | 40% | 60% |
| Stem anchor | 100% (stems don't move) | 40% | 0 (v0.11: was 10%) |
| Stem spread | 0 | 0 | 100% (v0.11: drums in front, other instruments around) |
| Mirror | 0 | 15% (decorrelated) | 0 (v0.11: was 30% decorrelated) |
| Director depth | 0 | 40% | 100% |
| Motion | 0 | 15% | 70% |
| Accents | off | on (chorus lifts) | on (all triggers) |
| Separation character | Consistent | 50/50 | Clean |
| LFE | off | off | derived, −6 dB |
| Punch | 0 | 0 | +20% |

- In **Phase 1 (no stems)** the anchors still work. Azimuth warp, ambience, center and height-air all run on DSP-only layers, and center content stays pinned on its own.
- **Phase 2** stems make every anchor better: true pinning, cleaner moves, and stem-specific lifts.

### 9.3 Preset catalog (the "strategy list")

| Preset | Idea | Key parameter signature | Stems? | Sections? | Artifact risk |
|---|---|---|---|---|---|
| **Max Faithful** | Original image up front; ambience wraps gently | Immersion low, no warp, no motion | no | no | very low |
| **Balanced** ★ | Halfway: a clearly immersive stage, tasteful section dynamics | (anchor values above) | uses if present | uses if present | low–med |
| **Max Wow** | Inside the band, the mix evolves by section | Warp 1, Director 100%, motion high | yes | yes | high |
| Room Fill | Ambience-only upmix (≈ a better Dolby Surround upmixer) | Ambience high, warp 0, center subtle | no | no | very low |
| Stage | Band on a front stage *including front heights*; hall around and above | Warp ~0.1, cymbal lift, ambience to surrounds/heights | yes | no | low |
| In the Band | Instruments wrap around you (azimuth warp); vocals/bass/kick pinned front | Warp 1.0, anchor low | yes | no | high |
| Vocal Spotlight | Dry vocal in C; its reverb lifted overhead; instruments widened | Center discrete, vocal-reverb lift 100% | vocals | no | low–med |
| Mirror + Accents *(your idea)* | Front L/R mirrored to the surrounds; elements or moments lifted for accent | Mirror 100%, accents on | optional | optional | low–med |
| Dome | Diffuse overhead field, pads overhead, slow drift | Ambience→heights 80%, direct elevation 0.3 | optional | optional | low |
| Director | Section-aware dynamics on top of any base | Director depth 100% | yes | **yes** | med |
| Classic Matrix | PLII-style matrix (reference engine) | n/a | no | no | low |
| Manual | You place every layer in the room view | per-layer overrides | any | any | your call |

### 9.4 Mechanics behind the presets
- **Azimuth warp.** A direct component's original angle θ ∈ ±30° maps to ±(30° + warp × 140°). Past the side walls (±90°) the wrap is compressed into the rear corners (±135°), and nothing crosses ±180°. Left-right order is preserved: hard-panned parts wrap to the sides and rear corners and never meet behind the listener (fixed in v0.11), and center parts stay put. Lead vocal, kick, snare and bass are **pinned** when stems exist.
- **Stem spread** (v0.11). Without it, every moved stem wraps the same way, so a left-panned hi-hat and a left-panned synth land in the same place. As it rises, the drums narrow toward the front stage (a wide kit, ±front width/2), and the other instrument stems move out of that zone: their stage starts at ±front width/2 and runs to the rear corners. Their centre content rises toward the front heights, above the vocal and the kit in C.
- **Ambience distribution.** Ambience is split between surrounds and heights by *ambience→heights share*, decorrelated (*envelopment*) and delayed (*precedence*). Height feeds are high-passed (room profile).
- **Lifts.** Stem-specific sends to the heights: vocal reverb, cymbals, pads, "air" band. This is where front heights earn their keep.
- **Center modes.** Phantom (nothing to C), Subtle (a share of ψ≈0 bins), Focused, Discrete (the vocal stem goes fully to C).
- **Classic Matrix.** C = g·(L+R); S = BPF(100 Hz–7 kHz)·(L−R), delayed 10–20 ms → surrounds; optional S → heights.

### 9.5 Mirror + Accents and the Director

**Mirror modes:**

| Mode | Behavior |
|---|---|
| `identical` | An exact copy, as you asked for. ⚠️ Comb filtering off-center; the image pulls toward the nearest speakers |
| `haas` | Copy + 8–20 ms delay |
| `decorrelated` (default) | All-pass decorrelated above ~250 Hz |
| `ambience-only` | Mirror only the ambient component |

**Accents** are rules: *when* (section / event / stem activity / painted range) × *what* (layer) × *where* (position or motion) × *how* (move or copy, amount, fades in beats).
```toml
[[accent]]
when = { section = ["chorus"] }
layer = "vocals.ambient"
to = { position = "front_heights" }
mode = "copy"
amount = 0.7
fade_beats = 2

[[accent]]
when = { event = "crash" }
layer = "drums.cymbals"
to = { position = "heights" }
mode = "move"
amount = 0.5
release_beats = 1
```

**Director:** per-section **deltas**, scaled by *Director depth* (0 = static mix):

| Section | Δ Immersion | Δ Heights | Motion | Intent |
|---|---|---|---|---|
| Intro | +0.1 | ambience ↑ | slow drift | establish the space |
| Verse | −0.15 | −2 dB | none | intimate, vocal-focused |
| Pre-chorus | ramp to +0.15 | rising "lift" | lift | tension |
| Chorus | +0.3 | +3 dB | "bloom" on the downbeat | release |
| Bridge | +0.1 | 0 | a featured element orbits or flies over | contrast |
| Solo | +0.1 | +1 dB | soloist moves front-wide/up | spotlight |
| Breakdown | −0.1 | ambience ↑ | slow | air |
| Drop | +0.5 | +4 dB | hits → overhead | impact |
| Outro | dissolve | ambience ↑ | drift up/back | fade into the room |

**Musical rules:**
- Transitions crossfade over 1 bar (configurable) and land on the downbeat.
- Ignore sections shorter than 2 bars.
- Pinned layers never move.
- Motion is tempo-synced and slew-limited.
- Motion vocabulary: `static`, `drift`, `orbit`, `fly_over`, `lift`, `bloom`.

**As built (v0.12, `crates/engine/src/director.rs`, `presets/director.toml`):**
- **Rules are data.** Per label: knob deltas at 100 % depth, preferred motion kinds (the first enabled one wins) and an attack. The timeline can override any delta, the motion, or switch the Director off for one section.
- **Null-safe deltas.** Every delta is added to the knob and clamped to its range. `immersion` is scaled by the base Immersion up to 50 %, so Immersion 0 stays the original. Every other delta acts through paths that already scale with Immersion.
- **Table as tuned** (deltas at 100 %): intro +0.1 immersion, ambience → heights +20 %, drift; verse −0.15, −2 dB heights; pre-chorus / build +0.15, +1.5 / +2 dB, lift, ramp; chorus +0.3, +3 dB, bloom; bridge +0.1, fly-over (else orbit); solo +0.1, +1 dB, lift; breakdown −0.1, ambience ↑ 20 %, drift; drop +0.5, +4 dB, bloom, hit; outro +0.1, ambience ↑ 30 %, elevation +0.15, drift, ramp. **"Ambience ↑" moves ambience overhead; it never raises the ambience level** (v0.11 feedback).
- **Mechanism.** The static engine builds one scene per distinct section state (5 ms). Objects are matched by name. Between static states the renderer's block glide does the crossfade. Where motion runs, the blend is sampled every ⅛ beat, clamped to 40–120 ms (positions linear in the room, gains linear in amplitude).
- **Attacks.** *glide* over *Transition length*, ending on the section's first downbeat; *ramp* across the section; *hit* in 20 ms at the downbeat. Sections under 2 bars keep the state before them.
- **Motion** (8-bar periods, slew ≤ 2.5 room units/s, excursion × Motion × the section's Immersion):
  - drift ±25° with a slight rise, its own phase per stem;
  - orbit: the featured instrument swings ±min(180°, 300° × k);
  - fly-over: the featured instrument goes up over the top toward the back and returns;
  - lift: up to 80 % of the way to the heights and 30 % wider across the section;
  - bloom: 40 % wider and up on the downbeat, settling to 25 % over 1.5 bars.
- **Who moves.** Only direct sound, pads and air of unpinned stems with no position override. Never the low band, ambience, mirror, anchor spill, residual or LFE. The featured instrument is the most active instrument stem other than drums in that section; DSP-only, the outer slices.
- **Cost:** ~60k automation blocks at Max Wow on a 3:22 song add about 90 ms to a 430 ms render.

### 9.6 Path to a single Faithful ↔ Wow slider (Phase 4)
1. **Interpolation model.** `CharacterAnchors::at(t)` maps t ∈ [0, 1] to a full parameter set:
   - Continuous parameters interpolate piecewise between the anchors at t = 0, 0.5 and 1, each with its own curve (linear, dB-linear or eased).
   - Enums and booleans switch at thresholds (e.g. accents on above t = 0.3).
   - It's implemented from day one, so the slider can be prototyped at any time.
2. **Data collection while listening (local only):**
   - **Snapshots:** a 📌 button saves "I like this" along with the track, its genre tag, the parameter values, and *where on the slider you'd put it*.
   - **Knob journal:** a log of which knobs you actually touch, and how far from the preset.
3. **Fit.** After enough tracks, re-fit the anchor values and per-parameter curves from the snapshots (median per slider zone, with a monotonic smooth). Knobs you never touch become hidden defaults. The few you always touch (likely Height, Ambience, Loudness) stay in Simple mode next to the slider.
4. **Ship Simple mode** (one slider + 2–3 knobs). Advanced mode stays one click away.

---

## 10. Scene model

- **Coordinates:** ADM Cartesian (room-relative):
  - x ∈ [−1, 1] runs left → right
  - y ∈ [−1, 1] runs back → front
  - z ∈ [0, 1] runs ear level → ceiling
- **Bed:** at most 7.1.2 (Atmos-compatible).
- **Objects:** mono. Stereo layers become linked object pairs with a width parameter.
- **Automation:** blocks aligned to beats or frames, each with an interpolation length.
- **Object attributes:** position, size, gain, snap, zone exclusion, binaural render mode.
- **Layers vs objects:** objects reference layers with gains. Complementary gains on the same layer implement move vs copy and anchoring.
- **Budget:** ≤ 128 tracks for ADM export.

```rust
pub struct Scene { pub rate: u32, pub len: u64, pub bed: Option<Bed>, pub objects: Vec<AudioObject> }
pub struct AudioObject { pub name: String, pub source: LayerRef, pub blocks: Vec<ObjectBlock> }
pub struct ObjectBlock {
    pub start: u64, pub dur: u64,
    pub pos: Vec3,             // ADM Cartesian
    pub size: f32, pub gain_db: f32,
    pub interp: u64,           // samples to glide into this block
}
```

---

## 11. Rendering

- **Layout registry:** 2.0, 3.1, 5.1, 7.1, **5.1.2-RH** (your room, live), **5.1.2-FH** (your room, via Atmos bitstream), 5.1.2 (top-middle), 5.1.4, 7.1.2, 7.1.4, 9.1.4, 9.1.6, plus custom layouts. **Room profiles** add real speaker angles/elevations and per-speaker notes (high-pass, diffuse/bipole). There's one canonical channel order internally, with a remap per output (Appendix A).
- **Object panner:**
  - **Default: allocentric (cube-balance) panning**, as in the Cartesian path of ITU-R BS.2127, which matches Dolby semantics.
  - VBAP for custom or irregular positions (room profiles).
  - Size is done by decorrelated spread. Gains are power-normalized.
- **Bed → layout:** a channel maps directly if the speaker exists. Otherwise it's rendered as an object at its nominal position.
- **LFE and bass management:**
  - **Default: no LFE for music.** The V6A bass-manages the "Small" RP II speakers to the sub.
  - Optional derived LFE (60–120 Hz).
  - Heights are high-passed at 100–120 Hz.
- **Binaural:** virtual-speaker rendering through SOFA HRIRs (SADIE II / MIT KEMAR; check licenses) with partitioned convolution. Used to audition 5.1.4/7.1.4/9.1.6 on headphones.
- **Stereo output:** *Original (remastered)*, which is the identity render, or *Downmix of immersive*.
- **QC downmix:** ITU-style coefficients.
- **Validation:** compare against the EBU `ear` renderer on exported ADM (later).

### 11.1 Live output (path A) details

> **S1 outcome (2026-12-13).**
> - The V6A accepts only allocations inside the 7.1 it advertises. Anything else, including 0x2F front heights, becomes 2.0.
> - **7.1 (CA 0x13) in Straight plays the back pair on the surround-back terminals, which drive the rear-height 500SA IIs.**
> - So the live layout is **`5.1.2-RH`**, sent as `FL FR FC LFE RL RR RLC RRC`. Because 0x13 is an *advertised* allocation, PipeWire's stock 7.1 profile and mpv also play it correctly. Direct ALSA stays the default for bit-perfect, exclusive output.
> - The 0x2F/`TFL/TFR` machinery below is kept because it works on the Linux side. It will matter for AVRs that accept PCM heights.
> - **Keep the V6A in Straight for 5.1.2-RH.** In DSur or Neural:X it switches the amp pair to front presence, folds the backs into the surrounds and upmixes. That makes a fine *alternative* flavor ("5.1 + AVR-derived front heights"), but it isn't discrete.

Verified on this PC on 2026-12-13 (see §16.3 for the probes):

- **Device:** ALSA `hw:1,7`. Atmosify auto-detects it as the HDMI PCM whose ELD is valid and advertises 8-ch LPCM. It supports `S16_LE`/`S32_LE`, 2–8 ch, 32–192 kHz. We send **S32_LE** (24 significant bits on the wire) at the project rate (48 kHz default; 96 kHz allowed).
- **Why not PipeWire:**
  - PipeWire only applies channel maps the driver *lists*. With the V6A's 7.1 EDID that list stops at `FL FR LFE FC RL RR RLC RRC`.
  - In a probe, a PipeWire sink declared `… TFL TFR` but left the driver on its default 7.1 slot order. The PCM channels came out **scrambled**: center → back-surround, surrounds → center/LFE, heights → surrounds.
- **What Atmosify does instead** (`alsa` crate):
  1. Open the hw device directly (exclusive and bit-perfect, with no resampling or mixing).
  2. Set the hw params, prepare, then call `snd_pcm_set_chmap(FL FR FC LFE RL RR TFL TFR)`. The kernel maps that to CEA allocation **0x2F** (`FL FR LFE FC RL RR FLH FRH`) and puts it in the audio InfoFrame.
  3. Read the map back with `snd_pcm_get_chmap` and **refuse to play** if it doesn't match.
  - Feed: a realtime thread pulls from an `rtrb` ring. A ~40 ms buffer is plenty, because A/B switching crossfades inside the engine rather than by reopening the device.
- **Coexisting with PipeWire:**
  - PipeWire's active NVIDIA profile (`output:hdmi-stereo`) uses `hw:1,3`, the monitor, so `hw:1,7` is normally free.
  - If someone picks an `hdmi-*-extra1` profile in GNOME Settings, PipeWire holds `hw:1,7`. Atmosify then requests the card through the D-Bus device-reservation protocol (`org.freedesktop.ReserveDevice1.Audio1`) and releases it when stopped.
- **Keep the TV output enabled.** NVIDIA HDMI audio needs the HDMI-A-1 output driving a video mode, either extended or mirrored. Disabling that display, or deep DPMS off, can drop audio or invalidate the ELD. Before playing, Atmosify checks `monitor_present`/`eld_valid` and warns. *(Watch whether GNOME's screen blank interrupts long sessions; if it does, inhibit idle while playing.)*
- **Volume stays on the V6A.** Atmosify outputs at unity, and its only digital gain is the loudness-matched A/B trim and the true-peak limiter.
- **Exported files** play through `atmosify play file.flac`, the same output code with no rendering. That replaces the v0.2 idea of an "Atmosify 5.1.2" PipeWire sink, which can't work with this EDID.
- **Optional recipe for third-party players (unverified, low priority):**
  - As root, write `speakers 0x15f` to `/proc/asound/card1/eld#0.0`. That's 7.1 plus the FLH/FRH bit; the kernel's ELD proc file accepts this override. The driver then *lists* allocation 0x2F, so players that choose from the listed maps (mpv's ALSA output, PipeWire with `api.alsa.use-chmap = true`) can select 5.1.2-FH.
  - It resets whenever the ELD refreshes (AVR power cycle or hotplug), so it would need a udev rule.
  - Verify PipeWire 1.4.11's behavior before relying on it.
- **Fallback if the V6A ignores allocation 0x2F** (S1 fails):
  1. Live 5.1 / 7.1 in the meantime.
  2. Heights via path B: real Atmos decoded by the V6A, which feeds its presence speakers.
  3. A stopgap "Atmosify 5.1 + V6A Dolby Surround upmixer" mode, where the V6A derives heights from our 5.1 bed. Worth an A/B against B1/B2.
  4. **Relabel trick**, which uses only what run 1 proved works (CA 0x13):
     - Configure the V6A as **7.1** (Surround Back instead of Front Presence) and connect a 500SA II pair, front or rear, to the SB terminals.
     - Atmosify sends 7.1 with the *height* feeds in `RLC/RRC`. The V6A just routes, amplifies, bass-manages and applies YPAO; Atmosify's room profile knows where those speakers really are.
     - **Cost:** for movies and streaming the V6A treats them as ear-level backs, so you'd switch the config back and re-run YPAO. *Check the V6A's Power Amp Assign / SB terminal options in the manual first.*

---

## 12. Knobs (all exposed in v1 Advanced mode)

Defaults are the **Balanced** anchor. Each group can be collapsed in the GUI. Every knob shows a "modified" dot when it differs from the active preset.

**Spatial**

| Knob | Range | Default | Effect |
|---|---|---|---|
| **Immersion** | 0–100% | 50% | Master departure from the original stereo |
| Azimuth warp | 0–1 | 0.25 | How far the stereo stage wraps around you |
| Front width | 60°–120° | 75° | Spread of the front stage across L–C–R |
| Center | Phantom / Subtle / Focused / Discrete | Subtle | |
| Direct elevation | 0–0.5 | 0.05 | Lifts the front stage slightly toward the front heights |
| Surround level | −∞…+6 dB | −3 dB | |
| Height level | −∞…+6 dB | −4 dB | |
| Height air | 0–100% | 30% | Share of the > 8 kHz band sent to the heights |
| Ambience | 0–200% | 110% | Scales extracted (+ optional synthetic) ambience |
| Ambience → heights share | 0–100% | 40% | The rest goes to the surrounds |
| Envelopment | 0–100% | 50% | Decorrelation (lower default because the WDST surrounds are already diffuse) |
| Precedence delay | 0–30 ms | 12 ms | Keeps the front image anchored |

**Stems and separation**

| Knob | Range | Default |
|---|---|---|
| Use stems | on/off | on when available |
| Stem spread (v0.11: drums front, other instruments sides/rear) | 0–100% | 0 |
| Stem anchor | 0–100% | 40% |
| Pinned layers | list | lead vocal, bass, kick, snare |
| Lifts: vocal reverb / cymbals / pads → heights | 0–100% each | 40 / 30 / 30% |
| Separation quality | Draft / High / Max | High |
| Separation character | Clean ↔ Consistent | 50% |

**Mirror and accents**: Mirror amount (15%), Mirror mode (decorrelated), Accents (on, chorus lifts), default accent mode (copy).

**Sections and motion**: Director depth (40%), Motion (15%), Transition length (4 beats), enabled motion types.

**Tone and dynamics ("remaster")**: tilt ±3 dB, bass ±6, presence ±6, air ±6 (all 0); de-esser on extracted vocals (auto, on); Punch (0); Glue (0).

**Loudness and output**: target (Match source / −18 LUFS / −14 / custom), true-peak ceiling (−1 dBTP), LFE (off / derived), preserve dynamics (on).

**Per-layer advanced panel**: gain, mute/solo, 4-band EQ, HPF/LPF, compressor, de-esser, width, decorrelation, delay, reverb send, position (x,y,z), size, anchor %.

### 12.1 Processing order and mastering
1. **Layer DSP**, then
2. **Scene-bus remaster** (layout-independent, so every layout sounds the same), then
3. **Render**, then
4. **Per-render master:** BS.1770 trim to target → linked 4×-oversampled true-peak limiter (does nothing if gain alone meets the target) → TPDF dither when the output is ≤ 24-bit.

### 12.2 DSP building blocks
- COLA-checked STFT engine
- Biquads and Linkwitz-Riley crossovers
- All-pass and velvet-noise decorrelators (none below ~200 Hz)
- FDN reverb
- Compressor, limiter, transient shaper, de-esser
- Fractional delays, dither
- `ebur128` for loudness and true peak
- **Every node declares its latency, and the graph aligns all paths** (protects sum-preservation).

---

## 13. Export and quality settings

- **Layouts:** a checklist (2.0, 5.1, 7.1, 5.1.2-RH, 5.1.2-FH, 5.1.2, 5.1.4, 7.1.4, 9.1.6, binaural). Plus **Real Atmos (AWS)**: the `atmos` target, built in v0.10 (§13.3). The other deferred deliverables (ADM, IAMF) come in Phase 5.
- **Quality:** 48 kHz (default) / 96 / source; 24-bit (default) / 32-float / 16 (dithered); FLAC compression level.
- **Container rules** (automatic): FLAC for ≤ 8 channels; WAV/RF64 (or WavPack, *verify*) for > 8; an **MKV bundle** for several layouts in one file.
- **Naming:** `Artist - Title [5.1.2-RH].flac` (a standard 7.1 FLAC whose backs are the rear heights), `… [7.1.4].wav`, `… [Immersive].mka`. Tags and cover art are carried over.
- **Provenance sidecar:** `*.atmosify.json` (preset, parameters, model IDs, app version) so any render can be reproduced.
- **Quality presets:**
  - **Draft:** fast separation, STFT 2048.
  - **High:** fine-tuned models, 2 shifts.
  - **Audiophile:** ensemble, 5 shifts, 32-float masters.

### 13.3 Real Atmos via AWS MediaConvert (committed dependency)

Validated end-to-end on 2026-12-13 (the pink-noise channel-ID file in `out/atmos-check.mp4`). This is the real-Atmos deliverable; the app wraps the same steps.

- **Input (channel-based immersive):** N mono 48 kHz / 24-bit PCM WAVs, one per channel, in MediaConvert's fixed selector order for 9.1.6: `L R C LFE Ls Rs Lrs Rrs Lw Rw Ltf Rtf Ltm Rtm Ltr Rtr` (5.1.4 uses the first 6 + Ltf Rtf Ltr Rtr; unused channels silent). Grouped into one **audio selector group**.
- **Output:** `EAC3_ATMOS`, `CodingMode CODING_MODE_9_1_6` (or `_5_1_4`), 448–768 kbit/s, 48 kHz, `MeteringMode ITU_BS_1770_4`, DRC off, in an **MP4** container. ffprobe shows `profile=Dolby Digital Plus + Dolby Atmos`. Note the elementary stream is a **5.1 core + JOC objects**; the AVR reconstructs heights — ffprobe still reports `channels=6`, which is expected.
- **Playback:** download the `.mp4`, bitstream its E-AC-3 track over HDMI as IEC 61937 (`tools/dd-check.sh play file.mp4`). The V6A shows "Dolby Atmos" and renders the heights to the 500SA IIs. 5.1.2-FH on the V6A; all four heights on an A6A. **Confirmed on hardware 2026-12-13:** front-height objects hit the front heights; rear-height objects fold onto the front heights (the renderer adapts to the layout). So we can keep rendering a full 5.1.4 object feed and let the AVR fold — no per-AVR variant needed, and A6A-ready.
- **Which coding mode:** render the user's **5.1.4** object feed and encode `CODING_MODE_5_1_4` (10 channels, smaller/cheaper than 9.1.6, and the renderer still adapts down to 5.1.2 on the V6A). The channel-ID test used 9.1.6 only to exercise every selector slot.
- **AWS resources** (persist in the account for reuse): a private S3 bucket (`atmosify-atmos-*`) and an IAM role `atmosify-mediaconvert-role` whose inline policy is scoped to that one bucket. Endpoint is the regional `mediaconvert.<region>.amazonaws.com`.
- **App integration (built, v0.10):** `crates/engine/src/atmos.rs` drives the **AWS CLI** as a subprocess (D17). Credentials, profiles and SSO stay the CLI's business; nothing is embedded or logged.
  - **One-time setup:** `atmosify atmos setup` finds the `atmosify-atmos-*` bucket and the `atmosify-mediaconvert-role`. With `--create` it makes them: a private bucket with public access blocked and a 7-day expiry on `jobs/`, and a role whose inline policy covers that bucket only. It writes `~/.config/atmosify/atmos.toml` (names, region, bitrate, the price per minute used for estimates). `atmosify atmos status` checks credentials, bucket and role, counts leftovers, and prints the commands that revoke the setup.
  - **A job:** render the feed → 16 mono 24-bit WAVs in the selector order. `atmos` renders the room profile's `atmos_layout`: the speakers the AVR lights from a bitstream (living room: **5.1.2-FH**, wall heights → the Ltf/Rtf slots). A 5.1.4 feed would put overhead-rear content on Ltr/Rtr, which the V6A folds onto the front heights (S7), blurring front against back; set it to 5.1.4 with the A6A. `atmos-5.1.4`, `atmos-7.1.4` and `atmos-9.1.6` pick a fixed feed. Digitally silent slots, including LFE when it's off, point at one shared `silence.wav`. The coding mode is the smallest one whose bed covers the layout, so 5.1.2-RH/-FH files also encode as `5_1_4`.
  - **Upload and encode:** files go to `s3://…/jobs/<blake3 of the feed>/src/`; keys never carry the song's name. Then `create-job` and a poll on `get-job` (percent complete; cancel calls `cancel-job`). Download `jobs/<key>/out/atmos.mp4` → `… [Atmos 5.1.4].mp4`, and verify that ffprobe reports `Dolby Digital Plus + Dolby Atmos`. Delete the job's S3 objects (`keep_remote = true` keeps them, and an identical feed then reuses the output). The provenance sidecar gains an `atmos` block: coding mode, bitrate, job id, region, billed seconds and the estimate.
  - **Cost:** the estimate is shown and confirmed before anything is uploaded (CLI prompt or `--yes`; a GUI dialog). The default rate is $0.0097 per output minute (Professional tier, audio-only 0.39× + Dolby audio 0.42× of $0.012), with a 10 s minimum. That is an upper bound; the AWS bill is authoritative.
  - **`atmosify atmos encode FILE.wav`** encodes an existing multichannel export. Its layout comes from the sidecar, else from the channel count.
- **Loudness (D18):** MediaConvert normalizes Atmos outputs by **metadata**: the audio is untouched (the decoded core measured −6.8 LUFS in and out), and **dialnorm** is set from the measured BS.1770-4 loudness. Every Dolby decoder plays the stream so that dialnorm sits at −31 dBFS. A loud master is therefore only turned down (by 24 dB at −6.8 LUFS) and loses dynamics to the limiter for nothing. Atmos feeds master *Match source* to **−18 LUFS**, Dolby's music delivery level (dialnorm −18, true peak −7.9 dBTP on the test song, no limiting). An explicit −14 LUFS / Custom target is kept. Consequence for listening: Atmos plays much quieter than the live PCM path at the same AVR volume, so turn back down before switching.
- **Playback in the app (built, v0.10):** `crates/engine/src/bitstream.rs` is the native version of `tools/dd-check.sh play`. ffmpeg's `spdif` muxer packs the bursts. They go to the receiver's `hdmi:CARD=…,DEV=…` alias (found by the ELD name in the ALSA hints, else by device order), with channel status `AES0=0x06 AES1=0x82 AES3=<fs>`: E-AC-3 at 2 ch × 192 kHz, TrueHD as 8 ch × 192 kHz MAT/HBR, AC-3 at 48 kHz. 0.5 s of IEC 61937 stuffing goes first so the AVR locks before the first burst. `atmosify play x.mp4` and the GUI's ▶ AVR use it; the GUI closes its live player first, because both need the same PCM.
- **Privacy:** object keys and file names must not carry personal data; use generic names (`atmos-check`, track hashes), not the user's identity.

---

## 14. GUI

**Framework: `egui`/`eframe`** (fast to build, custom widgets, Wayland via wgpu) with `rfd` for portal file dialogs. Considered and rejected: iced, slint, gtk4-rs, Tauri.

### 14.1 v1: Advanced mode (everything exposed)
```
┌ Atmosify ───────────────────────────────────────────────────────────────────────────┐
│ [Open…] Song.flac · FLAC 44.1k/24 · 3:58 · ✓ lossless                [Project ▾] [⚙] │
├─────────────────────────────────────────────────────────────────────────────────────┤
│ Sections │Intro│ Verse 1     │ Chorus 1   │ Verse 2     │ Chorus 2  │Bridge│ Outro   │
│ Waveform ▁▂▃▅▆▇█▇▆▅▃▂▁▂▃▅▆▇█▇▆▅▃▂▁▂▃▅▆▇█▇▆▅▃▂▁▂▃▅▆▇█▇▆▅▃▂▁▂▃▅▆▇█▇▆▅▃▂▁            │
│ Beats    | | | | | | | | | | | | | | | | | | | | | | | | | | | | | | | | | | | |    │
│ Stems    vocals ░░▓▓▓▓▓▓░▓▓▓▓  drums ▓▓▓▓▓▓▓▓▓▓  bass …  other …                  │
├─────────────────────────────────────────────────────────────────────────────────────┤
│ Character: [Max Faithful] [● Balanced] [Max Wow]   Preset: [Balanced ▾]              │
│            ● 3 modified  [Reset] [Save as…] [📌 Snapshot]                            │
├───────────────────────────────────────┬──────────────────────────────┬──────────────┤
│ ▾ Spatial                             │ Room: Living room 5.1.2-RH ▾ │ Export       │
│   Immersion        ─────●───── 50%    │        RHL ·      · RHR      │ ☑ 5.1.2-RH   │
│   Azimuth warp     ──●──────── 0.25   │   L ·     C ·      · R       │   FLAC       │
│   Front width      ───●─────── 75°    │          ●vox                │ ☐ 7.1.4 WAV  │
│   Center           [Subtle ▾]         │   Ls ·  ●drums    · Rs       │ ☑ Stereo     │
│   Height • Air • Ambience • Share •   │       ○ ambience             │ ☑ Binaural   │
│   Envelopment • Precedence • Elev.    │  (top view | side view)      │ Quality      │
│ ▸ Stems & separation                  │  per-speaker meters + solo   │ [High ▾]     │
│ ▸ Mirror & accents                    │  ▮▮▮▮▮▮▮▮                    │ [Render]     │
│ ▸ Sections & motion (Director)        │                              │              │
│ ▸ Tone & dynamics (remaster)          │                              │              │
│ ▸ Loudness & output                   │                              │              │
│ ▸ Per-layer                           │                              │              │
├───────────────────────────────────────┴──────────────────────────────┴──────────────┤
│ ▶ ❚❚ 1:12 / 3:58  [A Original | B Immersive] (loudness-matched)  Out: HDMI 5.1.2-RH ▾│
└─────────────────────────────────────────────────────────────────────────────────────┘
```

**Key interactions:**
- Drag-and-drop to open a file.
- Progress shown per stage, with cancel.
- **Instant, loudness-matched A/B.**
- Per-speaker solo/mute.
- Preview loop.
- Clicking a section on the timeline edits that section's overrides.
- Output selector: HDMI 5.1.2-RH, headphones (binaural) or stereo (later: HDMI Atmos bitstream via S6).
- Knob changes re-render the region around the playhead within about 200 ms.
- Keyboard: `Space` play/pause, `A`/`B` switch, `S` solo the hovered speaker, `P` snapshot.

### 14.2 Simple mode (v0.13, the default)
```
┌ Atmosify │ Atmosify folder [📁 ~/Music/atmosify] ───────────────────────── [▶ Player] [Advanced ▸] ┐
│  Bad Computer - Can't Heal You                                               [Change song…]   │
│  MP3 44.1k 320 kb/s · 3:22  ⚠ lossy source   ✓ stems: drums · bass · other · vocals · 128 BPM │
│  │ Verse      │Pre│ Chorus      │ Breakdown  │Pre│ Chorus       │                               │
│  ▁▂▃▅▆▇█▇▆▅▃▂▁▂▃▅▆▇█▇▆▅▃▂▁▂▃▅▆▇█▇▆▅▃▂▁▂▃▅▆▇█▇▆▅▃▂▁   (click: seek)                           │
│  ▶ 1:10 / 3:22  [Original] [Atmosified]                         preview on [HDMI 5.1.2-RH ▾]  │
├──────────────────────────────────────────────────────────────────────────────────────────────┤
│  How immersive?                                                                   Max Wow     │
│  Faithful ├────────────────────────────────────────────────────────────●┤ Wow                 │
│  Inside the band: drums in front, the other instruments around you, …                        │
│  Immersion 100% · heights +0 dB · … · motion 70% · stems High                                 │
├──────────────────────────────────────────────────────────────────────────────────────────────┤
│  Make [● Dolby Atmos (AWS)] [5.1.2-RH lossless] [Both]   ≈ $0.03 · saves to ~/Music/atmosify  │
│                              [ ✦ Atmosify  ≈ $0.03 ]                                          │
│                  ✓ Bad Computer - Can't Heal You [Atmos 5.1.2-FH].mp4 · Ready in the Player   │
└ ● Receiver S90H on hw:1,7 · ● AWS Atmos ready · preview 5.1.2-RH −7.8 LUFS ───────────────────┘
```
- **One slider:** `CharacterAnchors::at(t)` sets every knob; it snaps to Max Faithful, Balanced and Max Wow (at an anchor the preset *is* that anchor, so Advanced shows it unmodified). The position persists; first run starts at Max Wow, the in-room favourite so far.
- **Advanced is the same app state.** Anything changed there (knobs, per-layer, structure, accents) shows as *Custom (Advanced)*, with *Back to the slider*.
- **Atmosify** renders the choice into the **Atmosify folder** (24-bit FLAC for PCM). It is one setting for both modes (`~/Music/atmosify` by default; Advanced's export *Folder…* changes the same one, and only a loaded project's own folder overrides it), and it's the folder the Player watches. If the stems are still separating it waits for them (it used to render DSP-only; Advanced's Render waits too). The AWS cost estimate sits on the button; the confirmation dialog can be told not to ask again.
- The live preview is the Advanced engine (same render, A/B, outputs). The fitted Simple mode of §9.6 (slider + the 2–3 knobs the journal shows you touch) replaces the hand-tuned anchors when the snapshots are in.

### 14.3 Later: couch mode
The PC → V6A → S90H chain makes the TV a display. A large-type, remote/gamepad-friendly view could control playback from the sofa (the Player of §14.4 is the natural base).

### 14.4 Atmosify Player (v0.13)
A second, small app (`atmosify-player [folder]`, also *▶ Player* in Simple mode) that plays what Atmosify made. Its folder is configurable too and also defaults to `~/Music/atmosify` (▶ Player opens it on the GUI's folder): a render appears in it the moment it finishes.
```
┌ Atmosify Player │ [📁 ~/Music/atmosify] watching · 2 songs · 1 new ─ Output [AVR (auto) · S90H on hw:1,7 ▾] ⟳ ┐
│ ▶ Bad Computer - Can't Heal You  NEW                         [Atmos 5.1.2-FH] [5.1.2-RH] [Stereo]      │
│   Max Wow · 3:22 · just now                                                                            │
│   Bad Computer - New Dawn                                                         [Atmos 5.1.2-FH]      │
├────────────────────────────────────────────────────────────────────────────────────────────────────────┤
│ ⏮ (▶) ⏭ 🔀  1:12 ━━━━━━●━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━ 3:22                                            │
│ Bad Computer - Can't Heal You · Atmos 5.1.2-FH                              ☑ Match levels  ☑ Continue │
│ eac3 (Dolby Digital Plus + Dolby Atmos) · hdmi:CARD=NVidia,DEV=1 … · expect “Dolby Atmos” on the AVR   │
└────────────────────────────────────────────────────────────────────────────────────────────────────────┘
```
- **Library** (`engine::library`): a render is its provenance sidecar plus the media file next to it. Export writes the sidecar last, so a sidecar means *finished*: no partial files are ever listed. The folder (recursively, hidden folders skipped) is polled every second; directories whose mtime hasn't changed aren't re-read, so a poll is one `stat` per directory. Renders of the same input (`input_hash`) group into one song; versions sort Atmos → multichannel → stereo → binaural. New renders get a *NEW* badge, a toast, and the selection (nothing plays by itself).
- **Output** (device list: the receiver found by its ELD, each connected HDMI PCM, the system default):
  - Dolby (`.mp4` DD+JOC, AC-3, TrueHD) on HDMI → IEC 61937 bitstream; the AVR decodes and renders it. Pause stops the stream; resume and seek restart ffmpeg at the position (`-ss`, then codec-frame copy into the `spdif` muxer; verified exact).
  - PCM on HDMI → the sidecar's layout (5.1.2-RH: a standard 7.1 file) with its channel map, exclusive, as the live path (§11.1).
  - Anything on the system default → ffmpeg's stereo downmix (an Atmos file plays its 5.1 bed).
- **Shuffle** (`player/shuffle.rs`, off by default, remembered): ⏮, ⏭ and *Continue* follow a random round, each song once. It starts from the playing song, keeps a history for ⏮, and puts new renders at random among those to come. A song picked from the list isn't repeated later in the round. *Continue* stops at the round's end, as it does at the end of the list; ⏭ starts a new round.
- **Playlists** (`engine::playlists`, `player/playlists.rs`): named lists of songs in the order they were added, each song once, in `playlists.json` in the library folder (the scan only reads sidecars, so it ignores the file). Songs are stored by library key (`input_hash`) plus their title, so a playlist survives re-renders; a song whose renders are gone is listed as missing until removed or rendered again. The GUI and the standalone Player can both edit: each edit re-reads the file and replaces it atomically, and the scanner's poll picks up the other's edits. A file that can't be read is reported and never overwritten. ⏮, ⏭, shuffle and *Continue* follow the list the playing song was started from, whatever is on screen; a song removed while it plays is followed by the one that came after it, and deleting the playlist carries on in all songs.
- **Levels:** the AVR plays an Atmos file at its dialnorm. MediaConvert sets that from the measured loudness, so the file comes out near −31 LUFS whatever its master, about 20 dB below a −9 LUFS PCM render at the same volume. *Match levels* (default on) turns PCM down to −31 LUFS (attenuation only; bitstreams can't be touched and are already there). Off, PCM is bit-perfect, and a version more than 10 dB louder than the last one asks first.
- **Cast (v0.14, D23):** Google Cast devices on the network are outputs too (*Cast* in the Output menu; ⟳ searches again). The Player sends the render **as it is**: the device fetches the file from the Player's media server and decodes it itself, or (a TV on eARC with its audio output set to *Pass-through/Auto*) hands the DD+JOC stream to the AVR, which then shows "Dolby Atmos" (verified on the S90H → V6A, 2026-12-21). So Atmos is the preferred version on Cast, as on HDMI. Nothing is downmixed or transcoded: a destination that can only take stereo (the Yamahas' network inputs) is not offered.
  - **Discovery:** `avahi-browse` for `_googlecast._tcp` (the system mDNS daemon, a subprocess like ffmpeg). A chosen device is remembered by its Cast id and found again if its address changes.
  - **Serving:** one HTTP server per Player process, on all interfaces, on `ATMOSIFY_CAST_PORT` or a free port (Fedora Workstation's firewall zone allows 1025–65535). It serves only the files being cast, each under a random 128-bit token (`/m/<token>.mp4`), only while it plays; GET/HEAD with byte ranges and CORS headers. The URL carries the local address that routes to the device.
  - **Control:** Cast v2 over TLS to port 8009 (the device's certificate is self-signed and isn't verified; the optional device-auth challenge is skipped). The Default Media Receiver (`CC1AD845`) is launched and LOADs the URL; play, pause, seek and the device's volume are commands; the media status gives the position (interpolated between statuses) and the end (*Continue* plays the next song by LOADing it into the same receiver app). Stopped on the device (remote, another phone casting): the Player pauses and resumes by casting again from where it was. Switching away, or closing the Player, stops the media and quits the receiver app.
  - **Levels:** a Dolby decoder (TV or AVR) plays the Atmos file at its dialnorm, as the bitstream path does. *Match levels* is off for Cast (the file is untouched); a PCM version > 10 dB louder than the last thing heard still asks first.
- **Handoff (D22):** the GUI's live preview and the Player both need the receiver's exclusive PCM. Pressing play in one while the other holds it leaves a request in `$XDG_RUNTIME_DIR`; the holder's watcher thread pauses and lets go within ~0.4 s (it works while that window is minimised), and the asker retries for 3 s. Something else holding the device (PipeWire) gets the usual busy error.

---

## 15. Architecture and tech stack

### 15.1 Workspace
Start with five crates and split later along module boundaries.
```
atmosify/
├── Cargo.toml                 # workspace, edition 2024 (rustc 1.100 ✓)
├── DESIGN.md
├── crates/
│   ├── core/       # types: Layout, RoomProfile, Scene, Analysis, Project, ParamSchema, Presets
│   ├── dsp/        # STFT, PAE, HPSS, filters, decorrelators, dynamics, reverb, loudness
│   ├── engine/     # io (ffmpeg, WAV/BW64), separate (ort), analysis, placement,
│   │               # render, playback (ALSA hw + chmap), jobs/cache/QC/journal
│   ├── cli/        # `atmosify` binary
│   └── gui/        # `atmosify-gui` binary (eframe)
├── presets/        # *.toml (anchors + catalog)
├── rooms/          # room profiles (*.toml), e.g. living-room-v6a.toml
├── models/         # manifest.toml (no weights)
├── config/         # optional ELD-override udev recipe for third-party players (§11.1)
└── tools/          # validation scripts, listening-test helpers (s1-speaker-check.sh)
```

### 15.2 Core types (sketch)
```rust
/// Every knob: id, group, label, unit, range, default, kind (continuous/enum/bool),
/// interpolation rule, and an `advanced` flag (used later by Simple mode).
pub struct ParamSchema { pub params: Vec<ParamDef> }

/// The single parametric placement engine. Presets are points in its parameter space.
pub struct PlacementEngine;
impl PlacementEngine {
    pub fn schema() -> ParamSchema;
    pub fn build_scene(ctx: &SceneCtx, p: &ParamValues) -> Result<Scene>;
}

pub struct Preset { pub id: String, pub name: String, pub values: ParamValues } // sparse, over Balanced
pub struct CharacterAnchors { pub faithful: ParamValues, pub balanced: ParamValues, pub wow: ParamValues }
impl CharacterAnchors { pub fn at(&self, t: f32) -> ParamValues { /* piecewise; enums step */ } }

pub trait ReferenceEngine { fn build_scene(&self, ctx: &SceneCtx) -> Result<Scene>; } // Classic Matrix

pub trait Separator: Send + Sync {
    fn id(&self) -> &str;
    fn stems(&self) -> &[StemKind];
    fn native_rate(&self) -> u32;
    fn separate(&self, mix: &AudioBuf, p: &Progress) -> Result<StemSet>;
}
pub trait Renderer { fn render(&self, scene: &Scene, layout: &Layout, room: &RoomProfile, out: &mut dyn BlockSink) -> Result<()>; }
```

### 15.3 Dependencies (check versions at build time)

| Need | Crate / tool |
|---|---|
| GUI | `eframe`/`egui`, `egui_plot`, `rfd` |
| Playback | `alsa` (alsa-rs: direct hw PCM + `set_chmap`), `rtrb`, `zbus` (D-Bus device reservation). *Not* `cpal` or `pipewire`: neither can set the TFL/TFR map here |
| Decode / mux | `ffmpeg`/`ffprobe` subprocess |
| DSP | `realfft`/`rustfft`, `rubato`, `ebur128` |
| ML | `ort` 2.0-rc.15 (ONNX Runtime 1.31, CUDA 13 build) + CUDA EP (Blackwell needs CUDA ≥ 12.8 builds); `sha2` for model integrity |
| Files | `hound` + a custom BW64/RF64 writer (`quick-xml` for ADM later) |
| HRTF | `sofar` (*check maturity*) |
| Infra | `serde`, `toml`, `serde_json`, `rayon`, `crossbeam-channel`, `tracing`, `anyhow`/`thiserror`, `blake3`, `clap`, `directories` |

### 15.4 Runtime model
- **Offline, block-streamed processing** (~1 s blocks).
- **Threads:**
  - UI thread
  - rayon worker pool (progress + cancellation)
  - ALSA realtime audio thread (`hw:1,7`, SCHED_FIFO via rtkit if available) fed through a ring buffer by a streamer thread that reads the render cache
- **Knob edits:** debounced, then the playhead region is re-rendered first, then the full song, then buffers are swapped.
- **Determinism:** fixed seeds, so outputs are bit-identical except for NN inference (which is cached).

### 15.5 Cache, project, journal
```
~/.cache/atmosify/<input-blake3>/{decoded.f32.wav, stems/<model>/…, analysis/…, layers/…, renders/…}
~/.local/share/atmosify/{models/, journal.jsonl, snapshots/}
```
- **Project file** `Song.atmosify.toml`: input + hash, edited analysis, preset + parameter edits, section overrides, accents, export targets.
- **Journal** (local only): knob changes and snapshots. Raw material for Simple mode.

### 15.6 CLI
```sh
atmosify analyze song.flac
atmosify render song.flac --preset balanced --set immersion=0.6 --layouts 5.1.2-fh,7.1.4,binaural --out ./out
atmosify play song.flac --preset max-wow --device hdmi            # live render to the room profile
atmosify testgen --layout 5.1.2-fh --kind channel-id              # speaker test files
atmosify qc out/
```

---

## 16. QC and evaluation

### 16.1 Objective metrics (in every QC report)

| Metric | Target / use |
|---|---|
| **Downmix null** at Immersion 0 | ≤ −90 dB (CI test) |
| Loudness per render (BS.1770, LRA) | Layouts within ±0.5 LU of each other and of the target |
| True peak | ≤ ceiling |
| Inter-channel correlation | Flag combing (ρ > 0.95 above 1 kHz, front/rear) and phasiness (ρ < −0.3) |
| Energy map | % per speaker group per section |
| Stem cross-correlation | A proxy for separation bleed |
| NaN / clipping / DC | zero |

### 16.2 Test signals (`atmosify testgen`)
- Channel ID: sequential pink noise, 2 s, −20 dBFS.
- Phantom pairs.
- Polarity pulses.
- LFE/bass-management sweep.
- Alignment clicks.
- **Object fly-around:** ear level → front heights → back.

### 16.3 Spike S1 procedure (the critical one)

**Linux half: done 2026-12-13.**

| Step | Result |
|---|---|
| HDMI-A-1 → V6A | ✅ Connected. ALSA `hw:1,7` "HDMI 1 [S90H]". The TV's EDID name is passed through, with the V6A's audio block |
| ELD / EDID | LPCM 8 ch, 32–192 kHz, 16/20/24-bit; AC-3, DTS, DSD, DD+, TrueHD, DTS-HD. Speaker allocation `0x5f` = **7.1 with no height bit**. The HDA ELD can only hold 7 speaker bits anyway |
| Channel maps the driver *lists* | 20 maps, all inside 7.1. The 8-ch one is `FL FR LFE FC RL RR RLC RRC` |
| Manual `set_chmap FL,FR,FC,LFE,RL,RR,TFL,TFR` (digital silence) | ✅ **Accepted**. Read back as `3,4,7,8,5,6,22,23` (`TFL`/`TFR`). Per kernel `hdmi_chmap.c` that resolves to CEA **CA 0x2F** = `FL FR LFE FC RL RR FLH FRH` |
| Same with ALSA's `FLH,FRH` names | ⚠️ Also "accepted", but those names aren't in the kernel's HDMI map table, so the allocation falls back to 6-ch and **the heights are dropped**. (The v0.2 command was wrong.) |
| PipeWire sink with `… TFL TFR` (digital silence) | ❌ The driver stayed on its default 7.1 order, so the output was scrambled. PipeWire only applies *listed* maps |
| hw formats | S16_LE / S32_LE, 2–8 ch, 32–192 kHz |

**V6A half, run 1 (2026-12-13).** The V6A showed `PCM / DSur`, so the Dolby Surround upmixer was on, not Straight.

| Set | What played |
|---|---|
| `512` (CA 0x2F, front heights) | ❌ **Only FL and FR played** (plus sub, and faint heights/others). Center onward: silence. The V6A seems to **reject CA 0x2F and treat the stream as 2.0**. The extras came from DSur upmixing that stereo |
| `71` (CA 0x13, 7.1) | ✅ Every channel was correct. RLC/RRC (surround-backs) folded into the surrounds, as expected with no SB speakers in a 5.1.2 config |

**Run 2 (Straight, `sweep`):** the display showed `PCM` for every set, and **nothing played at all**, Center included, for 0x2F, 0x1F (FLC/FRC), 0x23 (TC), 0x21 (FCH) and 0x31 (FLW/FRW). The sweep only plays Center and the extra channels, never FL/FR, so this matches run 1: **the V6A treats any allocation outside its advertised speaker set (`0x5f` = 7.1) as 2.0.** Even 0x1F, a CEA-861-D allocation, is rejected. 

**Run 3, control (Straight, `sweep 71`):** ✅ Center played. **RLC/RRC came out of the *rear-height* 500SA IIs**, which are wired to the surround-back terminals. So in Straight, the V6A switches its spare amp pair to surround-back for 7.1 PCM. In run 1, DSur had switched it to front presence and folded the backs into the surrounds.

**Conclusion:**
- Discrete PCM **front** heights are **impossible on the RX-V6A**.
- Discrete **rear** heights work today as 7.1 PCM in Straight (`5.1.2-RH`), with no reconfiguration. This is the relabel trick, except the wiring was already in place.
- Front heights need a real Atmos bitstream (S6 / path B) or the V6A's own upmixers.
- **S1 closed.**

Run-2 command, for reference: `tools/s1-speaker-check.sh sweep`. It tries 0x2F again plus every other allocation that could reach a height: 0x1F FLC/FRC, 0x23 TC, 0x21 FCH and 0x31 FLW/FRW. Each set plays Center first; a silent Center means the V6A rejected that allocation.

**V6A half: listen.** Set the V6A to its PC input in **Straight** mode with the volume low (around −40 dB), then:
1. `tools/s1-speaker-check.sh 512`. This plays one continuous stream through `aplay -m` (which sets the channel map; checked against the driver's readback): 10 s of silence so the V6A locks on, then −30 dBFS pink noise for 5 s per channel with 1 s gaps, in the order `FL FR FC LFE RL RR TFL TFR`. The heights play at 0:46 and 0:52. Note which speaker each one comes out of, and what the V6A's **signal info** shows for the input format and channel count.
2. `tools/s1-speaker-check.sh 71`. This is a control: `RLC/RRC` back-surrounds on a 5.1.2 config should fold into the surrounds. If the `512` pass's last two channels sound *identical* to this, the V6A is ignoring the allocation.
3. **Pass:** channels 7–8 come only from the 500SA IIs. → Phase 1 live output is locked in (D8).
   **Fail:** see the fallbacks in §11.1. Also try the V6A in a non-Straight decode mode, and with Front Presence temporarily set to *Overhead*, to rule out a layout quirk.
4. Afterward (optional): the third-party-player ELD-override recipe (§11.1).

### 16.4 Listening protocol
- **Reference set:** ~12 tracks spanning genres and production styles, including a loudness-war master, an old recording and a lossy file.
- **Blind, loudness-matched comparisons:** original vs **B1** (V6A Dolby Surround) vs **B2** (Neural:X) vs Max Faithful / Balanced / Max Wow.
- Solo every speaker once per track (horn tweeters are unforgiving).
- **Take snapshots** (📌) along the way. They feed Simple mode.
- **Separation regression:** a MUSDB18-HQ subset.

---

## 17. Roadmap

**Phase 0: Spikes (now)**

| Spike | Question | Priority |
|---|---|---|
| **S1** | 8-ch LPCM → V6A heights | ✅ **done 2026-12-13**. 0x2F is rejected (→ 2.0); 7.1 in Straight → rear heights. Live layout = `5.1.2-RH` |
| **S7** | **DD+ Atmos via AWS MediaConvert** → IEC 61937 passthrough → V6A renders front heights | ✅ **confirmed on hardware 2026-12-13**. V6A displayed **DD+/Atmos**; Top Front objects played from the front-height 500SA IIs; Top Rear objects correctly **folded onto the front heights** (object render adapts to the 5.1.2 layout — same file lights all 4 heights on an A6A unchanged). Full stereo→Atmos→heights chain works. **Committed dependency** (§13.3) |
| **S6** | **TrueHD+Atmos, free route**: does the V6A enforce the Evolution-frame HMAC? | **active (v0.6)**. T0 ✅ Linux side; T0–T2 below; needs a TrueHD Atmos track you own |
| S4 | HTDemucs/RoFormer via `ort` + CUDA on the 5090: speed and quality | ✅ **HTDemucs done on the CPU (v0.9)**: matches PyTorch; Draft 15×, High 2.1× real time on 48 threads. CUDA path built, benchmark pending (GPU held by another app). RoFormer not started |
| S3 | AWS MediaConvert DD+JOC → AVR renders Atmos | ✅ superseded by S7 (hardware) and the v0.10 app integration (§13.3) |
| S2 | What does the S90H's USB player send over eARC? | deferred (the PC is the source) |
| S5 | IAMF on the S90H | deferred |

**S6 steps (free route):**
- **T0 TrueHD passthrough:** `tools/dd-check.sh thd51` is a lossless TrueHD 5.1 channel check (ffmpeg's experimental encoder; decode-verified bit-exact per channel), bitstreamed as IEC 61937-9 MAT in HBR (8 ch × 192 kHz, `AES3=0x09`). The Linux side is verified. Expect "Dolby TrueHD" on the V6A.
- **T1 genuine Atmos:** `tools/dd-check.sh play <your TrueHD Atmos .mkv/.thd>`. Expect "Dolby Atmos" and sound on the front heights. Inspect it with `truehdd info` (Evolution frames, protection word length, OAMD).
- **T2 enforcement question (decides whether a free writer is even possible):** our own encoder can only ever emit *unsigned* Evolution-frame protection — the public/default form an open encoder produces (cf. raress's `PublicCrcProtector`), because the HMAC key is Dolby's and we will not obtain, forge or reuse it. The open question is simply **whether the V6A plays a stream whose Evolution-frame protection is unsigned or absent.** truehdd confirms "absent protection" is a legitimate, spec-valid stream state. We answer this by building a minimal OAMD+Evolution test stream *ourselves* (T3), not by altering anyone's signed stream.
  - If the V6A renders Atmos from an unsigned stream → a free writer is viable. Big build (16-ch MLP substream + OAMD + Evolution framing); its own phase.
  - If it falls back to plain TrueHD → enforcement is on → **stop.** No keys, no forging, no replaying signed frames. Real Atmos then means AWS (S7, cents per song) or staying with `5.1.2-RH`.
  - Re-check on the A6A when it arrives; enforcement can differ by decoder generation.
- **T3 minimal own-stream probe (only if T1 shows the V6A does Atmos via passthrough at all):** encode a short 5.1 (or 7.1) TrueHD core with ffmpeg, attach a hand-built OAMD + Evolution frame carrying one or two moving objects, unsigned. This is the smallest version of the real encoder and directly answers T2. Scoped as a research task, not Phase 1.

**S7 steps:**
1. `tools/dd-check.sh ddp51`: plain DD+ 5.1 channel check, encoded by ffmpeg and bitstreamed (IEC 61937, 192 kHz, non-audio; verified on the Linux side). Expect "Dolby Digital Plus" and the 6 channels in order.
2. `tools/dd-check.sh atmos-src DIR` writes 16 mono 48 kHz/24-bit WAVs in MediaConvert's 9.1.6 selector order (`L R C LFE Ls Rs Lrs Rrs Lw Rw Ltf Rtf Ltm Rtm Ltr Rtr`). The test sequence is the 5.1.4 speakers (10 s lead, 5 s each, 1 s gaps). It also writes `schedule.tsv` and `job.json.tmpl` (DD+JOC, 768 kbit/s, coding mode 9.1.6, DRC off).
3. AWS: a private S3 bucket and a MediaConvert IAM role scoped to it, then upload, run one job, download the `.mp4`. *(Needs your approval: it uses your account. Billed per output minute; ~70 s of audio should cost cents.)*
4. `tools/dd-check.sh play atmos-check.mp4 --labels DIR/schedule.tsv`. Expect "Dolby Atmos" on the V6A. Ltf/Rtf → front-height 500SA IIs. Ltr/Rtr → the V6A's 5.1.2 renderer folds them toward surrounds + front heights. This becomes the reference for path B.

**S6 stages** (kept for the record; each gives a go/no-go; the AVR's display and ears are the oracle, with truehdd and ffmpeg as decoders):
- **R0 Passthrough:** play a *real* TrueHD+Atmos track from Linux to the V6A (IEC 61937 HBR over ALSA). Confirm "Dolby Atmos" on the V6A and sound on the front heights. Needs one sample you own, such as a Blu-ray rip in MKV or a Dolby demo trailer.
- **R1 Round-trip:** parse that stream and re-serialize it bit-exactly with our writer (all headers, checksums and parity recomputed). The V6A still plays it → the framing is right.
- **R2 Edit metadata:** move objects in the real stream. You hear them move → the object metadata (OAMD) is understood.
- **R3 Own audio:** replace the audio with Atmosify's bed + objects, MLP-coded losslessly. The 18 Mbit/s TrueHD ceiling means real compression is needed for ~10–16 elements.
- **R4 Integrate:** offline export (`.mkv`/`.thd`), then live playback via passthrough.
- **Stop rule:** if R1 or R2 stalls for long, fall back to AWS DD+JOC (path B) for front-height auditions.
- **Scope:** personal use. Don't distribute the writer or use Dolby trademarks (§18).

**Phase 1: Live MVP, DSP-only**
- Ingest + source QA.
- Placement engine with the DSP-only layers (PAE, pan-index/azimuth warp, HPSS, bands).
- **All three Character anchors** + the Room Fill and Classic Matrix presets.
- Room profiles; renderer (all layouts) + binaural.
- **Live 5.1.2-RH playback** (7.1 PCM); FLAC/WAV/MKV export; QC basics.
- **Advanced-mode GUI** (every knob, presets, A/B, speaker solo); CLI.
- *Exit:* 10 reference tracks auditioned in the room; null test in CI; Balanced already beats B1 on some of them.

**Phase 2: Stems** — ✅ **built (v0.9)**; listening in the room and the GPU benchmark pending
- Separation backends, model registry, cache, Wiener consistency. ✅ (HTDemucs v4 via ONNX Runtime; §8.3a)
- Pinning and anchoring, stem lifts. ✅ (+ de-esser on vocal sends, instruments-only Mirror)
- Presets: Stage, In the Band, Vocal Spotlight, Dome, Mirror + element accents. ✅ (element accents: stem activity and cymbal crashes, `presets/accents.toml`)
- Per-layer panel, room view, snapshots + journal. ✅ (gain, mute/solo, size, decorrelation, delay, HPF/LPF, anchor, position/width; 4-band EQ, compressor and reverb send not yet)

**Phase 3: Structure-aware** — ✅ **built (v0.12)**; labels and motion need the in-room listen
- Beats/bars/sections, events, timeline editor. ✅ (DSP baseline §7.6; drag/relabel/split/merge/delete, per-section Director overrides)
- Director depth, motion vocabulary, section-triggered accents. ✅ (`presets/director.toml`; chorus lift moves, drop accent added)
- External analysis JSON import. ✅ (All-In-One, SongFormer-style, Audacity labels, own JSON; `render --analysis`)
- Not yet: neural beat/structure models in-process (only via import, D20); painted-range accents; meters other than 4/4.

**Phase 4: Simplify** — Simple mode ✅ **shipped as the default (v0.13)** on the hand-tuned anchors
- Fit the anchors and curves from snapshots and the journal (§9.6).
- Ship Simple mode (slider + 2–3 knobs). Advanced mode stays. ✅ slider-only (§14.2); the 2–3 knobs wait for the journal.

**Phase 5: Deliverables** *(moves ahead of Phases 3–4 if you buy the A6A)*
- AWS DD+JOC helper: ✅ **channel-based 5.1.4 / 7.1.4 / 9.1.6 built (v0.10)**, ahead of Phases 3–4. Still to come: object-based input (ADM) for MediaConvert.
- ADM BWF writer + render-at-playback. The Atmosify Player for finished renders: ✅ **built (v0.13, §14.4)**.
- IAMF.

**Phase 6: Go wild** (§19).

---

## 18. Risks and mitigations

| Risk | Likelihood / impact | Mitigation |
|---|---|---|
| S6 writer never gets accepted by the V6A (Dolby decoders mute silently on errors) | Medium-high / medium | Staged R0–R4 with a real stream as ground truth; truehdd/ffmpeg as decoders; AWS DD+JOC fallback. Front heights are a bonus, since 5.1.2-RH already works |
| S6 legal exposure | Low (personal use) / medium | Reverse-engineering for interoperability with your own hardware; no DRM involved. Atmos is patent-encumbered, so keep it private: no distribution, no Dolby branding |
| Separation artifacts exposed (and horn tweeters reveal them) | High / high | Sum-preserving design, anchoring, frequency-limited moves, Wiener consistency, de-esser, solo-speaker QC |
| V6A ignores allocation 0x2F in 8-ch PCM (S1 fails) | Medium / high. Its EDID doesn't advertise heights, which raises the odds | Live playback at 7.1/5.1 in the meantime; heights via path B (AWS); 5.1 + V6A Dolby Surround stopgap; try other decode modes/layouts |
| HDMI audio drops when the TV display is blanked or disabled (NVIDIA) | Medium / medium | Keep HDMI-A-1 enabled; check ELD validity before play; inhibit idle while playing |
| PipeWire (GNOME Settings) grabs `hw:1,7` | Low / low | D-Bus device reservation; clear error message |
| A6A purchase: 5.1.4 is unreachable over LPCM | Certain (if bought) / medium | AWS DD+JOC path pulled forward; binaural for auditioning |
| Lossy-source artifacts amplified | High for lossy input / medium | Detection, warnings, adaptive defaults |
| Gimmicky motion ruins the music | Medium / high | Motion 15% in Balanced, 0 in Faithful; musical rules |
| Loudness bias corrupts judgment | High / medium | A/B is always loudness-matched |
| Path misalignment breaks the sum | Medium / high | Per-node latency accounting + CI null tests |
| Too many knobs become a maze | Medium / medium | Grouped and collapsible, "modified" dots, Reset; Simple mode in Phase 4 |
| Model licensing | Medium / low | Per-model license in the manifest; nothing bundled |
| Comb filtering in `identical` mirror mode | Certain / medium | Decorrelated default; warning in the UI |
| Wrong automatic section labels | Medium / low | Editable timeline, confidence display, JSON import |

---

## 19. Future: "going wild"

- **LLM director (optional).** The ParamSchema, analysis JSON, QC JSON and your snapshots are all machine-readable. An LLM could propose per-section plans, render them, check QC, and learn your taste from the journal.
- **AVR integration** via the Yamaha Extended Control (YXC) HTTP API: force *Straight* mode, switch inputs, possibly read signal info (*verify*) for automated tests.
- **Couch mode** on the S90H. **Tizen app** for IAMF/ADM. MusicCast.
- **RX-A6A** (5.1.4) + AWS DD+JOC. Possibly surround-backs for 7.1.4 via an external amp.
- Personalized HRTFs and head tracking; batch library conversion; learned upmixing; room-aware rendering from measured positions (YPAO results).

---

## 20. Open questions

**Resolved in v0.2:**
- ✅ Target 5.1.2 with front heights on the V6A.
- ✅ PC is next to the living room → live HDMI is primary.
- ✅ Real Atmos via AWS is "at some point" (deferred).
- ✅ Balanced by default, Advanced mode first, simplify later.
- ✅ Rust updated.

**Resolved in v0.3:**
- ✅ RP-500SA IIs are high on the front wall; V6A Front Presence = **Front Height** (§2.2 positions).
- ✅ A6A is a few months out → order unchanged; S3 (AWS) runs late in Phase 3 (§2.3).
- ✅ Sub is a **Klipsch R-120SW**. YPAO EQ = *Natural* (an EQ curve, not the crossover).
- ✅ HDMI-A-1 → V6A connected; Linux half of S1 verified; live output = direct ALSA (D8).

**Resolved in v0.4:**
- ✅ S1: PCM front heights are rejected; 7.1 in Straight drives the rear heights → live `5.1.2-RH`.

**Still open:**
1. **S6 sample:** do you have a TrueHD+Atmos track you own (Blu-ray rip in MKV, demo disc) for R0/R1? And is installing `mpv` OK (useful for passthrough tests)?
2. **Crossover value** (Setup → Speaker → crossover Hz) and which speakers YPAO set to Small. Quick to read off; it sets the height HPF default.
3. **LFE:** proposal is off by default (AVR bass management, R-120SW handles it). OK?
4. **Library:** one-song-at-a-time crafting, or batch conversion too?
5. **Sample rate policy:** always 48 kHz, or keep 44.1 kHz for channel-only outputs?
6. **Headphones** for development? That decides how early binaural matters.
7. ~~**Python** as an *optional* offline helper~~ ✅ **Resolved v0.9:** yes, as a one-time converter only (`tools/export-demucs-onnx.py` makes the ONNX models); never at runtime. SongFormer/All-In-One JSON import can follow the same rule in Phase 3.
8. **Couch mode:** do you want to drive Atmosify from the TV, or is the desk fine? (2026-12-21 idea: Atmosify publishes to a folder on a future NAS behind the cohort cluster, and a sideloaded Samsung (Tizen) app on the S90H plays from it. Question 11 passed, so this route carries Atmos, but only for the Atmos files: a TV's own apps are unlikely to send multichannel PCM over eARC. Zero-code alternative: Jellyfin/DLNA on the NAS and the TV's own player.)
9. ✅ **Real Atmos by ear (resolved 2026-12-13):** the Max Wow `[Atmos 5.1.4].mp4` of a song played through `atmosify play`: the V6A showed **DD+/Atmos**, the front heights played and the rear heights stayed silent (as expected for a bitstream). Verdict: "great". Max Wow was "pretty good", but the user wants **more separation** and **no added reverb** (→ v0.11 changes).
10. **Section labels and motion by ear:** do the automatic sections match what you hear on your reference tracks (hatched = unsure), and is Max Wow's motion (orbit/fly-over up to ±180° in bridges, bloom on choruses) exciting or distracting? Balanced runs Director 40 % / Motion 15 %.
11. ✅ **Cast passthrough (resolved 2026-12-21):** `atmosify cast play "Bad Computer - New Dawn [Atmos 5.1.2-FH].mp4" --to '77" OLED'`: the TV accepted the file as it is (`audio/mp4`, E-AC-3 JOC), took ~20 s to start its receiver the first time, and the V6A showed **DD+ Atmos**. The TV reports its Cast volume as 0 % while it passes audio to the AVR. Still open: whether that volume control moves the AVR at all.

### Decisions

| ID | Decision | Status |
|---|---|---|
| D1 | The internal master is an object scene with Atmos-compatible semantics (ADM-mappable) | proposed |
| D2 | Offline processing, float32 at 48 kHz (96 kHz option) | proposed |
| D3 | ffmpeg subprocess for probe/decode/mux; native Rust for DSP, rendering and writing | proposed |
| D4 | NN via `ort` + CUDA; models downloaded by the user, never bundled. As built: official weights → ONNX locally, sha256-pinned; CPU session pool, CUDA when the GPU is free | **accepted** (v0.9) |
| D5 | GUI in egui/eframe; the CLI shares the engine | proposed |
| D6 | Sum-preserving decomposition; Immersion = departure from identity | proposed |
| D7 | Atmos bitstreams only via external encoders. As built: AWS MediaConvert, the licensed Dolby encoder (§13.3) | **accepted** (v0.2; built v0.10) |
| D8 | Live playback opens the **ALSA hw device directly** and sets the channel map itself. On the V6A that map is 7.1 / CA 0x13 (`5.1.2-RH`); `TFL/TFR` / 0x2F stays available for AVRs that accept it | **accepted** (v0.4) |
| D9 | Presets/anchors in TOML; analysis/project in JSON/TOML | proposed |
| D10 | One parametric placement engine; "strategies" are presets (+ Classic Matrix as a reference engine) | proposed |
| D11 | Character anchors (Max Faithful / Balanced / Max Wow); Balanced is the default | **accepted** (v0.2) |
| D12 | Advanced mode (every knob) first; Simple mode distilled later from snapshots and the journal. Revised v0.13: Simple mode ships now as the default view on the hand-tuned anchors; the snapshot fit re-tunes them later | **accepted** (v0.2, revised v0.13) |
| D13 | Room profiles drive rendering. Living-room live layout = **`5.1.2-RH`** (rear heights ±140°, +35°, carried as 7.1 PCM); `5.1.2-FH` (±35°, +35°) is the Atmos-bitstream layout | **accepted** (v0.4) |
| D15 | Pursue S6 (TrueHD+Atmos writer) as a staged research track, parallel to Phase 1, personal use only | proposed |
| D14 | Linux channel naming: HDMI front heights are `TFL/TFR` end to end (files, engine, ALSA); never ALSA `FLH/FRH` | **accepted** (v0.3) |
| D16 | Stems stay sum-preserving: Wiener masks include the raw residual as a source; the residual (mix − Σ stems) is always placed at the front pair | **accepted** (v0.9) |
| D17 | Real Atmos drives AWS through the **AWS CLI** (subprocess, like ffmpeg), not `aws-sdk-rust`. No async runtime or SDK dependency tree, and the user's CLI auth (profiles, SSO) works as it is. Job: 16 mono WAVs, the content-hash key, cleanup after download | **accepted** (v0.10) |
| D18 | Atmos feeds master *Match source* to −18 LUFS: Dolby decoders normalize playback to dialnorm, so a louder master only costs dynamics | **accepted** (v0.10) |
| D19 | The Director is data (`presets/director.toml`): additive knob deltas × depth, `immersion` scaled by the base Immersion so Immersion 0 still nulls; the engine merges one static scene per section state into automation, so every knob and preset works under it unchanged | proposed (v0.12) |
| D20 | Structure analysis is a Rust DSP baseline at runtime; neural analysers (All-In-One, SongFormer, Beat This!) stay external and come in through import, like the D4 rule for Python (one-time / offline only) | proposed (v0.12) |
| D21 | The Player is a separate app that finds renders by their provenance sidecars (written last, so a sidecar = finished) by polling the folder, not inotify: no extra dependency, and it works on any filesystem | **accepted** (v0.13) |
| D22 | One exclusive HDMI PCM, two apps: a busy opener leaves a request file (pid + time) in the runtime dir; holders watch for one newer than their claim on their own thread and let go. Volume stays on the AVR, apart from the Player's optional attenuation-only level match | **accepted** (v0.13) |
| D23 | The Player casts renders **as they are** (Google Cast only, Default Media Receiver, served by an in-process token-guarded HTTP server). No downmix or transcode: a destination that needs stereo is not offered, so the Yamahas' DLNA/AirPlay inputs are left out. Cast v2 is hand-written over `native-tls` (system OpenSSL, already in the build) with a seven-field protobuf codec instead of a protobuf dependency; discovery uses `avahi-browse` | **accepted** (v0.14; S90H → V6A passthrough verified) |

---

## Appendix A: Layouts and canonical channel order

The canonical internal order follows Dolby/SMPTE practice. Output-specific orders (HDMI/CEA, WAV mask, ffmpeg, IAMF) are remapped at write/playback time and **verified with `testgen` channel-ID files**.

| Layout | Ch | Canonical order | HDMI / CEA-861 mapping (8-ch max) | ALSA chmap to set (Linux) |
|---|---|---|---|---|
| 2.0 | 2 | L R | FL FR | `FL,FR` |
| 5.1 | 6 | L R C LFE Ls Rs | FL FR FC LFE RL RR (CA 0x0B) | `FL,FR,FC,LFE,RL,RR` |
| 7.1 | 8 | L R C LFE Lss Rss Lrs Rrs | FL FR FC LFE RL RR RLC RRC (CA 0x13; CEA RL/RR = sides, RLC/RRC = backs) | `FL,FR,FC,LFE,RL,RR,RLC,RRC` |
| **5.1.2-RH** ★ live on V6A | 8 | L R C LFE Ls Rs Lrh Rrh | FL FR FC LFE RL RR **RLC RRC** (CA 0x13 = plain 7.1; the V6A's SB terminals feed the rear heights) | `FL,FR,FC,LFE,RL,RR,RLC,RRC` |
| 5.1.2-FH | 8 | L R C LFE Ls Rs Lfh Rfh | FL FR FC LFE RL RR FLH FRH (CA 0x2F) ❌ **rejected by the V6A (→ 2.0)** | `FL,FR,FC,LFE,RL,RR,TFL,TFR` |
| 5.1.2 | 8 | L R C LFE Ls Rs Ltm Rtm | (no top-middle in CEA 8-ch; rendered as FH for HDMI) | — |
| 5.1.4 | 10 | L R C LFE Ls Rs Ltf Rtf Ltr Rtr | not possible over 8-ch LPCM | — |
| 7.1.2 | 10 | L R C LFE Lss Rss Lrs Rrs Ltm Rtm | not possible | — |
| 7.1.4 | 12 | L R C LFE Lss Rss Lrs Rrs Ltf Rtf Ltr Rtr | not possible | — |
| 9.1.6 | 16 | L R C LFE Lss Rss Lrs Rrs Lw Rw Ltf Rtf Ltm Rtm Ltr Rtr | not possible | — |

**Notes:**
- Files: ffmpeg's `5.1.2` layout labels the heights TFL/TFR. ALSA's HDMI driver *also* uses TFL/TFR for CEA FLH/FRH, so file channels map 1:1 onto the wire. **Never use ALSA's `FLH/FRH` names**: they aren't mapped for HDMI.
- 9.1.6's wides and top-middles can't be expressed in a WAV mask. ADM and IAMF can.

## Appendix B: References

**Specs**
- ITU-R BS.2051 (layouts)
- BS.2076 (ADM)
- BS.2088 (BW64)
- BS.2127 (ADM renderer; EBU [`ear`](https://github.com/ebu/ebu_adm_renderer))
- BS.1770 (loudness)
- Dolby Atmos Master ADM Profile
- AOMedia IAMF v1.1 / [OAR](https://aomedia.org/specifications/oar/1.0.0/)
- CEA/CTA-861 (HDMI audio channel allocation)
- Linux kernel ALSA channel-mapping API (`Documentation/sound/designs/channel-mapping-api.rst`, `sound/hda/hdmi_chmap.c`)

**Hardware**
- [RX-V6A 5.1.2 (manual)](https://manual.yamaha.com/av/20/rxv6a/en-US/448935819.html)
- [RX-A6A](https://usa.yamaha.com/products/audio_visual/av_receivers_amps/rx-a6a/index.html) · [RX-A6A on hifi-wiki](https://hifi-wiki.com/index.php/Yamaha_RX-A6A)
- [RTINGS 77" S90H](https://www.rtings.com/tv/reviews/samsung/77s90h-oled)
- [Klipsch RP-502S II info sheet](https://www.henleyaudio.co.uk/wwwroot/Media/downloads/products/KLIKRP502S2/KLIKRP502S2_Product%20Info%20Sheet.pdf)
- [Dirac: the 8-channel HDMI limit from a PC](https://helpdesk.dirac.com/en/dirac-room-correction/I-cant-use-for-example-my-7.2.4-setup-on-PC-using-a-HDMI-cable-to-the-AVR)
- [Linux HTPC audio wiki](https://r-htpc.github.io/wiki/audio)

**Formats and tools**
- [AWS MediaConvert Atmos](https://docs.aws.amazon.com/mediaconvert/latest/ug/feature-restrictions-for-dolby-atmos-encoding.html)
- [Dolby Atmos Conversion Tool](https://professional.dolby.com/product/dolby-atmos-content-creation/dolby-atmos-conversion-tool/)
- [Eclipsa Audio](https://opensource.googleblog.com/2025/01/introducing-eclipsa-audio-immersive-audio-for-everyone.html)
- [iamf-tools](https://github.com/AOMediaCodec/iamf-tools)
- [Cavern](https://github.com/VoidXH/Cavern)
- [OpenJOC](https://github.com/chyinan/OpenJOC)
- [dolby-atmos-encoder](https://github.com/raress96/dolby-atmos-encoder)

**Separation**
- HTDemucs (Rouard et al., ICASSP 2023)
- BS-RoFormer (Lu et al.)
- Mel-Band RoFormer (Wang et al.)
- [Mixxx Demucs→ONNX](https://mixxx.org/news/2025-10-27-gsoc2025-demucs-to-onnx-dhunstack/)
- [stem-splitter-core](https://docs.rs/crate/stem-splitter-core)
- [demucs-rs](https://github.com/nikhilunni/demucs-rs)

**Upmixing and spatial DSP**
- Avendano & Jot (JAES 2004)
- Merimaa, Goodwin & Jot (AES 2007)
- Faller (JAES 2006)
- Fitzgerald (DAFx 2010)
- Kendall (CMJ 1995)
- Alary et al. velvet-noise decorrelator (DAFx 2017)
- Pulkki, VBAP (JAES 1997)

**MIR (music information retrieval)**
- Ellis (2007)
- Foote (2000)
- McFee & Ellis (ISMIR 2014)
- *Beat This!* (ISMIR 2024)
- [All-In-One](https://github.com/mir-aidj/all-in-one) (2023)
- [SongFormer](https://github.com/aslp-lab/songformer) (2025)
