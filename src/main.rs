#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

mod app;
mod credentials;
#[cfg(target_os = "macos")]
mod echo;
mod engine;
mod go;
mod instructions;
mod live_voice;
mod microphone;
mod model_download;
mod native_speech;
mod sentences;
mod speech;
mod ui;
#[cfg(target_os = "macos")]
mod voice_io;
mod zonos;

fn main() {
    let app = rune::AppSpec {
        min_size: Some((390.0, 560.0)),
        fonts: &[include_bytes!("../assets/GolosText.ttf")],
        families: ("Golos Text", "ui-monospace"),
        setup: Some(app::State::setup),
        poll: Some(|state, _, tx| state.poll(tx)),
        on_key: Some(ui::on_key),
        scenes: &[
            #[cfg(feature = "ui-checks")]
            ("chat", app::State::example),
            #[cfg(feature = "ui-checks")]
            ("installing", app::State::example_installation),
            #[cfg(feature = "ui-checks")]
            ("instructions", |s| {
                s.example();
                s.open_instructions();
            }),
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
        ],
        ..rune::AppSpec::new("Эфир", (420.0, 740.0), app::State::new, ui::view)
    };
    rune::App::new(app)
        .prewarm_shaders([rune::ShaderSpec::new(ui::LIVE_WAVE)])
        .run();
}
