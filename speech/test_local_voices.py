import base64
import gzip
from contextlib import closing
import hashlib
import io
import json
import tempfile
import unittest
from pathlib import Path
from types import SimpleNamespace
from unittest.mock import Mock, patch

import numpy as np

from local_voices import (QwenRu, StressDictionary, cache_reference_decoder, cache_speaker_embedding,
                          install_files, load_qwen_accent, reduce_word)


class LocalVoicesTests(unittest.TestCase):
    def test_disk_stress_dictionary_keeps_overrides_and_tracks_the_source(self):
        with tempfile.TemporaryDirectory() as root:
            path = Path(root)
            (path / "dictionary").mkdir()
            source = path / "dictionary" / "accents.json.gz"
            for marked in ("з+амок", "зам+ок"):
                with gzip.open(source, "wt", encoding="utf-8") as f:
                    json.dump({"замок": marked, "о": "о"}, f)
                index = StressDictionary(path)
                with closing(index.db):
                    self.assertEqual(index.get("замок"), marked)
                    self.assertIsNone(index.get("нет"))
                    index.overrides = {"о": "+о"}
                    self.assertEqual(index.get("о"), "+о")

    def test_compact_avoids_stress_tokens_but_preserves_letters_and_punctuation(self):
        voice = QwenRu.__new__(QwenRu)
        voice.accent = None
        voice.speaker = "eugene"
        self.assertEqual(voice.prepare_text("Назовёшь зам+ок и мо́ре?"), "Назовёшь замок и море?")
        self.assertEqual(voice.temperature, 0.75)

    def test_unwritable_index_falls_back_to_full_word_list(self):
        accent = Mock()
        with patch("local_voices.StressDictionary", side_effect=PermissionError()):
            self.assertIs(load_qwen_accent(Path("accent"), accent), accent)
        accent.load.assert_called_once_with(workdir="accent", omograph_model_size="turbo3.1", use_dictionary=True)

    def test_qwen_limits_only_its_own_stress_sessions_even_on_failure(self):
        from local_voices import load_qwen_stress_models

        factory = Mock()
        helper = SimpleNamespace(SessionOptions=factory)

        def load(path, accent):
            opts = helper.SessionOptions()
            self.assertIn(opts.intra_op_num_threads, range(1, 5))
            opts.add_session_config_entry.assert_called_once_with("session.intra_op.allow_spinning", "0")
            raise OSError("model missing")

        with patch.dict("sys.modules", {"ruaccent": SimpleNamespace(session_helper=helper)}), \
                patch("local_voices.load_qwen_accent", side_effect=load):
            with self.assertRaises(OSError):
                load_qwen_stress_models(Path("."), Mock())
        self.assertIs(helper.SessionOptions, factory)

    def test_speaker_vector_only_reused_for_same_reference_and_rate(self):
        compute = Mock(side_effect=lambda audio, sr: object())
        model = SimpleNamespace(extract_speaker_embedding=compute)
        cache_speaker_embedding(model)
        first, other = np.ones(8), np.ones(8)
        extract = model.extract_speaker_embedding
        vector = extract(first)
        self.assertIs(extract(first, sr=24000), vector)
        self.assertIsNot(extract(other), vector)
        self.assertIsNot(extract(other, sr=16000), extract(other))
        self.assertIsNot(extract(first), vector)
        self.assertEqual(compute.call_count, 5)

    def test_only_eugene_completes_reference_pause_once(self):
        voice = QwenRu.__new__(QwenRu)
        voice.speaker = None
        voice.profiles = Path(".")
        voice.model = SimpleNamespace(_icl_cache={"old": 1})
        original = np.arange(20, dtype=np.float32)
        utils = SimpleNamespace(load_audio=Mock(return_value=original))
        modules = {"mlx_audio.utils": utils, "mlx": SimpleNamespace(core=np), "mlx.core": np}
        with patch.dict("sys.modules", modules):
            voice.select_profile("eugene")
            ref = voice.ref_audio
            np.testing.assert_array_equal(ref[:20], original)
            self.assertEqual(ref.size, 20 + 7680)
            self.assertFalse(ref[20:].any())
            self.assertFalse(voice.model._icl_cache)
            voice.select_profile("eugene")
            self.assertIs(voice.ref_audio, ref)
            voice.select_profile("aidar")
            self.assertIs(voice.ref_audio, original)
            self.assertEqual(utils.load_audio.call_count, 2)

    def test_reference_cache_resets_cursors_and_never_reuses_generated_audio(self):
        class Decoder:
            _transformer_cache = None
            _buffer = _overflow = None
            steps = 0

            def named_modules(self):
                return [("", self)]

            def streaming_step(self, codes):
                self.steps += 1
                if self._transformer_cache is None:
                    self._transformer_cache = [SimpleNamespace(offset=0)]
                self._transformer_cache[0].offset += codes.size
                self._buffer = codes.sum()
                self._overflow = codes.max()
                return self.steps

        decoder = Decoder()
        cache_reference_decoder(decoder)
        primer = np.array([3, 5])
        self.assertEqual(decoder.streaming_step(primer), 1)
        self.assertEqual(decoder.streaming_step(primer), 2)
        self.assertEqual(decoder.streaming_step(np.array([9])), 3)
        for _ in range(2):
            decoder._transformer_cache = None
            self.assertEqual(decoder.streaming_step(primer.copy()), 1)
            self.assertEqual(decoder._transformer_cache[0].offset, 2)
            self.assertEqual((decoder._buffer, decoder._overflow), (8, 5))
            decoder.streaming_step(np.array([9]))
        decoder._transformer_cache = None
        self.assertEqual(decoder.streaming_step(np.array([5, 3])), 6)

    def test_warm_voice_follows_profile_changes(self):
        from engine import Engine

        engine = Engine(Path("."))
        engine.local_name, engine.local_voice = "qwen-ru", Mock(speaker="recording")
        engine.stream_recording = Mock()
        engine.warm_voice("qwen-ru", "recording")
        engine.stream_recording.assert_not_called()
        engine.warm_voice("qwen-ru", "eugene")
        self.assertEqual(engine.stream_recording.call_args.args[-1], "eugene")

    def test_live_warmup_skips_recent_replies_and_does_not_play_or_cache_audio(self):
        from engine import Engine, PCM_RATE

        engine = Engine(Path("."))
        engine.local_name, engine.local_voice = "qwen-ru", Mock(speaker="recording")
        tone = np.sin(np.arange(4000) * 0.1) * 0.05
        engine.local_voice.stream.return_value = [(tone, PCM_RATE)] * 2
        with patch("engine.time.monotonic", return_value=100) as now:
            engine.warm_voice("qwen-ru", "recording", live=True)
            self.assertFalse(engine.recent_pcm)
            engine.warm_voice("qwen-ru", "recording", live=True)
            self.assertEqual(engine.local_voice.stream.call_count, 1)
            now.return_value = 110
            engine.stream_recording("Добрый вечер.", lambda pcm: True)
            now.return_value = 120
            engine.warm_voice("qwen-ru", "recording", live=True)
            self.assertEqual(engine.local_voice.stream.call_count, 2)
            now.return_value = 140
            engine.warm_voice("qwen-ru", "recording")
            self.assertEqual(engine.local_voice.stream.call_count, 2)
            engine.warm_voice("qwen-ru", "recording", live=True)
            self.assertEqual(engine.local_voice.stream.call_count, 3)
            self.assertEqual(len(engine.recent_pcm), 1)

    def test_recognition_warms_once_with_disposable_silence(self):
        from engine import Engine

        engine = Engine(Path("."))
        recognizer = Mock()
        with patch.dict("sys.modules", {"sherpa_onnx": Mock()}) as modules:
            modules["sherpa_onnx"].OfflineRecognizer.from_nemo_ctc.return_value = recognizer
            engine.warm_recognition()
            engine.warm_recognition()
        recognizer.decode_stream.assert_called_once_with(recognizer.create_stream.return_value)
        rate, samples = recognizer.create_stream.return_value.accept_waveform.call_args.args
        self.assertEqual(rate, 16000)
        self.assertEqual(samples.size, rate)
        self.assertFalse(samples.any())

    def test_stream_keeps_gain_and_pauses_only_at_the_end(self):
        from engine import Engine, PCM_RATE, phrase_pause

        engine = Engine(Path("."))
        engine.local_name, engine.local_voice = "qwen-ru", Mock()
        tone = np.sin(np.arange(24000) * 0.1) * 0.05
        engine.local_voice.stream.return_value = [(tone, 24000), (tone / 2, 24000)]
        blocks = []
        engine.stream_recording("Добрый день. Слышно?", lambda b: blocks.append(base64.b64decode(b)))
        self.assertEqual(len(blocks), 3)
        first, second, pause = blocks
        self.assertEqual(len(first), 2 * PCM_RATE)
        self.assertEqual(second + pause, phrase_pause(second, "Слышно?"))
        np.testing.assert_allclose(np.frombuffer(first, "<i2") / 2, np.frombuffer(second, "<i2"), atol=1)
        engine.local_voice.stream.assert_called_once_with("Добрый день. Слышно?", "recording")

    def test_opening_silence_is_trimmed_without_cutting_the_onset_or_internal_pause(self):
        from engine import PCM_RATE, playback_blocks

        silence = np.zeros(round(0.32 * PCM_RATE))
        start = silence.copy()
        start[-600:] = 0.02
        voice = np.full_like(start, 0.05)
        first, pause, last = playback_blocks(
            (part, PCM_RATE) for part in (silence, start, voice, silence, voice)
        )
        self.assertEqual(len(first), round(0.04 * PCM_RATE) + 600 + len(voice))
        np.testing.assert_array_equal(first[-len(voice) - 600:], np.r_[start[-600:], voice])
        np.testing.assert_array_equal(pause, silence)
        np.testing.assert_array_equal(last, voice)

    def test_qwen_skips_reference_tick_only_at_start_and_keeps_gain(self):
        from engine import PCM_RATE, streamed_pcm

        rate = PCM_RATE
        block = round(0.16 * rate)
        tick = np.zeros(2 * block)
        tick[round(0.04 * rate):round(0.05 * rate)] = 0.002
        tick[-1000:] = np.sin(np.arange(1000) * 0.1) * 0.07

        def render(trim):
            return list(streamed_pcm([(tick, rate)] * 2, "Да", minimum=0.14,
                                     refine_gain=True, trim_qwen_gap=trim))
        original = render(False)
        quick = render(True)
        self.assertEqual(len(quick[0]), 2 * block)
        self.assertEqual(quick[0], original[0][-2 * block:])
        self.assertEqual(quick[1:], original[1:])

    def test_qwen_preserves_soft_consonants_short_buffers_and_real_pauses(self):
        from engine import qwen_leading_gap

        audio = np.zeros(3200)
        audio[400:500] = 0.002
        audio[2600:] = 0.05
        self.assertEqual(qwen_leading_gap(audio, 10000), 1600)
        self.assertEqual(qwen_leading_gap(audio[:2200], 10000), 0)
        audio[400:500] = 0.02
        self.assertEqual(qwen_leading_gap(audio, 10000), 0)
        audio[400:1800] = 0.001
        self.assertEqual(qwen_leading_gap(audio, 10000), 0)
        audio[:] = 0
        self.assertEqual(qwen_leading_gap(audio, 10000), 0)

    def test_short_final_block_and_silent_output(self):
        from engine import Engine, PCM_RATE, playback_blocks

        short = np.ones(100) * 0.05
        np.testing.assert_array_equal(list(playback_blocks([(short, PCM_RATE)])), [short])
        engine = Engine(Path("."))
        engine.local_name, engine.local_voice = "qwen-ru", Mock()
        engine.local_voice.stream.return_value = [(np.zeros(24000), 24000)]
        with self.assertRaisesRegex(ValueError, "не вернула речь"):
            engine.stream_recording("Привет!", Mock())

    def test_manual_stop_does_not_decode_remaining_audio(self):
        from engine import Engine

        def parts():
            yield np.sin(np.arange(24000) * 0.1) * 0.05, 24000
            self.fail("decoder ran after cancellation")

        engine = Engine(Path("."))
        engine.local_name, engine.local_voice = "qwen-ru", Mock()
        engine.local_voice.stream.return_value = parts()
        engine.stream_recording("Добрый день.", lambda _: False)

        self.assertFalse(engine.recent_pcm)

    def test_quick_start_settles_on_full_window_gain(self):
        from engine import Engine, PCM_RATE

        engine = Engine(Path("."))
        engine.local_name, engine.local_voice = "qwen-ru", Mock()
        tone = np.sin(np.arange(round(0.16 * PCM_RATE)) * 0.1) * 0.05
        def render(parts):
            engine.local_voice.stream.return_value = [(part, PCM_RATE) for part in parts]
            return list(engine.recording_pcm(["Слушаю."], "recording"))
        quick = render([tone / 2, tone, tone])
        original = render([np.r_[tone / 2, tone], tone])
        self.assertEqual(len(quick[0]), 2 * len(tone))
        self.assertEqual(quick[2:], original[1:])
        self.assertEqual(quick[1][-3000:], original[0][-3000:])

    def test_replay_is_bounded_and_specific_to_text_and_voice(self):
        from engine import Engine, PCM_RATE

        engine = Engine(Path("."))
        engine.local_name, engine.local_voice = "qwen-ru", Mock()
        tone = np.sin(np.arange(4000) * 0.1) * 0.05
        engine.local_voice.stream.return_value = [(tone, PCM_RATE)] * 2
        blocks = []
        engine.stream_recording("Привет!", blocks.append)
        partial = []
        engine.stream_recording("Привет!", lambda pcm: partial.append(pcm) or False)
        self.assertEqual(partial, blocks[:1])
        replay = []
        engine.stream_recording("Привет!", replay.append)
        self.assertEqual(replay, blocks)
        self.assertEqual(engine.local_voice.stream.call_count, 1)
        engine.stream_recording("Привет?", replay.append)
        engine.stream_recording("Привет!", replay.append, "eugene")
        self.assertEqual(engine.local_voice.stream.call_count, 3)
        self.assertEqual(len(engine.recent_pcm), 1)
        for word in "раз два три четыре пять шесть семь восемь девять".split():
            engine.stream_recording(word, replay.append, "eugene")
        self.assertEqual(len(engine.recent_pcm), 8)
        self.assertNotIn("Привет!", engine.recent_pcm)

    def test_russian_reduction(self):
        self.assertEqual(reduce_word("ɡolovˈa"), "ɡəlɐvˈa")
        self.assertEqual(reduce_word("zamˈok"), "zɐmˈok")
        self.assertEqual(reduce_word("zˈɑmʌk"), "zˈɑmək")

    def test_only_verified_downloads_are_installed_and_reused(self):
        content = b"weights"
        manifest = {"qwen-compact": [{"repo": "repo", "revision": "rev", "folder": "",
                              "files": {"dir/file": [len(content), hashlib.sha256(content).hexdigest()]}}]}
        with tempfile.TemporaryDirectory() as tmp, \
                patch.object(Path, "read_text", return_value=json.dumps(manifest)), \
                patch("local_voices.urlopen", side_effect=[io.BytesIO(b"corrupt"), io.BytesIO(content)]) as fetch:
            target = Path(tmp) / "dir/file"
            with self.assertRaises(ValueError):
                install_files(Path(tmp), "qwen-compact", Mock())
            self.assertFalse(target.exists())
            install_files(Path(tmp), "qwen-compact", Mock())
            install_files(Path(tmp), "qwen-compact", Mock())
            self.assertEqual(target.read_bytes(), content)
            self.assertEqual(fetch.call_count, 2)

    def test_punctuation_and_stress_for_russian_models(self):
        from engine import spoken_text
        from silero_text import acute_marks

        text = "Мы всё-таки успели — представляешь?.. Загляни в за́мок!"
        self.assertEqual(acute_marks(spoken_text(text, for_local=True)), text)
        self.assertEqual(acute_marks(spoken_text("Нам нужно 2 встречи…", for_local=True)),
                         "Нам нужно две встречи…")

    def test_recording_uses_a_stable_seed_and_a_different_retry(self):
        voice = QwenRu.__new__(QwenRu)
        voice.speaker = "recording"
        voice.ref_text, voice.ref_audio = "Пример.", object()
        voice.accent = Mock()
        voice.accent.process_all.side_effect = lambda text: text
        voice.model = Mock()
        output = SimpleNamespace(audio=np.ones(32), sample_rate=24000, token_count=12)
        voice.model.generate.side_effect = [[SimpleNamespace(token_count=300)], [output], [output]]
        mlx = Mock()
        with patch.dict("sys.modules", {"mlx": mlx, "mlx.core": mlx.core}):
            for passage in ("Привет! Ты здесь?", "Слышу тебя."):
                self.assertEqual(len(list(voice.generate(passage, "recording"))), 1)
        seeds = mlx.core.random.seed.call_args_list
        self.assertEqual(len(seeds), 3)
        self.assertEqual(seeds[0], seeds[2])
        self.assertNotEqual(seeds[0], seeds[1])
        first, retry, last = [c.kwargs for c in voice.model.generate.call_args_list]
        self.assertEqual(first["text"], "Привет! Ты здесь?")
        self.assertGreater(retry["repetition_penalty"], first["repetition_penalty"])
        self.assertIs(last["ref_audio"], first["ref_audio"])

    def test_recording_retries_early_stop_without_losing_valid_fast_speech(self):
        voice = QwenRu.__new__(QwenRu)
        voice.speaker = "recording"
        voice.ref_text, voice.ref_audio = "Пример.", object()
        voice.accent = Mock()
        voice.accent.process_all.side_effect = lambda text: text
        voice.model = Mock()
        short = SimpleNamespace(audio=np.ones(6000), sample_rate=24000, token_count=3)
        full = SimpleNamespace(audio=np.ones(48000), sample_rate=24000, token_count=25)
        voice.model.generate.side_effect = [[short], [full], [short], [SimpleNamespace(token_count=300)], [full]]
        mlx = Mock()
        with patch.dict("sys.modules", {"mlx": mlx, "mlx.core": mlx.core}):
            for expected in [48000, 6000, 48000]:
                audio, _ = next(voice.generate("Привет! Ты здесь?", "recording"))
                self.assertEqual(audio.size, expected)
        self.assertEqual(voice.model.generate.call_count, 5)

    def test_explicit_stress_wins_over_context_and_accent_model(self):
        from silero_text import accentuate, preserve_stress

        accent = Mock()
        accent.process_all.return_value = "Шк+ольник откр+ыл атл+ас и д+оговор."
        text = preserve_stress("Школьник открыл атлас и догово́р.")
        self.assertEqual(accentuate(text, accent), "Шко́льник откры́л а́тлас и догово́р.")
        self.assertEqual(accent.process_all.call_args.args[0], "Школьник открыл атлас и договор.")

    def test_lock_and_castle_in_same_sentence(self):
        from silero_text import acute_marks, preserve_stress

        text = "Я купил старый замок, чтобы починить вход в замок."
        self.assertEqual(acute_marks(preserve_stress(text)),
                         "Я купил старый замо́к, чтобы починить вход в за́мок.")
        self.assertEqual(acute_marks(preserve_stress("Мы закрыли дом на замок.")),
                         "Мы закрыли дом на замо́к.")

    def test_phrase_boundary_respects_existing_silence(self):
        from engine import PCM_RATE, phrase_pause

        pcm = np.full(2205, 800, dtype="<i2").tobytes()
        end = phrase_pause(pcm, 'Правда?»')
        self.assertEqual(len(end) - len(pcm), 2 * round(PCM_RATE * 0.35))
        self.assertEqual(phrase_pause(end, 'Правда?'), end)
        self.assertEqual(phrase_pause(pcm, 'Если бы,'), pcm)
        self.assertGreater(len(phrase_pause(pcm, 'Подожди…')), len(end))
