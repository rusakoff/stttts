use crate::profiles::ProfileId;
use base64::{Engine, engine::general_purpose::STANDARD};
use fs2::FileExt;
use serde_json::{Value, json};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdout, Command, Stdio};
use std::sync::Mutex;

use crate::settings::{
    Intonation, KokoroRuVoice, QWEN_SUPPORTED, QwenVoice, SileroVersion, SileroVoice,
};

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

const KOKORO_MODEL: &str = "models/kokoro-multi-lang-v1_0";

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Voice {
    Vosk {
        speaker: u8,
    },
    Silero {
        speaker: SileroVoice,
        version: SileroVersion,
        intonation: Intonation,
    },
    Kokoro,
    KokoroRu {
        speaker: KokoroRuVoice,
    },
    Qwen {
        speaker: QwenVoice,
    },
    QwenRu(ProfileId),
}

impl Voice {
    pub const HOST: Self = Self::Silero {
        speaker: SileroVoice::Host,
        version: SileroVersion::V56,
        intonation: Intonation::Neutral,
    };

    pub fn streams(self) -> bool {
        matches!(self, Self::QwenRu(_) | Self::HOST)
    }
}

pub struct Progress {
    pub stage: String,
    pub percent: Option<u8>,
}

pub struct Speech {
    root: PathBuf,
    script: PathBuf,
    recognition: Mutex<Option<Worker>>,
    synthesis: Mutex<Option<Worker>>,
    silero: Mutex<Option<Worker>>,
    kokoro: Mutex<Option<Worker>>,
    kokoro_ru: Mutex<Option<Worker>>,
    qwen: Mutex<Option<Worker>>,
    qwen_ru: Mutex<Option<Worker>>,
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
            kokoro_ru: Mutex::new(None),
            qwen: Mutex::new(None),
            qwen_ru: Mutex::new(None),
        }
    }

    pub fn ready(&self) -> bool {
        self.root.join("ready-v2").is_file()
            && self.python("runtime").is_file()
            && self.root.join("models/gigaam/model.int8.onnx").is_file()
            && self.root.join("models/gigaam/tokens.txt").is_file()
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

    pub fn openvoice_ready(&self) -> bool {
        self.silero_ready(SileroVersion::V56)
            && self.root.join("ready-openvoice-v1").is_file()
            && self.profiles_dir().join("recording.wav").is_file()
            && Self::assets_ready(
                &self.root.join("models/openvoice"),
                &serde_json::from_str::<Value>(include_str!("../speech/models.json"))
                    .expect("valid speech model manifest")["openvoice"],
            )
    }

    pub fn kokoro_ready(&self) -> bool {
        let model = self.root.join(KOKORO_MODEL);
        self.root.join("ready-kokoro-v1").is_file()
            && self.python("kokoro-runtime").is_file()
            && [
                "model.onnx",
                "voices.bin",
                "tokens.txt",
                "lexicon-us-en.txt",
                "espeak-ng-data/en_dict",
                "espeak-ng-data/phontab",
                "espeak-ng-data/phondata",
                "espeak-ng-data/phonindex",
            ]
            .iter()
            .all(|file| model.join(file).is_file())
    }

    fn model_ready(&self, name: &str) -> bool {
        let model = self.root.join("models").join(name);
        if !self.root.join(format!("ready-{name}-v1")).is_file()
            || !self.python(&format!("{name}-runtime")).is_file()
        {
            return false;
        }
        let manifest: Value = serde_json::from_str(include_str!("../speech/models.json"))
            .expect("valid speech model manifest");
        Self::assets_ready(&model, &manifest[name])
            && (!matches!(name, "kokoro-ru" | "qwen-ru")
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
        self.model_ready("kokoro-ru")
    }

    pub fn qwen_ready(&self) -> bool {
        QWEN_SUPPORTED && self.model_ready("qwen")
    }

    pub fn profiles_dir(&self) -> PathBuf {
        self.root.join("profiles")
    }

    pub fn qwen_ru_ready(&self) -> bool {
        QWEN_SUPPORTED && self.model_ready("qwen-ru")
    }

    pub fn setup_qwen_ru(&self, progress: impl Fn(Progress)) -> Result<(), String> {
        if !QWEN_SUPPORTED {
            return Err("Для Qwen RU нужен Mac с Apple Silicon.".into());
        }
        self.install(
            progress,
            || self.qwen_ru_ready(),
            "qwen-ru-runtime",
            "requirements-qwen-ru.txt",
            "prepare-qwen-ru",
            "ready-qwen-ru-v1",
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

    pub fn setup_qwen(&self, progress: impl Fn(Progress)) -> Result<(), String> {
        if !QWEN_SUPPORTED {
            return Err("Для Qwen3-TTS нужен Mac с Apple Silicon.".into());
        }
        self.install(
            progress,
            || self.qwen_ready(),
            "qwen-runtime",
            "requirements-qwen.txt",
            "prepare-qwen",
            "ready-qwen-v1",
        )
    }

    pub fn setup(&self, progress: impl Fn(Progress)) -> Result<(), String> {
        self.install(
            progress,
            || self.ready(),
            "runtime",
            "requirements.txt",
            "prepare",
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

    pub fn setup_openvoice(&self, progress: impl Fn(Progress)) -> Result<(), String> {
        if !self.profiles_dir().join("recording.wav").is_file() {
            return Err("Не найден образец голоса «Ведущий».".into());
        }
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
        self.install(
            progress,
            || self.kokoro_ready(),
            "kokoro-runtime",
            "requirements-kokoro.txt",
            "prepare-kokoro",
            "ready-kokoro-v1",
        )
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
        std::fs::create_dir_all(&self.root).map_err(speech_error)?;
        let lock = std::fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(self.root.join("setup.lock"))
            .map_err(speech_error)?;
        lock.try_lock_exclusive()
            .map_err(|_| "Установка голосовых моделей уже запущена в другом окне.".to_owned())?;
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
        let mut file = tempfile::NamedTempFile::new().map_err(speech_error)?;
        file.write_all(&bytes).map_err(speech_error)?;
        let path = file.into_temp_path();
        self.base_request(
            &self.recognition,
            json!({"operation":"transcribe", "path":&*path}),
        )
    }

    pub fn warm_recognition(&self) -> Result<(), String> {
        self.base_request(&self.recognition, json!({"operation":"warm_recognition"}))
            .map(drop)
    }

    pub fn warm_voice(&self, voice: Voice) -> Result<(), String> {
        self.voice_request(voice, json!({"operation":"warm_voice"}))
            .map(drop)
    }

    pub fn prepare_turn(&self, profile: ProfileId) {
        // Only refresh a running, idle model. A cold start is already
        // handled when entering live mode. Never queue behind a real reply.
        let Ok(mut slot) = self.qwen_ru.try_lock() else {
            return;
        };
        let Some(worker) = slot.as_mut() else { return };
        let payload = json!({"operation":"warm_voice", "engine":"qwen-ru",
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
        mut send: impl FnMut(Vec<u8>) -> bool,
    ) -> Result<(), String> {
        if text.trim().is_empty() || text.chars().count() > 4000 {
            return Err("Проверьте текст для озвучивания.".into());
        }
        let (worker, runtime, speaker) = match voice {
            Voice::HOST if self.openvoice_ready() => {
                (&self.silero, "silero-runtime", "host".to_owned())
            }
            Voice::HOST => return Err("Проверьте установку OpenVoice и запись «Ведущего».".into()),
            Voice::QwenRu(profile) if self.qwen_ru_ready() => {
                (&self.qwen_ru, "qwen-ru-runtime", profile.key())
            }
            _ => return Err("Проверьте установку Qwen RU и образец голоса.".into()),
        };
        self.release_other_voices(voice);
        self.exchange(
            worker,
            &self.python(runtime),
            json!({"operation":"stream_recording", "text":text, "speaker":speaker}),
            Some(&mut send),
        )
        .map(drop)
    }

    fn release_other_voices(&self, voice: Voice) {
        // Avoid keeping the 1.7B model and RUAccent resident alongside other
        // Russian voices. English Kokoro can still play between Russian clips.
        if matches!(voice, Voice::QwenRu(_)) {
            for idle in [&self.kokoro_ru, &self.qwen, &self.silero, &self.synthesis] {
                if let Ok(mut worker) = idle.try_lock() {
                    worker.take();
                }
            }
        } else if voice != Voice::Kokoro {
            if let Ok(mut worker) = self.qwen_ru.try_lock() {
                worker.take();
            }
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
                self.base_request(&self.synthesis, payload)
            }
            Voice::HOST if !self.openvoice_ready() => {
                return Err("Проверьте установку OpenVoice и запись «Ведущего».".into());
            }
            Voice::Silero {
                speaker,
                version,
                intonation,
            } => {
                if !self.silero_ready(version) {
                    return Err("Сначала установите Silero в настройках звука.".into());
                }
                payload["engine"] = json!(version.engine());
                payload["intonation"] = json!(intonation);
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
            Voice::QwenRu(profile) => {
                if !self.qwen_ru_ready() {
                    return Err("Проверьте установку Qwen RU и образец голоса.".into());
                }
                payload["engine"] = json!("qwen-ru");
                payload["speaker"] = json!(profile.key());
                self.request(&self.qwen_ru, &self.python("qwen-ru-runtime"), payload)
            }
            Voice::Qwen { speaker } => {
                if !self.qwen_ready() {
                    return Err("Сначала установите Qwen3-TTS в настройках звука.".into());
                }
                payload["engine"] = json!("qwen");
                payload["speaker"] = json!(speaker);
                self.request(&self.qwen, &self.python("qwen-runtime"), payload)
            }
            Voice::Kokoro => {
                if !self.kokoro_ready() {
                    return Err("Сначала установите Kokoro в настройках звука.".into());
                }
                payload["engine"] = json!("kokoro");
                self.request(&self.kokoro, &self.python("kokoro-runtime"), payload)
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

    fn base_request(
        &self,
        worker: &Mutex<Option<Worker>>,
        payload: Value,
    ) -> Result<String, String> {
        if !self.ready() {
            return Err("Сначала установите голосовые модели в настройках.".into());
        }
        self.request(worker, &self.python("runtime"), payload)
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
        let process = match worker.as_mut() {
            Some(process) => process,
            None => worker.insert(Worker::spawn(
                python,
                &self.script,
                &self.root.join("models"),
            )?),
        };
        match process.exchange(&payload, send) {
            Ok(response) => response,
            Err(error) => {
                *worker = None;
                Err(speech_error(error))
            }
        }
    }
}

struct Worker {
    child: Child,
    output: BufReader<ChildStdout>,
}

impl Worker {
    fn spawn(python: &Path, script: &Path, models: &Path) -> Result<Self, String> {
        let mut child = worker_command(python, models)
            .arg(script)
            .arg("serve")
            .arg(models)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .map_err(speech_error)?;
        let output = BufReader::new(child.stdout.take().expect("piped stdout"));
        Ok(Self { child, output })
    }

    fn exchange(
        &mut self,
        payload: &Value,
        mut send: Option<&mut dyn FnMut(Vec<u8>) -> bool>,
    ) -> Result<Result<String, String>, std::io::Error> {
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
                writeln!(input, "{}", if callback(pcm) { "continue" } else { "stop" })?;
                input.flush()?;
                continue;
            }
            if let Some(error) = response["error"].as_str() {
                return Ok(Err(speech_error(error)));
            }
            return Ok(response["result"]
                .as_str()
                .map(str::to_owned)
                .ok_or_else(|| "Голосовой движок вернул неизвестный ответ.".into()));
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
    let runtime = models.with_file_name("qwen-ru-runtime");
    if python.starts_with(&runtime) {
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
            .stream_voice(Voice::HOST, text, |_| {
                blocks += 1;
                false
            })
            .unwrap();
        assert_eq!(blocks, 1);
        let mut pcm = vec![];
        let mut first = None;
        let start = std::time::Instant::now();
        speech
            .stream_voice(Voice::HOST, text, |block| {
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
        assert!(speech.qwen_ru_ready());
        speech
            .warm_voice(Voice::QwenRu(ProfileId::Recording))
            .unwrap();
        let text = "Как тихо! Слышишь, как шумит река?";
        let audio = speech
            .synthesize(text, Voice::QwenRu(ProfileId::Recording), true)
            .unwrap();
        assert_eq!(&audio[..4], b"RIFF");
        assert_eq!(&audio[24..28], &22050_u32.to_le_bytes());
        assert!(audio.len() > 22050 && audio[44..].iter().any(|&byte| byte != 0));
        let replay = speech
            .synthesize(text, Voice::QwenRu(ProfileId::Recording), true)
            .unwrap();
        assert!(audio == replay, "sampling changed on replay");

        let paragraph = "Знаешь, я сегодня рано проснулся. За окном ещё было тихо, и только во дворе пели птицы. Я открыл окно и вдруг понял, как давно не слышал эту тишину.";
        let mut blocks = 0;
        speech
            .stream_voice(Voice::QwenRu(ProfileId::Recording), paragraph, |_| {
                blocks += 1;
                false
            })
            .unwrap();
        assert_eq!(blocks, 1, "manual stop did not release the generator");
        let start = std::time::Instant::now();
        let mut first = None;
        let mut pcm = Vec::new();
        speech
            .stream_voice(Voice::QwenRu(ProfileId::Recording), paragraph, |block| {
                first.get_or_insert_with(|| start.elapsed());
                pcm.extend(block);
                true
            })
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
    #[ignore = "installs and runs both models under EFIR_TEST_SPEECH_ROOT on Apple Silicon"]
    fn install_and_synthesize_local_voices() {
        let root = PathBuf::from(std::env::var_os("EFIR_TEST_SPEECH_ROOT").unwrap());
        let script = std::env::var_os("EFIR_TEST_SPEECH_SCRIPT")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("speech/engine.py"));
        for voice in [
            Voice::KokoroRu {
                speaker: KokoroRuVoice::Sveta,
            },
            Voice::Qwen {
                speaker: QwenVoice::Vivian,
            },
        ] {
            let speech = Speech::new(root.clone(), script.clone());
            let report = |event: Progress| eprintln!("{} {:?}", event.stage, event.percent);
            if matches!(voice, Voice::Qwen { .. }) {
                speech.setup_qwen(report).unwrap();
            } else {
                speech.setup_kokoro_ru(report).unwrap();
            }
            speech.warm_voice(voice).unwrap();
            let audio = speech
                .synthesize("У нас сегодня 2 встречи.", voice, true)
                .unwrap();
            assert_eq!(&audio[..4], b"RIFF");
            assert_eq!(&audio[24..28], &22050_u32.to_le_bytes());
            assert!(audio.len() > 4410 && audio[44..].iter().any(|&byte| byte != 0));
        }
    }
}
