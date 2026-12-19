mod icons;
mod live_panel;

pub const LIVE_WAVE: &str = include_str!("ui/live_wave.wgsl");

use self::icons::*;
use rune::{
    Color, Cx, El, Icon, Key, KeyEvent, ScrollSpec, TextEdit, TextStyle, Tx, col, el, icon, row,
    secret_input, spacer, text, text_input,
};
use rune_kit_core::{Dialog, Kit, Progress as ProgressBar, ScrollBar, ScrollBarStyle};

use crate::app::{InstallStatus, Installation, InstructionsEditor, LivePhase, Recording, State};
use crate::credentials::KeySource;
use crate::engine::Install;
use crate::go::Role;
use crate::speech::Progress;

const CONTENT_WIDTH: f32 = 620.0;
const CHAT_INSET: f32 = 16.0;
const COMPOSER_DRAFT_HEIGHT: f32 = 68.0;
const COMPOSER_TOOLBAR_HEIGHT: f32 = 46.0;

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

pub fn view(s: &State, cx: &mut Cx<State>) -> El {
    let p = Palette::herdr();
    let chat = col()
        .key("app")
        .w_full()
        .h_full()
        .fill(p.bg)
        .child(titlebar(s, p))
        .child(line(p))
        .child(chat_tabs(s, p))
        .child(line(p))
        .child(conversation(s, p, cx.system_reduced_motion()));
    if let Some(editor) = &s.instructions_editor {
        let mut layer = Vec::new();
        let body = col()
            .w_full()
            .gap(8.0)
            .child(go_key_field(s, editor, p))
            .child(instruction_field(
                p,
                "general-instructions",
                "Во всех разговорах",
                "",
                &editor.general,
                |s| {
                    s.instructions_editor
                        .as_mut()
                        .map(|editor| &mut editor.general)
                },
            ))
            .child(instruction_field(
                p,
                "live-instructions",
                "Дополнительно в живом разговоре",
                "",
                &editor.live,
                |s| {
                    s.instructions_editor
                        .as_mut()
                        .map(|editor| &mut editor.live)
                },
            ))
            .child(instruction_field(
                p,
                "company-context",
                "Дополнительная информация",
                "Например, чем занимается компания",
                &editor.context,
                |s| {
                    s.instructions_editor
                        .as_mut()
                        .map(|editor| &mut editor.context)
                },
            ));
        let body = body.children(
            s.installation
                .as_ref()
                .map(|item| installation_status(item, p)),
        );
        let body = if editor.error.is_empty() {
            body
        } else {
            body.child(label(editor.error.as_str(), 12.5, 500.0, p.error).wrap())
        };
        let header = row()
            .key("instructions-header")
            .w_full()
            .h(46.0)
            .px(CHAT_INSET)
            .center_y()
            .gap(6.0)
            .child(el().w(if cfg!(target_os = "macos") { 59.0 } else { 0.0 }))
            .child(label("Инструкции и доступ", 14.0, 650.0, p.ink))
            .child(spacer().grow(1.0))
            .child(icon_button(
                p,
                "close-instructions",
                "Закрыть инструкции",
                &CLOSE,
                true,
                false,
                |s, _| s.instructions_editor = None,
            ));
        Dialog::new("instructions", "Инструкции и доступ")
            .open(true)
            .width(cx.window_width())
            .height(cx.window_height())
            .layer_margin(0.0)
            .header(false)
            .click_outside(false)
            .content_key("instructions-screen")
            .focus_return("open-instructions")
            .on_close(|s: &mut State| s.instructions_editor = None)
            .child(header)
            .child(line(p))
            .child(
                col()
                    .w_full()
                    .h(0.0)
                    .grow(1.0)
                    .shrink()
                    .items_center()
                    .scroll(ScrollSpec::default())
                    .child(body.max_w(CONTENT_WIDTH).px(CHAT_INSET).py(CHAT_INSET))
                    .scroll_bar_styled(p.scrollbar()),
            )
            .footer(
                row()
                    .w_full()
                    .gap(6.0)
                    .center_y()
                    .px(14.0)
                    .py(6.0)
                    .child(button(
                        p,
                        "reset-instructions",
                        "Сбросить стиль",
                        true,
                        false,
                        |s, _| s.reset_instructions(),
                    ))
                    .child(spacer().grow(1.0))
                    .child(button(
                        p,
                        "save-instructions",
                        "Сохранить инструкции",
                        true,
                        true,
                        |s, _| s.save_instructions(),
                    )),
            )
            .build(&Kit::neutral(true), &mut layer);
        el().w_full().h_full().child(chat).children(layer)
    } else {
        el().w_full().h_full().child(chat)
    }
}

fn go_key_field(s: &State, editor: &InstructionsEditor, p: Palette) -> El {
    let field = secret_input(&editor.key, TextStyle::new(13.5, 400.0))
        .key("go-key")
        .label("API-ключ OpenCode Go")
        .placeholder(
            if s.key_source == KeySource::Missing {
                "Введите API-ключ"
            } else {
                "Ключ настроен"
            },
            p.muted,
        )
        .color(p.ink)
        .h(34.0)
        .grow(1.0)
        .shrink()
        .min_w(0.0)
        .padding(8.0)
        .radius(8.0)
        .fill(p.field)
        .border(1.0, p.border)
        .disabled(s.key_saving)
        .on_secret_edit_opt(|s: &mut State| {
            s.instructions_editor.as_mut().map(|editor| &mut editor.key)
        });
    let mut section = col()
        .w_full()
        .gap(5.0)
        .child(label("API-ключ OpenCode Go", 12.5, 550.0, p.ink))
        .child(
            row()
                .w_full()
                .gap(6.0)
                .center_y()
                .child(field)
                .child(button(
                    p,
                    "save-go-key",
                    if s.key_saving {
                        "Сохраняем…"
                    } else {
                        "Сохранить ключ"
                    },
                    !s.key_saving && !editor.key.is_empty(),
                    false,
                    |s, _| s.save_go_key(),
                )),
        );
    if !editor.key_error.is_empty() {
        section = section.child(label(editor.key_error.as_str(), 12.5, 500.0, p.error).wrap());
    }
    section
}

fn instruction_field(
    p: Palette,
    key: &'static str,
    title: &'static str,
    placeholder: &'static str,
    draft: &TextEdit,
    edit: impl Fn(&mut State) -> Option<&mut TextEdit> + 'static,
) -> El {
    col()
        .w_full()
        .gap(5.0)
        .child(label(title, 12.5, 550.0, p.ink))
        .child(
            col()
                .w_full()
                .h(100.0)
                .radius(8.0)
                .fill(p.field)
                .border(1.0, p.border)
                .focus_ring_for(key, 1.0, -1.0, p.accent)
                .scroll(ScrollSpec::default())
                .child(
                    text_input(draft, TextStyle::new(13.5, 400.0).lh(20.0))
                        .key(key)
                        .label(title)
                        .placeholder(placeholder, p.muted)
                        .color(p.ink)
                        .caret_color(p.accent)
                        .selection_color(p.accent_bg)
                        .w_full()
                        .min_h(98.0)
                        .padding(9.0)
                        .wrap_anywhere()
                        .return_inserts_newline(true)
                        .reveal_caret_on_focus(true)
                        .on_edit_opt(edit),
                )
                .scroll_bar_styled(p.scrollbar()),
        )
}

fn titlebar(s: &State, p: Palette) -> El {
    row()
        .key("titlebar")
        .w_full()
        .h(46.0)
        .px(16.0)
        .center_y()
        .gap(5.0)
        .fill(p.chrome)
        .child(el().w(if cfg!(target_os = "macos") { 59.0 } else { 0.0 }))
        .child(glyph(&WAVE, 17.0, p.accent))
        .child(label("Эфир", 14.0, 650.0, p.ink))
        .child(spacer().grow(1.0))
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
            "open-instructions",
            "Инструкции и доступ",
            &INSTRUCTIONS,
            true,
            false,
            |s, tx| {
                s.open_instructions();
                let field = if s.key_source == KeySource::Missing {
                    "go-key"
                } else {
                    "general-instructions"
                };
                tx.focus(field, false);
            },
        ))
}

fn start_chat(s: &mut State, tx: &mut Tx) {
    tx.instant();
    s.new_chat();
    tx.scroll_to_instant("composer-scroll", 0.0, 0.0);
    tx.focus("composer", false);
}

fn chat_tab(s: &State, p: Palette, index: usize) -> El {
    let chat = &s.chats[index];
    let id = chat.id;
    let active = index == s.active;
    let title = chat.title();
    let select = row()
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
    row()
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
        )
        .max_w(178.0)
}

fn chat_tabs(s: &State, p: Palette) -> El {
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
                .children((0..s.chats.len()).map(|index| chat_tab(s, p, index))),
        )
}

fn conversation(s: &State, p: Palette, reduce_motion: bool) -> El {
    let inset = CHAT_INSET;
    let mut messages = col()
        .w_full()
        .max_w(CONTENT_WIDTH)
        .px(inset)
        .pt(18.0)
        .pb(16.0)
        .gap(16.0);
    let history = &s.chat().messages;
    for (i, message) in history.iter().enumerate() {
        messages = messages.child(message_row(s, p, i, message.role, &message.content, true));
    }
    if let Some(reply) = &s.reply {
        messages = messages
            .child(message_row(
                s,
                p,
                history.len(),
                Role::User,
                &reply.content,
                false,
            ))
            .child(message_row(
                s,
                p,
                history.len() + 1,
                Role::Assistant,
                reply.display_text(),
                false,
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
        .w_full()
        .h(0.0)
        .grow(1.0)
        .shrink()
        .items_center()
        .child(transcript);
    let panel = if s.live.is_none() {
        panel.child(setup_status(s, p, inset))
    } else {
        panel
    };
    if let Some(live) = &s.live {
        panel.child(live_panel::view(s, live, p, inset, reduce_motion))
    } else {
        panel.child(composer(s, p, inset))
    }
}

fn empty_chat(p: Palette) -> El {
    col()
        .w_full()
        .max_w(CONTENT_WIDTH)
        .px(18.0)
        .gap(10.0)
        .items_center()
        .child(glyph(&WAVE, 24.0, p.accent))
        .child(label("Напишите или запишите реплику", 14.0, 420.0, p.muted).wrap())
}

fn setup_status(s: &State, p: Palette, inset: f32) -> El {
    let missing_key = !s.loading_key && s.key_source == KeySource::Missing;
    if !missing_key && s.zonos_ready && s.gigaam_ready && s.installation.is_none() {
        return el();
    }
    let mut panel = col().w_full().max_w(CONTENT_WIDTH).px(inset).gap(6.0);
    if missing_key {
        panel = panel.child(
            label(
                "Добавьте API-ключ OpenCode Go в окне «Инструкции и доступ».",
                12.5,
                500.0,
                p.error,
            )
            .wrap(),
        );
    }
    if let Some(installation) = &s.installation {
        panel = panel.child(installation_status(installation, p));
        if !matches!(installation.status, InstallStatus::Finished(_)) {
            return panel;
        }
    }
    if s.zonos_ready && s.gigaam_ready {
        return panel;
    }
    let mut actions = row().gap(6.0);
    if !s.zonos_ready {
        actions = actions.child(button(
            p,
            "install-voice",
            "Установить озвучку",
            !s.busy(),
            false,
            |s, _| s.install(Install::Zonos3Mini),
        ));
    }
    if !s.gigaam_ready {
        actions = actions.child(button(
            p,
            "install-recognition",
            "Установить распознавание",
            !s.busy(),
            false,
            |s, _| s.install(Install::GigaAm),
        ));
    }
    if !s.notice.is_empty() {
        panel = panel.child(label(s.notice.as_str(), 12.5, 500.0, p.error).wrap());
    }
    panel.child(actions)
}

fn installation_status(installation: &Installation, p: Palette) -> El {
    let name = match installation.kind {
        Install::Zonos3Mini => "ZONOS3‑Mini",
        Install::GigaAm => "GigaAM RU",
    };
    let (symbol, tint, status, percent) = match &installation.status {
        InstallStatus::Preparing => (&DOWNLOAD, p.accent, "Подготовка к загрузке…", None),
        InstallStatus::Working(Progress::Downloading(percent)) => {
            (&DOWNLOAD, p.accent, "Загрузка модели", Some(*percent))
        }
        InstallStatus::Working(Progress::Checking) => {
            (&DOWNLOAD, p.accent, "Проверка модели…", None)
        }
        InstallStatus::Finished(Ok(())) => (&CHECK, p.ready, "Модель установлена", None),
        InstallStatus::Finished(Err(_)) => (&ALERT, p.error, "Не удалось установить модель", None),
    };
    let mut header = row()
        .w_full()
        .h(28.0)
        .center_y()
        .gap(7.0)
        .child(glyph(symbol, 15.0, tint))
        .child(label(name, 13.0, 620.0, p.ink))
        .child(spacer().grow(1.0));
    if let Some(percent) = percent {
        header = header.child(label(format!("{percent}%"), 13.0, 600.0, p.ink));
    } else if matches!(installation.status, InstallStatus::Finished(_)) {
        header = header.child(
            icon_button(
                p,
                "dismiss-installation",
                "Закрыть уведомление",
                &CLOSE,
                true,
                false,
                |s, _| s.installation = None,
            )
            .size(26.0, 26.0),
        );
    }
    let card = col()
        .key("model-installation")
        .w_full()
        .px(10.0)
        .py(7.0)
        .gap(4.0)
        .radius(8.0)
        .fill(p.field)
        .child(header)
        .child(
            label(
                status,
                12.5,
                480.0,
                if matches!(installation.status, InstallStatus::Finished(Err(_))) {
                    p.error
                } else {
                    p.muted
                },
            )
            .wrap(),
        );
    match &installation.status {
        InstallStatus::Finished(Err(error)) => {
            card.child(label(error, 12.0, 420.0, p.muted).wrap())
        }
        InstallStatus::Finished(Ok(())) => card,
        _ => card.child(
            ProgressBar::new(percent.map(|value| f32::from(value) / 100.0))
                .height(5.0)
                .color(p.accent)
                .track_color(p.border)
                .build(&Kit::neutral(true))
                .label(format!("{name}. {status}"))
                .key("model-progress"),
        ),
    }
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
    let (symbol, tint, caption) = if !s.notice.is_empty() {
        (&ALERT, p.error, s.notice.as_str())
    } else {
        let (symbol, tint) = match s.recording {
            Recording::Active { .. } => (&DOT, p.error),
            Recording::Starting => (&CLOCK, p.working),
            Recording::Recognizing => (&TRANSCRIBE, p.working),
            Recording::Idle if s.is_speaking() => (&SOUND, p.accent),
            Recording::Idle if s.reply.is_some() || s.playing() => (&CLOCK, p.working),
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
            "Готовим озвучку…"
        };
        (symbol, tint, caption)
    };
    status_icon(symbol, tint, caption).key("composer-status")
}

fn markdown_body(content: &str, p: Palette) -> El {
    use pulldown_cmark::{Event, Options, Parser, Tag, TagEnd};
    let mut result = col().w_full().gap(8.0);
    let mut buffer = String::new();
    let mut heading = false;
    let mut code = false;
    let mut quote = false;
    let mut lists: Vec<Option<u64>> = Vec::new();
    for event in Parser::new_ext(
        content,
        Options::ENABLE_STRIKETHROUGH | Options::ENABLE_TABLES | Options::ENABLE_TASKLISTS,
    ) {
        match event {
            Event::Start(Tag::Heading { .. }) => heading = true,
            Event::Start(Tag::CodeBlock(_)) => code = true,
            Event::Start(Tag::BlockQuote(_)) => quote = true,
            Event::Start(Tag::List(start)) => lists.push(start),
            Event::Start(Tag::Item) => {
                if let Some(number) = lists.last_mut() {
                    match number {
                        Some(n) => {
                            buffer.push_str(&format!("{}. ", n));
                            *n += 1;
                        }
                        None => buffer.push_str("•  "),
                    }
                }
            }
            Event::Text(value)
            | Event::Code(value)
            | Event::Html(value)
            | Event::InlineHtml(value) => buffer.push_str(&value),
            Event::SoftBreak | Event::HardBreak => buffer.push('\n'),
            Event::TaskListMarker(checked) => {
                buffer.push_str(if checked { "☑ " } else { "☐ " })
            }
            Event::Rule => buffer.push_str("────────────"),
            Event::End(end) => {
                let flush = matches!(
                    end,
                    TagEnd::Paragraph
                        | TagEnd::Heading(_)
                        | TagEnd::CodeBlock
                        | TagEnd::Item
                        | TagEnd::TableRow
                );
                if flush && !buffer.trim().is_empty() {
                    let style = if heading {
                        TextStyle::new(19.0, 650.0).lh(27.0)
                    } else {
                        TextStyle::new(15.0, 400.0).lh(22.0)
                    };
                    let content = text(buffer.trim_end().to_owned())
                        .font(style)
                        .color(if quote { p.muted } else { p.ink })
                        .wrap_anywhere()
                        .selectable(true);
                    result = if code {
                        result.child(
                            col()
                                .w_full()
                                .px(14.0)
                                .py(10.0)
                                .radius(8.0)
                                .fill(p.bubble)
                                .border(1.0, p.border)
                                .child(content),
                        )
                    } else {
                        result.child(content)
                    };
                    buffer.clear();
                }
                match end {
                    TagEnd::Heading(_) => heading = false,
                    TagEnd::CodeBlock => code = false,
                    TagEnd::BlockQuote(_) => quote = false,
                    TagEnd::List(_) => {
                        lists.pop();
                    }
                    _ => {}
                }
            }
            _ => {}
        }
    }
    if !buffer.trim().is_empty() {
        result = result.child(
            text(buffer)
                .font(TextStyle::new(15.0, 400.0).lh(22.0))
                .color(p.ink)
                .wrap_anywhere()
                .selectable(true),
        );
    }
    result
}

fn message_row(
    s: &State,
    p: Palette,
    index: usize,
    role: Role,
    content: &str,
    complete: bool,
) -> El {
    let key = format!("message-{index}");
    let body = text(content)
        .font(TextStyle::new(15.0, 400.0).lh(22.0))
        .color(p.ink)
        .wrap_anywhere()
        .selectable(true);
    if role == Role::User {
        return row().key(key).w_full().pl(38.0).justify_end().child(
            col()
                .max_w(440.0)
                .shrink()
                .px(12.0)
                .py(7.0)
                .radius(12.0)
                .fill(p.bubble)
                .label("Вы")
                .child(body),
        );
    }

    let idle = s.live.is_none() && matches!(s.recording, Recording::Idle);
    let mut actions = row()
        .key(format!("message-actions-{index}"))
        .h(26.0)
        .center_y()
        .gap(2.0);
    if complete {
        actions = actions.group_opacity(0.0, 1.0);
        let active = s.replaying_message(index);
        actions = actions.child(
            icon_button(
                p,
                format!("replay-{index}"),
                if active {
                    "Остановить звук"
                } else {
                    "Прослушать · Диктор 1"
                },
                if active { &STOP } else { &PLAY },
                idle && s.zonos_ready,
                active,
                move |s, _| {
                    if s.replaying_message(index) {
                        s.stop_playback();
                    } else {
                        s.replay_message(index);
                    }
                },
            )
            .size(26.0, 26.0),
        );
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
            .size(26.0, 26.0),
        );
    } else {
        actions = actions.child(
            el().size(26.0, 26.0)
                .center()
                .label("Модель готовит ответ")
                .help("Модель готовит ответ")
                .child(glyph(&MORE, 17.0, p.accent)),
        );
    }
    let mut message = col()
        .key(key)
        .role("group")
        .hover_group()
        .label("Эфир")
        .w_full()
        .pr(24.0)
        .gap(2.0);
    if !content.is_empty() {
        message = message.child(markdown_body(content, p));
    }
    message.child(actions)
}

pub fn on_key(s: &mut State, event: &KeyEvent, tx: &mut Tx) -> bool {
    if s.instructions_editor.is_some() {
        return false;
    }
    if event.is_command('t') && !s.busy() {
        start_chat(s, tx);
    } else if matches!(event.key, Key::Escape) {
        if matches!(s.live.as_ref().map(|l| l.phase), Some(LivePhase::Active)) {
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
