#!/usr/bin/env bash
# Spike S7: Dolby Digital Plus (and DD+ Atmos) bitstream passthrough to the RX-V6A.
#
#   tools/dd-check.sh ddp51               # plain DD+ 5.1 channel check: encode with ffmpeg, bitstream it.
#                                         #   Proves the passthrough path. (Not Atmos: ffmpeg can't make Atmos.)
#   tools/dd-check.sh thd51               # same as a lossless Dolby TrueHD 5.1 stream (ffmpeg's experimental
#                                         #   encoder), bitstreamed as MAT in HBR mode (8 ch x 192 kHz).
#   tools/dd-check.sh play FILE [--labels schedule.tsv]
#                                         # bitstream an AC-3 / E-AC-3 / TrueHD (incl. Atmos) file's first audio
#                                         #   track (.ec3 .ac3 .thd .mp4 .mkv ...), printing timed labels if given.
#   tools/dd-check.sh atmos-src OUTDIR    # write the Atmos channel-check source for AWS MediaConvert:
#                                         #   16 mono 48 kHz/24-bit WAVs in MediaConvert's 9.1.6 order,
#                                         #   schedule.tsv, and a job template (job.json.tmpl).
#   options: -D hdmi:CARD=NVidia,DEV=1  --level -30  --seconds 5  --gap 1  --lead 10  --silent
#
# Set the V6A to its PC input; volume low (~-40 dB). Any mode is fine for bitstreams: the V6A
# decodes them itself (expect "Dolby Digital Plus" for ddp51, "Dolby Atmos" for a real Atmos file).
set -euo pipefail

mode="${1:-}"; shift || true
dev=""; level_db=-30; secs=5; gap=1; lead=10; silent=0; labels=""; pos=()
while [[ $# -gt 0 ]]; do
  case "$1" in
    -D) dev="$2"; shift 2 ;;
    --level) level_db="$2"; shift 2 ;;
    --seconds) secs="$2"; shift 2 ;;
    --gap) gap="$2"; shift 2 ;;
    --lead) lead="$2"; shift 2 ;;
    --silent) silent=1; shift ;;
    --labels) labels="$2"; shift 2 ;;
    -*) echo "unknown arg: $1" >&2; exit 2 ;;
    *) pos+=("$1"); shift ;;
  esac
done
usage() { sed -n '2,18p' "$0"; exit 2; }
for t in aplay ffmpeg ffprobe awk; do command -v "$t" >/dev/null || { echo "missing: $t" >&2; exit 1; }; done

tmp=$(mktemp -d); ap_pid=""
trap 'rm -rf "$tmp"; [[ -n "$ap_pid" ]] && kill "$ap_pid" 2>/dev/null || true' EXIT

find_dev() {  # ALSA "hdmi:" alias of the receiver link (its ELD carries the TV's name: S90H)
  [[ -n "$dev" ]] && return
  dev=$(aplay -L 2>/dev/null | awk '/^hdmi:CARD=/{d=$0; next} d && /S90H/{print d; exit}')
  [[ -n "$dev" ]] || { echo "Could not find the S90H/V6A HDMI alias; pass -D hdmi:CARD=...,DEV=..." >&2; exit 1; }
}

make_segment() {  # $1 = out wav (mono f32): pink noise at --level dBFS RMS, 50 ms fades (or silence)
  local raw="$tmp/raw.wav" gain_db=0 rms fade_out
  if [[ $silent -eq 1 ]]; then
    ffmpeg -hide_banner -loglevel error -y -f lavfi -i "anullsrc=r=48000:cl=mono" -t "$secs" -c:a pcm_f32le "$raw"
  else
    ffmpeg -hide_banner -loglevel error -y -f lavfi -i "anoisesrc=color=pink:r=48000:amplitude=0.25:seed=7" \
      -t "$secs" -c:a pcm_f32le "$raw"
    rms=$(ffmpeg -hide_banner -nostats -i "$raw" -af astats=measure_perchannel=none -f null - 2>&1 \
      | awk -F': ' '/RMS level dB/{v=$2} END{print v}')
    gain_db=$(awk -v t="$level_db" -v r="$rms" 'BEGIN{printf "%.2f", t-r}')
  fi
  fade_out=$(awk -v s="$secs" 'BEGIN{print s-0.05}')
  ffmpeg -hide_banner -loglevel error -y -i "$raw" \
    -af "volume=${gain_db}dB,afade=t=in:d=0.05,afade=t=out:st=${fade_out}:d=0.05" -c:a pcm_f32le "$1"
}

slot_time() { awk -v l="$lead" -v s="$secs" -v g="$gap" -v k="$1" 'BEGIN{print l + k*(s+g)}'; }
total_len() { awk -v l="$lead" -v s="$secs" -v g="$gap" -v n="$1" 'BEGIN{print l + n*(s+g) + 1}'; }

# Place the segment at slot $3 in a mono file of length $2 (slot -1 = silent).
place_mono() {  # $1 = out, $2 = total seconds, $3 = slot, $4 = codec
  if [[ "$3" -lt 0 ]]; then
    ffmpeg -hide_banner -loglevel error -y -f lavfi -i "anullsrc=r=48000:cl=mono" -t "$2" -c:a "$4" "$1"
  else
    local ms; ms=$(awk -v t="$(slot_time "$3")" 'BEGIN{printf "%d", t*1000}')
    ffmpeg -hide_banner -loglevel error -y -i "$tmp/seg.wav" \
      -af "adelay=delays=${ms}:all=1,apad=whole_dur=$2,atrim=end=$2" -ar 48000 -c:a "$4" "$1"
  fi
}

print_labels_live() {  # $1 = schedule.tsv (seconds<TAB>label); runs while $ap_pid plays
  local start; start=$(date +%s%N)
  while IFS=$'\t' read -r t lbl; do
    local target_ns; target_ns=$(awk -v t="$t" -v s="$start" 'BEGIN{printf "%d", s + t*1e9}')
    while (( $(date +%s%N) < target_ns )); do
      kill -0 "$ap_pid" 2>/dev/null || return 0; sleep 0.05
    done
    echo "  $(awk -v t="$t" 'BEGIN{printf "%d:%05.2f", int(t/60), t-60*int(t/60)}')  ▶ $lbl"
  done < "$1"
}

bitstream() {  # $1 = media file; plays its first audio track as IEC 61937 over HDMI
  find_dev
  local codec rate fs ch=2
  codec=$(ffprobe -v error -select_streams a:0 -show_entries stream=codec_name -of default=nokey=1:noprint_wrappers=1 "$1")
  codec=${codec//[^a-z0-9]/}   # guard against stray separators from some ffprobe formats
  case "$codec" in
    ac3)  rate=48000;  fs=0x02 ;;
    eac3) rate=192000; fs=0x0e ;;          # IEC 61937-3: E-AC-3 runs at 4x the audio rate
    truehd) rate=192000; fs=0x09; ch=8 ;;  # IEC 61937-9 MAT: HBR, 8 ch x 192 kHz (768 kHz frame rate)
    *) echo "unsupported codec for passthrough: $codec (expected ac3/eac3/truehd)" >&2; exit 1 ;;
  esac
  local profile; profile=$(ffprobe -v error -select_streams a:0 -show_entries stream=profile,channels,channel_layout,bit_rate -of compact=p=0 "$1")
  echo "Bitstreaming $1"
  echo "  stream: $codec $profile"
  echo "  device: $dev  (IEC 61937, ${ch} ch x ${rate} Hz, non-audio)"
  ffmpeg -hide_banner -loglevel error -i "$1" -map 0:a:0 -c copy -f spdif "$tmp/burst.spdif"
  [[ -n "${DDCHECK_KEEP:-}" ]] && cp "$1" "$DDCHECK_KEEP/"   # debug: keep the encoded stream
  aplay -q -D "${dev},AES0=0x06,AES1=0x82,AES2=0x00,AES3=${fs}" -t raw -f S16_LE -c "$ch" -r "$rate" "$tmp/burst.spdif" &
  ap_pid=$!
  if [[ -n "$labels" ]]; then print_labels_live "$labels"; fi
  wait "$ap_pid" || { echo "ERROR: aplay failed" >&2; ap_pid=""; exit 1; }
  ap_pid=""
}

case "$mode" in
  ddp51|thd51)
    names=("Front Left" "Front Right" "Center" "LFE (sub only)" "Surround Left" "Surround Right")
    make_segment "$tmp/seg.wav"
    total=$(total_len 6)
    : > "$tmp/schedule.tsv"
    for k in 0 1 2 3 4 5; do
      place_mono "$tmp/ch$k.wav" "$total" "$k" pcm_f32le
      printf '%s\t%s\n' "$(slot_time "$k")" "${names[$k]}" >> "$tmp/schedule.tsv"
    done
    ffmpeg -hide_banner -loglevel error -y \
      $(for k in 0 1 2 3 4 5; do printf -- '-i %s ' "$tmp/ch$k.wav"; done) \
      -filter_complex "[0:a][1:a][2:a][3:a][4:a][5:a]join=inputs=6:channel_layout=5.1(side):map=0.0-FL|1.0-FR|2.0-FC|3.0-LFE|4.0-SL|5.0-SR[a]" \
      -map "[a]" $( [[ $mode == thd51 ]] && echo "-c:a truehd -strict experimental -sample_fmt s32p" || echo "-c:a eac3 -b:a 640k" ) \
      -f $( [[ $mode == thd51 ]] && echo truehd || echo eac3 ) "$tmp/$mode.bin"
    fmt=$( [[ $mode == thd51 ]] && echo "Dolby TrueHD" || echo "Dolby Digital Plus" )
    echo "${fmt} 5.1 channel check ($( [[ $silent -eq 1 ]] && echo SILENT || echo "${level_db} dBFS pink, ${secs} s each"), starts after ${lead} s)."
    echo "Expect the V6A to show ${fmt}. Note which speaker each line comes out of."
    labels="$tmp/schedule.tsv"
    bitstream "$tmp/$mode.bin"
    echo "Done." ;;

  play)
    [[ ${#pos[@]} -eq 1 ]] || usage
    bitstream "${pos[0]}"
    echo "Done." ;;

  atmos-src)
    [[ ${#pos[@]} -eq 1 ]] || usage
    out="${pos[0]}"; mkdir -p "$out"
    # MediaConvert's required selector order (9.1.6): L R C LFE Ls Rs Lrs Rrs Lw Rw Ltf Rtf Ltm Rtm Ltr Rtr
    order=(L R C LFE Ls Rs Lrs Rrs Lw Rw Ltf Rtf Ltm Rtm Ltr Rtr)
    # Test sequence: the 5.1.4 speakers (your room once an A6A arrives; the V6A renders 5.1.2-FH).
    seq=(L R C LFE Ls Rs Ltf Rtf Ltr Rtr)
    declare -A label=([L]="Front Left" [R]="Front Right" [C]="Center" [LFE]="LFE (sub only)"
      [Ls]="Surround Left" [Rs]="Surround Right" [Ltf]="TOP FRONT Left (front height)"
      [Rtf]="TOP FRONT Right (front height)" [Ltr]="TOP REAR Left (rear height)" [Rtr]="TOP REAR Right (rear height)")
    make_segment "$tmp/seg.wav"
    total=$(total_len ${#seq[@]})
    : > "$out/schedule.tsv"
    for i in "${!order[@]}"; do
      ch=${order[$i]}; slot=-1
      for k in "${!seq[@]}"; do [[ ${seq[$k]} == "$ch" ]] && slot=$k; done
      f=$(printf '%s/%02d_%s.wav' "$out" $((i + 1)) "$ch")
      place_mono "$f" "$total" "$slot" pcm_s24le
    done
    for k in "${!seq[@]}"; do printf '%s\t%s\n' "$(slot_time "$k")" "${label[${seq[$k]}]}" >> "$out/schedule.tsv"; done
    # Job template: fill in {{BUCKET}} and {{ROLE_ARN}} (see DESIGN.md S7).
    python3 -I - "$out" <<'EOF'
import json, os, sys
out = sys.argv[1]
order = "L R C LFE Ls Rs Lrs Rrs Lw Rw Ltf Rtf Ltm Rtm Ltr Rtr".split()
src = "s3://{{BUCKET}}/atmos-check/src/"
sels = {f"Audio Selector {i+1}": {"ExternalAudioFileInput": f"{src}{i+1:02d}_{c}.wav"} for i, c in enumerate(order)}
sels["Audio Selector 1"]["DefaultSelection"] = "DEFAULT"
job = {
  "Role": "{{ROLE_ARN}}",
  "Settings": {
    "Inputs": [{
      "FileInput": f"{src}01_L.wav",
      "AudioSelectors": sels,
      "AudioSelectorGroups": {"Atmos": {"AudioSelectorNames": list(sels.keys())}},
    }],
    "OutputGroups": [{
      "Name": "File Group",
      "OutputGroupSettings": {"Type": "FILE_GROUP_SETTINGS",
        "FileGroupSettings": {"Destination": "s3://{{BUCKET}}/atmos-check/out/atmos-check"}},
      "Outputs": [{
        "ContainerSettings": {"Container": "MP4"},
        "AudioDescriptions": [{
          "AudioSourceName": "Atmos",
          "CodecSettings": {"Codec": "EAC3_ATMOS", "Eac3AtmosSettings": {
            "Bitrate": 768000, "CodingMode": "CODING_MODE_9_1_6", "SampleRate": 48000,
            "BitstreamMode": "COMPLETE_MAIN", "DialogueIntelligence": "DISABLED",
            "DynamicRangeControl": "SPECIFIED", "DynamicRangeCompressionLine": "NONE",
            "DynamicRangeCompressionRf": "NONE", "MeteringMode": "ITU_BS_1770_4"}}
        }]
      }]
    }]
  }
}
json.dump(job, open(os.path.join(out, "job.json.tmpl"), "w"), indent=2)
EOF
    echo "Wrote $out: 16 mono WAVs ($(awk -v t="$total" 'BEGIN{printf "%.0f", t}') s each), schedule.tsv, job.json.tmpl"
    echo "Test order: ${seq[*]}" ;;

  *) usage ;;
esac
