"""Local OpenVoice V2 tone conversion for Silero voices."""

import time
import wave

import numpy as np

RATE = 22050
HOP = 256
WINDOW = np.hanning(1025)[:-1]


def reference(path):
    with wave.open(str(path), "rb") as wav:
        if wav.getnchannels() != 1 or wav.getsampwidth() != 2:
            raise ValueError("Для голоса нужен монофонический образец PCM 16 бит.")
        rate = wav.getframerate()
        samples = np.frombuffer(wav.readframes(wav.getnframes()), "<i2") / 32768
    if len(samples) < rate or np.max(np.abs(samples)) < 0.001:
        raise ValueError("В образце голоса недостаточно речи.")
    return np.interp(np.arange(round(len(samples) * RATE / rate)) * rate / RATE,
                     np.arange(len(samples)), samples)


def spectrum(samples):
    # OpenVoice expects unscaled STFT magnitudes with a periodic Hann window.
    padded = np.pad(samples, 384, mode="reflect")
    frames = np.lib.stride_tricks.sliding_window_view(padded, 1024)[::HOP]
    power = np.abs(np.fft.rfft(frames * WINDOW)) ** 2
    return np.sqrt(power + 1e-6).astype(np.float32)[None, :, :]


class Converter:
    def __init__(self, path, source, target):
        import onnxruntime as ort

        options = ort.SessionOptions()
        options.intra_op_num_threads = 3
        options.inter_op_num_threads = 1

        def session(name):
            return ort.InferenceSession(str(path / name), sess_options=options,
                                        providers=["CPUExecutionProvider"])

        self.encoder = session("tone_extract.onnx")
        self.select_source(source)
        self.select_target(target)
        self.decoder = session("tone_color.onnx")

    def embedding(self, wav):
        result, = self.encoder.run(None, {"input": spectrum(reference(wav))})
        return result.reshape(1, 256, 1)

    def select_target(self, wav):
        self.target = self.embedding(wav)

    def select_source(self, wav):
        self.source = self.embedding(wav)

    def convert(self, frames):
        audio, = self.decoder.run(None, {
            "audio": frames.transpose(0, 2, 1),
            "audio_length": np.array([frames.shape[1]], np.int64),
            "src_tone": self.source,
            "dest_tone": self.target,
            "tau": np.zeros(1, np.float32),
        })
        audio = audio.reshape(-1)
        if audio.size != frames.shape[1] * HOP or not np.isfinite(audio).all():
            raise ValueError("OpenVoice вернул повреждённый звук.")
        return audio

    def stream(self, samples):
        # Silero synthesizes the complete passage once. Only the timbre
        # conversion is windowed, so stress and intonation span all blocks.
        if len(samples) < HOP:
            raise ValueError("Silero вернул слишком короткий фрагмент.")
        length = len(samples)
        frames = spectrum(np.pad(samples, (0, -length % HOP)))
        blocks = self._blocks(frames, length)
        start = time.monotonic()
        first = next(blocks)
        # When the CPU is busy, the next (larger) window may take longer
        # than the first one plays. Buffer one extra window only then.
        if time.monotonic() - start > 0.60 * len(first) / RATE:
            second = next(blocks, None)
            if second is not None:
                first = np.concatenate((first, second))
        yield first, RATE
        for block in blocks:
            yield block, RATE

    def _blocks(self, frames, length):
        total = frames.shape[1]
        offset, size, tail = 0, 38, None
        context, fade = 12, 3
        while offset < total:
            # Start quickly, then grow the windows as playback gets ahead.
            # Join in a quiet area with shared context on both sides.
            end = offset + size
            if end + 20 >= total:
                end = total
            else:
                area = frames[0, end - 4:end + 7]
                end += int(np.argmin(np.sum(area * area, axis=1))) - 4
            left = max(0, offset - context)
            right = min(total, end + context)
            audio = self.convert(frames[:, left:right])
            start = (offset - left) * HOP
            stop = min(end * HOP, length) - left * HOP
            block = audio[start:stop]
            if tail is not None:
                blend = np.linspace(0, 1, len(tail), dtype=np.float32)
                block[:len(tail)] = tail * (1 - blend) + block[:len(tail)] * blend
            tail = audio[stop:stop + fade * HOP]
            yield block
            offset, size = end, min(160, size * 3 // 2)
