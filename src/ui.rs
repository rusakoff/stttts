mod icons;
mod live_panel;

pub const LIVE_WAVE: &str = include_str!("ui/live_wave.wgsl");

use self::icons::*;
use crate::profiles::ProfileId;
use crate::speech::Voice;
use rune::{
    Color, Cx, El, Icon, Key, KeyEvent, PopupItem, PopupMenu, ScrollSpec, TextEdit, TextStyle, Tx,
    col, el, icon, row, secret_input, spacer, text, text_input,
};
use rune_kit_core::{ScrollBar, ScrollBarStyle};

use crate::app::{Editor, LivePhase, MODELS_INSTALLED, Recording, Section, State};
use crate::engine::{Install, voice};
use crate::go::Role;
use crate::settings::{
    Intonation, KeySource, KokoroRuVoice, OpenVoiceSource, PitchRange, QWEN_SUPPORTED, QwenSize,
    RvcEq, RvcSource, RvcTuning, Settings, SileroVersion, SileroVoice, TinyVocaRuVoice, TtsEngine,
    XVibeVoice, ZONOS_SUPPORTED,
};

const CONTENT_WIDTH: f32 = 756.0;
const SIDEBAR_WIDTH: f32 = 214.0;
const COMPOSER_MODELS_HEIGHT: f32 = 39.0;
const COMPOSER_DRAFT_HEIGHT: f32 = 86.0;
const COMPOSER_TOOLBAR_HEIGHT: f32 = 46.0;
const COMPOSER_HEIGHT: f32 =
    COMPOSER_MODELS_HEIGHT + 1.0 + COMPOSER_DRAFT_HEIGHT + COMPOSER_TOOLBAR_HEIGHT;

#[derive(Clone, Copy)]
struct Palette {
    chrome: Color,
    bg: Color,
    field: Color,
    bubble: Color,
    hover: Color,
    ink: Color,
    muted: Color,
    border: Color,
    accent: Color,
    accent_bg: Color,
    on_accent: Color,
    error: Color,
    ready: Color,
    working: Color,
}

impl Palette {
    fn herdr() -> Self {
        let c = Color::srgb;
        Self {
            chrome: c(0x101114),
            bg: c(0x17191d),
            field: c(0x1d1e21),
            bubble: c(0x262629),
            hover: c(0x303438),
            ink: c(0xd2d4d9),
            muted: c(0x98999b),
            border: c(0x303438),
            accent: c(0x8cbdc3),
            accent_bg: c(0x233136),
            on_accent: c(0x101114),
            error: c(0xf87171),
            ready: c(0xa6bd91),
            working: c(0xe5c07b),
        }
    }

    fn scrollbar(self) -> ScrollBarStyle {
        ScrollBarStyle::native(Color::srgb(0x56595f), self.muted)
            .inside()
            .always_visible()
            .track_inset(5.0)
    }
}

fn label(value: impl Into<String>, size: f32, weight: f32, color: Color) -> El {
    text(value.into())
        .font(TextStyle::new(size, weight).lh(size * 1.4))
        .color(color)
}

fn glyph(symbol: &'static Icon, size: f32, color: Color) -> El {
    icon(symbol, size).color(color)
}

fn button_frame(
    p: Palette,
    key: impl Into<String>,
    title: &str,
    enabled: bool,
    primary: bool,
) -> El {
    row()
        .key(key.into())
        .role("button")
        .label(title)
        .focusable(enabled)
        .disabled(!enabled)
        .h(34.0)
        .center_y()
        .radius(6.0)
        .focus_ring(1.0, -1.0, p.accent)
        .fill(if primary && enabled {
            p.accent
        } else {
            p.bubble
        })
        .hover_fill(if primary && enabled {
            p.accent
        } else {
            p.hover
        })
}

fn button(
    p: Palette,
    key: impl Into<String>,
    title: impl Into<String>,
    enabled: bool,
    primary: bool,
    run: impl Fn(&mut State, &mut Tx) + 'static,
) -> El {
    let title = title.into();
    button_frame(p, key, &title, enabled, primary)
        .px(11.0)
        .center()
        .child(label(
            title,
            12.5,
            550.0,
            if primary && enabled {
                p.on_accent
            } else {
                if enabled { p.ink } else { p.muted }
            },
        ))
        .on_press(run)
}

fn icon_button(
    p: Palette,
    key: impl Into<String>,
    title: &str,
    symbol: &'static Icon,
    enabled: bool,
    primary: bool,
    run: impl Fn(&mut State, &mut Tx) + 'static,
) -> El {
    let b = button_frame(p, key, title, enabled, primary)
        .help(title)
        .size(31.0, 31.0)
        .center()
        .child(glyph(
            symbol,
            17.0,
            if primary && enabled {
                p.on_accent
            } else if enabled {
                p.muted
            } else {
                Color::srgb(0x696a6d)
            },
        ))
        .on_press(run);
    if primary {
        b
    } else {
        b.fill(Color::TRANSPARENT)
    }
}

fn status_icon(symbol: &'static Icon, tint: Color, caption: &str) -> El {
    el().size(30.0, 30.0)
        .center()
        .role("status")
        .label(caption)
        .help(caption)
        .child(glyph(symbol, 16.0, tint))
}

fn line(p: Palette) -> El {
    el().w_full().h(1.0).fill(p.border)
}

fn panel_button(
    p: Palette,
    key: &str,
    title: &str,
    symbol: &'static Icon,
    visible: bool,
    toggle: impl Fn(&mut State) + 'static,
) -> El {
    let p = if visible {
        Palette {
            muted: p.accent,
            ..p
        }
    } else {
        p
    };
    icon_button(p, key, title, symbol, true, false, move |s, tx| {
        tx.instant();
        toggle(s);
    })
    .expanded(visible)
}

pub fn view(s: &State, cx: &mut Cx<State>) -> El {
    let p = Palette::herdr();
    let compact = cx.window_width() < 740.0;
    let in_settings = s.editor.is_some();
    let body = if let Some(editor) = &s.editor {
        settings(s, editor, p, compact)
    } else {
        conversation(s, p, compact, cx.system_reduced_motion())
    };
    let mut workspace = row().w_full().h(0.0).grow(1.0).shrink();
    if s.sidebar_visible && !compact && !in_settings {
        workspace = workspace
            .child(sidebar(s, p))
            .child(el().w(1.0).h_full().fill(p.border));
    }
    workspace = workspace.child(body);
    let mut root = col()
        .key("app")
        .w_full()
        .h_full()
        .fill(p.bg)
        .child(titlebar(s, p, compact))
        .child(line(p));
    if s.sidebar_visible && compact && !in_settings {
        root = root.child(compact_tabs(s, p)).child(line(p));
    }
    root.child(workspace)
}

fn titlebar(s: &State, p: Palette, compact: bool) -> El {
    let in_settings = s.editor.is_some();
    let mut bar = row()
        .key("titlebar")
        .w_full()
        .h(46.0)
        .px(16.0)
        .center_y()
        .gap(if compact { 5.0 } else { 8.0 })
        .fill(p.chrome)
        .child(el().w(if cfg!(target_os = "macos") { 59.0 } else { 0.0 }))
        .child(glyph(&WAVE, 17.0, p.accent))
        .child(label("Эфир", 14.0, 650.0, p.ink));
    if compact && !in_settings && !s.settings.topic.trim().is_empty() {
        bar = bar.child(
            label(s.settings.topic.trim(), 12.0, 500.0, p.muted)
                .shrink()
                .min_w(0.0)
                .truncate(),
        );
    }
    bar = bar.child(spacer().grow(1.0));
    if !in_settings && compact {
        bar = bar.child(conversation_statuses(s, p));
    }
    if !in_settings && (compact || !s.sidebar_visible) {
        bar = bar
            .child(icon_button(
                p,
                "new-chat",
                "Новый разговор",
                &PLUS,
                !s.busy(),
                false,
                start_chat,
            ))
            .child(icon_button(
                p,
                "open-settings",
                "Настройки",
                &SETTINGS,
                !s.busy(),
                false,
                |s, tx| show_settings(s, tx, Section::Connection),
            ));
    }
    if !in_settings && !s.composer_visible && s.live.is_none() {
        bar = bar.child(composer_status(s, p));
    }
    if !in_settings {
        bar = bar.child(
            row()
                .center_y()
                .gap(2.0)
                .child(panel_button(
                    p,
                    "toggle-sidebar",
                    if s.sidebar_visible {
                        "Скрыть список разговоров"
                    } else {
                        "Показать список разговоров"
                    },
                    &SIDEBAR,
                    s.sidebar_visible,
                    |s| s.sidebar_visible = !s.sidebar_visible,
                ))
                .child(panel_button(
                    p,
                    "toggle-composer",
                    if s.composer_visible {
                        "Скрыть композер"
                    } else {
                        "Показать композер"
                    },
                    &PANEL_BOTTOM,
                    s.composer_visible,
                    |s| s.composer_visible = !s.composer_visible,
                )),
        );
    }
    bar
}

fn start_chat(s: &mut State, tx: &mut Tx) {
    tx.instant();
    s.new_chat();
    if s.composer_visible {
        tx.scroll_to_instant("composer-scroll", 0.0, 0.0);
        tx.focus("composer", false);
    }
}

fn show_settings(s: &mut State, tx: &mut Tx, section: Section) {
    // Replace both screens in one commit so their text and surfaces never overlap.
    tx.instant();
    s.open_settings(section);
}

fn return_to_chat(s: &mut State, tx: &mut Tx) {
    if !s.saving {
        tx.instant();
        s.close_settings();
        if s.composer_visible {
            tx.focus("composer", false);
        }
    }
}

fn new_chat_button(s: &State, p: Palette) -> El {
    button_frame(p, "new-chat", "Новый разговор", !s.busy(), false)
        .w_full()
        .h(36.0)
        .px(10.0)
        .gap(8.0)
        .fill(p.field)
        .border(1.0, p.border)
        .child(glyph(&PLUS, 17.0, p.accent))
        .child(label("Новый разговор", 13.0, 560.0, p.ink))
        .on_press(start_chat)
}

fn chat_tab(s: &State, p: Palette, index: usize, compact: bool) -> El {
    let chat = &s.chats[index];
    let id = chat.id;
    let active = index == s.active;
    let title = chat.title();
    let mut select = row()
        .key(format!("select-{id}"))
        .role("button")
        .label(title.clone())
        .help_when_truncated(title.clone())
        .disabled(s.busy())
        .focusable(!s.busy())
        .focus_ring(1.0, -1.0, p.accent)
        .h(34.0)
        .grow(1.0)
        .shrink()
        .min_w(0.0)
        .px(8.0)
        .gap(7.0)
        .center_y()
        .radius(6.0)
        .hover_fill(p.hover)
        .on_press(move |s: &mut State, tx: &mut Tx| {
            if s.chat().id != id {
                tx.instant();
                s.select_chat(id);
                tx.scroll_to_bottom_instant("messages");
                tx.scroll_to_instant("composer-scroll", 0.0, 0.0);
            }
        });
    if !compact {
        select = select.child(glyph(&CHAT, 15.0, if active { p.accent } else { p.muted }));
    }
    let item = row()
        .key(format!("tab-{id}"))
        .center_y()
        .radius(7.0)
        .fill(if active { p.bubble } else { Color::TRANSPARENT })
        .child(
            select.child(
                label(
                    title,
                    12.5,
                    if active { 580.0 } else { 450.0 },
                    if active { p.ink } else { p.muted },
                )
                .shrink()
                .truncate(),
            ),
        )
        .child(
            icon_button(
                p,
                format!("close-{id}"),
                "Закрыть разговор",
                &CLOSE,
                !s.busy(),
                false,
                move |s, tx| {
                    let active = s.chat().id;
                    s.close_chat(id);
                    if s.chat().id != active {
                        tx.instant();
                        tx.scroll_to_bottom_instant("messages");
                        tx.scroll_to_instant("composer-scroll", 0.0, 0.0);
                    }
                },
            )
            .size(27.0, 28.0),
        );
    if compact {
        item.max_w(178.0)
    } else {
        item.w_full()
    }
}

fn sidebar(s: &State, p: Palette) -> El {
    let tabs = col()
        .w_full()
        .gap(2.0)
        .children((0..s.chats.len()).map(|index| chat_tab(s, p, index, false)));
    col()
        .key("sidebar")
        .w(SIDEBAR_WIDTH)
        .h_full()
        .padding(12.0)
        .gap(19.0)
        .fill(p.chrome)
        .child(new_chat_button(s, p))
        .child(
            col()
                .w_full()
                .h(0.0)
                .grow(1.0)
                .shrink()
                .gap(7.0)
                .child(label("Разговоры", 12.0, 580.0, p.muted).px(8.0))
                .child(
                    col()
                        .key("chat-tabs")
                        .w_full()
                        .h(0.0)
                        .grow(1.0)
                        .shrink()
                        .scroll(ScrollSpec::default())
                        .child(tabs)
                        .scroll_bar_styled(p.scrollbar()),
                ),
        )
        .child(
            col().w_full().gap(4.0).child(line(p)).children(
                [
                    (Section::Voice, "Голоса", &WAVE),
                    (Section::Models, "Локальные модели", &BOX),
                    (Section::Connection, "Настройки", &SETTINGS),
                ]
                .into_iter()
                .map(|(section, name, symbol)| {
                    button_frame(p, name, name, !s.busy(), false)
                        .w_full()
                        .px(8.0)
                        .gap(9.0)
                        .fill(Color::TRANSPARENT)
                        .child(glyph(symbol, 16.0, p.muted))
                        .child(label(name, 12.5, 500.0, p.ink))
                        .on_press(move |s: &mut State, tx: &mut Tx| show_settings(s, tx, section))
                }),
            ),
        )
}

fn compact_tabs(s: &State, p: Palette) -> El {
    row()
        .key("chat-tabs")
        .w_full()
        .h(42.0)
        .px(10.0)
        .center_y()
        .fill(p.chrome)
        .scroll_x()
        .scroll_x_wheel(true)
        .child(
            row()
                .gap(4.0)
                .children((0..s.chats.len()).map(|index| chat_tab(s, p, index, true))),
        )
}

fn conversation(s: &State, p: Palette, compact: bool, reduce_motion: bool) -> El {
    let inset = if compact { 16.0 } else { 34.0 };
    let mut messages = col()
        .w_full()
        .max_w(CONTENT_WIDTH)
        .px(inset)
        .pt(28.0)
        .pb(22.0)
        .gap(26.0);
    let comparison = voice(s.composer_sound());
    let history = &s.chat().messages;
    for (i, message) in history.iter().enumerate() {
        messages = messages.child(message_row(
            s,
            p,
            i,
            message.role,
            &message.content,
            Some(comparison),
        ));
    }
    if let Some(reply) = &s.reply {
        messages = messages
            .child(message_row(
                s,
                p,
                history.len(),
                Role::User,
                &reply.content,
                None,
            ))
            .child(message_row(
                s,
                p,
                history.len() + 1,
                Role::Assistant,
                &reply.display_text(),
                None,
            ));
    }
    let empty = history.is_empty() && s.reply.is_none();
    let mut viewport = col()
        .key("messages")
        .w_full()
        .h_full()
        .items_center()
        .scroll(ScrollSpec::stick_bottom())
        .on_scroll_tail_gap_if(48.0, |s: &mut State, far| {
            let changed = s.chat().away_from_latest != far;
            s.chat_mut().away_from_latest = far;
            changed
        });
    if empty {
        viewport = viewport.justify_center().child(empty_chat(p));
    } else {
        viewport = viewport.child(messages);
    }
    let mut transcript = col()
        .key("transcript")
        .w_full()
        .h(0.0)
        .grow(1.0)
        .shrink()
        .child(viewport.scroll_bar_styled(p.scrollbar()));
    if s.chat().away_from_latest && !empty {
        transcript = transcript.child(
            icon_button(
                p,
                "jump-latest",
                "К последнему сообщению",
                &DOWN,
                true,
                false,
                |_, tx| {
                    tx.scroll_to_bottom_instant("messages");
                },
            )
            .pin(None, None, Some(12.0), Some(10.0))
            .size(34.0, 34.0)
            .fill(p.field)
            .border(1.0, p.border),
        );
    }

    let panel = col()
        .key("conversation")
        .grow(1.0)
        .shrink()
        .min_w(0.0)
        .h_full()
        .items_center();
    let panel = if compact {
        panel
    } else {
        panel.child(conversation_header(s, p, inset)).child(line(p))
    };
    let panel = panel.child(transcript);
    if let Some(live) = &s.live {
        panel.child(composer_area(
            inset,
            live_panel::view(s, live, p, reduce_motion),
        ))
    } else if s.composer_visible {
        panel.child(composer(s, p, inset))
    } else {
        panel
    }
}

fn empty_chat(p: Palette) -> El {
    col()
        .w_full()
        .max_w(CONTENT_WIDTH)
        .px(18.0)
        .gap(12.0)
        .items_center()
        .child(
            el().size(60.0, 60.0)
                .radius(13.0)
                .fill(p.accent_bg)
                .center()
                .child(glyph(&WAVE, 33.0, p.accent)),
        )
        .child(
            text("Начните разговор")
                .font(TextStyle::new(30.0, 600.0).lh(38.0).tracking(-0.85))
                .color(p.ink),
        )
        .child(
            label(
                "Напишите сообщение или запишите реплику.",
                14.0,
                430.0,
                p.muted,
            )
            .wrap(),
        )
}

fn conversation_header(s: &State, p: Palette, inset: f32) -> El {
    let topic = s.settings.topic.trim();
    let title = if topic.is_empty() {
        s.chat().title()
    } else {
        topic.to_owned()
    };
    row()
        .key("conversation-header")
        .w_full()
        .h(50.0)
        .px(inset)
        .gap(5.0)
        .center_y()
        .child(glyph(&CHAT, 17.0, p.muted))
        .child(
            label(title, 14.0, 580.0, p.ink)
                .pl(3.0)
                .grow(1.0)
                .shrink()
                .min_w(0.0)
                .truncate(),
        )
        .child(conversation_statuses(s, p))
}

fn conversation_statuses(s: &State, p: Palette) -> El {
    let connected = !s.loading_key && s.key_source != KeySource::Missing;
    let voice_ready = s.current_voice_ready();
    row()
        .center_y()
        .gap(4.0)
        .child(icon_button(
            Palette {
                muted: if s.loading_key {
                    p.working
                } else if connected {
                    p.ready
                } else {
                    p.error
                },
                ..p
            },
            "connection-status",
            if s.loading_key {
                "Проверка ключа OpenCode Go"
            } else if connected {
                "Ключ OpenCode Go настроен"
            } else {
                "Добавить ключ OpenCode Go"
            },
            if s.loading_key {
                &CLOCK
            } else if connected {
                &PLUG
            } else {
                &ALERT
            },
            !s.busy(),
            false,
            |s, tx| show_settings(s, tx, Section::Connection),
        ))
        .child(icon_button(
            Palette {
                muted: if s.gigaam_ready { p.ready } else { p.working },
                ..p
            },
            "recognition-status",
            if s.gigaam_ready {
                "Распознавание · GigaAM готов"
            } else {
                "Распознавание · установить GigaAM"
            },
            if s.gigaam_ready { &MIC } else { &DOWNLOAD },
            !s.busy(),
            false,
            |s, tx| show_settings(s, tx, Section::Models),
        ))
        .child(icon_button(
            Palette {
                muted: if voice_ready { p.ready } else { p.working },
                ..p
            },
            "voice-status",
            if voice_ready {
                "Озвучка · выбранный голос готов"
            } else {
                "Озвучка · требуется установка модели или голос"
            },
            if voice_ready { &SOUND } else { &WAVE },
            !s.busy(),
            false,
            |s, tx| show_settings(s, tx, Section::Voice),
        ))
}

fn composer(s: &State, p: Palette, inset: f32) -> El {
    let recording = matches!(s.recording, Recording::Active { .. });
    let playing = s.playing();
    let draft = text_input(&s.chat().draft, TextStyle::new(15.0, 420.0).lh(23.0))
        .key("composer")
        .label("Сообщение")
        .placeholder("Напишите сообщение…", p.muted)
        .color(p.ink)
        .caret_color(p.accent)
        .selection_color(p.accent_bg)
        .w_full()
        .min_h(COMPOSER_DRAFT_HEIGHT)
        .wrap_anywhere()
        .reveal_caret_on_focus(true)
        .pl(14.0)
        .pr(19.0)
        .py(10.0)
        .on_edit(|s: &mut State| &mut s.chat_mut().draft)
        .on_submit(State::send);
    let draft_viewport = col()
        .key("composer-scroll")
        .w_full()
        .h(COMPOSER_DRAFT_HEIGHT)
        .scroll(ScrollSpec::default())
        .overscroll_behavior(rune::OverscrollBehavior::None)
        .scroll_margin(4.0)
        .child(draft)
        .scroll_bar_styled(p.scrollbar());
    let toolbar = row()
        .w_full()
        .h(COMPOSER_TOOLBAR_HEIGHT)
        .center_y()
        .gap(4.0)
        .px(8.0)
        .child(icon_button(
            Palette {
                accent: p.error,
                ..p
            },
            "record",
            if recording {
                "Завершить запись"
            } else if s.gigaam_ready {
                "Записать реплику"
            } else {
                "Запись · требуется GigaAM"
            },
            if recording { &STOP } else { &MIC },
            s.gigaam_ready && (s.can_edit() || recording),
            recording,
            |s, _| s.toggle_record(),
        ))
        .child(icon_button(
            p,
            "live-chat",
            if s.can_live() {
                "Начать живой разговор"
            } else {
                "Живой разговор · проверьте готовность моделей и подключения"
            },
            &WAVE,
            s.can_live(),
            false,
            |s, tx| {
                tx.instant();
                s.toggle_live();
            },
        ))
        .child(icon_button(
            p,
            "stop-audio",
            if playing {
                "Остановить звук"
            } else {
                "Звук сейчас не воспроизводится"
            },
            if playing { &STOP } else { &MUTE },
            playing,
            false,
            |s, _| s.stop_playback(),
        ))
        .child(spacer().grow(1.0))
        .child(composer_status(s, p))
        .child(
            icon_button(
                p,
                "send",
                if !s.loading_key && s.key_source == KeySource::Missing {
                    "Для отправки добавьте ключ OpenCode Go"
                } else {
                    "Отправить сообщение · Enter"
                },
                &SEND,
                s.can_send(),
                true,
                State::send,
            )
            .size(34.0, 34.0)
            .radius(8.0),
        );

    composer_area(
        inset,
        col()
            .w_full()
            .radius(11.0)
            .fill(p.field)
            .border(1.0, p.border)
            .focus_ring_for("composer", 1.0, -1.0, p.accent)
            .child(composer_choices(s, p))
            .child(line(p))
            .child(draft_viewport)
            .child(toolbar),
    )
}

fn composer_area(inset: f32, surface: El) -> El {
    col()
        .key("composer-area")
        .w_full()
        .max_w(CONTENT_WIDTH)
        .px(inset)
        .pt(9.0)
        .pb(16.0)
        .child(surface)
}

fn composer_status(s: &State, p: Palette) -> El {
    let status = s.status();
    let (symbol, tint, caption) = if s.notice == MODELS_INSTALLED {
        (&CHECK, p.ready, s.notice.as_str())
    } else if !s.notice.is_empty() {
        (&ALERT, p.error, s.notice.as_str())
    } else {
        let (symbol, tint) = match s.recording {
            Recording::Active { .. } => (&DOT, p.error),
            Recording::Starting => (&CLOCK, p.working),
            Recording::Recognizing => (&TRANSCRIBE, p.working),
            Recording::Idle if s.installing.is_some() => (&DOWNLOAD, p.working),
            Recording::Idle if s.is_speaking() => (&SOUND, p.accent),
            Recording::Idle if s.reply.is_some() || s.playing() || s.fetching_models => {
                (&CLOCK, p.working)
            }
            Recording::Idle
                if s.live
                    .as_ref()
                    .is_some_and(|live| live.phase != LivePhase::Active || live.pending > 0) =>
            {
                (&TRANSCRIBE, p.working)
            }
            Recording::Idle if s.live.is_some() => (&WAVE, p.accent),
            Recording::Idle => return el().key("composer-status").size(30.0, 30.0),
        };
        let caption = if !status.is_empty() {
            status.as_str()
        } else if s.reply.is_some() {
            "Готовим ответ…"
        } else {
            "Загружаем список моделей…"
        };
        (symbol, tint, caption)
    };
    status_icon(symbol, tint, caption).key("composer-status")
}

fn picker_button(
    p: Palette,
    key: &'static str,
    title: String,
    enabled: bool,
    open: impl Fn(&mut State, &mut Tx) + 'static,
) -> El {
    let (symbol, name) = match key {
        "composer-model" | "settings-model-picker" => (&BOX, "Модель чата"),
        "composer-tts" => (&WAVE, "Синтез речи"),
        _ => (&SOUND, "Голос"),
    };
    let description = format!("{name} · {title}");
    button_frame(p, key, &description, enabled, false)
        .help(description)
        .w(0.0)
        .grow(1.0)
        .shrink()
        .min_w(0.0)
        .h(30.0)
        .px(5.0)
        .gap(5.0)
        .fill(Color::TRANSPARENT)
        .child(glyph(symbol, 15.0, p.muted))
        .child(
            label(title, 12.0, 530.0, p.ink)
                .grow(1.0)
                .shrink()
                .min_w(0.0)
                .truncate(),
        )
        .child(glyph(&CHEVRON, 10.0, p.muted))
        .on_press(open)
}

fn picker<T: Clone + PartialEq + 'static>(
    p: Palette,
    key: &'static str,
    title: &str,
    enabled: bool,
    current: T,
    choices: impl IntoIterator<Item = (T, impl Into<String>)>,
    select: impl Fn(&mut State, T) + Clone + 'static,
) -> El {
    let choices: Vec<_> = choices
        .into_iter()
        .map(|(id, name)| (id, name.into()))
        .collect();
    let mut menu = PopupMenu::new();
    let mut value = title.to_owned();
    for (index, (id, name)) in choices.iter().enumerate() {
        let checked = id == &current;
        if checked {
            value = name.clone();
        }
        menu = menu.item(PopupItem::new(index.to_string(), name).checked(checked));
    }
    picker_button(
        p,
        key,
        value,
        enabled && !choices.is_empty(),
        move |_, tx| {
            let choices = choices.clone();
            let select = select.clone();
            tx.popup_menu(menu.clone(), key, move |s: &mut State, picked, _| {
                if let Some((id, _)) = picked
                    .and_then(|id| id.parse::<usize>().ok())
                    .and_then(|index| choices.get(index))
                {
                    select(s, id.clone());
                }
            });
        },
    )
}

fn composer_choices(s: &State, p: Palette) -> El {
    let enabled = s.can_edit();
    let chat_model = if s.models.is_empty() {
        picker_button(
            p,
            "composer-model",
            match s.settings.model.as_str() {
                Settings::DEEPSEEK_FAST => "DeepSeek Flash Fast".into(),
                "deepseek-v4.1-flash" => "DeepSeek Flash 4.1".into(),
                id => id.into(),
            },
            enabled && !s.fetching_models,
            |s, tx| {
                if s.key_source == KeySource::Missing && !s.loading_key {
                    show_settings(s, tx, Section::Connection);
                } else {
                    s.fetch_models();
                }
            },
        )
    } else {
        let current = &s.settings.model;
        let choices = s
            .models
            .iter()
            .map(|model| (model.id.clone(), model.name.as_str()));
        let extra = (!s.models.iter().any(|model| model.id == *current))
            .then(|| (current.clone(), current.as_str()));
        picker(
            p,
            "composer-model",
            "Чат",
            enabled,
            current.clone(),
            extra.into_iter().chain(choices),
            |s, model| {
                if s.can_edit() && s.editor.is_none() {
                    s.settings.model = model.trim_start_matches("opencode-go/").to_owned();
                }
            },
        )
    };

    let values = s.composer_sound();
    let engines = tts_engines().flat_map(|(engine, name)| {
        let variants = match engine {
            TtsEngine::Silero => [
                Some(((engine, Some(SileroVersion::V56), None), "Silero 5.6")),
                Some(((engine, Some(SileroVersion::V4), None), "Silero 4.0")),
            ],
            TtsEngine::QwenRu => [
                Some(((engine, None, Some(QwenSize::Ru17)), "Qwen RU 1.7B")),
                Some(((engine, None, Some(QwenSize::Base06)), "Qwen Base 0.6B")),
            ],
            _ => [Some(((engine, None, None), name)), None],
        };
        variants.into_iter().flatten()
    });
    let engine = values.tts_engine;
    let selected = (
        engine,
        (engine == TtsEngine::Silero).then_some(values.silero_version),
        (engine == TtsEngine::QwenRu).then_some(values.qwen_size),
    );
    let tts = picker(
        p,
        "composer-tts",
        "Озвучка",
        enabled,
        selected,
        engines,
        |s, (engine, version, size)| {
            s.select_composer_sound(|values| {
                values.tts_engine = engine;
                if let Some(version) = version {
                    select_silero_version(values, version);
                }
                if let Some(size) = size {
                    values.qwen_size = size;
                }
            });
        },
    );
    let install = s.composer_sound_install();
    let chosen_voice = voice(values);
    let voice_ready = s.voice_ready(chosen_voice);
    let voice_options = icon_button(
        p,
        "composer-voice-options",
        "Параметры голоса",
        &SETTINGS,
        enabled,
        false,
        move |s, tx| {
            if let Voice::OpenVoice {
                source, intonation, ..
            } = chosen_voice
            {
                let mut menu = PopupMenu::new();
                for (i, (choice, name)) in OPENVOICE_SOURCES.into_iter().enumerate() {
                    menu = menu.item(
                        PopupItem::new(format!("source-{i}"), format!("Диктор · {name}"))
                            .checked(choice == source),
                    );
                }
                for (i, (choice, name)) in INTONATIONS.into_iter().enumerate() {
                    menu = menu.item(
                        PopupItem::new(format!("intonation-{i}"), format!("Интонация · {name}"))
                            .checked(choice == intonation),
                    );
                }
                tx.popup_menu(
                    menu,
                    "composer-voice-options",
                    |s: &mut State, picked, _| {
                        let Some((kind, index)) =
                            picked.as_deref().and_then(|id| id.split_once('-'))
                        else {
                            return;
                        };
                        let Ok(index) = index.parse::<usize>() else {
                            return;
                        };
                        match kind {
                            "source" => {
                                if let Some((choice, _)) = OPENVOICE_SOURCES.get(index) {
                                    s.select_composer_sound(|v| v.openvoice_source = *choice);
                                }
                            }
                            "intonation" => {
                                if let Some((choice, _)) = INTONATIONS.get(index) {
                                    s.select_composer_sound(|v| v.openvoice_intonation = *choice);
                                }
                            }
                            _ => (),
                        }
                    },
                );
            } else {
                show_settings(s, tx, Section::Voice);
            }
        },
    );
    let model_status = if voice_ready {
        status_icon(&CHECK, p.ready, "Выбранный голос готов")
    } else if s.installing.is_some() {
        status_icon(&CLOCK, p.working, "Устанавливаем модель…")
    } else {
        icon_button(
            Palette {
                muted: p.working,
                ..p
            },
            "install-comparison",
            if install.is_some() {
                "Установить выбранную модель"
            } else {
                "Открыть настройки голоса"
            },
            if install.is_some() { &DOWNLOAD } else { &ALERT },
            enabled,
            false,
            move |s, tx| {
                if let Some(kind) = install {
                    s.install(kind);
                } else {
                    show_settings(s, tx, Section::Voice);
                }
            },
        )
        .size(30.0, 30.0)
    };

    row()
        .key("composer-models")
        .w_full()
        .h(COMPOSER_MODELS_HEIGHT)
        .center_y()
        .px(7.0)
        .gap(4.0)
        .child(chat_model)
        .child(el().w(1.0).h(15.0).fill(p.border))
        .child(tts)
        .child(el().w(1.0).h(15.0).fill(p.border))
        .child(comparison_voice_picker(s, p))
        .child(voice_options)
        .child(model_status)
}

fn voice_picker<T: Copy + PartialEq + 'static>(
    s: &State,
    p: Palette,
    current: T,
    choices: impl IntoIterator<Item = (T, impl Into<String>)>,
    select: fn(&mut Settings, T),
) -> El {
    picker(
        p,
        "composer-voice",
        "Голос",
        s.can_edit(),
        current,
        choices,
        move |s, id| {
            s.select_composer_sound(|values| select(values, id));
        },
    )
}

fn comparison_voice_picker(s: &State, p: Palette) -> El {
    let values = s.composer_sound();
    match values.tts_engine {
        TtsEngine::Silero => {
            let library = s.profiles.iter().filter_map(|profile| {
                let speaker = match profile.id {
                    ProfileId::Recording => SileroVoice::Host,
                    ProfileId::Custom(id) => SileroVoice::Custom(id),
                    _ => return None,
                };
                (values.silero_version == SileroVersion::V56)
                    .then_some((speaker, profile.name.as_str()))
            });
            voice_picker(
                s,
                p,
                values.silero_voice,
                SILERO_SPEAKERS
                    .into_iter()
                    .chain(RVC_SPEAKERS)
                    .chain(library),
                |v, speaker| {
                    v.silero_voice = speaker;
                },
            )
        }
        TtsEngine::QwenRu => voice_picker(
            s,
            p,
            values.qwen_ru_profile,
            s.profiles
                .iter()
                .map(|profile| (profile.id, profile.name.as_str())),
            |v, id| v.qwen_ru_profile = id,
        ),
        TtsEngine::Zonos3Mini => voice_picker(
            s,
            p,
            values.zonos_profile,
            s.profiles
                .iter()
                .map(|profile| (profile.id, profile.name.as_str())),
            |v, id| v.zonos_profile = id,
        ),
        TtsEngine::XVibePocketTts => voice_picker(
            s,
            p,
            values.xvibe_voice,
            XVIBE_SPEAKERS.into_iter().chain(
                s.profiles
                    .iter()
                    .map(|profile| (XVibeVoice::Profile(profile.id), profile.name.as_str())),
            ),
            |v, speaker| v.xvibe_voice = speaker,
        ),
        TtsEngine::KokoroRu => voice_picker(
            s,
            p,
            values.kokoro_ru_voice,
            KOKORO_RU_SPEAKERS,
            |v, speaker| {
                v.kokoro_ru_voice = speaker;
            },
        ),
        TtsEngine::TinyVocaRu => voice_picker(
            s,
            p,
            values.tiny_voca_ru_voice,
            TINY_VOCA_SPEAKERS,
            |v, speaker| {
                v.tiny_voca_ru_voice = speaker;
            },
        ),
        TtsEngine::Vosk => voice_picker(s, p, values.voice, VOSK_SPEAKERS, |v, speaker| {
            v.voice = speaker
        }),
        TtsEngine::Piper => row()
            .key("composer-voice")
            .w(0.0)
            .grow(1.0)
            .shrink()
            .min_w(0.0)
            .h(32.0)
            .px(8.0)
            .gap(6.0)
            .center_y()
            .help("Piper TTS · Ирина")
            .child(glyph(&SOUND, 15.0, p.muted))
            .child(label("Ирина", 12.0, 500.0, p.ink).shrink().truncate()),
    }
}

fn markdown_body(content: &str, p: Palette) -> El {
    use pulldown_cmark::{Event, Options, Parser, Tag, TagEnd};
    let mut result = col().w_full().gap(8.0);
    let mut buffer = String::new();
    let mut heading = false;
    let mut code = false;
    let mut quote = false;
    let mut lists: Vec<Option<u64>> = Vec::new();
    for event in Parser::new_ext(content, Options::ENABLE_STRIKETHROUGH | Options::ENABLE_TABLES | Options::ENABLE_TASKLISTS) {
        match event {
            Event::Start(Tag::Heading { .. }) => heading = true,
            Event::Start(Tag::CodeBlock(_)) => code = true,
            Event::Start(Tag::BlockQuote(_)) => quote = true,
            Event::Start(Tag::List(start)) => lists.push(start),
            Event::Start(Tag::Item) => if let Some(number) = lists.last_mut() {
                match number {
                    Some(n) => { buffer.push_str(&format!("{}. ", n)); *n += 1; }
                    None => buffer.push_str("•  "),
                }
            },
            Event::Text(value) | Event::Code(value) | Event::Html(value) | Event::InlineHtml(value) => buffer.push_str(&value),
            Event::SoftBreak | Event::HardBreak => buffer.push('\n'),
            Event::TaskListMarker(checked) => buffer.push_str(if checked { "☑ " } else { "☐ " }),
            Event::Rule => buffer.push_str("────────────"),
            Event::End(end) => {
                let flush = matches!(end, TagEnd::Paragraph | TagEnd::Heading(_) | TagEnd::CodeBlock | TagEnd::Item | TagEnd::TableRow);
                if flush && !buffer.trim().is_empty() {
                    let style = if heading { TextStyle::new(19.0, 650.0).lh(27.0) } else { TextStyle::new(15.0, 420.0).lh(24.0) };
                    let content = text(buffer.trim_end().to_owned()).font(style).color(if quote { p.muted } else { p.ink }).wrap_anywhere().selectable(true);
                    result = if code { result.child(col().w_full().px(14.0).py(10.0).radius(8.0).fill(p.bubble).border(1.0, p.border).child(content)) } else { result.child(content) };
                    buffer.clear();
                }
                match end { TagEnd::Heading(_) => heading = false, TagEnd::CodeBlock => code = false, TagEnd::BlockQuote(_) => quote = false, TagEnd::List(_) => { lists.pop(); }, _ => {} }
            }
            _ => {}
        }
    }
    if !buffer.trim().is_empty() {
        result = result.child(text(buffer).font(TextStyle::new(15.0, 420.0).lh(24.0)).color(p.ink).wrap_anywhere().selectable(true));
    }
    result
}

fn message_row(
    s: &State,
    p: Palette,
    index: usize,
    role: Role,
    content: &str,
    comparison: Option<Voice>,
) -> El {
    let key = format!("message-{index}");
    let body = text(content)
        .font(TextStyle::new(15.0, 420.0).lh(24.0))
        .color(p.ink)
        .wrap_anywhere()
        .selectable(true);
    if role == Role::User {
        return row().key(key).w_full().justify_end().child(
            col()
                .max_w(468.0)
                .shrink()
                .px(14.0)
                .py(10.0)
                .radius(9.0)
                .fill(p.bubble)
                .border(1.0, p.border)
                .label("Вы")
                .child(body),
        );
    }

    let avatar = el()
        .size(32.0, 32.0)
        .radius(7.0)
        .center()
        .fill(p.accent_bg)
        .child(glyph(&WAVE, 17.0, p.accent));
    let idle = s.live.is_none() && matches!(s.recording, Recording::Idle);
    let mut actions = row()
        .key(format!("message-actions-{index}"))
        .h(30.0)
        .center_y()
        .gap(2.0);
    if let Some(comparison) = comparison {
        let default = voice(&s.settings);
        for (alternate, selected, title, symbol) in [
            (false, default, "Прослушать голосом из настроек", &PLAY),
            (true, comparison, "Прослушать выбранным голосом", &LISTEN),
        ] {
            let active = s.replaying_message(index, alternate);
            let name = voice_name(s, selected);
            let title = if active {
                "Остановить звук".to_owned()
            } else {
                format!("{title} · {name}")
            };
            actions = actions.child(
                icon_button(
                    p,
                    format!("replay-{index}-{alternate}"),
                    &title,
                    if active { &STOP } else { symbol },
                    idle && (active || s.voice_ready(selected) || (!alternate && s.kokoro_ready)),
                    active,
                    move |s, _| {
                        if s.replaying_message(index, alternate) {
                            s.stop_playback();
                        } else {
                            s.replay_message(index, alternate);
                        }
                    },
                )
                .size(29.0, 29.0),
            );
        }
        actions = actions.child(
            icon_button(
                p,
                format!("copy-{index}"),
                "Скопировать ответ",
                &COPY,
                true,
                false,
                move |s, tx| {
                    if let Some(message) = s.chat().messages.get(index) {
                        tx.copy(&message.content);
                    }
                },
            )
            .size(29.0, 29.0),
        );
    } else {
        actions = actions.child(
            el().size(29.0, 29.0)
                .center()
                .label("Модель готовит ответ")
                .help("Модель готовит ответ")
                .child(glyph(&MORE, 17.0, p.accent)),
        );
    }
    let mut message = col()
        .w(0.0)
        .grow(1.0)
        .shrink()
        .min_w(0.0)
        .gap(4.0)
        .child(label("Эфир", 12.5, 620.0, p.muted));
    if !content.is_empty() {
        message = message.child(markdown_body(content, p));
    }
    row()
        .key(key)
        .w_full()
        .gap(12.0)
        .child(avatar)
        .child(message.child(actions))
}

fn input(
    p: Palette,
    key: &str,
    description: &str,
    value: &TextEdit,
    multiline: bool,
    edit: impl Fn(&mut State) -> Option<&mut TextEdit> + 'static,
) -> El {
    let field = text_input(value, TextStyle::new(14.0, 450.0).lh(20.0))
        .w_full()
        .padding(9.0)
        .key(key)
        .label(description)
        .placeholder(description, p.muted)
        .color(p.ink)
        .return_inserts_newline(multiline)
        .on_edit_opt(edit);
    let frame = col()
        .w_full()
        .radius(8.0)
        .fill(p.field)
        .border(1.0, p.border)
        .focus_ring_for(key, 1.0, -1.0, p.accent);
    let field = if multiline {
        frame
            .h(104.0)
            .scroll(ScrollSpec::default())
            .scroll_margin(5.0)
            .child(
                field
                    .min_h(102.0)
                    .pr(18.0)
                    .wrap_anywhere()
                    .reveal_caret_on_focus(true),
            )
            .scroll_bar_styled(p.scrollbar())
    } else {
        frame.h(40.0).child(field.single_line().h_full())
    };
    col()
        .w_full()
        .gap(5.0)
        .child(label(description, 12.5, 550.0, p.muted))
        .child(field)
}

fn settings(s: &State, e: &Editor, p: Palette, compact: bool) -> El {
    let (page_key, title, content) = match e.section {
        Section::Connection => ("connection", "Подключение", connection(s, e, p)),
        Section::Chat => (
            "chat-settings",
            "Параметры разговора",
            chat_settings(s, e, p),
        ),
        Section::Voice if e.tuning_open => {
            ("rvc-tuning", "Настройка тембра", voice_settings(s, e, p))
        }
        Section::Voice => ("voice-settings", "Голоса", voice_settings(s, e, p)),
        Section::Models => ("model-library", "Локальные модели", model_library(s, p)),
    };
    let tabs = if compact {
        row().center_y()
    } else {
        col().w_full()
    };
    let tabs = tabs.key("settings-tabs").gap(4.0).children(
        [
            (Section::Connection, "Подключение", &PLUG),
            (Section::Chat, "Разговор", &CHAT),
            (Section::Voice, "Голоса", &WAVE),
            (Section::Models, "Модели", &BOX),
        ]
        .into_iter()
        .map(|(section, name, symbol)| {
            let active = section == e.section;
            let tab = button_frame(
                p,
                name,
                name,
                e.sample.is_none() && e.importing.is_none(),
                false,
            )
            .px(8.0)
            .gap(5.0)
            .fill(if active {
                p.accent_bg
            } else {
                Color::TRANSPARENT
            })
            .child(glyph(symbol, 15.0, if active { p.accent } else { p.muted }))
            .child(label(
                name,
                12.0,
                550.0,
                if active { p.accent } else { p.ink },
            ))
            .on_press(move |s: &mut State, tx: &mut Tx| {
                if let Some(editor) = &mut s.editor {
                    if editor.section != section {
                        tx.instant();
                    }
                    editor.section = section;
                }
                s.notice.clear();
            });
            if compact { tab } else { tab.w_full() }
        }),
    );
    let nav = if compact {
        row().w_full().h(48.0).px(12.0).center_y().gap(4.0)
    } else {
        col().w(SIDEBAR_WIDTH).h_full().padding(12.0).gap(15.0)
    };
    let nav = nav
        .fill(p.chrome)
        .child(if compact {
            icon_button(
                p,
                "close-settings",
                "Вернуться к разговору",
                &BACK,
                !s.saving,
                false,
                return_to_chat,
            )
        } else {
            button_frame(p, "close-settings", "К разговору", !s.saving, false)
                .w_full()
                .px(8.0)
                .gap(8.0)
                .fill(p.field)
                .child(glyph(&BACK, 16.0, p.accent))
                .child(label("К разговору", 13.0, 550.0, p.ink))
                .on_press(return_to_chat)
        })
        .child(tabs);
    let status = if s.installing.is_some() {
        Some((&DOWNLOAD, s.progress.as_str(), p.working))
    } else if s.notice == MODELS_INSTALLED {
        Some((&CHECK, s.notice.as_str(), p.ready))
    } else if !s.notice.is_empty() {
        Some((&ALERT, s.notice.as_str(), p.ink))
    } else if s.saving {
        Some((&CLOCK, "Сохраняем настройки…", p.working))
    } else {
        None
    };
    let footer = row()
        .w_full()
        .h(54.0)
        .max_w(CONTENT_WIDTH)
        .px(24.0)
        .center_y()
        .gap(10.0)
        .child(spacer().grow(1.0))
        .child(status.map_or_else(
            || el().size(30.0, 30.0),
            |(symbol, caption, tint)| status_icon(symbol, tint, caption),
        ))
        .child(button(
            p,
            "save-settings",
            "Сохранить",
            !s.saving && s.installing.is_none() && e.sample.is_none() && e.importing.is_none(),
            true,
            |s, tx| {
                tx.instant();
                s.save_settings();
            },
        ));
    let content = col()
        .grow(1.0)
        .shrink()
        .min_w(0.0)
        .items_center()
        .child(
            col()
                .key(page_key)
                .w_full()
                .h(0.0)
                .grow(1.0)
                .shrink()
                .items_center()
                .scroll(ScrollSpec::default())
                .child(
                    col()
                        .w_full()
                        .max_w(CONTENT_WIDTH)
                        .padding(28.0)
                        .gap(22.0)
                        .child(
                            text(title)
                                .font(TextStyle::new(27.0, 610.0).lh(35.0).tracking(-0.65))
                                .color(p.ink),
                        )
                        .child(content),
                )
                .scroll_bar_styled(p.scrollbar()),
        )
        .child(line(p))
        .child(footer);
    if compact {
        col()
            .key("settings")
            .w_full()
            .h_full()
            .child(nav)
            .child(line(p))
            .child(content.w_full().h(0.0))
    } else {
        row()
            .key("settings")
            .w_full()
            .h_full()
            .child(nav)
            .child(el().w(1.0).h_full().fill(p.border))
            .child(content.h_full())
    }
}

fn connection(s: &State, editor: &Editor, p: Palette) -> El {
    let source = match s.key_source {
        KeySource::Keychain => "Ключ сохранён в системе.",
        KeySource::Environment => "Ключ загружен из переменной окружения.",
        KeySource::File => "Ключ загружен из .env.",
        KeySource::Missing if s.loading_key => "Проверяем наличие ключа…",
        KeySource::Missing => "Добавьте API-ключ OpenCode Go.",
    };
    let key = secret_input(&editor.key, TextStyle::new(14.0, 450.0))
        .key("go-key")
        .label("API-ключ")
        .placeholder("Вставьте ключ", p.muted)
        .color(p.ink)
        .h(40.0)
        .w_full()
        .padding(9.0)
        .radius(8.0)
        .fill(p.field)
        .border(1.0, p.border)
        .on_secret_edit_opt(|s: &mut State| s.editor.as_mut().map(|editor| &mut editor.key));
    let mut actions = row()
        .w_full()
        .gap(8.0)
        .child(button(
            p,
            "store-key",
            "Сохранить ключ",
            !s.storing_key,
            true,
            |s, _| s.save_key(false),
        ))
        .child(button(
            p,
            "check-go",
            if s.checking {
                "Проверяем…"
            } else {
                "Проверить подписку"
            },
            !s.checking && s.key_source != KeySource::Missing,
            false,
            |s, _| s.check_go(),
        ));
    if s.key_source == KeySource::Keychain {
        actions = actions.child(button(
            p,
            "clear-key",
            "Удалить ключ",
            !s.storing_key,
            false,
            |s, _| s.save_key(true),
        ));
    }
    let (symbol, tint) = if s.loading_key || s.checking || s.storing_key {
        (&CLOCK, p.working)
    } else if s.key_source == KeySource::Missing {
        (&ALERT, p.error)
    } else {
        (&CHECK, p.ready)
    };
    col()
        .w_full()
        .gap(10.0)
        .child(
            row()
                .w_full()
                .center_y()
                .gap(8.0)
                .child(label("API-ключ OpenCode Go", 13.0, 570.0, p.ink))
                .child(status_icon(symbol, tint, source)),
        )
        .child(key)
        .child(actions)
}

fn chat_settings(s: &State, editor: &Editor, p: Palette) -> El {
    let model_list = if s.models.is_empty() {
        button(
            p,
            "load-models",
            "Загрузить список моделей",
            !s.fetching_models,
            false,
            |s, _| s.fetch_models(),
        )
    } else {
        picker(
            p,
            "settings-model-picker",
            "Выбрать модель",
            true,
            editor
                .model
                .text
                .trim()
                .trim_start_matches("opencode-go/")
                .to_owned(),
            s.models
                .iter()
                .map(|model| (model.id.clone(), model.name.as_str())),
            |s, id| {
                if let Some(editor) = &mut s.editor {
                    editor.model = TextEdit::new(id);
                }
            },
        )
    };
    let mut form = col()
        .w_full()
        .gap(13.0)
        .child(input(
            p,
            "model",
            "ID модели OpenCode Go",
            &editor.model,
            false,
            |s| s.editor.as_mut().map(|e| &mut e.model),
        ))
        .child(row().w_full().max_w(300.0).child(model_list));
    if editor.model.text.trim().trim_start_matches("opencode-go/") == Settings::DEEPSEEK_FAST {
        form = form.child(
            row()
                .center_y()
                .w_full()
                .flex_wrap()
                .gap(8.0)
                .child(button(
                    p,
                    "quick-replies",
                    "Быстрый ответ",
                    true,
                    editor.values.quick_replies,
                    |s, _| {
                        if let Some(editor) = &mut s.editor {
                            editor.values.quick_replies = !editor.values.quick_replies;
                        }
                    },
                ))
                .child(
                    label(
                        if editor.values.quick_replies {
                            "Без размышления. В сложных задачах возможны ошибки."
                        } else {
                            "DeepSeek может обдумывать ответ дольше."
                        },
                        12.0,
                        450.0,
                        p.muted,
                    )
                    .wrap()
                    .shrink(),
                ),
        );
        if editor.values.quick_replies {
            form = form.child(
                col().w_full().gap(5.0)
                    .child(row().child(button(
                        p, "early-replies",
                        if editor.values.early_replies { "Ранний старт включён" } else { "Ранний старт выключен" },
                        true, editor.values.early_replies,
                        |s, _| {
                            if let Some(editor) = &mut s.editor {
                                editor.values.early_replies = !editor.values.early_replies;
                            }
                        },
                    )))
                    .child(label(
                        "В живом разговоре текст уходит в DeepSeek во время паузы. Если вы продолжите, запрос отменится, но может засчитаться в лимит Go.",
                        12.0, 450.0, p.muted,
                    ).wrap()),
            );
        }
    }
    form.child(input(
        p,
        "topic",
        "Тема разговора",
        &editor.topic,
        false,
        |s| s.editor.as_mut().map(|e| &mut e.topic),
    ))
    .child(input(
        p,
        "prompt",
        "Системный промпт",
        &editor.prompt,
        true,
        |s| s.editor.as_mut().map(|e| &mut e.prompt),
    ))
}

fn speaker_choices<'a, T: Copy + PartialEq + 'static>(
    p: Palette,
    current: T,
    choices: impl IntoIterator<Item = (T, &'a str)>,
    select: fn(&mut Editor, T),
) -> El {
    let mut speakers = row().w_full().flex_wrap().gap(5.0);
    for (speaker, title) in choices {
        let selected = speaker == current;
        speakers = speakers.child(
            button_frame(p, format!("speaker-{title}"), title, true, false)
                .px(10.0)
                .fill(if selected { p.accent_bg } else { p.bubble })
                .child(label(
                    title,
                    12.5,
                    550.0,
                    if selected { p.accent } else { p.ink },
                ))
                .on_press(move |s: &mut State| {
                    s.stop_playback();
                    if let Some(editor) = &mut s.editor {
                        select(editor, speaker);
                    }
                }),
        );
    }
    speakers
}

fn choose_recording(s: &mut State, tx: &mut Tx) {
    s.stop_playback();
    let options = rune::FileDialogOptions {
        title: "Выберите запись одного голоса".into(),
        confirm_label: Some("Выбрать".into()),
        filters: vec![(
            "Аудио и видео".into(),
            "wav mp3 m4a aac flac ogg opus aiff mp4 mov mkv webm m4v"
                .split_whitespace()
                .map(str::to_owned)
                .collect(),
        )],
        ..Default::default()
    };
    tx.open_file(options, |s: &mut State, answer, _| match answer {
        Ok(Some(file)) => s.import_voice(file),
        Ok(None) => (),
        Err(err) => s.notice = format!("Не удалось открыть файл. {err}"),
    });
}

const VOICE_SAMPLE: &str = "Доброе утро! Слышишь, как поют птицы? Пойдём сегодня гулять?";
const ZONOS_PASSAGE: &str = "Вечером дождь наконец закончился, и город постепенно затих. На мокрой дороге отражались огни, а из открытого окна доносилась музыка. Мы немного помолчали, прислушиваясь к звукам улицы. Потом я спросил, не пора ли нам возвращаться домой.";

fn profile_library(s: &State, e: &Editor, p: Palette) -> El {
    let mut list = col().w_full().gap(7.0);
    if !e.profile_message.is_empty() {
        list = list.child(label(&e.profile_message, 13.0, 500.0, p.ink).wrap());
    }
    if e.importing.is_some() {
        return list.child(
            label(
                "Готовлю фрагмент и распознаю речь на этом Mac…",
                13.0,
                500.0,
                p.muted,
            )
            .wrap(),
        );
    }
    if let Some(sample) = &e.sample {
        let duration = (sample.wav.len().saturating_sub(44) as f32 / 48000.0 * 10.0).round() / 10.0;
        return list
            .child(row().w_full().center_y().gap(10.0)
                .child(label(format!("Новый голос · {duration} с"),15.0,600.0,p.ink).grow(1.0))
                .child(icon_button(p, "sample-preview", if s.playing() { "Остановить звук" } else { "Прослушать фрагмент" }, if s.playing() { &STOP } else { &PLAY }, true, s.playing(), |s, _| s.audition_sample())))
            .child(input(p,"sample-name","Название голоса",&sample.name,false,|s| Some(&mut s.editor.as_mut()?.sample.as_mut()?.name)))
            .child(input(p,"sample-text","Точные слова из записи",&sample.transcript,true,|s| Some(&mut s.editor.as_mut()?.sample.as_mut()?.transcript)))
            .child(label(if sample.transcript.text.is_empty() {"Впишите слова из фрагмента вручную. Для автоматической расшифровки нужен GigaAM."} else {"Прослушайте фрагмент и исправьте ошибки в расшифровке."},12.5,450.0,p.muted).wrap())
            .child(row().w_full().flex_wrap().gap(8.0).justify_end()
                .child(button(p,"sample-cancel","Отмена",true,false,|s,tx| {
                    tx.instant();
                    s.stop_playback();
                    if let Some(e)=&mut s.editor {e.sample=None;e.profile_message.clear();}
                }))
                .child(button(p,"sample-add","Добавить в библиотеку",!sample.name.text.trim().is_empty() && !sample.transcript.text.trim().is_empty(),true,|s,tx| {
                    tx.instant();
                    s.add_sample();
                })));
    }
    let engine = e.values.tts_engine;
    let qwen = engine == TtsEngine::QwenRu;
    let size = e.values.qwen_size;
    let (selected_profile, ready, sample_text) = if qwen {
        list = list.child(speaker_choices(
            p,
            size,
            [
                (QwenSize::Ru17, "1.7B · Ударения"),
                (QwenSize::Base06, "0.6B · Меньше памяти"),
            ],
            |e, size| e.values.qwen_size = size,
        ));
        if size == QwenSize::Base06 {
            list = list.child(
                label(
                    "Модель сама выбирает ударения. Ручная разметка не учитывается.",
                    12.5,
                    450.0,
                    p.muted,
                )
                .wrap(),
            );
        }
        (
            Some(e.values.qwen_ru_profile),
            s.qwen_ready_for(size),
            crate::app::QWEN_SAMPLE,
        )
    } else if engine == TtsEngine::Zonos3Mini {
        let profile = e.values.zonos_profile;
        list = list
            .child(label("Тембр RVC", 14.0, 600.0, p.ink))
            .child(speaker_choices(
                p,
                e.values.zonos_rvc_voice,
                [(None, "Выключен")].into_iter().chain(
                    RVC_SPEAKERS.map(|(speaker, label)| (Some(speaker), label)),
                ),
                |e, speaker| e.values.zonos_rvc_voice = speaker,
            ));
        if e.values.zonos_rvc().is_some() && !s.rvc_ready {
            list = list.child(button(p, "install-zonos-rvc", "Установить RVC", !s.saving,
                false, |s, _| s.install(Install::Rvc(SileroVersion::V56))));
        }
        let ready = s.zonos_ready && (e.values.zonos_rvc().is_none() || s.rvc_ready);
        list = list.child(
            col().w_full().gap(7.0)
                .child(label("Ударения RUAccent", 14.0, 600.0, p.ink).wrap())
                .child(row().w_full().flex_wrap().gap(8.0)
                    .child(button(p, "zonos-stress-off", "Выключены", true, !e.values.zonos_stress, |s, _| { if let Some(e) = &mut s.editor { e.values.zonos_stress = false; } }))
                    .child(button(p, "zonos-stress-on", "Включены", true, e.values.zonos_stress, |s, _| { if let Some(e) = &mut s.editor { e.values.zonos_stress = true; } })))
                .child(row().w_full().flex_wrap().gap(8.0)
                    .child(button(p, "zonos-stress-test-off", "▷ Без ударений", ready, false, move |s, _| s.compare_zonos_stress(profile, false)))
                    .child(button(p, "zonos-stress-test-on", "▷ С ударениями", ready, false, move |s, _| s.compare_zonos_stress(profile, true))))
                .child(label("Озвучивание ответа", 14.0, 600.0, p.ink).wrap())
                .child(row().w_full().flex_wrap().gap(8.0)
                    .child(button(p, "zonos-mode-sentences", "По предложениям", true, !e.values.zonos_whole_reply, |s, _| { if let Some(e) = &mut s.editor { e.values.zonos_whole_reply = false; } }))
                    .child(button(p, "zonos-mode-whole", "Целиком", true, e.values.zonos_whole_reply, |s, _| { if let Some(e) = &mut s.editor { e.values.zonos_whole_reply = true; } })))
                .child(label("Целиком: ждём завершения ответа; длинные тексты могут разбиваться на части.", 12.5, 450.0, p.muted).wrap())
                .child(label("Сравнить паузы на длинном ответе", 14.0, 600.0, p.ink).wrap())
                .child(label("Одна история выбранным голосом: по предложениям или целиком. Нажмите другой вариант, чтобы переключиться.", 12.5, 450.0, p.muted).wrap())
                .child(row().w_full().flex_wrap().gap(8.0)
                    .child(button(p, "zonos-passage-sentences", "▷ По предложениям", ready, false, move |s, _| s.compare_zonos_passage(ZONOS_PASSAGE, profile, false)))
                    .child(button(p, "zonos-passage-whole", "▷ Целиком", ready, false, move |s, _| s.compare_zonos_passage(ZONOS_PASSAGE, profile, true))))
        );
        (Some(e.values.zonos_profile), ready, VOICE_SAMPLE)
    } else {
        let speaker = e.values.xvibe_voice;
        list = list.child(
            col()
                .w_full()
                .gap(7.0)
                .child(label("Сравнить ударения", 14.0, 600.0, p.ink).wrap())
                .child(
                    row()
                        .w_full()
                        .flex_wrap()
                        .gap(8.0)
                        .child(button(
                            p,
                            "xvibe-stress-test-off",
                            "▷ Без ударений",
                            s.xvibe_ready,
                            false,
                            move |s, _| s.compare_xvibe_stress(speaker, false),
                        ))
                        .child(button(
                            p,
                            "xvibe-stress-test-on",
                            "▷ С ударениями",
                            s.xvibe_ready,
                            false,
                            move |s, _| s.compare_xvibe_stress(speaker, true),
                        )),
                ),
        );
        list = list.child(speaker_choices(p, speaker, XVIBE_SPEAKERS, |e, speaker| {
            e.values.xvibe_voice = speaker;
            e.removing = None;
            e.profile_message.clear();
        }));
        let selected = match speaker {
            XVibeVoice::Profile(id) => Some(id),
            _ => None,
        };
        (selected, s.xvibe_ready, VOICE_SAMPLE)
    };
    list=list.child(row().w_full().center_y().gap(8.0)
        .child(label("Библиотека голосов",15.0,620.0,p.ink).grow(1.0))
        .child(button(p,"import-voice","+ Добавить голос",!s.saving,false,choose_recording)))
        .child(label("Из аудио или видео берём до 15 секунд с начала. Лучше всего подходит чистая речь одного человека.",12.5,450.0,p.muted).wrap());
    for profile in &s.profiles {
        let id = profile.id;
        let key = id.key();
        let selected = selected_profile == Some(id);
        let voice = match engine {
            TtsEngine::QwenRu => Voice::QwenRu(id, size),
            TtsEngine::Zonos3Mini => Voice::Zonos3Mini(id, e.values.zonos_rvc()),
            _ => Voice::XVibePocketTts {
                speaker: XVibeVoice::Profile(id),
            },
        };
        let playing = s.previewing(voice);
        let mut item = row()
            .w_full()
            .center_y()
            .gap(6.0)
            .px(9.0)
            .h(54.0)
            .radius(9.0)
            .fill(if selected { p.bubble } else { p.bg })
            .border(1.0, if selected { p.accent } else { p.border })
            .child(
                row()
                    .key(format!("profile-{key}"))
                    .role("button")
                    .label(&profile.name)
                    .focusable(true)
                    .grow(1.0)
                    .shrink()
                    .gap(9.0)
                    .center_y()
                    .h(50.0)
                    .child(el().w(15.0).h(15.0).radius(8.0).border(
                        if selected { 4.0 } else { 1.0 },
                        if selected { p.accent } else { p.muted },
                    ))
                    .child(
                        col()
                            .grow(1.0)
                            .shrink()
                            .child(label(&profile.name, 14.0, 600.0, p.ink).truncate())
                            .child(label(profile.description, 12.0, 450.0, p.muted).truncate()),
                    )
                    .on_press(move |s: &mut State| {
                        s.stop_playback();
                        if let Some(e) = &mut s.editor {
                            e.select_profile(id);
                        }
                    }),
            );
        if e.removing == Some(id) {
            item = item
                .child(button(
                    p,
                    format!("keep-{key}"),
                    "Отмена",
                    true,
                    false,
                    |s, _| {
                        if let Some(e) = &mut s.editor {
                            e.removing = None;
                        }
                    },
                ))
                .child(button(
                    p,
                    format!("confirm-{key}"),
                    "Удалить голос",
                    !s.saving,
                    true,
                    move |s, _| s.remove_profile(id),
                ));
        } else {
            if matches!(id, ProfileId::Custom(_)) {
                item = item.child(button(
                    p,
                    format!("remove-{key}"),
                    "Удалить",
                    !s.saving,
                    false,
                    move |s, _| s.remove_profile(id),
                ));
            }
            let original = qwen.then(|| match id {
                ProfileId::Eugene => SileroVoice::Eugene,
                ProfileId::Aidar => SileroVoice::Aidar,
                ProfileId::Xenia => SileroVoice::Xenia,
                ProfileId::Baya => SileroVoice::Baya,
                ProfileId::Recording => SileroVoice::Host,
                ProfileId::Custom(id) => SileroVoice::Custom(id),
            });
            let version = if original.is_some_and(|speaker| speaker.openvoice_profile().is_none())
                && s.silero_v4_ready
                && (!s.silero_ready || e.values.silero_version == SileroVersion::V4)
            {
                SileroVersion::V4
            } else {
                SileroVersion::V56
            };
            if let Some(speaker) = original.filter(|speaker| {
                speaker.openvoice_profile().is_some()
                    || s.silero_ready
                    || version == SileroVersion::V4
            }) {
                item = item.child(button(
                    p,
                    format!("original-{key}"),
                    "Быстро · Silero",
                    !s.saving,
                    false,
                    move |s, _| {
                        s.stop_playback();
                        if let Some(e) = &mut s.editor {
                            e.values.tts_engine = TtsEngine::Silero;
                            e.values.silero_version = version;
                            e.values.silero_voice = speaker;
                            e.values.qwen_ru_profile = id;
                        }
                    },
                ));
            }
            item = item.child(icon_button(
                p,
                format!("listen-{key}"),
                if playing {
                    "Остановить звук"
                } else {
                    "Прослушать голос"
                },
                if playing { &STOP } else { &PLAY },
                ready,
                playing,
                move |s, _| {
                    if s.previewing(voice) {
                        s.stop_playback();
                    } else {
                        s.replay(sample_text, voice);
                    }
                },
            ));
        }
        list = list.child(item);
    }
    if !ready {
        let (title, install) = match (engine, size) {
            (TtsEngine::QwenRu, QwenSize::Ru17) => ("Установить Qwen RU 1.7B", Install::QwenRu),
            (TtsEngine::QwenRu, QwenSize::Base06) => {
                ("Установить Qwen Base 0.6B", Install::QwenCompact)
            }
            (TtsEngine::Zonos3Mini, _) => ("Установить ZONOS3-Mini · 1,16 ГБ", Install::Zonos3Mini),
            _ => ("Установить xVibePocketTTS", Install::XVibePocketTts),
        };
        list = list.child(button(
            p,
            "install-library",
            title,
            s.installing.is_none(),
            true,
            move |s, _| s.install(install),
        ));
    }
    list
}

const RVC_SAMPLE: &str =
    "Слушай, а ты помнишь тот дом у моря? Мы ведь были там не летом, а ‹осенью›.";

const RVC_SPEAKERS: [(SileroVoice, &str); 3] = [
    (SileroVoice::Klyukvin, "Клюквин"),
    (SileroVoice::Burunov, "Бурунов"),
    (SileroVoice::Chonishvili, "Чонишвили"),
];

const SILERO_SPEAKERS: [(SileroVoice, &str); 5] = [
    (SileroVoice::Xenia, "Xenia"),
    (SileroVoice::Kseniya, "Kseniya"),
    (SileroVoice::Baya, "Бая"),
    (SileroVoice::Aidar, "Айдар"),
    (SileroVoice::Eugene, "Евгений"),
];

const OPENVOICE_SOURCES: [(OpenVoiceSource, &str); 4] = [
    (OpenVoiceSource::Aidar, "Айдар"),
    (OpenVoiceSource::Eugene, "Евгений"),
    (OpenVoiceSource::Baya, "Бая"),
    (OpenVoiceSource::Xenia, "Xenia"),
];

const INTONATIONS: [(Intonation, &str); 4] = [
    (Intonation::Neutral, "Обычная"),
    (Intonation::Conversational, "Разговорная"),
    (Intonation::Expressive, "Выразительная"),
    (Intonation::Natural, "Естественная речь"),
];

const TINY_VOCA_SPEAKERS: [(TinyVocaRuVoice, &str); 2] = [
    (TinyVocaRuVoice::Female, "Женский"),
    (TinyVocaRuVoice::Male, "Мужской"),
];

const XVIBE_SPEAKERS: [(XVibeVoice, &str); 3] = [
    (XVibeVoice::MaleDeep, "Низкий мужской"),
    (XVibeVoice::FemaleSilky, "Женский"),
    (XVibeVoice::MaleAuthoritative, "Уверенный мужской"),
];

const KOKORO_RU_SPEAKERS: [(KokoroRuVoice, &str); 3] = [
    (KokoroRuVoice::Sveta, "Света"),
    (KokoroRuVoice::Masha, "Маша"),
    (KokoroRuVoice::Dima, "Дима"),
];

const VOSK_SPEAKERS: [(u8, &str); 5] = [
    (0, "Голос 1"),
    (1, "Голос 2"),
    (2, "Голос 3"),
    (3, "Голос 4"),
    (4, "Голос 5"),
];

fn voice_name(s: &State, voice: Voice) -> &str {
    fn speaker_name<T: PartialEq>(speaker: T, choices: &[(T, &'static str)]) -> &'static str {
        choices
            .iter()
            .find(|(id, _)| id == &speaker)
            .map_or("Голос", |(_, name)| *name)
    }

    match voice {
        Voice::Vosk { speaker } => speaker_name(speaker, &VOSK_SPEAKERS),
        Voice::Silero { speaker, .. } if speaker.is_rvc() => speaker_name(speaker, &RVC_SPEAKERS),
        Voice::Silero { speaker, .. } => speaker_name(speaker, &SILERO_SPEAKERS),
        Voice::TinyVocaRu { speaker } => speaker_name(speaker, &TINY_VOCA_SPEAKERS),
        Voice::KokoroRu { speaker } => speaker_name(speaker, &KOKORO_RU_SPEAKERS),
        Voice::Piper => "Ирина",
        Voice::Kokoro => "Kokoro",
        Voice::QwenRu(id, _)
        | Voice::Zonos3Mini(id, _)
        | Voice::OpenVoice { profile: id, .. }
        | Voice::XVibePocketTts {
            speaker: XVibeVoice::Profile(id),
        } => s
            .profiles
            .iter()
            .find(|profile| profile.id == id)
            .map_or("Голос из библиотеки", |profile| {
                profile.name.as_str()
            }),
        Voice::XVibePocketTts { speaker } => speaker_name(speaker, &XVIBE_SPEAKERS),
    }
}

fn select_silero_version(values: &mut Settings, version: SileroVersion) {
    values.silero_version = version;
    if version == SileroVersion::V4 && values.silero_voice.openvoice_profile().is_some() {
        values.silero_voice = SileroVoice::Eugene;
    }
}

fn rvc_speakers(p: Palette, editor: &Editor) -> El {
    speaker_choices(p, editor.values.silero_voice, RVC_SPEAKERS, |e, speaker| {
        e.values.silero_voice = speaker;
    })
}

fn tuning_button(
    p: Palette,
    title: &'static str,
    active: bool,
    change: impl Fn(&mut RvcTuning) + 'static,
) -> El {
    button(
        p,
        format!("rvc-{title}"),
        title,
        true,
        active,
        move |s, _| {
            s.stop_playback();
            if let Some(editor) = &mut s.editor {
                let values = &mut editor.values;
                if let Some(mut tuning) = values.current_rvc() {
                    change(&mut tuning);
                    values.rvc_tuning.insert(values.silero_voice, tuning);
                }
            }
        },
    )
}

fn tuning_row(p: Palette, title: &str) -> El {
    row()
        .w_full()
        .center_y()
        .flex_wrap()
        .gap(6.0)
        .child(el().w(153.0).child(label(title, 13.0, 550.0, p.ink)))
}

fn rvc_controls(s: &State, editor: &Editor, p: Palette, t: RvcTuning) -> El {
    let selected = voice(&editor.values);
    let mut baseline = editor.values.clone();
    baseline.rvc_tuning.remove(&baseline.silero_voice);
    let original = voice(&baseline);
    let sample = RVC_SAMPLE;
    let ready = s.voice_ready(selected);
    let mut pitch = tuning_row(p, "Высота в полутонах");
    for (n, title) in [
        (-4, "−4"),
        (-3, "−3"),
        (-2, "−2"),
        (-1, "−1"),
        (0, "0"),
        (1, "+1"),
        (2, "+2"),
        (3, "+3"),
        (4, "+4"),
    ] {
        pitch = pitch.child(tuning_button(p, title, t.pitch == n, move |v| v.pitch = n));
    }
    let mut eq = tuning_row(p, "Эквалайзер");
    for (mode, title) in [
        (RvcEq::Flat, "Выкл."),
        (RvcEq::Warm, "Теплее"),
        (RvcEq::Clear, "Чётче"),
        (RvcEq::Both, "Теплее и чётче"),
    ] {
        eq = eq.child(tuning_button(p, title, t.eq == mode, move |v| v.eq = mode));
    }
    col().w_full().gap(9.0)
        .child(row().w_full().center_y().gap(12.0)
            .child(button(p, "rvc-back", "‹ К голосам", true, false, |s,tx| {
                tx.instant();
                s.stop_playback();
                if let Some(editor) = &mut s.editor {
                    editor.tuning_open = false;
                }
            }))
            .child(label("Настройка тембра RVC", 16.0, 600.0, p.ink)))
        .child(rvc_speakers(p, editor))
        .child(label("У каждого тембра свои настройки. «Живее» меняет сразу все параметры выбранного голоса.",12.5,450.0,p.muted).wrap())
        .child(tuning_row(p,"Вариант")
            .child(tuning_button(p,"Исходный", t == RvcTuning::default(), |v| *v = RvcTuning::default()))
            .child(tuning_button(p,"Живее", t == RvcTuning::LIVELY, |v| *v = RvcTuning::LIVELY)))
        .child(line(p))
        .child(tuning_row(p,"Диктор Silero")
            .child(tuning_button(p,"Евгений", t.source == RvcSource::Eugene, |v| v.source = RvcSource::Eugene))
            .child(tuning_button(p,"Айдар", t.source == RvcSource::Aidar, |v| v.source = RvcSource::Aidar)))
        .child(pitch)
        .child(tuning_row(p,"Диапазон интонации")
            .child(tuning_button(p,"Обычный",t.range == PitchRange::Normal, |v| v.range = PitchRange::Normal))
            .child(tuning_button(p,"Шире на 20%",t.range == PitchRange::Wider, |v| v.range = PitchRange::Wider))
            .child(tuning_button(p,"Шире на 40%",t.range == PitchRange::Wide, |v| v.range = PitchRange::Wide)))
        .child(eq)
        .child(tuning_row(p, "Подача")
            .child(tuning_button(p,"Динамика", t.dynamics, |v| v.dynamics = !v.dynamics))
            .child(tuning_button(p,"Микропаузы", t.pauses, |v| v.pauses = !v.pauses))
            .child(tuning_button(p,"Вдох", t.breath, |v| v.breath = !v.breath)))
        .child(label("Тихий синтетический вдох появляется только в длинных паузах между словами.",12.5,450.0,p.muted).wrap())
        .child(row().w_full().gap(8.0).flex_wrap()
            .child(button(p,"rvc-play",if s.playing() {"Остановить звук"} else {"Прослушать"}, ready || s.playing(),true, move |s,_| {
                if s.playing() {s.stop_playback();} else {s.replay(sample,selected);}
            }))
            .child(button(p,"rvc-compare","Сравнить с исходным",ready && !s.playing() && t != RvcTuning::default(),false,move |s,_| s.replay(sample,original))))
}

fn tts_engines() -> impl Iterator<Item = (TtsEngine, &'static str)> {
    [
        (TtsEngine::Vosk, "Vosk TTS"),
        (TtsEngine::Silero, "Silero TTS"),
        (TtsEngine::TinyVocaRu, "tiny-voca-ru"),
        (TtsEngine::XVibePocketTts, "xVibePocketTTS"),
        (TtsEngine::Piper, "Piper TTS"),
        (TtsEngine::KokoroRu, "Kokoro RU"),
        (TtsEngine::QwenRu, "Qwen RU"),
        (TtsEngine::Zonos3Mini, "ZONOS3-Mini"),
    ]
    .into_iter()
    .filter(|(engine, _)| match engine {
        TtsEngine::Silero => cfg!(target_os = "macos"),
        TtsEngine::QwenRu => QWEN_SUPPORTED,
        TtsEngine::Zonos3Mini => ZONOS_SUPPORTED,
        _ => true,
    })
}

fn voice_settings(s: &State, editor: &Editor, p: Palette) -> El {
    if editor.tuning_open
        && editor.values.tts_engine == TtsEngine::Silero
        && let Some(tuning) = editor.values.current_rvc()
    {
        return rvc_controls(s, editor, p, tuning);
    }
    let mut engines = row().w_full().flex_wrap().gap(8.0);
    for (choice, title) in tts_engines() {
        engines = engines.child(button(
            p,
            title,
            title,
            editor.sample.is_none() && editor.importing.is_none(),
            editor.values.tts_engine == choice,
            move |s, tx| {
                s.stop_playback();
                if let Some(editor) = &mut s.editor {
                    if editor.values.tts_engine != choice {
                        tx.instant();
                    }
                    editor.values.tts_engine = choice;
                    if choice == TtsEngine::QwenRu {
                        let selected = voice(&editor.values);
                        if s.voice_ready(selected) {
                            s.warm(selected);
                        }
                    }
                }
            },
        ));
    }
    let speakers = match editor.values.tts_engine {
        TtsEngine::Silero => {
            let has_host = s.profiles.iter().any(|p| p.id == ProfileId::Recording);
            let host = (has_host && editor.values.silero_version == SileroVersion::V56)
                .then_some((SileroVoice::Host, "Ведущий"));
            let choices = host.into_iter().chain(SILERO_SPEAKERS);
            let mut list = col().w_full().gap(8.0).child(speaker_choices(
                p,
                editor.values.silero_voice,
                choices,
                |e, speaker| e.values.silero_voice = speaker,
            ));
            let recordings = s.profiles.iter().filter_map(|profile| match profile.id {
                ProfileId::Custom(id) => Some((SileroVoice::Custom(id), profile.name.as_str())),
                _ => None,
            });
            if editor.values.silero_version == SileroVersion::V56
                && recordings.clone().next().is_some()
            {
                list = list
                    .child(label(
                        "Голоса из библиотеки · OpenVoice",
                        13.0,
                        550.0,
                        p.ink,
                    ))
                    .child(speaker_choices(
                        p,
                        editor.values.silero_voice,
                        recordings,
                        |e, speaker| e.values.silero_voice = speaker,
                    ));
            }
            list = list
                .child(label("Тембр RVC", 13.0, 550.0, p.ink))
                .child(rvc_speakers(p, editor));
            if let Some(tuning) = editor.values.current_rvc() {
                let mode = if tuning == RvcTuning::default() {
                    "Исходный"
                } else if tuning == RvcTuning::LIVELY {
                    "Живее"
                } else {
                    "Свой вариант"
                };
                let source = if tuning.source == RvcSource::Aidar {
                    "Айдар"
                } else {
                    "Евгений"
                };
                list = list.child(
                    row()
                        .w_full()
                        .gap(9.0)
                        .center_y()
                        .flex_wrap()
                        .child(button(
                            p,
                            "rvc-tune",
                            "Настроить тембр",
                            s.rvc_ready,
                            false,
                            |s, tx| {
                                tx.instant();
                                s.stop_playback();
                                if let Some(editor) = &mut s.editor {
                                    editor.tuning_open = true;
                                }
                            },
                        ))
                        .child(label(
                            format!("{mode} · {source} · {:+} полут.", tuning.pitch),
                            12.5,
                            450.0,
                            p.muted,
                        )),
                );
                if !s.rvc_ready {
                    let version = editor.values.silero_version;
                    list = list.child(button(
                        p,
                        "install-rvc",
                        "Установить три голоса RVC · 905 МБ",
                        s.installing.is_none(),
                        true,
                        move |s, _| s.install(Install::Rvc(version)),
                    ));
                }
            }
            if let Some(id) = editor.values.silero_voice.openvoice_profile()
                && s.profiles.iter().any(|profile| profile.id == id)
                && !s.openvoice_ready
            {
                list = list.child(button(
                    p,
                    "install-openvoice",
                    "Установить OpenVoice · 161 МБ",
                    s.installing.is_none(),
                    true,
                    |s, _| s.install(Install::OpenVoice),
                ));
            }
            list
        }
        TtsEngine::Piper => label("Ирина", 13.0, 550.0, p.ink),
        TtsEngine::TinyVocaRu => speaker_choices(
            p,
            editor.values.tiny_voca_ru_voice,
            TINY_VOCA_SPEAKERS,
            |e, speaker| e.values.tiny_voca_ru_voice = speaker,
        ),
        TtsEngine::QwenRu | TtsEngine::XVibePocketTts | TtsEngine::Zonos3Mini => {
            profile_library(s, editor, p)
        }
        TtsEngine::KokoroRu => speaker_choices(
            p,
            editor.values.kokoro_ru_voice,
            KOKORO_RU_SPEAKERS,
            |e, speaker| e.values.kokoro_ru_voice = speaker,
        ),
        TtsEngine::Vosk => speaker_choices(p, editor.values.voice, VOSK_SPEAKERS, |e, speaker| {
            e.values.voice = speaker
        }),
    };
    let selected = voice(&editor.values);
    let sample = if editor.values.supports_smoothing() {
        crate::app::QWEN_SAMPLE
    } else if editor.values.supports_intonation()
        || (editor.values.tts_engine == TtsEngine::Silero && editor.values.silero_voice.is_rvc())
    {
        RVC_SAMPLE
    } else {
        VOICE_SAMPLE
    };
    let library_preview = matches!(
        selected,
        Voice::QwenRu(..)
            | Voice::Zonos3Mini(..)
            | Voice::XVibePocketTts {
                speaker: XVibeVoice::Profile(_)
            }
    );
    let quality_available = editor.values.tts_engine == TtsEngine::Silero
        && editor.values.silero_voice.openvoice_profile().is_none();
    let listen = || {
        button(
            p,
            "voice-preview",
            if s.playing() {
                "Остановить звук"
            } else {
                "Прослушать"
            },
            s.playing() || s.voice_ready(selected),
            false,
            move |s, _| {
                if s.playing() {
                    s.stop_playback();
                } else {
                    s.replay(sample, selected);
                }
            },
        )
    };
    let mut preview = row().w_full().flex_wrap().gap(8.0);
    if !library_preview && !quality_available {
        preview = preview.child(listen());
    }
    preview = preview.child(button(
        p,
        "auto-speak",
        "Автоматическая озвучка",
        true,
        editor.values.auto_speak,
        |s, _| {
            if let Some(editor) = &mut s.editor {
                editor.values.auto_speak = !editor.values.auto_speak;
            }
        },
    ));
    if editor.values.tts_engine == TtsEngine::Silero
        && editor
            .model
            .text
            .trim()
            .trim_start_matches("opencode-go/")
            .starts_with("deepseek-")
    {
        preview = preview.child(button(
            p,
            "silero-stress",
            "Ударения DeepSeek",
            true,
            editor.values.silero_stress,
            |s, _| {
                if let Some(editor) = &mut s.editor {
                    editor.values.silero_stress = !editor.values.silero_stress;
                }
            },
        ));
    }
    let mut panel = col()
        .w_full()
        .gap(14.0)
        .child(label("Модель для русского", 13.0, 550.0, p.ink))
        .child(engines);
    if editor.values.tts_engine == TtsEngine::Silero {
        panel = panel.child(speaker_choices(
            p,
            editor.values.silero_version,
            [
                (SileroVersion::V56, "Silero 5.6"),
                (SileroVersion::V4, "Silero 4.0"),
            ],
            |e, version| select_silero_version(&mut e.values, version),
        ));
    }
    if !matches!(
        editor.values.tts_engine,
        TtsEngine::QwenRu | TtsEngine::XVibePocketTts | TtsEngine::Zonos3Mini
    ) {
        panel = panel.child(label("Голос", 13.0, 550.0, p.ink));
    }
    panel = panel.child(speakers);
    if quality_available {
        let maximum = if editor.values.silero_voice.is_rvc() {
            "Максимальное качество · 40 кГц"
        } else {
            "Максимальное качество · 48 кГц"
        };
        let mut quality = speaker_choices(
            p,
            editor.values.silero_max_quality,
            [(false, "Стандартное · 22,05 кГц"), (true, maximum)],
            |e, enabled| e.values.silero_max_quality = enabled,
        );
        if editor.values.supports_smoothing() {
            quality = quality.child(button(
                p,
                "silero-smooth-eugene",
                "Сгладить дрожание",
                true,
                editor.values.silero_smooth_eugene,
                |s, _| {
                    s.stop_playback();
                    if let Some(editor) = &mut s.editor {
                        editor.values.silero_smooth_eugene = !editor.values.silero_smooth_eugene;
                    }
                },
            ));
        }
        panel = panel.child(quality.child(listen()));
    }
    if let Voice::OpenVoice { source, .. } = selected {
        panel = panel
            .child(label("Исходный диктор", 13.0, 550.0, p.ink))
            .child(
                speaker_choices(p, source, OPENVOICE_SOURCES, |e, source| {
                    e.values.openvoice_source = source;
                })
                .key("openvoice-source-choices"),
            );
    }
    if editor.values.supports_intonation() {
        panel = panel
            .child(label("Интонация", 13.0, 550.0, p.ink))
            .child(speaker_choices(
                p,
                editor.values.intonation(),
                INTONATIONS,
                |e, style| {
                    if e.values.silero_voice.openvoice_profile().is_some() {
                        e.values.openvoice_intonation = style;
                    } else {
                        e.values.silero_intonation = style;
                    }
                },
            ));
    }
    panel.child(preview)
}

fn model_library(s: &State, p: Palette) -> El {
    let mut install = col().w_full().child(line(p));
    for (kind, title, ready) in [
        (Install::GigaAm, "GigaAM RU · распознавание", s.gigaam_ready),
        (Install::Vosk, "Vosk TTS", s.vosk_ready),
        (
            Install::Silero(SileroVersion::V56),
            "Silero TTS 5.6",
            s.silero_ready,
        ),
        (
            Install::Silero(SileroVersion::V4),
            "Silero TTS 4.0",
            s.silero_v4_ready,
        ),
        (Install::Piper, "Piper TTS · Ирина", s.piper_ready),
        (
            Install::TinyVocaRu,
            "tiny-voca-ru · 2 голоса",
            s.tiny_voca_ru_ready,
        ),
        (Install::XVibePocketTts, "xVibePocketTTS", s.xvibe_ready),
        (Install::KokoroRu, "Kokoro RU · 3 голоса", s.kokoro_ru_ready),
        (Install::QwenRu, "Qwen RU · 1.7B · MLX", s.qwen_ru_ready),
        (
            Install::QwenCompact,
            "Qwen Base · 0.6B · голоса из записей",
            s.qwen_compact_ready,
        ),
        (Install::Kokoro, "Kokoro · английский", s.kokoro_ready),
        (Install::Zonos3Mini, "ZONOS3-Mini · Metal", s.zonos_ready),
    ] {
        if (matches!(kind, Install::Silero(_)) && !cfg!(target_os = "macos"))
            || (matches!(kind, Install::QwenRu | Install::QwenCompact) && !QWEN_SUPPORTED)
            || (kind == Install::Zonos3Mini && !ZONOS_SUPPORTED)
        {
            continue;
        }
        let running = s.installing == Some(kind);
        let status = if running {
            "Устанавливаем…"
        } else if ready {
            "Установлена"
        } else {
            "Не установлена"
        };
        let row_icon = if kind == Install::GigaAm { &MIC } else { &WAVE };
        let action = if ready && kind == Install::Kokoro {
            icon_button(
                p,
                "kokoro-preview",
                "Прослушать",
                &PLAY,
                true,
                false,
                |s, _| {
                    s.replay(
                        "Hello! This is Kokoro. Would you like to hear how it sounds in English?",
                        Voice::Kokoro,
                    )
                },
            )
        } else {
            el().size(31.0, 31.0)
        };
        let readiness = if running || ready {
            status_icon(
                if running { &CLOCK } else { &CHECK },
                if running { p.working } else { p.ready },
                status,
            )
        } else {
            icon_button(
                p,
                format!("install-{title}"),
                &format!("Установить {title}"),
                &DOWNLOAD,
                s.installing.is_none(),
                false,
                move |s, _| s.install(kind),
            )
            .size(30.0, 30.0)
        };
        install = install
            .child(
                row()
                    .w_full()
                    .h(48.0)
                    .px(2.0)
                    .center_y()
                    .gap(8.0)
                    .child(glyph(row_icon, 17.0, p.muted))
                    .child(
                        label(title, 13.0, 520.0, p.ink)
                            .grow(1.0)
                            .shrink()
                            .min_w(0.0)
                            .truncate(),
                    )
                    .child(action)
                    .child(readiness),
            )
            .child(line(p));
    }
    install
}

pub fn on_key(s: &mut State, event: &KeyEvent, tx: &mut Tx) -> bool {
    if event.is_command(',') {
        if s.editor.is_none() && !s.busy() {
            show_settings(s, tx, Section::Connection);
        }
    } else if event.is_command('t') && s.editor.is_none() && !s.busy() {
        start_chat(s, tx);
    } else if matches!(event.key, Key::Escape) {
        if s.editor.is_some() {
            return_to_chat(s, tx);
        } else if matches!(s.live.as_ref().map(|l| l.phase), Some(LivePhase::Active)) {
            tx.instant();
            s.toggle_live();
        } else if s.playing() {
            s.stop_playback();
        } else {
            return false;
        }
    } else {
        return false;
    }
    true
}
