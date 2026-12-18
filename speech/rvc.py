"""Single-speaker RVC v2 inference for the pinned 40 kHz F0 checkpoints."""

import hashlib
import io
import json
import math
from pathlib import Path

import numpy as np
import onnxruntime as ort
import torch
import torch.nn.functional as F

from rvc_tuning import apply_events, pause_events, shape_pitch, tone


class Decoder:
    """Fixed RVC architecture, batch size one, no training or padded sequences."""

    def __init__(self, path, digest):
        data = path.read_bytes()
        if hashlib.sha256(data).hexdigest() != digest:
            raise ValueError("Повреждена модель голоса RVC.")
        model = torch.load(io.BytesIO(data), map_location="cpu", weights_only=True)
        if (model["version"], model["f0"], model["config"][-1]) != ("v2", 1, 40000):
            raise ValueError("Ожидалась модель RVC v2 с F0, 40 кГц.")
        self.w = w = {k: v.float() for k, v in model["weight"].items()}
        # Fold weight normalization once, outside the audio loop.
        for key in list(w):
            if key.endswith(".weight_v"):
                v = w.pop(key)
                g = w.pop(key[:-1] + "g")
                w[key[:-2]] = v * (g / v.norm(dim=(1, 2), keepdim=True))
        # Only the convolution-heavy vocoder runs on Metal. Keep the attention
        # and pitch stages on CPU (scatter operations vary across MPS versions).
        self.device = "mps" if torch.backends.mps.is_available() else "cpu"
        self.voice = w["emb_g.weight"][:1, :, None]
        self.move_vocoder(self.device)

    def move_vocoder(self, device):
        self.device = device
        self.condition = self.voice.to(device)
        for key in self.w:
            if key.startswith("dec.") and not key.startswith("dec.m_source."):
                self.w[key] = self.w[key].to(device)

    def conv(self, name, x, dilation=1):
        return F.conv1d(x, self.w[name + ".weight"], self.w.get(name + ".bias"),
                        padding="same", dilation=dilation)

    def encode(self, features, pitch):
        w = self.w
        x = F.linear(features, w["enc_p.emb_phone.weight"], w["enc_p.emb_phone.bias"])
        x = F.leaky_relu((x + w["enc_p.emb_pitch.weight"][pitch]) * math.sqrt(192), 0.1)
        x = x.transpose(1, 2)
        # Each head shares a learned relative position table for offsets -10..10.
        n = pitch.numel()
        pos = torch.arange(n)
        offsets = pos[None, :] - pos[:, None] + 10
        offsets[(offsets < 0) | (offsets > 20)] = 21
        offsets = offsets.expand(2, n, n)
        for i in range(6):
            name = f"enc_p.encoder.attn_layers.{i}."
            q, k, v = (self.conv(name + "conv_" + c, x).reshape(2, 96, n).transpose(1, 2)
                       for c in "qkv")
            q = q / math.sqrt(96)
            relative = q @ w[name + "emb_rel_k"].transpose(1, 2)
            score = q @ k.transpose(1, 2) + F.pad(relative, (0, 1)).gather(2, offsets)
            attention = score.softmax(dim=-1)
            local = torch.zeros(2, n, 22).scatter_add_(2, offsets, attention)
            heads = attention @ v + local[:, :, :21] @ w[name + "emb_rel_v"]
            out = self.conv(name + "conv_o", heads.transpose(1, 2).reshape(1, 192, n))
            x = self.norm(x + out, i, 1)
            ff = f"enc_p.encoder.ffn_layers.{i}."
            out = self.conv(ff + "conv_2", self.conv(ff + "conv_1", x).relu())
            x = self.norm(x + out, i, 2)
        mean, log_scale = self.conv("enc_p.proj", x).chunk(2, 1)
        return mean + log_scale.exp() * torch.randn_like(mean) * (2 / 3)

    def norm(self, x, layer, step):
        name = f"enc_p.encoder.norm_layers_{step}.{layer}."
        return F.layer_norm(x.transpose(1, 2), (192,), self.w[name + "gamma"],
                            self.w[name + "beta"]).transpose(1, 2)

    def reverse_flow(self, x):
        for i in (6, 4, 2, 0):
            name = f"flow.flows.{i}."
            a, b = x.flip(1).chunk(2, 1)
            h = self.conv(name + "pre", a)
            cond = self.conv(name + "enc.cond_layer", self.voice)
            skip = 0
            for j, bias in enumerate(cond.chunk(3, 1)):
                gates = self.conv(name + f"enc.in_layers.{j}", h) + bias
                left, right = gates.chunk(2, 1)
                out = self.conv(name + f"enc.res_skip_layers.{j}", left.tanh() * right.sigmoid())
                if j < 2:
                    residual, out = out.chunk(2, 1)
                    h = h + residual
                skip = skip + out
            x = torch.cat((a, b - self.conv(name + "post", skip)), 1)
        return x

    def residual(self, x, index):
        name = f"dec.resblocks.{index}."
        for j, dilation in enumerate((1, 3, 5)):
            h = self.conv(name + f"convs1.{j}", F.leaky_relu(x, 0.1), dilation)
            x = x + self.conv(name + f"convs2.{j}", F.leaky_relu(h, 0.1))
        return x

    def generate(self, z, source):
        x = self.conv("dec.conv_pre", z) + self.conv("dec.cond", self.condition)
        for i, stride in enumerate((10, 10, 2, 2)):
            up, noise = f"dec.ups.{i}.", f"dec.noise_convs.{i}."
            weight = self.w[up + "weight"]
            x = F.conv_transpose1d(F.leaky_relu(x, 0.1), weight, self.w[up + "bias"],
                                   stride, (weight.shape[2] - stride) // 2)
            hop = source.shape[-1] // x.shape[-1]
            x = x + F.conv1d(source, self.w[noise + "weight"], self.w[noise + "bias"],
                             hop, hop // 2)
            x = sum(self.residual(x, i * 3 + j) for j in range(3)) / 3
        return self.conv("dec.conv_post", F.leaky_relu(x)).tanh()

    @torch.inference_mode()
    def convert(self, features, f0):
        # RVC coarse pitch bins and a phase-continuous source at 400 samples/frame.
        mel = torch.log1p(f0 / 700)
        lo, hi = math.log1p(50 / 700), math.log1p(1100 / 700)
        pitch = (1 + 254 * (mel - lo) / (hi - lo)).round().clamp(1, 255).long()
        z = self.reverse_flow(self.encode(features, pitch))
        hz = f0.repeat_interleave(400)
        phase = hz.double().cumsum(0) * (2 * math.pi / 40000)
        noise = torch.randn_like(hz)
        signal = torch.where(hz > 0, 0.1 * phase.sin().float() + 0.003 * noise, noise / 30)
        source = (signal * self.w["dec.m_source.l_linear.weight"] +
                  self.w["dec.m_source.l_linear.bias"]).tanh()
        source = source.view(1, 1, -1)
        try:
            result = self.generate(z.to(self.device), source.to(self.device)).cpu()
        except (NotImplementedError, RuntimeError):
            if self.device == "cpu":
                raise
            self.move_vocoder("cpu")
            result = self.generate(z, source)
        return result.flatten().numpy()


def mel_bank():
    """RMVPE's 128 HTK bands, normalized by bandwidth."""
    hz = 700 * np.expm1(np.linspace(np.log1p(30 / 700), np.log1p(8000 / 700), 130))
    bins = np.fft.rfftfreq(1024, 1 / 16000)
    ramps = (bins - hz[:-1, None]) / np.diff(hz)[:, None]
    bank = np.maximum(0, np.minimum(ramps[:-1], 1 - ramps[1:]))
    return (bank * (2 / (hz[2:] - hz[:-2]))[:, None]).astype(np.float32)


def lowpass(samples, rate, cutoff, half_width=32):
    # Filter before linear downsampling to avoid folding high frequencies into speech.
    taps = np.arange(-half_width, half_width + 1)
    kernel = np.sinc(2 * cutoff / rate * taps) * np.hanning(len(taps))
    return np.convolve(np.pad(samples, half_width, mode="reflect"), kernel / kernel.sum(), mode="valid")


class Converter:
    def __init__(self, path):
        options = ort.SessionOptions()
        options.intra_op_num_threads = 3
        options.inter_op_num_threads = 1

        def session(name):
            return ort.InferenceSession(str(path / name), sess_options=options,
                                        providers=["CPUExecutionProvider"])

        self.hubert = session("hubert_v2.onnx")
        self.rmvpe = session("rmvpe_model.onnx")
        self.bank = mel_bank()
        self.speaker = None
        self.voices = {}
        for src in json.loads(Path(__file__).with_name("models.json").read_text())["rvc"]:
            if "speaker" in src:
                (name, (_, digest)), = src["files"].items()
                self.voices[src["speaker"]] = (path / name, digest)

    def select(self, speaker):
        if self.speaker != speaker:
            self.decoder = Decoder(*self.voices[speaker])
            self.speaker = speaker

    def pitch(self, samples):
        frames = np.lib.stride_tricks.sliding_window_view(
            np.pad(samples, 512, mode="reflect"), 1024)[::160]
        spectrum = np.abs(np.fft.rfft(frames * np.hanning(1025)[:-1])).astype(np.float32)
        mel = np.log(np.maximum(self.bank @ spectrum.T, 1e-5))
        padded = np.pad(mel, ((0, 0), (0, -mel.shape[1] % 32)), mode="reflect")
        scores = self.rmvpe.run(None, {"mel": padded[None]})[0][0, :len(frames) - 1]
        # Average nine bins around the strongest candidate, mask unvoiced frames.
        bins = scores.argmax(1)[:, None] + np.arange(-4, 5)
        weights = np.take_along_axis(np.pad(scores, ((0, 0), (4, 4))), bins + 4, axis=1)
        center = (bins * weights).sum(1) / np.maximum(weights.sum(1), 1e-8)
        hz = 10 * np.exp2((1997.3794084376191 + 20 * center) / 1200)
        return torch.from_numpy(np.where(scores.max(1) > 0.03, hz, 0).astype(np.float32))

    def convert(self, samples, tuning):
        f0 = shape_pitch(self.pitch(samples), tuning)
        encoded = self.hubert.run(None, {"input_values": samples[None]})[0]
        # ContentVec uses a 20 ms stride, the synthesizer uses 10 ms.
        features = np.repeat(encoded, 2, axis=1)
        features = np.pad(features, ((0, 0), (0, len(f0) - features.shape[1]), (0, 0)), mode="edge")
        return self.decoder.convert(torch.from_numpy(features), f0)

    def stream(self, audio, rate, *, text="", tuning=None, native=False):
        # Bound attention memory and start playback before the end of long phrases.
        # All windows lie on the same 20 ms grid, with 200 ms of left context.
        if len(audio) < rate // 100:
            raise ValueError("Недостаточно звука для RVC.")
        tuning = tuning or {}
        events = pause_events(audio, rate, text, tuning)
        size = round(len(audio) * 16000 / rate)
        if native and rate == 48000:
            # One filtered decimation for HuBERT and RMVPE, no intermediate PCM.
            samples = lowpass(audio, rate, 7500, half_width=128)[::3][:size]
        else:
            audio = lowpass(audio, rate, 7500)
            samples = np.interp(np.arange(size) * (rate / 16000), np.arange(len(audio)), audio)
        samples = np.pad(samples, (0, -size % 320)).astype(np.float32)
        power = np.mean(samples.reshape(-1, 320) ** 2, axis=1)
        total = len(power)
        # Keep a fixed 128-frame decoder shape to reuse the compiled Metal graph.
        samples = np.pad(samples, (3200, 64 * 320), mode="reflect")
        start, tail = 0, None
        while start < total:
            # Absorb tiny tails so every subsequent block covers the crossfade.
            end = total
            if total - start > 49:
                end = start + 38 + int(np.argmin(power[start + 38:start + 45]))
            decoded = self.convert(samples[start * 320:(start + 64) * 320], tuning)
            decoded = tone(decoded, tuning)
            if not native:
                decoded = lowpass(decoded, 40000, 10200)
            length = (end - start) * 800
            if end == total:
                length = round(size * 2.5) - start * 800
            block = decoded[8000:8000 + length]
            if tail is not None:
                fade = np.linspace(0, 1, len(tail), dtype=np.float32)
                block[:len(tail)] = tail * (1 - fade) + block[:len(tail)] * fade
            tail = decoded[8000 + length:8000 + length + 800]
            yield apply_events(block, start * 800, events), 40000
            start = end
