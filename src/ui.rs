use crate::profiles::ProfileId;
use crate::speech::Voice;
use rune::{
    Color, Cx, El, Key, KeyEvent, ScrollSpec, TextEdit, TextStyle, Tx, col, el, row, secret_input,
    spacer, text, text_input,
};

use crate::app::{Editor, LivePhase, Recording, Section, State};
use crate::engine::{Install, voice};
use crate::go::Role;
use crate::settings::{
    Intonation, KeySource, KokoroRuVoice, QWEN_SUPPORTED, QwenVoice, Settings, SileroVersion,
    SileroVoice, TtsEngine,
};

#[derive(Clone, Copy)]
struct Palette {
    chrome: Color,
    bg: Color,
    field: Color,
    bubble: Color,
    ink: Color,
    muted: Color,
    border: Color,
    accent: Color,
    on_accent: Color,
    error: Color,
}

impl Palette {
    fn new(dark: bool) -> Self {
        let c = Color::srgb;
        if dark {
            Self {
                chrome: c(0x1c2320),
                bg: c(0x202825),
                field: c(0x27342e),
                bubble: c(0x304c40),
                ink: c(0xebf4ef),
                muted: c(0xb1c4ba),
                border: c(0x3e5449),
                accent: c(0x9bd3ba),
                on_accent: c(0x183a2e),
                error: c(0xffa496),
            }
        } else {
            Self {
                chrome: c(0xecf1ee),
                bg: c(0xfafcfb),
                field: c(0xf0f6f2),
                bubble: c(0xdcece4),
                ink: c(0x172b24),
                muted: c(0x52665c),
                border: c(0xd2e0d7),
                accent: c(0x285e4e),
                on_accent: c(0xffffff),
                error: c(0x9c3932),
            }
        }
    }
}

fn label(value: impl Into<String>, size: f32, weight: f32, color: Color) -> El {
    text(value.into())
        .font(TextStyle::new(size, weight).lh(size * 1.48))
        .color(color)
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
    el().key(key.into())
        .role("button")
        .label(title.clone())
        .focusable(enabled)
        .disabled(!enabled)
        .h(32.0)
        .px(11.0)
        .center()
        .radius(9.0)
        .fill(if primary && enabled {
            p.accent
        } else {
            p.field
        })
        .opacity(if enabled { 1.0 } else { 0.48 })
        .child(label(
            title,
            12.5,
            550.0,
            if primary && enabled {
                p.on_accent
            } else {
                p.ink
            },
        ))
        .on_press(run)
}

fn line(p: Palette) -> El {
    el().w_full().h(1.0).fill(p.border)
}

pub fn view(s: &State, cx: &mut Cx<State>) -> El {
    let p = Palette::new(cx.system_dark());
    let mut tabs = row().center_y().gap(6.0);
    for (index, chat) in s.chats.iter().enumerate() {
        let id = chat.id;
        let active = index == s.active;
        let title = chat.title();
        let select = el()
            .key(format!("select-{id}"))
            .role("button")
            .label(title.clone())
            .disabled(s.busy())
            .focusable(!s.busy())
            .h(30.0)
            .shrink()
            .px(10.0)
            .center()
            .child(label(title, 12.0, if active { 620.0 } else { 450.0 }, p.ink).truncate())
            .on_press(move |s: &mut State, tx: &mut Tx| {
                s.select_chat(id);
                tx.scroll_to_bottom_instant("messages");
            });
        let close = el()
            .key(format!("close-{id}"))
            .role("button")
            .label("Закрыть вкладку")
            .disabled(s.busy())
            .focusable(!s.busy())
            .size(24.0, 26.0)
            .center()
            .child(label("×", 15.0, 500.0, p.muted))
            .on_press(move |s: &mut State| s.close_chat(id));
        tabs = tabs.child(
            row()
                .key(format!("tab-{id}"))
                .center_y()
                .radius(8.0)
                .max_w(190.0)
                .fill(if active { p.bg } else { p.chrome })
                .child(select)
                .child(close),
        );
    }

    let tabbar = row()
        .key("tabbar")
        .w_full()
        .h(44.0)
        .px(14.0)
        .gap(8.0)
        .center_y()
        .fill(p.chrome)
        .child(el().w(if cfg!(target_os = "macos") { 62.0 } else { 0.0 }))
        .child(
            row()
                .key("chat-tabs")
                .center_y()
                .grow(1.0)
                .shrink()
                .scroll_x()
                .child(tabs),
        )
        .child(button(
            p,
            "new-chat",
            "+ Чат",
            !s.busy(),
            false,
            |s, tx| {
                s.new_chat();
                tx.focus("composer", false);
            },
        ));

    let header = row()
        .key("header")
        .w_full()
        .h(49.0)
        .px(18.0)
        .gap(8.0)
        .center_y()
        .child(label("Эфир", 16.0, 720.0, p.ink));
    let header = if s.settings.topic.is_empty() {
        header
    } else {
        header.child(
            label(&s.settings.topic, 12.0, 450.0, p.muted)
                .max_w(270.0)
                .truncate(),
        )
    };
    let header = header
        .child(spacer().grow(1.0))
        .child(button(p, "search", "Поиск", true, false, |s, tx| {
            s.palette = true;
            s.editor = None;
            s.search.clear();
            tx.focus("search-field", false);
        }))
        .child({
            let enabled = s.live.is_none() && matches!(s.recording, Recording::Idle);
            el().key("open-settings")
                .role("button")
                .label("Настройки")
                .focusable(enabled)
                .disabled(!enabled)
                .size(32.0, 32.0)
                .radius(9.0)
                .fill(p.field)
                .opacity(if enabled { 1.0 } else { 0.48 })
                .center()
                .child(label("⚙", 18.0, 500.0, p.ink))
                .on_press(|s: &mut State| s.open_settings(Section::Connection))
        });

    let body = if let Some(editor) = &s.editor {
        settings(s, editor, p)
    } else if s.palette {
        search(s, p)
    } else {
        conversation(s, p)
    };
    col()
        .key("app")
        .w_full()
        .h_full()
        .fill(p.bg)
        .child(tabbar)
        .child(header)
        .child(line(p))
        .child(body)
}

fn conversation(s: &State, p: Palette) -> El {
    let mut messages = col().w_full().max_w(780.0).padding(24.0).gap(23.0);
    for (i, message) in s.chat().messages.iter().enumerate() {
        messages = messages.child(message_row(
            s,
            p,
            &format!("message-{i}"),
            message.role,
            &message.content,
            Some(message.replay_text(voice(&s.settings))),
        ));
    }
    if let Some(reply) = &s.reply {
        let display = reply.display_text();
        messages = messages
            .child(message_row(
                s,
                p,
                "pending-user",
                Role::User,
                &reply.content,
                None,
            ))
            .child(message_row(
                s,
                p,
                "pending-assistant",
                Role::Assistant,
                if display.trim().is_empty() {
                    "Модель готовит ответ…"
                } else {
                    &display
                },
                None,
            ));
    }
    let empty = s.chat().messages.is_empty() && s.reply.is_none();
    let history = if empty {
        col()
            .key("messages")
            .w_full()
            .grow(1.0)
            .center()
            .padding(24.0)
            .child(
                label(
                    "Напишите сообщение или запишите голосовую реплику.",
                    14.0,
                    450.0,
                    p.muted,
                )
                .wrap(),
            )
    } else {
        col()
            .key("messages")
            .w_full()
            .grow(1.0)
            .shrink()
            .items_center()
            .scroll(ScrollSpec { stick_bottom: true })
            .child(messages)
    };

    let draft = text_input(&s.chat().draft, TextStyle::new(15.0, 400.0).lh(23.0))
        .key("composer")
        .label("Сообщение")
        .placeholder("Напишите сообщение…", p.muted)
        .color(p.ink)
        .w_full()
        .h(58.0)
        .padding(3.0)
        .disabled(!s.can_edit())
        .on_edit(|s: &mut State| &mut s.chat_mut().draft)
        .on_submit(State::send);
    let live_label = if s.live.is_some() {
        "Завершить разговор"
    } else {
        "Живой разговор"
    };
    let mic_label = if matches!(s.recording, Recording::Active { .. }) {
        "Стоп"
    } else {
        "Микрофон"
    };
    let record_enabled =
        s.base_ready && (s.can_edit() || matches!(s.recording, Recording::Active { .. }));
    let toolbar = row()
        .w_full()
        .center_y()
        .gap(7.0)
        .child(button(
            p,
            "live-chat",
            live_label,
            s.can_live(),
            s.live.is_some(),
            |s, _| s.toggle_live(),
        ))
        .child(spacer().grow(1.0))
        .child(
            label(&s.settings.model, 11.5, 500.0, p.muted)
                .shrink()
                .truncate(),
        )
        .child(button(
            p,
            "record",
            mic_label,
            record_enabled,
            false,
            |s, _| s.toggle_record(),
        ))
        .child({
            let enabled = s.can_send();
            el().key("send")
                .role("button")
                .label("Отправить сообщение")
                .focusable(enabled)
                .disabled(!enabled)
                .size(32.0, 32.0)
                .radius(16.0)
                .fill(if enabled { p.accent } else { p.border })
                .center()
                .child(label(
                    "↑",
                    17.0,
                    630.0,
                    if enabled { p.on_accent } else { p.muted },
                ))
                .on_press(State::send)
        });

    let status = s.status();
    let mut composer = col()
        .key("composer-area")
        .w_full()
        .max_w(780.0)
        .px(24.0)
        .pb(18.0)
        .gap(7.0);
    if !s.notice.is_empty() {
        composer = composer.child(label(&s.notice, 12.0, 500.0, p.error).wrap());
    }
    if !status.is_empty() || s.playing() || !s.base_ready || !s.current_voice_ready() {
        let mut row = row()
            .w_full()
            .center_y()
            .gap(8.0)
            .child(label(status, 12.0, 480.0, p.muted).wrap().grow(1.0));
        if matches!(s.recording, Recording::Active { .. }) {
            let meter = col().w(80.0).h(5.0).radius(3.0).fill(p.border).child(
                col()
                    .w(80.0 * s.record_level().clamp(0.0, 1.0))
                    .h(5.0)
                    .radius(3.0)
                    .fill(p.ink),
            );
            row = row.child(meter);
        }
        if s.playing() {
            row = row.child(button(
                p,
                "stop-audio",
                "Остановить звук",
                true,
                false,
                |s, _| s.stop_playback(),
            ));
        }
        if (!s.base_ready || !s.current_voice_ready()) && s.installing.is_none() {
            row = row.child(button(
                p,
                "install-models",
                "Установить модели",
                true,
                false,
                |s, _| s.open_settings(Section::Voice),
            ));
        }
        composer = composer.child(row);
    }
    composer = composer.child(
        col()
            .w_full()
            .gap(6.0)
            .padding(11.0)
            .radius(17.0)
            .fill(p.field)
            .border(1.0, p.border)
            .child(draft)
            .child(toolbar),
    );
    if s.key_source == KeySource::Missing && !s.loading_key {
        composer = composer.child(button(
            p,
            "add-key",
            "Добавить ключ OpenCode Go",
            true,
            false,
            |s, _| s.open_settings(Section::Connection),
        ));
    }
    col()
        .w_full()
        .grow(1.0)
        .shrink()
        .items_center()
        .child(history)
        .child(composer)
}

fn message_row(
    s: &State,
    p: Palette,
    key: &str,
    role: Role,
    content: &str,
    replay: Option<&str>,
) -> El {
    if role == Role::User {
        return row().key(key).w_full().justify_end().child(
            col()
                .max_w(560.0)
                .shrink()
                .padding(13.0)
                .radius(17.0)
                .fill(p.bubble)
                .label("Вы")
                .child(label(content, 15.0, 400.0, p.ink).wrap()),
        );
    }
    let mut message = col().key(key).w_full().gap(5.0).label("Эфир").child(
        label(
            content,
            15.0,
            400.0,
            if replay.is_none() { p.muted } else { p.ink },
        )
        .w_full()
        .wrap(),
    );
    if let Some(spoken) = replay.filter(|_| s.current_voice_ready() || s.kokoro_ready) {
        let content = spoken.to_owned();
        message = message.child(row().child(button(
            p,
            format!("play-{key}"),
            "▷ Прослушать",
            s.live.is_none(),
            false,
            move |s, _| s.replay(&content, voice(&s.settings)),
        )));
    }
    message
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
        .h(if multiline { 104.0 } else { 40.0 })
        .padding(9.0)
        .fill(p.field)
        .border(1.0, p.border)
        .radius(8.0)
        .key(key)
        .label(description)
        .placeholder(description, p.muted)
        .color(p.ink)
        .return_inserts_newline(multiline)
        .on_edit_opt(edit);
    col()
        .w_full()
        .gap(5.0)
        .child(label(description, 12.5, 550.0, p.muted))
        .child(field)
}

fn settings(s: &State, e: &Editor, p: Palette) -> El {
    let mut tabs = row().key("settings-tabs").gap(7.0).w_full().center_y();
    for (section, name) in [
        (Section::Connection, "OpenCode Go"),
        (Section::Chat, "Разговор"),
        (Section::Voice, "Звук"),
    ] {
        tabs = tabs.child(button(
            p,
            name,
            name,
            e.sample.is_none() && e.importing.is_none(),
            e.section == section,
            move |s, _| {
                if let Some(editor) = &mut s.editor {
                    editor.section = section;
                }
                s.notice.clear();
            },
        ));
    }
    let content = match e.section {
        Section::Connection => connection(s, e, p),
        Section::Chat => chat_settings(s, e, p),
        Section::Voice => voice_settings(s, e, p),
    };
    let footer = row()
        .gap(9.0)
        .justify_end()
        .child(button(
            p,
            "close-settings",
            "Закрыть",
            !s.saving,
            false,
            |s, _| s.close_settings(),
        ))
        .child(button(
            p,
            "save-settings",
            "Сохранить",
            !s.saving && s.installing.is_none() && e.sample.is_none() && e.importing.is_none(),
            true,
            |s, _| s.save_settings(),
        ));
    let mut sheet = col()
        .w_full()
        .max_w(720.0)
        .gap(17.0)
        .padding(24.0)
        .child(label("Настройки", 22.0, 650.0, p.ink))
        .child(tabs)
        .child(line(p))
        .child(content);
    if !s.notice.is_empty() {
        sheet = sheet.child(label(&s.notice, 13.0, 500.0, p.ink).wrap());
    }
    col()
        .w_full()
        .grow(1.0)
        .shrink()
        .items_center()
        .child(
            col()
                .key("settings")
                .w_full()
                .grow(1.0)
                .shrink()
                .items_center()
                .scroll(ScrollSpec {
                    stick_bottom: false,
                })
                .child(sheet),
        )
        .child(line(p))
        .child(col().w_full().max_w(720.0).px(24.0).py(10.0).child(footer))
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
    col()
        .w_full()
        .gap(10.0)
        .child(label("API-ключ", 13.0, 570.0, p.ink))
        .child(key)
        .child(label(source, 12.0, 450.0, p.muted))
        .child(actions)
}

fn chat_settings(s: &State, editor: &Editor, p: Palette) -> El {
    let mut options = col().w_full().gap(4.0);
    let typed = editor.model.text.to_lowercase();
    let models = s.models.iter().filter(|model| {
        typed == s.settings.model.to_lowercase()
            || model.id.to_lowercase().contains(&typed)
            || model.name.to_lowercase().contains(&typed)
    });
    for model in models {
        let id = model.id.clone();
        options = options.child(button(
            p,
            format!("model-{id}"),
            &model.name,
            true,
            editor.model.text == id,
            move |s, _| {
                if let Some(editor) = &mut s.editor {
                    editor.model = TextEdit::new(&id);
                }
            },
        ));
    }
    let mut form = col()
        .w_full()
        .gap(13.0)
        .child(input(
            p,
            "model",
            "Модель OpenCode Go",
            &editor.model,
            false,
            |s| s.editor.as_mut().map(|e| &mut e.model),
        ))
        .child(row().child(button(
            p,
            "load-models",
            if s.fetching_models {
                "Загружаем…"
            } else {
                "Список моделей"
            },
            !s.fetching_models,
            false,
            |s, _| s.fetch_models(),
        )))
        .child(options);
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

fn speaker_choices<T: Copy + PartialEq + 'static>(
    p: Palette,
    current: T,
    choices: impl IntoIterator<Item = (T, &'static str)>,
    select: fn(&mut Editor, T),
) -> El {
    let mut speakers = row().w_full().flex_wrap().gap(5.0);
    for (speaker, title) in choices {
        speakers = speakers.child(button(
            p,
            format!("speaker-{title}"),
            title,
            true,
            speaker == current,
            move |s, _| {
                s.stop_playback();
                if let Some(editor) = &mut s.editor {
                    select(editor, speaker);
                }
            },
        ));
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
                .child(button(p,"sample-preview",if s.playing() {"Остановить"} else {"▷ Фрагмент"}, true,false, |s,_| s.audition_sample())))
            .child(input(p,"sample-name","Название голоса",&sample.name,false,|s| Some(&mut s.editor.as_mut()?.sample.as_mut()?.name)))
            .child(input(p,"sample-text","Точные слова из записи",&sample.transcript,true,|s| Some(&mut s.editor.as_mut()?.sample.as_mut()?.transcript)))
            .child(label(if sample.transcript.text.is_empty() {"Впишите слова из фрагмента вручную. Для автоматической расшифровки нужен GigaAM."} else {"Прослушайте фрагмент и исправьте ошибки в расшифровке."},12.5,450.0,p.muted).wrap())
            .child(row().w_full().flex_wrap().gap(8.0).justify_end()
                .child(button(p,"sample-cancel","Отмена",true,false,|s,_| {
                    s.stop_playback();
                    if let Some(e)=&mut s.editor {e.sample=None;e.profile_message.clear();}
                }))
                .child(button(p,"sample-add","Добавить в библиотеку",!sample.name.text.trim().is_empty() && !sample.transcript.text.trim().is_empty(),true,|s,_|s.add_sample())));
    }
    list=list.child(row().w_full().center_y().gap(8.0)
        .child(label("Библиотека голосов",15.0,620.0,p.ink).grow(1.0))
        .child(button(p,"import-voice","+ Добавить голос",!s.saving,false,choose_recording)))
        .child(label("Из аудио или видео берём до 15 секунд с начала. Лучше всего подходит чистая речь одного человека.",12.5,450.0,p.muted).wrap());
    for profile in &s.profiles {
        let id = profile.id;
        let key = id.key();
        let selected = e.values.qwen_ru_profile == id;
        let playing = s.previewing(id);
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
                            e.values.qwen_ru_profile = id;
                            e.removing = None;
                            e.profile_message.clear();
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
            let original = match id {
                ProfileId::Eugene => Some(SileroVoice::Eugene),
                ProfileId::Aidar => Some(SileroVoice::Aidar),
                ProfileId::Xenia => Some(SileroVoice::Xenia),
                ProfileId::Baya => Some(SileroVoice::Baya),
                ProfileId::Recording => Some(SileroVoice::Host),
                ProfileId::Custom(_) => None,
            };
            let version = if id != ProfileId::Recording
                && s.silero_v4_ready
                && (!s.silero_ready || e.values.silero_version == SileroVersion::V4)
            {
                SileroVersion::V4
            } else {
                SileroVersion::V56
            };
            if let Some(speaker) =
                original.filter(|_| s.silero_ready || version == SileroVersion::V4)
            {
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
            item = item.child(button(
                p,
                format!("listen-{key}"),
                if playing {
                    "Остановить"
                } else {
                    "▷ Слушать"
                },
                s.qwen_ru_ready,
                false,
                move |s, _| {
                    if s.previewing(id) {
                        s.stop_playback();
                    } else {
                        s.replay(VOICE_SAMPLE, Voice::QwenRu(id));
                    }
                },
            ));
        }
        list = list.child(item);
    }
    if !s.qwen_ru_ready {
        list = list.child(button(
            p,
            "install-library",
            "Установить Qwen RU",
            s.installing.is_none(),
            true,
            |s, _| s.install(Install::QwenRu),
        ));
    }
    list
}

fn voice_settings(s: &State, editor: &Editor, p: Palette) -> El {
    let mut engines = row().w_full().flex_wrap().gap(8.0);
    for (choice, title) in [
        (TtsEngine::Vosk, "Vosk TTS"),
        (TtsEngine::Silero, "Silero TTS"),
        (TtsEngine::KokoroRu, "Kokoro RU"),
        (TtsEngine::Qwen, "Qwen3-TTS"),
        (TtsEngine::QwenRu, "Qwen RU"),
    ] {
        if (choice == TtsEngine::Silero && !cfg!(target_os = "macos"))
            || (matches!(choice, TtsEngine::Qwen | TtsEngine::QwenRu) && !QWEN_SUPPORTED)
        {
            continue;
        }
        engines = engines.child(button(
            p,
            title,
            title,
            editor.sample.is_none() && editor.importing.is_none(),
            editor.values.tts_engine == choice,
            move |s, _| {
                s.stop_playback();
                if let Some(editor) = &mut s.editor {
                    editor.values.tts_engine = choice;
                    if choice == TtsEngine::QwenRu && s.qwen_ru_ready {
                        let profile = editor.values.qwen_ru_profile;
                        s.warm(Voice::QwenRu(profile));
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
            let choices = host.into_iter().chain([
                (SileroVoice::Xenia, "Xenia"),
                (SileroVoice::Kseniya, "Kseniya"),
                (SileroVoice::Baya, "Бая"),
                (SileroVoice::Aidar, "Айдар"),
                (SileroVoice::Eugene, "Евгений"),
            ]);
            let mut list = col().w_full().gap(8.0).child(speaker_choices(
                p,
                editor.values.silero_voice,
                choices,
                |e, speaker| e.values.silero_voice = speaker,
            ));
            if editor.values.silero_voice == SileroVoice::Host {
                let info = if !has_host {
                    "Не найден образец «Ведущего». Выберите другой голос."
                } else {
                    "Silero задаёт интонацию, а OpenVoice переносит тембр из записи «Ведущего». Всё работает на этом Mac."
                };
                list = list.child(label(info, 12.5, 450.0, p.muted).wrap());
                if has_host && !s.openvoice_ready {
                    list = list.child(button(
                        p,
                        "install-host",
                        "Установить OpenVoice · 161 МБ",
                        s.installing.is_none(),
                        true,
                        |s, _| s.install(Install::OpenVoice),
                    ));
                }
            }
            list
        }
        TtsEngine::KokoroRu => speaker_choices(
            p,
            editor.values.kokoro_ru_voice,
            [
                (KokoroRuVoice::Sveta, "Света"),
                (KokoroRuVoice::Masha, "Маша"),
                (KokoroRuVoice::Dima, "Дима"),
            ],
            |e, speaker| e.values.kokoro_ru_voice = speaker,
        ),
        TtsEngine::QwenRu => profile_library(s, editor, p),
        TtsEngine::Qwen => speaker_choices(
            p,
            editor.values.qwen_voice,
            [
                (QwenVoice::Vivian, "Vivian"),
                (QwenVoice::Ryan, "Ryan"),
                (QwenVoice::Serena, "Serena"),
                (QwenVoice::Aiden, "Aiden"),
                (QwenVoice::UncleFu, "Uncle Fu"),
                (QwenVoice::OnoAnna, "Ono Anna"),
                (QwenVoice::Sohee, "Sohee"),
                (QwenVoice::Eric, "Eric"),
                (QwenVoice::Dylan, "Dylan"),
            ],
            |e, speaker| e.values.qwen_voice = speaker,
        ),
        TtsEngine::Vosk => speaker_choices(
            p,
            editor.values.voice,
            [
                (0, "Голос 1"),
                (1, "Голос 2"),
                (2, "Голос 3"),
                (3, "Голос 4"),
                (4, "Голос 5"),
            ],
            |e, speaker| e.values.voice = speaker,
        ),
    };
    let selected = voice(&editor.values);
    let sample = if editor.values.supports_intonation() {
        "Ты помнишь тот дом у моря? Мы приехали туда не летом, а ‹осенью›."
    } else {
        VOICE_SAMPLE
    };
    let library = editor.values.tts_engine == TtsEngine::QwenRu;
    let mut preview = row().w_full().flex_wrap().gap(8.0);
    if !library {
        preview = preview.child(button(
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
        ));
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
    let mut install = col().w_full().gap(7.0);
    for (kind, title, ready) in [
        (Install::Base, "GigaAM RU и Vosk TTS", s.base_ready),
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
        (Install::KokoroRu, "Kokoro RU · 3 голоса", s.kokoro_ru_ready),
        (Install::Qwen, "Qwen3-TTS · 0.6B · MLX", s.qwen_ready),
        (Install::QwenRu, "Qwen RU · 1.7B · MLX", s.qwen_ru_ready),
        (Install::Kokoro, "Kokoro · английский", s.kokoro_ready),
    ] {
        if (matches!(kind, Install::Silero(_)) && !cfg!(target_os = "macos"))
            || (kind == Install::Qwen && !QWEN_SUPPORTED)
            || (kind == Install::QwenRu && !QWEN_SUPPORTED)
        {
            continue;
        }
        install = install.child(
            row()
                .w_full()
                .center_y()
                .gap(8.0)
                .child(label(title, 13.0, 550.0, p.ink).grow(1.0))
                .child(if ready && kind == Install::Kokoro {
                    button(
                        p,
                        "kokoro-preview",
                        "Прослушать",
                        true,
                        false,
                        |s, _| {
                            s.replay(
                                "Hello! This is Kokoro. Would you like to hear how it sounds in English?",
                                crate::speech::Voice::Kokoro,
                            )
                        },
                    )
                } else if ready {
                    label("Установлен", 12.0, 450.0, p.muted)
                } else {
                    button(
                        p,
                        format!("install-{title}"),
                        "Установить",
                        s.installing.is_none(),
                        false,
                        move |s, _| s.install(kind),
                    )
                }),
        );
    }
    if s.installing.is_some() {
        install = install.child(label(&s.progress, 12.0, 500.0, p.muted));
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
            |e, version| {
                e.values.silero_version = version;
                if version == SileroVersion::V4 && e.values.silero_voice == SileroVoice::Host {
                    e.values.silero_voice = SileroVoice::Eugene;
                }
            },
        ));
    }
    if !library {
        panel = panel.child(label("Голос", 13.0, 550.0, p.ink));
    }
    panel = panel.child(speakers);
    if editor.values.supports_intonation() {
        panel = panel
            .child(label("Интонация", 13.0, 550.0, p.ink))
            .child(speaker_choices(
                p,
                editor.values.silero_intonation,
                [
                    (Intonation::Neutral, "Обычная"),
                    (Intonation::Conversational, "Разговорная"),
                    (Intonation::Expressive, "Выразительная"),
                ],
                |e, style| e.values.silero_intonation = style,
            ));
    }
    panel
        .child(preview)
        .child(line(p))
        .child(label("Локальные модели", 14.0, 600.0, p.ink))
        .child(install)
}

fn search(s: &State, p: Palette) -> El {
    let search = text_input(&s.search, TextStyle::new(15.0, 500.0))
        .key("search-field")
        .label("Поиск и команды")
        .placeholder("Введите команду или название чата", p.muted)
        .color(p.ink)
        .padding(10.0)
        .w_full()
        .h(42.0)
        .radius(9.0)
        .fill(p.field)
        .on_edit(|s: &mut State| &mut s.search);
    let query = s.search.text.to_lowercase();
    let mut panel = col()
        .w_full()
        .max_w(620.0)
        .padding(24.0)
        .gap(8.0)
        .child(search)
        .child(
            row()
                .w_full()
                .gap(6.0)
                .child(button(
                    p,
                    "palette-new",
                    "Новый чат",
                    !s.busy(),
                    false,
                    |s, tx| {
                        s.palette = false;
                        s.new_chat();
                        tx.focus("composer", false);
                    },
                ))
                .child(button(
                    p,
                    "palette-settings",
                    "Настройки",
                    s.live.is_none(),
                    false,
                    |s, _| {
                        s.open_settings(Section::Connection);
                    },
                ))
                .child(spacer().grow(1.0))
                .child(button(
                    p,
                    "palette-close",
                    "Закрыть",
                    true,
                    false,
                    |s, _| s.palette = false,
                )),
        );
    for chat in &s.chats {
        let title = chat.title();
        if !title.to_lowercase().contains(&query) {
            continue;
        }
        let id = chat.id;
        panel = panel.child(row().child(button(
            p,
            format!("search-{id}"),
            title,
            !s.busy(),
            false,
            move |s, tx| {
                s.palette = false;
                s.select_chat(id);
                tx.scroll_to_bottom_instant("messages");
            },
        )));
    }
    col()
        .w_full()
        .grow(1.0)
        .shrink()
        .items_center()
        .scroll(ScrollSpec {
            stick_bottom: false,
        })
        .child(panel)
}

pub fn on_key(s: &mut State, event: &KeyEvent, tx: &mut Tx) -> bool {
    if event.is_command('p') && event.mods.shift && s.editor.is_none() {
        s.palette = !s.palette;
        s.search.clear();
        if s.palette {
            tx.focus("search-field", false);
        }
    } else if event.is_command(',') {
        s.open_settings(Section::Connection);
    } else if event.is_command('t') && s.editor.is_none() {
        s.new_chat();
        tx.focus("composer", false);
    } else if matches!(event.key, Key::Escape) {
        if s.editor.is_some() {
            s.close_settings();
        } else if s.palette {
            s.palette = false;
        } else if matches!(s.live.as_ref().map(|l| l.phase), Some(LivePhase::Active)) {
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
