"""Local Russian and multilingual speech models."""

import hashlib
from contextlib import closing
import json
import os
import re
import tempfile
from pathlib import Path
from urllib.parse import quote
from urllib.request import urlopen

# The installer below is the only network path. Tokenizers also receive local paths.
os.environ["HF_HUB_OFFLINE"] = "1"
os.environ["TOKENIZERS_PARALLELISM"] = "false"


def install_files(root, name, emit):
    sources = json.loads(Path(__file__).with_name("models.json").read_text())[name]
    total = sum(size for src in sources for size, _ in src["files"].values())
    received = 0
    last = -1
    root.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(dir=root) as staging:
        for src in sources:
            url = f"https://huggingface.co/{src['repo']}/resolve/{src['revision']}"
            for filename, (size, digest) in src["files"].items():
                target = root / src["folder"] / filename
                if target.is_file() and target.stat().st_size == size:
                    with target.open("rb") as file:
                        if hashlib.file_digest(file, "sha256").hexdigest() == digest:
                            received += size
                            continue
                target.parent.mkdir(parents=True, exist_ok=True)
                # Keep completed assets on interruption, never expose partial weights.
                tmp = Path(staging) / "asset"
                checksum = hashlib.sha256()
                with urlopen(f"{url}/{quote(filename)}?download=true", timeout=90) as src_file, tmp.open("wb") as file:
                    while data := src_file.read(1024 * 1024):
                        file.write(data)
                        checksum.update(data)
                        received += len(data)
                        percent = received * 100 // total
                        if percent != last:
                            emit(stage=name, percent=percent)
                            last = percent
                if tmp.stat().st_size != size or checksum.hexdigest() != digest:
                    raise ValueError(f"Файл {filename} не прошёл проверку.")
                tmp.replace(target)


def reduce_word(word):
    # Kokoro RU v2 encodes the pre-stress vowel separately from other weak syllables.
    head, sep, tail = word.partition("ˈ")
    chars = list(head + sep + tail.replace("ˌ", ""))
    vowels = [m.start() for m in re.finditer("[aɑoeiuyʌəɪɐɛɨ]", "".join(chars))]
    stressed = {i for prev, i in zip([-1] + vowels, vowels)
                if any(c in "ˈˌ" for c in chars[prev + 1:i])}
    for i, following in zip(vowels, vowels[1:] + [None]):
        if i not in stressed and chars[i] in "aɑoʌə":
            if i and chars[i - 1] in "ʲj":
                chars[i] = "ɪ"
            else:
                chars[i] = "ɐ" if i == 0 or following in stressed else "ə"
    return "".join(chars)


def load_accent(path, accent=None):
    if accent is None:
        from ruaccent import RUAccent

        accent = RUAccent()
    accent.load(workdir=str(path), omograph_model_size="turbo3.1", use_dictionary=True)
    return accent


class KokoroRu:
    def __init__(self, path):
        from misaki.espeak import EspeakG2P
        from phonemizer.backend.espeak.wrapper import EspeakWrapper

        self.path = path
        self.vocab = json.loads((path / "config.json").read_text())["vocab"]
        EspeakWrapper.set_data_path(str(path / "espeak-data"))
        self.espeak = EspeakG2P(language="ru")
        self.accent = load_accent(path / "accent")
        self.session = None
        self.weights = None

    def phonemes(self, text):
        from silero_text import accentuate

        marked = accentuate(text, self.accent, monosyllables=True).lower()
        marked = marked.replace("здравств", "здраств").replace("солнц", "сонц")
        ipa, _ = self.espeak(marked)
        for src, dst in [('u"', "u"), ("ɭ", "l"), ("ɵ", "o"), ("ʑ", "ʒ"),
                         ("ʐ", "ʒ"), ("ʧʲ", "ʧ")]:
            ipa = ipa.replace(src, dst)
        ipa = re.sub("ɕ(?!ː)", "ɕː", ipa)
        return " ".join(reduce_word(word) for word in ipa.split())

    def generate(self, text, speaker):
        import numpy as np
        import onnxruntime as ort

        if speaker not in ("sveta", "masha", "dima"):
            raise ValueError("Неизвестный голос Kokoro RU.")
        weights = "model_dima_quantized.onnx" if speaker == "dima" else "model_quantized.onnx"
        if weights != self.weights:
            options = ort.SessionOptions()
            options.intra_op_num_threads = 4
            self.session = ort.InferenceSession(str(self.path / "onnx" / weights), options,
                                                providers=["CPUExecutionProvider"])
            self.weights = weights
        style = np.fromfile(self.path / "voices" / (speaker + ".bin"), np.float32).reshape(510, 256)
        ids = [self.vocab[c] for c in self.phonemes(text) if c in self.vocab]
        if not ids:
            raise ValueError("Нет фонем для озвучивания Kokoro RU.")
        for start in range(0, len(ids), 510):
            part = ids[start:start + 510]
            audio = self.session.run(None, {
                "input_ids": np.array([[0, *part, 0]], dtype=np.int64),
                "style": style[len(part) - 1:len(part)],
                "speed": np.ones(1, np.float32),
            })[0]
            yield audio.reshape(-1), 24000


class TinyVocaRu:
    def __init__(self, path):
        from tiny_voca_ru.infer import OnnxSynthesizer

        self.model = OnnxSynthesizer(path / "onnx", providers=["CPUExecutionProvider"])

    def generate(self, text, speaker):
        result = self.model.synthesize(text, voice=speaker, stress="lite")
        yield result.audio, result.sample_rate


XVIBE_VOICES = {
    "male_authoritative": "voice_1_male_authoritative.safetensors",
    "female_silky": "voice_2_female_silky.safetensors",
    "male_deep": "voice_3_male_deep.safetensors",
}


class XVibePocketTts:
    def __init__(self, path):
        from pocket_tts import TTSModel
        import torch
        import yaml

        torch.set_num_threads(2)
        config = yaml.safe_load((path / "config.yaml").read_text(encoding="utf-8"))
        config["weights_path"] = str(path / "model" / "model.safetensors")
        config["flow_lm"]["lookup_table"]["tokenizer_path"] = str(path / "model" / "tokenizer.model")
        with tempfile.TemporaryDirectory() as directory:
            local_config = Path(directory) / "config.yaml"
            local_config.write_text(yaml.safe_dump(config), encoding="utf-8")
            self.model = TTSModel.load_model(config=local_config, eos_threshold=-1.0).eval()
        self.path = path
        self.profiles = path.parent.parent / "profiles"
        self.speaker = None
        self.state = None
        self.accent = load_accent(path.parent / "kokoro-ru" / "accent")

    def prepare_speaker(self, speaker):
        if self.state is None or speaker != self.speaker:
            if speaker in XVIBE_VOICES:
                audio = self.path / "voices" / XVIBE_VOICES[speaker]
            else:
                audio = voice_recording(self.profiles, speaker)
            self.state = self.model.get_state_for_audio_prompt(audio)
            self.speaker = speaker
        return self.state

    def inputs(self, text, speaker, stress=True):
        from silero_text import accentuate

        marked = accentuate(text, self.accent).replace("ё\u0301", "ё").replace("Ё\u0301", "Ё") if stress else text
        return self.prepare_speaker(speaker), marked

    def generate(self, text, speaker):
        state, marked = self.inputs(text, speaker)
        audio = self.model.generate_audio(state, marked)
        yield audio.detach().numpy(), self.model.sample_rate

    def stream(self, text, speaker, stress=True):
        state, marked = self.inputs(text, speaker, stress=stress)
        with closing(self.model.generate_audio_stream(state, marked)) as chunks:
            for audio in chunks:
                yield audio.detach().numpy(), self.model.sample_rate


def cache_reference_decoder(decoder):
    """Reuse the initial reference step of mlx-audio 0.6.12's streaming decoder."""
    from copy import copy

    import numpy as np

    # MLX compiles __call__, but streaming_step is bound to the underlying
    # decoder. Change only this instance in the dedicated Qwen RU worker.
    step = decoder.streaming_step
    owner = getattr(step, "__self__", None)
    if not hasattr(owner, "_transformer_cache"):
        return
    slots = [(module, attr) for _, module in owner.named_modules()
             for attr in ("_buffer", "_overflow") if hasattr(module, attr)]
    cached = None

    def decode(codes):
        nonlocal cached
        # reset_streaming_state clears the KV cache before the reference
        # step. Never reuse state for subsequent blocks of generated speech.
        if owner._transformer_cache is not None:
            return step(codes)
        key = (codes.shape, np.asarray(codes).tobytes())
        if cached is not None and key == cached[0]:
            _, layers, buffers, audio = cached
            owner._transformer_cache = [copy(layer) for layer in layers]
            for (module, attr), value in zip(slots, buffers):
                setattr(module, attr, value)
            return audio

        audio = step(codes)
        # RotatingKVCache replaces its tensors when appending a multi-token
        # block. Snapshot the mutable cursors as well as the convolution tails.
        layers = [copy(layer) for layer in owner._transformer_cache]
        buffers = [getattr(module, attr) for module, attr in slots]
        cached = key, layers, buffers, audio
        return audio

    owner.streaming_step = decode


def cache_speaker_embedding(model):
    """Keep only the current immutable MLX reference and its speaker vector."""
    extract = getattr(model, "extract_speaker_embedding", None)
    if extract is None:
        return
    cached = None

    def embedding(audio, sr=24000):
        nonlocal cached
        if cached is None or cached[0] is not audio or cached[1] != sr:
            cached = (audio, sr, extract(audio, sr=sr))
        return cached[2]

    model.extract_speaker_embedding = embedding


class StressDictionary:
    """Keep RUAccent's full word list on disk instead of millions of Python strings."""

    def __init__(self, path):
        import gzip
        import sqlite3

        source = path / "dictionary" / "accents.json.gz"
        with source.open("rb") as f:
            digest = hashlib.file_digest(f, "sha256").hexdigest()
        index = path / f"stress-v1-{digest}.sqlite"
        if not index.exists():
            # Only publish a complete database, including on concurrent first starts.
            with tempfile.TemporaryDirectory(dir=path) as staging:
                tmp = Path(staging) / "index"
                with gzip.open(source, "rt", encoding="utf-8") as f:
                    words = json.load(f)
                with closing(sqlite3.connect(tmp)) as db:
                    db.execute("CREATE TABLE stress (word TEXT PRIMARY KEY, marked TEXT) WITHOUT ROWID")
                    db.executemany("INSERT INTO stress VALUES (?, ?)", words.items())
                    db.commit()
                tmp.replace(index)
        # Initialized on a loader thread and then read only by the speech worker.
        self.overrides = {}
        self.db = sqlite3.connect(index.resolve().as_uri() + "?mode=ro", uri=True,
                                  check_same_thread=False)
        self.db.execute("SELECT word FROM stress LIMIT 1").fetchone()

    def get(self, word, default=None):
        if word in self.overrides:
            return self.overrides[word]
        row = self.db.execute("SELECT marked FROM stress WHERE word = ?", (word,)).fetchone()
        return row[0] if row else default


def load_qwen_stress_models(path, accent):
    # RUAccent 1.6 constructs four ONNX sessions without exposing session
    # options. Limit their CPU pools during loading in the dedicated worker.
    # Otherwise idle threads keep spinning during the first MLX decoder step.
    from ruaccent import session_helper

    factory = session_helper.SessionOptions

    def options():
        opts = factory()
        opts.intra_op_num_threads = min(4, os.cpu_count() or 1)
        opts.add_session_config_entry("session.intra_op.allow_spinning", "0")
        return opts

    session_helper.SessionOptions = options
    try:
        return load_qwen_accent(path, accent)
    finally:
        session_helper.SessionOptions = factory


def load_qwen_accent(path, accent):
    import gzip
    import sqlite3

    try:
        words = StressDictionary(path)
        # RUAccent 1.6 loads the entire JSON unconditionally. Give its standard
        # loader a temporary view with just the built-in overrides in memory.
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            (root / "nn").symlink_to((path / "nn").resolve())
            dictionary = root / "dictionary"
            dictionary.mkdir()
            for name in ("yo_words", "yo_homographs", "omographs"):
                filename = name + ".json.gz"
                (dictionary / filename).symlink_to((path / "dictionary" / filename).resolve())
            with gzip.open(dictionary / "accents.json.gz", "wb") as f:
                f.write(b"{}")
            load_accent(root, accent)
        accent.workdir = str(path)
        words.overrides = accent.accents
        accent.accents = words
        return accent
    except (OSError, sqlite3.Error):
        # A read-only installation or a damaged index must not disable speech.
        return load_accent(path, accent)


def voice_recording(profiles, speaker):
    if speaker in ("aidar", "eugene", "xenia", "baya"):
        return Path(__file__).with_name("presets") / f"{speaker}.wav"
    if speaker == "recording":
        return profiles / "recording.wav"
    if isinstance(speaker, str) and re.fullmatch(r"[a-f0-9]{32}", speaker):
        return profiles / speaker / "recording.wav"
    raise ValueError("Неизвестный голос из библиотеки.")


def voice_reference(profiles, speaker):
    audio = voice_recording(profiles, speaker)
    transcript = audio.with_suffix(".txt").read_text(encoding="utf-8").strip()
    if not transcript:
        raise ValueError("Нет расшифровки образца голоса.")
    return audio, transcript


class QwenRu:
    """Qwen RU 1.7B or Base 0.6B conditioned on a local audio/transcript pair."""

    # A dedicated worker makes sampling independent of previous passages.
    # MLX clamps the penalty to at least 1.5 when using reference audio.
    attempts = ((42, 1.5), (7, 1.6))

    def __init__(self, path):
        import mlx.core as mx
        from mlx_audio.tts.utils import load_model

        # Cap reusable Metal buffers only. Active model weights are unaffected.
        mx.set_cache_limit(96 * 1024**2)
        self.profiles = path.parent.parent / "profiles"
        self.speaker = None
        if path.name == "qwen-compact":
            self.accent = None
            self.model = load_model(str(path))
        else:
            from concurrent.futures import ThreadPoolExecutor
            # Both packages lazily import transformers. Finish its initialization
            # here before loading the two sets of weights on separate threads.
            from ruaccent import RUAccent

            with ThreadPoolExecutor(max_workers=1) as pool:
                loading = pool.submit(load_qwen_stress_models, path.parent / "kokoro-ru" / "accent", RUAccent())
                self.model = load_model(str(path))
                self.accent = loading.result()
        cache_reference_decoder(self.model.speech_tokenizer.decoder)
        cache_speaker_embedding(self.model)

    def synthesize(self, text, method, *, min_seconds=0, **options):
        import numpy as np

        # A run without an end token can contain long loops. Retry once with
        # stronger repetition control instead of playing an unfinished clip.
        limit = 36 + (len(text) * 3 // 2)
        best, duration = None, 0
        for seed, penalty in self.attempts:
            if seed is not None:
                import mlx.core as mx

                mx.random.seed(seed)
            if best is not None:
                # Early stop, not a loop. Only vary the sampling seed.
                penalty = self.attempts[0][1]
            results = list(method(text=text, max_tokens=limit, repetition_penalty=penalty, **options))
            if not results or results[-1].token_count >= limit:
                continue
            seconds = sum(result.audio.size / result.sample_rate for result in results)
            if seconds > duration:
                best, duration = results, seconds
            if duration >= min_seconds:
                break
        if not best:
            raise ValueError("Qwen RU не завершила фразу. Попробуйте другой голос.")
        for result in best:
            yield np.asarray(result.audio).reshape(-1), result.sample_rate

    @property
    def temperature(self):
        # The low-pitched Eugene reference flattens questions at 0.75.
        # Keep the more conservative sampling for imported recordings.
        return 0.86 if self.speaker == "eugene" and self.accent is not None else 0.75

    def prepare_text(self, text):
        from silero_text import accentuate

        # The 0.6B Base checkpoint mispronounces combining stress marks.
        if self.accent is None:
            return text.replace("+", "").replace("\u0301", "")
        return accentuate(text, self.accent)

    def select_profile(self, speaker):
        if speaker == self.speaker and speaker:
            return
        from mlx_audio.utils import load_audio

        reference, transcript = voice_reference(self.profiles, speaker)
        audio = load_audio(str(reference), sample_rate=24000)
        if speaker == "eugene":
            # Complete the pause after the reference inside the prompt, so
            # the autoregressive decoder starts closer to the first phoneme.
            import mlx.core as mx

            audio = mx.concatenate([audio, mx.zeros((7680,), dtype=audio.dtype)])
        # Drop the old reference codes, but keep the MLX model and RUAccent.
        if hasattr(self.model, "_icl_cache"):
            self.model._icl_cache.clear()
        self.ref_text, self.ref_audio, self.speaker = transcript, audio, speaker

    def generate(self, text, speaker):
        self.select_profile(speaker)
        marked = self.prepare_text(text)
        # A normal end token can still mean the last sentence was skipped.
        # Above 20 characters/s, try once more and keep the longer complete
        # take. Exclude stress marks from the estimate.
        multiple = re.search(r'[.!?…]"?\s+\S', text)
        minimum = len(text.replace("+", "")) / 20 if multiple else 0
        yield from self.synthesize(marked, self.model.generate, lang_code="russian",
                                   ref_audio=self.ref_audio, ref_text=self.ref_text,
                                   temperature=self.temperature, min_seconds=minimum)

    def stream(self, text, speaker):
        import mlx.core as mx
        import numpy as np

        self.select_profile(speaker)
        marked = self.prepare_text(text)
        # When repeating the reference verbatim the primary seed can stop
        # at the end of the quote. Use the recovery seed up front in that case.
        def words(value):
            return re.findall(r"[а-яё]+", value.lower().replace("+", "").replace("\u0301", ""))

        ref = words(self.ref_text)
        target = words(text)
        quoted = ref and len(target) > len(ref) and target[:len(ref)] == ref
        mx.random.seed(self.attempts[1 if quoted else 0][0])
        limit = 36 + len(marked) * 3 // 2
        tokens = 0
        # One decoder state for the whole passage, including all pauses.
        for part in self.model.generate(
            text=marked, lang_code="russian", ref_audio=self.ref_audio, ref_text=self.ref_text,
            temperature=self.temperature, repetition_penalty=1.5, max_tokens=limit,
            stream=True, streaming_interval=0.16,
        ):
            tokens += part.token_count
            if tokens >= limit:
                raise ValueError("Qwen RU достигла ограничения длины фразы.")
            yield np.asarray(part.audio).reshape(-1), part.sample_rate
        if not tokens:
            raise ValueError("Модель не вернула звук.")


MODELS = {
    "kokoro-ru": KokoroRu,
    "tiny-voca-ru": TinyVocaRu,
    "xvibe-pocket-tts": XVibePocketTts,
    "qwen-ru": QwenRu,
    "qwen-compact": QwenRu,
}
