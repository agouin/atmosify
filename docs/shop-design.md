# Atmosify Shop: search → buy → atmosify

> **Status:** v0.6: S-A (inbox) and S-B (the Store tab, with the store's pages in a panel) built; S-C onward proposed · **Date:** 2026-12-21
> **One-liner:** Search for a song in Atmosify and click **Buy ↗** to buy it in the browser. When the lossless file lands in Downloads, Atmosify files it in your music folder and renders it as real Atmos. It then shows up in the Player.
> Kept out of `DESIGN.md` until accepted, because another session has uncommitted v0.13 edits there. When folded in, it becomes §21, and decisions DS1–DS5 take the next free D-numbers.

| Version | Changes |
|---|---|
| v0.6 | **The store's pages are back in a panel**, inside the Store tab on the right, as in v0.4's split window (your call).<br>**How it works:** a Wayland window can't host another toolkit's widget, so the app runs through **XWayland** by default. It clears `WAYLAND_DISPLAY` and sets `GDK_BACKEND=x11` at start; that stays crisp with Mutter's `xwayland-native-scaling` at 1×. The page lives in a borderless GTK popup window, reparented into the app window with Xlib, which also moves, sizes, shows and hides it and hands X keyboard focus between the page and the app (on a click in either). wry's own X11-child path (`build_as_child`) wraps a *foreign* GDK window with no frame clock, and WebKit 2.54 painted it black. GTK is pumped from the app's frame loop: 60 fps while the page is on screen, 4 fps otherwise, so downloads still finish.<br>**Fallbacks:** `ATMOSIFY_WAYLAND=1` keeps native Wayland, and then the v0.5 checkout window is used, as it is whenever the panel can't be made. Both share one browser builder (downloads with the Want and recipe, popups, Beatport price reader).<br>**Verified on Xvfb with XTest clicks and keys:** search and Buy put the real Bandcamp page in the panel; typing reaches Bandcamp's search box, and after a click back, the app's search field; the page hides on other tabs and comes back; a download in the panel was filed and queued with the Store's recipe. **Not verified:** on your GNOME/NVIDIA desktop. |
| v0.5 | **One app** (your call: "not a separate application"): `atmosify-gui` gets three tabs, **✦ Studio** (Simple / Advanced; named Atmosify at first), **🛒 Store** and **▶ Library** (the Player).<br>**Store tab:** native egui, with search, cover art, ▶ preview (ffplay), offers, Activity, and a recipe shared with Simple mode's slider and *Make*. The app runs the shop runner (inbox + render queue) while it is open, and quitting mid-render asks first.<br>**Checkout window:** wry can only embed a webview in a foreign window on X11, never on Wayland, so store pages open in the checkout window, `atmosify-gui --checkout`, a second process of the same app. It has the same toolbar and persistent profile as before, so sign-ins carry over, and the same `atmosify` app id. Buy sends it `{"open","want","make","slider"}` on stdin. It files downloads itself and reports them in `shop/downloads.json`; the app renders them.<br>**Library tab:** the Player as a module (`crates/gui/src/player/`), also still the standalone `atmosify-player`. It follows the Atmosify folder (either side can change it), ▶ Play in the Store selects and plays the render, and the HDMI handoff now also works between parts of one process (an own-process request counts when newer than the claim).<br>**Also:** the separate `atmosify-store` app is gone, `install.sh` installs one menu entry (and removes the old Player/Store ones), and the Cast branch (Player Google Cast, v0.14) is merged in. **Verified headless:** search in the tab with cover art; the Library listing; a checkout-window download filed with its Want's name and rendered by the app with its recipe, then shown ✓ with ▶ Play. |
| v0.4 | **S-B built as the Atmosify Store** (§4.13), with your v0.4 goals: store *inside* Atmosify, search, venues and prices, buy within Atmosify, then atmosify and play with the fewest steps.<br>• `atmosify-store`, a tao + wry (WebKitGTK) window. Atmosify's page is on the left (search, offers, recipe, activity). The stores' **own pages** are on the right, in an embedded browser with a persistent profile, so buying happens *inside* Atmosify while you still pay on the store's checkout (DS1 holds).<br>• Downloads there are caught (never left in ~/Downloads), filed with their Want's name and recipe, and rendered. **▶ Play** opens the Player.<br>**Search sources found by probing:** the iTunes Search API is official and keyless (identity, artwork, preview). Bandcamp's search and mobile endpoints answer a generic client and give real prices; Monstercat runs its own Bandcamp store (music.monstercat.com), so Bad Computer songs are **$1.29 FLAC/WAV**. Beatport, Qobuz and Traxsource refuse non-browser requests (Cloudflare / Akamai 403), so they are links; a **Beatport page you open is read** for its prices (`__NEXT_DATA__`: price, ISRC, length) and later searches show them as *seen*, nothing fetched. SoundScout's search is app-only, so it is a link for Monstercat songs.<br>**Also:** Wants (§4.5) with recipes; hints name untagged downloads only; a runner lock (one inbox per machine); `atmosify search`; 🛒 Store in the GUI; `install.sh` installs `atmosify-store` + menu entry. MusicBrainz is dropped from the live path (often 503); ISRCs come from Bandcamp/Beatport. |
| v0.3 | **S-A built** (§4.12): crate `atmosify-shop`, `atmosify inbox watch/scan/status/retry/render/service`, `atmosify import`. Verified end to end in a scratch home: an untagged DJ-store WAV, an album ZIP with cover, a Firefox `.part` download, a rejected MP3 and a skipped clip; four 5.1.2-RH renders, then one real-Atmos clip through AWS (`Dolby Digital Plus + Dolby Atmos`, 5.1.2-FH feed, ≈ $0.005) and a cap hold.<br>**Changes from v0.2:** v0.13's GUI folder became the *Atmosify* folder (renders only), so `shop.toml` has `library_dir` (default the XDG music folder, `~/Music`) and `renders_dir` (default `~/Music/atmosify`, the GUI and Player default). The shared `atmosify.toml` is deferred to S-B. The watcher runs headless (a systemd user unit) instead of inside the GUI; the GUI tab comes with search in S-B. **SoundScout is the first store to try** (open question 8). |
| v0.2 | **Your answers folded in.**<br>• Genre order (EDM first, then rock, alternative, emo and punk) → per-label store routes.<br>• No Qobuz Sublime.<br>• CD ripping later (S-E).<br>• Sources are filed into the **configured music folder**.<br>• Default render is **Atmos 5.1.2-FH with real Atmos (AWS) on**.<br>• Per-track FLAC/WAV buying for now; Bandcamp sync undecided.<br>**Fits v0.13:** the music folder and Player (§14.2, §14.4) are reused, and the watcher **polls** like the Player (D21) rather than using inotify. The SQLite library is replaced by JSON files plus the Player's sidecar scan, so no new dependency.<br>**New:**<br>• Monstercat Gold → **SoundScout** (§1.2).<br>• Your first batch, Bad Computer, resolved on MusicBrainz (§1.6). It is the S-B acceptance test.<br>• Artist view with multi-select Wants.<br>• WAV is packed to FLAC bit-exactly on import.<br>• A monthly AWS spending cap. |
| v0.1 | Research and first design. |

---

## 0. TL;DR

- **There is still no legal "unlimited lossless downloads" subscription for all music.** Streaming subscriptions use DRM, and files you keep are sold per track or album. For **EDM** there is one exception worth testing: **SoundScout** (Monstercat Gold's successor since August 2026). It costs $8.99/mo billed annually ($107.88/yr), with a 14-day free trial. Gold offered MP3/FLAC/WAV downloads of the catalogue, but **SoundScout's pages don't confirm the formats, caps or keep-after-cancel rules**. The trial answers that.
- **Your first ten songs are all Monstercat singles** (2018–2024; §1.6). Two ways to get them:
  - **The SoundScout trial**, if it gives WAV/FLAC you can keep. Probably $0 now, but it bills $107.88 unless cancelled within 14 days. It pays off over Beatport at about 4 tracks a month.
  - **Beatport WAV**, about $1.49 plus a lossless upgrade per track: **≈ $22 for all ten**. Real Atmos adds ≈ $0.30.
- **Store routes by genre:**
  - EDM: Beatport, then SoundScout (Monstercat and partner labels), Bandcamp and Traxsource.
  - Classic, 90s and 2000s rock and alternative: Qobuz à la carte at CD quality, and used CDs later (S-E).
  - Emo and punk: Bandcamp (most indie labels sell there), then Qobuz.
- **Buy CD quality.** HTDemucs separates at 44.1 kHz, so hi-res buys nothing, but lossless matters (separation exposes codec artifacts).
- **The flow:**
  1. **Search** finds the song on MusicBrainz, or lists all of an artist's recordings to tick several.
  2. **Buy ↗** records a Want and opens the store in your browser. Atmosify never handles payment.
  3. **The Downloads watcher** (polling) unzips the download, gates out lossy files and packs WAV to FLAC. It files the song under the music folder and matches it to the Want.
  4. **The render** runs with Simple mode's slider and *Make: Dolby Atmos (AWS)*.
  5. The `.mp4` lands in `<music folder>/atmosify/`, and **the Player picks it up**.
- **Build order:** S-A (the inbox loop, no network) → S-B (search and buy). S-B is done when the Bad Computer batch arrives as ten Atmos files in the Player.

---

## 1. Research: where lossless files come from (December 2026)

### 1.1 Stores that sell DRM-free lossless files

| Store | Best for (your genres) | Formats | Price model | Linux download | API for us |
|---|---|---|---|---|---|
| **Beatport** | **EDM** (Monstercat, most club labels) | WAV, AIFF (lossless is a per-track upgrade) | e.g. *Riddle* $1.49 + upgrade (~$0.75 per one guide; verify) | Browser | Partner only. Deep links |
| **Traxsource** | House | WAV, AIFF | Per track | Browser | Deep links |
| **Bandcamp** | **Emo, punk**, indie, some EDM labels | FLAC, ALAC, WAV, AIFF | Artist sets price. Re-downloadable forever | Browser, albums as ZIP | Public API gone. Undocumented web API (bandsnatch, bandcampsync) with your cookie |
| **Qobuz** | **Classic, 90s and 2000s rock, alternative** (major-label catalogue) | FLAC 16/44.1 up to 24/192 | Per track or album, roughly $10–15 per album (verify) | Official browser route: *My Purchases*, per-track FLAC or album ZIP (≤100 tracks) | Partner keys by request (`api@qobuz.com`, per third parties). No scraped keys |
| **Presto, eClassical, HDtracks, ProStudioMasters** | Classical, jazz, hi-res | FLAC | Per album | Browser | Links only, low priority |
| **nugs.net** | Live concerts | FLAC purchases (15–20% subscriber discount) | Subscription is streaming | Browser | Links |

### 1.2 Subscription-shaped options

| Option | What you get | Fit |
|---|---|---|
| **SoundScout** (formerly Monstercat Gold, rebranded around 4 August 2026) | Personal **$8.99/mo billed annually ($107.88/yr)**. Creator $14.99/mo. **14-day free trial.** "High-quality streams & downloads". "10,000+" tracks licensed by labels, Monstercat included | **Best candidate for your EDM**, *if* the trial shows FLAC/WAV, no tight cap, and files you keep after cancelling. Gold offered MP3/FLAC/WAV; SoundScout's official pages don't say. One third party reports a 25-download trial cap. Personal plan = "personal projects", and listening at home fits |
| **DJ pools** (zipDJ WAV tier ~$25–50/mo, others MP3) | Unlimited club downloads | ToS: *"strictly for promotional use as a professional DJ"*. No |
| **Bandcamp Clubs** ($13/mo) | One curated album a month, yours to keep | Discovery, not on demand |
| **Qobuz Sublime** (~$180/yr) | Discounted (mostly hi-res) purchases plus streaming | Skipped (your call, v0.2) |
| **Streaming apps** | Lossless, often official Atmos mixes | DRM. Not building stream capture (DS4) |

### 1.3 Gone (no adapters)

- **Juno Download** closed 31 May / 1 June 2026.
- **7digital** consumer store is now B2B under MassiveMusic.
- **TIDAL's download store** closed October 2022.
- **eMusic** status is unclear, and it was MP3 anyway.

### 1.4 Free and legal

- **Live Music Archive** (archive.org `etree`): 250,000+ concerts, lossless-only uploads, keyless `advancedsearch` API. Good for classic rock tapers' favourites.
- Bandcamp name-your-price releases, and Creative Commons catalogues.

### 1.5 Used CDs (S-E, "at some point")

For classic, 90s and 2000s rock back catalogue, used CDs (~$1–5 each) plus a USB drive (~$30; the PC has only a virtual CD-ROM) plus `cyanrip` (AccurateRip-verified FLAC, MusicBrainz tags) are the cheapest lossless by far.

### 1.6 Your first batch: Bad Computer (MusicBrainz, 2026-12-17)

All ten found are **Monstercat** singles (ISRC registrant `CA6D2`). Beatport carries at least *Riddle* (MCS982) and *4D*.

| Song | Credit | Released | Length | ISRC |
|---|---|---|---|---|
| Disarray | Bad Computer | 2018-01-22 | 4:07 | CA6D21700332 |
| Paradigm | feat. Karra | 2018-07-02 | 3:11 | CA6D21800119 |
| Sanctuary | Bad Computer | 2019-07-09 | 4:13 | CA6D21900219 |
| Clarity | Bad Computer | 2020-03-03 | 3:20 | CA6D22000023 |
| Riddle | Bad Computer | 2020-04-13 | 3:48 | CA6D22000057 |
| Chasing Clouds | & Danyka Nadeau | 2020-06-17 | 3:37 | CA6D22000099 |
| Somewhere New | Bad Computer | 2021-01-25 | 2:48 | CA6D22000558 |
| Destroy Me | Bad Computer | 2021-03-01 | 4:00 | CA6D22000593 |
| Your Spell | Bad Computer (*Somewhere New* EP) | 2021-04-15 | 3:04 | CA6D22100009 |
| 4D | & Ryan Coss | 2024-01-08 | 2:56 | CA6D22300484 |
| *Walking on the Moon* | **not under Bad Computer on MusicBrainz** | | | |

*Walking on the Moon* may be by another artist, a remix, or simply missing from MusicBrainz. In the app it becomes a *loose* Want: artist and title only, with free-text store links. It matches on normalized artist, title and length.

**Options for this batch**

| Route | Cost now | Notes |
|---|---|---|
| SoundScout trial | probably $0 (cancel within 14 days), else $107.88/yr | Check first: FLAC/WAV offered for these tracks? Files kept after cancelling? Download cap? |
| Beatport WAV | ≈ $15 + upgrades ≈ **$22** | Certain. Files are yours forever |
| Real Atmos for all ten | ≈ $0.30 | AWS, ~$0.03 per song |

---

## 2. Goals and non-goals

**Goals**
- Search → **Buy ↗** → (buy in the browser) → song arrives as real Atmos in the Player, with no file dialogs.
- **Batch:** list an artist's recordings, tick several, one Buy per store.
- Already-owned songs show first, so nothing is bought twice. Lossless only, verified on arrival.
- Works with any store, including ones without an adapter (the inbox).

**Non-goals**
- Payment, card details or store passwords, or automated checkout.
- Stream capture or DRM circumvention (DS4).
- Hi-res-first buying, or a full library manager.

---

## 3. The flow

```
 Search ──▶ MusicBrainz (1 req/s, cached) ──▶ recordings (ISRC, length, label)
   │                                            │ + "you own this" (music folder index)
   │                                            ▼
   │                         label route (stores.toml) ──▶ offers: Beatport ↗ SoundScout ↗ …
   ▼ Buy ↗ (one or many)
 Want(s): song ids, slider t, Make, AWS ok ──▶ xdg-open store page ──▶ you pay in the browser
                                                                          │ WAV / FLAC / ZIP
   ┌──────────────────────────────────────────────────────────────────────┘
   ▼ poll ~/Downloads every 2 s (D21 style)
 settle → safe unzip → probe → lossless gate → WAV/AIFF → FLAC (bit-exact) → tag
   → <music folder>/<Album Artist>/<Album>/<NN> <Title>.flac → match Want
   → render queue (Simple mode's slider + Make: Dolby Atmos (AWS), monthly AWS cap)
   → <music folder>/atmosify/<Artist> - <Title> [Atmos 5.1.2-FH].mp4 + sidecar
   → Player (polls the music folder) shows it NEW
```

---

## 4. Design

### 4.1 Where it lives

New crate **`crates/shop`** (HTTP, MusicBrainz, stores, Wants, inbox, matcher, queue). `engine` stays offline. `gui` (Simple mode gains a *Get music* tab) and `cli` depend on it. The Player is unchanged: it already finds finished renders by their sidecars.

### 4.2 The music folder is shared

- The folder is v0.13's `music_dir` (default `~/Music`), but today it lives in the GUI's eframe persistence. The watcher and CLI need it without the GUI. **Proposal:** a shared `~/.config/atmosify/atmosify.toml` with `music_dir` that the GUI, Player, CLI and shop all read. The GUI's folder picker writes it, and the GUI imports the eframe value once. *This touches v0.13 code (`app.rs`, the Player's `folder`); coordinate with that session.*
- Sources go to `<music_dir>/<Album Artist>/<Album>/<NN> <Title>.flac`. A single's album is its release title, such as `Bad Computer/Riddle/01 Riddle.flac`. If tags and MusicBrainz give no release, it goes to `<Artist>/Singles/`.
- Renders keep v0.13's `<music_dir>/atmosify/`.

### 4.3 Search (MusicBrainz) and the artist view

- `/ws/2/recording?query=recording:"…" AND artist:"…"` gives one row per recording, with releases folded underneath. `/ws/2/isrc/{isrc}` handles ISRC lookups.
- **Artist view:** an artist search lists their recordings, singles first and newest first, with compilations (*Uncaged*, *Best of*) collapsed into the original. Each row has a checkbox, and you can **Want all ticked**.
- MusicBrainz rules: about 1 req/s, back off on 503 (it was busy during this research), and send a User-Agent with your chosen contact (`mb_contact`, blank by default). Responses are cached for 7 days, and search runs on Enter.
- When MusicBrainz has nothing (*Walking on the Moon*), the free-text query still produces store links and a **loose** Want.

### 4.4 Stores and label routes (data, `presets/stores.toml`)

```toml
order = ["beatport", "bandcamp", "qobuz", "soundscout", "traxsource"]

[store.beatport]
search = "https://www.beatport.com/search?q={q}"
[store.soundscout]
search = "https://soundscout.com/search?q={q}"            # verify URL form
[store.bandcamp]
search = "https://bandcamp.com/search?q={q}&item_type=t"
[store.qobuz]
search = "https://www.qobuz.com/{region}/search?q={q}"   # verify URL form
[store.traxsource]
search = "https://www.traxsource.com/search?term={q}"

# A route reorders offers by label (MusicBrainz) or ISRC registrant prefix.
[[route]]
match = { isrc_prefix = ["CA6D2"], label = ["Monstercat"] }
order = ["soundscout", "beatport", "bandcamp"]
```

Tiers are as in v0.1:
- **Link** (default) is a URL template.
- **Search** gives inline results: Internet Archive, Qobuz only with a partner key, and Bandcamp opt-in.
- **Sync** pulls your own purchases: Bandcamp (undecided), Qobuz with a key, and Internet Archive.

For batch Wants, the Buy button opens **one** page per store (the artist or release page, or a search for the artist), not ten tabs.

### 4.5 Wants

- **Stored** in `data_dir/shop/wants.json`, written atomically (write a temp file, then rename) under a lock file. This avoids SQLite, since there are few writers and few rows.
- **States:** `waiting → matched → rendering → done`, plus `failed` and `cancelled`. Stale after 14 days, but they never silently expire.
- **Each Want snapshots, at Buy time:** the recording ids, the ISRCs, normalized artist and title, the length, the store, and **the render recipe**. The recipe is Simple mode's slider position (`CharacterAnchors::at(t)`) and *Make* (default **Dolby Atmos (AWS)**, i.e. the room's `atmos_layout` = 5.1.2-FH). A song bought on Max Wow is therefore rendered on Max Wow, even if you move the slider before it arrives.
- **Album arrivals:** the matched track renders. The rest of the album is filed but not rendered, unless *whole album* is ticked.

### 4.6 Inbox watcher and import

- **Poll, not inotify** (as D21). Inbox folders default to `~/Downloads`. Each poll `stat`s the folder (its mtime) every 2 s and lists it only when the mtime changed. The watcher runs in the GUI while it's open. `atmosify inbox watch` covers headless use, and a systemd user unit can come later. On start it re-scans files newer than the last scan.
- **Settle:** skip `*.part`, `*.crdownload` and `*.tmp`, and wait until the size is stable for 2 s.
- **Accept:** `.flac .wav .aif .aiff .m4a(ALAC) .wv .zip`.
- **Safe unzip** into `cache_dir/shop/staging/<hash>/`:
  - Reject absolute paths and `..` components.
  - Cap at 4 GB and 500 entries.
  - Extract only audio and cover images.
  - Downloads are untrusted, so nothing in them is ever executed.
- **Gate** (via `ingest::probe`):
  - Reject lossy files with a notice.
  - Flag fake lossless (DESIGN §6).
  - Read the tags and the ISRC. Beatport WAVs often carry little tagging, so the filename (`Artist - Title (Original Mix).wav`) is parsed as a fallback.
- **WAV/AIFF → FLAC, bit-exact:** encode, decode both, compare the PCM hashes, then delete the WAV (`pack_wav = true`, the default). This adds proper tags (from the Want and MusicBrainz) and cover art, and saves ~40% space. FLAC and ALAC files are never touched.
- **File** into the music folder (§4.2), `move` by default (`copy` and `leave` available), and de-duplicate by blake3.
- **Manual import** uses the same path: `atmosify import PATH…`, or drag and drop.

### 4.7 Matching

| Signal | Score |
|---|---|
| ISRC equal, or MusicBrainz recording ID equal | 1.0 |
| Normalized artist and title equal, length within ±2 s | 0.9 |
| Same, length within ±8 s (edit or remaster) | 0.6, needs a click to confirm |
| Fuzzy title (token-set ≥ 0.85) and artist, within ±2 s | 0.7, needs a click to confirm |

- Normalization strips `feat./ft./with …`, `(Original Mix)`, `(Remastered …)` and `[Explicit]`, and folds case and accents.
- **`(Extended Mix)` is not stripped.** Its different length makes it a confirm-click, because it's a different recording.
- A score of 0.9 or more auto-matches. The newest Want wins a tie.

### 4.8 Render queue

- **Shared with the Studio, first in, first out** (2026-12-21). The Studio's *Atmosify* / *Render* adds its selected songs to this queue, each with a full snapshot of the settings (knobs, per-layer edits, targets, folder, room), so later changes don't touch queued songs. Retried jobs go to the end. The monthly AWS cap counts Studio renders too.
- **One job at a time**, using the same path as Simple mode's **Atmosify** button: it waits for stems, then renders into `<music_dir>/atmosify/`.
- **Real Atmos is on by default.** The Buy button shows the estimate (≈ $0.03 per song; ≈ $0.30 for the Bad Computer batch). The unattended encode doesn't ask again, but stops at a **monthly cap** (`aws_monthly_cap_usd = 5.00`, about 160 songs). Past the cap, a Want waits as *needs OK*.
- **Sidecar:** gains a `source` block in `Provenance` (store, ISRC, MusicBrainz recording, library path). It is additive and optional, so the Player ignores it.
- **When done:** a toast, plus `notify-send` if the window is hidden. The Player shows the song as NEW, as it already does.

### 4.9 Config: `~/.config/atmosify/shop.toml`

```toml
inbox         = ["~/Downloads"]
inbox_action  = "move"            # move | copy | leave
pack_wav      = true              # WAV/AIFF → FLAC, bit-exact, then tag
prefer        = "cd"              # cd | best
mb_contact    = ""                # MusicBrainz User-Agent contact, your choice
aws_monthly_cap_usd = 5.00

[defaults]                        # used when a Want is made from the CLI
make   = "atmos"                  # atmos | rh | both   (GUI uses Simple mode's current choice)
slider = 1.0                      # 0 Max Faithful · 0.5 Balanced · 1 Max Wow
album  = false
```

`music_dir` comes from the shared `atmosify.toml` (§4.2).

### 4.10 Privacy and secrets

- No store passwords. A Bandcamp cookie, if sync is ever enabled, lives in the keyring.
- Requests carry only the search text and a User-Agent.
- AWS stays as in §13.3 (content-hash keys).

### 4.11 Dependencies (check versions at build time)

`ureq` (blocking, rustls; same reasoning as D17), `zip`, `unicode-normalization`, `strsim`, and later `keyring` (S-D). No SQLite and no inotify crate. FLAC packing and tagging use the ffmpeg already required (`-c:a flac`, metadata and cover mapping), with a PCM hash compare for the bit-exact check.

### 4.12 As built (S-A, v0.3)

```
atmosify inbox watch            # run in a terminal (Ctrl-C stops; a render in flight is cancelled + requeued)
atmosify inbox service --install   # or: a systemd user unit, then systemctl --user enable --now atmosify-inbox.service
atmosify inbox status           # config, queue, AWS estimate this month, recent downloads
atmosify inbox retry [ID…] [--over-cap]   # failed or held renders back in the queue
atmosify import FILE|ZIP… [--copy] [--no-render]
```

- **Config:** `~/.config/atmosify/shop.toml`, written with comments on first use. **State:** `~/.local/share/atmosify/shop/`: `inbox.json` (the watermark, handled files), `library.json`, `queue.json`, `aws-spend.json`, under one file lock. `ATMOSIFY_SHOP_HOME=DIR` moves both, for trial runs.
- **Watermark:** the first run records the time. Older files in the inbox are never touched, by mtime *or* ctime, because a browser may stamp the server's Last-Modified but its final rename sets ctime.
- **Render:** `anchors.at(slider)` → stems (`render.device`, default auto) → `export::export` with Simple mode's targets and 24-bit FLAC, `SceneEdits::default()`, preset name = the anchor's name. It is skipped when a sidecar with the same `input_hash` + preset + layout already exists. Atmos estimates come from `AtmosConfig::estimate_usd` and are summed per UTC month.
- **Not yet:** Wants, search, store links and the GUI tab (S-B). Every lossless arrival is rendered with the config's recipe.

### 4.13 As built (S-B, v0.4): the Store window

```
┌ ✦ Atmosify Store ──────────────── [▶ Player] ┬ ← → ⟳ 🔒 https://music.monstercat.com/track/riddle   [Open in browser] ┐
│ Atmosify as [Max Faithful|Balanced|●Max Wow] │                                                                       │
│ Make [●Dolby Atmos (AWS)|5.1.2-RH|Both]      │        the store's own page (Bandcamp, Beatport, Qobuz…):            │
│ ≈ $0.03 a song · $0.27 of $5.00 this month   │        sign in once, pay in its checkout, download FLAC/WAV          │
│ [ bad computer riddle            ] [Search]  │                                                                       │
│ ┌──┐ Riddle                                  │                                                                       │
│ │▶ │ Bad Computer · 3:48 · 2020 · Monstercat │                                                                       │
│ └──┘ ✓ Atmos 5.1.2-FH [▶ Play]               │                                                                       │
│  Bandcamp best  $1.29  FLAC·WAV…     [Buy]   │                                                                       │
│  SoundScout     Subscription         [Open]  │                                                                       │
│  Beatport       $1.49 seen  WAV·AIFF [Open]  │                                                                       │
│  Qobuz          Price on page  FLAC  [Open]  │                                                                       │
│ ACTIVITY                                     │                                                                       │
│ ✦ Bad Computer - Riddle  Encoding Atmos ▓▓░  │                                                                       │
│ ✓ Bad Computer - Clarity          [▶ Play]   │                                                                       │
└──────────────────────────────────────────────┴───────────────────────────────────────────────────────────────────────┘
```

- **Two web contexts.**
  - The left page is served from `atmosify://app/`, and its API is at `atmosify://app/api/…`. It is registered only on the left context, and each call carries a per-launch token.
  - Store pages run in a separate context, with persistent cookies in `~/.local/share/atmosify/store-web/`, no IPC and no access to the API.
  - The left page can only navigate within `atmosify://`; links it opens go to the store pane.
- **Toolbar:** a native GTK back/forward/reload bar, the page's real address and padlock, and *Open in browser*. Checkout popups (PayPal and the like) open as real windows.
- **Downloads in the store pane** are saved to `shop/incoming/`, never `~/Downloads`. They are imported on a worker thread with the current Want as a *hint*:
  - The hint names a file with no title tag (a DJ-store WAV).
  - A file with its own tags must match a Want, so a second song bought on the same page isn't mislabelled.
  - A download no Want claims is rendered with the Store's current recipe.
  - A lossy download is kept in `incoming/` and shown as *not used*.
- **Runner:** the Store runs the inbox and render loop unless another process holds `shop/runner.lock` (e.g. `atmosify inbox watch`). Closing the window while something is downloading or rendering hides it and exits when done, with a notification.
- **Page readers** (`crates/store/src/pages.rs`) are read-only scripts run on store pages you open, after they load. Beatport is done: its `__NEXT_DATA__` listing gives title, mix, artists, price, ISRC, length and track id. Sightings are kept in `shop/prices.json` (60 days). Seen prices are not counted for *best*, because Beatport's WAV/AIFF may cost more at checkout.
- **Verified headless (Xvfb):**
  - **Search.** Bad Computer songs show Bandcamp at $1.29, SoundScout, and Beatport at $1.49 *seen*.
  - **Store pages.** Bandcamp, Beatport, Qobuz and SoundScout load in the embedded browser.
  - **Download path.** A local server played the store: an untagged WAV was downloaded in the store pane, named from Want #1 (*Bad Computer – Clarity*), packed to FLAC, filed, rendered with the Want's recipe, then shown as ✓ with ▶ Play.
  - **Not yet verified:** a real checkout. It needs you, and money.
- **Test caveat:** under Xvfb, `WEBKIT_DISABLE_COMPOSITING_MODE=1` leaves the left page unpainted. That is a test artifact; leave the variable unset.

---

## 5. GUI: *Get music* tab (Simple mode)

```
┌ Atmosify │ [Atmosify] [● Get music] │ Music folder [📁 ~/Music] ─────── Inbox ● 0  Queue 3/10 ─ [▶ Player] ┐
│ 🔎 [ Bad Computer                                         ] [Search]  ( ) songs  (●) artist            │
├────────────────────────────────────────────────────────────────────────────────────────────────────────┤
│ Bad Computer · 10 recordings · label: Monstercat → SoundScout, Beatport              [☑ all] [☐ none] │
│ ☑ 4D (& Ryan Coss) · 2024 · 2:56                                                                      │
│ ☑ Your Spell · 2021 · 3:04                                                                            │
│ ☑ Destroy Me · 2021 · 4:00             ✓ owned · Bad Computer/Destroy Me/01 Destroy Me.flac        │
│ …                                                                                                      │
├────────────────────────────────────────────────────────────────────────────────────────────────────────┤
│ 9 to buy · Make: Dolby Atmos (AWS) ≈ $0.27 · Max Wow        [Buy on Beatport ↗] [Try SoundScout ↗]   │
├────────────────────────────────────────────────────────────────────────────────────────────────────────┤
│ Wants  9 waiting (Beatport, 2 min)        Inbox  —        Queue  Riddle: stems 42% ▓▓▓▓░░░░ → AWS      │
└────────────────────────────────────────────────────────────────────────────────────────────────────────┘
```

---

## 6. CLI

```
atmosify find "artist - title" | --artist "Bad Computer" [--json]   # numbered rows
atmosify want <n…|all> [--store beatport] [--make atmos|rh|both] [--slider 1.0] [--album]
atmosify inbox scan | watch
atmosify import PATH…
atmosify wants [--cancel <id>]
atmosify shop status
```

---

## 7. Phases

| Phase | Scope | Network | Exit test |
|---|---|---|---|
| **S-A: inbox loop** ✅ v0.3 | Shared `music_dir`, `shop` crate, polling watcher, safe unzip, gate, WAV→FLAC, filing, render queue on the Simple-mode recipe, AWS cap, `import`, `inbox` | none (AWS as today) | A Beatport-style WAV dropped into `~/Downloads` becomes `Music/…/…flac`, and an Atmos `.mp4` appears in the Player |
| **S-B: search and buy** ✅ v0.4, as the Store window (§4.13) | MusicBrainz songs and artist search, `stores.toml` with routes, Wants (single and batch), matcher, "owned", *Get music* tab, `find` / `want` | MusicBrainz | **Bad Computer batch:** artist search → tick ten → Buy → buy on Beatport (or SoundScout) → ten Atmos files in the Player, Wants *done*. *Walking on the Moon* goes through the loose-Want path |
| **S-C: free and polish** | Internet Archive inline download, whole-album Wants, notifications | + archive.org | One-click live recording → Atmos |
| **S-D: accelerators** (optional) | Bandcamp inline search and collection sync (if you decide yes), Qobuz with a partner key, pasted streaming links via Odesli | + stores | Bandcamp purchase lands with no browser download |
| **S-E: later** | CD ripping (`cyanrip`, USB drive), *official Atmos mix exists* badge (TIDAL `mediaTags`) | + tidal | Used CD → Atmos with AccurateRip in the provenance |

---

## 8. Risks

| Risk | Mitigation |
|---|---|
| A store changes its URLs or endpoints | Stores and routes are data, Link tier is the default, and the inbox always works |
| Wrong match renders the wrong song | Auto-match only at ≥ 0.9; Extended or edited mixes need a click |
| A malicious download | Zip guards, an extension allowlist, staging, and ffprobe or ffmpeg in subprocesses only |
| Silent AWS spend (Atmos on by default) | Estimate on Buy, plus a $5/month cap with *needs OK* beyond it |
| SoundScout terms (formats, caps, keep after cancel) | Verify in the trial before relying on it. Beatport is the fallback |
| Clash with v0.13 work | Shared-config change coordinated, Player untouched, sidecar change additive |

---

## 9. Decisions (proposed; renumber when folded in)

| ID | Decision |
|---|---|
| DS1 | Atmosify never takes payment or stores store passwords. Purchases happen in your browser |
| DS2 | The polling inbox watcher is the universal acquisition path. Store adapters are optional, data-driven (`stores.toml`, label routes), and Link tier by default |
| DS3 | Music network I/O lives in a new `shop` crate with blocking `ureq`. `engine` stays offline |
| DS4 | DRM-free files only (bought, owned or free). No stream capture, DRM circumvention or scraped keys |
| DS5 | Sources are filed under the shared music folder. Lossy is rejected. FLAC and ALAC are never touched. WAV/AIFF is packed to FLAC bit-exactly. Wants are JSON. Renders default to the Want's snapshot of Simple mode (Atmos AWS, 5.1.2-FH), with a monthly AWS cap |

---

## 10. Open questions

1. ✅ Genres: EDM, then classic, 90s and 2000s rock, alternative, emo and punk → routes (§4.4).
2. ✅ No Qobuz Sublime.
3. ✅ CD ripping later (S-E).
4. ✅ Sources go to the configured music folder (§4.2).
5. ✅ Default render: Atmos 5.1.2-FH with real Atmos on.
6. **Still open:** the Bandcamp sync. Per-track buying is fine for now, so S-D can wait.
7. **New:** which *Walking on the Moon* do you mean (another artist, a remix, a link)?
8. ✅ SoundScout's free trial first, for the Monstercat songs. Still to learn from it: the formats, the download cap, and whether you keep the files after cancelling. Beatport is the fallback.
9. Deferred to S-B: a shared `atmosify.toml` for the folders (S-A uses `shop.toml`'s `library_dir` and `renders_dir`, defaults matching the GUI's).
10. ✅ AWS cap $5/month (`aws_monthly_cap_usd`).
11. MusicBrainz contact for the User-Agent: a URL or address you're happy to send, or leave it generic.

---

## Sources

- SoundScout / Monstercat: [Gold is now SoundScout](https://www.monstercat.com/gold) · [SoundScout plans](https://soundscout.com/pricing/plans?term=Annual) · [SoundScout FAQ](https://soundscout.com/contact-us#faq) · [Monstercat Gold (fan wiki)](https://monstercat.fandom.com/wiki/Monstercat_Gold) · [SoundScout review](https://streamermusic.com/stream-safe-music/soundscout/) · [Gold downloads in MP3, FLAC & WAV (2019)](https://x.com/Monstercat/status/1177708243109498882)
- Bad Computer: [Monstercat artist page](https://Monstercat.com/artist/badcomputer) · [Beatport: Riddle](https://www.beatport.com/ja/release/riddle/2925955) · [Beatport: 4D](https://www.beatport.com/track/4d/18372971) · MusicBrainz recording search (ISRCs above)
- Qobuz: [Sublime](https://www.qobuz.com/us-en/music/streaming/offers/sublime/hifi-sublime-plus-yearly-streaming) · [Browser downloads (Linux)](https://help.qobuz.com/en/articles/369150-download-full-albums-without-qobuz-downloader) · [API listing](https://apis.io/providers/qobuz/)
- Bandcamp: [Bandcamp Clubs](https://blog.bandcamp.com/2025/09/01/discover-bandcamp-clubs-curated-music-experiences/) · [Clubs at $13/mo](https://www.musicbusinessworldwide.com/bandcamp-launches-human-curated-bandcamp-clubs-at-13-a-month/) · [bandsnatch](https://lib.rs/crates/bandsnatch) · [bandcampsync](https://pypi.org/project/bandcampsync/)
- Closures: [Juno Download shuts down](https://www.digitaldjtips.com/juno-download-shuts-down-after-20-years/) · [MassiveMusic notice](https://distribution-support.studio.massivemusic.com/news/18/juno-download-has-closed-as-of-31-may-2026.aspx) · [Comparison of digital music stores](https://en.wikipedia.org/wiki/Comparison_of_digital_music_stores) · [7digital](https://en.wikipedia.org/wiki/7digital)
- DJ pools: [Digital DJ Pool pricing](https://digitaldjpool.com/pricing/) · [Record pools compared](https://www.thedjrevolution.com/best-record-pools-for-djs/) · [zipDJ terms](https://www.zipdj.com/?p=33443) · [Beatport store notes](https://dj.community/track-stores/beatport)
- Other: [nugs.net plans](https://help.nugs.net/support/solutions/articles/6000081182-how-much-are-subscriptions-and-what-is-included-) · [Live Music Archive](https://help.archive.org/help/live-music-archive-etree-org/) · [MusicBrainz API](https://musicbrainz.org/doc/MusicBrainz_API) · [Rate limiting](https://musicbrainz.org/doc/MusicBrainz_API/Rate_Limiting) · [eMusic](https://en.wikipedia.org/wiki/EMusic)
