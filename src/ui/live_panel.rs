use rune::{Color, El, ElementShader, col, el, row, spacer};

use super::icons::{CLOCK, MIC, SOUND, STOP, TRANSCRIBE, WAVE};
use super::{COMPOSER_HEIGHT, LIVE_WAVE, Palette, composer_status, glyph, icon_button, label};
use crate::app::{Live, LivePhase, State};

pub(super) fn view(s: &State, live: &Live, p: Palette, reduce_motion: bool) -> El {
    let c = Color::srgb;
    let (caption, symbol, tint, brightness, pulse) = match live.phase {
        LivePhase::Starting => ("Подключаем микрофон…", &CLOCK, c(0x76848d), 0.27, 0.08),
        LivePhase::Stopping => ("Завершаем разговор…", &CLOCK, c(0x76848d), 0.20, 0.08),
        LivePhase::Active if live.talking => ("Слушаю вас", &MIC, c(0x8cdbd6), 0.54, 0.15),
        LivePhase::Active if live.pending > 0 => {
            ("Распознаю речь…", &TRANSCRIBE, c(0x87a9cb), 0.45, 0.15)
        }
        LivePhase::Active if s.live_is_speaking() => {
            ("Эфир говорит", &SOUND, c(0xc3a6ee), 0.88, 0.35)
        }
        LivePhase::Active if s.reply.is_some() || s.playing() => {
            ("Готовлю ответ…", &WAVE, c(0xa6a6d8), 0.49, 0.18)
        }
        LivePhase::Active => ("Слушаю", &MIC, p.accent, 0.39, 0.10),
    };
    let base = c(0x101419);
    let mut shader = ElementShader::new(LIVE_WAVE)
        .clock(!reduce_motion)
        .uniform_color(base)
        .uniform_color(c(0x367d9e))
        .uniform_color(tint)
        .uniform_vec4([
            brightness,
            pulse,
            if reduce_motion { 0.0 } else { 1.0 },
            0.0,
        ]);
    shader = if live.talking && !reduce_motion {
        shader.live_f32(&live.mic_level)
    } else {
        shader.uniform_f32(0.0)
    };

    col()
        .key("live-panel")
        .w_full()
        .h(COMPOSER_HEIGHT)
        .clip_rounded(11.0)
        .fill(base)
        .border(1.0, p.border)
        .child(
            el().key("live-wave")
                .pin(Some(1.0), Some(1.0), Some(1.0), Some(1.0))
                .fill(base)
                .shader(shader),
        )
        .child(
            row()
                .w_full()
                .h(48.0)
                .px(10.0)
                .center_y()
                .gap(8.0)
                .child(
                    row()
                        .role("status")
                        .label(caption)
                        .help(caption)
                        .h(30.0)
                        .center_y()
                        .gap(7.0)
                        .px(8.0)
                        .radius(6.0)
                        .fill(base)
                        .child(glyph(symbol, 16.0, tint))
                        .child(label(caption, 12.5, 550.0, p.ink)),
                )
                .child(spacer().grow(1.0))
                .child(if !s.notice.is_empty() || s.installing.is_some() {
                    composer_status(s, p)
                } else {
                    el().size(30.0, 30.0)
                })
                .child(
                    icon_button(
                        p,
                        "stop-live",
                        "Завершить живой разговор",
                        &STOP,
                        s.can_live(),
                        false,
                        |s, tx| {
                            tx.instant();
                            s.toggle_live();
                        },
                    )
                    .size(32.0, 32.0)
                    .fill(p.field)
                    .border(1.0, p.border),
                ),
        )
}
