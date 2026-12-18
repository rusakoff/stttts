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
        engine.converter_profile = "recording"
        engine.converter_source = "aidar"

        def audio():
            yield np.sin(np.arange(RATE) * 0.1) / 10, RATE
            self.fail("conversion continued after stop")

        engine.converter.stream.return_value = audio()
        with patch("engine.silero_pcm", return_value=bytes(2 * RATE)) as synth:
            engine.stream_recording("Замо́к и за́мок.", lambda _: False, "host")
        synth.assert_called_once_with(engine.silero, "Зам+ок и з+амок.", "aidar", natural=False)
        self.assertIsNone(engine.local_voice)

    def test_switching_profile_and_source_reuses_converter_and_updates_references(self):
        first = "a" * 32
        second = "b" * 32
        engine = Engine(Path("models"))
        audio = np.sin(np.arange(RATE) * 0.1) / 10
        with patch("openvoice.Converter") as converter, patch(
            "engine.silero_pcm", return_value=bytes(2 * RATE)
        ) as synth:
            converter.return_value.stream.side_effect = lambda _: iter([(audio, RATE)])
            engine.silero = Mock()
            engine.warm_voice("openvoice", first)
            for profile in (first, second, second, first):
                list(engine.render_pcm("Доброе утро!", "openvoice", profile))
            for source in ("eugene", "eugene", "aidar"):
                engine.warm_voice("openvoice", first, source=source)
            list(engine.render_pcm("Слышишь, как поют ‹птицы›?", "openvoice", first,
                                   source="eugene", intonation="natural"))
            converter.assert_called_once()
            self.assertEqual(converter.call_args.args[-2].name, "aidar.wav")
            self.assertEqual(converter.call_args.args[-1], Path("profiles") / first / "recording.wav")
            self.assertEqual(
                [call.args[0] for call in converter.return_value.select_target.call_args_list],
                [Path("profiles") / profile / "recording.wav" for profile in (second, first)],
            )
            self.assertEqual(
                [call.args[0].name for call in converter.return_value.select_source.call_args_list],
                ["eugene.wav", "aidar.wav", "eugene.wav"],
            )
            self.assertEqual(synth.call_args.args[2], "eugene")
            self.assertIn("*птицы", synth.call_args.args[1])
            self.assertTrue(synth.call_args.kwargs["natural"])

    def test_bad_output_raises_before_playback(self):
        converter = Converter.__new__(Converter)
        converter.decoder = Mock()
        converter.source = converter.target = np.zeros((1, 256, 1))
        for output in (np.zeros(1), np.full(5 * HOP, np.nan)):
            converter.decoder.run.return_value = [output]
            with self.assertRaisesRegex(ValueError, "повреждённый"):
                converter.convert(np.zeros((1, 5, 513)))
