"""Local speech worker. Standard output is a JSON-lines protocol."""

import base64
import hashlib
import io
import json
import os
import re
import shutil
import sys
import tempfile
import textwrap
import unicodedata
import wave
from pathlib import Path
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
SILERO_MODEL = "v5_6_ru.pt"
SILERO_URL = f"https://models.silero.ai/models/tts/ru/{SILERO_MODEL}"
SILERO_HASH = "04cc9b1d08ce38bcaa9d02c488d80d3e6806d17f7eaa7c95982f36a3cbf50b2e"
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


def spoken_text(text):
    from num2words import num2words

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

    text = re.sub(r"[a-zA-Z]+", latin_as_russian, text)
    text = re.sub(r"[0-9]+", number_as_russian, text)
    text = text.translate(str.maketrans({
        "%": " процентов ", "+": " плюс ", "=": " равно ", "№": " номер ",
        "…": "...", "«": '"', "»": '"',
    }))
    text = re.sub(r'[^а-яё,.!?;:"\s]', " ", text, flags=re.IGNORECASE)
    text = " ".join(text.split())
    if not re.search("[а-яё]", text, flags=re.IGNORECASE):
        raise ValueError("В ответе нет текста для озвучивания.")
    return text


def emit(**message):
    print(json.dumps(message, ensure_ascii=False), flush=True)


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


def prepare_silero(root):
    __import__("torch")
    __import__("numpy")
    __import__("num2words")
    directory = root / "silero"
    directory.mkdir(parents=True, exist_ok=True)
    target = directory / SILERO_MODEL
    if target.is_file():
        with target.open("rb") as file:
            if hashlib.file_digest(file, "sha256").hexdigest() == SILERO_HASH:
                emit(stage="silero_check", percent=None)
                silero_pcm(load_silero(target), "Привет!", "xenia")
                emit(stage="ready", percent=None)
                return
    with tempfile.TemporaryDirectory(dir=directory, prefix="download-") as staging:
        model = Path(staging) / SILERO_MODEL
        download(SILERO_URL, model, "silero", SILERO_HASH)
        emit(stage="silero_check", percent=None)
        silero_pcm(load_silero(model), "Привет!", "xenia")
        model.replace(target)
    emit(stage="ready", percent=None)


def load_silero(path):
    import torch

    torch.set_num_threads(2)
    model = torch.package.PackageImporter(str(path)).load_pickle("tts_models", "model")
    model.to(torch.device("cpu"))
    return model


def silero_pcm(model, text, speaker):
    import numpy as np
    import torch
    from loudness import normalize_speech

    with torch.inference_mode():
        audio = model.apply_tts(
            text=text,
            speaker=speaker,
            sample_rate=SILERO_RATE,
            put_accent=True,
            put_yo=True,
            put_stress_homo=True,
            put_yo_homo=True,
        ).numpy()
    # Keep one PCM format for both Web Audio and the native duplex player.
    frames = round(audio.size * PCM_RATE / SILERO_RATE)
    positions = np.arange(frames) * (SILERO_RATE / PCM_RATE)
    samples = normalize_speech(np.interp(positions, np.arange(audio.size), audio), PCM_RATE)
    return np.rint(samples * 32768).astype("<i2").tobytes()


class Engine:
    def __init__(self, models):
        self.models = models
        self.recognizer = None
        self.synthesizer = None
        self.silero = None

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

    def silero_voice(self):
        if self.silero is None:
            self.silero = load_silero(self.models / "silero" / SILERO_MODEL)
        return self.silero

    def warm_voice(self, engine, speaker):
        if engine == "silero":
            if self.silero is None:
                silero_pcm(self.silero_voice(), "Привет.", speaker)
        elif self.synthesizer is None:
            self.voice().synth_audio("Привет.", speaker_id=speaker)
        return ""

    def synthesize(self, text, engine, speaker):
        normalized = spoken_text(text)
        chunks = textwrap.wrap(normalized, width=360)
        if engine == "silero":
            model = self.silero_voice()
            pcm = (silero_pcm(model, chunk, speaker) for chunk in chunks)
        else:
            model = self.voice()
            pcm = (model.synth_audio(chunk, speaker_id=speaker).astype("<i2", copy=False).tobytes()
                   for chunk in chunks)
        output = io.BytesIO()
        with wave.open(output, "wb") as wav:
            wav.setnchannels(1)
            wav.setsampwidth(2)
            wav.setframerate(PCM_RATE)
            for samples in pcm:
                wav.writeframesraw(samples)
        return base64.b64encode(output.getvalue()).decode("ascii")

    def serve(self):
        for line in sys.stdin:
            try:
                request = json.loads(line)
                if request["operation"] == "transcribe":
                    emit(result=self.transcribe(request["path"]))
                elif request["operation"] == "warm_recognition":
                    self.recognition()
                    emit(result="")
                elif request["operation"] == "warm_voice":
                    emit(result=self.warm_voice(request.get("engine", "vosk"), request["speaker"]))
                elif request["operation"] == "synthesize":
                    emit(result=self.synthesize(
                        request["text"], request.get("engine", "vosk"), request["speaker"],
                    ))
                else:
                    raise ValueError("Неизвестная команда голосового движка.")
            except Exception as error:
                emit(error=str(error))


if __name__ == "__main__":
    command, path = sys.argv[1:]
    if command in ("prepare", "prepare-silero"):
        try:
            setup = prepare_silero if command == "prepare-silero" else prepare
            setup(Path(path))
        except Exception as error:
            emit(error=str(error))
            sys.exit(1)
    elif command == "serve":
        Engine(Path(path)).serve()
