#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod go;
mod live_voice;
mod microphone;
mod settings;
mod speech;
#[cfg(target_os = "macos")]
mod voice_io;

use futures_util::future::{AbortHandle, Abortable};
use serde::Serialize;
use settings::{KeySource, Settings, Store};
use speech::{Progress, Speech, Voice};
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::time::Duration;
use tauri::ipc::{Channel, Response};
use tauri::{Manager, State};

struct App {
    store: Store,
    speech: Arc<Speech>,
    http: reqwest::Client,
    microphone: Arc<microphone::Microphone>,
    replies: Mutex<HashMap<String, AbortHandle>>,
    #[cfg(target_os = "macos")]
    voice_io: Arc<voice_io::VoiceIo>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Configuration {
    settings: Settings,
    key_source: KeySource,
    speech_ready: bool,
    silero_supported: bool,
    silero_ready: bool,
    auto_setup_speech: bool,
    live_duplex: bool,
}

#[tauri::command]
fn configuration(app: State<'_, App>) -> Result<Configuration, String> {
    Ok(Configuration {
        settings: app.store.load()?,
        key_source: app.store.key().1,
        speech_ready: app.speech.ready(),
        silero_supported: cfg!(target_os = "macos"),
        silero_ready: app.speech.silero_ready(),
        auto_setup_speech: cfg!(windows),
        live_duplex: cfg!(target_os = "macos"),
    })
}

#[tauri::command]
fn save_settings(app: State<'_, App>, settings: Settings) -> Result<(), String> {
    app.store.save(settings)
}

#[tauri::command]
fn set_key(app: State<'_, App>, key: Option<String>) -> Result<KeySource, String> {
    app.store.set_key(key)?;
    Ok(app.store.key().1)
}

#[tauri::command]
async fn go_models(app: State<'_, App>) -> Result<Vec<go::Model>, String> {
    go::models(&app.http).await
}

#[tauri::command]
async fn check_go(app: State<'_, App>) -> Result<go::Usage, String> {
    let key = go_key(&app)?;
    go::check(&app.http, &key).await
}

#[tauri::command]
fn new_session() -> String {
    uuid::Uuid::new_v4().to_string()
}

#[tauri::command]
async fn send_message(
    app: State<'_, App>,
    session: uuid::Uuid,
    messages: Vec<go::Message>,
    deltas: Channel<String>,
    request_id: String,
) -> Result<String, String> {
    let (abort, registration) = AbortHandle::new_pair();
    app.replies
        .lock()
        .map_err(|error| error.to_string())?
        .insert(request_id.clone(), abort);
    let response = Abortable::new(
        async {
            let key = go_key(&app)?;
            let settings = app.store.load()?;
            go::reply(&app.http, &key, session, &settings, messages, |content| {
                deltas
                    .send(content.to_owned())
                    .map_err(|error| error.to_string())
            })
            .await
        },
        registration,
    )
    .await;
    app.replies
        .lock()
        .map_err(|error| error.to_string())?
        .remove(&request_id);
    response.map_err(|_| "Ответ прерван.".to_owned())?
}

#[tauri::command]
fn cancel_reply(app: State<'_, App>, request_id: String) {
    if let Ok(mut replies) = app.replies.lock() {
        if let Some(abort) = replies.remove(&request_id) {
            abort.abort();
        }
    }
}

#[derive(Clone, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum LiveEvent {
    SpeechStart,
    Recognizing,
    Transcript {
        text: String,
        error: Option<String>,
    },
    CaptureError {
        error: String,
    },
    #[cfg(target_os = "macos")]
    BargeIn {
        playback: u32,
    },
    #[cfg(target_os = "macos")]
    AudioEnded {
        playback: u32,
        clip: u32,
    },
}

#[tauri::command]
async fn start_live(app: State<'_, App>, events: Channel<LiveEvent>) -> Result<(), String> {
    go_key(&app)?;
    if !app.speech.ready() {
        return Err("Сначала установите голосовые модели в настройках.".into());
    }
    #[cfg(not(target_os = "macos"))]
    let microphone = Arc::clone(&app.microphone);
    #[cfg(target_os = "macos")]
    let voice_io = Arc::clone(&app.voice_io);
    let speech = Arc::clone(&app.speech);
    blocking(move || {
        use microphone::LiveMicEvent;

        let (audio, recordings) = mpsc::sync_channel(4);
        let capture_events = events.clone();
        let alive = Arc::new(AtomicBool::new(true));
        let capture_alive = Arc::clone(&alive);
        let on_event = move |event| match event {
            LiveMicEvent::Start => {
                let _ = capture_events.send(LiveEvent::SpeechStart);
            }
            LiveMicEvent::Audio(wav) => {
                let _ = capture_events.send(LiveEvent::Recognizing);
                if audio.try_send(wav).is_err() {
                    let _ = capture_events.send(LiveEvent::Transcript {
                        text: String::new(),
                        error: Some("Распознавание занято. Повторите реплику.".into()),
                    });
                }
            }
            LiveMicEvent::Error(error) => {
                let _ = capture_events.send(LiveEvent::CaptureError { error });
            }
            LiveMicEvent::Closed => capture_alive.store(false, Ordering::Release),
            #[cfg(target_os = "macos")]
            LiveMicEvent::BargeIn(playback) => {
                let _ = capture_events.send(LiveEvent::BargeIn { playback });
            }
            #[cfg(target_os = "macos")]
            LiveMicEvent::AudioEnded { playback, clip } => {
                let _ = capture_events.send(LiveEvent::AudioEnded { playback, clip });
            }
        };
        #[cfg(target_os = "macos")]
        voice_io.start(on_event)?;
        #[cfg(not(target_os = "macos"))]
        microphone.start_live(on_event)?;
        tauri::async_runtime::spawn_blocking(move || {
            let _ = speech.warm_recognition();
            for wav in recordings {
                if !alive.load(Ordering::Acquire) {
                    break;
                }
                let (text, error) = match speech.transcribe(wav) {
                    Ok(text) => (text, None),
                    Err(error) => (String::new(), Some(error)),
                };
                if !alive.load(Ordering::Acquire)
                    || events.send(LiveEvent::Transcript { text, error }).is_err()
                {
                    break;
                }
            }
        });
        Ok(())
    })
    .await
}

#[tauri::command]
async fn stop_live(app: State<'_, App>) -> Result<(), String> {
    #[cfg(target_os = "macos")]
    {
        let voice_io = Arc::clone(&app.voice_io);
        blocking(move || voice_io.stop()).await
    }
    #[cfg(not(target_os = "macos"))]
    {
        let microphone = Arc::clone(&app.microphone);
        blocking(move || microphone.stop().map(drop)).await
    }
}

#[tauri::command]
async fn queue_live_audio(
    app: State<'_, App>,
    request: tauri::ipc::Request<'_>,
) -> Result<bool, String> {
    #[cfg(target_os = "macos")]
    {
        let number = |name| {
            request
                .headers()
                .get(name)
                .and_then(|value| value.to_str().ok())
                .and_then(|value| value.parse::<u32>().ok())
                .filter(|value| *value != 0)
                .ok_or_else(|| "Отсутствует номер голосовой фразы.".to_owned())
        };
        let playback = number("x-efir-playback")?;
        let clip = number("x-efir-clip")?;
        let tauri::ipc::InvokeBody::Raw(wav) = request.body() else {
            return Err("Не удалось получить звуковую фразу.".into());
        };
        let voice_io = Arc::clone(&app.voice_io);
        let wav = wav.clone();
        blocking(move || voice_io.queue(playback, clip, wav)).await
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = (app, request);
        Ok(false)
    }
}

#[tauri::command]
fn stop_live_audio(app: State<'_, App>, playback: u32) -> Result<(), String> {
    #[cfg(target_os = "macos")]
    {
        app.voice_io.stop_audio(playback)
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = (app, playback);
        Ok(())
    }
}

#[tauri::command]
fn set_live_muted(app: State<'_, App>, muted: bool) -> Result<bool, String> {
    app.microphone.set_live_muted(muted)
}

fn go_key(app: &App) -> Result<String, String> {
    app.store
        .key()
        .0
        .ok_or_else(|| "Добавьте API-ключ OpenCode Go в настройках или в .env.".into())
}

#[tauri::command]
async fn setup_speech(app: State<'_, App>, progress: Channel<Progress>) -> Result<(), String> {
    let engine = Arc::clone(&app.speech);
    blocking(move || engine.setup(progress)).await
}

#[tauri::command]
async fn setup_silero(app: State<'_, App>, progress: Channel<Progress>) -> Result<(), String> {
    let engine = Arc::clone(&app.speech);
    blocking(move || engine.setup_silero(progress)).await
}

#[tauri::command]
async fn start_recording(app: State<'_, App>) -> Result<(), String> {
    if !app.speech.ready() {
        return Err("Сначала установите голосовые модели в настройках.".into());
    }
    let microphone = Arc::clone(&app.microphone);
    blocking(move || microphone.start()).await
}

#[tauri::command]
fn microphone_level(app: State<'_, App>) -> f32 {
    app.microphone.level()
}

#[tauri::command]
async fn stop_recording(app: State<'_, App>) -> Result<String, String> {
    let microphone = Arc::clone(&app.microphone);
    let engine = Arc::clone(&app.speech);
    blocking(move || engine.transcribe(microphone.stop()?)).await
}

#[tauri::command]
async fn warm_speech(app: State<'_, App>, voice: Voice) -> Result<(), String> {
    let engine = Arc::clone(&app.speech);
    blocking(move || engine.warm_voice(voice)).await
}

#[tauri::command]
async fn synthesize(app: State<'_, App>, text: String, voice: Voice) -> Result<Response, String> {
    let engine = Arc::clone(&app.speech);
    let audio = blocking(move || engine.synthesize(&text, voice)).await?;
    Ok(Response::new(audio))
}

async fn blocking<T: Send + 'static>(
    task: impl FnOnce() -> Result<T, String> + Send + 'static,
) -> Result<T, String> {
    tauri::async_runtime::spawn_blocking(task)
        .await
        .map_err(|error| error.to_string())?
}

fn main() {
    tauri::Builder::default()
        .setup(|app| {
            let script = if cfg!(debug_assertions) {
                std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("speech/engine.py")
            } else {
                app.path()
                    .resolve("speech/engine.py", tauri::path::BaseDirectory::Resource)?
            };
            let http = reqwest::Client::builder()
                .user_agent(concat!("efir-voice/", env!("CARGO_PKG_VERSION")))
                .redirect(reqwest::redirect::Policy::none())
                .connect_timeout(Duration::from_secs(12))
                .timeout(Duration::from_secs(120))
                .build()?;
            app.manage(App {
                store: Store::new(app.path().app_config_dir()?),
                speech: Arc::new(Speech::new(
                    app.path().app_local_data_dir()?.join("speech"),
                    script,
                )),
                http,
                microphone: Arc::new(microphone::Microphone::default()),
                replies: Mutex::new(HashMap::new()),
                #[cfg(target_os = "macos")]
                voice_io: Arc::new(voice_io::VoiceIo::default()),
            });
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            configuration,
            save_settings,
            set_key,
            go_models,
            check_go,
            new_session,
            send_message,
            cancel_reply,
            start_live,
            stop_live,
            queue_live_audio,
            stop_live_audio,
            set_live_muted,
            setup_speech,
            setup_silero,
            start_recording,
            microphone_level,
            stop_recording,
            warm_speech,
            synthesize
        ])
        .run(tauri::generate_context!())
        .expect("Не удалось запустить Эфир");
}
