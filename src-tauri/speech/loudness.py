"""Level Silero speech against the Vosk voices before encoding PCM."""

import math
from functools import lru_cache

import numpy as np

# Reference level measured on Russian speech from Vosk in the app.
TARGET_LUFS = -21.5
TRUE_PEAK = 10 ** (-1.2 / 20)
SAMPLE_PEAK = 10 ** (-2 / 20)


@lru_cache(maxsize=4)
def k_weighting(rate, fft_size):
    """Frequency response of the two BS.1770 K-weighting filters."""
    delay = np.exp(-2j * np.pi * np.arange(fft_size // 2 + 1) / fft_size)
    squared_delay = delay * delay

    def coefficients(frequency, q):
        k = math.tan(math.pi * frequency / rate)
        damping = k / q
        scale = 1 + damping + k * k
        denominator = (
            1 + 2 * (k * k - 1) / scale * delay
            + (1 - damping + k * k) / scale * squared_delay
        )
        return k, damping, scale, denominator

    k, damping, scale, denominator = coefficients(1681.97445, 0.70717524)
    shelf = 10 ** (3.99984 / 20)
    middle = shelf ** 0.49966677
    response = (
        (shelf + middle * damping + k * k) + 2 * (k * k - shelf) * delay
        + (shelf - middle * damping + k * k) * squared_delay
    ) / (scale * denominator)
    _, _, _, denominator = coefficients(38.13547, 0.50032704)
    return response * (1 - delay) ** 2 / denominator


def speech_loudness(samples, rate):
    # Pad the FFT so the filter tail does not wrap around to the first samples.
    fft_size = 1 << (samples.size + rate // 10 - 1).bit_length()
    spectrum = np.fft.rfft(samples, n=fft_size) * k_weighting(rate, fft_size)
    weighted = np.fft.irfft(spectrum, n=fft_size)[:samples.size]
    block_size = min(samples.size, round(0.4 * rate))
    blocks = np.lib.stride_tricks.sliding_window_view(weighted, block_size)[::round(0.1 * rate)]
    powers = np.square(blocks).mean(axis=1)
    # Ignore silence and blocks more than 10 LU below the gated mean.
    audible = powers[powers >= 10 ** ((-70 + 0.691) / 10)]
    if not audible.size:
        return None
    gated = audible[audible >= audible.mean() / 10]
    return -0.691 + 10 * math.log10(gated.mean())


def limit_peaks(samples, rate):
    if np.max(np.abs(samples)) <= SAMPLE_PEAK:
        return samples

    block_size = round(0.005 * rate)
    starts = np.arange(0, samples.size, block_size)
    peaks = np.maximum.reduceat(np.abs(samples), starts)
    block_gains = SAMPLE_PEAK / np.maximum(peaks, SAMPLE_PEAK)
    # Both ends of each block obey its peak limit. The preceding block
    # ramps down before a transient and gain recovers gradually after it.
    gains = np.minimum(np.r_[block_gains[0], block_gains],
                       np.r_[block_gains, block_gains[-1]])
    release = math.exp(-block_size / (rate * 0.06))
    for index in range(1, gains.size):
        gains[index] = min(gains[index], 1 - (1 - gains[index - 1]) * release)
    return samples * np.interp(np.arange(samples.size), np.r_[starts, samples.size], gains)


@lru_cache(maxsize=1)
def peak_filters():
    taps = np.arange(-16, 17)
    filters = []
    for phase in (0.25, 0.5, 0.75):
        weights = np.sinc(taps - phase) * np.hanning(taps.size)
        filters.append(weights / weights.sum())
    return filters


def normalize_speech(samples, rate):
    if not samples.size:
        return samples
    loudness = speech_loudness(samples, rate)
    if loudness is None:
        return samples

    gain_db = min(12, TARGET_LUFS - loudness)
    leveled = limit_peaks(samples * 10 ** (gain_db / 20), rate)
    # Check between sample points as well as at the original sample positions.
    true_peak = max(np.max(np.abs(leveled)), *(
        np.max(np.abs(np.convolve(leveled, weights))) for weights in peak_filters()
    ))
    return leveled * (TRUE_PEAK / true_peak) if true_peak > TRUE_PEAK else leveled
