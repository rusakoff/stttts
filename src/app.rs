use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant};

use rune::{
    AudioOutput, AudioOutputSpec, AudioOutputState, SampleFormat, SecretInput, TextEdit, Tx, Waker,
};
use tokio::runtime::Runtime;
use tokio::task::JoinHandle;
use uuid::Uuid;

use crate::credentials::KeySource;
use crate::engine::{Engine, Event, Events, Install};
use crate::go::{Message, Role};
use crate::instructions::Instructions;
use crate::live_voice::PauseHint;
use crate::sentences::spoken_text;
use crate::zonos::PCM_RATE;

use crate::speech::Progress;

pub struct ChatMessage {
    pub role: Role,
    pub content: String,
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
    live: bool,
    task: JoinHandle<()>,
}

impl Reply {
    pub fn display_text(&self) -> &str {
        &self.partial
    }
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

struct Playback {
    id: u32,
    live: bool,
    cancelled: Arc<AtomicBool>,
    message: Option<usize>,
    text: Option<String>,
    dispatching: bool,
    active: bool,
    closed: bool,
}

pub struct InstructionsEditor {
    pub general: TextEdit,
    pub live: TextEdit,
    pub context: TextEdit,
    pub key: SecretInput,
    pub key_error: String,
    pub error: String,
}

impl From<&Instructions> for InstructionsEditor {
    fn from(value: &Instructions) -> Self {
        Self {
            general: TextEdit::new(value.general.clone()),
            live: TextEdit::new(value.live.clone()),
            context: TextEdit::new(value.context.clone()),
            key: SecretInput::empty(),
            key_error: String::new(),
            error: String::new(),
        }
    }
}

pub enum InstallStatus {
    Preparing,
    Working(Progress),
    Finished(Result<(), String>),
}

pub struct Installation {
    pub kind: Install,
    pub status: InstallStatus,
}

impl Installation {
    fn active(&self) -> bool {
        !matches!(self.status, InstallStatus::Finished(_))
    }
}

pub struct State {
    engine: Arc<Engine>,
    runtime: Runtime,
    events: Events,
    inbox: mpsc::Receiver<Event>,
    serial: u32,
    pub key_source: KeySource,
    pub loading_key: bool,
    pub key_saving: bool,
    pub gigaam_ready: bool,
    pub zonos_ready: bool,
    pub installation: Option<Installation>,
    pub notice: String,
    instructions: Instructions,
    pub instructions_editor: Option<InstructionsEditor>,
    pub chats: Vec<Chat>,
    pub active: usize,
    pub reply: Option<Reply>,
    pub live: Option<Live>,
    pub recording: Recording,
    playback: Option<Playback>,
    record_clock: Option<JoinHandle<()>>,
    last_go_activity: Option<Instant>,
}

impl State {
    pub fn new() -> Self {
        let engine =
            Arc::new(Engine::new().expect("Не удалось открыть каталоги и сетевой клиент Эфира"));
        let (events, inbox) = Events::new();
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .expect("Не удалось запустить фоновые задачи");
        let key_source = KeySource::Missing;
        let gigaam_ready = engine.speech.gigaam_ready();
        let zonos_ready = engine.speech.zonos_ready();
        let (instructions, notice) = match Instructions::load(&engine.instructions_path) {
            Ok(instructions) => (instructions, String::new()),
            Err(error) => (Instructions::default(), error),
        };
        Self {
            engine,
            runtime,
            events,
            inbox,
            notice,
            instructions,
            instructions_editor: None,
            gigaam_ready,
            zonos_ready,
            key_source,
            loading_key: true,
            key_saving: false,
            serial: 0,
            installation: None,
            chats: vec![Chat::new()],
            active: 0,
            reply: None,
            live: None,
            recording: Recording::Idle,
            playback: None,
            record_clock: None,
            last_go_activity: None,
        }
    }

    pub fn open_instructions(&mut self) {
        self.instructions_editor = Some(InstructionsEditor::from(&self.instructions));
    }

    pub fn reset_instructions(&mut self) {
        if let Some(editor) = &mut self.instructions_editor {
            let defaults = Instructions::default();
            editor.general = TextEdit::new(defaults.general);
            editor.live = TextEdit::new(defaults.live);
            editor.error.clear();
        }
    }

    pub fn save_go_key(&mut self) {
        let Some(editor) = &mut self.instructions_editor else {
            return;
        };
        if self.key_saving || editor.key.is_empty() {
            return;
        }
        let key = editor
            .key
            .expose_secret(|key| SecretInput::new(key.to_owned()));
        editor.key_error.clear();
        self.key_saving = true;
        let engine = Arc::clone(&self.engine);
        let events = self.events.clone();
        self.runtime.spawn_blocking(move || {
            events.send(Event::KeySaved(
                key.expose_secret(|key| engine.store.save_key(key)),
            ));
        });
    }

    pub fn save_instructions(&mut self) {
        let Some(editor) = &mut self.instructions_editor else {
            return;
        };
        let instructions = Instructions {
            general: editor.general.text.trim().to_owned(),
            live: editor.live.text.trim().to_owned(),
            context: editor.context.text.trim().to_owned(),
        };
        match instructions.save(&self.engine.instructions_path) {
            Ok(()) => {
                self.instructions = instructions;
                self.instructions_editor = None;
            }
            Err(error) => editor.error = error,
        }
    }

    pub fn setup(&mut self, wake: Waker) {
        self.events.bind(wake);
        if self.zonos_ready {
            self.warm_voice();
        }
        if self.loading_key {
            let engine = Arc::clone(&self.engine);
            let events = self.events.clone();
            self.runtime.spawn_blocking(move || {
                events.send(Event::KeySource(engine.store.key_source()));
            });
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
    pub fn playing(&self) -> bool {
        self.playback.is_some()
    }

    pub fn is_speaking(&self) -> bool {
        self.playback.as_ref().is_some_and(|p| p.active)
    }

    pub fn live_is_speaking(&self) -> bool {
        self.playback
            .as_ref()
            .is_some_and(|p| p.live && !p.dispatching && p.active)
    }

    pub fn replaying_message(&self, index: usize) -> bool {
        self.playback
            .as_ref()
            .is_some_and(|p| p.message == Some(index))
    }

    pub fn can_live(&self) -> bool {
        match &self.live {
            Some(live) => live.phase == LivePhase::Active,
            None => {
                self.can_edit()
                    && self.key_source != KeySource::Missing
                    && self.gigaam_ready
                    && self.zonos_ready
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

    pub fn install(&mut self, kind: Install) {
        if self.installation.as_ref().is_some_and(Installation::active) {
            return;
        }
        self.installation = Some(Installation {
            kind,
            status: InstallStatus::Preparing,
        });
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
        self.reply = Some(reply);
        self.begin_playback(id, live);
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
        let task = self.engine.reply(
            self.runtime.handle(),
            self.events.clone(),
            id,
            self.chat().id,
            self.instructions.system_prompt(live),
            history,
        );
        Reply {
            id,
            content: text,
            partial: String::new(),
            live,
            task,
        }
    }

    fn start_early(&mut self, id: u32, pause: PauseHint, text: String) {
        if !pause.ready()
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
        self.reply = Some(early.reply);
        self.begin_playback(id, true);
        if let Some(answer) = early.completed {
            self.finish_reply(id, Ok(answer));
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
                self.queue_speech(id, &answer);
                self.save_reply(reply, answer);
            }
            Err(error) => {
                let partial = reply.partial.clone();
                self.queue_speech(id, &partial);
                self.save_reply(reply, partial);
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
            ChatMessage {
                role: Role::User,
                content: reply.content,
            },
            ChatMessage {
                role: Role::Assistant,
                content: text.trim().into(),
            },
        ]);
        if reply.live {
            self.accept_live();
        }
    }

    pub fn replay_message(&mut self, index: usize) {
        if self.live.is_some() || !matches!(self.recording, Recording::Idle) {
            return;
        }
        let Some(message) = self.chat().messages.get(index) else {
            return;
        };
        let text = message.content.clone();
        let id = self.id();
        self.begin_playback(id, false);
        if let Some(audio) = self.playback.as_mut() {
            audio.message = Some(index);
        }
        self.queue_speech(id, &text);
        self.pump();
    }

    fn begin_playback(&mut self, id: u32, live: bool) {
        self.stop_playback();
        if !self.zonos_ready {
            return;
        }
        self.playback = Some(Playback {
            id,
            live,
            cancelled: Arc::new(AtomicBool::new(false)),
            message: None,
            text: None,
            dispatching: false,
            active: false,
            closed: false,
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
        }
    }

    fn warm_voice(&self) {
        let engine = Arc::clone(&self.engine);
        self.runtime.spawn_blocking(move || {
            let _ = engine.speech.warm_voice();
        });
    }

    fn queue_speech(&mut self, id: u32, text: &str) {
        let Some(audio) = self.playback.as_mut().filter(|audio| audio.id == id) else {
            return;
        };
        let spoken = spoken_text(text);
        if audio.live
            && let Some(live) = &mut self.live
        {
            live.echo_text.push_str(&spoken);
            if live.echo_text.len() > 32000 {
                let start = live
                    .echo_text
                    .floor_char_boundary(live.echo_text.len() - 16000);
                live.echo_text.drain(..start);
            }
        }
        if spoken.is_empty() {
            audio.closed = true;
        } else {
            audio.text = Some(spoken);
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
        if let Some(text) = audio.text.take() {
            let id = audio.id;
            let (sender, parts) = mpsc::channel();
            let engine = Arc::clone(&self.engine);
            let events = self.events.clone();
            let cancelled = Arc::clone(&audio.cancelled);
            self.runtime.spawn_blocking(move || {
                let result = engine.speech.stream_voice(&text, |pcm| {
                    !cancelled.load(Ordering::Acquire) && sender.send(pcm).is_ok()
                });
                drop(sender);
                events.send(Event::Synthesized(id, result));
            });

            let engine = Arc::clone(&self.engine);
            let events = self.events.clone();
            let cancelled = Arc::clone(&audio.cancelled);
            let live = audio.live;
            audio.active = true;
            audio.dispatching = true;
            self.runtime.spawn_blocking(move || {
                if cancelled.load(Ordering::Acquire) {
                    return;
                }
                #[cfg(target_os = "macos")]
                if live {
                    let result = engine.voice_io.stream(id, 1, parts).and_then(|queued| {
                        queued
                            .then_some(())
                            .ok_or_else(|| "Воспроизведение остановлено.".to_owned())
                    });
                    events.send(Event::Playing(id, result));
                    return;
                }
                let _ = (engine, live);
                play_stream(PCM_RATE, parts, &cancelled, id, 1, &events);
            });
        } else if audio.closed && !audio.active {
            let live = audio.live;
            self.stop_playback();
            if live {
                self.accept_live();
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
        if self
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
        let quick = true;
        let live = Live::new(id);
        let mic_level = live.mic_level.clone();
        self.live = Some(live);
        self.warm_voice();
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
        if let Some(live) = &self.live {
            return match live.phase {
                LivePhase::Starting => "Включаем микрофон…",
                LivePhase::Stopping => "Выключаем микрофон…",
                LivePhase::Active if live.talking => "Слушаю вашу реплику…",
                LivePhase::Active if live.pending > 0 => "Распознаём вашу реплику…",
                LivePhase::Active if self.playback.as_ref().is_some_and(|p| p.active) => {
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
            Event::KeySource(source) => {
                if self.loading_key {
                    self.key_source = source;
                }
                self.loading_key = false;
            }
            Event::KeySaved(result) => {
                self.key_saving = false;
                match result {
                    Ok(source) => {
                        self.loading_key = false;
                        self.key_source = source;
                        if let Some(editor) = &mut self.instructions_editor {
                            editor.key = SecretInput::empty();
                            editor.key_error.clear();
                        }
                    }
                    Err(error) => {
                        if let Some(editor) = &mut self.instructions_editor {
                            editor.key_error = error;
                        } else {
                            self.notice = error;
                        }
                    }
                }
            }
            Event::InstallProgress(kind, progress) => {
                if let Some(installation) = self
                    .installation
                    .as_mut()
                    .filter(|item| item.kind == kind && item.active())
                {
                    installation.status = InstallStatus::Working(progress);
                }
            }
            Event::Installed(kind, result) => {
                if let Some(installation) = self
                    .installation
                    .as_mut()
                    .filter(|item| item.kind == kind && item.active())
                {
                    self.gigaam_ready = self.engine.speech.gigaam_ready();
                    self.zonos_ready = self.engine.speech.zonos_ready();
                    installation.status = InstallStatus::Finished(result);
                }
            }
            Event::Delta(id, text) => {
                if let Some(reply) = self.reply.as_mut().filter(|reply| reply.id == id) {
                    reply.partial.push_str(&text);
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
            Event::Synthesized(id, result) => {
                if let Some(audio) = self.playback.as_mut().filter(|p| p.id == id) {
                    audio.closed = true;
                    if let Err(error) = result {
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
            Event::Played(id, 1) => {
                if let Some(audio) = self.playback.as_mut().filter(|p| p.id == id && p.active) {
                    audio.active = false;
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

    #[cfg(any(test, feature = "ui-checks"))]
    pub fn example(&mut self) {
        self.chat_mut().messages = vec![
            ChatMessage { role: Role::User, content: "Что такое живой разговор?".into() },
            ChatMessage { role: Role::Assistant, content: "Это голосовой режим. После короткой паузы Эфир распознаёт вашу реплику и озвучивает ответ по мере его появления.\n\nЧтобы задать следующий вопрос, начните говорить.".into() },
            ChatMessage { role: Role::User, content: "Расскажи, как работает распознавание речи.".into() },
        ];
        self.chat_mut().draft = TextEdit::new("Что ещё умеет Эфир?");
        self.key_source = KeySource::File;
        self.loading_key = false;
        self.gigaam_ready = true;
        self.zonos_ready = true;
    }

    #[cfg(feature = "ui-checks")]
    pub fn example_installation(&mut self) {
        self.example();
        self.zonos_ready = false;
        self.installation = Some(Installation {
            kind: Install::Zonos3Mini,
            status: InstallStatus::Working(Progress::Downloading(42)),
        });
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
        self.begin_playback(1, false);
        if let Some(audio) = &mut self.playback {
            audio.live = true;
            audio.active = true;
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
) {
    let result = AudioOutput::open(AudioOutputSpec::new(SampleFormat::I16, rate, 1))
        .map_err(|error| error.to_string())
        .and_then(|output| {
            feed_stream(&output, parts, cancelled, || {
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
    started: impl FnOnce(),
) -> Result<(), String> {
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
                    if buffered_bytes > 0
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
    fn model_installation_shows_download_progress_and_result() {
        let mut state = State::new();
        state.example();
        state.installation = Some(Installation {
            kind: Install::GigaAm,
            status: InstallStatus::Preparing,
        });
        let mut rt = rune::Runtime::new(
            state,
            crate::ui::view,
            (390.0, 560.0),
            rune::Env::new(true, 1.0),
        );
        let visible_text = |rt: &rune::Runtime<State>, expected: &str| {
            rt.elements()
                .iter()
                .any(|element| element.text.as_deref() == Some(expected))
        };
        rt.frame(1.0 / 60.0);
        assert!(visible_text(&rt, "Подготовка к загрузке…"));
        rt.update(|s, tx| {
            s.handle(
                Event::InstallProgress(Install::GigaAm, Progress::Downloading(42)),
                tx,
            );
        });
        rt.frame(1.0 / 60.0);
        assert!(rt.find("model-progress").is_some());
        assert!(visible_text(&rt, "42%"));
        rt.update(|s, tx| {
            s.handle(
                Event::InstallProgress(Install::GigaAm, Progress::Checking),
                tx,
            );
        });
        rt.frame(1.0 / 60.0);
        assert!(visible_text(&rt, "Проверка модели…"));
        rt.update(|s, tx| {
            s.handle(
                Event::Installed(Install::GigaAm, Err("Связь прервалась.".into())),
                tx,
            );
        });
        rt.frame(1.0 / 60.0);
        rt.settle_all();
        rt.frame(1.0 / 60.0);
        assert!(rt.find("model-progress").is_none());
        assert!(visible_text(&rt, "Связь прервалась."));
    }

    #[test]
    fn saving_a_go_key_updates_connection_and_clears_the_secret_field() {
        let mut state = State::new();
        state.example();
        state.key_source = KeySource::Missing;
        state.loading_key = true;
        state.open_instructions();
        state.instructions_editor.as_mut().unwrap().key = SecretInput::new("example-key");
        state.key_saving = true;
        let mut tx = Tx::default();
        state.handle(Event::KeySaved(Ok(KeySource::Keychain)), &mut tx);
        state.handle(Event::KeySource(KeySource::Missing), &mut tx);
        assert!(state.can_send());
        assert!(!state.key_saving);
        assert!(state.instructions_editor.as_ref().unwrap().key.is_empty());
    }

    #[test]
    fn instruction_dialog_saves_style_and_context_for_later_requests() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("model-instructions.json");
        let mut state = State::new();
        Arc::get_mut(&mut state.engine).unwrap().instructions_path = path.clone();
        state.instructions = Instructions::load(&path).unwrap();
        let mut rt = rune::Runtime::new(
            state,
            crate::ui::view,
            (390.0, 560.0),
            rune::Env::new(true, 1.0),
        );
        rt.frame(1.0 / 60.0);
        let click = |rt: &mut rune::Runtime<State>, key| {
            let (x, y) = rt.find(key).unwrap();
            rt.pointer_move(x, y);
            rt.pointer_down(x, y);
            rt.pointer_up(x, y);
            rt.frame(1.0 / 60.0);
            rt.settle_all();
            rt.frame(1.0 / 60.0);
        };
        click(&mut rt, "open-instructions");
        let screen = rt
            .elements()
            .into_iter()
            .find(|element| element.key.as_deref() == Some("instructions-screen"))
            .expect("full-window instructions");
        assert_eq!(screen.rect, [0.0, 0.0, 390.0, 560.0]);
        assert!(rt.find("general-instructions").is_some());
        assert!(rt.find("company-context").is_some());
        rt.update(|s, _| {
            let editor = s.instructions_editor.as_mut().unwrap();
            editor.general = TextEdit::new("Используй простой язык.");
            editor.live = TextEdit::new("Говори спокойно.");
            editor.context = TextEdit::new("Компания выпускает маяки.");
            assert_eq!(s.instructions, Instructions::default());
        });
        click(&mut rt, "save-instructions");
        let saved = Instructions::load(&path).unwrap();
        assert_eq!(
            saved.system_prompt(false),
            "Используй простой язык.\n\nДополнительная информация:\nКомпания выпускает маяки."
        );
        assert_eq!(
            saved.system_prompt(true),
            "Используй простой язык.\n\nГовори спокойно.\n\nДополнительная информация:\nКомпания выпускает маяки."
        );
        rt.update(|s, _| {
            assert_eq!(s.instructions, saved);
            assert!(s.instructions_editor.is_none());
        });
    }

    #[test]
    fn live_wave_fills_the_lower_half_of_the_chat() {
        for size in [(980.0, 740.0), (390.0, 560.0)] {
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
            let live_transcript = rect(&rt, "transcript");
            let panel = rect(&rt, "live-panel");
            let wave = rect(&rt, "live-wave");
            let status = rect(&rt, "live-status");
            assert_eq!(wave[..3], panel[..3]);
            assert!((wave[1] + wave[3] - status[1]).abs() <= 1.0);
            assert!((status[1] + status[3] - size.1).abs() <= 1.0);
            assert_eq!(panel[0], live_transcript[0]);
            assert_eq!(panel[2], live_transcript[2]);
            assert!((panel[1] - live_transcript[1] - live_transcript[3]).abs() <= 1.0);
            assert!((panel[3] - live_transcript[3]).abs() <= 1.0);
            assert!((panel[1] + panel[3] - size.1).abs() <= 1.0);
            rt.update(|s, _| {
                let live = s.live.as_mut().unwrap();
                live.phase = LivePhase::Active;
                live.talking = true;
                live.mic_level.set(0.8);
            });
            rt.frame(1.0 / 60.0);
            assert_eq!(rect(&rt, "live-panel"), panel);
            assert_eq!(rect(&rt, "transcript"), live_transcript);
            rt.update(|s, _| {
                s.live = None;
                assert_eq!(s.chat().draft.text, draft);
            });
            for _ in 0..60 {
                rt.frame(1.0 / 60.0);
            }
            assert_eq!(rect(&rt, "transcript"), transcript);
            assert!(rt.find("composer").is_some());
        }
    }

    #[test]
    fn text_chat_always_shows_the_composer_without_a_toggle() {
        for size in [(980.0, 740.0), (390.0, 560.0)] {
            let mut state = State::new();
            state.example();
            let mut runtime =
                rune::Runtime::new(state, crate::ui::view, size, rune::Env::new(true, 1.0));
            runtime.frame(1.0 / 60.0);
            assert!(runtime.find("sidebar").is_none());
            assert!(runtime.find("toggle-composer").is_none());
            assert!(runtime.find("new-chat").is_some());
            assert!(runtime.find("composer-area").is_some());
            let (_, tabs_y) = runtime.find("chat-tabs").unwrap();
            let (_, conversation_y) = runtime.find("conversation").unwrap();
            assert!(tabs_y < conversation_y);
        }
    }

    #[test]
    fn answer_actions_show_on_message_hover_or_keyboard_focus() {
        let mut state = State::new();
        state.example();
        let mut runtime = rune::Runtime::new(
            state,
            crate::ui::view,
            (420.0, 740.0),
            rune::Env::new(true, 1.0),
        );
        runtime.frame(1.0 / 60.0);
        let opacity = |rt: &rune::Runtime<State>| {
            rt.elements()
                .into_iter()
                .find(|e| e.key.as_deref() == Some("message-actions-1"))
                .unwrap()
                .opacity
        };
        assert_eq!(opacity(&runtime), 0.0);
        let (x, y) = runtime.find("message-1").unwrap();
        runtime.pointer_move(x, y);
        runtime.frame(1.0 / 60.0);
        assert_eq!(opacity(&runtime), 1.0);
        let (x, y) = runtime.find("copy-1").unwrap();
        runtime.pointer_move(x, y);
        runtime.frame(1.0 / 60.0);
        assert_eq!(opacity(&runtime), 1.0);
        runtime.pointer_move(4.0, 20.0);
        for _ in 0..30 {
            runtime.frame(1.0 / 60.0);
        }
        assert_eq!(opacity(&runtime), 0.0);
        runtime.update(|_, tx| tx.focus("copy-1", true));
        runtime.frame(1.0 / 60.0);
        assert_eq!(opacity(&runtime), 1.0);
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
        ];
        for size in [(980.0, 740.0), (390.0, 560.0)] {
            let mut state = State::new();
            state.example();
            state.notice.clear();
            for index in 0..28 {
                state.chat_mut().messages.push(ChatMessage {
                    role: if index % 2 == 0 {
                        Role::User
                    } else {
                        Role::Assistant
                    },
                    content: format!("Реплика {index}. Разговор о голосовых моделях."),
                });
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
                s.chat_mut().messages.push(ChatMessage {
                    role: Role::Assistant,
                    content: "Новое сообщение.".into(),
                });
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

    fn provisional() -> (State, PauseHint) {
        let mut state = State::new();
        state.zonos_ready = true;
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
                live: true,
                task: state.runtime.spawn(std::future::pending()),
            },
            completed: None,
        });
        state.live = Some(live);
        (state, pause)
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
            assert_eq!(
                state.playback.as_ref().unwrap().text.as_deref(),
                Some(answer)
            );
        }
    }

    #[test]
    #[cfg(target_os = "macos")]
    fn live_preview_stops_the_matching_reply_without_closing_the_mic_turn() {
        let (mut state, _) = provisional();
        let reply = state.live.as_mut().unwrap().early.take().unwrap().reply;
        state.begin_playback(reply.id, true);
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

    #[test]
    fn empty_stream_closes_without_starting_playback() {
        let output =
            AudioOutput::open_silent(AudioOutputSpec::new(SampleFormat::I16, 22_050, 1)).unwrap();
        let (sender, parts) = mpsc::channel();
        drop(sender);
        feed_stream(&output, parts, &AtomicBool::new(false), || {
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
        feed_stream(&output, parts, &AtomicBool::new(false), move || {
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
        feed_stream(&output, parts, &cancelled, || {
            cancelled.store(true, Ordering::Release)
        })
        .unwrap();
        assert!(!output.is_playing());
        assert!(sender.send(vec![1; 4410]).is_err());
    }
}
