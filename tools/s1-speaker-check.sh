#!/usr/bin/env bash
# Spike S1: which HDMI LPCM channel allocations does the RX-V6A honor, and where
# does it send each channel?
#
# Plays continuous multichannel streams straight to the ALSA hw device (bypassing
# PipeWire, which cannot set non-advertised channel maps). Each stream starts with
# silence (countdown; lets the V6A lock on), then quiet pink noise on one channel
# at a time, 5 s each with 1 s gaps. Set the V6A to STRAIGHT, volume low (~-40 dB).
#
#   tools/s1-speaker-check.sh 512      # 8ch CA 0x2F  FL FR FC LFE RL RR TFL TFR   (front heights)
#   tools/s1-speaker-check.sh 71       # 8ch CA 0x13  FL FR FC LFE RL RR RLC RRC   (back surrounds)
#   tools/s1-speaker-check.sh flc      # 8ch CA 0x1F  FL FR FC LFE RL RR FLC FRC   (front L/R of center; CEA-861-D)
#   tools/s1-speaker-check.sh tc       # 7ch CA 0x23  FL FR FC LFE RL RR TC  (+NA)  (top center)
#   tools/s1-speaker-check.sh fch      # 7ch CA 0x21  FL FR FC LFE RL RR TFC (+NA)  (front center high)
#   tools/s1-speaker-check.sh fw       # 8ch CA 0x31  FL FR FC LFE RL RR FLW FRW   (front wides)
#   tools/s1-speaker-check.sh sweep    # 512 flc tc fch fw, short form: Center + the extra channels only
#   tools/s1-speaker-check.sh sweep tc fw          # sweep a subset
#   options: -D hw:1,7  --level -30  --seconds 5  --gap 1  --lead 10  --silent
#
# Notes
# - ALSA names HDMI front-height TFL/TFR and front-center-high TFC (kernel
#   hdmi_chmap.c). ALSA's own FLH/FRH/FCH names are NOT mapped for HDMI.
# - HDMI HDA only takes even channel counts, so 7ch allocations carry one NA (silent) channel.
# - "Center" plays first in sweep runs: if it's silent, the V6A rejected the
#   allocation and fell back to 2.0 (that's what 512 did on 2026-12-13).
set -euo pipefail

mode="${1:-}"; shift || true
dev=""; level_db=-30; secs=5; gap=1; lead=10; silent=0; subset=()
while [[ $# -gt 0 ]]; do
  case "$1" in
    -D) dev="$2"; shift 2 ;;
    --level) level_db="$2"; shift 2 ;;
    --seconds) secs="$2"; shift 2 ;;
    --gap) gap="$2"; shift 2 ;;
    --lead) lead="$2"; shift 2 ;;
    --silent) silent=1; shift ;;
    -*) echo "unknown arg: $1" >&2; exit 2 ;;
    *) subset+=("$1"); shift ;;
  esac
done

# mode -> "CA|chmap|labels (comma-separated, same order as chmap)"
declare -A SETS=(
  [512]="0x2F|FL,FR,FC,LFE,RL,RR,TFL,TFR|Front Left,Front Right,Center,LFE (sub only),Surround Left,Surround Right,HEIGHT Left (TFL),HEIGHT Right (TFR)"
  [71]="0x13|FL,FR,FC,LFE,RL,RR,RLC,RRC|Front Left,Front Right,Center,LFE (sub only),Surround Left,Surround Right,BACK Left (RLC),BACK Right (RRC)"
  [flc]="0x1F|FL,FR,FC,LFE,RL,RR,FLC,FRC|Front Left,Front Right,Center,LFE (sub only),Surround Left,Surround Right,FRONT-LEFT-OF-CENTER (FLC),FRONT-RIGHT-OF-CENTER (FRC)"
  [tc]="0x23|FL,FR,FC,LFE,RL,RR,TC,NA|Front Left,Front Right,Center,LFE (sub only),Surround Left,Surround Right,TOP CENTER (TC),(unused)"
  [fch]="0x21|FL,FR,FC,LFE,RL,RR,TFC,NA|Front Left,Front Right,Center,LFE (sub only),Surround Left,Surround Right,FRONT CENTER HIGH (FCH),(unused)"
  [fw]="0x31|FL,FR,FC,LFE,RL,RR,FLW,FRW|Front Left,Front Right,Center,LFE (sub only),Surround Left,Surround Right,WIDE Left (FLW),WIDE Right (FRW)"
)
# ALSA SNDRV_CHMAP_* codes, for checking the driver's readback.
declare -A CODE=([NA]=1 [FL]=3 [FR]=4 [RL]=5 [RR]=6 [FC]=7 [LFE]=8 [RC]=11 [FLC]=12 [FRC]=13 [RLC]=14 [RRC]=15
                 [FLW]=16 [FRW]=17 [TC]=21 [TFL]=22 [TFR]=23 [TFC]=24)

usage() { sed -n '2,25p' "$0"; exit 2; }
sweep=0
case "$mode" in
  sweep) sweep=1; [[ ${#subset[@]} -gt 0 ]] || subset=(512 flc tc fch fw) ;;
  512|71|flc|tc|fch|fw) subset=("$mode") ;;
  *) usage ;;
esac
for m in "${subset[@]}"; do [[ -n "${SETS[$m]:-}" ]] || { echo "unknown set: $m" >&2; usage; }; done

for t in aplay amixer ffmpeg awk; do
  command -v "$t" >/dev/null || { echo "missing: $t" >&2; exit 1; }
done

# Find the HDMI PCM device that the receiver is on (its ELD carries the TV's name: S90H).
if [[ -z "$dev" ]]; then
  line=$(aplay -l | grep -m1 -E 'HDMI.*\[S90H\]' || true)
  [[ -n "$line" ]] || { echo "Could not find the S90H/V6A HDMI device; pass -D hw:<card>,<dev>" >&2; exit 1; }
  dev="hw:$(sed -E 's/^card ([0-9]+):.*/\1/' <<<"$line"),$(sed -E 's/.*device ([0-9]+):.*/\1/' <<<"$line")"
fi
card=$(sed -E 's/^hw:([0-9]+),.*/\1/' <<<"$dev"); pcm=$(sed -E 's/^hw:[0-9]+,([0-9]+).*/\1/' <<<"$dev")

tmp=$(mktemp -d); ap_pid=""
trap 'rm -rf "$tmp"; [[ -n "$ap_pid" ]] && kill "$ap_pid" 2>/dev/null || true' EXIT

# One mono test segment: pink noise at --level dBFS RMS, 50 ms fades (or silence).
seg="$tmp/seg.wav"; raw="$tmp/raw.wav"
if [[ $silent -eq 1 ]]; then
  ffmpeg -hide_banner -loglevel error -y -f lavfi -i "anullsrc=r=48000:cl=mono" -t "$secs" -c:a pcm_f32le "$raw"
  gain_db=0
else
  ffmpeg -hide_banner -loglevel error -y -f lavfi -i "anoisesrc=color=pink:r=48000:amplitude=0.25:seed=7" \
    -t "$secs" -c:a pcm_f32le "$raw"
  rms=$(ffmpeg -hide_banner -nostats -i "$raw" -af astats=measure_perchannel=none -f null - 2>&1 \
    | awk -F': ' '/RMS level dB/{v=$2} END{print v}')
  gain_db=$(awk -v t="$level_db" -v r="$rms" 'BEGIN{printf "%.2f", t-r}')
fi
fade_out=$(awk -v s="$secs" 'BEGIN{print s-0.05}')
ffmpeg -hide_banner -loglevel error -y -i "$raw" \
  -af "volume=${gain_db}dB,afade=t=in:d=0.05,afade=t=out:st=${fade_out}:d=0.05" -c:a pcm_f32le "$seg"

slot_time() { awk -v l="$lead" -v s="$secs" -v g="$gap" -v k="$1" 'BEGIN{print l + k*(s+g)}'; }

wait_until() {  # $1 = seconds (float) since $start
  local target_ns; target_ns=$(awk -v t="$1" -v s="$start" 'BEGIN{printf "%d", s + t*1e9}')
  while (( $(date +%s%N) < target_ns )); do sleep 0.05; done
}

run_set() {  # $1 = set name; plays the stream and prints live labels
  local name="$1" ca chmap labels_csv
  IFS='|' read -r ca chmap labels_csv <<<"${SETS[$name]}"
  local -a chans labels play=()
  IFS=',' read -r -a chans <<<"$chmap"
  IFS=',' read -r -a labels <<<"$labels_csv"
  local n=${#chans[@]}
  if [[ $sweep -eq 1 ]]; then
    play=(2); for ((c = 6; c < n; c++)); do [[ ${chans[$c]} == NA ]] || play+=("$c"); done   # Center + the extras
  else
    for ((c = 0; c < n; c++)); do [[ ${chans[$c]} == NA ]] || play+=("$c"); done
  fi

  # Build one continuous n-channel file: channel c gets the segment at its slot.
  local total; total=$(awk -v l="$lead" -v s="$secs" -v g="$gap" -v p="${#play[@]}" 'BEGIN{print l + p*(s+g) + 1}')
  local wav="$tmp/$name.wav" fc="" merge="" c slot ms
  fc="[0:a]asplit=${#play[@]}"; for slot in "${!play[@]}"; do fc+="[s$slot]"; done; fc+=";"
  for ((c = 0; c < n; c++)); do
    local found=""
    for slot in "${!play[@]}"; do [[ ${play[$slot]} -eq $c ]] && found=$slot; done
    if [[ -n "$found" ]]; then
      ms=$(awk -v t="$(slot_time "$found")" 'BEGIN{printf "%d", t*1000}')
      fc+="[s$found]adelay=delays=${ms}:all=1,apad=whole_dur=${total}[c$c];"
    else
      fc+="anullsrc=r=48000:cl=mono,atrim=end=${total}[c$c];"
    fi
    merge+="[c$c]"
  done
  fc+="${merge}amerge=inputs=${n},atrim=end=${total}[out]"
  ffmpeg -hide_banner -loglevel error -y -i "$seg" -filter_complex "$fc" -map "[out]" \
    -ar 48000 -c:a pcm_s16le "$wav"

  echo "=== Set '$name': ${n}ch, CEA CA $ca, chmap $chmap  $( [[ $silent -eq 1 ]] && echo '(SILENT)')"
  echo "Schedule (from the start of this set):"
  for slot in "${!play[@]}"; do
    awk -v t="$(slot_time "$slot")" -v n="${labels[${play[$slot]}]}" \
      'BEGIN{printf "  %d:%05.2f  %s\n", int(t/60), t - 60*int(t/60), n}'
  done

  aplay -q -D "$dev" -m "$chmap" "$wav" & ap_pid=$!
  start=$(date +%s%N)
  sleep 1
  local got expect=""
  for c in "${chans[@]}"; do expect+="${CODE[$c]},"; done; expect=${expect%,}
  got=$(amixer -c "$card" cget iface=PCM,name='Playback Channel Map',device="$pcm" 2>/dev/null \
    | awk -F'=' '/: values=/{print $2}' | cut -d, -f1-"$n")
  [[ "$got" == "$expect" ]] || echo "WARNING: driver channel map is '$got', expected '$expect'. Results for this set are not valid." >&2

  if [[ -t 1 ]]; then
    local i
    for ((i = lead; i > 0; i--)); do wait_until $(( lead - i )); printf '\rStarting in %2d s (check the V6A signal info now) ' "$i"; done
    printf '\r%60s\r' ""
  else
    echo "Starting in ${lead} s"
  fi
  for slot in "${!play[@]}"; do
    wait_until "$(slot_time "$slot")"
    echo " $((slot + 1))/${#play[@]}  ▶ ${labels[${play[$slot]}]}"
  done
  wait "$ap_pid" || echo "ERROR: aplay failed for set '$name'" >&2
  ap_pid=""
  echo
}

echo "Device: $dev   Level: ${level_db} dBFS RMS pink, ${secs} s per channel   V6A: STRAIGHT mode, volume low"
echo "For each set: note the V6A signal info (format + channels), and which speaker(s) each line comes out of."
echo
for m in "${subset[@]}"; do run_set "$m"; done
echo "Done."
