import unittest
from pathlib import Path
from unittest.mock import Mock, patch

import numpy as np

from engine import Engine, PCM_RATE
from openvoice import Converter, HOP, RATE, spectrum


class OpenVoiceTests(unittest.TestCase):
    def test_spectrogram_matches_converter_layout(self):
        frames = spectrum(np.zeros(15 * HOP))
        self.assertEqual(frames.shape, (1, 15, 513))
        self.assertEqual(frames.dtype, np.float32)
        np.testing.assert_allclose(frames, 0.001)

    def test_shared_context_does_not_duplicate_or_drop_samples(self):
        converter = Converter.__new__(Converter)
        # Each synthetic frame carries its absolute sample position.
        converter.convert = lambda frames: np.repeat(frames[0, :, 0], HOP)
        for size in (1, 38, 58, 59, 110, 340, 1253):
            frames = np.arange(size, dtype=np.float32)[None, :, None]
            samples = np.zeros(size * HOP - (17 if size > 1 else 0))
            with patch("openvoice.spectrum", return_value=frames):
                blocks = list(converter.stream(samples))
            self.assertTrue(all(rate == PCM_RATE == RATE for _, rate in blocks))
            combined = np.concatenate([audio for audio, _ in blocks])
            np.testing.assert_allclose(combined, np.repeat(frames.ravel(), HOP)[:len(samples)], rtol=2e-7)
            if size > 58:
                self.assertGreater(len(blocks), 1)

    def test_slow_conversion_buffers_one_extra_window_only(self):
        converter = Converter.__new__(Converter)
        raw = np.ones(3 * RATE)
        for seconds, expected in [(0.2, RATE), (0.8, 2 * RATE)]:
            converter._blocks = Mock(return_value=iter(np.split(raw, 3)))
            with patch("openvoice.time.monotonic", side_effect=[0, seconds]):
                blocks = list(converter.stream(raw))
            self.assertEqual(len(blocks[0][0]), expected)
            np.testing.assert_array_equal(np.concatenate([b for b, _ in blocks]), raw)

    def test_host_uses_silero_stress_and_stops_before_next_window(self):
        engine = Engine(Path("."))
        engine.silero = Mock()
        engine.converter = Mock()

        def audio():
            yield np.sin(np.arange(RATE) * 0.1) / 10, RATE
            self.fail("conversion continued after stop")

        engine.converter.stream.return_value = audio()
        with patch("engine.silero_pcm", return_value=bytes(2 * RATE)) as synth:
            engine.stream_recording("Замо́к и за́мок.", lambda _: False, "host")
        synth.assert_called_once_with(engine.silero, "Зам+ок и з+амок.", "aidar")
        self.assertIsNone(engine.local_voice)

    def test_bad_output_raises_before_playback(self):
        converter = Converter.__new__(Converter)
        converter.decoder = Mock()
        converter.source = converter.target = np.zeros((1, 256, 1))
        for output in (np.zeros(1), np.full(5 * HOP, np.nan)):
            converter.decoder.run.return_value = [output]
            with self.assertRaisesRegex(ValueError, "повреждённый"):
                converter.convert(np.zeros((1, 5, 513)))
