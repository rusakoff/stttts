"""Optional per-voice processing. Times here refer to the untrimmed RVC stream."""

import re

import numpy as np


RATE = 40000


def shape_pitch(f0, tuning):
    """Expand log pitch around the source speaker's typical F0, without voicing silence."""
    import torch

    shift = max(-4, min(4, int(tuning.get("pitch", 0))))
    extra = {"wider": 0.20, "wide": 0.40}.get(tuning.get("range"), 0)
    if not shift and not extra:
        return f0
    # A stable centre avoids a pitch jump when the next window starts mid-word.
    centre = 120 if tuning.get("source") == "aidar" else 94
    distance = 12 * torch.log2(f0.clamp_min(1) / centre)
    semitones = shift + (extra * distance).clamp(-2.5, 2.5)
    adjusted = f0 * torch.exp2(semitones / 12)
    return torch.where(f0 > 0, adjusted.clamp(50, 1100), f0)


def tone(samples, tuning):
    """Process full context windows so FIR edges and envelope ramps fall outside playback."""
    eq = tuning.get("eq")
    result = samples
    if eq in ("warm", "clear", "both"):
        # Symmetric low-pass differences form two broad bands with no net delay.
        t = np.arange(-256, 257)
        window = np.hanning(len(t))

        def lowpass(hz):
            h = np.sinc(2 * hz / RATE * t) * window
            return h / h.sum()

        kernel = np.zeros_like(window)
        if eq in ("warm", "both"):
            kernel += (10 ** (2.5 / 20) - 1) * (lowpass(360) - lowpass(65))
        if eq in ("clear", "both"):
            kernel += (10 ** (2 / 20) - 1) * (lowpass(4700) - lowpass(1700))
        result = samples + np.convolve(samples, kernel, mode="same")
    if tuning.get("dynamics"):
        # Gently expand syllable contrasts. Keep the gain bounded in quiet gaps.
        hop = RATE // 100
        power = np.mean(result.reshape(-1, hop) ** 2, axis=1)
        envelope = np.convolve(power, np.hanning(15) / 7, mode="same")
        db = 10 * np.log10(envelope + 1e-10)
        gain = 10 ** (np.clip((db + 22) * 0.22, -2.5, 2.5) / 20)
        result = result * np.interp(np.arange(len(result)), (np.arange(len(gain)) + .5) * hop, gain)
    return result


def inhale(length):
    """Quiet synthetic intake of air with a soft attack and a tapering tail."""
    rng = np.random.default_rng()
    t = np.linspace(0, 1, length)
    hz = np.fft.rfftfreq(length, 1 / RATE)
    shape = sum(amp * np.exp(-0.5 * ((hz - centre) / width) ** 2)
                for centre, width, amp in [(850, 300, 1), (1650, 450, .6), (3300, 900, .3)])
    noise = np.fft.irfft(np.fft.rfft(rng.standard_normal(length)) * shape, n=length)
    envelope = np.sin(np.pi * t) ** 1.6 * (1.3 - .6 * t)
    return .004 * noise / max(1e-8, noise.std()) * envelope


def pause_events(audio, rate, text, tuning):
    """Find existing internal pauses in Silero audio, before RVC adds background noise."""
    if not (tuning.get("pauses") or tuning.get("breath")):
        return []
    boundaries = len(re.findall(r"[,;:!?…—.]+\s+\S", text))
    if not boundaries:
        return []
    hop = round(rate * .01)
    frames = audio[:len(audio) // hop * hop].reshape(-1, hop)
    quiet = np.mean(frames ** 2, axis=1) < .004 ** 2
    edges = np.flatnonzero(np.diff(np.r_[False, quiet, False])).reshape(-1, 2)
    gaps = [(a, b) for a, b in edges if b - a >= 8 and a >= 30 and b <= len(frames) - 25]
    # Prefer punctuation-length gaps over short closures inside consonants.
    chosen = sorted(gaps, key=lambda gap: gap[1] - gap[0], reverse=True)[:boundaries]
    events = []
    last_breath = -300
    for a, b in sorted(chosen):
        middle = round((a + b) * .5 * hop * RATE / rate)
        if tuning.get("breath") and b - a >= 20 and a >= 120 and a - last_breath >= 400:
            length = min(260, (b - a) * 10 - 60) * RATE // 1000
            events.append((middle - length // 2, inhale(length)))
            last_breath = a
        elif tuning.get("pauses") and b - a < 25:
            events.append((middle, None))
    return events


def apply_events(block, offset, events):
    """Mix breaths across block boundaries. Extend a short pause exactly once."""
    if not events:
        return block
    block = block.copy()
    cuts = []
    for position, sound in events:
        start = position - offset
        if sound is None:
            if 0 <= start < len(block):
                cuts.append(start)
            continue
        left = max(0, start)
        right = min(len(block), start + len(sound))
        if left < right:
            block[left:right] += sound[left - start:right - start]
    for cut in reversed(cuts):
        # Bridge the two quiet samples instead of cutting a sharp step to zero.
        value = block[cut]
        bridge = value * np.cos(np.linspace(0, np.pi, round(.045 * RATE))) ** 8
        block = np.concatenate((block[:cut], bridge, block[cut:]))
    return block
