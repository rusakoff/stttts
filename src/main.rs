#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

mod app;
#[cfg(target_os = "macos")]
mod echo;
mod engine;
mod go;
mod live_voice;
mod microphone;
mod model_download;
mod native_speech;
mod profiles;
mod sentences;
mod settings;
mod speech;
mod ui;
#[cfg(target_os = "macos")]
mod voice_io;
mod zonos;

fn main() {
    let app = rune::AppSpec {
        min_size: Some((490.0, 560.0)),
        fonts: &[include_bytes!("../assets/GolosText.ttf")],
        families: ("Golos Text", "ui-monospace"),
        setup: Some(app::State::setup),
        poll: Some(|state, _, tx| state.poll(tx)),
        on_key: Some(ui::on_key),
        scenes: &[
            ("chat", app::State::example),
            #[cfg(feature = "ui-checks")]
            ("live-starting", |s| {
                s.example_live(app::LivePhase::Starting, false)
            }),
            #[cfg(feature = "ui-checks")]
            ("live-listening", |s| {
                s.example_live(app::LivePhase::Active, true)
            }),
            #[cfg(feature = "ui-checks")]
            ("live-reply", app::State::example_live_reply),
            ("fast-chat", |s| {
                s.example();
                s.settings = settings::Settings {
                    model: settings::Settings::DEEPSEEK_FAST.into(),
                    ..Default::default()
                };
                s.open_settings(app::Section::Chat);
            }),
            ("rvc-tuning", |s| {
                s.example();
                s.settings.tts_engine = settings::TtsEngine::Silero;
                s.settings.silero_version = settings::SileroVersion::V56;
                s.settings.silero_voice = settings::SileroVoice::Burunov;
                s.settings
                    .rvc_tuning
                    .insert(settings::SileroVoice::Burunov, settings::RvcTuning::LIVELY);
                s.open_settings(app::Section::Voice);
                s.editor.as_mut().unwrap().tuning_open = true;
            }),
            ("rvc", |s| {
                s.example();
                s.settings.tts_engine = settings::TtsEngine::Silero;
                s.settings.silero_version = settings::SileroVersion::V56;
                s.settings.silero_voice = settings::SileroVoice::Chonishvili;
                s.settings.silero_max_quality = true;
                s.settings.silero_intonation = settings::Intonation::Conversational;
                s.open_settings(app::Section::Voice);
            }),
            ("intonation", |s| {
                s.example();
                s.settings.tts_engine = settings::TtsEngine::Silero;
                s.settings.silero_version = settings::SileroVersion::V56;
                s.settings.silero_voice = settings::SileroVoice::Eugene;
                s.settings.silero_max_quality = true;
                s.settings.silero_intonation = settings::Intonation::Natural;
                s.settings.silero_smooth_eugene = true;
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
                s.settings.tts_engine = if s.qwen_ru_ready || s.qwen_compact_ready {
                    if !s.qwen_ru_ready {
                        s.settings.qwen_size = settings::QwenSize::Base06;
                    }
                    settings::TtsEngine::QwenRu
                } else {
                    settings::TtsEngine::KokoroRu
                };
                s.open_settings(app::Section::Voice);
            }),
        ],
        ..rune::AppSpec::new("Эфир", (980.0, 740.0), app::State::new, ui::view)
    };
    rune::App::new(app)
        .prewarm_shaders([rune::ShaderSpec::new(ui::LIVE_WAVE)])
        .in_window_popup_menus(!rune::popup_menu_supported())
        .run();
}
