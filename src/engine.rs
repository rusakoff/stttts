use std::io;
use std::path::PathBuf;
use std::sync::{Arc, OnceLock, mpsc};
use std::time::Duration;

use rune::Waker;
use tokio::runtime::Handle;
use tokio::task::JoinHandle;
use uuid::Uuid;

use crate::credentials::{KeySource, Store};
use crate::go::{self, Message};
use crate::live_voice::PauseHint;
use crate::microphone::{LiveMicEvent, Microphone};
use crate::speech::{Progress, Speech};
#[cfg(target_os = "macos")]
use crate::voice_io::VoiceIo;

pub type ResultOf<T> = Result<T, String>;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Install {
    GigaAm,
    Zonos3Mini,
}

pub enum Event {
    KeySource(KeySource),
    KeySaved(ResultOf<KeySource>),
    InstallProgress(Install, Progress),
    Installed(Install, ResultOf<()>),
    Delta(u32, String),
    Reply(u32, ResultOf<String>),
    Synthesized(u32, ResultOf<()>),
    Playing(u32, ResultOf<()>),
    Played(u32, u32),
    LiveStarted(u32, ResultOf<()>),
    LiveStopped(u32, ResultOf<()>),
    Recognizing(u32),
    EarlyTranscript(u32, PauseHint, String),
    InterruptTranscript(u32, u32, String),
    Transcript(u32, ResultOf<Transcript>),
    SpeechResumed(u32),
    SpeechStart(u32),
    #[cfg(target_os = "macos")]
    SystemEchoCancellation(u32, bool),
    LiveError(u32, String),
    RecordingStarted(ResultOf<()>),
    RecordingTick(u32),
    Recorded(ResultOf<String>),
}

#[derive(Clone)]
pub struct Events {
    sender: mpsc::Sender<Event>,
    wake: Arc<OnceLock<Waker>>,
}

impl Events {
    pub fn new() -> (Self, mpsc::Receiver<Event>) {
        let (sender, receiver) = mpsc::channel();
        (
            Self {
                sender,
                wake: Arc::new(OnceLock::new()),
            },
            receiver,
        )
    }

    pub fn bind(&self, wake: Waker) {
        let _ = self.wake.set(wake);
    }

    pub fn send(&self, event: Event) -> bool {
        if self.sender.send(event).is_err() {
            return false;
        }
        if let Some(wake) = self.wake.get() {
            wake();
        }
        true
    }
}

enum RecognitionJob {
    Preview(Vec<u8>, Option<PauseHint>),
    Final(Vec<u8>),
}

pub struct Transcript {
    pub text: String,
    pub pause: Option<PauseHint>,
}

#[derive(Default)]
struct TurnRecognition {
    preview: Option<(Vec<u8>, Transcript)>,
}

impl TurnRecognition {
    fn candidate(&self) -> Option<(&PauseHint, &str)> {
        let (_, transcript) = self.preview.as_ref()?;
        let pause = transcript.pause.as_ref()?;
        pause.ready().then_some((pause, transcript.text.as_str()))
    }

    fn run(
        &mut self,
        job: RecognitionJob,
        transcribe: impl FnOnce(Vec<u8>) -> ResultOf<String>,
    ) -> Option<ResultOf<Transcript>> {
        match job {
            RecognitionJob::Preview(wav, hint) => {
                self.preview = transcribe(wav.clone()).ok().map(|text| {
                    if let Some(hint) = &hint {
                        hint.recognized(&text);
                    }
                    (wav, Transcript { text, pause: hint })
                });
                None
            }
            RecognitionJob::Final(wav) => {
                if let Some((sample, text)) = self.preview.take() {
                    if sample == wav {
                        return Some(Ok(text));
                    }
                }
                Some(transcribe(wav).map(|text| Transcript { text, pause: None }))
            }
        }
    }
}

pub struct Engine {
    pub store: Store,
    pub instructions_path: PathBuf,
    pub speech: Speech,
    pub microphone: Microphone,
    http: reqwest::Client,
    #[cfg(target_os = "macos")]
    pub voice_io: VoiceIo,
}

impl Engine {
    pub fn new() -> Result<Self, Box<dyn std::error::Error>> {
        let config =
            dirs::config_dir().ok_or_else(|| io::Error::other("Каталог настроек недоступен."))?;
        let data = dirs::data_local_dir()
            .ok_or_else(|| io::Error::other("Каталог моделей недоступен."))?;
        let config = config.join("ru.local.efir");
        Ok(Self {
            instructions_path: config.join("model-instructions.json"),
            store: Store::new(config),
            speech: Speech::new(data.join("ru.local.efir/speech")),
            microphone: Microphone::default(),
            http: reqwest::Client::builder()
                .user_agent(concat!("efir-voice/", env!("CARGO_PKG_VERSION")))
                .redirect(reqwest::redirect::Policy::none())
                .connect_timeout(Duration::from_secs(12))
                .timeout(Duration::from_secs(120))
                .build()?,
            #[cfg(target_os = "macos")]
            voice_io: VoiceIo::default(),
        })
    }

    fn key(&self) -> ResultOf<String> {
        self.store
            .key()
            .0
            .ok_or_else(|| "Добавьте API-ключ OpenCode Go в окне «Инструкции и доступ».".into())
    }

    pub async fn preconnect(&self) {
        go::preconnect(&self.http).await;
    }

    pub fn reply(
        self: &Arc<Self>,
        runtime: &Handle,
        events: Events,
        id: u32,
        session: Uuid,
        system_prompt: String,
        messages: Vec<Message>,
    ) -> JoinHandle<()> {
        let engine = Arc::clone(self);
        // Resolve credentials off the UI thread, as Keychain may prompt the user.
        runtime.spawn(async move {
            let result = async {
                let key = engine.key()?;
                go::reply(
                    &engine.http,
                    &key,
                    session,
                    &system_prompt,
                    messages,
                    |content| {
                        events
                            .send(Event::Delta(id, content.to_owned()))
                            .then_some(())
                            .ok_or_else(|| "Окно закрыто.".to_owned())
                    },
                )
                .await
            }
            .await;
            events.send(Event::Reply(id, result));
        })
    }

    pub fn install(&self, kind: Install, events: &Events) -> ResultOf<()> {
        let progress = |progress| {
            events.send(Event::InstallProgress(kind, progress));
        };
        match kind {
            Install::GigaAm => self.speech.setup_gigaam(progress),
            Install::Zonos3Mini => self.speech.setup_zonos(progress),
        }
    }

    pub fn start_live(
        self: &Arc<Self>,
        id: u32,
        events: Events,
        quick: bool,
        mic_level: rune::Live<f32>,
    ) -> ResultOf<()> {
        self.key()?;
        if !self.speech.gigaam_ready() {
            return Err("Установите GigaAM, чтобы начать живой разговор.".into());
        }
        // Reserve room for four final recordings and at most one speculative job.
        let (audio, recordings) = mpsc::sync_channel(5);
        let preview_busy = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let busy = Arc::clone(&preview_busy);
        let capture_events = events.clone();
        let alive = Arc::new(std::sync::atomic::AtomicBool::new(true));
        let capture_alive = Arc::clone(&alive);
        let on_event = move |event| {
            use std::sync::atomic::Ordering;
            let event = match event {
                LiveMicEvent::Start => Event::SpeechStart(id),
                LiveMicEvent::Resumed => Event::SpeechResumed(id),
                LiveMicEvent::Level(level) => {
                    let previous = mic_level.get();
                    let response = if level > previous { 0.65 } else { 0.25 };
                    mic_level.set(previous + (level - previous) * response);
                    return;
                }
                LiveMicEvent::Preview {
                    wav,
                    pause,
                    playback,
                } => {
                    let pause = pause.filter(|_| quick);
                    if !busy.swap(true, Ordering::AcqRel)
                        && audio
                            .try_send((RecognitionJob::Preview(wav, pause), playback))
                            .is_err()
                    {
                        busy.store(false, Ordering::Release);
                    }
                    return;
                }
                LiveMicEvent::Audio(wav) => {
                    capture_events.send(Event::Recognizing(id));
                    if audio.try_send((RecognitionJob::Final(wav), None)).is_ok() {
                        return;
                    }
                    Event::Transcript(id, Err("Распознавание занято. Повторите реплику.".into()))
                }
                LiveMicEvent::Error(error) => Event::LiveError(id, error),
                LiveMicEvent::Closed => {
                    capture_alive.store(false, Ordering::Release);
                    return;
                }
                #[cfg(target_os = "macos")]
                LiveMicEvent::SystemEchoCancellation(enabled) => {
                    Event::SystemEchoCancellation(id, enabled)
                }
                #[cfg(target_os = "macos")]
                LiveMicEvent::AudioEnded { playback, clip } => Event::Played(playback, clip),
            };
            capture_events.send(event);
        };
        #[cfg(target_os = "macos")]
        self.voice_io.start(on_event)?;
        #[cfg(not(target_os = "macos"))]
        self.microphone.start_live(on_event)?;
        let engine = Arc::clone(self);
        let result = std::thread::Builder::new()
            .name("live-recognition".into())
            .spawn(move || {
                use std::sync::atomic::Ordering;
                let _ = engine.speech.warm_recognition();
                let mut turn = TurnRecognition::default();
                for (job, playback) in recordings {
                    if !alive.load(Ordering::Acquire) {
                        break;
                    }
                    let Some(text) = turn.run(job, |wav| engine.speech.transcribe(wav)) else {
                        preview_busy.store(false, Ordering::Release);
                        if alive.load(Ordering::Acquire)
                            && let (Some(playback), Some((_, transcript))) =
                                (playback, &turn.preview)
                        {
                            events.send(Event::InterruptTranscript(
                                id,
                                playback,
                                transcript.text.clone(),
                            ));
                        }
                        if alive.load(Ordering::Acquire)
                            && let Some((pause, text)) = turn.candidate()
                        {
                            events.send(Event::EarlyTranscript(id, pause.clone(), text.to_owned()));
                        }
                        continue;
                    };
                    if !alive.load(Ordering::Acquire) || !events.send(Event::Transcript(id, text)) {
                        break;
                    }
                }
            });
        if let Err(error) = result {
            let _ = self.stop_live();
            return Err(error.to_string());
        }
        Ok(())
    }

    pub fn stop_live(&self) -> ResultOf<()> {
        #[cfg(target_os = "macos")]
        {
            self.voice_io.stop()
        }
        #[cfg(not(target_os = "macos"))]
        {
            self.microphone.stop().map(drop)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_identical_audio_confirms_a_pending_request_even_if_text_matches() {
        for same in [true, false] {
            let mut turn = TurnRecognition::default();
            let hint = PauseHint::new();
            let transcribe = |_| Ok("Как дела?".to_owned());
            turn.run(
                RecognitionJob::Preview(vec![1], Some(hint.clone())),
                transcribe,
            );
            assert!(hint.ready());
            let final_audio = if same { vec![1] } else { vec![1, 2] };
            let result = turn
                .run(RecognitionJob::Final(final_audio), transcribe)
                .unwrap()
                .unwrap();
            assert_eq!(result.pause.is_some_and(|p| p.same_pause(&hint)), same);
        }
    }

    #[test]
    fn recognition_only_publishes_final_audio_and_retries_failed_previews() {
        let mut turn = TurnRecognition::default();
        for (sample, result, expected) in [
            (vec![1, 2], Ok("готово".to_owned()), "готово"),
            (vec![1, 3], Ok("устарело".to_owned()), "полностью"),
            (vec![1, 2], Err("сбой".to_owned()), "полностью"),
        ] {
            assert!(
                turn.run(RecognitionJob::Preview(sample, None), |_| result)
                    .is_none()
            );
            let text = turn.run(
                RecognitionJob::Final(vec![1, 2]),
                |_| Ok("полностью".into()),
            );
            assert_eq!(text.unwrap().unwrap().text, expected);
            assert!(turn.preview.is_none());
        }
    }
}
