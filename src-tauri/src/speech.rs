use base64::{engine::general_purpose::STANDARD, Engine};
use fs2::FileExt;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::sync::Mutex;
use tauri::ipc::Channel;

use crate::settings::SileroVoice;

const SILERO_MODEL: &str = "models/silero/v5_6_ru.pt";

#[derive(Deserialize)]
#[serde(tag = "engine", rename_all = "lowercase")]
pub enum Voice {
    Vosk { speaker: u8 },
    Silero { speaker: SileroVoice },
}

#[derive(Clone, Serialize)]
pub struct Progress {
    stage: String,
    percent: Option<u8>,
}

pub struct Speech {
    root: PathBuf,
    script: PathBuf,
    recognition: Mutex<Option<Worker>>,
    synthesis: Mutex<Option<Worker>>,
    silero: Mutex<Option<Worker>>,
}

impl Speech {
    pub fn new(root: PathBuf, script: PathBuf) -> Self {
        Self {
            root,
            script,
            recognition: Mutex::new(None),
            synthesis: Mutex::new(None),
            silero: Mutex::new(None),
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

    pub fn silero_ready(&self) -> bool {
        cfg!(target_os = "macos")
            && self.root.join("ready-silero-v1").is_file()
            && self.python("silero-runtime").is_file()
            && self.root.join(SILERO_MODEL).is_file()
    }

    pub fn setup(&self, progress: Channel<Progress>) -> Result<(), String> {
        self.install(
            progress,
            || self.ready(),
            "runtime",
            "requirements.txt",
            "prepare",
            "ready-v2",
        )
    }

    pub fn setup_silero(&self, progress: Channel<Progress>) -> Result<(), String> {
        if !cfg!(target_os = "macos") {
            return Err("Silero доступен в версии для macOS.".into());
        }
        self.install(
            progress,
            || self.silero_ready(),
            "silero-runtime",
            "requirements-silero.txt",
            "prepare-silero",
            "ready-silero-v1",
        )
    }

    fn install(
        &self,
        progress: Channel<Progress>,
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
            let _ = progress.send(Progress {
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

        let mut child = child_command(&python)
            .args(["-B", "-u"])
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

    pub fn synthesize(&self, text: &str, voice: Voice) -> Result<Vec<u8>, String> {
        let text = text.trim();
        if text.is_empty() || text.chars().count() > 4000 {
            return Err("Проверьте текст для озвучивания.".into());
        }
        let encoded = self.voice_request(voice, json!({"operation":"synthesize", "text":text}))?;
        STANDARD.decode(encoded).map_err(speech_error)
    }

    fn voice_request(&self, voice: Voice, mut payload: Value) -> Result<String, String> {
        match voice {
            Voice::Vosk { speaker } => {
                if speaker > 4 {
                    return Err("Проверьте выбранный голос Vosk TTS.".into());
                }
                payload["speaker"] = json!(speaker);
                self.base_request(&self.synthesis, payload)
            }
            Voice::Silero { speaker } => {
                if !self.silero_ready() {
                    return Err("Сначала установите Silero в настройках звука.".into());
                }
                payload["engine"] = json!("silero");
                payload["speaker"] = json!(speaker);
                self.request(&self.silero, &self.python("silero-runtime"), payload)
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
        let mut worker = worker.lock().map_err(speech_error)?;
        let process = match worker.as_mut() {
            Some(process) => process,
            None => worker.insert(Worker::spawn(
                python,
                &self.script,
                &self.root.join("models"),
            )?),
        };
        match process.exchange(&payload) {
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
    input: ChildStdin,
    output: BufReader<ChildStdout>,
}

impl Worker {
    fn spawn(python: &Path, script: &Path, models: &Path) -> Result<Self, String> {
        let mut child = child_command(python)
            .args(["-B", "-u"])
            .arg(script)
            .arg("serve")
            .arg(models)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .map_err(speech_error)?;
        let input = child.stdin.take().expect("piped stdin");
        let output = BufReader::new(child.stdout.take().expect("piped stdout"));
        Ok(Self {
            child,
            input,
            output,
        })
    }

    fn exchange(&mut self, payload: &Value) -> Result<Result<String, String>, std::io::Error> {
        writeln!(self.input, "{payload}")?;
        self.input.flush()?;
        let mut line = String::new();
        if self.output.read_line(&mut line)? == 0 {
            return Err(std::io::Error::other(
                "Голосовой движок завершился. Попробуйте ещё раз.",
            ));
        }
        let response: Value = serde_json::from_str(&line)?;
        if let Some(error) = response["error"].as_str() {
            return Ok(Err(speech_error(error)));
        }
        Ok(response["result"]
            .as_str()
            .map(str::to_owned)
            .ok_or_else(|| "Голосовой движок вернул неизвестный ответ.".into()))
    }
}

impl Drop for Worker {
    fn drop(&mut self) {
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
