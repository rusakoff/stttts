import json
from pathlib import Path
import tempfile
import unittest
from unittest.mock import Mock, patch

import numpy as np

from engine import Engine, RVC_VOICES


class VoiceTests(unittest.TestCase):
    def test_silero_voice_and_focus_reach_converter(self):
        engine = Engine(Path("."))
        engine.rvc = Mock()
        engine.rvc.stream.return_value = iter([(np.sin(np.arange(30000)) / 5, 40000)])
        with (patch.dict("sys.modules", rvc=Mock()), patch("engine.load_silero"),
              patch("engine.silero_pcm", return_value=bytes(24000)) as synth):
            output = list(engine.render_pcm("Это ‹кофе›.", "silero", "burunov",
                                            intonation="conversational"))
        self.assertEqual(synth.call_args.args[1:], ("Это *кофе*.", "eugene", "silero"))
        engine.rvc.select.assert_called_once_with("burunov")
        self.assertTrue(any(output[0]))

    def test_manifest_has_each_voice_once(self):
        sources = json.loads(Path(__file__).with_name("models.json").read_text())["rvc"]
        self.assertCountEqual([s["speaker"] for s in sources if "speaker" in s], RVC_VOICES)


class ConversionTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        try:
            import rvc
        except ModuleNotFoundError as e:
            if e.name not in ("onnxruntime", "torch"):
                raise
            raise unittest.SkipTest("requires Silero with ONNX Runtime") from e
        cls.rvc = rvc

    def test_short_final_block_and_crossfade_keep_duration(self):
        converter = self.rvc.Converter.__new__(self.rvc.Converter)
        converter.convert = Mock(return_value=np.full(51200, 0.1))
        for size in (480, 14081, 15680, 16000, 32811, 90000):
            with self.subTest(size=size):
                blocks = list(converter.stream(np.ones(size), 16000))
                samples = np.concatenate([block for block, rate in blocks if rate == 40000])
                self.assertEqual(samples.size, round(size * 2.5))
                np.testing.assert_allclose(samples, 0.1, atol=1e-6)

    def test_rejects_modified_weights_before_deserialization(self):
        with tempfile.TemporaryDirectory() as folder, patch("torch.load") as load:
            path = Path(folder) / "model.pth"
            path.write_bytes(b"bad")
            with self.assertRaises(ValueError):
                self.rvc.Decoder(path, "0" * 64)
            load.assert_not_called()


class TuningTests(unittest.TestCase):
    def test_pitch_preserves_unvoiced_frames_and_uses_source_centre(self):
        try:
            import torch
        except ModuleNotFoundError:
            self.skipTest("requires Silero")
        from rvc_tuning import shape_pitch

        pitch = torch.tensor([0., 90., 120., 150.])
        self.assertIs(shape_pitch(pitch, {}), pitch)
        shifted = shape_pitch(pitch, {"pitch": -2})
        torch.testing.assert_close(shifted, pitch * (2 ** (-2/12)))
        wider = shape_pitch(pitch, {"source": "aidar", "range": "wider"})
        self.assertEqual(wider[0], 0)
        self.assertLess(wider[1], 90)
        self.assertEqual(wider[2], 120)
        self.assertGreater(wider[3], 150)
        self.assertGreater(shape_pitch(pitch, {"range": "wide"})[2], 120)

    def test_equalizer_and_dynamics(self):
        from rvc_tuning import tone

        time = np.arange(51200) / 40000
        low = np.sin(time * 2 * np.pi * 190)
        high = np.sin(time * 2 * np.pi * 3000)
        self.assertIs(tone(low, {}), low)
        for signal, mode in [(low, "warm"), (high, "clear")]:
            result = tone(signal, {"eq": mode})
            self.assertGreater(result.std(), signal.std() * 1.15)
        speech = low * np.where(time < .64, .04, .20)
        result = tone(speech, {"dynamics": True})
        self.assertLess(result[:20000].std(), speech[:20000].std())
        self.assertGreater(result[-20000:].std(), speech[-20000:].std())

    def test_gaps_preserve_boundaries_and_extend_only_once(self):
        from rvc_tuning import apply_events, pause_events

        audio = np.full(32000, .1)
        audio[:2000] = audio[30000:] = 0
        audio[8000:9000] = audio[15000:18500] = 0
        options = {"breath": True, "pauses": True}
        text = "Слушай, а помнишь? Это было давно."
        self.assertFalse(pause_events(audio, 10000, text, {}))
        self.assertFalse(pause_events(audio, 10000, "Одна фраза.", options))
        events = pause_events(audio, 10000, text, options)
        self.assertEqual(len(events), 2)
        self.assertIsNone(events[0][1])
        self.assertGreater(events[1][1].std(), 0)
        silent = np.zeros(128000)
        whole = apply_events(silent, 0, events)
        self.assertEqual(len(whole), len(silent) + 1800)
        for boundary in (34000, 67000):
            split = np.concatenate((apply_events(silent[:boundary], 0, events),
                                    apply_events(silent[boundary:], boundary, events)))
            np.testing.assert_array_equal(whole, split)

    def test_aidar_and_tuning_reach_synthesis_and_stream(self):
        engine = Engine(Path("."))
        engine.rvc = Mock()
        engine.rvc.stream.return_value = iter([(np.sin(np.arange(30000)) / 5, 40000)])
        tuning = {"source": "aidar", "pitch": -2}
        with (patch.dict("sys.modules", rvc=Mock()), patch("engine.load_silero"),
              patch("engine.silero_pcm", return_value=bytes(24000)) as synth):
            engine.synthesize("Слушай!", "silero-v4", "klyukvin", tuning=tuning)
        self.assertEqual(synth.call_args.args[2:], ("aidar", "silero-v4"))
        self.assertEqual(engine.rvc.stream.call_args.kwargs["tuning"], tuning)
