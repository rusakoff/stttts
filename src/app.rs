use crate::profiles::{self, Profile, ProfileId, Sample};
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant};

use rune::{
    AudioClip, AudioClipPlayer, AudioOutput, AudioOutputSpec, AudioOutputState, SampleFormat,
    SecretInput, TextEdit, Tx, Waker,
};
use tokio::runtime::Runtime;
use tokio::task::JoinHandle;
use uuid::Uuid;

use crate::engine::{Engine, Event, Events, Install, voice};
use crate::go::{Message, Model, Role};
use crate::live_voice::PauseHint;
use crate::sentences::{
    PASSAGE_CHAR_LIMIT, Sentences, SpeechHints, is_english_text, take_passage, take_with_followup,
};
use crate::settings::{
    Intonation, KeySource, QwenSize, Settings, SileroVersion, TtsEngine, XVibeVoice,
};
use crate::speech::Voice;

pub const MODELS_INSTALLED: &str = "Модели установлены.";

// Keep pronunciation local. Only content is included in subsequent Go requests.
pub struct ChatMessage {
    pub role: Role,
    pub content: String,
    spoken: Option<String>,
}

impl ChatMessage {
    fn new(role: Role, text: String, hints: SpeechHints) -> Self {
        let (content, spoken) = match hints.chat_text(&text) {
            std::borrow::Cow::Borrowed(_) => (text, None),
            std::borrow::Cow::Owned(clean) => (clean, Some(text)),
        };
        Self {
            role,
            content,
            spoken,
        }
    }

    pub fn replay_text(&self, voice: Voice) -> &str {
        if voice.is_silero() {
            self.spoken.as_deref().unwrap_or(&self.content)
        } else {
            &self.content
        }
    }
}

pub struct Chat {
    pub id: Uuid,
    pub messages: Vec<ChatMessage>,
    pub draft: TextEdit,
    pub away_from_latest: bool,
}

impl Chat {
    fn new() -> Self {
        Self {
            id: Uuid::new_v4(),
            messages: Vec::new(),
            draft: TextEdit::default(),
            away_from_latest: false,
        }
    }

    pub fn title(&self) -> String {
        self.messages.first().map_or_else(
            || "Разговор".into(),
            |entry| {
                entry
                    .content
                    .split_whitespace()
                    .collect::<Vec<_>>()
                    .join(" ")
                    .chars()
                    .take(40)
                    .collect()
            },
        )
    }
}

pub struct Reply {
    pub id: u32,
    pub content: String,
    partial: String,
    hints: SpeechHints,
    voice: Voice,
    live: bool,
    task: JoinHandle<()>,
}

impl Reply {
    pub fn display_text(&self) -> std::borrow::Cow<'_, str> {
        self.hints.chat_text(&self.partial)
    }
}

fn reply_settings(settings: &Settings, sound: &Settings, live: bool) -> Settings {
    let mut request = Settings {
        model: settings.model.clone(),
        quick_replies: settings.quick_replies,
        early_replies: settings.early_replies,
        topic: settings.topic.clone(),
        prompt: settings.prompt.clone(),
        auto_speak: settings.auto_speak,
        silero_stress: settings.silero_stress,
        ..sound.clone()
    };
    if live {
        request.prompt.push_str(concat!(
            "\n\nВ живом разговоре по возможности начни ответ с законченного предложения по существу длиной до семи слов. ",
            "Говори разговорными фразами, без вводных похвал и пересказа вопроса. Если нужно, добавь подробности.",
        ));
    } else if request.auto_speak
        && request.fast_chat()
        && matches!(voice(&request), Voice::QwenRu(..))
    {
        request.prompt.push_str(concat!(
            "\n\nЕсли формат ответа позволяет, начни с законченного предложения по существу длиной до семи слов. ",
            "Для озвучки по-русски пиши ё и используй естественную пунктуацию.",
        ));
    }
    if request.use_silero_stress() {
        request.prompt.push_str(concat!(
            "\n\nДля русской озвучки пиши ё и используй естественную пунктуацию. ",
            "Только в словах с неоднозначным чтением ставь ударение по смыслу знаком U+0301 после гласной. ",
            "Например, я плачу́ за кофе, а пла́чу от счастья. На горе́ стоял за́мок, на двери висел замо́к. ",
            "Не добавляй разметку в код, ссылки и цитаты. Не используй для ударений плюсы, теги или пояснения.",
        ));
    }
    if request.use_silero_focus() {
        if request.intonation() == Intonation::Natural {
            request.prompt.push_str(concat!(
                "\n\nПиши так, как сказал бы это собеседнику вслух. Начни с короткой законченной мысли. ",
                "Связывай следующие предложения по смыслу, меняй их длину. Ставь вопросительный знак в вопросах, ",
                "тире перед пояснением и многоточие только при настоящей заминке. ",
                "Редко выделяй одно русское слово знаками ‹ ›, когда уточняешь его в вопросе или противопоставляешь ",
                "две мысли. Например, «Мы приедем не завтра, а ‹сегодня›». Оставь код, цитаты и ссылки без разметки. ",
                "Не вставляй SSML или описания эмоций.",
            ));
        } else {
            request.prompt.push_str(concat!(
                "\n\nПиши для устной беседы. Чередуй короткие и развёрнутые фразы, расставляй паузы пунктуацией. ",
                "Когда есть важное различие или неожиданная деталь, выдели одно русское слово знаками ‹ ›. ",
                "Например, «Мы приедем не завтра, а ‹сегодня›». Используй это редко, без разметки в коде и ссылках.",
            ));
        }
    }
    request
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum LivePhase {
    Starting,
    Active,
    Stopping,
}

// The UI and speech queue only see State::reply, never this provisional stream.
struct EarlyReply {
    pause: PauseHint,
    reply: Reply,
    completed: Option<String>,
}

pub struct Live {
    pub id: u32,
    pub phase: LivePhase,
    pub talking: bool,
    pub pending: usize,
    pub mic_level: rune::Live<f32>,
    #[cfg(target_os = "macos")]
    system_echo_cancellation: bool,
    input: String,
    early: Option<EarlyReply>,
    tried_early: bool,
    echo_text: String,
    echo_until: Option<Instant>,
    echo_candidate: bool,
    speech_over_reply: bool,
}

// Recognizers often change punctuation or a word in leaked playback. Require a
// strong ordered match so an unrelated interruption containing shared words survives.
fn is_playback_echo(text: &str, reference: &str) -> bool {
    fn words(s: &str) -> Vec<String> {
        s.split(|c: char| !c.is_alphanumeric())
            .filter(|w| !w.is_empty())
            .map(|w| w.to_lowercase())
            .collect()
    }
    let mut input = words(text);
    let mut output = words(reference);
    input.truncate(256);
    if output.len() > 512 {
        output.drain(..output.len() - 512);
    }
    if input.len() == 1 && is_stop_command(text) {
        return output.contains(&input[0]);
    }
    if input.len() < 2 || output.is_empty() {
        return false;
    }
    fn similar(a: &str, b: &str) -> bool {
        if a == b {
            return true;
        }
        let a: Vec<char> = a.chars().collect();
        let b: Vec<char> = b.chars().collect();
        if a.len().min(b.len()) < 5 || a.len().abs_diff(b.len()) > 1 {
            return false;
        }
        let (mut i, mut j, mut errors) = (0, 0, 0);
        while i < a.len() && j < b.len() {
            if a[i] == b[j] {
                i += 1;
                j += 1;
            } else {
                errors += 1;
                if errors > 1 {
                    return false;
                }
                if a.len() >= b.len() {
                    i += 1;
                }
                if b.len() >= a.len() {
                    j += 1;
                }
            }
        }
        errors + (a.len() - i) + (b.len() - j) <= 1
    }
    let mut previous = vec![0usize; output.len() + 1];
    for word in &input {
        let mut current = vec![0; output.len() + 1];
        for (i, other) in output.iter().enumerate() {
            current[i + 1] = if similar(word, other) {
                previous[i] + 1
            } else {
                previous[i + 1].max(current[i])
            };
        }
        previous = current;
    }
    previous[output.len()] * 4 >= input.len() * 3
}

fn interruption_words(text: &str) -> impl Iterator<Item = &str> {
    text.split(|c: char| !c.is_alphabetic())
        .filter(|word| !word.is_empty())
}

fn is_stop_command(text: &str) -> bool {
    let mut words = interruption_words(text);
    words.next().is_some_and(|word| {
        matches!(
            word.to_lowercase().as_str(),
            "стоп" | "подожди" | "погоди" | "остановись"
        )
    }) && words.next().is_none()
}

fn is_spoken_interruption(text: &str) -> bool {
    is_stop_command(text)
        || interruption_words(text)
            .filter(|word| word.chars().count() >= 2)
            .nth(1)
            .is_some()
}

impl Live {
    fn new(id: u32) -> Self {
        Self {
            id,
            phase: LivePhase::Starting,
            talking: false,
            pending: 0,
            mic_level: rune::Live::new(0.0),
            #[cfg(target_os = "macos")]
            system_echo_cancellation: true,
            input: String::new(),
            early: None,
            tried_early: false,
            echo_text: String::new(),
            echo_until: None,
            echo_candidate: false,
            speech_over_reply: false,
        }
    }

    fn echo(&self, text: &str, playing: bool) -> bool {
        (playing
            || self.echo_candidate
            || self.echo_until.is_some_and(|until| Instant::now() < until))
            && is_playback_echo(text, &self.echo_text)
    }

    fn discard_early(&mut self) {
        if let Some(early) = self.early.take() {
            early.reply.task.abort();
        }
    }

    fn confirm(&mut self, pause: Option<&PauseHint>, text: &str) -> Option<EarlyReply> {
        if let Some(early) = self.early.take() {
            if pause.is_some_and(|p| p.ready() && p.same_pause(&early.pause))
                && early.reply.content == text
            {
                return Some(early);
            }
            early.reply.task.abort();
        }
        None
    }
}

impl Drop for Live {
    fn drop(&mut self) {
        self.discard_early();
    }
}

#[derive(Clone, Copy)]
pub enum Recording {
    Idle,
    Starting,
    Active { id: u32, at: Instant },
    Recognizing,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Section {
    Connection,
    Chat,
    Voice,
    Models,
}

pub struct SampleEditor {
    pub name: TextEdit,
    pub transcript: TextEdit,
    pub wav: Vec<u8>,
}

pub struct Editor {
    pub tuning_open: bool,
    pub profile_message: String,
    pub importing: Option<u32>,
    pub sample: Option<SampleEditor>,
    pub removing: Option<ProfileId>,
    pub section: Section,
    pub key: SecretInput,
    pub model: TextEdit,
    pub topic: TextEdit,
    pub prompt: TextEdit,
    pub values: Settings,
}

impl Editor {
    fn new(values: &Settings, section: Section) -> Self {
        Self {
            section,
            tuning_open: false,
            profile_message: String::new(),
            importing: None,
            sample: None,
            removing: None,
            key: SecretInput::default(),
            model: TextEdit::new(&values.model),
            topic: TextEdit::new(&values.topic),
            prompt: TextEdit::new(&values.prompt),
            values: values.clone(),
        }
    }

    pub fn select_profile(&mut self, id: ProfileId) {
        match self.values.tts_engine {
            TtsEngine::XVibePocketTts => self.values.xvibe_voice = XVibeVoice::Profile(id),
            TtsEngine::Zonos3Mini => self.values.zonos_profile = id,
            _ => self.values.qwen_ru_profile = id,
        }
        self.removing = None;
        self.profile_message.clear();
    }

    fn settings(&self) -> Settings {
        Settings {
            model: self
                .model
                .text
                .trim()
                .trim_start_matches("opencode-go/")
                .into(),
            topic: self.topic.text.clone(),
            prompt: self.prompt.text.clone(),
            ..self.values.clone()
        }
    }
}

pub const QWEN_SAMPLE: &str = "Слушай, а ты помнишь тот дом у моря? Знаешь, что я запомнил лучше всего? Тишину — и этот тёплый ветер с моря.";

enum Prepared {
    Wav(Vec<u8>),
    Stream(u32, mpsc::Receiver<Vec<u8>>),
}

struct Playback {
    id: u32,
    voice: Voice,
    live: bool,
    cancelled: Arc<AtomicBool>,
    replay: bool,
    message: Option<(usize, bool)>,
    english_fallback: bool,
    sentences: Sentences,
    queue: VecDeque<String>,
    reply_chars: usize,
    zonos_whole_reply: bool,
    zonos_stress: bool,
    xvibe_stress: bool,
    ready: VecDeque<Prepared>,
    waiting_for_context: bool,
    synthesizing: bool,
    dispatching: bool,
    active: Option<u32>,
    clip: u32,
    closed: bool,
}

impl Playback {
    // Let a short follow-up collect a neighbour only while another clip is playing.
    fn natural_followup(&self) -> bool {
        self.active.is_some()
            && matches!(
                self.voice,
                Voice::Silero {
                    version: SileroVersion::V56,
                    intonation: Intonation::Natural,
                    ..
                } | Voice::OpenVoice {
                    intonation: Intonation::Natural,
                    ..
                }
            )
    }

    fn next_text(&mut self, english_ready: bool) -> Option<String> {
        if matches!(self.voice, Voice::Zonos3Mini(..)) && self.zonos_whole_reply {
            if !self.closed || self.queue.is_empty() {
                return None;
            }
            return Some(self.queue.drain(..).collect::<Vec<_>>().join(" "));
        }
        if matches!(
            self.voice,
            Voice::Zonos3Mini(..) | Voice::XVibePocketTts { .. }
        ) {
            if self.reply_chars <= PASSAGE_CHAR_LIMIT {
                return if self.closed {
                    take_passage(&mut self.queue, english_ready, false)
                } else {
                    None
                };
            }
            return take_with_followup(&mut self.queue, english_ready, self.closed);
        }
        if !self.voice.is_silero() && !matches!(self.voice, Voice::QwenRu(..)) {
            return self.queue.pop_front();
        }
        let waiting = self.waiting_for_context && !self.closed;
        if waiting && self.natural_followup() && self.queue.len() == 1 {
            return None;
        }
        take_passage(
            &mut self.queue,
            english_ready,
            waiting && matches!(self.voice, Voice::QwenRu(..)),
        )
    }
}

pub struct State {
    engine: Arc<Engine>,
    runtime: Runtime,
    events: Events,
    inbox: mpsc::Receiver<Event>,
    serial: u32,
    pub settings: Settings,
    composer_sound: Option<Settings>,
    pub editor: Option<Editor>,
    pub key_source: KeySource,
    pub loading_key: bool,
    pub gigaam_ready: bool,
    pub vosk_ready: bool,
    pub silero_ready: bool,
    pub silero_v4_ready: bool,
    pub openvoice_ready: bool,
    pub rvc_ready: bool,
    pub kokoro_ready: bool,
    pub piper_ready: bool,
    pub tiny_voca_ru_ready: bool,
    pub xvibe_ready: bool,
    pub zonos_ready: bool,
    pub kokoro_ru_ready: bool,
    pub profiles: Vec<Profile>,
    pub qwen_ru_ready: bool,
    pub qwen_compact_ready: bool,
    pub installing: Option<Install>,
    pub saving: bool,
    pub checking: bool,
    pub storing_key: bool,
    pub fetching_models: bool,
    pub models: Vec<Model>,
    pub progress: String,
    pub notice: String,
    pub sidebar_visible: bool,
    pub composer_visible: bool,
    pub chats: Vec<Chat>,
    pub active: usize,
    pub reply: Option<Reply>,
    pub live: Option<Live>,
    pub recording: Recording,
    playback: Option<Playback>,
    pending_save: Option<Settings>,
    record_clock: Option<JoinHandle<()>>,
    last_go_activity: Option<Instant>,
}

impl State {
    pub fn new() -> Self {
        let engine =
            Arc::new(Engine::new().expect("Не удалось открыть каталоги и сетевой клиент Эфира"));
        let loaded = engine.store.load();
        let notice = loaded.as_ref().err().cloned().unwrap_or_default();
        let mut settings = loaded.unwrap_or_default();
        let (events, inbox) = Events::new();
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .expect("Не удалось запустить фоновые задачи");
        let key_source = KeySource::Missing;
        let gigaam_ready = engine.speech.gigaam_ready();
        let vosk_ready = engine.speech.vosk_ready();
        let silero_ready = engine.speech.silero_ready(SileroVersion::V56);
        let silero_v4_ready = engine.speech.silero_ready(SileroVersion::V4);
        let rvc_ready = engine.speech.rvc_ready();
        let openvoice_ready = engine.speech.openvoice_ready();
        let kokoro_ready = engine.speech.kokoro_ready();
        let piper_ready = engine.speech.piper_ready();
        let tiny_voca_ru_ready = engine.speech.tiny_voca_ru_ready();
        let xvibe_ready = engine.speech.xvibe_ready();
        let zonos_ready = engine.speech.zonos_ready();
        let kokoro_ru_ready = engine.speech.kokoro_ru_ready();
        let profiles = profiles::library(&engine.speech.profiles_dir());
        if !profiles.iter().any(|p| p.id == settings.qwen_ru_profile) {
            settings.qwen_ru_profile = profiles[0].id;
        }
        if !profiles.iter().any(|p| p.id == settings.zonos_profile) {
            settings.zonos_profile = ProfileId::Eugene;
        }
        if let XVibeVoice::Profile(id) = settings.xvibe_voice
            && !profiles.iter().any(|profile| profile.id == id)
        {
            settings.xvibe_voice = XVibeVoice::default();
        }
        if let Some(id) = settings.silero_voice.openvoice_profile()
            && !profiles.iter().any(|profile| profile.id == id)
        {
            settings.silero_voice = crate::settings::SileroVoice::Eugene;
        }
        let qwen_ru_ready = engine.speech.qwen_ru_ready(QwenSize::Ru17);
        let qwen_compact_ready = engine.speech.qwen_ru_ready(QwenSize::Base06);
        Self {
            engine,
            runtime,
            events,
            inbox,
            settings,
            composer_sound: None,
            notice,
            sidebar_visible: true,
            composer_visible: true,
            gigaam_ready,
            vosk_ready,
            silero_ready,
            silero_v4_ready,
            openvoice_ready,
            rvc_ready,
            kokoro_ready,
            piper_ready,
            tiny_voca_ru_ready,
            xvibe_ready,
            zonos_ready,
            kokoro_ru_ready,
            profiles,
            qwen_ru_ready,
            qwen_compact_ready,
            key_source,
            loading_key: true,
            serial: 0,
            editor: None,
            installing: None,
            saving: false,
            checking: false,
            storing_key: false,
            fetching_models: false,
            models: Vec::new(),
            progress: String::new(),
            chats: vec![Chat::new()],
            active: 0,
            reply: None,
            live: None,
            recording: Recording::Idle,
            playback: None,
            pending_save: None,
            record_clock: None,
            last_go_activity: None,
        }
    }

    pub fn setup(&mut self, wake: Waker) {
        self.events.bind(wake);
        let selected = voice(&self.settings);
        if matches!(
            selected,
            Voice::Piper
                | Voice::TinyVocaRu { .. }
                | Voice::XVibePocketTts { .. }
                | Voice::QwenRu(..)
                | Voice::Zonos3Mini(..)
                | Voice::Silero { .. }
                | Voice::OpenVoice { .. }
        ) && self.voice_ready(selected)
        {
            self.warm(selected);
        }
        if self.loading_key {
            let engine = Arc::clone(&self.engine);
            let events = self.events.clone();
            self.runtime.spawn_blocking(move || {
                events.send(Event::KeySource(engine.store.key_source()));
            });
        }
        if cfg!(windows) && !self.gigaam_ready {
            self.install(Install::GigaAm);
        } else if cfg!(windows) && matches!(selected, Voice::Vosk { .. }) && !self.vosk_ready {
            self.install(Install::Vosk);
        }
    }

    fn id(&mut self) -> u32 {
        self.serial = self
            .serial
            .checked_add(1)
            .expect("Исчерпаны номера событий");
        self.serial
    }

    pub fn chat(&self) -> &Chat {
        &self.chats[self.active]
    }
    pub fn chat_mut(&mut self) -> &mut Chat {
        &mut self.chats[self.active]
    }
    pub fn busy(&self) -> bool {
        self.live.is_some() || self.reply.is_some() || !matches!(self.recording, Recording::Idle)
    }
    pub fn can_edit(&self) -> bool {
        !self.busy()
    }
    pub fn can_send(&self) -> bool {
        self.can_edit()
            && self.key_source != KeySource::Missing
            && !self.chat().draft.text.trim().is_empty()
    }
    pub fn voice_ready(&self, selected: Voice) -> bool {
        match selected {
            Voice::OpenVoice { profile, .. } => {
                self.openvoice_ready && self.profiles.iter().any(|entry| entry.id == profile)
            }
            Voice::Silero { speaker, .. } if speaker.is_rvc() && !self.rvc_ready => false,
            Voice::Silero { version, .. } => match version {
                SileroVersion::V56 => self.silero_ready,
                SileroVersion::V4 => self.silero_v4_ready,
            },
            Voice::Vosk { .. } => self.vosk_ready,
            Voice::Kokoro => self.kokoro_ready,
            Voice::Piper => self.piper_ready,
            Voice::TinyVocaRu { .. } => self.tiny_voca_ru_ready,
            Voice::XVibePocketTts {
                speaker: XVibeVoice::Profile(id),
            } => self.xvibe_ready && self.profiles.iter().any(|profile| profile.id == id),
            Voice::XVibePocketTts { .. } => self.xvibe_ready,
            Voice::KokoroRu { .. } => self.kokoro_ru_ready,
            Voice::QwenRu(id, size) => {
                self.qwen_ready_for(size) && self.profiles.iter().any(|p| p.id == id)
            }
            Voice::Zonos3Mini(id, rvc) => {
                self.zonos_ready && (rvc.is_none() || self.rvc_ready) && self.profiles.iter().any(|profile| profile.id == id)
            }
        }
    }
    pub fn current_voice_ready(&self) -> bool {
        self.voice_ready(voice(self.composer_sound()))
    }

    pub fn composer_sound(&self) -> &Settings {
        self.composer_sound.as_ref().unwrap_or(&self.settings)
    }

    pub fn select_composer_sound(&mut self, select: impl FnOnce(&mut Settings)) {
        if self.can_edit() && self.editor.is_none() {
            let previous = voice(self.composer_sound());
            select(
                self.composer_sound
                    .get_or_insert_with(|| self.settings.clone()),
            );
            if voice(self.composer_sound()) != previous {
                self.stop_playback();
                self.notice.clear();
            }
        }
    }

    pub fn composer_sound_install(&self) -> Option<Install> {
        self.voice_install(voice(self.composer_sound()))
    }

    pub fn playing(&self) -> bool {
        self.playback.is_some()
    }

    pub fn is_speaking(&self) -> bool {
        self.playback.as_ref().is_some_and(|p| p.active.is_some())
    }

    pub fn live_is_speaking(&self) -> bool {
        self.playback
            .as_ref()
            .is_some_and(|p| p.live && !p.dispatching && p.active.is_some())
    }

    pub fn replaying_message(&self, index: usize, comparison: bool) -> bool {
        self.playback
            .as_ref()
            .is_some_and(|p| p.message == Some((index, comparison)))
    }

    pub fn can_live(&self) -> bool {
        match &self.live {
            Some(live) => live.phase == LivePhase::Active,
            None => {
                self.can_edit()
                    && self.key_source != KeySource::Missing
                    && self.gigaam_ready
                    && self.current_voice_ready()
            }
        }
    }

    pub fn new_chat(&mut self) {
        if self.busy() {
            return;
        }
        self.stop_playback();
        self.chats.push(Chat::new());
        self.active = self.chats.len() - 1;
        self.notice.clear();
    }

    pub fn select_chat(&mut self, id: Uuid) {
        if self.busy() || self.chat().id == id {
            return;
        }
        if let Some(position) = self.chats.iter().position(|chat| chat.id == id) {
            self.stop_playback();
            self.active = position;
            self.chat_mut().away_from_latest = false;
            self.notice.clear();
        }
    }

    pub fn close_chat(&mut self, id: Uuid) {
        if self.busy() {
            return;
        }
        let Some(position) = self.chats.iter().position(|chat| chat.id == id) else {
            return;
        };
        let was_active = position == self.active;
        if was_active {
            self.stop_playback();
        }
        self.chats.remove(position);
        if self.chats.is_empty() {
            self.chats.push(Chat::new());
        }
        if position < self.active {
            self.active -= 1;
        }
        self.active = self.active.min(self.chats.len() - 1);
        if was_active {
            self.chat_mut().away_from_latest = false;
            self.notice.clear();
        }
    }

    pub fn open_settings(&mut self, section: Section) {
        if self.live.is_some() || !matches!(self.recording, Recording::Idle) {
            return;
        }
        self.notice.clear();
        self.editor = Some(Editor::new(&self.settings, section));
    }

    pub fn close_settings(&mut self) {
        if self.saving {
            return;
        }
        self.stop_playback();
        self.notice.clear();
        self.editor = None;
        let selected = voice(self.composer_sound());
        if matches!(
            selected,
            Voice::QwenRu(..) | Voice::OpenVoice { .. } | Voice::Zonos3Mini(..)
        ) && self.voice_ready(selected)
        {
            self.warm(selected);
        }
    }

    pub fn qwen_ready_for(&self, size: QwenSize) -> bool {
        match size {
            QwenSize::Ru17 => self.qwen_ru_ready,
            QwenSize::Base06 => self.qwen_compact_ready,
        }
    }

    pub fn previewing(&self, voice: Voice) -> bool {
        self.playback.as_ref().is_some_and(|p| p.voice == voice)
    }

    pub fn import_voice(&mut self, path: std::path::PathBuf) {
        self.stop_playback();
        let id = self.id();
        let Some(editor) = &mut self.editor else {
            return;
        };
        editor.importing = Some(id);
        editor.removing = None;
        editor.profile_message.clear();
        let engine = Arc::clone(&self.engine);
        let events = self.events.clone();
        self.runtime.spawn_blocking(move || {
            events.send(Event::SamplePrepared(
                id,
                profiles::prepare(&path, &engine.speech),
            ));
        });
    }

    pub fn audition_sample(&mut self) {
        if self.playing() {
            self.stop_playback();
            return;
        }
        let Some(editor) = &self.editor else { return };
        let Some(sample) = &editor.sample else { return };
        let wav = sample.wav.clone();
        let selected = voice(&editor.values);
        let id = self.id();
        self.begin_playback(id, selected, false, Some(wav), true);
        self.pump();
    }

    pub fn add_sample(&mut self) {
        self.stop_playback();
        let Some(editor) = &mut self.editor else {
            return;
        };
        let Some(draft) = &editor.sample else { return };
        let sample = Sample {
            name: draft.name.text.clone(),
            transcript: draft.transcript.text.clone(),
            wav: draft.wav.clone(),
        };
        let root = self.engine.speech.profiles_dir();
        match profiles::save(&root, &sample) {
            Ok(id) => {
                self.profiles = profiles::library(&root);
                editor.select_profile(id);
                editor.sample = None;
                editor.profile_message =
                    "Голос добавлен. Нажмите «Сохранить», чтобы использовать его в разговоре."
                        .into();
            }
            Err(message) => editor.profile_message = message,
        }
    }

    pub fn remove_profile(&mut self, id: ProfileId) {
        if self.saving {
            return;
        }
        self.stop_playback();
        let Some(editor) = &mut self.editor else {
            return;
        };
        if matches!(
            voice(&self.settings),
            Voice::QwenRu(current, _)
                | Voice::Zonos3Mini(current, _)
                | Voice::OpenVoice { profile: current, .. }
                | Voice::XVibePocketTts { speaker: XVibeVoice::Profile(current) }
                if current == id
        ) {
            editor.profile_message = "Сначала выберите другой голос и сохраните настройки.".into();
            return;
        }
        if editor.removing != Some(id) {
            editor.removing = Some(id);
            editor.profile_message.clear();
            return;
        }
        editor.removing = None;
        let root = self.engine.speech.profiles_dir();
        match profiles::remove(&root, id) {
            Ok(()) => {
                self.profiles = profiles::library(&root);
                if self.settings.qwen_ru_profile == id {
                    self.settings.qwen_ru_profile = self.profiles[0].id;
                }
                if editor.values.qwen_ru_profile == id {
                    editor.values.qwen_ru_profile = self.settings.qwen_ru_profile;
                }
                if self.settings.silero_voice.openvoice_profile() == Some(id) {
                    self.settings.silero_voice = crate::settings::SileroVoice::Eugene;
                }
                if editor.values.silero_voice.openvoice_profile() == Some(id) {
                    editor.values.silero_voice = self.settings.silero_voice;
                }
                for values in [&mut self.settings, &mut editor.values]
                    .into_iter()
                    .chain(self.composer_sound.as_mut())
                {
                    if values.xvibe_voice == XVibeVoice::Profile(id) {
                        values.xvibe_voice = XVibeVoice::default();
                    }
                    if values.zonos_profile == id {
                        values.zonos_profile = ProfileId::Eugene;
                    }
                }
                if let Some(values) = &mut self.composer_sound {
                    if values.qwen_ru_profile == id {
                        values.qwen_ru_profile = self.settings.qwen_ru_profile;
                    }
                    if values.silero_voice.openvoice_profile() == Some(id) {
                        values.silero_voice = self.settings.silero_voice;
                    }
                }
                editor.profile_message =
                    "Голос удалён из библиотеки. Исходный файл сохранён.".into();
            }
            Err(message) => editor.profile_message = message,
        }
    }

    pub fn save_settings(&mut self) {
        if self.saving || self.installing.is_some() {
            return;
        }
        let Some(editor) = &mut self.editor else {
            return;
        };
        let settings = editor.settings();
        if settings.model.is_empty() {
            editor.section = Section::Chat;
            self.notice = "Укажите ID модели OpenCode Go.".into();
            return;
        }
        let selected = voice(&settings);
        match selected {
            Voice::OpenVoice { profile: id, .. }
            | Voice::Zonos3Mini(id, _)
            | Voice::XVibePocketTts {
                speaker: XVibeVoice::Profile(id),
            } if !self.profiles.iter().any(|profile| profile.id == id) => {
                self.notice = "Не найден образец выбранного голоса.".into();
                return;
            }
            _ => {}
        }
        if let Some(kind) = self.voice_install(selected) {
            if let Some(editor) = &mut self.editor {
                editor.section = Section::Voice;
            }
            self.pending_save = Some(settings);
            self.install(kind);
            self.saving = true;
        } else {
            self.save(settings);
        }
    }

    fn voice_install(&self, selected: Voice) -> Option<Install> {
        match selected {
            Voice::Vosk { .. } if !self.vosk_ready => Some(Install::Vosk),
            Voice::OpenVoice { .. } if !self.openvoice_ready => Some(Install::OpenVoice),
            Voice::Silero {
                speaker, version, ..
            } if speaker.is_rvc() && !self.rvc_ready => Some(Install::Rvc(version)),
            Voice::Silero { version, .. } if !self.voice_ready(selected) => {
                Some(Install::Silero(version))
            }
            Voice::KokoroRu { .. } if !self.kokoro_ru_ready => Some(Install::KokoroRu),
            Voice::Piper if !self.piper_ready => Some(Install::Piper),
            Voice::TinyVocaRu { .. } if !self.tiny_voca_ru_ready => Some(Install::TinyVocaRu),
            Voice::XVibePocketTts { .. } if !self.xvibe_ready => Some(Install::XVibePocketTts),
            Voice::Zonos3Mini(..) if !self.zonos_ready => Some(Install::Zonos3Mini),
            Voice::Zonos3Mini(_, Some(_)) if !self.rvc_ready => {
                Some(Install::Rvc(SileroVersion::V56))
            }
            Voice::QwenRu(_, QwenSize::Ru17) if !self.qwen_ru_ready => Some(Install::QwenRu),
            Voice::QwenRu(_, QwenSize::Base06) if !self.qwen_compact_ready => {
                Some(Install::QwenCompact)
            }
            _ => None,
        }
    }

    fn save(&mut self, settings: Settings) {
        self.saving = true;
        let engine = Arc::clone(&self.engine);
        let events = self.events.clone();
        self.runtime.spawn_blocking(move || {
            let result = engine
                .store
                .save(settings)
                .and_then(|()| engine.store.load());
            events.send(Event::Saved(result));
        });
    }

    pub fn save_key(&mut self, clear: bool) {
        if self.storing_key {
            return;
        }
        let Some(editor) = &self.editor else { return };
        let key = if clear {
            None
        } else {
            let key = editor.key.expose_secret(|key| key.trim().to_owned());
            if key.is_empty() {
                return;
            }
            Some(key)
        };
        self.storing_key = true;
        let engine = Arc::clone(&self.engine);
        let events = self.events.clone();
        self.runtime.spawn_blocking(move || {
            let result = engine
                .store
                .set_key(key)
                .map(|()| engine.store.key_source());
            events.send(Event::Key(result));
        });
    }

    pub fn check_go(&mut self) {
        if self.checking || self.key_source == KeySource::Missing {
            return;
        }
        self.checking = true;
        let engine = Arc::clone(&self.engine);
        let events = self.events.clone();
        self.runtime.spawn(async move {
            events.send(Event::Usage(engine.usage().await));
        });
    }

    pub fn fetch_models(&mut self) {
        if self.fetching_models {
            return;
        }
        self.fetching_models = true;
        let engine = Arc::clone(&self.engine);
        let events = self.events.clone();
        self.runtime.spawn(async move {
            events.send(Event::Models(engine.models().await));
        });
    }

    pub fn install(&mut self, kind: Install) {
        if self.installing.is_some() {
            return;
        }
        self.installing = Some(kind);
        self.progress = "Подготавливаем установку…".into();
        self.notice.clear();
        let engine = Arc::clone(&self.engine);
        let events = self.events.clone();
        self.runtime.spawn_blocking(move || {
            let result = engine.install(kind, &events);
            events.send(Event::Installed(kind, result));
        });
    }

    pub fn send(&mut self, tx: &mut Tx) {
        if !self.can_send() {
            return;
        }
        let text = self.chat().draft.text.trim().to_owned();
        if text.chars().count() > 12_000 {
            self.notice = "Сократите сообщение до 12 000 символов.".into();
            return;
        }
        self.chat_mut().draft.clear();
        self.request(text, false);
        tx.scroll_to_bottom_instant("messages");
    }

    fn request(&mut self, text: String, live: bool) {
        self.cancel_reply();
        if live {
            if let Some(session) = &mut self.live {
                session.echo_text.push(' ');
            }
        }
        self.notice.clear();
        let reply = self.start_reply(text, live);
        let id = reply.id;
        let selected = reply.voice;
        self.reply = Some(reply);
        if live || self.settings.auto_speak {
            self.begin_playback(id, selected, live, None, true);
        }
    }

    fn start_reply(&mut self, text: String, live: bool) -> Reply {
        let id = self.id();
        let mut history: Vec<_> = self
            .chat()
            .messages
            .iter()
            .rev()
            .take(12)
            .rev()
            .map(|m| Message {
                role: m.role,
                content: m.content.chars().take(12_000).collect(),
            })
            .collect();
        history.push(Message {
            role: Role::User,
            content: text.clone(),
        });
        let settings = reply_settings(&self.settings, self.composer_sound(), live);
        let voice = voice(&settings);
        let hints = SpeechHints {
            stress: settings.use_silero_stress(),
            focus: settings.use_silero_focus(),
        };
        let task = self.engine.reply(
            self.runtime.handle(),
            self.events.clone(),
            id,
            self.chat().id,
            settings,
            history,
        );
        Reply {
            id,
            content: text,
            partial: String::new(),
            hints,
            voice,
            live,
            task,
        }
    }

    fn start_early(&mut self, id: u32, pause: PauseHint, text: String) {
        if !self.settings.fast_chat()
            || !self.settings.early_replies
            || !pause.ready()
            || self.playback.is_some()
            || self.reply.is_some()
            || text.trim().is_empty()
        {
            return;
        }
        let Some(live) = self.matching_live(id) else {
            return;
        };
        // At most one extra request per utterance, even with repeated pauses.
        if !live.talking || live.pending != 1 || live.tried_early {
            return;
        }
        live.tried_early = true;
        let reply = self.start_reply(text.trim().chars().take(12_000).collect(), true);
        self.live.as_mut().unwrap().early = Some(EarlyReply {
            pause,
            reply,
            completed: None,
        });
    }

    fn promote_early(&mut self, early: EarlyReply) {
        self.notice.clear();
        let id = early.reply.id;
        let mut reply = early.reply;
        let buffered = std::mem::take(&mut reply.partial);
        let voice = reply.voice;
        self.reply = Some(reply);
        self.begin_playback(id, voice, true, None, true);
        if let Some(answer) = early.completed {
            self.finish_reply(id, Ok(answer));
        } else {
            self.enqueue(id, &buffered, false);
            if let Some(reply) = &mut self.reply {
                reply.partial = buffered;
            }
        }
    }

    fn cancel_reply(&mut self) {
        if let Some(reply) = self.reply.take() {
            reply.task.abort();
        }
        self.stop_playback();
    }

    fn finish_reply(&mut self, id: u32, result: Result<String, String>) {
        if !self.reply.as_ref().is_some_and(|reply| reply.id == id) {
            return;
        }
        let reply = self.reply.take().unwrap();
        match result {
            Ok(answer) => {
                self.last_go_activity = Some(Instant::now());
                if let Some(suffix) = answer.strip_prefix(&reply.partial) {
                    self.enqueue(id, suffix, true);
                } else {
                    self.enqueue(id, "", true);
                }
                self.save_reply(reply, answer);
            }
            Err(error) => {
                let partial = reply.partial.clone();
                self.save_reply(reply, partial);
                self.enqueue(id, "", true);
                self.notice = error;
            }
        }
    }

    fn save_reply(&mut self, reply: Reply, text: String) {
        if text.trim().is_empty() {
            if !reply.live {
                self.chat_mut().draft = TextEdit::new(reply.content);
            }
            return;
        }
        self.chat_mut().messages.extend([
            ChatMessage::new(Role::User, reply.content, SpeechHints::default()),
            ChatMessage::new(Role::Assistant, text.trim().into(), reply.hints),
        ]);
        if reply.live {
            self.accept_live();
        }
    }

    pub fn replay(&mut self, text: &str, selected: Voice) {
        self.replay_voice(text, selected, true);
    }

    pub fn compare_zonos_passage(&mut self, text: &str, profile: ProfileId, whole: bool) {
        let rvc = self.editor.as_ref().and_then(|e| e.values.zonos_rvc());
        let selected = Voice::Zonos3Mini(profile, rvc);
        if self.live.is_some() || !matches!(self.recording, Recording::Idle) {
            return;
        }
        let id = self.id();
        self.begin_playback(id, selected, false, None, false);
        if let Some(audio) = self.playback.as_mut().filter(|audio| audio.id == id) {
            audio.replay = true;
            audio.zonos_whole_reply = whole;
        }
        self.enqueue(id, text, true);
        self.pump();
    }

    pub fn compare_zonos_stress(&mut self, profile: ProfileId, stress: bool) {
        if self.live.is_some() || !matches!(self.recording, Recording::Idle) {
            return;
        }
        let id = self.id();
        let rvc = self.editor.as_ref().and_then(|e| e.values.zonos_rvc());
        let selected = Voice::Zonos3Mini(profile, rvc);
        self.begin_playback(id, selected, false, None, false);
        if let Some(audio) = self.playback.as_mut().filter(|audio| audio.id == id) {
            audio.replay = true;
            audio.zonos_stress = stress;
        }
        self.enqueue(id, "Привет! Всё нормально, я на связи. Вчера мы гуляли у моря и увидели старый замок. А у тебя как дела?", true);
        self.pump();
    }

    pub fn compare_xvibe_stress(&mut self, speaker: XVibeVoice, stress: bool) {
        if self.live.is_some() || !matches!(self.recording, Recording::Idle) {
            return;
        }
        let id = self.id();
        self.begin_playback(id, Voice::XVibePocketTts { speaker }, false, None, false);
        if let Some(audio) = self.playback.as_mut().filter(|audio| audio.id == id) {
            audio.replay = true;
            audio.xvibe_stress = stress;
        }
        self.enqueue(id, "Привет! Всё нормально, я на связи. Вчера мы гуляли у моря и увидели старый замок. А у тебя как дела?", true);
        self.pump();
    }

    pub fn replay_message(&mut self, index: usize, comparison: bool) {
        let selected = if comparison {
            voice(self.composer_sound())
        } else {
            voice(&self.settings)
        };
        if let Some(message) = self.chat().messages.get(index) {
            let text = message.replay_text(selected).to_owned();
            self.replay_voice(&text, selected, !comparison);
            if let Some(playback) = self.playback.as_mut().filter(|p| p.replay) {
                playback.message = Some((index, comparison));
            }
        }
    }

    fn replay_voice(&mut self, text: &str, selected: Voice, english_fallback: bool) {
        if self.live.is_some() || !matches!(self.recording, Recording::Idle) {
            return;
        }
        let id = self.id();
        self.begin_playback(id, selected, false, None, english_fallback);
        if let Some(audio) = self.playback.as_mut() {
            audio.replay = true;
        }
        self.enqueue(id, text, true);
        self.pump();
    }

    fn begin_playback(
        &mut self,
        id: u32,
        selected: Voice,
        live: bool,
        sample: Option<Vec<u8>>,
        english_fallback: bool,
    ) {
        self.stop_playback();
        let can_speak = self.voice_ready(selected) || (english_fallback && self.kokoro_ready);
        if sample.is_none() && !can_speak {
            return;
        }
        let preview = sample.is_some();
        self.playback = Some(Playback {
            id,
            voice: selected,
            live,
            cancelled: Arc::new(AtomicBool::new(false)),
            replay: false,
            message: None,
            english_fallback,
            sentences: match selected {
                Voice::QwenRu(..) | Voice::Silero { .. } | Voice::OpenVoice { .. } => {
                    Sentences::conversational()
                }
                Voice::Vosk { .. } | Voice::Kokoro if live => Sentences::live(),
                _ => Sentences::default(),
            },
            queue: VecDeque::new(),
            reply_chars: 0,
            zonos_whole_reply: self.settings.zonos_whole_reply,
            xvibe_stress: true,
            zonos_stress: self
                .editor
                .as_ref()
                .map_or(self.composer_sound().zonos_stress, |editor| {
                    editor.values.zonos_stress
                }),
            ready: sample.into_iter().map(Prepared::Wav).collect(),
            waiting_for_context: false,
            synthesizing: false,
            dispatching: false,
            active: None,
            clip: 0,
            closed: preview,
        });
        if live {
            #[cfg(target_os = "macos")]
            let held = self.engine.voice_io.begin_reply(id);
            #[cfg(not(target_os = "macos"))]
            let held = self.engine.microphone.set_live_muted(true).map(drop);
            if let Err(error) = held {
                self.stop_live();
                self.notice = error;
            }
        } else if !preview && english_fallback {
            self.warm_playback(selected);
        }
    }

    fn warm_playback(&self, voice: Voice) {
        if self.voice_ready(voice) {
            self.warm(voice);
        }
        if self.kokoro_ready && voice != Voice::Kokoro {
            self.warm(Voice::Kokoro);
        }
    }

    pub fn warm(&self, voice: Voice) {
        let engine = Arc::clone(&self.engine);
        let stress = self
            .editor
            .as_ref()
            .map_or(self.settings.zonos_stress, |editor| {
                editor.values.zonos_stress
            });
        self.runtime.spawn_blocking(move || {
            let _ = engine.speech.warm_voice(voice);
            if stress && matches!(voice, Voice::Zonos3Mini(..)) {
                let _ = engine.speech.warm_zonos_accent();
            }
        });
    }

    fn enqueue(&mut self, id: u32, text: &str, final_delta: bool) {
        if self.playback.as_ref().is_some_and(|p| p.id == id && p.live) {
            if let Some(live) = &mut self.live {
                live.echo_text.push_str(text);
                if live.echo_text.len() > 32000 {
                    let start = live
                        .echo_text
                        .floor_char_boundary(live.echo_text.len() - 16000);
                    live.echo_text.drain(..start);
                }
            }
        }
        if let Some(audio) = self
            .playback
            .as_mut()
            .filter(|audio| audio.id == id && !audio.closed)
        {
            let opening = matches!(audio.voice, Voice::QwenRu(..))
                && audio.clip == 0
                && !audio.synthesizing
                && audio.ready.is_empty()
                && audio.queue.is_empty();
            let followup =
                audio.natural_followup() && audio.queue.is_empty() && audio.ready.is_empty();
            audio.queue.extend(audio.sentences.push(text, final_delta));
            audio.reply_chars += text.chars().count();
            audio.closed = final_delta;
            if !final_delta
                && audio.queue.len() == 1
                && (opening || (followup && audio.queue[0].chars().count() < 90))
            {
                audio.waiting_for_context = true;
                let events = self.events.clone();
                let clip = audio.clip;
                self.runtime.spawn(async move {
                    tokio::time::sleep(Duration::from_millis(if opening { 40 } else { 110 })).await;
                    events.send(Event::ContextReady(id, clip));
                });
            }
        }
    }

    pub fn stop_playback(&mut self) {
        let Some(playback) = self.playback.take() else {
            return;
        };
        if playback.live {
            if let Some(live) = &mut self.live {
                live.echo_until = Some(Instant::now() + Duration::from_secs(8));
            }
        }
        playback.cancelled.store(true, Ordering::Release);
        #[cfg(target_os = "macos")]
        if playback.live {
            let _ = self.engine.voice_io.stop_audio(playback.id);
        }
        #[cfg(not(target_os = "macos"))]
        if playback.live {
            let _ = self.engine.microphone.set_live_muted(false);
        }
    }

    fn pump(&mut self) {
        let Some(audio) = &mut self.playback else {
            return;
        };
        if audio.live
            && self.live.as_ref().is_none_or(|live| {
                live.pending > 0 || live.talking || live.phase != LivePhase::Active
            })
        {
            return;
        }

        if audio.active.is_none() && !audio.dispatching && !audio.ready.is_empty() {
            audio.clip += 1;
            let clip = audio.clip;
            let id = audio.id;
            let live = audio.live;
            // Keep a second decoder block in reserve for manual replay.
            // Live and automatic answers still start with the first block.
            let buffer_replay = audio.replay && matches!(audio.voice, Voice::QwenRu(..));
            let cancelled = Arc::clone(&audio.cancelled);
            let prepared = audio.ready.pop_front().unwrap();
            let engine = Arc::clone(&self.engine);
            let events = self.events.clone();
            audio.active = Some(clip);
            audio.dispatching = true;
            self.runtime.spawn_blocking(move || {
                if cancelled.load(Ordering::Acquire) {
                    return;
                }
                #[cfg(target_os = "macos")]
                if live {
                    let result = match prepared {
                        Prepared::Stream(rate, parts) => {
                            engine.voice_io.stream(id, clip, rate, parts)
                        }
                        Prepared::Wav(wav) => engine.voice_io.queue(id, clip, wav),
                    }
                    .and_then(|queued| {
                        queued
                            .then_some(())
                            .ok_or_else(|| "Воспроизведение остановлено.".to_owned())
                    });
                    events.send(Event::Playing(id, result));
                    return;
                }
                let _ = (engine, live);
                match prepared {
                    Prepared::Stream(rate, parts) => {
                        play_stream(rate, parts, &cancelled, id, clip, &events, buffer_replay);
                    }
                    Prepared::Wav(wav) => play_clip(&wav, &cancelled, id, clip, &events),
                }
            });
        }

        // Use the time left in a long passage to prepare the one after a
        // short clip too. Keep the queue bounded for interrupted replies.
        let ahead = if matches!(audio.voice, Voice::QwenRu(..)) {
            2
        } else {
            1
        };
        if audio.ready.len() < ahead && !audio.synthesizing {
            let english_ready = audio.english_fallback && self.kokoro_ready;
            let next = audio.next_text(english_ready);
            if let Some(text) = next {
                audio.waiting_for_context = false;
                let engine = Arc::clone(&self.engine);
                let events = self.events.clone();
                let id = audio.id;
                let voice = if english_ready && is_english_text(&text) {
                    Voice::Kokoro
                } else {
                    audio.voice
                };
                let cancelled = Arc::clone(&audio.cancelled);
                let opening = audio.clip == 0 && audio.ready.is_empty();
                let zonos_stress = audio.zonos_stress;
                let xvibe_stress = audio.xvibe_stress;
                audio.synthesizing = true;
                self.runtime.spawn_blocking(move || {
                    if cancelled.load(Ordering::Acquire) {
                        return;
                    }
                    let result = if voice.streams() {
                        let (sender, receiver) = mpsc::channel();
                        // Open the output while the worker decodes the first samples.
                        if !events.send(Event::StreamStarted(id, voice.output_rate(), receiver)) {
                            return;
                        }
                        engine
                            .speech
                            .stream_voice_report(
                                voice,
                                &text,
                                opening,
                                zonos_stress,
                                xvibe_stress,
                                |pcm| {
                                    !cancelled.load(Ordering::Acquire) && sender.send(pcm).is_ok()
                                },
                                |_| {},
                            )
                            .map(|()| None)
                    } else {
                        engine.speech.synthesize(&text, voice, opening).map(Some)
                    };
                    events.send(Event::Synthesized(id, result));
                });
            } else if audio.closed
                && audio.ready.is_empty()
                && audio.active.is_none()
                && !audio.dispatching
            {
                let live = audio.live;
                self.stop_playback();
                if live {
                    self.accept_live();
                }
            }
        }
    }

    pub fn toggle_record(&mut self) {
        match self.recording {
            Recording::Active { .. } => self.finish_record(),
            Recording::Idle if self.can_edit() && self.gigaam_ready => {
                self.stop_playback();
                self.notice.clear();
                self.recording = Recording::Starting;
                let engine = Arc::clone(&self.engine);
                let events = self.events.clone();
                self.runtime.spawn_blocking(move || {
                    events.send(Event::RecordingStarted(engine.microphone.start()));
                });
            }
            _ => {}
        }
    }

    fn finish_record(&mut self) {
        if let Some(clock) = self.record_clock.take() {
            clock.abort();
        }
        self.recording = Recording::Recognizing;
        let engine = Arc::clone(&self.engine);
        let events = self.events.clone();
        self.runtime.spawn_blocking(move || {
            let text = engine
                .microphone
                .stop()
                .and_then(|wav| engine.speech.transcribe(wav));
            events.send(Event::Recorded(text));
        });
    }

    // Hide DNS and TLS setup behind microphone startup or speech after a long pause.
    // Never block a real request on this best-effort connection.
    fn prepare_live_connection(&mut self) {
        if !self.settings.fast_chat()
            || self
                .last_go_activity
                .is_some_and(|at| at.elapsed() < Duration::from_secs(60))
        {
            return;
        }
        self.last_go_activity = Some(Instant::now());
        let engine = Arc::clone(&self.engine);
        self.runtime.spawn(async move { engine.preconnect().await });
    }

    pub fn toggle_live(&mut self) {
        if !self.can_live() {
            return;
        }
        if self.live.is_some() {
            self.stop_live();
            return;
        }
        self.stop_playback();
        self.notice.clear();
        let id = self.id();
        self.prepare_live_connection();
        let quick = self.settings.fast_chat();
        let live = Live::new(id);
        let mic_level = live.mic_level.clone();
        self.live = Some(live);
        self.warm_playback(voice(self.composer_sound()));
        let engine = Arc::clone(&self.engine);
        let events = self.events.clone();
        self.runtime.spawn_blocking(move || {
            events.send(Event::LiveStarted(
                id,
                engine.start_live(id, events.clone(), quick, mic_level),
            ));
        });
    }

    fn stop_live(&mut self) {
        let Some(live) = self.live.as_mut() else {
            return;
        };
        if live.phase == LivePhase::Stopping {
            return;
        }
        live.phase = LivePhase::Stopping;
        live.discard_early();
        let id = live.id;
        let draft = std::mem::take(&mut live.input);
        if let Some(reply) = self.reply.take() {
            reply.task.abort();
            if draft.is_empty() && !reply.partial.trim().is_empty() {
                let partial = reply.partial.clone();
                self.save_reply(reply, partial);
            }
        }
        if !draft.is_empty() {
            self.append_draft(draft);
        }
        self.stop_playback();
        let engine = Arc::clone(&self.engine);
        let events = self.events.clone();
        self.runtime.spawn_blocking(move || {
            events.send(Event::LiveStopped(id, engine.stop_live()));
        });
    }

    fn append_draft(&mut self, text: String) {
        let draft = &mut self.chat_mut().draft;
        let combined = [draft.text.trim(), text.trim()]
            .into_iter()
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
            .join("\n");
        *draft = TextEdit::new(combined.chars().take(12_000).collect::<String>());
    }

    fn matching_live(&mut self, id: u32) -> Option<&mut Live> {
        self.live
            .as_mut()
            .filter(|live| live.id == id && live.phase != LivePhase::Stopping)
    }

    fn accept_live(&mut self) {
        if let Some(live) = &mut self.live {
            live.input.clear();
        }
    }

    pub fn status(&self) -> String {
        match self.recording {
            Recording::Idle => (),
            Recording::Starting => return "Запускаем микрофон…".into(),
            Recording::Active { at, .. } => {
                return format!("Запись · 00:{:02}", at.elapsed().as_secs().min(30));
            }
            Recording::Recognizing => return "Распознаём запись…".into(),
        }
        if self.installing.is_some() {
            return self.progress.clone();
        }
        if let Some(live) = &self.live {
            return match live.phase {
                LivePhase::Starting => "Включаем микрофон…",
                LivePhase::Stopping => "Выключаем микрофон…",
                LivePhase::Active if live.talking => "Слушаю вашу реплику…",
                LivePhase::Active if live.pending > 0 => "Распознаём вашу реплику…",
                LivePhase::Active if self.playback.as_ref().is_some_and(|p| p.active.is_some()) => {
                    "Говорю. Микрофон на паузе."
                }
                LivePhase::Active if self.playing() => "Готовлю ответ. Микрофон на паузе.",
                #[cfg(target_os = "macos")]
                LivePhase::Active if !live.system_echo_cancellation => {
                    "Слушаю. Работает программное эхоподавление."
                }
                LivePhase::Active => "Слушаю. Реплика отправится после паузы.",
            }
            .into();
        }
        if self.is_speaking() {
            return "Озвучиваем ответ…".into();
        }
        if self.playing() {
            return "Готовим озвучку…".into();
        }
        String::new()
    }

    pub fn poll(&mut self, tx: &mut Tx) -> bool {
        let mut changed = false;
        while let Ok(event) = self.inbox.try_recv() {
            self.handle(event, tx);
            changed = true;
        }
        if changed {
            self.pump();
        }
        changed
    }

    fn handle(&mut self, event: Event, tx: &mut Tx) {
        match event {
            Event::Models(result) => {
                self.fetching_models = false;
                match result {
                    Ok(models) => self.models = models,
                    Err(error) => self.notice = error,
                }
            }
            Event::Usage(result) => {
                self.checking = false;
                self.notice = result.map_or_else(
                    |error| error,
                    |result| {
                        format!(
                            "Использование OpenCode Go · 5 часов {}% · неделя {}% · месяц {}%",
                            result.usage.rolling.percent,
                            result.usage.weekly.percent,
                            result.usage.monthly.percent
                        )
                    },
                );
            }
            Event::KeySource(source) => {
                if self.loading_key {
                    self.key_source = source;
                }
                self.loading_key = false;
            }
            Event::Key(result) => {
                self.loading_key = false;
                self.storing_key = false;
                match result {
                    Ok(source) => {
                        self.key_source = source;
                        if let Some(editor) = &mut self.editor {
                            editor.key = SecretInput::default();
                        }
                        self.notice = "Источник ключа обновлён.".into();
                    }
                    Err(error) => self.notice = error,
                }
            }
            Event::SamplePrepared(id, result) => {
                if let Some(editor) = self.editor.as_mut().filter(|e| e.importing == Some(id)) {
                    editor.importing = None;
                    match result {
                        Ok(sample) => {
                            editor.sample = Some(SampleEditor {
                                name: TextEdit::new(sample.name),
                                transcript: TextEdit::new(sample.transcript),
                                wav: sample.wav,
                            });
                        }
                        Err(message) => editor.profile_message = message,
                    }
                }
            }
            Event::Saved(result) => {
                self.saving = false;
                match result {
                    Ok(settings) => {
                        if voice(&settings) != voice(&self.settings) {
                            self.composer_sound = None;
                        }
                        self.settings = settings;
                        self.close_settings();
                        let selected = voice(self.composer_sound());
                        if !matches!(
                            selected,
                            Voice::QwenRu(..) | Voice::OpenVoice { .. } | Voice::Zonos3Mini(..)
                        ) && self.voice_ready(selected)
                        {
                            self.warm(selected);
                        }
                    }
                    Err(error) => self.notice = error,
                }
            }
            Event::InstallProgress(kind, progress) if self.installing == Some(kind) => {
                let label = match progress.stage.as_str() {
                    "gigaam" => "Скачиваем GigaAM RU",
                    "gigaam_check" => "Проверяем распознавание речи",
                    "vosk" => "Скачиваем Vosk TTS",
                    "silero" => "Скачиваем Silero TTS",
                    "rvc" => "Скачиваем три голоса и модели RVC",
                    "rvc_check" => "Проверяем голоса RVC",
                    "openvoice" => "Скачиваем OpenVoice",
                    "openvoice_check" => "Проверяем перенос тембра",
                    "kokoro" => "Скачиваем Kokoro",
                    "piper" => "Скачиваем Piper TTS",
                    "tiny-voca-ru" => "Скачиваем tiny-voca-ru",
                    "xvibe-pocket-tts" => "Скачиваем xVibePocketTTS",
                    "zonos3-mini" => "Скачиваем ZONOS3-Mini",
                    "zonos3-mini_check" => "Проверяем голос из записи",
                    "kokoro-ru" => "Скачиваем Kokoro RU и RUAccent",
                    "ruaccent" => "Скачиваем словари и модели ударений",
                    "qwen-compact" => "Скачиваем Qwen Base 0.6B",
                    "qwen-compact_check" => "Проверяем голос из записи",
                    "qwen-ru" => "Скачиваем Qwen RU и RUAccent",
                    "qwen-ru_check" => "Проверяем голос из записи",
                    "kokoro-ru_check" => "Проверяем голоса Kokoro RU",
                    "unpack" => "Распаковываем модель",
                    "silero_check" => "Проверяем голос Silero",
                    "kokoro_check" => "Проверяем голос Kokoro",
                    "piper_check" => "Проверяем голос Piper TTS",
                    "tiny-voca-ru_check" => "Проверяем оба голоса tiny-voca-ru",
                    "xvibe-pocket-tts_check" => "Проверяем поток xVibePocketTTS",
                    "ready" => "Модели установлены",
                    _ => "Устанавливаем голосовые библиотеки",
                };
                self.progress = progress
                    .percent
                    .map_or_else(|| format!("{label}…"), |p| format!("{label} · {p}%"));
            }
            Event::Installed(kind, result) if self.installing == Some(kind) => {
                self.installing = None;
                match result {
                    Ok(()) => {
                        self.gigaam_ready = self.engine.speech.gigaam_ready();
                        self.vosk_ready = self.engine.speech.vosk_ready();
                        self.silero_ready = self.engine.speech.silero_ready(SileroVersion::V56);
                        self.silero_v4_ready = self.engine.speech.silero_ready(SileroVersion::V4);
                        self.rvc_ready = self.engine.speech.rvc_ready();
                        self.openvoice_ready = self.engine.speech.openvoice_ready();
                        self.kokoro_ready = self.engine.speech.kokoro_ready();
                        self.piper_ready = self.engine.speech.piper_ready();
                        self.tiny_voca_ru_ready = self.engine.speech.tiny_voca_ru_ready();
                        self.xvibe_ready = self.engine.speech.xvibe_ready();
                        self.zonos_ready = self.engine.speech.zonos_ready();
                        self.kokoro_ru_ready = self.engine.speech.kokoro_ru_ready();
                        self.qwen_ru_ready = self.engine.speech.qwen_ru_ready(QwenSize::Ru17);
                        self.qwen_compact_ready =
                            self.engine.speech.qwen_ru_ready(QwenSize::Base06);
                        if kind == Install::Kokoro && self.kokoro_ready {
                            self.warm(Voice::Kokoro);
                        }
                        self.notice = MODELS_INSTALLED.into();
                        if let Some(settings) = self.pending_save.take() {
                            if kind == Install::Zonos3Mini
                                && matches!(voice(&settings), Voice::Zonos3Mini(_, Some(_)))
                                && !self.rvc_ready
                            {
                                self.pending_save = Some(settings);
                                self.install(Install::Rvc(SileroVersion::V56));
                            } else {
                                self.save(settings);
                            }
                        } else if cfg!(windows)
                            && kind == Install::GigaAm
                            && matches!(voice(&self.settings), Voice::Vosk { .. })
                            && !self.vosk_ready
                        {
                            self.install(Install::Vosk);
                        }
                    }
                    Err(error) => {
                        self.pending_save = None;
                        self.saving = false;
                        self.notice = error;
                    }
                }
            }
            Event::Delta(id, text) => {
                if let Some(reply) = self.reply.as_mut().filter(|reply| reply.id == id) {
                    reply.partial.push_str(&text);
                    self.enqueue(id, &text, false);
                } else if let Some(early) = self
                    .live
                    .as_mut()
                    .and_then(|l| l.early.as_mut())
                    .filter(|early| early.reply.id == id)
                {
                    early.reply.partial.push_str(&text);
                }
            }
            Event::Reply(id, result) => {
                if let Some(live) = self.live.as_mut()
                    && let Some(early) = live.early.as_mut().filter(|early| early.reply.id == id)
                {
                    match result {
                        Ok(answer) => early.completed = Some(answer),
                        Err(_) => live.discard_early(),
                    }
                } else {
                    self.finish_reply(id, result);
                }
            }
            Event::ContextReady(id, clip) => {
                if let Some(audio) = self
                    .playback
                    .as_mut()
                    .filter(|p| p.id == id && p.clip == clip)
                {
                    audio.waiting_for_context = false;
                }
            }
            Event::StreamStarted(id, rate, parts) => {
                if let Some(audio) = self.playback.as_mut().filter(|p| p.id == id) {
                    audio.ready.push_back(Prepared::Stream(rate, parts));
                }
            }
            Event::Synthesized(id, result)
                if self.playback.as_ref().is_some_and(|p| p.id == id) =>
            {
                match result {
                    Ok(wav) => {
                        let audio = self.playback.as_mut().unwrap();
                        audio.synthesizing = false;
                        if let Some(wav) = wav {
                            audio.ready.push_back(Prepared::Wav(wav));
                        }
                    }
                    Err(error) => {
                        // Let the current clip and any already prepared audio finish.
                        let audio = self.playback.as_mut().unwrap();
                        audio.synthesizing = false;
                        audio.queue.clear();
                        audio.closed = true;
                        self.notice = error;
                    }
                }
            }
            Event::Playing(id, result) if self.playback.as_ref().is_some_and(|p| p.id == id) => {
                let audio = self.playback.as_mut().unwrap();
                audio.dispatching = false;
                match result {
                    Ok(()) => {
                        if audio.live {
                            self.accept_live();
                        }
                    }
                    Err(error) => {
                        self.stop_playback();
                        self.notice = error;
                    }
                }
            }
            Event::Played(id, clip) => {
                if let Some(audio) = self
                    .playback
                    .as_mut()
                    .filter(|p| p.id == id && p.active == Some(clip))
                {
                    audio.active = None;
                    audio.dispatching = false;
                }
            }
            Event::LiveStarted(id, result) if self.matching_live(id).is_some() => match result {
                Ok(()) => {
                    self.live.as_mut().unwrap().phase = LivePhase::Active;
                }
                Err(error) => {
                    self.live = None;
                    self.notice = error;
                }
            },
            Event::LiveStopped(id, result)
                if self.live.as_ref().is_some_and(|live| live.id == id) =>
            {
                self.live = None;
                if let Err(error) = result {
                    self.notice = error;
                }
            }
            Event::InterruptTranscript(id, playback, text) => {
                if self
                    .playback
                    .as_ref()
                    .is_some_and(|p| p.live && p.id == playback)
                    && self.live.as_ref().is_some_and(|live| {
                        live.id == id && live.pending > 0 && !live.echo(&text, true)
                    })
                    && is_spoken_interruption(&text)
                {
                    self.cancel_reply();
                }
            }
            Event::EarlyTranscript(id, pause, text) => {
                if !self.live.as_ref().is_some_and(|live| {
                    live.id == id
                        && (live.echo(&text, self.playback.as_ref().is_some_and(|p| p.live))
                            || (live.speech_over_reply && is_stop_command(&text)))
                }) {
                    self.start_early(id, pause, text);
                }
            }
            Event::SpeechResumed(id) => {
                if let Some(live) = self.matching_live(id) {
                    live.discard_early();
                }
            }
            Event::SpeechStart(id) => {
                let playing = self.playback.as_ref().is_some_and(|p| p.live);
                if let Some(live) = self.matching_live(id) {
                    live.speech_over_reply = playing;
                    live.echo_candidate =
                        playing || live.echo_until.is_some_and(|until| Instant::now() < until);
                    live.discard_early();
                    live.tried_early = false;
                    live.talking = true;
                    live.pending += 1;
                    self.prepare_live_connection();
                    if self.settings.fast_chat() {
                        if let Voice::QwenRu(profile, size) = voice(self.composer_sound()) {
                            let engine = Arc::clone(&self.engine);
                            self.runtime
                                .spawn_blocking(move || engine.speech.prepare_turn(profile, size));
                        }
                    }
                }
            }
            Event::Recognizing(id) => {
                if let Some(live) = self.matching_live(id) {
                    live.talking = false;
                }
            }
            #[cfg(target_os = "macos")]
            Event::SystemEchoCancellation(id, enabled) => {
                if let Some(live) = self.matching_live(id) {
                    live.system_echo_cancellation = enabled;
                }
            }
            Event::Transcript(id, result) => {
                let playing = self.playback.as_ref().is_some_and(|p| p.live);
                if let Ok(transcript) = &result
                    && let Some(live) = self.matching_live(id).filter(|live| live.pending > 0)
                {
                    let echo = live.echo(&transcript.text, playing);
                    let over_reply = live.speech_over_reply;
                    let stop = over_reply && is_stop_command(&transcript.text);
                    if echo || stop || (over_reply && !is_spoken_interruption(&transcript.text)) {
                        live.pending -= 1;
                        live.echo_candidate = false;
                        live.talking = false;
                        live.discard_early();
                        if stop && !echo && playing {
                            self.cancel_reply();
                        }
                        return;
                    }
                }
                if let Some(live) = self.matching_live(id).filter(|live| live.pending > 0) {
                    live.pending -= 1;
                    live.echo_candidate = false;
                    match result {
                        Ok(transcript) if !transcript.text.trim().is_empty() => {
                            live.talking = false;
                            live.pending = 0;
                            let turn: String =
                                transcript.text.trim().chars().take(12_000).collect();
                            live.input.clone_from(&turn);
                            if let Some(early) = live.confirm(transcript.pause.as_ref(), &turn) {
                                self.promote_early(early);
                            } else {
                                self.request(turn, true);
                            }
                        }
                        Ok(_) => live.discard_early(),
                        Err(error) => {
                            live.discard_early();
                            self.notice = error;
                        }
                    }
                }
            }
            Event::LiveError(id, error) if self.matching_live(id).is_some() => {
                self.stop_live();
                self.notice = error;
            }
            Event::RecordingStarted(result) => match result {
                Ok(()) => {
                    let id = self.id();
                    self.recording = Recording::Active {
                        id,
                        at: Instant::now(),
                    };
                    let events = self.events.clone();
                    self.record_clock = Some(self.runtime.spawn(async move {
                        for _ in 0..150 {
                            tokio::time::sleep(Duration::from_millis(200)).await;
                            if !events.send(Event::RecordingTick(id)) {
                                break;
                            }
                        }
                    }));
                }
                Err(error) => {
                    self.recording = Recording::Idle;
                    self.notice = error;
                }
            },
            Event::RecordingTick(id) => {
                if matches!(self.recording, Recording::Active {id: current, at} if current == id && at.elapsed() >= Duration::from_secs(30))
                {
                    self.finish_record();
                }
            }
            Event::Recorded(result) => {
                self.recording = Recording::Idle;
                match result {
                    Ok(text) if !text.trim().is_empty() => {
                        self.append_draft(text);
                        tx.focus("composer", false);
                    }
                    Ok(_) => {
                        self.notice =
                            "Речь не распознана. Попробуйте записать реплику ещё раз.".into()
                    }
                    Err(error) => self.notice = error,
                }
            }
            _ => {}
        }
    }

    pub fn example(&mut self) {
        self.chat_mut().messages = vec![
            ChatMessage { spoken: None, role: Role::User, content: "Что такое живой разговор?".into() },
            ChatMessage { spoken: None, role: Role::Assistant, content: "Это голосовой режим. После короткой паузы Эфир распознаёт вашу реплику и озвучивает ответ по мере его появления.\n\nЧтобы задать следующий вопрос, начните говорить.".into() },
            ChatMessage { spoken: None, role: Role::User, content: "Тогда расскажи про локальные голоса.".into() },
        ];
        self.chat_mut().draft = TextEdit::new("Как выбрать голос для разговора?");
        self.key_source = KeySource::File;
        self.loading_key = false;
        self.gigaam_ready = true;
        self.vosk_ready = true;
        self.silero_ready = true;
    }

    #[cfg(feature = "ui-checks")]
    pub fn example_live(&mut self, phase: LivePhase, talking: bool) {
        self.example();
        let mut live = Live::new(0);
        live.phase = phase;
        live.talking = talking;
        live.mic_level.set(0.55);
        self.live = Some(live);
    }

    #[cfg(feature = "ui-checks")]
    pub fn example_live_reply(&mut self) {
        self.example_live(LivePhase::Active, false);
        self.begin_playback(1, Voice::Kokoro, false, Some(Vec::new()), false);
        if let Some(audio) = &mut self.playback {
            audio.ready.clear();
            audio.live = true;
            audio.active = Some(1);
        }
    }
}

fn play_stream(
    rate: u32,
    parts: mpsc::Receiver<Vec<u8>>,
    cancelled: &AtomicBool,
    id: u32,
    clip: u32,
    events: &Events,
    buffer_replay: bool,
) {
    let result = AudioOutput::open(AudioOutputSpec::new(SampleFormat::I16, rate, 1))
        .map_err(|error| error.to_string())
        .and_then(|output| {
            feed_stream(&output, parts, cancelled, buffer_replay, || {
                events.send(Event::Playing(id, Ok(())));
            })
        });
    match result {
        Ok(()) if !cancelled.load(Ordering::Acquire) => {
            events.send(Event::Played(id, clip));
        }
        Err(error) => {
            events.send(Event::Playing(id, Err(error)));
        }
        _ => {}
    }
}

// Keep one output device and sample clock for the entire passage. The worker
// can finish well ahead of the sound card, so a push may only consume a prefix.
fn feed_stream(
    output: &AudioOutput,
    parts: mpsc::Receiver<Vec<u8>>,
    cancelled: &AtomicBool,
    buffer_replay: bool,
    started: impl FnOnce(),
) -> Result<(), String> {
    let threshold = if buffer_replay {
        (output.sample_rate() as usize / 4).min(output.capacity_frames()) * 2
    } else {
        1
    };
    let tick = Duration::from_millis(10);
    let mut buffered_bytes = 0;
    let mut started = Some(started);
    let mut draining = false;
    while !cancelled.load(Ordering::Acquire) {
        match output.state() {
            AudioOutputState::DeviceLost(error) => return Err(error),
            AudioOutputState::Ended => return Ok(()),
            _ => {}
        }
        if draining {
            std::thread::sleep(tick);
            continue;
        }
        let part = match parts.recv_timeout(tick) {
            Ok(part) => part,
            Err(mpsc::RecvTimeoutError::Timeout) => continue,
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                if let Some(notify) = started.take() {
                    if buffered_bytes == 0 {
                        return Ok(());
                    }
                    output.play();
                    notify();
                }
                output.finish();
                draining = true;
                continue;
            }
        };
        let mut pcm = part.as_slice();
        while !pcm.is_empty() && !cancelled.load(Ordering::Acquire) {
            match output.push_bytes(pcm) {
                Ok(0) | Err(rune::AudioPushError::Full) => std::thread::sleep(tick),
                Ok(count) => {
                    pcm = &pcm[count..];
                    buffered_bytes += count;
                    if buffered_bytes >= threshold
                        && let Some(notify) = started.take()
                    {
                        output.play();
                        notify();
                    }
                }
                Err(error) => return Err(error.to_string()),
            }
        }
    }
    output.pause();
    output.flush();
    Ok(())
}

fn play_clip(wav: &[u8], cancelled: &AtomicBool, id: u32, clip: u32, events: &Events) {
    let player = AudioClip::from_wav_bytes(wav)
        .map_err(|error| error.to_string())
        .and_then(|clip| AudioClipPlayer::open(clip).map_err(|error| error.to_string()));
    match player {
        Ok(player) if !cancelled.load(Ordering::Acquire) => {
            player.play();
            events.send(Event::Playing(id, Ok(())));
            loop {
                if cancelled.load(Ordering::Acquire) {
                    player.stop();
                    return;
                }
                match player.state() {
                    AudioOutputState::Ended => break,
                    AudioOutputState::DeviceLost(error) => {
                        events.send(Event::Playing(id, Err(error)));
                        return;
                    }
                    _ => {}
                }
                std::thread::sleep(Duration::from_millis(12));
            }
            events.send(Event::Played(id, clip));
        }
        Ok(_) => (),
        Err(error) => {
            events.send(Event::Playing(id, Err(error)));
        }
    }
}

impl Drop for State {
    fn drop(&mut self) {
        self.cancel_reply();
        if self.live.is_some() {
            let _ = self.engine.stop_live();
        }
        if !matches!(self.recording, Recording::Idle) {
            let _ = self.engine.microphone.stop();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn live_panel_takes_the_composers_place_without_resizing_the_transcript() {
        for size in [(980.0, 740.0), (490.0, 560.0)] {
            let mut state = State::new();
            state.example();
            let draft = state.chat().draft.text.clone();
            let mut rt =
                rune::Runtime::new(state, crate::ui::view, size, rune::Env::new(true, 1.0));
            let rect = |rt: &rune::Runtime<State>, key| {
                rt.elements()
                    .into_iter()
                    .find(|e| e.key.as_deref() == Some(key))
                    .unwrap()
                    .rect
            };
            rt.frame(1.0 / 60.0);
            let transcript = rect(&rt, "transcript");
            rt.update(|s, tx| {
                tx.instant();
                s.live = Some(Live::new(0));
            });
            rt.frame(1.0 / 60.0);
            assert_eq!(rect(&rt, "transcript"), transcript);
            let panel = rect(&rt, "live-panel");
            rt.update(|s, _| {
                let live = s.live.as_mut().unwrap();
                live.phase = LivePhase::Active;
                live.talking = true;
                live.mic_level.set(0.8);
            });
            rt.frame(1.0 / 60.0);
            assert_eq!(rect(&rt, "live-panel"), panel);
            assert_eq!(rect(&rt, "transcript"), transcript);
            rt.update(|s, _| {
                s.live = None;
                assert_eq!(s.chat().draft.text, draft);
            });
            rt.frame(1.0 / 60.0);
            assert_eq!(rect(&rt, "transcript"), transcript);
            assert!(rt.find("composer").is_some());
        }
    }

    #[test]
    fn navigation_replaces_the_whole_screen_on_the_first_frame() {
        for size in [(980.0, 740.0), (490.0, 560.0)] {
            let mut state = State::new();
            state.example();
            let mut runtime =
                rune::Runtime::new(state, crate::ui::view, size, rune::Env::new(true, 1.0));
            runtime.frame(1.0 / 60.0);

            for (button, outgoing, incoming) in [
                ("recognition-status", "conversation", "model-library"),
                ("Разговор", "model-library", "chat-settings"),
                ("close-settings", "settings", "conversation"),
                ("new-chat", "message-0", "composer"),
            ] {
                let (x, y) = runtime.find(button).unwrap();
                runtime.pointer_move(x, y);
                runtime.pointer_down(x, y);
                runtime.pointer_up(x, y);
                runtime.frame(1.0 / 60.0);
                let elements = runtime.elements();
                assert!(
                    elements.iter().all(|e| e.key.as_deref() != Some(outgoing)),
                    "{outgoing} is still present after pressing {button} at {size:?}"
                );
                let screen = elements
                    .iter()
                    .find(|e| e.key.as_deref() == Some(incoming))
                    .unwrap();
                assert_eq!(screen.opacity, 1.0, "{incoming} at {size:?}");
                assert_eq!(screen.rect, screen.target, "{incoming} at {size:?}");
            }
        }
    }

    #[test]
    fn panels_toggle_independently_and_preserve_the_draft() {
        for size in [(980.0, 740.0), (490.0, 560.0)] {
            let mut state = State::new();
            state.example();
            state.settings.topic = "Очень длинное название разговора ".repeat(10);
            let draft = state.chat().draft.text.clone();
            let mut runtime =
                rune::Runtime::new(state, crate::ui::view, size, rune::Env::new(true, 1.0));
            runtime.frame(1.0 / 60.0);
            let panels = ["chat-tabs", "composer-area"];
            let buttons = ["toggle-sidebar", "toggle-composer"];
            let anchors = buttons.map(|key| runtime.find(key).unwrap());
            let click = |rt: &mut rune::Runtime<State>, key| {
                let (x, y) = rt.find(key).unwrap();
                rt.pointer_move(x, y);
                rt.pointer_down(x, y);
                rt.pointer_up(x, y);
                rt.frame(1.0 / 60.0);
            };
            for (i, button) in buttons.iter().enumerate() {
                click(&mut runtime, button);
                for (j, panel) in panels.iter().enumerate() {
                    assert_eq!(
                        runtime
                            .elements()
                            .iter()
                            .any(|e| e.key.as_deref() == Some(panel)),
                        j > i,
                        "{panel} at {size:?}"
                    );
                }
                assert_eq!(buttons.map(|key| runtime.find(key).unwrap()), anchors);
            }
            assert!(runtime.find("new-chat").is_some());
            assert!(runtime.find("open-settings").is_some());
            for button in buttons {
                click(&mut runtime, button);
            }
            for panel in panels {
                assert!(runtime.find(panel).is_some());
            }
            runtime.update(|state, _| assert_eq!(state.chat().draft.text, draft));
        }
    }

    #[test]
    fn composer_stays_fixed_and_history_keeps_its_position() {
        let keys = [
            "composer-scroll",
            "record",
            "live-chat",
            "stop-audio",
            "composer-status",
            "send",
            "composer-models",
            "composer-model",
            "composer-tts",
            "composer-voice",
        ];
        for size in [(980.0, 740.0), (490.0, 560.0)] {
            let mut state = State::new();
            state.example();
            state.notice.clear();
            state.composer_sound = Some(Settings::default());
            for index in 0..28 {
                state.chat_mut().messages.push(ChatMessage::new(
                    if index % 2 == 0 {
                        Role::User
                    } else {
                        Role::Assistant
                    },
                    format!("Реплика {index}. Разговор о голосовых моделях."),
                    SpeechHints::default(),
                ));
            }
            let mut runtime =
                rune::Runtime::new(state, crate::ui::view, size, rune::Env::new(true, 1.0));
            runtime.frame(1.0 / 60.0);
            let positions = |rt: &rune::Runtime<State>| {
                let elements = rt.elements();
                keys.map(|key| {
                    elements
                        .iter()
                        .find(|e| e.key.as_deref() == Some(key))
                        .unwrap()
                        .rect
                })
            };
            let baseline = positions(&runtime);
            runtime.update(|_, tx| tx.focus("composer", false));
            runtime.frame(1.0 / 60.0);
            runtime.paste("Длинный черновик.\n".repeat(12));
            runtime.frame(1.0 / 60.0);
            assert!(runtime.scroll_offset_f64("composer-scroll").unwrap().1 > 0.0);
            assert_eq!(positions(&runtime), baseline);

            runtime.update(|_, tx| tx.scroll_to_instant("messages", 0.0, 96.0));
            runtime.frame(1.0 / 60.0);
            runtime.frame(1.0 / 60.0);
            assert!(runtime.find("jump-latest").is_some());
            let scrolled = runtime.scroll_offset_f64("messages").unwrap().1;

            runtime.update(|s, _| {
                s.notice = "Проверьте подключение. ".repeat(9);
                s.recording = Recording::Recognizing;
                s.settings.model = "long-model-id-".repeat(12);
                s.chat_mut().messages.push(ChatMessage::new(
                    Role::Assistant,
                    "Новое сообщение.".into(),
                    SpeechHints::default(),
                ));
            });
            runtime.frame(1.0 / 60.0);
            assert_eq!(positions(&runtime), baseline);
            assert_eq!(runtime.scroll_offset_f64("messages").unwrap().1, scrolled);

            let (x, y) = runtime.find("jump-latest").unwrap();
            runtime.pointer_move(x, y);
            runtime.pointer_down(x, y);
            runtime.pointer_up(x, y);
            runtime.frame(1.0 / 60.0);
            runtime.frame(1.0 / 60.0);
            assert!(runtime.scroll_offset_f64("messages").unwrap().1 > scrolled);
            assert!(runtime.find("jump-latest").is_none());
            assert_eq!(positions(&runtime), baseline);
            runtime.update(|s, _| {
                s.recording = Recording::Idle;
                s.chat_mut().draft = TextEdit::new("Короткая реплика");
            });
            runtime.frame(1.0 / 60.0);
            assert_eq!(runtime.scroll_offset_f64("composer-scroll").unwrap().1, 0.0);
            assert_eq!(positions(&runtime), baseline);
        }
    }

    #[test]
    fn reply_uses_composer_voice_and_preserves_chat_settings_and_default_voice() {
        let mut state = State::new();
        state.settings.tts_engine = TtsEngine::Vosk;
        state.settings.voice = 0;
        state.select_composer_sound(|values| values.voice = 3);
        state.select_composer_sound(|values| values.tts_engine = TtsEngine::Piper);
        assert!(matches!(voice(state.composer_sound()), Voice::Piper));
        state.select_composer_sound(|values| values.tts_engine = TtsEngine::Vosk);
        state.settings.model = "current-chat-model".into();
        state.settings.prompt = "Новый промпт.".into();
        for live in [false, true] {
            let request = reply_settings(&state.settings, state.composer_sound(), live);
            assert!(matches!(voice(&request), Voice::Vosk { speaker: 3 }));
            assert_eq!(request.model, state.settings.model);
            assert!(request.prompt.starts_with(&state.settings.prompt));
        }
        assert!(matches!(voice(&state.settings), Voice::Vosk { speaker: 0 }));
    }

    fn provisional() -> (State, PauseHint) {
        let mut state = State::new();
        state.settings = Settings {
            model: Settings::DEEPSEEK_FAST.into(),
            early_replies: true,
            ..Default::default()
        };
        state.silero_ready = true;
        state.gigaam_ready = true;
        let mut live = Live::new(1);
        live.phase = LivePhase::Active;
        live.talking = true;
        live.pending = 1;
        live.tried_early = true;
        let pause = PauseHint::new();
        pause.recognized("Как дела?");
        live.early = Some(EarlyReply {
            pause: pause.clone(),
            reply: Reply {
                id: 42,
                content: "Как дела?".into(),
                partial: String::new(),
                hints: SpeechHints {
                    stress: true,
                    focus: true,
                },
                voice: voice(state.composer_sound()),
                live: true,
                task: state.runtime.spawn(std::future::pending()),
            },
            completed: None,
        });
        state.live = Some(live);
        (state, pause)
    }

    #[test]
    #[cfg(target_os = "macos")]
    #[cfg(target_arch = "aarch64")]
    fn qwen_short_opener_only_for_spoken_fast_chat() {
        let mut settings = Settings {
            tts_engine: crate::settings::TtsEngine::QwenRu,
            model: Settings::DEEPSEEK_FAST.into(),
            ..Default::default()
        };
        for live in [true, false] {
            assert_eq!(
                reply_settings(&settings, &settings, live)
                    .prompt
                    .matches("до семи слов")
                    .count(),
                1
            );
        }
        settings.quick_replies = false;
        assert_eq!(
            reply_settings(&settings, &settings, false).prompt,
            settings.prompt
        );
        settings.quick_replies = true;
        settings.auto_speak = false;
        assert_eq!(
            reply_settings(&settings, &settings, false).prompt,
            settings.prompt
        );
    }

    #[test]
    #[cfg(target_os = "macos")]
    fn stress_instruction_is_per_request_and_only_for_silero_deepseek() {
        use crate::settings::TtsEngine;
        let mut settings = Settings {
            tts_engine: TtsEngine::Silero,
            model: Settings::DEEPSEEK_FAST.into(),
            prompt: "Моя инструкция.".into(),
            ..Default::default()
        };
        for version in [SileroVersion::V4, SileroVersion::V56] {
            settings.silero_version = version;
            for live in [true, false] {
                let request = reply_settings(&settings, &settings, live);
                assert!(request.prompt.starts_with(&settings.prompt));
                assert_eq!(request.prompt.matches("U+0301").count(), 1);
                assert_eq!(request.prompt.contains("до семи слов"), live);
            }
        }
        assert_eq!(settings.prompt, "Моя инструкция.");
        settings.silero_stress = false;
        assert_eq!(
            reply_settings(&settings, &settings, false).prompt,
            settings.prompt
        );
        settings.silero_stress = true;
        settings.tts_engine = TtsEngine::Vosk;
        assert_eq!(
            reply_settings(&settings, &settings, false).prompt,
            settings.prompt
        );
        settings.tts_engine = TtsEngine::Silero;
        settings.model = "another-model".into();
        assert_eq!(
            reply_settings(&settings, &settings, false).prompt,
            settings.prompt
        );
    }

    #[test]
    #[cfg(target_os = "macos")]
    fn intonation_is_independent_of_stress_and_configurable_for_openvoice() {
        use crate::settings::{Intonation, OpenVoiceSource, SileroVoice, TtsEngine};
        let mut settings = Settings {
            tts_engine: TtsEngine::Silero,
            model: Settings::DEEPSEEK_FAST.into(),
            silero_stress: false,
            silero_voice: SileroVoice::Eugene,
            ..Default::default()
        };
        assert!(!settings.use_silero_focus());
        for style in [
            Intonation::Conversational,
            Intonation::Expressive,
            Intonation::Natural,
        ] {
            settings.silero_intonation = style;
            assert!(settings.use_silero_focus());
            let request = reply_settings(&settings, &settings, true);
            assert!(request.prompt.contains("‹сегодня›"));
            assert_eq!(
                request.prompt.contains("собеседнику вслух"),
                style == Intonation::Natural
            );
            assert!(!request.prompt.contains("U+0301"));
            assert!(
                matches!(voice(&settings), Voice::Silero { intonation, .. } if intonation == style)
            );
        }
        settings.silero_version = SileroVersion::V4;
        assert!(!settings.use_silero_focus());
        settings.silero_version = SileroVersion::V56;
        settings.silero_voice = SileroVoice::Host;
        assert!(voice(&settings) == Voice::HOST);
        assert!(!settings.use_silero_focus());
        settings.openvoice_source = OpenVoiceSource::Eugene;
        settings.openvoice_intonation = Intonation::Conversational;
        assert!(settings.use_silero_focus());
        assert!(matches!(
            voice(&settings),
            Voice::OpenVoice {
                profile: ProfileId::Recording,
                source: OpenVoiceSource::Eugene,
                intonation: Intonation::Conversational,
            }
        ));
        let request = reply_settings(&settings, &settings, false);
        assert!(request.prompt.contains("‹сегодня›"));
        assert!(!request.prompt.contains("собеседнику вслух"));
        settings.silero_voice = SileroVoice::Eugene;
        assert_eq!(settings.intonation(), Intonation::Natural);
        settings.model = "other".into();
        assert!(!settings.use_silero_focus());
    }

    #[test]
    fn zonos_and_xvibe_send_a_short_reply_together() {
        let (mut state, _) = provisional();
        let opener = "Привет! Всё нормально, на связи.";
        let question = "А у тебя как?";
        for selected in [
            Voice::Zonos3Mini(ProfileId::Eugene, None),
            Voice::XVibePocketTts {
                speaker: XVibeVoice::Profile(ProfileId::Eugene),
            },
        ] {
            for streamed in [false, true] {
                state.begin_playback(42, selected, false, Some(vec![]), true);
                state.playback.as_mut().unwrap().closed = false;
                let expected = format!("{opener} {question}");
                if streamed {
                    state.enqueue(42, opener, false);
                    assert_eq!(state.playback.as_mut().unwrap().next_text(false), None);
                    state.enqueue(42, &format!(" {question}"), false);
                    assert_eq!(state.playback.as_mut().unwrap().next_text(false), None);
                    state.enqueue(42, "", true);
                } else {
                    state.enqueue(42, &expected, true);
                }
                let audio = state.playback.as_mut().unwrap();
                assert_eq!(audio.next_text(false).as_deref(), Some(expected.as_str()));
                assert_eq!(audio.next_text(false), None);
            }
        }
    }

    #[test]
    fn zonos_whole_reply_waits_until_stream_finishes() {
        let (mut state, _) = provisional();
        state.settings.zonos_whole_reply = true;
        state.begin_playback(
            42,
            Voice::Zonos3Mini(ProfileId::Eugene, None),
            false,
            Some(vec![]),
            true,
        );
        state.playback.as_mut().unwrap().closed = false;
        let sentence = "Сегодня мы встретились с друзьями и пошли гулять по парку.";
        let text = format!(
            "{} Завтра пойдём снова.",
            format!("{sentence} ").repeat(4).trim()
        );
        state.enqueue(42, &text, false);
        assert_eq!(state.playback.as_mut().unwrap().next_text(false), None);
        state.enqueue(42, "", true);
        assert_eq!(
            state.playback.as_mut().unwrap().next_text(false).as_deref(),
            Some(text.as_str())
        );
        assert_eq!(state.playback.as_mut().unwrap().next_text(false), None);
    }

    #[test]
    fn zonos_starts_long_replies_before_the_text_is_complete() {
        let (mut state, _) = provisional();
        state.begin_playback(
            42,
            Voice::Zonos3Mini(ProfileId::Eugene, None),
            false,
            Some(vec![]),
            true,
        );
        state.playback.as_mut().unwrap().closed = false;
        state.enqueue(42, "Привет! Всё нормально, на связи. ", false);
        assert_eq!(state.playback.as_mut().unwrap().next_text(false), None);
        let sentence = "Сегодня мы встретились с друзьями и пошли гулять по парку.";
        state.enqueue(42, &format!("{sentence} ").repeat(4), false);
        let audio = state.playback.as_mut().unwrap();
        assert!(!audio.closed);
        assert_eq!(
            audio.next_text(false).as_deref(),
            Some("Привет! Всё нормально, на связи.")
        );
        assert_eq!(audio.next_text(false).as_deref(), Some(sentence));
    }

    #[test]
    #[cfg(target_os = "macos")]
    fn natural_speech_starts_immediately_and_only_waits_during_playback() {
        let (mut state, _) = provisional();
        let selected = voice(&Settings {
            tts_engine: crate::settings::TtsEngine::Silero,
            silero_intonation: Intonation::Natural,
            ..Default::default()
        });
        // A preview buffer skips device and model warmup in this queue test.
        state.begin_playback(42, selected, false, Some(vec![]), true);
        let audio = state.playback.as_mut().unwrap();
        audio.closed = false;
        audio.ready.clear();
        state.enqueue(42, "Слышишь?", false);
        let audio = state.playback.as_mut().unwrap();
        assert_eq!(audio.next_text(false).as_deref(), Some("Слышишь?"));
        audio.active = Some(1);
        audio.clip = 1;
        state.enqueue(42, " Тут тихо. За", false);
        assert_eq!(state.playback.as_mut().unwrap().next_text(false), None);
        state.enqueue(42, " окном дождь. А", false);
        let audio = state.playback.as_mut().unwrap();
        assert_eq!(
            audio.next_text(false).as_deref(),
            Some("Тут тихо. За окном дождь.")
        );
        state.enqueue(42, " дома тепло. И", false);
        let audio = state.playback.as_mut().unwrap();
        audio.active = None;
        assert_eq!(audio.next_text(false).as_deref(), Some("А дома тепло."));
    }

    #[test]
    fn focus_is_invisible_across_delta_boundaries_and_retained_for_silero() {
        let (mut state, pause) = provisional();
        let mut tx = Tx::default();
        let marked = "У двери ‹замо́к›.";
        let early = state
            .live
            .as_mut()
            .unwrap()
            .confirm(Some(&pause), "Как дела?")
            .unwrap();
        state.promote_early(early);
        for ch in marked.chars() {
            state.handle(Event::Delta(42, ch.to_string()), &mut tx);
            assert!(
                !state
                    .reply
                    .as_ref()
                    .unwrap()
                    .display_text()
                    .contains(['‹', '›', '\u{301}'])
            );
        }
        state.handle(Event::Reply(42, Ok(marked.into())), &mut tx);
        let message = &state.chat().messages[1];
        assert_eq!(message.content, "У двери замок.");
        assert_eq!(message.spoken.as_deref(), Some(marked));
        assert_eq!(state.playback.as_ref().unwrap().queue, [marked]);
        assert_eq!(
            SpeechHints {
                stress: false,
                focus: true
            }
            .chat_text(marked),
            "У двери замо́к."
        );
        assert_eq!(SpeechHints::default().chat_text(marked), marked);
    }

    #[test]
    fn separate_streamed_stress_marks_reach_playback_and_replay_only() {
        use crate::settings::SileroVoice;
        let (mut state, pause) = provisional();
        let mut tx = Tx::default();
        let marked = "Я плачу́ за кофе, а пла́чу от счастья.";
        let plain = "Я плачу за кофе, а плачу от счастья.";
        state.handle(Event::Delta(42, "Я плачу".into()), &mut tx);
        let early = state
            .live
            .as_mut()
            .unwrap()
            .confirm(Some(&pause), "Как дела?")
            .unwrap();
        state.promote_early(early);
        for delta in ["\u{301}", " за кофе, а пла", "\u{301}чу от счастья."] {
            state.handle(Event::Delta(42, delta.into()), &mut tx);
            assert!(
                !state
                    .reply
                    .as_ref()
                    .unwrap()
                    .display_text()
                    .contains('\u{301}')
            );
        }
        assert_eq!(state.reply.as_ref().unwrap().display_text(), plain);
        state.handle(Event::Reply(42, Ok(marked.into())), &mut tx);
        assert_eq!(state.playback.as_ref().unwrap().queue, [marked]);
        let message = &state.chat().messages[1];
        assert_eq!(message.content, plain);
        for version in [SileroVersion::V4, SileroVersion::V56] {
            let voice = Voice::Silero {
                speaker: SileroVoice::Eugene,
                version,
                intonation: crate::settings::Intonation::Conversational,
                tuning: None,
                maximum: false,
                smooth: false,
            };
            assert_eq!(message.replay_text(voice), marked);
        }
        assert_eq!(message.replay_text(Voice::Vosk { speaker: 1 }), plain);
        assert_eq!(
            ChatMessage::new(Role::User, marked.into(), SpeechHints::default()).content,
            marked
        );
    }

    #[test]
    fn early_requests_require_both_switches_and_the_fast_model() {
        for (quick, early, model) in [
            (true, false, Settings::DEEPSEEK_FAST),
            (false, true, Settings::DEEPSEEK_FAST),
            (true, true, "another-model"),
        ] {
            let (mut state, pause) = provisional();
            let live = state.live.as_mut().unwrap();
            live.discard_early();
            live.tried_early = false;
            state.settings.quick_replies = quick;
            state.settings.early_replies = early;
            state.settings.model = model.into();
            state.start_early(1, pause, "Как дела?".into());
            assert!(!state.live.as_ref().unwrap().tried_early);
        }
    }

    #[test]
    fn early_stream_is_private_until_confirmed_and_plays_once() {
        for completed in [false, true] {
            let (mut state, pause) = provisional();
            let mut tx = Tx::default();
            let answer = "Всё хорошо!";
            state.handle(Event::Delta(42, "Всё ".into()), &mut tx);
            if completed {
                state.handle(Event::Reply(42, Ok(answer.into())), &mut tx);
            }
            assert!(state.playback.is_none() && state.reply.is_none());
            assert!(state.chat().messages.is_empty());
            let early = state
                .live
                .as_mut()
                .unwrap()
                .confirm(Some(&pause), "Как дела?")
                .unwrap();
            state.promote_early(early);
            if !completed {
                assert_eq!(state.reply.as_ref().unwrap().partial, "Всё ");
                state.handle(Event::Delta(42, "хорошо!".into()), &mut tx);
                state.handle(Event::Reply(42, Ok(answer.into())), &mut tx);
            }
            assert_eq!(state.chat().messages.len(), 2);
            assert_eq!(state.chat().messages[1].content, answer);
            assert_eq!(state.playback.as_ref().unwrap().queue, [answer]);
        }
    }

    #[test]
    fn playback_echo_matches_approximate_phrases_but_not_new_speech() {
        let answer = "Похоже, вы повторили мою фразу. Давайте по делу: что переводим — язык, направление и объём?";
        assert!(is_playback_echo(
            "давайте по делу что переводим язык направление и объём",
            answer
        ));
        assert!(is_playback_echo(
            "давайте по делу что перевести язык направление и объём",
            answer
        ));
        assert!(!is_playback_echo(
            "Подожди, переведи пожалуйста на английский",
            answer
        ));
        assert!(!is_playback_echo("стоп", answer));
    }

    #[test]
    #[cfg(target_os = "macos")]
    fn live_preview_stops_the_matching_reply_without_closing_the_mic_turn() {
        let (mut state, _) = provisional();
        let reply = state.live.as_mut().unwrap().early.take().unwrap().reply;
        state.begin_playback(reply.id, reply.voice, true, Some(Vec::new()), false);
        state.reply = Some(reply);
        state.live.as_mut().unwrap().echo_text = "Скажите стоп в любой момент.".into();

        let mut tx = Tx::default();
        for (playback, text) in [(41, "другой вопрос"), (42, "скажите стоп"), (42, "стоп")]
        {
            state.handle(
                Event::InterruptTranscript(1, playback, text.into()),
                &mut tx,
            );
            assert!(state.playback.is_some());
        }
        state.handle(
            Event::InterruptTranscript(1, 42, "другой вопрос".into()),
            &mut tx,
        );
        assert!(state.reply.is_none() && state.playback.is_none());
        let live = state.live.as_ref().unwrap();
        assert!(live.talking && live.pending == 1);
    }

    #[test]
    fn resumed_speech_aborts_and_ignores_late_output() {
        let (mut state, pause) = provisional();
        let mut tx = Tx::default();
        let task = state
            .live
            .as_ref()
            .unwrap()
            .early
            .as_ref()
            .unwrap()
            .reply
            .task
            .abort_handle();
        state.handle(Event::SpeechResumed(1), &mut tx);
        state.handle(Event::Delta(42, "старый ответ".into()), &mut tx);
        state.handle(Event::Reply(42, Ok("старый ответ".into())), &mut tx);
        state.handle(
            Event::EarlyTranscript(1, pause, "Как дела?".into()),
            &mut tx,
        );
        assert!(state.live.as_ref().unwrap().early.is_none());
        assert!(
            state.chat().messages.is_empty() && state.playback.is_none() && state.reply.is_none()
        );
        state.runtime.block_on(async {
            tokio::time::timeout(Duration::from_secs(1), async {
                while !task.is_finished() {
                    tokio::task::yield_now().await;
                }
            })
            .await
            .unwrap();
        });
    }

    #[test]
    fn failed_preview_never_publishes_partial_text_or_error() {
        let (mut state, pause) = provisional();
        let mut tx = Tx::default();
        state.notice.clear();
        state.handle(Event::Delta(42, "Начало".into()), &mut tx);
        state.handle(Event::Reply(42, Err("Ошибка".into())), &mut tx);
        assert!(
            state
                .live
                .as_mut()
                .unwrap()
                .confirm(Some(&pause), "Как дела?")
                .is_none()
        );
        assert!(state.notice.is_empty() && state.chat().messages.is_empty());
        assert!(state.playback.is_none() && state.reply.is_none());
    }

    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    #[test]
    #[ignore = "requires installed Qwen RU and a macOS output device (muted)"]
    fn stream_recording_to_muted_device() {
        check_device(Voice::QwenRu(ProfileId::Recording, QwenSize::Ru17));
    }

    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    #[test]
    #[ignore = "requires installed Qwen RU and a macOS output device (muted)"]
    fn stream_eugene_to_muted_device() {
        check_device(Voice::QwenRu(ProfileId::Eugene, QwenSize::Ru17));
    }

    #[cfg(target_os = "macos")]
    #[test]
    #[ignore = "requires installed Silero, OpenVoice and a macOS output device (muted)"]
    fn stream_host_to_muted_device() {
        check_device(Voice::HOST);
    }

    #[cfg(target_os = "macos")]
    #[test]
    #[ignore = "requires installed xVibePocketTTS and a macOS output device (muted)"]
    fn stream_xvibe_to_muted_device() {
        check_device(Voice::XVibePocketTts {
            speaker: crate::settings::XVibeVoice::MaleDeep,
        });
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn maximum_quality_preserves_voice_selection_and_rates() {
        use crate::settings::{SileroVoice, TtsEngine};
        let mut settings = Settings {
            tts_engine: TtsEngine::Silero,
            silero_voice: SileroVoice::Eugene,
            ..Default::default()
        };
        assert_eq!(voice(&settings).output_rate(), 22_050);
        assert!(!voice(&settings).streams());
        settings.silero_max_quality = true;
        settings.silero_smooth_eugene = true;
        assert!(matches!(
            voice(&settings),
            Voice::Silero { smooth: true, .. }
        ));
        assert_eq!(voice(&settings).output_rate(), 48_000);
        assert!(voice(&settings).streams());
        settings.silero_voice = SileroVoice::Chonishvili;
        assert!(matches!(
            voice(&settings),
            Voice::Silero { smooth: false, .. }
        ));
        assert_eq!(voice(&settings).output_rate(), 40_000);
        assert!(voice(&settings).streams());
        settings.silero_voice = SileroVoice::Host;
        assert!(voice(&settings) == Voice::HOST);
        assert_eq!(voice(&settings).output_rate(), 22_050);
        settings.tts_engine = TtsEngine::KokoroRu;
        assert_eq!(voice(&settings).output_rate(), 22_050);
    }

    #[cfg(target_os = "macos")]
    #[test]
    #[ignore = "requires installed Silero, RVC and a macOS output device (muted)"]
    fn maximum_quality_to_muted_device() {
        use crate::settings::{SileroVoice, TtsEngine};
        for speaker in [SileroVoice::Chonishvili, SileroVoice::Eugene] {
            check_device(voice(&Settings {
                tts_engine: TtsEngine::Silero,
                silero_voice: speaker,
                silero_max_quality: true,
                silero_intonation: Intonation::Natural,
                silero_smooth_eugene: true,
                ..Default::default()
            }));
        }
    }

    #[cfg(target_os = "macos")]
    fn check_device(voice: Voice) {
        let root = std::env::var_os("EFIR_TEST_SPEECH_ROOT").unwrap();
        let script = std::env::var_os("EFIR_TEST_SPEECH_SCRIPT").unwrap();
        let speech = crate::speech::Speech::new(root.into(), script.into());
        speech.warm_voice(voice).unwrap();
        let (sender, parts) = mpsc::channel();
        let start = Instant::now();
        let worker = std::thread::spawn(move || {
            let mut frames = 0;
            speech.stream_voice(voice,
                "Знаешь, я сегодня рано проснулся. За окном ещё было тихо, и только во дворе пели птицы. Я открыл окно и вдруг понял, как давно не слышал эту тишину.", true,
                |pcm| {
                    frames += pcm.len() / 2;
                    sender.send(pcm).is_ok()
                },
            ).unwrap();
            frames
        });
        let output = AudioOutput::open(
            AudioOutputSpec::new(SampleFormat::I16, voice.output_rate(), 1).muted(true),
        )
        .unwrap();
        let mut first = None;
        feed_stream(
            &output,
            parts,
            &AtomicBool::new(false),
            matches!(voice, Voice::QwenRu(ProfileId::Eugene, _)),
            || {
                first = Some(start.elapsed());
            },
        )
        .unwrap();
        let frames = worker.join().unwrap();
        eprintln!(
            "Output {:?} {} Hz, first push {:?}, total {:?}, frames {}",
            output.backend(),
            voice.output_rate(),
            first.unwrap(),
            start.elapsed(),
            frames
        );
        assert_eq!(output.heard_frames(), frames as u64);
        assert!(frames > 22_050);
    }

    #[test]
    fn replay_buffers_two_blocks_and_flushes_short_clips() {
        for blocks in [1, 2, 3] {
            let output =
                AudioOutput::open_silent(AudioOutputSpec::new(SampleFormat::I16, 22_050, 1))
                    .unwrap();
            let (sender, parts) = mpsc::channel();
            for _ in 0..blocks {
                sender.send(vec![1; 7056]).unwrap();
            }
            drop(sender);
            let mut began = false;
            feed_stream(&output, parts, &AtomicBool::new(false), true, || {
                began = true;
            })
            .unwrap();
            assert!(began);
            assert_eq!(output.heard_frames(), 3528 * blocks);
        }
    }

    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    #[test]
    #[ignore = "requires installed Qwen RU and EFIR_TEST_REFERENCE_WAV"]
    fn replay_matches_reference_wav() {
        let root = std::env::var_os("EFIR_TEST_SPEECH_ROOT").unwrap();
        let script = std::env::var_os("EFIR_TEST_SPEECH_SCRIPT").unwrap();
        let speech = crate::speech::Speech::new(root.into(), script.into());
        let mut sentences = Sentences::conversational();
        let mut queue = sentences.push(QWEN_SAMPLE, true).into();
        let text = take_passage(&mut queue, true, false).unwrap();
        assert_eq!(text, QWEN_SAMPLE);
        assert!(queue.is_empty());
        let mut references = vec![(
            QwenSize::Ru17,
            std::env::var_os("EFIR_TEST_REFERENCE_WAV").unwrap(),
        )];
        if let Some(compact) = std::env::var_os("EFIR_TEST_COMPACT_WAV") {
            references.push((QwenSize::Base06, compact));
            references.push(references[0].clone());
        }
        for (size, path) in references {
            let voice = Voice::QwenRu(ProfileId::Eugene, size);
            let reference = std::fs::read(path).unwrap();
            assert_eq!(&reference[..4], b"RIFF");
            assert_eq!(&reference[24..28], &voice.output_rate().to_le_bytes());
            assert_eq!(&reference[36..40], b"data");
            speech.warm_voice(voice).unwrap();
            for _ in 0..2 {
                let mut pcm = Vec::new();
                speech
                    .stream_voice(voice, &text, true, |part| {
                        pcm.extend(part);
                        true
                    })
                    .unwrap();
                assert_eq!(pcm.len(), reference.len() - 44);
                assert!(pcm == reference[44..], "replay samples differ from WAV");
            }
        }
    }

    #[test]
    fn empty_stream_closes_without_starting_playback() {
        let output =
            AudioOutput::open_silent(AudioOutputSpec::new(SampleFormat::I16, 22_050, 1)).unwrap();
        let (sender, parts) = mpsc::channel();
        drop(sender);
        feed_stream(&output, parts, &AtomicBool::new(false), false, || {
            panic!("empty audio")
        })
        .unwrap();
        assert!(!output.is_playing());
    }

    #[test]
    fn streaming_output_starts_before_eof_and_drains_partial_writes() {
        let output = AudioOutput::open_silent(
            AudioOutputSpec::new(SampleFormat::I16, 22_050, 1)
                .buffer_duration(Duration::from_millis(100)),
        )
        .unwrap();
        let (sender, parts) = mpsc::channel();
        sender.send(vec![1; 4410]).unwrap();
        feed_stream(&output, parts, &AtomicBool::new(false), false, move || {
            sender.send(vec![2; 8820]).unwrap();
        })
        .unwrap();
        assert_eq!(output.state(), AudioOutputState::Ended);
        assert_eq!(output.heard_frames(), 6615);
    }

    #[test]
    fn manual_stop_does_not_wait_for_another_decoder_block() {
        let output =
            AudioOutput::open_silent(AudioOutputSpec::new(SampleFormat::I16, 22_050, 1)).unwrap();
        let (sender, parts) = mpsc::channel();
        sender.send(vec![1; 4410]).unwrap();
        let cancelled = AtomicBool::new(false);
        feed_stream(&output, parts, &cancelled, false, || {
            cancelled.store(true, Ordering::Release)
        })
        .unwrap();
        assert!(!output.is_playing());
        assert!(sender.send(vec![1; 4410]).is_err());
    }
}
