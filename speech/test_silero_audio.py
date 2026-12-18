import base64
import io
import unittest
import wave
from pathlib import Path
from unittest.mock import MagicMock, Mock, patch

import numpy as np

from engine import Engine, PCM_RATE, silero_pcm, spoken_text, trim_silero_opening
from silero_text import silero_focus


class SileroIntonationTests(unittest.TestCase):
    def test_explicit_focus_survives_normalization_and_preserves_stress(self):
        source = "Я пла́чу за ‹ко́фе›, а потом плачу́ от счастья."
        plain = spoken_text(source, for_silero=True)
        self.assertEqual(plain, "Я плач+у за к+офе, а потом пл+ачу от счастья.")
        for mode, word in (("neutral", "к+офе"), ("conversational", "*к+офе*"),
                           ("expressive", "**к+офе**")):
            self.assertEqual(silero_focus(plain, source, mode), plain.replace("к+офе", word))

    def test_conservative_fallback_and_repeated_words(self):
        for source, expected in [
            ("Не летом, а осенью.", "Не летом, а *осенью*."),
            ("И вдруг пошёл дождь!", "И *вдруг* пошёл дождь!"),
            ("Ты тоже придёшь?", "Ты *тоже* придёшь?"),
            ("Всё хорошо.", "Всё хорошо."),
            ("Я не верил глазам, а потом понял.", "Я не верил глазам, а потом понял."),
            ("Далеко, ‹далеко›.", "Далеко, далеко."),
            ("Встреча ‹через час›.", "Встреча через час."),
            ("Встреча ‹вечером.", "Встреча вечером."),
            ("‹Вечером› в ‹парке›.", "*Вечером* в парке."),
        ]:
            with self.subTest(source=source):
                plain = spoken_text(source, for_silero=True)
                self.assertEqual(silero_focus(plain, source, "conversational"), expected)

    def test_model_alignment_failure_retries_without_focus(self):
        model = Mock()
        result = Mock()
        result.numpy.return_value = np.ones(512)
        model.apply_tts.side_effect = [RuntimeError("alignment"), result]
        with (patch.dict("sys.modules", torch=MagicMock()),
              patch("engine.resampled_pcm", return_value=b"wav")):
            self.assertEqual(silero_pcm(model, "Это *зам+ок*.", "eugene"), b"wav")
        first, retry = model.apply_tts.call_args_list
        self.assertEqual(first.kwargs["text"], "Это *зам+ок*.")
        self.assertEqual(retry.kwargs["text"], "Это зам+ок.")
        self.assertNotIn("intensity", retry.kwargs)

    def test_v4_never_receives_native_focus(self):
        engine = Engine(Path("."))
        with patch("engine.load_silero"), patch("engine.silero_pcm", return_value=bytes(2048)) as synth:
            engine.synthesize("Это ‹кофе›.", "silero-v4", "eugene", intonation="expressive")
            self.assertEqual(synth.call_args.args[1], "Это кофе.")


class SileroOpeningTests(unittest.TestCase):
    def test_quiet_attack_middle_pause_and_tail_are_unchanged(self):
        noise = np.full(1800, 7, dtype="<i2")
        speech = np.array([-48, 95, 1400, 0, 0, -900, 0], dtype="<i2")
        pcm = np.concatenate((noise, speech)).tobytes()
        keep = round(0.012 * PCM_RATE)
        self.assertEqual(trim_silero_opening(pcm), noise[-keep:].tobytes() + speech.tobytes())

    def test_no_cut_for_immediate_or_uncertain_onset(self):
        for pcm in (b"", bytes(9000), b"\x00\x80" + bytes(9000),
                    bytes(200) + b"\x35\x00", bytes(10000) + b"\x00\x30"):
            self.assertEqual(trim_silero_opening(pcm), pcm)

    def test_cut_is_limited_to_first_chunk_of_first_v4_passage(self):
        engine = Engine(Path("."))
        pcm = bytes(2600) + b"\x00\x10" * 500
        cut = trim_silero_opening(pcm)
        self.assertLess(len(cut), len(pcm))
        text = "Слышишь? " * 50
        with patch("engine.load_silero") as load, patch("engine.silero_pcm", return_value=pcm):
            for name, opening, expected in [
                ("silero-v4", True, cut + pcm),
                ("silero-v4", False, pcm + pcm),
                ("silero", True, pcm + pcm),
                ("silero-v4", True, cut + pcm),
            ]:
                result = engine.synthesize(text, name, "eugene", opening=opening)
                with wave.open(io.BytesIO(base64.b64decode(result))) as wav:
                    self.assertEqual(wav.getframerate(), PCM_RATE)
                    self.assertEqual(wav.readframes(wav.getnframes()), expected)
            self.assertEqual([call.args[0].name for call in load.call_args_list],
                             ["v4_ru.pt", "v5_6_ru.pt", "v4_ru.pt"])
