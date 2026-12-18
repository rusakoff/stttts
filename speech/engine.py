"""Local speech worker. Standard output is a JSON-lines protocol."""

import base64
from contextlib import redirect_stdout
import hashlib
import io
import json
import os
import re
import shutil
import sys
import tempfile
import time
import textwrap
import unicodedata
import wave
from pathlib import Path
from tarfile import open as open_tar
from urllib.request import urlopen
from zipfile import ZipFile

if sys.platform == "win32":
    # The runtime DLLs are installed in the app's local virtual environment.
    windows_runtime = os.add_dll_directory(str(Path(sys.prefix) / "Scripts"))

GIGAAM = (
    "https://huggingface.co/nocmt/GigaAM-v3-E2E-CTC-int8-ONNX/resolve/"
    "0928919f7df949871b507e16497b9e8cff7d0c6b/"
)
GIGAAM_FILES = {
    "model.int8.onnx": "784d77aaa7a0899a247e72c71d667792087ee4dec985db1f57961767a5f6014f",
    "tokens.txt": "142de7570b3de5b3035ce111a89c228e80e6085273731d944093ddf24fa539cd",
}
VOSK_MODEL = "vosk-model-tts-ru-0.9-multi"
VOSK_URL = f"https://alphacephei.com/vosk/models/{VOSK_MODEL}.zip"
VOSK_FILES = ("model.onnx", "dictionary", "config.json", "bert/vocab.txt", "bert/model.onnx")
SILERO_MODELS = {
    "silero": ("v5_6_ru.pt", "04cc9b1d08ce38bcaa9d02c488d80d3e6806d17f7eaa7c95982f36a3cbf50b2e"),
    "silero-v4": ("v4_ru.pt", "896ab96347d5bd781ab97959d4fd6885620e5aab52405d3445626eb7c1414b00"),
}
KOKORO_MODEL = "kokoro-multi-lang-v1_0"
KOKORO_URL = f"https://github.com/k2-fsa/sherpa-onnx/releases/download/tts-models/{KOKORO_MODEL}.tar.bz2"
KOKORO_HASH = "60703707bc05ccd48d60e1eb723f38b07d6e474795a0b6a588d7220400e0f7a4"
KOKORO_FILES = ("model.onnx", "voices.bin", "tokens.txt", "lexicon-us-en.txt",
                "espeak-ng-data/en_dict", "espeak-ng-data/phontab", "espeak-ng-data/phondata",
                "espeak-ng-data/phonindex")
PCM_RATE = 22050
SILERO_RATE = 24000


LATIN_NAMES = dict(zip(
    "abcdefghijklmnopqrstuvwxyz",
    "эй би си ди и эф джи эйч ай джей кей эл эм эн оу пи кью ар эс ти ю ви даблъю экс уай зи".split(),
))
LATIN_SOUNDS = dict(zip(
    "abcdefghijklmnopqrstuvwxyz",
    "а б к д е ф г х и дж к л м н о п к р с т у в в кс й з".split(),
))
LATIN_SOUNDS.update({
    "sh": "ш", "ch": "ч", "th": "т", "ph": "ф", "ck": "к", "qu": "кв",
    "oo": "у", "ee": "и", "wa": "ва", "tion": "шн", "tch": "ч",
})
COMMON_TERMS = {"rust": "раст", "cargo": "карго", "check": "чек", "tauri": "таури"}


def latin_as_russian(match):
    word = match[0]
    lower = word.lower()
    if lower in COMMON_TERMS:
        return COMMON_TERMS[lower]
    if len(word) == 1 or (word.isupper() and len(word) <= 6):
        return " ".join(LATIN_NAMES[letter] for letter in lower)
    return re.sub(r"tion|tch|sh|ch|th|ph|ck|qu|oo|ee|wa|[a-z]",
                  lambda part: LATIN_SOUNDS[part[0]], lower)


def spoken_text(text, *, for_silero=False, for_local=False):
    from num2words import num2words

    if for_silero:
        text = text.replace("‹", "").replace("›", "")
    text = "".join(
        "".join(part for part in unicodedata.normalize("NFKD", letter)
                if not unicodedata.combining(part))
        if unicodedata.name(letter, "").startswith("LATIN") else letter
        for letter in unicodedata.normalize("NFC", text)
    )

    def number_as_russian(match):
        number = match[0]
        if len(number) > 12 or (number.startswith("0") and len(number) > 1):
            return " " + " ".join(num2words(int(digit), lang="ru") for digit in number) + " "
        return " " + num2words(int(number), lang="ru") + " "

    if for_silero or for_local:
        from silero_text import expand_numbers, preserve_stress, silero_hints

        text = expand_numbers(text)
        text = re.sub(r"\bOpenCode\b", "о́упен ко́уд", text, flags=re.IGNORECASE)
        text = preserve_stress(silero_hints(text) if for_silero else text)
        if for_local:
            text = re.sub(r"\.{3,}", "…", text).replace("–", "—")
        allowed = r'[^а-яё+‐‑–—\-,.!?;:"\s…]'
    else:
        text = re.sub(r"[0-9]+", number_as_russian, text)
        text = text.replace("+", " плюс ")
        allowed = r'[^а-яё,.!?;:"\s]'

    text = re.sub(r"[a-zA-Z]+", latin_as_russian, text)
    text = text.translate(str.maketrans({
        "%": " процентов ", "=": " равно ", "№": " номер ",
        "…": "…" if for_local else "...", "«": '"', "»": '"',
    }))
    text = re.sub(allowed, " ", text, flags=re.IGNORECASE)
    text = " ".join(text.split())
    if for_silero or for_local:
        text = re.sub(r' ([,.!?;:])', r"\1", text)
    if not re.search("[а-яё]", text, flags=re.IGNORECASE):
        raise ValueError("В ответе нет текста для озвучивания.")
    return text


def emit(**message):
    print(json.dumps(message, ensure_ascii=False), file=sys.__stdout__, flush=True)


def download(url, target, stage, expected_hash=None):
    digest = hashlib.sha256()
    with urlopen(url, timeout=60) as response, target.open("wb") as file:
        total = int(response.headers.get("Content-Length", 0))
        received = 0
        last_percent = -5
        while chunk := response.read(1024 * 1024):
            file.write(chunk)
            digest.update(chunk)
            received += len(chunk)
            percent = received * 100 // total if total else 0
            if percent >= last_percent + 5:
                emit(stage=stage, percent=percent)
                last_percent = percent
        if total and received != total:
            raise OSError("Загрузка модели прервалась.")
    if expected_hash and digest.hexdigest() != expected_hash:
        raise ValueError(f"Контрольная сумма файла {target.name} не совпала.")


def prepare(root):
    # Fail before downloading models if a native library cannot be imported.
    __import__("sherpa_onnx")
    __import__("vosk_tts")
    __import__("num2words")
    root.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(dir=root, prefix="download-") as directory:
        staging = Path(directory)
        gigaam = root / "gigaam"
        if not all((gigaam / name).is_file() for name in GIGAAM_FILES):
            model_dir = staging / "gigaam"
            model_dir.mkdir()
            for name, digest in GIGAAM_FILES.items():
                download(GIGAAM + name, model_dir / name, "gigaam", digest)
            if gigaam.exists():
                shutil.rmtree(gigaam)
            model_dir.rename(gigaam)

        vosk = root / VOSK_MODEL
        if not all((vosk / name).is_file() for name in VOSK_FILES):
            archive = staging / "vosk.zip"
            download(VOSK_URL, archive, "vosk")
            emit(stage="unpack", percent=None)
            model_dir = staging / VOSK_MODEL
            with ZipFile(archive) as zip_file:
                for name in VOSK_FILES:
                    target = model_dir / name
                    target.parent.mkdir(parents=True, exist_ok=True)
                    with zip_file.open(f"{VOSK_MODEL}/{name}") as source, target.open("wb") as file:
                        shutil.copyfileobj(source, file)
            if vosk.exists():
                shutil.rmtree(vosk)
            model_dir.rename(vosk)

    emit(stage="ready", percent=None)


def prepare_silero(root, engine="silero"):
    __import__("torch")
    __import__("numpy")
    probe = spoken_text("Назначим 2 встречи.", for_silero=True)
    name, digest = SILERO_MODELS[engine]
    directory = root / "silero"
    directory.mkdir(parents=True, exist_ok=True)
    target = directory / name

    def check(path):
        emit(stage="silero_check", percent=None)
        silero_pcm(load_silero(path), probe, "eugene", engine)

    if target.is_file():
        with target.open("rb") as file:
            if hashlib.file_digest(file, "sha256").hexdigest() == digest:
                check(target)
                emit(stage="ready", percent=None)
                return
    with tempfile.TemporaryDirectory(dir=directory, prefix="download-") as staging:
        model = Path(staging) / name
        download(f"https://models.silero.ai/models/tts/ru/{name}", model, "silero", digest)
        check(model)
        model.replace(target)
    emit(stage="ready", percent=None)


def prepare_kokoro(root):
    root.mkdir(parents=True, exist_ok=True)
    target = root / KOKORO_MODEL
    with tempfile.TemporaryDirectory(dir=root, prefix="download-") as directory:
        staging = Path(directory)
        if all((target / name).is_file() for name in KOKORO_FILES):
            model_dir = target
        else:
            archive = staging / "kokoro.tar.bz2"
            download(KOKORO_URL, archive, "kokoro", KOKORO_HASH)
            emit(stage="unpack", percent=None)
            with open_tar(archive, "r:bz2") as model_archive:
                model_archive.extractall(staging, filter="data")
            model_dir = staging / KOKORO_MODEL
        emit(stage="kokoro_check", percent=None)
        kokoro_pcm(load_kokoro(model_dir), "Hello! We ran 2 tests.")
        if model_dir != target:
            if target.exists():
                shutil.rmtree(target)
            model_dir.rename(target)
    emit(stage="ready", percent=None)


def load_kokoro(path):
    import sherpa_onnx

    model = sherpa_onnx.OfflineTtsKokoroModelConfig(
        model=str(path / "model.onnx"),
        voices=str(path / "voices.bin"),
        tokens=str(path / "tokens.txt"),
        data_dir=str(path / "espeak-ng-data"),
        lexicon=str(path / "lexicon-us-en.txt"),
    )
    config = sherpa_onnx.OfflineTtsConfig(
        model=sherpa_onnx.OfflineTtsModelConfig(kokoro=model, num_threads=min(4, os.cpu_count() or 1)),
    )
    if not config.validate():
        raise ValueError("Проверьте файлы модели Kokoro.")
    return sherpa_onnx.OfflineTts(config)


def kokoro_pcm(model, text):
    # Speaker 3 is af_heart in this voice pack.
    audio = model.generate(text, sid=3)
    if not len(audio.samples):
        raise ValueError("В ответе нет текста для озвучивания Kokoro.")
    return resampled_pcm(audio.samples, audio.sample_rate)


def load_silero(path):
    import torch

    torch.set_num_threads(2)
    model = torch.package.PackageImporter(str(path)).load_pickle("tts_models", "model")
    model.to(torch.device("cpu"))
    return model


def silero_pcm(model, text, speaker, engine="silero"):
    import torch

    # Only the v5 API supports contextual stress and ё for homographs.
    extra = {} if engine == "silero-v4" else dict(put_stress_homo=True, put_yo_homo=True)

    def render(phrase, **options):
        return model.apply_tts(
            text=phrase,
            speaker=speaker,
            sample_rate=SILERO_RATE,
            put_accent=True,
            put_yo=True,
            **extra,
            **options,
        ).numpy()

    with torch.inference_mode():
        if engine == "silero" and "*" in text:
            try:
                audio = render(text, intensity=2 if "**" in text else 3)
            except (ValueError, AssertionError, RuntimeError, IndexError):
                # If Silero cannot align focus to the accented tokens, keep
                # speaking the original words, with no second chat request.
                audio = render(text.replace("*", ""))
        else:
            audio = render(text)
    return resampled_pcm(audio, SILERO_RATE)


def trim_silero_opening(pcm):
    """Cut only low-level noise before speech. Keep 12 ms for soft consonants."""
    import numpy as np

    prefix = np.frombuffer(pcm, dtype="<i2")[:PCM_RATE // 5]
    # A single early transient is a reason to keep the attack, not skip it.
    active = np.flatnonzero((prefix > 40) | (prefix < -40))
    if not active.size:
        return pcm
    start = max(0, int(active[0]) - round(PCM_RATE * 0.012))
    return pcm[2 * start:]


def resample(audio, sample_rate):
    import numpy as np

    # Keep one PCM format for both playback paths.
    frames = round(len(audio) * PCM_RATE / sample_rate)
    positions = np.arange(frames) * (sample_rate / PCM_RATE)
    return np.interp(positions, np.arange(len(audio)), audio)


def resampled_pcm(audio, sample_rate):
    import numpy as np
    from loudness import normalize_speech

    samples = normalize_speech(resample(audio, sample_rate), PCM_RATE)
    return np.rint(samples * 32768).astype("<i2").tobytes()


def playback_blocks(stream, minimum=0.26):
    """Remove only opening silence, keeping a buffer for the next decoder step."""
    import numpy as np

    pending = None
    started = False
    for samples, rate in stream:
        if not samples.size or not np.isfinite(samples).all():
            raise ValueError("Модель вернула повреждённый звук.")
        audio = samples if rate == PCM_RATE else resample(samples, rate)
        if not started:
            if pending is not None:
                audio = np.concatenate((pending, audio))
            # Retain soft consonants before the first clear onset. A block
            # consisting mostly of silence is too short to start playback.
            signal = np.flatnonzero(np.abs(audio) > 0.001)
            onset = signal[0] if signal.size else audio.size
            audio = audio[max(0, onset - round(0.04 * PCM_RATE)):]
            if audio.size < round(minimum * PCM_RATE):
                pending = audio
                continue
            started = True
            pending = None
        yield audio
    if pending is not None:
        yield pending


def phrase_pause(pcm, text):
    # Consecutive clips are queued without a gap. Keep the model's own pause
    # and add only what is missing at the end of a complete phrase.
    import numpy as np

    end = text.rstrip(' "»”')
    if end.endswith(("…", "...")):
        seconds = 0.48
    elif end.endswith(("?", "!")):
        seconds = 0.35
    elif end.endswith("."):
        seconds = 0.28
    else:
        return pcm
    target = round(seconds * PCM_RATE)
    tail = np.frombuffer(pcm, dtype="<i2")[-target:]
    audible = np.flatnonzero((tail > 200) | (tail < -200))
    missing = 0 if not audible.size else target - (len(tail) - 1 - audible[-1])
    return pcm + b"\0\0" * missing


class Engine:
    def __init__(self, models):
        self.models = models
        self.recognizer = None
        self.synthesizer = None
        self.silero = None
        self.silero_name = "silero"
        self.converter = None
        self.kokoro = None
        self.local_voice = None
        self.local_name = None
        self.last_qwen_use = None
        self.recent_speaker = None
        self.recent_pcm = {}

    def recognition(self):
        import sherpa_onnx

        if self.recognizer is None:
            self.recognizer = sherpa_onnx.OfflineRecognizer.from_nemo_ctc(
                model=str(self.models / "gigaam" / "model.int8.onnx"),
                tokens=str(self.models / "gigaam" / "tokens.txt"),
                num_threads=3,
                sample_rate=16000,
                feature_dim=64,
            )
        return self.recognizer

    def transcribe(self, audio_path):
        import numpy as np

        with wave.open(audio_path, "rb") as reader:
            if (reader.getframerate(), reader.getnchannels(), reader.getsampwidth()) != (16000, 1, 2):
                raise ValueError("Ожидается запись WAV 16 кГц, моно, 16 бит.")
            samples = np.frombuffer(reader.readframes(reader.getnframes()), dtype="<i2")
        return self.decode_speech(samples)

    def warm_recognition(self):
        if self.recognizer is None:
            import numpy as np
            # Initializing the recognizer alone leaves the first ONNX decode
            # on the critical path. Use a disposable stream, never the mic.
            self.decode_speech(np.zeros(16000, dtype=np.int16))

    def decode_speech(self, samples):
        import numpy as np

        recognizer = self.recognition()
        stream = recognizer.create_stream()
        stream.accept_waveform(16000, samples.astype(np.float32) / 32768)
        recognizer.decode_stream(stream)
        return stream.result.text.strip()

    def voice(self):
        from vosk_tts import Model, Synth

        if self.synthesizer is None:
            self.synthesizer = Synth(Model(model_path=self.models / VOSK_MODEL))
        return self.synthesizer

    def silero_voice(self, engine="silero"):
        if self.silero is None or self.silero_name != engine:
            name, _ = SILERO_MODELS[engine]
            self.silero = load_silero(self.models / "silero" / name)
            self.silero_name = engine
        return self.silero

    def kokoro_voice(self):
        if self.kokoro is None:
            self.kokoro = load_kokoro(self.models / KOKORO_MODEL)
        return self.kokoro

    def local_pcm(self, engine, speaker, chunks):
        from local_voices import MODELS
        import numpy as np

        if self.local_name != engine:
            self.local_voice = MODELS[engine](self.models / engine)
            self.local_name = engine
        for chunk in chunks:
            produced = False
            for samples, rate in self.local_voice.generate(chunk, speaker):
                if not samples.size or not np.isfinite(samples).all() or np.max(np.abs(samples)) < 1e-5:
                    raise ValueError("Модель вернула пустой или повреждённый звук.")
                produced = True
                yield phrase_pause(resampled_pcm(samples, rate), chunk)
            if not produced:
                raise ValueError("Модель не вернула звук.")

    def host_stream(self, text):
        import numpy as np
        from openvoice import Converter

        if self.converter is None:
            self.converter = Converter(
                self.models / "openvoice",
                Path(__file__).with_name("presets") / "aidar.wav",
                self.models.parent / "profiles" / "recording.wav",
            )
        pcm = silero_pcm(self.silero_voice(), text, "aidar")
        yield from self.converter.stream(np.frombuffer(pcm, "<i2") / 32768)

    def stream_recording(self, text, send, speaker="recording", *, warming=False):
        host = speaker == "host"
        normalized = spoken_text(text, for_local=not host, for_silero=host)
        if self.recent_speaker != speaker or self.local_name != "qwen-ru":
            self.recent_pcm.clear()
            self.recent_speaker = speaker
        if not warming and normalized in self.recent_pcm:
            for pcm in self.recent_pcm[normalized]:
                if send(base64.b64encode(pcm).decode("ascii")) is False:
                    break
            return

        chunks = textwrap.wrap(normalized, width=360, break_on_hyphens=False)
        # Keep only complete short replies in this worker's memory (4 MiB max).
        remaining = 512 * 1024 if not host and len(normalized) <= 190 else 0
        saved = []
        for pcm in self.recording_pcm(chunks, speaker):
            if send(base64.b64encode(pcm).decode("ascii")) is False:
                return
            if not host:
                self.last_qwen_use = time.monotonic()
            remaining -= len(pcm)
            if remaining >= 0:
                saved.append(pcm)
        if saved and remaining >= 0:
            if len(self.recent_pcm) >= 8:
                self.recent_pcm.pop(next(iter(self.recent_pcm)))
            self.recent_pcm[normalized] = saved

    def recording_pcm(self, chunks, speaker):
        import numpy as np
        from loudness import TARGET_LUFS, limit_peaks, speech_loudness

        host = speaker == "host"
        if not host and self.local_name != "qwen-ru":
            from local_voices import QwenRu

            self.local_voice = QwenRu(self.models / "qwen-ru")
            self.local_name = "qwen-ru"
        for chunk in chunks:
            gain = None
            tail = b""
            stream = self.host_stream(chunk) if host else self.local_voice.stream(chunk, speaker)
            opening = None
            for audio in playback_blocks(stream, minimum=0.26 if host else 0.14):
                # Start with two Qwen tokens. Once four are available, settle
                # on the original gain for the passage, with a smooth transition.
                previous = gain
                if gain is None or opening is not None:
                    window = audio if opening is None else np.concatenate((opening, audio))
                    level = speech_loudness(window, PCM_RATE)
                    opening = window if not host and window.size < round(0.26 * PCM_RATE) else None
                    if level is not None:
                        # Leave headroom for a quiet lead-in before the first vowel.
                        target = TARGET_LUFS - 1.5 if opening is not None else TARGET_LUFS
                        gain = 10 ** (min(12, target - level) / 20)
                leveled = audio * (gain or 1)
                if previous is not None and previous != gain:
                    ramp = min(audio.size, round(0.06 * PCM_RATE))
                    leveled[:ramp] = audio[:ramp] * np.linspace(previous, gain, ramp)
                leveled = limit_peaks(leveled, PCM_RATE)
                pcm = np.rint(leveled * 32768).astype("<i2").tobytes()
                yield pcm
                tail = (tail + pcm)[-PCM_RATE:]
            if gain is None:
                raise ValueError("Модель не вернула речь.")
            pause = phrase_pause(tail, chunk)[len(tail):]
            if pause:
                yield pause

    def warm_voice(self, engine, speaker, *, live=False):
        if engine == "qwen-ru":
            refresh = live and (self.last_qwen_use is None or time.monotonic() - self.last_qwen_use > 15)
            if self.local_name != engine or self.local_voice.speaker != speaker or refresh:
                # Decode just the first packet. Bypass replay so this refreshes
                # the model even when the phrase is in the audio cache.
                self.stream_recording("Сегодня на улице хорошая погода.", lambda _: False, speaker, warming=True)
                if live:
                    self.last_qwen_use = time.monotonic()
        elif engine in ("kokoro-ru", "qwen"):
            if self.local_name != engine:
                self.synthesize("Привет!", engine, speaker)
        elif engine == "kokoro":
            if self.kokoro is None:
                kokoro_pcm(self.kokoro_voice(), "Hello!")
        elif engine in SILERO_MODELS:
            cold = self.silero is None or self.silero_name != engine
            if speaker == "host":
                if self.converter is None or cold:
                    self.stream_recording("Доброе утро!", lambda _: False, speaker)
            elif cold:
                probe = spoken_text("Назначим 2 встречи.", for_silero=True)
                silero_pcm(self.silero_voice(engine), probe, speaker, engine)
        elif self.synthesizer is None:
            self.voice().synth_audio("Привет.", speaker_id=speaker)
        return ""

    def synthesize(self, text, engine, speaker, *, opening=True, intonation="neutral"):
        local = engine in ("kokoro-ru", "qwen", "qwen-ru")
        normalized = text if engine == "kokoro" else spoken_text(
            text, for_silero=engine in SILERO_MODELS, for_local=local,
        )
        if engine == "qwen":
            from silero_text import acute_marks

            normalized = acute_marks(normalized)
        chunks = textwrap.wrap(normalized, width=360, break_on_hyphens=engine not in SILERO_MODELS)
        if local:
            pcm = self.local_pcm(engine, speaker, chunks)
        elif engine == "kokoro":
            model = self.kokoro_voice()
            pcm = (kokoro_pcm(model, chunk) for chunk in chunks)
        elif engine == "silero" and speaker == "host":
            pcm = self.recording_pcm(chunks, speaker)
        elif engine in SILERO_MODELS:
            model = self.silero_voice(engine)
            if engine == "silero" and intonation != "neutral":
                from silero_text import silero_focus

                chunks = [silero_focus(chunk, text, intonation) for chunk in chunks]
            pcm = (silero_pcm(model, chunk, speaker, engine) for chunk in chunks)
        elif engine == "vosk":
            model = self.voice()
            pcm = (model.synth_audio(chunk, speaker_id=speaker).astype("<i2", copy=False).tobytes()
                   for chunk in chunks)
        else:
            raise ValueError("Неизвестная модель озвучивания.")
        output = io.BytesIO()
        with wave.open(output, "wb") as wav:
            wav.setnchannels(1)
            wav.setsampwidth(2)
            wav.setframerate(PCM_RATE)
            for index, samples in enumerate(pcm):
                if engine == "silero-v4" and opening and index == 0:
                    samples = trim_silero_opening(samples)
                wav.writeframesraw(samples)
        return base64.b64encode(output.getvalue()).decode("ascii")

    def serve(self):
        def send_audio(data):
            emit(pcm=data)
            # The worker is single-request. A stop releases MLX at the next
            # block rather than generating the rest of a cancelled answer.
            return sys.stdin.readline().strip() == "continue"

        for line in sys.stdin:
            try:
                request = json.loads(line)
                if request["operation"] == "transcribe":
                    emit(result=self.transcribe(request["path"]))
                elif request["operation"] == "warm_recognition":
                    self.warm_recognition()
                    emit(result="")
                elif request["operation"] == "warm_voice":
                    emit(result=self.warm_voice(request.get("engine", "vosk"), request.get("speaker"),
                                                live=request.get("live", False)))
                elif request["operation"] == "stream_recording":
                    self.stream_recording(request["text"], send_audio, request.get("speaker", "recording"))
                    emit(result="")
                elif request["operation"] == "synthesize":
                    emit(result=self.synthesize(
                        request["text"], request.get("engine", "vosk"), request.get("speaker"),
                        opening=request.get("opening", True),
                        intonation=request.get("intonation", "neutral"),
                    ))
                else:
                    raise ValueError("Неизвестная команда голосового движка.")
            except Exception as error:
                emit(error=str(error))


def prepare_openvoice(root):
    from local_voices import install_files

    install_files(root / "openvoice", "openvoice", emit)
    emit(stage="openvoice_check", percent=None)
    Engine(root).warm_voice("silero", "host")
    emit(stage="ready", percent=None)


def prepare_local(root, name):
    from local_voices import install_files

    if name in ("kokoro-ru", "qwen-ru"):
        install_files(root / "kokoro-ru", "ruaccent", emit)
    install_files(root / name, name, emit)
    emit(stage=name + "_check", percent=None)
    engine = Engine(root)
    speakers = {"kokoro-ru": ("sveta", "masha", "dima"), "qwen": ("vivian",),
                "qwen-ru": ("eugene",)}
    for speaker in speakers[name]:
        engine.synthesize("Назначим 2 встречи.", name, speaker)
    emit(stage="ready", percent=None)


if __name__ == "__main__":
    command, path = sys.argv[1:]
    installers = {"prepare": prepare, "prepare-silero": prepare_silero,
                  "prepare-silero-v4": lambda root: prepare_silero(root, "silero-v4"),
                  "prepare-openvoice": prepare_openvoice,
                  "prepare-kokoro": prepare_kokoro,
                  "prepare-kokoro-ru": lambda root: prepare_local(root, "kokoro-ru"),
                  "prepare-qwen-ru": lambda root: prepare_local(root, "qwen-ru"),
                  "prepare-qwen": lambda root: prepare_local(root, "qwen")}
    if command in installers:
        try:
            with redirect_stdout(sys.stderr):
                installers[command](Path(path))
        except Exception as error:
            emit(error=str(error))
            sys.exit(1)
    elif command == "serve":
        # Libraries such as MLX Audio log diagnostics to stdout. Reserve it for JSON.
        with redirect_stdout(sys.stderr):
            Engine(Path(path)).serve()
