use std::path::{Path, PathBuf};
use std::sync::{LazyLock, Mutex};

use fs2::FileExt;
use serde_json::Value;

use crate::{model_download, native_speech, zonos};

const REFERENCE: &[u8] = include_bytes!("../speech/narrator.wav");
const ZONOS_MODEL: &str = "models/zonos3-mini";
const ZONOS_READY: &str = "ready-zonos3-mini-v1";

static ASSETS: LazyLock<Value> = LazyLock::new(|| {
    serde_json::from_str(include_str!("../speech/models.json"))
        .expect("valid speech model manifest")
});

pub enum Progress {
    Downloading(u8),
    Checking,
}

pub struct Speech {
    root: PathBuf,
    recognition: Mutex<Option<sherpa_onnx::OfflineRecognizer>>,
    zonos: Mutex<Option<zonos::Server>>,
}

impl Speech {
    pub fn new(root: PathBuf) -> Self {
        Self {
            root,
            recognition: Mutex::new(None),
            zonos: Mutex::new(None),
        }
    }

    pub fn gigaam_ready(&self) -> bool {
        Self::assets_ready(&self.root.join(native_speech::GIGAAM), &ASSETS["gigaam"])
    }

    pub fn zonos_ready(&self) -> bool {
        zonos::binary().is_file()
            && self.root.join(ZONOS_READY).is_file()
            && Self::assets_ready(&self.root.join(ZONOS_MODEL), &ASSETS["zonos3-mini"])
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

    pub fn setup_zonos(&self, progress: impl Fn(Progress)) -> Result<(), String> {
        if self.zonos_ready() {
            return Ok(());
        }
        let executable = zonos::binary();
        if !executable.is_file() {
            return Err("Не найден нативный движок ZONOS3-Mini. Переустановите «Эфир».".into());
        }
        let _lock = self.setup_lock()?;
        if self.zonos_ready() {
            return Ok(());
        }
        let model = self.root.join(ZONOS_MODEL);
        model_download::hugging_face(&model, &ASSETS["zonos3-mini"], |percent| {
            progress(Progress::Downloading(percent));
        })
        .map_err(|error| format!("ZONOS3-Mini: {error}"))?;
        progress(Progress::Checking);
        let mut server = zonos::Server::spawn(&executable, &model)?;
        server.warm(REFERENCE)?;
        std::fs::write(self.root.join(ZONOS_READY), b"").map_err(speech_error)?;
        *self.zonos.lock().map_err(speech_error)? = Some(server);
        Ok(())
    }

    pub fn setup_gigaam(&self, progress: impl Fn(Progress)) -> Result<(), String> {
        let _lock = self.setup_lock()?;
        if self.gigaam_ready() {
            return Ok(());
        }
        model_download::hugging_face(
            &self.root.join(native_speech::GIGAAM),
            &ASSETS["gigaam"],
            |percent| {
                progress(Progress::Downloading(percent));
            },
        )?;
        progress(Progress::Checking);
        self.warm_recognition()?;
        Ok(())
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
            return Err("Сначала установите GigaAM.".into());
        }
        native_speech::load_gigaam(&self.root.join(native_speech::GIGAAM))
    }

    fn zonos_request<T>(
        &self,
        request: impl FnOnce(&mut zonos::Server) -> Result<T, String>,
    ) -> Result<T, String> {
        if !self.zonos_ready() {
            return Err("Сначала установите ZONOS3-Mini.".into());
        }
        let mut worker = self.zonos.lock().map_err(speech_error)?;
        if worker.as_mut().is_some_and(|active| !active.running()) {
            worker.take();
        }
        let server = match worker.as_mut() {
            Some(server) => server,
            None => worker.insert(zonos::Server::spawn(
                &zonos::binary(),
                &self.root.join(ZONOS_MODEL),
            )?),
        };
        request(server)
    }

    pub fn warm_voice(&self) -> Result<(), String> {
        self.zonos_request(|server| server.warm(REFERENCE))
    }

    pub fn stream_voice(
        &self,
        text: &str,
        send: impl FnMut(Vec<u8>) -> bool,
    ) -> Result<(), String> {
        self.zonos_request(|server| server.stream(text, REFERENCE, send))
    }
}

fn speech_error(error: impl std::fmt::Display) -> String {
    format!("Голосовой движок: {error}")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::microphone::{WAV_RATE, pcm_wave, resample};

    #[test]
    #[ignore = "requires the native ZONOS3-Mini server and installed models"]
    fn fixed_narrator_synthesizes_and_gigaam_recognizes() {
        let root = std::env::var_os("EFIR_TEST_SPEECH_ROOT").expect("set EFIR_TEST_SPEECH_ROOT");
        let speech = Speech::new(root.into());
        let mut pcm = Vec::new();
        speech
            .stream_voice(
                "Доброе утро! Сегодня мы поговорим о погоде.",
                |block| {
                    pcm.extend(block);
                    true
                },
            )
            .unwrap();
        assert!(pcm.len() > zonos::PCM_RATE as usize * 2);
        let samples: Vec<_> = pcm
            .as_chunks::<2>()
            .0
            .iter()
            .map(|&sample| f32::from(i16::from_le_bytes(sample)) / 32768.0)
            .collect();
        let frames = samples.len() * WAV_RATE as usize / zonos::PCM_RATE as usize;
        let text = speech
            .transcribe(pcm_wave(&resample(&samples, frames)))
            .unwrap();
        assert!(text.to_lowercase().contains("доброе утро"), "{text}");
    }
}
