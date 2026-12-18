import base64
import io
import unittest
import wave
from pathlib import Path
from unittest.mock import MagicMock, Mock, patch

import numpy as np

from engine import Engine, PCM_RATE, shorten_long_pauses, silero_pcm, spoken_text, trim_silero_opening
from loudness import smooth_voiced, speech_gain
from silero_text import natural_ssml, silero_focus


class SmoothingTests(unittest.TestCase):
    def test_silence_short_clips_noise_and_clean_tone_are_unchanged(self):
        rng = np.random.default_rng(42)
        for rate in (24000, 48000):
            for samples in (np.zeros(rate), np.ones(10), rng.normal(0, .1, rate),
                            .2 * np.sin(2 * np.pi * 100 * np.arange(rate) / rate)):
                np.testing.assert_array_equal(smooth_voiced(samples, rate), samples)

    def test_periodic_signal_is_steadier_without_moving_the_note(self):
        for rate in (24000, 48000):
            t = np.arange(rate) / rate
            samples = (.2 + .09 * np.sin(2 * np.pi * 32 * t)) * np.sin(2 * np.pi * 100 * t)
            original = samples.copy()
            result = smooth_voiced(samples, rate)
            np.testing.assert_array_equal(samples, original)
            self.assertEqual(len(result), len(samples))
            self.assertEqual(np.abs(np.fft.rfft(result)).argmax(), 100)
            self.assertLess(np.std(result.reshape(100, -1), axis=0).mean(),
                            np.std(original.reshape(100, -1), axis=0).mean())

    def test_smoothing_only_on_request_for_eugene_v56(self):
        with (patch("engine.silero_audio", return_value=np.zeros(2400)),
              patch("loudness.smooth_voiced", side_effect=lambda y, rate: y) as smooth):
            silero_pcm(None, "Да", "eugene")
            silero_pcm(None, "Да", "eugene", "silero-v4", smooth=True)
            silero_pcm(None, "Да", "aidar", smooth=True)
            smooth.assert_not_called()
            for out, native in [(22050, 24000), (48000, 48000)]:
                silero_pcm(None, "Да", "eugene", output_rate=out, smooth=True)
                self.assertEqual(smooth.call_args.args[1], native)
            self.assertEqual(smooth.call_count, 2)


class NaturalSpeechTests(unittest.TestCase):
    def test_questions_are_intact_unless_the_speaker_requests_focus(self):
        question = "Ты помнишь тот дом у моря?"
        self.assertEqual(silero_focus(question, question, "natural"), question)
        self.assertIsNone(natural_ssml(question))
        marked = silero_focus(question, "Ты помнишь тот ‹дом› у моря?", "natural")
        self.assertEqual(marked, "Ты помнишь тот *дом* у моря?")

    def test_timing_is_local_and_preserves_punctuation_and_stress(self):
        source = "Он позвонит не завтра, а сегодня. А ты помнишь?"
        plain = spoken_text(source, for_silero=True)
        marked = silero_focus(plain, source, "natural")
        self.assertEqual(natural_ssml(marked),
                         '<speak>Он позвон+ит не завтра, <prosody rate="96%">а *сегодня*.</prosody> А ты помнишь?</speak>')
        self.assertIn(' — <break time="80ms"/>', natural_ssml("Главное — слышать друг друга."))
        self.assertNotIn("<tag>", natural_ssml("Главное — <tag> слышать друг друга."))

    def test_ssml_failure_falls_back_to_the_same_words_without_tags(self):
        model = Mock()
        result = Mock()
        result.numpy.return_value = np.ones(512) * .1
        model.apply_tts.side_effect = [ValueError("ssml"), result]
        with patch.dict("sys.modules", torch=MagicMock()):
            silero_pcm(model, "У двери зам+ок — ключ у меня.", "eugene", natural=True)
        first, retry = model.apply_tts.call_args_list
        self.assertIn("<break", first.kwargs["ssml_text"])
        self.assertEqual(retry.kwargs["text"], "У двери зам+ок — ключ у меня.")
        self.assertNotIn("ssml_text", retry.kwargs)

    def test_only_long_internal_silence_is_shortened(self):
        for rate in (24000, 48000):
            edge = np.zeros(rate)
            word = np.ones(rate // 10) * .1
            phrase = np.r_[edge, word, edge[:rate // 4], word]
            audio = np.r_[phrase, edge, word, edge]
            np.testing.assert_array_equal(shorten_long_pauses(audio, rate),
                                          np.r_[phrase, edge[:rate // 2], word, edge])

    def test_dynamic_level_is_bounded_and_preserves_contrast(self):
        def db(level, reference):
            return level + 20 * np.log10(speech_gain(level, reference))

        self.assertAlmostEqual(db(-17, None), db(-21, None))
        self.assertAlmostEqual(db(-17, -19) - db(-21, -19), 2)
        self.assertAlmostEqual(db(-10, -19) - db(-10, None), 2)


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


class SileroQualityTests(unittest.TestCase):
    def test_quality_can_change_without_reloading_model_or_changing_duration(self):
        engine = Engine(Path("."))
        with patch("engine.load_silero") as load, patch.dict("sys.modules", torch=MagicMock()):
            model = load.return_value
            model.apply_tts.side_effect = lambda **kw: Mock(
                numpy=lambda: np.sin(np.arange(kw["sample_rate"]) * .1) * .1)
            for rate, synthesis in [(22050, 24000), (48000, 48000), (22050, 24000)]:
                result = engine.synthesize("Привет!", "silero", "eugene", output_rate=rate)
                self.assertEqual(model.apply_tts.call_args.kwargs["sample_rate"], synthesis)
                with wave.open(io.BytesIO(base64.b64decode(result))) as wav:
                    self.assertEqual(wav.getframerate(), rate)
                    self.assertEqual(wav.getnframes(), rate)
            load.assert_called_once()

    def test_native_rvc_preserves_40k_and_never_uses_intermediate_pcm(self):
        engine = Engine(Path("."))
        engine.rvc = Mock()
        engine.rvc.stream.return_value = iter([(np.sin(np.arange(40000) * .1) * .1, 40000)])
        with (patch.dict("sys.modules", rvc=Mock()), patch("engine.load_silero"),
              patch("engine.silero_audio", return_value=np.sin(np.arange(48000)) * .1) as synth,
              patch("engine.resample", side_effect=AssertionError("unexpected resampling"))):
            result = engine.synthesize("Да", "silero", "chonishvili", output_rate=40000,
                                       tuning={"source": "aidar"})
        self.assertEqual(synth.call_args.args[2:], ("aidar", "silero", 48000))
        self.assertEqual(engine.rvc.stream.call_args.args[1], 48000)
        self.assertTrue(engine.rvc.stream.call_args.kwargs["native"])
        with wave.open(io.BytesIO(base64.b64decode(result))) as wav:
            self.assertEqual(wav.getframerate(), 40000)
            self.assertEqual(wav.getnframes(), 40000)

    def test_maximum_quality_preserves_timing_and_rejects_mismatched_clocks(self):
        from engine import phrase_pause
        for rate in [22050, 40000, 48000]:
            pcm = bytes(rate // 10 * 2) + b"\x00\x10" * 50
            trimmed = trim_silero_opening(pcm, rate)
            self.assertEqual(len(trimmed), (round(.012 * rate) + 50) * 2)
            self.assertEqual(len(phrase_pause(pcm, "Да?", rate)) - len(pcm),
                             round(.35 * rate) * 2)
        for speaker, rate in [("host", 48000), ("burunov", 48000), ("xenia", 40000)]:
            with self.assertRaises(ValueError):
                Engine(Path(".")).synthesize("Да", "silero", speaker, output_rate=rate)
