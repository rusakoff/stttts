use crate::profiles::ProfileId;
use crate::{model_download, native_speech, zonos};
use base64::{Engine, engine::general_purpose::STANDARD};
use fs2::FileExt;
use serde_json::{Value, json};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdout, Command, Stdio};
use std::sync::{LazyLock, Mutex};

use crate::settings::{
    Intonation, KokoroRuVoice, OpenVoiceSource, QWEN_SUPPORTED, QwenSize, RvcTuning, SileroVersion,
    SileroVoice, TinyVocaRuVoice, XVibeVoice, ZONOS_SUPPORTED,
};

impl QwenSize {
    fn engine(self) -> &'static str {
        match self {
            Self::Ru17 => "qwen-ru",
            Self::Base06 => "qwen-compact",
        }
    }
}

impl SileroVersion {
    fn marker(self) -> &'static str {
        match self {
            Self::V56 => "ready-silero-v2",
            Self::V4 => "ready-silero-v4-ru",
        }
    }

    fn engine(self) -> &'static str {
        match self {
            Self::V56 => "silero",
            Self::V4 => "silero-v4",
        }
    }
}

const PIPER_MODEL: &str = "models/vits-piper-ru_RU-irina-medium";
static GIGAAM_ASSETS: LazyLock<Value> = LazyLock::new(|| {
    let manifest: Value = serde_json::from_str(include_str!("../speech/models.json"))
        .expect("valid speech model manifest");
    manifest["gigaam"].clone()
});

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Voice {
    Vosk {
        speaker: u8,
    },
    Silero {
        speaker: SileroVoice,
        version: SileroVersion,
        intonation: Intonation,
        tuning: Option<RvcTuning>,
        maximum: bool,
        smooth: bool,
    },
    OpenVoice {
        profile: ProfileId,
        source: OpenVoiceSource,
        intonation: Intonation,
    },
    Kokoro,
    Piper,
    TinyVocaRu {
        speaker: TinyVocaRuVoice,
    },
    XVibePocketTts {
        speaker: XVibeVoice,
    },
    KokoroRu {
        speaker: KokoroRuVoice,
    },
    QwenRu(ProfileId, QwenSize),
    Zonos3Mini(ProfileId, Option<(SileroVoice, RvcTuning)>),
}

impl Voice {
    #[cfg(test)]
    pub const HOST: Self = Self::OpenVoice {
        profile: ProfileId::Recording,
        source: OpenVoiceSource::Aidar,
        intonation: Intonation::Neutral,
    };

    pub fn is_silero(self) -> bool {
        matches!(self, Self::Silero { .. } | Self::OpenVoice { .. })
    }

    pub fn output_rate(self) -> u32 {
        match self {
            Self::Silero {
                speaker,
                maximum: true,
                ..
            } if speaker.is_rvc() => 40_000,
            Self::Silero { maximum: true, .. } => 48_000,
            _ => 22_050,
        }
    }

    pub fn streams(self) -> bool {
        matches!(
            self,
            Self::QwenRu(..)
                | Self::OpenVoice { .. }
                | Self::XVibePocketTts { .. }
                | Self::Zonos3Mini(..)
        ) || matches!(self, Self::Silero {speaker, maximum, ..} if maximum || speaker.is_rvc())
    }
}

pub struct Progress {
    pub stage: String,
    pub percent: Option<u8>,
}

pub struct Speech {
    root: PathBuf,
    script: PathBuf,
    recognition: Mutex<Option<sherpa_onnx::OfflineRecognizer>>,
    synthesis: Mutex<Option<Worker>>,
    silero: Mutex<Option<Worker>>,
    kokoro: Mutex<Option<sherpa_onnx::OfflineTts>>,
    piper: Mutex<Option<Worker>>,
    tiny_voca_ru: Mutex<Option<Worker>>,
    xvibe: Mutex<Option<Worker>>,
    kokoro_ru: Mutex<Option<Worker>>,
    qwen_ru: Mutex<Option<Worker>>,
    zonos: Mutex<Option<zonos::Server>>,
    zonos_accent: Mutex<Option<Worker>>,
    zonos_rvc: Mutex<Option<Worker>>,
}

impl Speech {
    pub fn new(root: PathBuf, script: PathBuf) -> Self {
        Self {
            root,
            script,
            recognition: Mutex::new(None),
            synthesis: Mutex::new(None),
            silero: Mutex::new(None),
            kokoro: Mutex::new(None),
            piper: Mutex::new(None),
            tiny_voca_ru: Mutex::new(None),
            xvibe: Mutex::new(None),
            kokoro_ru: Mutex::new(None),
            qwen_ru: Mutex::new(None),
            zonos: Mutex::new(None),
            zonos_accent: Mutex::new(None),
            zonos_rvc: Mutex::new(None),
        }
    }

    pub fn gigaam_ready(&self) -> bool {
        Self::assets_ready(&self.root.join(native_speech::GIGAAM), &GIGAAM_ASSETS)
    }

    pub fn vosk_ready(&self) -> bool {
        self.root.join("ready-v2").is_file()
            && self.python("runtime").is_file()
            && self
                .root
                .join("models/vosk-model-tts-ru-0.9-multi/model.onnx")
                .is_file()
            && self
                .root
                .join("models/vosk-model-tts-ru-0.9-multi/bert/model.onnx")
                .is_file()
    }

    pub fn silero_ready(&self, version: SileroVersion) -> bool {
        let model = match version {
            SileroVersion::V56 => "models/silero/v5_6_ru.pt",
            SileroVersion::V4 => "models/silero/v4_ru.pt",
        };
        cfg!(target_os = "macos")
            && self.root.join(version.marker()).is_file()
            && self.python("silero-runtime").is_file()
            && self.root.join(model).is_file()
    }

    pub fn rvc_ready(&self) -> bool {
        self.root.join("ready-rvc-v1").is_file()
            && Self::assets_ready(
                &self.root.join("models/rvc"),
                &serde_json::from_str::<Value>(include_str!("../speech/models.json"))
                    .expect("valid speech model manifest")["rvc"],
            )
    }

    pub fn openvoice_ready(&self) -> bool {
        self.silero_ready(SileroVersion::V56)
            && self.root.join("ready-openvoice-v1").is_file()
            && Self::assets_ready(
                &self.root.join("models/openvoice"),
                &serde_json::from_str::<Value>(include_str!("../speech/models.json"))
                    .expect("valid speech model manifest")["openvoice"],
            )
    }

    fn check_openvoice(&self, id: ProfileId) -> Result<(), String> {
        let root = self.profiles_dir();
        let reference = match id {
            ProfileId::Recording => root.join("recording.wav"),
            ProfileId::Custom(_) => root.join(id.key()).join("recording.wav"),
            _ => return Err("Выберите голос из библиотеки.".into()),
        };
        if !reference.is_file() {
            return Err("Не найден образец выбранного голоса.".into());
        }
        if !self.openvoice_ready() {
            return Err("Сначала установите Silero 5.6 и OpenVoice в настройках звука.".into());
        }
        Ok(())
    }

    pub fn kokoro_ready(&self) -> bool {
        native_speech::kokoro_ready(&self.root.join(native_speech::KOKORO))
    }

    pub fn piper_ready(&self) -> bool {
        let model = self.root.join(PIPER_MODEL);
        self.root.join("ready-piper-v1").is_file()
            && self.python("piper-runtime").is_file()
            && [
                "ru_RU-irina-medium.onnx",
                "tokens.txt",
                "espeak-ng-data/ru_dict",
                "espeak-ng-data/phontab",
                "espeak-ng-data/phondata",
                "espeak-ng-data/phonindex",
                "espeak-ng-data/lang/zle/ru",
            ]
            .iter()
            .all(|file| model.join(file).is_file())
    }

    fn model_ready(&self, name: &str, version: u8) -> bool {
        let model = self.root.join("models").join(name);
        let runtime = if name == "qwen-compact" {
            "qwen-ru"
        } else {
            name
        };
        if !self.root.join(format!("ready-{name}-v{version}")).is_file()
            || !self.python(&format!("{runtime}-runtime")).is_file()
        {
            return false;
        }
        let manifest: Value = serde_json::from_str(include_str!("../speech/models.json"))
            .expect("valid speech model manifest");
        Self::assets_ready(&model, &manifest[name])
            && (!matches!(name, "kokoro-ru" | "qwen-ru" | "xvibe-pocket-tts")
                || Self::assets_ready(&self.root.join("models/kokoro-ru"), &manifest["ruaccent"]))
    }

    fn assets_ready(model: &Path, sources: &Value) -> bool {
        sources.as_array().unwrap().iter().all(|source| {
            let folder = model.join(source["folder"].as_str().unwrap());
            source["files"]
                .as_object()
                .unwrap()
                .iter()
                .all(|(file, info)| {
                    folder
                        .join(file)
                        .metadata()
                        .is_ok_and(|m| m.is_file() && Some(m.len()) == info[0].as_u64())
                })
        })
    }

    pub fn kokoro_ru_ready(&self) -> bool {
        self.model_ready("kokoro-ru", 1)
    }

    pub fn tiny_voca_ru_ready(&self) -> bool {
        self.model_ready("tiny-voca-ru", 1)
    }

    pub fn setup_tiny_voca_ru(&self, progress: impl Fn(Progress)) -> Result<(), String> {
        self.install(
            progress,
            || self.tiny_voca_ru_ready(),
            "tiny-voca-ru-runtime",
            "requirements-tiny-voca-ru.txt",
            "prepare-tiny-voca-ru",
            "ready-tiny-voca-ru-v1",
        )
    }

    pub fn xvibe_ready(&self) -> bool {
        self.model_ready("xvibe-pocket-tts", 1)
    }

    pub fn setup_xvibe(&self, progress: impl Fn(Progress)) -> Result<(), String> {
        self.install(
            progress,
            || self.xvibe_ready(),
            "xvibe-pocket-tts-runtime",
            "requirements-xvibe-pocket-tts.txt",
            "prepare-xvibe-pocket-tts",
            "ready-xvibe-pocket-tts-v1",
        )
    }

    pub fn profiles_dir(&self) -> PathBuf {
        self.root.join("profiles")
    }

    pub fn zonos_ready(&self) -> bool {
        ZONOS_SUPPORTED
            && zonos::binary(&self.script).is_file()
            && self.root.join("ready-zonos3-mini-v1").is_file()
            && Self::assets_ready(&self.root.join("models/zonos3-mini"), &Self::zonos_assets())
    }

    fn zonos_assets() -> Value {
        let manifest: Value = serde_json::from_str(include_str!("../speech/models.json"))
            .expect("valid speech model manifest");
        manifest["zonos3-mini"].clone()
    }

    pub fn setup_zonos(&self, progress: impl Fn(Progress)) -> Result<(), String> {
        if !ZONOS_SUPPORTED {
            return Err("ZONOS3-Mini недоступен на этой платформе.".into());
        }
        if self.zonos_ready() {
            return Ok(());
        }
        let executable = zonos::binary(&self.script);
        if !executable.is_file() {
            return Err("Не найден нативный движок ZONOS3-Mini. Переустановите «Эфир».".into());
        }
        let _lock = self.setup_lock()?;
        if self.zonos_ready() {
            return Ok(());
        }
        let model = self.root.join("models/zonos3-mini");
        model_download::hugging_face(&model, &Self::zonos_assets(), |percent| {
            progress(Progress {
                stage: "zonos3-mini".into(),
                percent: Some(percent),
            });
        })
        .map_err(|error| format!("ZONOS3-Mini: {error}"))?;
        progress(Progress {
            stage: "zonos3-mini_check".into(),
            percent: None,
        });
        let mut server = zonos::Server::spawn(&executable, &model)?;
        let profile = if cfg!(windows) {
            ProfileId::Custom(uuid::Uuid::from_u128(0x740ede9fdf6c402fb0fb38006480e097))
        } else {
            ProfileId::Eugene
        };
        server.warm(&self.zonos_reference(profile))?;
        std::fs::write(self.root.join("ready-zonos3-mini-v1"), b"").map_err(speech_error)?;
        *self.zonos.lock().map_err(speech_error)? = Some(server);
        progress(Progress {
            stage: "ready".into(),
            percent: None,
        });
        Ok(())
    }

    fn zonos_reference(&self, profile: ProfileId) -> PathBuf {
        match profile {
            ProfileId::Recording => self.profiles_dir().join("recording.wav"),
            ProfileId::Custom(_) => self
                .profiles_dir()
                .join(profile.key())
                .join("recording.wav"),
            _ => self
                .script
                .with_file_name("presets")
                .join(format!("{}.wav", profile.key())),
        }
    }

    fn setup_zonos_accent(&self) -> Result<(), String> {
        self.install(
            |_| {},
            || {
                let manifest: Value = serde_json::from_str(include_str!("../speech/models.json"))
                    .expect("valid speech model manifest");
                self.root.join("ready-ruaccent-v1").is_file()
                    && self.python("ruaccent-runtime").is_file()
                    && Self::assets_ready(
                        &self.root.join("models/kokoro-ru"),
                        &manifest["ruaccent"],
                    )
            },
            "ruaccent-runtime",
            "requirements-ruaccent.txt",
            "prepare-ruaccent",
            "ready-ruaccent-v1",
        )
    }

    fn accent_zonos(&self, text: &str) -> Result<String, String> {
        self.setup_zonos_accent()?;
        self.request(
            &self.zonos_accent,
            &self.python("ruaccent-runtime"),
            json!({"operation":"accentuate", "text":text}),
        )
    }

    pub fn warm_zonos_accent(&self) -> Result<(), String> {
        self.accent_zonos("Сегодня хорошая погода.").map(drop)
    }

    fn zonos_request<T>(
        &self,
        profile: ProfileId,
        request: impl FnOnce(&mut zonos::Server, &Path) -> Result<T, String>,
    ) -> Result<T, String> {
        if !self.zonos_ready() {
            return Err("Сначала установите ZONOS3-Mini в настройках звука.".into());
        }
        let reference = self.zonos_reference(profile);
        if !reference.is_file() {
            return Err("Не найден образец выбранного голоса.".into());
        }
        self.release_other_voices(Voice::Zonos3Mini(profile, None));
        let mut worker = self.zonos.lock().map_err(speech_error)?;
        if worker.as_mut().is_some_and(|active| !active.running()) {
            worker.take();
        }
        let server = match worker.as_mut() {
            Some(server) => server,
            None => worker.insert(zonos::Server::spawn(
                &zonos::binary(&self.script),
                &self.root.join("models/zonos3-mini"),
            )?),
        };
        request(server, &reference)
    }

    pub fn qwen_ru_ready(&self, size: QwenSize) -> bool {
        QWEN_SUPPORTED && self.model_ready(size.engine(), 1)
    }

    pub fn setup_qwen_ru(&self, progress: impl Fn(Progress)) -> Result<(), String> {
        if !QWEN_SUPPORTED {
            return Err("Для Qwen RU нужен Mac с Apple Silicon.".into());
        }
        self.install(
            progress,
            || self.qwen_ru_ready(QwenSize::Ru17),
            "qwen-ru-runtime",
            "requirements-qwen-ru.txt",
            "prepare-qwen-ru",
            "ready-qwen-ru-v1",
        )
    }

    pub fn setup_qwen_compact(&self, progress: impl Fn(Progress)) -> Result<(), String> {
        if !QWEN_SUPPORTED {
            return Err("Для Qwen RU нужен Mac с Apple Silicon.".into());
        }
        self.install(
            progress,
            || self.qwen_ru_ready(QwenSize::Base06),
            "qwen-ru-runtime",
            "requirements-qwen-ru.txt",
            "prepare-qwen-compact",
            "ready-qwen-compact-v1",
        )
    }

    pub fn setup_kokoro_ru(&self, progress: impl Fn(Progress)) -> Result<(), String> {
        self.install(
            progress,
            || self.kokoro_ru_ready(),
            "kokoro-ru-runtime",
            "requirements-kokoro-ru.txt",
            "prepare-kokoro-ru",
            "ready-kokoro-ru-v1",
        )
    }

    pub fn setup_gigaam(&self, progress: impl Fn(Progress)) -> Result<(), String> {
        let _lock = self.setup_lock()?;
        if self.gigaam_ready() {
            return Ok(());
        }
        model_download::hugging_face(
            &self.root.join(native_speech::GIGAAM),
            &GIGAAM_ASSETS,
            |percent| {
                progress(Progress {
                    stage: "gigaam".into(),
                    percent: Some(percent),
                });
            },
        )?;
        progress(Progress {
            stage: "gigaam_check".into(),
            percent: None,
        });
        self.warm_recognition()?;
        progress(Progress {
            stage: "ready".into(),
            percent: None,
        });
        Ok(())
    }

    pub fn setup_vosk(&self, progress: impl Fn(Progress)) -> Result<(), String> {
        self.install(
            progress,
            || self.vosk_ready(),
            "runtime",
            "requirements.txt",
            "prepare-vosk",
            "ready-v2",
        )
    }

    pub fn setup_silero(
        &self,
        version: SileroVersion,
        progress: impl Fn(Progress),
    ) -> Result<(), String> {
        if !cfg!(target_os = "macos") {
            return Err("Silero доступен в версии для macOS.".into());
        }
        self.install(
            progress,
            || self.silero_ready(version),
            "silero-runtime",
            "requirements-silero.txt",
            &format!("prepare-{}", version.engine()),
            version.marker(),
        )
    }

    pub fn setup_rvc(
        &self,
        version: SileroVersion,
        progress: impl Fn(Progress),
    ) -> Result<(), String> {
        self.setup_silero(version, &progress)?;
        self.install(
            progress,
            || self.rvc_ready(),
            "silero-runtime",
            "requirements-openvoice.txt",
            &format!("prepare-rvc-{}", version.engine()),
            "ready-rvc-v1",
        )
    }

    pub fn setup_openvoice(&self, progress: impl Fn(Progress)) -> Result<(), String> {
        self.setup_silero(SileroVersion::V56, &progress)?;
        self.install(
            progress,
            || self.openvoice_ready(),
            "silero-runtime",
            "requirements-openvoice.txt",
            "prepare-openvoice",
            "ready-openvoice-v1",
        )
    }

    pub fn setup_kokoro(&self, progress: impl Fn(Progress)) -> Result<(), String> {
        let _lock = self.setup_lock()?;
        if self.kokoro_ready() {
            return Ok(());
        }
        let mut kokoro = self.kokoro.lock().map_err(speech_error)?;
        *kokoro = Some(native_speech::download_kokoro(
            &self.root.join(native_speech::KOKORO),
            |stage, percent| {
                progress(Progress {
                    stage: stage.into(),
                    percent,
                })
            },
        )?);
        progress(Progress {
            stage: "ready".into(),
            percent: None,
        });
        Ok(())
    }

    pub fn setup_piper(&self, progress: impl Fn(Progress)) -> Result<(), String> {
        self.install(
            progress,
            || self.piper_ready(),
            "piper-runtime",
            "requirements-piper.txt",
            "prepare-piper",
            "ready-piper-v1",
        )
    }

    fn setup_lock(&self) -> Result<std::fs::File, String> {
        std::fs::create_dir_all(&self.root).map_err(speech_error)?;
        let lock = std::fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(self.root.join("setup.lock"))
            .map_err(speech_error)?;
        lock.try_lock_exclusive()
            .map_err(|_| "Установка голосовых моделей уже запущена в другом окне.".to_owned())?;
        Ok(lock)
    }

    fn install(
        &self,
        progress: impl Fn(Progress),
        ready: impl Fn() -> bool,
        runtime: &str,
        requirements: &str,
        prepare: &str,
        marker: &str,
    ) -> Result<(), String> {
        if ready() {
            return Ok(());
        }
        let report = |stage: &str, percent| {
            progress(Progress {
                stage: stage.to_owned(),
                percent,
            });
        };
        let _lock = self.setup_lock()?;
        if ready() {
            return Ok(());
        }
        if !self.script.is_file() {
            return Err("Не найден файл голосового движка. Переустановите приложение.".into());
        }

        report("runtime", None);
        let bundled_uv = self.script.with_file_name("uv.exe");
        let uv = if cfg!(windows) && bundled_uv.is_file() {
            bundled_uv
        } else {
            uv_path()
        };
        let mut prepare_runtime = child_command(&uv);
        prepare_runtime.env("UV_PYTHON_INSTALL_DIR", self.root.join("python"));
        let python = self.python(runtime);
        if !python.is_file() {
            prepare_runtime.args(["venv", "--python", "3.12"]);
            if cfg!(windows) {
                prepare_runtime.arg("--managed-python");
            }
            run_uv(prepare_runtime.arg(self.root.join(runtime)))?;
        }
        run_uv(
            child_command(&uv)
                .env("UV_PYTHON_INSTALL_DIR", self.root.join("python"))
                .args(["pip", "install", "--python"])
                .arg(&python)
                .arg("-r")
                .arg(self.script.with_file_name(requirements)),
        )?;

        let mut child = worker_command(&python, &self.root.join("models"))
            .arg(&self.script)
            .arg(prepare)
            .arg(self.root.join("models"))
            .stdout(Stdio::piped())
            .spawn()
            .map_err(speech_error)?;
        let mut failure = None;
        for line in BufReader::new(child.stdout.take().expect("piped stdout")).lines() {
            match line {
                Ok(line) => {
                    let Ok(event) = serde_json::from_str::<Value>(&line) else {
                        continue;
                    };
                    if let Some(error) = event["error"].as_str() {
                        failure = Some(error.to_owned());
                    }
                    if let Some(stage) = event["stage"].as_str() {
                        if stage != "ready" {
                            let percent =
                                event["percent"].as_u64().map(|value| value.min(100) as u8);
                            report(stage, percent);
                        }
                    }
                }
                Err(error) => {
                    failure = Some(error.to_string());
                    break;
                }
            }
        }
        let status = child.wait().map_err(speech_error)?;
        if let Some(error) = failure {
            return Err(speech_error(error));
        }
        if !status.success() {
            return Err("Загрузка голосовых моделей завершилась ошибкой.".into());
        }
        std::fs::write(self.root.join(marker), b"").map_err(speech_error)?;
        report("ready", None);
        Ok(())
    }

    pub fn transcribe(&self, bytes: Vec<u8>) -> Result<String, String> {
        if bytes.len() < 3244 || bytes.len() > 970_000 || !bytes.starts_with(b"RIFF") {
            return Err("Запись должна содержать от 0,1 до 30 секунд звука.".into());
        }
        let samples = native_speech::wav_samples(&bytes)?;
        let mut recognition = self.recognition.lock().map_err(speech_error)?;
        if let Some(model) = recognition.as_ref() {
            return native_speech::recognize(model, &samples);
        }
        let model = self.load_recognizer()?;
        let text = native_speech::recognize(&model, &samples)?;
        *recognition = Some(model);
        Ok(text)
    }

    pub fn warm_recognition(&self) -> Result<(), String> {
        let mut recognition = self.recognition.lock().map_err(speech_error)?;
        if recognition.is_none() {
            let model = self.load_recognizer()?;
            native_speech::recognize(&model, &vec![0.0; crate::microphone::WAV_RATE as usize])?;
            *recognition = Some(model);
        }
        Ok(())
    }

    fn load_recognizer(&self) -> Result<sherpa_onnx::OfflineRecognizer, String> {
        if !self.gigaam_ready() {
            return Err("Сначала установите GigaAM в настройках звука.".into());
        }
        native_speech::load_gigaam(&self.root.join(native_speech::GIGAAM))
    }

    fn kokoro_audio(&self, text: Option<&str>) -> Result<Vec<u8>, String> {
        let mut kokoro = self.kokoro.lock().map_err(speech_error)?;
        if let Some(tts) = kokoro.as_ref() {
            return text.map_or_else(
                || Ok(Vec::new()),
                |text| native_speech::kokoro_audio(tts, text),
            );
        }
        if !self.kokoro_ready() {
            return Err("Сначала установите Kokoro в настройках звука.".into());
        }
        let tts = native_speech::load_kokoro(&self.root.join(native_speech::KOKORO))?;
        let audio = native_speech::kokoro_audio(&tts, text.unwrap_or("Hello!"))?;
        *kokoro = Some(tts);
        Ok(audio)
    }

    pub fn warm_voice(&self, voice: Voice) -> Result<(), String> {
        if let Voice::Zonos3Mini(profile, _) = voice {
            return self.zonos_request(profile, zonos::Server::warm);
        }
        if voice == Voice::Kokoro {
            return self.kokoro_audio(None).map(drop);
        }
        self.voice_request(voice, json!({"operation":"warm_voice"}))
            .map(drop)
    }

    pub fn prepare_turn(&self, profile: ProfileId, size: QwenSize) {
        // Only refresh a running, idle model. A cold start is already
        // handled when entering live mode. Never queue behind a real reply.
        let Ok(mut slot) = self.qwen_ru.try_lock() else {
            return;
        };
        let Some(worker) = slot.as_mut() else { return };
        if worker.compact != (size == QwenSize::Base06) {
            return;
        }
        let payload = json!({"operation":"warm_voice", "engine":size.engine(),
                             "speaker":profile.key(), "live":true});
        if worker.exchange(&payload, None).is_err() {
            *slot = None;
        }
    }

    pub fn synthesize(&self, text: &str, voice: Voice, opening: bool) -> Result<Vec<u8>, String> {
        let text = text.trim();
        if text.is_empty() || text.chars().count() > 4000 {
            return Err("Проверьте текст для озвучивания.".into());
        }
        if voice == Voice::Kokoro {
            return self.kokoro_audio(Some(text));
        }
        if let Voice::Zonos3Mini(profile, rvc) = voice {
            let text = self.accent_zonos(text)?;
            let mut samples = Vec::new();
            self.stream_zonos(profile, rvc, &text, |pcm| {
                samples.extend(pcm.chunks_exact(2).map(|p| i16::from_le_bytes([p[0], p[1]])));
                true
            }, |_| {})?;
            return Ok(crate::microphone::pcm_wave_at(&samples, zonos::PCM_RATE));
        }
        let encoded = self.voice_request(
            voice,
            json!({"operation":"synthesize", "text":text, "opening":opening}),
        )?;
        STANDARD.decode(encoded).map_err(speech_error)
    }

    pub fn stream_voice(
        &self,
        voice: Voice,
        text: &str,
        opening: bool,
        mut send: impl FnMut(Vec<u8>) -> bool,
    ) -> Result<(), String> {
        self.stream_voice_report(voice, text, opening, true, true, &mut send, |_| {})
    }

    pub fn stream_voice_report(
        &self,
        voice: Voice,
        text: &str,
        opening: bool,
        zonos_stress: bool,
        xvibe_stress: bool,
        mut send: impl FnMut(Vec<u8>) -> bool,
        report: impl FnMut(&str),
    ) -> Result<(), String> {
        let text = text.trim();
        if text.is_empty() || text.chars().count() > 4000 {
            return Err("Проверьте текст для озвучивания.".into());
        }
        if let Voice::Zonos3Mini(profile, rvc) = voice {
            let text = if zonos_stress {
                self.accent_zonos(text)?
            } else {
                text.to_owned()
            };
            return self.stream_zonos(profile, rvc, &text, send, report);
        }
        if let Voice::OpenVoice {
            profile,
            source,
            intonation,
        } = voice
        {
            self.check_openvoice(profile)?;
            self.release_other_voices(voice);
            return self
                .exchange(
                    &self.silero,
                    &self.python("silero-runtime"),
                    json!({"operation":"stream_silero", "engine":"openvoice",
                           "text":text, "speaker":profile.key(), "source":source,
                           "intonation":intonation}),
                    Some(&mut send),
                )
                .map(drop);
        }
        if let Voice::Silero {
            speaker,
            version,
            intonation,
            tuning,
            maximum,
            smooth,
        } = voice
            && (speaker.is_rvc() || maximum)
        {
            if !self.silero_ready(version) {
                return Err("Сначала установите Silero в настройках звука.".into());
            }
            if speaker.is_rvc() && !self.rvc_ready() {
                return Err("Сначала установите Silero и RVC в настройках звука.".into());
            }
            self.release_other_voices(voice);
            return self
                .exchange(
                    &self.silero,
                    &self.python("silero-runtime"),
                    json!({"operation":"stream_silero", "text":text, "speaker":speaker,
                       "opening":opening,"outputRate":voice.output_rate(),"smooth":smooth,
                       "engine":version.engine(), "intonation":intonation, "tuning":tuning}),
                    Some(&mut send),
                )
                .map(drop);
        }
        let (worker, runtime, operation, speaker) = match voice {
            Voice::QwenRu(profile, size) if self.qwen_ru_ready(size) => (
                &self.qwen_ru,
                "qwen-ru-runtime",
                "stream_recording",
                json!(profile.key()),
            ),
            Voice::XVibePocketTts { speaker } if self.xvibe_ready() => (
                &self.xvibe,
                "xvibe-pocket-tts-runtime",
                "stream_xvibe",
                json!(speaker.key()),
            ),
            Voice::XVibePocketTts { .. } => {
                return Err("Сначала установите xVibePocketTTS в настройках звука.".into());
            }
            _ => return Err("Проверьте установку Qwen RU и образец голоса.".into()),
        };
        self.release_other_voices(voice);
        let mut payload = json!({"operation":operation, "text":text, "speaker":speaker});
        if matches!(voice, Voice::XVibePocketTts { .. }) {
            payload["stress"] = json!(xvibe_stress);
        }
        if let Voice::QwenRu(_, size) = voice {
            payload["engine"] = json!(size.engine());
        }
        self.exchange(worker, &self.python(runtime), payload, Some(&mut send))
            .map(drop)
    }

    fn stream_zonos(
        &self,
        profile: ProfileId,
        rvc: Option<(SileroVoice, RvcTuning)>,
        mut text: &str,
        mut send: impl FnMut(Vec<u8>) -> bool,
        mut report: impl FnMut(&str),
    ) -> Result<(), String> {
        let Some((speaker, tuning)) = rvc else {
            if let Ok(mut worker) = self.zonos_rvc.try_lock() {
                worker.take();
            }
            return self.zonos_request(profile, |server, reference| {
                server.stream_report(text, reference, send, report)
            });
        };
        if !self.rvc_ready() {
            return Err("Сначала установите RVC в настройках звука.".into());
        }

        // Use the same phrase boundaries as the native stream. RVC needs
        // the complete phrase to analyze pauses and filter the source audio.
        while !text.is_empty() {
            let end = crate::sentences::speech_chunk_end(text, 360);
            let fragment = text[..end].trim();
            report(fragment);
            let mut pcm = Vec::new();
            self.zonos_request(profile, |server, reference| {
                server.stream(fragment, reference, |block| {
                    pcm.extend(block);
                    true
                })
            })?;
            let mut active = true;
            self.exchange(
                &self.zonos_rvc,
                &self.python("silero-runtime"),
                json!({"operation":"convert_rvc", "speaker":speaker, "tuning":tuning,
                       "text":fragment, "pcm":STANDARD.encode(pcm)}),
                Some(&mut |block| {
                    active = send(block);
                    active
                }),
            )?;
            if !active {
                break;
            }
            text = text[end..].trim_start();
        }
        Ok(())
    }

    fn release_other_voices(&self, voice: Voice) {
        // Keep enough memory for the active Russian model. English Kokoro can
        // still play between Russian clips.
        if matches!(voice, Voice::QwenRu(..) | Voice::Zonos3Mini(..)) {
            for idle in [
                &self.piper,
                &self.tiny_voca_ru,
                &self.xvibe,
                &self.kokoro_ru,
                &self.silero,
                &self.synthesis,
            ] {
                if let Ok(mut worker) = idle.try_lock() {
                    worker.take();
                }
            }
        }
        if !matches!(voice, Voice::Kokoro | Voice::QwenRu(..))
            && let Ok(mut worker) = self.qwen_ru.try_lock()
        {
            worker.take();
        }
        if !matches!(voice, Voice::Kokoro | Voice::Zonos3Mini(..))
            && let Ok(mut worker) = self.zonos.try_lock()
        {
            worker.take();
        }
        if !matches!(voice, Voice::Kokoro | Voice::Zonos3Mini(..))
            && let Ok(mut worker) = self.zonos_rvc.try_lock()
        {
            worker.take();
        }
        if !matches!(voice, Voice::Kokoro | Voice::Zonos3Mini(..))
            && let Ok(mut worker) = self.zonos_accent.try_lock()
        {
            worker.take();
        }
    }

    fn voice_request(&self, voice: Voice, mut payload: Value) -> Result<String, String> {
        self.release_other_voices(voice);
        match voice {
            Voice::Vosk { speaker } => {
                if speaker > 4 {
                    return Err("Проверьте выбранный голос Vosk TTS.".into());
                }
                payload["speaker"] = json!(speaker);
                if !self.vosk_ready() {
                    return Err("Сначала установите Vosk TTS в настройках звука.".into());
                }
                self.request(&self.synthesis, &self.python("runtime"), payload)
            }
            Voice::OpenVoice {
                profile,
                source,
                intonation,
            } => {
                self.check_openvoice(profile)?;
                payload["engine"] = json!("openvoice");
                payload["speaker"] = json!(profile.key());
                payload["source"] = json!(source);
                payload["intonation"] = json!(intonation);
                self.request(&self.silero, &self.python("silero-runtime"), payload)
            }
            Voice::Silero {
                speaker,
                version,
                intonation,
                tuning,
                smooth,
                ..
            } => {
                if !self.silero_ready(version) {
                    return Err("Сначала установите Silero в настройках звука.".into());
                }
                if speaker.is_rvc() && !self.rvc_ready() {
                    return Err("Сначала установите голоса RVC в настройках звука.".into());
                }
                payload["engine"] = json!(version.engine());
                payload["intonation"] = json!(intonation);
                payload["smooth"] = json!(smooth);
                payload["tuning"] = json!(tuning);
                payload["outputRate"] = json!(voice.output_rate());
                payload["speaker"] = json!(speaker);
                self.request(&self.silero, &self.python("silero-runtime"), payload)
            }
            Voice::KokoroRu { speaker } => {
                if !self.kokoro_ru_ready() {
                    return Err("Сначала установите Kokoro RU в настройках звука.".into());
                }
                payload["engine"] = json!("kokoro-ru");
                payload["speaker"] = json!(speaker);
                self.request(&self.kokoro_ru, &self.python("kokoro-ru-runtime"), payload)
            }
            Voice::QwenRu(profile, size) => {
                if !self.qwen_ru_ready(size) {
                    return Err("Проверьте установку Qwen RU и образец голоса.".into());
                }
                payload["engine"] = json!(size.engine());
                payload["speaker"] = json!(profile.key());
                self.request(&self.qwen_ru, &self.python("qwen-ru-runtime"), payload)
            }
            Voice::Zonos3Mini(..) => unreachable!("ZONOS uses the native transport"),
            Voice::Kokoro => unreachable!("Kokoro uses native inference"),
            Voice::Piper => {
                if !self.piper_ready() {
                    return Err("Сначала установите Piper TTS в настройках звука.".into());
                }
                payload["engine"] = json!("piper");
                self.request(&self.piper, &self.python("piper-runtime"), payload)
            }
            Voice::TinyVocaRu { speaker } => {
                if !self.tiny_voca_ru_ready() {
                    return Err("Сначала установите tiny-voca-ru в настройках звука.".into());
                }
                payload["engine"] = json!("tiny-voca-ru");
                payload["speaker"] = json!(speaker);
                self.request(
                    &self.tiny_voca_ru,
                    &self.python("tiny-voca-ru-runtime"),
                    payload,
                )
            }
            Voice::XVibePocketTts { speaker } => {
                if !self.xvibe_ready() {
                    return Err("Сначала установите xVibePocketTTS в настройках звука.".into());
                }
                payload["engine"] = json!("xvibe-pocket-tts");
                payload["speaker"] = json!(speaker.key());
                self.request(
                    &self.xvibe,
                    &self.python("xvibe-pocket-tts-runtime"),
                    payload,
                )
            }
        }
    }

    fn python(&self, runtime: &str) -> PathBuf {
        let executable = if cfg!(windows) {
            "Scripts/python.exe"
        } else {
            "bin/python"
        };
        self.root.join(runtime).join(executable)
    }

    fn request(
        &self,
        worker: &Mutex<Option<Worker>>,
        python: &Path,
        payload: Value,
    ) -> Result<String, String> {
        self.exchange(worker, python, payload, None)
    }

    fn exchange(
        &self,
        worker: &Mutex<Option<Worker>>,
        python: &Path,
        payload: Value,
        send: Option<&mut dyn FnMut(Vec<u8>) -> bool>,
    ) -> Result<String, String> {
        let mut worker = worker.lock().map_err(speech_error)?;
        // Release all model and allocator state before switching Qwen sizes.
        // Selection and exchange share the lock, so a warmup cannot race a reply.
        let compact = payload["engine"] == QwenSize::Base06.engine();
        if worker
            .as_ref()
            .is_some_and(|active| active.compact != compact)
        {
            worker.take();
        }
        let process = match worker.as_mut() {
            Some(process) => process,
            None => worker.insert(Worker::spawn(
                python,
                &self.script,
                &self.root.join("models"),
                compact,
            )?),
        };
        match process.exchange(&payload, send) {
            Ok(WorkerReply::Complete(response)) => response,
            Ok(WorkerReply::Cancelled) => {
                *worker = None;
                Ok(String::new())
            }
            Err(error) => {
                *worker = None;
                Err(speech_error(error))
            }
        }
    }
}

struct Worker {
    compact: bool,
    child: Child,
    output: BufReader<ChildStdout>,
}

enum WorkerReply {
    Complete(Result<String, String>),
    Cancelled,
}

impl Worker {
    fn spawn(python: &Path, script: &Path, models: &Path, compact: bool) -> Result<Self, String> {
        let mut child = worker_command(python, models)
            .arg(script)
            .arg("serve")
            .arg(models)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .map_err(speech_error)?;
        let output = BufReader::new(child.stdout.take().expect("piped stdout"));
        Ok(Self {
            child,
            output,
            compact,
        })
    }

    fn exchange(
        &mut self,
        payload: &Value,
        mut send: Option<&mut dyn FnMut(Vec<u8>) -> bool>,
    ) -> Result<WorkerReply, std::io::Error> {
        let input = self.child.stdin.as_mut().expect("piped stdin");
        writeln!(input, "{payload}")?;
        input.flush()?;
        let mut line = String::new();
        loop {
            line.clear();
            if self.output.read_line(&mut line)? == 0 {
                return Err(std::io::Error::other(
                    "Голосовой движок завершился. Попробуйте ещё раз.",
                ));
            }
            let response: Value = serde_json::from_str(&line)?;
            if let Some(data) = response["pcm"].as_str() {
                let callback = send
                    .as_mut()
                    .ok_or_else(|| std::io::Error::other("Неожиданный аудиопоток."))?;
                let pcm = STANDARD.decode(data).map_err(std::io::Error::other)?;
                if pcm.is_empty() || pcm.len() % 2 != 0 {
                    return Err(std::io::Error::other("Повреждённый блок звука."));
                }
                let keep_playing = callback(pcm);
                if !keep_playing && payload["operation"] == "stream_xvibe" {
                    // Pocket TTS 3.0.2 keeps decoding on background threads
                    // after the iterator closes. Recycle this worker on stop.
                    let _ = self.child.kill();
                    return Ok(WorkerReply::Cancelled);
                }
                writeln!(input, "{}", if keep_playing { "continue" } else { "stop" })?;
                input.flush()?;
                continue;
            }
            if let Some(error) = response["error"].as_str() {
                return Ok(WorkerReply::Complete(Err(speech_error(error))));
            }
            return Ok(WorkerReply::Complete(
                response["result"]
                    .as_str()
                    .map(str::to_owned)
                    .ok_or_else(|| "Голосовой движок вернул неизвестный ответ.".into()),
            ));
        }
    }
}

impl Drop for Worker {
    fn drop(&mut self) {
        // EOF lets Python release MLX and multiprocessing resources on exit.
        drop(self.child.stdin.take());
        for _ in 0..50 {
            match self.child.try_wait() {
                Ok(Some(_)) => return,
                Ok(None) => std::thread::sleep(std::time::Duration::from_millis(10)),
                Err(_) => break,
            }
        }
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn speech_error(error: impl std::fmt::Display) -> String {
    format!("Голосовой движок: {error}")
}

fn uv_path() -> PathBuf {
    let name = if cfg!(windows) { "uv.exe" } else { "uv" };
    let inherited = std::env::var_os("PATH").unwrap_or_default();
    let mut directories = std::env::split_paths(&inherited).collect::<Vec<_>>();
    directories.extend(["/opt/homebrew/bin", "/usr/local/bin"].map(PathBuf::from));
    if let Some(home) = std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" }) {
        directories.push(PathBuf::from(home).join(".local/bin"));
    }
    directories
        .into_iter()
        .map(|directory| directory.join(name))
        .find(|path| path.is_file())
        .unwrap_or_else(|| PathBuf::from(name))
}

fn worker_command(python: &Path, models: &Path) -> Command {
    let mut command = child_command(python);
    let cached_runtime = ["qwen-ru-runtime", "xvibe-pocket-tts-runtime"]
        .map(|name| models.with_file_name(name))
        .into_iter()
        .find(|runtime| python.starts_with(runtime));
    if let Some(runtime) = cached_runtime {
        // Cache imported modules outside the signed application bundle.
        // Installation primes this directory for subsequent launches.
        command.env("PYTHONPYCACHEPREFIX", runtime.join("bytecode"));
    } else {
        command.arg("-B");
    }
    command.arg("-u");
    command
}

fn child_command(executable: &Path) -> Command {
    let mut command = Command::new(executable);
    command.env("PYTHONUTF8", "1");
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;

        const CREATE_NO_WINDOW: u32 = 0x08000000;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    command
}

fn run_uv(command: &mut Command) -> Result<(), String> {
    let output = command.output().map_err(|error| {
        if error.kind() == std::io::ErrorKind::NotFound {
            if cfg!(windows) {
                "Установщик Python не найден. Переустановите «Эфир» из файла setup.exe.".to_owned()
            } else {
                "Для установки голосовых моделей нужен uv. На macOS его можно установить командой brew install uv.".to_owned()
            }
        } else {
            speech_error(error)
        }
    })?;
    if output.status.success() {
        return Ok(());
    }
    let stderr = String::from_utf8_lossy(&output.stderr);
    let excerpt = stderr
        .lines()
        .rev()
        .take(6)
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect::<Vec<_>>()
        .join("\n");
    Err(format!(
        "Не удалось подготовить Python для голосовых моделей.\n{excerpt}"
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[ignore = "installs and tests RUAccent on the configured speech root"]
    fn zonos_contextual_stress() {
        let root = PathBuf::from(std::env::var_os("EFIR_TEST_SPEECH_ROOT").unwrap());
        let script = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("speech/engine.py");
        let speech = Speech::new(root, script);
        let start = std::time::Instant::now();
        let castle = speech
            .accent_zonos("Мы увидели старый замок на холме.")
            .unwrap();
        eprintln!("RUAccent setup and first request: {:?}", start.elapsed());
        let start = std::time::Instant::now();
        let lock = speech.accent_zonos("Я открыл замок ключом.").unwrap();
        eprintln!("RUAccent warm request: {:?}", start.elapsed());
        assert!(castle.contains("за\u{301}мок"), "{castle}");
        assert!(lock.contains("замо\u{301}к"), "{lock}");
        assert!(
            speech
                .accent_zonos("Здесь стоял з+амок.")
                .unwrap()
                .contains("за\u{301}мок")
        );
        let voice = Voice::Zonos3Mini(ProfileId::Eugene, None);
        let audio = speech
            .synthesize("Мы увидели старый замок на холме.", voice, true)
            .unwrap();
        assert!(audio.len() > 44_100);
        let mut reported = Vec::new();
        speech
            .stream_voice_report(
                voice,
                "Мы увидели старый замок на холме.",
                true,
                true,
                true,
                |_| true,
                |fragment| reported.push(fragment.to_owned()),
            )
            .unwrap();
        assert_eq!(reported, [castle]);
        let mut plain = Vec::new();
        speech
            .stream_voice_report(
                voice,
                "Мы увидели старый замок на холме.",
                true,
                false,
                true,
                |_| true,
                |fragment| plain.push(fragment.to_owned()),
            )
            .unwrap();
        assert_eq!(plain, ["Мы увидели старый замок на холме."]);
    }

    #[test]
    #[ignore = "uses installed GigaAM and Kokoro, and ZONOS on Apple Silicon, under EFIR_TEST_SPEECH_ROOT"]
    #[cfg(unix)]
    fn native_speech_works_without_python() {
        let installed = PathBuf::from(std::env::var_os("EFIR_TEST_SPEECH_ROOT").unwrap());
        let isolated = tempfile::tempdir().unwrap();
        let root = isolated.path();
        std::fs::create_dir(root.join("models")).unwrap();
        for model in [native_speech::GIGAAM, native_speech::KOKORO] {
            std::os::unix::fs::symlink(installed.join(model), root.join(model)).unwrap();
        }
        let script = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("speech/engine.py");
        let speech = Speech::new(root.to_owned(), script);
        assert!(speech.gigaam_ready() && speech.kokoro_ready());
        assert!(!speech.vosk_ready());
        speech.warm_recognition().unwrap();
        assert_eq!(
            speech
                .transcribe(crate::microphone::pcm_wave(&[0; 16_000]))
                .unwrap(),
            "",
        );
        speech.warm_voice(Voice::Kokoro).unwrap();
        let audio = speech
            .synthesize("Hello! We ran 2 tests of eSpeak.", Voice::Kokoro, true)
            .unwrap();
        let mut samples = hound::WavReader::new(std::io::Cursor::new(audio)).unwrap();
        assert_eq!(samples.spec().sample_rate, 22_050);
        assert!(samples.len() > 22_050);
        assert!(
            samples
                .samples::<i16>()
                .any(|sample| sample.unwrap().unsigned_abs() > 100)
        );
        if ZONOS_SUPPORTED {
            let model = "models/zonos3-mini";
            std::os::unix::fs::symlink(installed.join(model), root.join(model)).unwrap();
            std::fs::write(root.join("ready-zonos3-mini-v1"), b"").unwrap();
            let mut server = zonos::Server::spawn(
                &zonos::binary(&speech.script),
                &root.join("models/zonos3-mini"),
            )
            .unwrap();
            let reference = speech.zonos_reference(ProfileId::Eugene);
            let mut audio = Vec::new();
            server
                .stream(
                    "Привет! Всё нормально, на связи. А у тебя как?",
                    &reference,
                    |pcm| {
                        audio.extend(pcm);
                        true
                    },
                )
                .unwrap();
            assert!(audio.len() > 44_100 && audio.iter().any(|&byte| byte != 0));
        }
    }

    #[test]
    #[ignore = "downloads the native GigaAM and Kokoro models into a temporary directory"]
    fn install_native_speech_without_python() {
        let root = tempfile::tempdir().unwrap();
        let speech = Speech::new(
            root.path().to_owned(),
            root.path().join("missing-engine.py"),
        );
        let progress = |report: Progress| {
            if report.percent.is_none_or(|value| value % 10 == 0) {
                eprintln!("{} {:?}", report.stage, report.percent);
            }
        };
        speech.setup_gigaam(progress).unwrap();
        speech.setup_kokoro(progress).unwrap();
        assert!(speech.gigaam_ready() && speech.kokoro_ready());
        assert!(!speech.vosk_ready());
        let audio = speech
            .synthesize("Everything is fine.", Voice::Kokoro, true)
            .unwrap();
        assert!(audio.len() > 44_100);
    }

    #[test]
    #[ignore = "installs and streams xVibePocketTTS under EFIR_TEST_SPEECH_ROOT"]
    fn install_and_stream_xvibe() {
        let root = PathBuf::from(std::env::var_os("EFIR_TEST_SPEECH_ROOT").unwrap());
        let script = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("speech/engine.py");
        let speech = Speech::new(root, script);
        speech
            .setup_xvibe(|event| eprintln!("{} {:?}", event.stage, event.percent))
            .unwrap();
        assert!(speech.xvibe_ready());
        let voice = Voice::XVibePocketTts {
            speaker: XVibeVoice::MaleDeep,
        };
        speech.warm_voice(voice).unwrap();
        let text = "Скажи, пожалуйста, встретимся в 7 утра у ворот старого замка?";
        let mut blocks = 0;
        speech
            .stream_voice(voice, text, true, |_| {
                blocks += 1;
                false
            })
            .unwrap();
        assert_eq!(blocks, 1);
        assert!(speech.xvibe.lock().unwrap().is_none());
        let mut samples = 0;
        speech
            .stream_voice(voice, text, true, |block| {
                blocks += 1;
                samples += block.len() / 2;
                true
            })
            .unwrap();
        assert!(blocks > 2);
        assert!(samples > 22_050);

        let recording = Voice::XVibePocketTts {
            speaker: XVibeVoice::Profile(ProfileId::Xenia),
        };
        speech.warm_voice(recording).unwrap();
        let mut samples = 0;
        speech
            .stream_voice(recording, text, true, |block| {
                samples += block.len() / 2;
                true
            })
            .unwrap();
        assert!(samples > 22_050);
    }

    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    #[test]
    #[ignore = "installs and runs ZONOS3-Mini under EFIR_TEST_SPEECH_ROOT"]
    fn install_and_synthesize_zonos3_mini() {
        let root = PathBuf::from(std::env::var_os("EFIR_TEST_SPEECH_ROOT").unwrap());
        let script = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("speech/engine.py");
        let installed = Speech::new(root.clone(), script.clone());
        installed.setup_zonos(|_| {}).unwrap();

        let isolated = tempfile::tempdir().unwrap();
        let gguf = isolated.path().join("models/zonos3-mini/gguf");
        std::fs::create_dir_all(&gguf).unwrap();
        for file in ["backbone-ptq.gguf", "zac-keep2.gguf", "spk-encoder.gguf"] {
            if file == "spk-encoder.gguf" && std::env::var_os("EFIR_TEST_ZONOS_DOWNLOAD").is_some()
            {
                continue;
            }
            std::os::unix::fs::symlink(
                root.join("models/zonos3-mini/gguf").join(file),
                gguf.join(file),
            )
            .unwrap();
        }
        let custom = ProfileId::Custom(uuid::Uuid::new_v4());
        let profile = isolated.path().join("profiles").join(custom.key());
        std::fs::create_dir_all(&profile).unwrap();
        std::fs::copy(
            script.with_file_name("presets").join("xenia.wav"),
            profile.join("recording.wav"),
        )
        .unwrap();
        let speech = Speech::new(isolated.path().to_owned(), script);
        speech
            .setup_zonos(|event| eprintln!("{} {:?}", event.stage, event.percent))
            .unwrap();
        assert!(speech.zonos_ready());
        assert!(!isolated.path().join("zonos3-mini-runtime").exists());
        for profile in [ProfileId::Eugene, custom] {
            let voice = Voice::Zonos3Mini(profile, None);
            assert!(voice.streams());
            speech.warm_voice(voice).unwrap();
            let text = "Слушай, хорошо. Встретимся 12 мая в 19:30?";
            let mut blocks = 0;
            speech
                .stream_voice(voice, text, true, |_| {
                    blocks += 1;
                    false
                })
                .unwrap();
            assert_eq!(blocks, 1);
            assert!(speech.zonos.lock().unwrap().is_some());
            let mut samples = 0;
            speech
                .stream_voice(voice, text, true, |pcm| {
                    blocks += 1;
                    samples += pcm.len() / 2;
                    true
                })
                .unwrap();
            assert!(blocks > 2);
            assert!(samples > 22_050);
            let audio = speech
                .synthesize("Встретимся 12 мая в 19:30?", voice, true)
                .unwrap();
            assert_eq!(&audio[..4], b"RIFF");
            assert_eq!(&audio[24..28], &22_050_u32.to_le_bytes());
            assert!(audio.len() > 4410 && audio[44..].iter().any(|&byte| byte != 0));
        }
    }

    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    #[test]
    #[ignore = "uses installed Zonos and RVC under EFIR_TEST_SPEECH_ROOT"]
    fn zonos_rvc_converts_synthesized_audio() {
        let root = PathBuf::from(std::env::var_os("EFIR_TEST_SPEECH_ROOT").unwrap());
        let script = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("speech/engine.py");
        let speech = Speech::new(root, script);
        let text = "Привет! Сегодня хорошая погода.";
        let plain = Voice::Zonos3Mini(ProfileId::Eugene, None);
        let converted = Voice::Zonos3Mini(
            ProfileId::Eugene,
            Some((SileroVoice::Klyukvin, RvcTuning::default())),
        );
        let capture = |voice| {
            let start = std::time::Instant::now();
            let mut first = None;
            let mut audio = Vec::new();
            speech
                .stream_voice_report(
                    voice, text, true, false, false,
                    |block| {
                        first.get_or_insert_with(|| start.elapsed());
                        audio.extend(block);
                        true
                    },
                    |_| {},
                )
                .unwrap();
            eprintln!(
                "{} bytes, first {:?}, total {:?}",
                audio.len(),
                first,
                start.elapsed(),
            );
            assert!(audio.len() >= 2 * voice.output_rate() as usize);
            assert!(audio.chunks_exact(2).any(|s| {
                i16::from_le_bytes([s[0], s[1]]).unsigned_abs() > 100
            }));
            audio
        };
        speech.warm_voice(plain).unwrap();
        assert_ne!(capture(plain), capture(converted));
        capture(converted);
    }

    #[test]
    #[ignore = "installs and runs both tiny-voca-ru voices under EFIR_TEST_SPEECH_ROOT"]
    fn install_and_synthesize_tiny_voca_ru() {
        let root = PathBuf::from(std::env::var_os("EFIR_TEST_SPEECH_ROOT").unwrap());
        let script = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("speech/engine.py");
        let speech = Speech::new(root, script);
        speech
            .setup_tiny_voca_ru(|event| eprintln!("{} {:?}", event.stage, event.percent))
            .unwrap();
        assert!(speech.tiny_voca_ru_ready());
        let [female, male] = [TinyVocaRuVoice::Female, TinyVocaRuVoice::Male].map(|speaker| {
            let voice = Voice::TinyVocaRu { speaker };
            speech.warm_voice(voice).unwrap();
            let audio = speech
                .synthesize("Встретимся 12 мая в 19:30?", voice, true)
                .unwrap();
            assert_eq!(&audio[..4], b"RIFF");
            assert_eq!(&audio[24..28], &22050_u32.to_le_bytes());
            assert!(audio.len() > 4410 && audio[44..].iter().any(|&byte| byte != 0));
            audio
        });
        assert_ne!(female, male);
    }

    #[test]
    #[ignore = "installs and runs Piper under EFIR_TEST_SPEECH_ROOT"]
    fn install_and_synthesize_piper() {
        let root = PathBuf::from(std::env::var_os("EFIR_TEST_SPEECH_ROOT").unwrap());
        let script = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("speech/engine.py");
        let speech = Speech::new(root, script);
        speech
            .setup_piper(|event| eprintln!("{} {:?}", event.stage, event.percent))
            .unwrap();
        assert!(speech.piper_ready());
        speech.warm_voice(Voice::Piper).unwrap();
        let audio = speech
            .synthesize("У нас сегодня 2 встречи.", Voice::Piper, true)
            .unwrap();
        assert_eq!(&audio[..4], b"RIFF");
        assert_eq!(&audio[24..28], &22050_u32.to_le_bytes());
        assert!(audio.len() > 4410 && audio[44..].iter().any(|&byte| byte != 0));
    }

    #[cfg(target_os = "macos")]
    #[test]
    #[ignore = "installs and streams three RVC voices with both Silero versions"]
    fn stream_silero_rvc() {
        let root = std::env::var_os("EFIR_TEST_SPEECH_ROOT").unwrap();
        let script = std::env::var_os("EFIR_TEST_SPEECH_SCRIPT").unwrap();
        let speech = Speech::new(root.into(), script.into());
        for version in [SileroVersion::V56, SileroVersion::V4] {
            speech
                .setup_rvc(version, |event| eprintln!("{}", event.stage))
                .unwrap();
            assert!(speech.rvc_ready());
            for speaker in [
                SileroVoice::Chonishvili,
                SileroVoice::Klyukvin,
                SileroVoice::Burunov,
            ] {
                let voice = Voice::Silero {
                    speaker,
                    version,
                    intonation: Intonation::Conversational,
                    tuning: Some(RvcTuning::LIVELY),
                    maximum: true,
                    smooth: false,
                };
                assert!(voice.streams());
                speech.warm_voice(voice).unwrap();
                let start = std::time::Instant::now();
                let mut blocks = 0;
                let mut bytes = 0;
                speech
                    .stream_voice(
                        voice,
                        "Мы приехали не летом, а ‹осенью›.",
                        true,
                        |pcm| {
                            if blocks == 0 {
                                eprintln!(
                                    "{version:?} {} first PCM {:?}",
                                    json!(speaker),
                                    start.elapsed()
                                );
                                assert!(pcm.iter().any(|&v| v != 0));
                            }
                            bytes += pcm.len();
                            blocks += 1;
                            true
                        },
                    )
                    .unwrap();
                assert!(blocks > 1 && bytes > 44100);
            }
        }
    }

    #[cfg(target_os = "macos")]
    #[test]
    #[ignore = "installs and runs both Russian Silero versions on macOS"]
    fn switch_silero_versions() {
        let root = std::env::var_os("EFIR_TEST_SPEECH_ROOT").unwrap();
        let script = std::env::var_os("EFIR_TEST_SPEECH_SCRIPT").unwrap();
        let speech = Speech::new(root.into(), script.into());
        for version in [SileroVersion::V4, SileroVersion::V56, SileroVersion::V4] {
            speech.setup_silero(version, |_| {}).unwrap();
            assert!(speech.silero_ready(version));
            let voice = Voice::Silero {
                speaker: SileroVoice::Eugene,
                version,
                intonation: Intonation::Conversational,
                tuning: None,
                maximum: false,
                smooth: false,
            };
            speech.warm_voice(voice).unwrap();
            let wav = speech
                .synthesize("Слышишь, как ‹тихо›?", voice, true)
                .unwrap();
            assert_eq!(&wav[..4], b"RIFF");
            assert!(wav.len() > 4410 && wav[44..].iter().any(|&byte| byte != 0));
        }
    }

    #[cfg(target_os = "macos")]
    #[test]
    #[ignore = "requires the local host recording and installs Silero + OpenVoice"]
    fn stream_silero_host() {
        let root = std::env::var_os("EFIR_TEST_SPEECH_ROOT").unwrap();
        let script = std::env::var_os("EFIR_TEST_SPEECH_SCRIPT").unwrap();
        let speech = Speech::new(root.into(), script.into());
        speech
            .setup_openvoice(|event| eprintln!("{}", event.stage))
            .unwrap();
        assert!(speech.openvoice_ready());
        speech.warm_voice(Voice::HOST).unwrap();
        let text = "Доброе утро! Слышишь, как поют птицы? Пойдём сегодня гулять?";
        let mut blocks = 0;
        speech
            .stream_voice(Voice::HOST, text, true, |_| {
                blocks += 1;
                false
            })
            .unwrap();
        assert_eq!(blocks, 1);
        let mut pcm = vec![];
        let mut first = None;
        let start = std::time::Instant::now();
        speech
            .stream_voice(Voice::HOST, text, true, |block| {
                first.get_or_insert_with(|| start.elapsed());
                pcm.extend(block);
                true
            })
            .unwrap();
        eprintln!(
            "First PCM {:?}, complete {:?}",
            first.unwrap(),
            start.elapsed()
        );
        assert!(pcm.len() > 3 * 44100 && pcm.iter().any(|&b| b != 0));
        let wav = speech.synthesize(text, Voice::HOST, true).unwrap();
        assert_eq!(wav.len(), pcm.len() + 44);

        let eugene = Voice::OpenVoice {
            profile: ProfileId::Recording,
            source: OpenVoiceSource::Eugene,
            intonation: Intonation::Natural,
        };
        speech.warm_voice(eugene).unwrap();
        let mut converted = Vec::new();
        speech
            .stream_voice(eugene, text, true, |block| {
                converted.extend(block);
                true
            })
            .unwrap();
        assert!(converted.len() > 3 * 44100 && converted.iter().any(|&b| b != 0));
        assert!(converted != pcm);
        let wav = speech.synthesize(text, eugene, true).unwrap();
        assert_eq!(&wav[..4], b"RIFF");
        assert_eq!(&wav[24..28], &eugene.output_rate().to_le_bytes());
        assert!(wav.len() > 3 * 44100 && wav[44..].iter().any(|&b| b != 0));
    }

    #[test]
    fn local_voices_require_all_assets() {
        let root = tempfile::tempdir().unwrap();
        let sources = json!([
            {"folder":"", "files":{"weights":[3, "hash"]}},
            {"folder":"accent", "files":{"dictionary":[4, "hash"]}}
        ]);
        let model = root.path();
        std::fs::write(model.join("weights"), b"abc").unwrap();
        assert!(!Speech::assets_ready(model, &sources));
        std::fs::create_dir(model.join("accent")).unwrap();
        let dictionary = model.join("accent/dictionary");
        std::fs::write(&dictionary, b"abc").unwrap();
        assert!(!Speech::assets_ready(model, &sources));
        std::fs::write(&dictionary, b"abcd").unwrap();
        assert!(Speech::assets_ready(model, &sources));
    }

    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    #[test]
    #[ignore = "requires a local recording and transcript under EFIR_TEST_SPEECH_ROOT/profiles"]
    fn synthesize_recording_profile() {
        let root = PathBuf::from(std::env::var_os("EFIR_TEST_SPEECH_ROOT").unwrap());
        let script = std::env::var_os("EFIR_TEST_SPEECH_SCRIPT")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("speech/engine.py"));
        let speech = Speech::new(root, script);
        assert!(speech.profiles_dir().join("recording.wav").is_file());
        speech
            .setup_qwen_ru(|event| eprintln!("{} {:?}", event.stage, event.percent))
            .unwrap();
        assert!(speech.qwen_ru_ready(QwenSize::Ru17));
        speech
            .warm_voice(Voice::QwenRu(ProfileId::Recording, QwenSize::Ru17))
            .unwrap();
        let text = "Как тихо! Слышишь, как шумит река?";
        let audio = speech
            .synthesize(
                text,
                Voice::QwenRu(ProfileId::Recording, QwenSize::Ru17),
                true,
            )
            .unwrap();
        assert_eq!(&audio[..4], b"RIFF");
        assert_eq!(&audio[24..28], &22050_u32.to_le_bytes());
        assert!(audio.len() > 22050 && audio[44..].iter().any(|&byte| byte != 0));
        let replay = speech
            .synthesize(
                text,
                Voice::QwenRu(ProfileId::Recording, QwenSize::Ru17),
                true,
            )
            .unwrap();
        assert!(audio == replay, "sampling changed on replay");

        let paragraph = "Знаешь, я сегодня рано проснулся. За окном ещё было тихо, и только во дворе пели птицы. Я открыл окно и вдруг понял, как давно не слышал эту тишину.";
        let mut blocks = 0;
        speech
            .stream_voice(
                Voice::QwenRu(ProfileId::Recording, QwenSize::Ru17),
                paragraph,
                true,
                |_| {
                    blocks += 1;
                    false
                },
            )
            .unwrap();
        assert_eq!(blocks, 1, "manual stop did not release the generator");
        let start = std::time::Instant::now();
        let mut first = None;
        let mut pcm = Vec::new();
        speech
            .stream_voice(
                Voice::QwenRu(ProfileId::Recording, QwenSize::Ru17),
                paragraph,
                true,
                |block| {
                    first.get_or_insert_with(|| start.elapsed());
                    pcm.extend(block);
                    true
                },
            )
            .unwrap();
        let elapsed = start.elapsed();
        eprintln!(
            "First PCM {:?}, complete {:?}, {} bytes",
            first.unwrap(),
            elapsed,
            pcm.len()
        );
        assert!(first.unwrap() < elapsed);
        assert!(pcm.len() > 5 * 44100 && pcm.iter().any(|&byte| byte != 0));
    }

    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    #[test]
    #[ignore = "installs and runs Kokoro RU under EFIR_TEST_SPEECH_ROOT"]
    fn install_and_synthesize_kokoro_ru() {
        let root = PathBuf::from(std::env::var_os("EFIR_TEST_SPEECH_ROOT").unwrap());
        let script = std::env::var_os("EFIR_TEST_SPEECH_SCRIPT")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("speech/engine.py"));
        let speech = Speech::new(root, script);
        speech
            .setup_kokoro_ru(|event| eprintln!("{} {:?}", event.stage, event.percent))
            .unwrap();
        let voice = Voice::KokoroRu {
            speaker: KokoroRuVoice::Sveta,
        };
        speech.warm_voice(voice).unwrap();
        let audio = speech
            .synthesize("У нас сегодня 2 встречи.", voice, true)
            .unwrap();
        assert_eq!(&audio[..4], b"RIFF");
        assert_eq!(&audio[24..28], &22050_u32.to_le_bytes());
        assert!(audio.len() > 4410 && audio[44..].iter().any(|&byte| byte != 0));
    }
}
