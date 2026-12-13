# config/

Optional system recipes (DESIGN §11.1). Atmosify itself needs none of these: it opens the
ALSA hw device directly and sets the channel map itself.

## ELD override for third-party players (unverified, low priority)

The RX-V6A's EDID advertises plain 7.1 (`speakers 0x5f`), so Linux only *lists* 7.1-style
channel maps and players that pick from the listed maps (mpv's ALSA output, PipeWire with
`api.alsa.use-chmap = true`) never choose front heights. As root:

```sh
echo "speakers 0x15f" > /proc/asound/card1/eld#0.0   # 7.1 + FLH/FRH bit
```

The driver then lists allocation 0x2F (5.1.2-FH). It resets whenever the ELD refreshes (AVR
power cycle, hotplug), so it would need a udev rule. **Moot on the RX-V6A**, which rejects
CA 0x2F over PCM (S1, 2026-12-13); kept for AVRs that accept PCM heights.
