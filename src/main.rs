#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

mod app;
#[cfg(target_os = "macos")]
mod echo;
mod engine;
mod go;
mod live_voice;
mod microphone;
mod profiles;
mod sentences;
mod settings;
mod speech;
mod ui;
#[cfg(target_os = "macos")]
mod voice_io;

fn main() {
    rune::run(rune::AppSpec {
        min_size: Some((490.0, 560.0)),
        setup: Some(app::State::setup),
        poll: Some(|state, _, tx| state.poll(tx)),
        on_key: Some(ui::on_key),
        scenes: &[
            ("chat", app::State::example),
            ("fast-chat", |s| {
                s.example();
                s.settings = settings::Settings {
                    model: settings::Settings::DEEPSEEK_FAST.into(),
                    ..Default::default()
                };
                s.open_settings(app::Section::Chat);
            }),
            ("intonation", |s| {
                s.example();
                s.settings.tts_engine = settings::TtsEngine::Silero;
                s.settings.silero_version = settings::SileroVersion::V56;
                s.settings.silero_voice = settings::SileroVoice::Eugene;
                s.settings.silero_intonation = settings::Intonation::Conversational;
                s.open_settings(app::Section::Voice);
            }),
            ("silero-v4", |s| {
                s.example();
                s.settings.tts_engine = settings::TtsEngine::Silero;
                s.settings.silero_version = settings::SileroVersion::V4;
                s.settings.silero_voice = settings::SileroVoice::Eugene;
                s.open_settings(app::Section::Voice);
            }),
            ("host", |s| {
                s.example();
                s.settings.tts_engine = settings::TtsEngine::Silero;
                s.settings.silero_version = settings::SileroVersion::V56;
                s.settings.silero_voice = settings::SileroVoice::Host;
                s.open_settings(app::Section::Voice);
            }),
            ("voices", |s| {
                s.example();
                s.settings.tts_engine = if s.qwen_ru_ready {
                    settings::TtsEngine::QwenRu
                } else if settings::QWEN_SUPPORTED {
                    settings::TtsEngine::Qwen
                } else {
                    settings::TtsEngine::KokoroRu
                };
                s.open_settings(app::Section::Voice);
            }),
        ],
        ..rune::AppSpec::new("Эфир", (980.0, 740.0), app::State::new, ui::view)
    });
}
