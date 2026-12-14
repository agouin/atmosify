#!/usr/bin/env python3
"""Export Meta's official HTDemucs weights to ONNX for Atmosify (DESIGN §8.3a, D4, spike S4).

One-time, offline model conversion. Atmosify never runs Python at runtime.

    python3 -m venv ~/.local/share/atmosify/export-venv
    ~/.local/share/atmosify/export-venv/bin/pip install torch demucs onnx onnxruntime onnxscript \
        --extra-index-url https://download.pytorch.org/whl/cpu
    ~/.local/share/atmosify/export-venv/bin/python -I tools/export-demucs-onnx.py htdemucs_ft

Source: the Demucs author's safetensors on the Hugging Face hub (`adefossez/HTDemucs*`). These
are not pickles, so loading them runs no code. Each file is checked against the sha256 pinned in
`models/manifest.toml` before it is loaded.

What is exported is the network *core*. The STFT/iSTFT stays outside the graph: ONNX has no
iSTFT, and Atmosify reimplements HTDemucs's `_spec`/`_ispec` exactly in Rust:

    inputs   mix  [B, 2, L]          the segment (L = 7.8 s × 44.1 kHz = 343 980)
             mag  [B, 4, 2048, T]    CaC spectrogram of `mix` (T = ⌈L / 1024⌉ = 336),
                                     channel = 2·audio_channel + (0 re, 1 im)
    outputs  spec [B, S, 4, 2048, T] frequency-branch estimate (same CaC layout), denormalised
             wave [B, S, 2, L]       time-branch estimate, denormalised
    model(mix) == istft(spec) + wave

The script verifies that identity against PyTorch, checks ONNX Runtime against PyTorch, and
writes reference vectors that the Rust tests compare against (`testvec/`).

Output: ~/.local/share/atmosify/models/<model>/{<sig>.onnx, model.json, testvec/}
"""

import argparse
import hashlib
import json
import math
import os
import sys
import time
import tomllib
from pathlib import Path

import numpy as np
import torch

from demucs.apply import apply_model
from demucs.hf import hf_repo_name, load_safetensors_model
from demucs.htdemucs import HTDemucs

REPO = Path(__file__).resolve().parent.parent
MANIFEST = REPO / "models" / "manifest.toml"


def sha256(path: Path) -> str:
    h = hashlib.sha256()
    with open(path, "rb") as f:
        for block in iter(lambda: f.read(1 << 20), b""):
            h.update(block)
    return h.hexdigest()


class Core(torch.nn.Module):
    """HTDemucs.forward without `_spec`, `_mask` and `_ispec` (copied from demucs 4.1.0)."""

    def __init__(self, m: HTDemucs):
        super().__init__()
        self.m = m

    def forward(self, mix, mag):
        m = self.m
        x = mag
        B, C, Fq, T = x.shape
        mean = x.mean(dim=(1, 2, 3), keepdim=True)
        std = x.std(dim=(1, 2, 3), keepdim=True)
        x = (x - mean) / (1e-5 + std)
        xt = mix
        meant = xt.mean(dim=(1, 2), keepdim=True)
        stdt = xt.std(dim=(1, 2), keepdim=True)
        xt = (xt - meant) / (1e-5 + stdt)

        saved, saved_t, lengths, lengths_t = [], [], [], []
        for idx, encode in enumerate(m.encoder):
            lengths.append(x.shape[-1])
            inject = None
            if idx < len(m.tencoder):
                lengths_t.append(xt.shape[-1])
                tenc = m.tencoder[idx]
                xt = tenc(xt)
                if not tenc.empty:
                    saved_t.append(xt)
                else:
                    inject = xt
            x = encode(x, inject)
            if idx == 0 and m.freq_emb is not None:
                frs = torch.arange(x.shape[-2], device=x.device)
                emb = m.freq_emb(frs).t()[None, :, :, None].expand_as(x)
                x = x + m.freq_emb_scale * emb
            saved.append(x)
        if m.crosstransformer:
            if m.bottom_channels:
                b, c, f, t = x.shape
                x = x.reshape(b, c, f * t)
                x = m.channel_upsampler(x)
                x = x.reshape(b, -1, f, t)
                xt = m.channel_upsampler_t(xt)
            x, xt = m.crosstransformer(x, xt)
            if m.bottom_channels:
                b, c, f, t = x.shape
                x = x.reshape(b, c, f * t)
                x = m.channel_downsampler(x)
                x = x.reshape(b, -1, f, t)
                xt = m.channel_downsampler_t(xt)
        for idx, decode in enumerate(m.decoder):
            skip = saved.pop(-1)
            x, pre = decode(x, skip, lengths.pop(-1))
            offset = m.depth - len(m.tdecoder)
            if idx >= offset:
                tdec = m.tdecoder[idx - offset]
                length_t = lengths_t.pop(-1)
                if tdec.empty:
                    pre = pre[:, :, 0]
                    xt, _ = tdec(pre, None, length_t)
                else:
                    skip = saved_t.pop(-1)
                    xt, _ = tdec(xt, skip, length_t)
        S = len(m.sources)
        x = x.view(B, S, -1, Fq, T)
        x = x * std[:, None] + mean[:, None]
        xt = xt.view(B, S, -1, mix.shape[-1])
        xt = xt * stdt[:, None] + meant[:, None]
        return x, xt


def test_signal(n: int, rate: int, seed: int) -> np.ndarray:
    """Deterministic stereo test music: a bass line, a chord pad, noisy hats, a 'vocal' glide."""
    rng = np.random.default_rng(seed)
    t = np.arange(n) / rate
    bass = 0.3 * np.sin(2 * np.pi * 55 * t) * (0.6 + 0.4 * np.sign(np.sin(2 * np.pi * 2 * t)))
    pad = sum(0.08 * np.sin(2 * np.pi * f * t + p) for f, p in [(220, 0), (277.2, 1), (329.6, 2)])
    env = np.exp(-((t * 8) % 1) * 30)
    hats = 0.15 * env * rng.standard_normal(n)
    vox = 0.2 * np.sin(2 * np.pi * (440 + 60 * np.sin(2 * np.pi * 0.5 * t)) * t) * (np.sin(2 * np.pi * 0.25 * t) > 0)
    left = bass + pad + 0.7 * hats + vox
    right = bass + 0.8 * pad + 1.0 * hats * np.roll(np.ones(n), 3) + vox
    return np.stack([left, right]).astype(np.float32)


def save_vec(d: Path, name: str, a: np.ndarray):
    a = np.ascontiguousarray(a, dtype="<f4")
    a.tofile(d / f"{name}.f32")
    return {"file": f"{name}.f32", "shape": list(a.shape)}


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("model", choices=["htdemucs", "htdemucs_ft", "htdemucs_6s"])
    ap.add_argument("--out", type=Path, default=Path(os.path.expanduser("~/.local/share/atmosify/models")))
    ap.add_argument("--opset", type=int, default=18)
    args = ap.parse_args()
    torch.set_grad_enabled(False)

    manifest = tomllib.loads(MANIFEST.read_text())
    entry = next(m for m in manifest["model"] if m["id"] == args.model)
    from huggingface_hub import hf_hub_download
    import yaml

    repo_id = entry["hf_repo"]
    assert repo_id == f"adefossez/{hf_repo_name(args.model)}", repo_id
    bag = yaml.safe_load(open(hf_hub_download(repo_id, f"{args.model}.yaml")))
    sigs = bag["models"]
    weights = bag.get("weights") or [[1.0] * len(entry["stems"]) for _ in sigs]
    pinned = {f["sig"]: f["sha256"] for f in entry["weights"]}
    out = args.out / args.model
    (out / "testvec").mkdir(parents=True, exist_ok=True)

    meta = {"id": args.model, "format": 1, "source": f"hf://{repo_id}", "weights": weights, "models": []}
    for k, sig in enumerate(sigs):
        st = Path(hf_hub_download(repo_id, f"{sig}.safetensors"))
        got = sha256(st)
        if got != pinned.get(sig):
            sys.exit(f"{st}: sha256 {got} does not match the manifest ({pinned.get(sig)}); refusing to load")
        model = load_safetensors_model(st)
        assert isinstance(model, HTDemucs), type(model)
        model.eval()
        rate = model.samplerate
        L = int(model.segment * rate)
        T = int(math.ceil(L / model.hop_length))
        S = len(model.sources)
        print(f"[{sig}] sources={model.sources} rate={rate} segment={L} T={T}", flush=True)

        # 1. The split is exact in PyTorch: model(mix) == istft(core.spec) + core.wave.
        core = Core(model).eval()
        mix = torch.from_numpy(test_signal(L, rate, seed=k + 1))[None]
        z = model._spec(mix)
        mag = model._magnitude(z)
        spec, wave = core(mix, mag)
        zout = model._mask(z, spec)
        recon = model._ispec(zout, L) + wave
        full = model(mix)
        err = (recon - full).abs().max().item()
        print(f"  split identity: max |Δ| = {err:.2e}", flush=True)
        assert err < 1e-4, err

        # 2. Export.
        path = out / f"{sig}.onnx"
        t0 = time.time()
        # Example batch of 2: torch.export specialises size-1 dims, which would pin the batch.
        mix_ex = torch.cat([mix, mix.flip(-1)])
        mag_ex = model._magnitude(model._spec(mix_ex))
        torch.onnx.export(
            core, (mix_ex, mag_ex), str(path),
            input_names=["mix", "mag"], output_names=["spec", "wave"],
            opset_version=args.opset, dynamo=True, external_data=False,
            dynamic_shapes={"mix": {0: torch.export.Dim("batch", max=64)}, "mag": {0: torch.export.Dim("batch", max=64)}},
        )
        print(f"  exported {path} ({path.stat().st_size / 1e6:.1f} MB, {time.time() - t0:.0f} s)", flush=True)

        # 3. ONNX Runtime agrees with PyTorch (batch 2 exercises the dynamic batch axis).
        import onnxruntime as ort
        sess = ort.InferenceSession(str(path), providers=["CPUExecutionProvider"])
        mix2 = torch.cat([mix, torch.from_numpy(test_signal(L, rate, seed=99))[None]])
        mag2 = model._magnitude(model._spec(mix2))
        ref_spec, ref_wave = core(mix2, mag2)
        o_spec, o_wave = sess.run(None, {"mix": mix2.numpy(), "mag": mag2.numpy()})
        # Compare what matters: the reconstructed waveform per stem, for the stems this model
        # contributes to in its bag. (Float reassociation in fused kernels costs a little.)
        z2 = model._spec(mix2)
        ref = (model._ispec(model._mask(z2, ref_spec), L) + ref_wave).numpy().astype(np.float64)
        got = (model._ispec(model._mask(z2, torch.from_numpy(o_spec)), L) + torch.from_numpy(o_wave)).numpy()
        snrs = []
        for si, name in enumerate(model.sources):
            r, o = ref[:, si], got[:, si]
            snrs.append(10 * np.log10((r ** 2).sum() / (((o - r) ** 2).sum() + 1e-30)))
        used = [si for si in range(S) if weights[k][si] > 0]
        print("  onnxruntime vs torch, per-stem SNR: " + ", ".join(
            f"{n} {v:.1f} dB{'' if si in used else ' (unused)'}" for si, (n, v) in enumerate(zip(model.sources, snrs))), flush=True)
        # On real music every stem agrees to 72–86 dB (2026-12-13). The synthetic test signal's
        # weak "vocal" is the hard case (~50 dB on the ft vocal model): still ~40 dB under the
        # separation error itself.
        worst = min(snrs[si] for si in used)
        assert worst > 45, f"ONNX Runtime output differs from PyTorch: {worst:.1f} dB SNR"

        # 4. Reference vectors for the Rust side (first model of the bag only: same STFT for all).
        tv = {}
        if k == 0:
            d = out / "testvec"
            tv["mix"] = save_vec(d, "mix", mix[0].numpy())
            tv["mag"] = save_vec(d, "mag", mag[0].numpy())
            tv["full"] = save_vec(d, "full", full[0].numpy())
            # apply_model over a longer excerpt: segmentation + overlap-add, no shifts.
            n = int(rate * 19.3)
            song = torch.from_numpy(test_signal(n, rate, seed=7))
            tv["song"] = save_vec(d, "song", song.numpy())
            sep = apply_model(model, song[None], shifts=0, split=True, overlap=0.25)[0]
            tv["song_sep"] = save_vec(d, "song_sep", sep.numpy())
            print(f"  wrote reference vectors to {d}", flush=True)

        meta["models"].append({
            "sig": sig, "file": path.name, "sha256": sha256(path),
            "sources": list(model.sources), "samplerate": rate, "segment_samples": L, "frames": T,
            "nfft": model.nfft, "hop": model.hop_length, "audio_channels": model.audio_channels,
            "testvec": tv,
        })

    meta["sources"] = meta["models"][0]["sources"]
    meta["exporter"] = {"torch": torch.__version__, "opset": args.opset}
    (out / "model.json").write_text(json.dumps(meta, indent=2))
    print(f"done: {out / 'model.json'}")


if __name__ == "__main__":
    main()
