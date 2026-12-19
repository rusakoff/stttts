use std::collections::VecDeque;
use std::ptr::NonNull;
use std::sync::{Arc, Mutex, mpsc};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use block2::RcBlock;
use objc2::AnyThread;
use objc2::rc::{Retained, autoreleasepool};
use objc2_avf_audio::{
    AVAudioEngine, AVAudioFormat, AVAudioMixing, AVAudioPCMBuffer, AVAudioPlayerNode,
    AVAudioPlayerNodeCompletionCallbackType, AVAudioTime,
};

use crate::echo::{SoftwareEcho, Tap};
use crate::live_voice::{FRAME, TurnDetector, TurnEvent};
use crate::microphone::{LiveMicEvent, WAV_RATE, check_permission, pcm_wave, resample};

const PLAYBACK_RATES: [u32; 3] = [22_050, 40_000, 48_000];
const PLAYBACK_LOOKAHEAD: usize = 3;
const START_SETTLE: Duration = Duration::from_millis(450);
const ROUTE_SETTLE: Duration = Duration::from_millis(300);
const ECHO_TAIL: Duration = Duration::from_millis(180);
const DUCKED_VOLUME: f32 = 0.22;

#[derive(Default)]
pub struct VoiceIo {
    running: Mutex<Option<Running>>,
}

struct Running {
    commands: mpsc::Sender<Command>,
    thread: Option<JoinHandle<()>>,
}

impl Drop for Running {
    fn drop(&mut self) {
        let _ = self.commands.send(Command::Stop);
    }
}

enum Command {
    Queue {
        playback: u32,
        clip: u32,
        source: ClipSource,
        result: mpsc::Sender<Result<bool, String>>,
    },
    AudioEnded {
        playback: u32,
        clip: u32,
        block: u64,
        generation: u64,
    },
    ResumeAudio {
        playback: u32,
        clip: u32,
        generation: u64,
    },
    BeginReply(u32),
    StopAudio(u32),
    Stop,
    #[cfg(test)]
    ResetEngine,
}

impl VoiceIo {
    pub fn start(
        &self,
        mut events: impl FnMut(LiveMicEvent) + Send + 'static,
    ) -> Result<(), String> {
        let mut running = self.running.lock().map_err(audio_error)?;
        if running.is_some() {
            return Err("Живой разговор уже идёт.".into());
        }
        check_permission()?;
        let (commands, requests) = mpsc::channel();
        let callbacks = commands.clone();
        let (ready, result) = mpsc::channel();
        let thread = thread::Builder::new()
            .name("live-audio".into())
            .spawn(move || {
                autoreleasepool(|_| {
                    let (engine, input) = match AudioEngine::start() {
                        Ok(audio) => audio,
                        Err(error) => {
                            let _ = ready.send(Err(error));
                            return;
                        }
                    };
                    if ready.send(Ok(())).is_ok() {
                        if let Err(error) =
                            process_audio(engine, input, requests, &callbacks, &mut events)
                        {
                            events(LiveMicEvent::Error(error));
                        }
                    }
                    events(LiveMicEvent::Closed);
                });
            })
            .map_err(audio_error)?;
        let started = result.recv_timeout(Duration::from_secs(8));
        if !matches!(started, Ok(Ok(()))) {
            let _ = commands.send(Command::Stop);
            return started.map_err(audio_error)?;
        }
        *running = Some(Running {
            commands,
            thread: Some(thread),
        });
        Ok(())
    }

    pub fn stop(&self) -> Result<(), String> {
        let mut guard = self.running.lock().map_err(audio_error)?;
        if let Some(mut running) = guard.take() {
            let _ = running.commands.send(Command::Stop);
            if let Some(thread) = running.thread.take() {
                thread
                    .join()
                    .map_err(|_| "Устройство живого разговора остановилось.".to_owned())?;
            }
        }
        Ok(())
    }

    pub fn queue(&self, playback: u32, clip: u32, wav: Vec<u8>) -> Result<bool, String> {
        self.queue_source(playback, clip, ClipSource::Wav(wav))
    }

    pub fn stream(
        &self,
        playback: u32,
        clip: u32,
        rate: u32,
        parts: mpsc::Receiver<Vec<u8>>,
    ) -> Result<bool, String> {
        self.queue_source(playback, clip, ClipSource::Stream { rate, parts })
    }

    fn queue_source(&self, playback: u32, clip: u32, source: ClipSource) -> Result<bool, String> {
        let (result, response) = mpsc::channel();
        if !self.send(Command::Queue {
            playback,
            clip,
            source,
            result,
        })? {
            return Ok(false);
        }
        response
            .recv_timeout(Duration::from_secs(6))
            .map_err(audio_error)?
    }

    pub fn begin_reply(&self, playback: u32) -> Result<(), String> {
        self.send(Command::BeginReply(playback)).map(drop)
    }

    pub fn stop_audio(&self, playback: u32) -> Result<(), String> {
        self.send(Command::StopAudio(playback)).map(drop)
    }

    fn send(&self, command: Command) -> Result<bool, String> {
        let running = self.running.lock().map_err(audio_error)?;
        match running.as_ref() {
            Some(running) => running
                .commands
                .send(command)
                .map(|_| true)
                .map_err(audio_error),
            None => Ok(false),
        }
    }
}

#[derive(Default)]
struct Playback {
    active: Option<u32>,
    stopped: u32,
    clip: Option<Clip>,
    generation: u64,
    finished_at: Option<Instant>,
}

enum ClipSource {
    Wav(Vec<u8>),
    Stream {
        rate: u32,
        parts: mpsc::Receiver<Vec<u8>>,
    },
}

struct Clip {
    id: u32,
    rate: u32,
    parts: Option<mpsc::Receiver<Vec<u8>>>,
    scheduled: VecDeque<(u64, Vec<u8>)>,
    next_block: u64,
}

impl Clip {
    fn new(id: u32, source: ClipSource) -> Result<Self, String> {
        let (rate, parts, scheduled) = match source {
            ClipSource::Wav(wav) => {
                let (rate, pcm) = pcm_data(&wav)?;
                (rate, None, VecDeque::from([(0, pcm.to_vec())]))
            }
            ClipSource::Stream { rate, parts } => (rate, Some(parts), VecDeque::new()),
        };
        if !PLAYBACK_RATES.contains(&rate) {
            return Err(format!(
                "Неподдерживаемая частота голосового ответа: {rate} Гц."
            ));
        }
        Ok(Self {
            id,
            rate,
            parts,
            scheduled,
            next_block: 1,
        })
    }

    fn drained(&self) -> bool {
        self.parts.is_none() && self.scheduled.is_empty()
    }
}

impl Playback {
    fn can_play(&self, id: u32) -> bool {
        id > self.stopped && self.active.is_none_or(|active| id >= active)
    }

    fn interrupt(&mut self, id: u32) -> bool {
        self.stopped = self.stopped.max(id);
        if self.active.is_some_and(|active| active <= id) {
            self.active = None;
            self.finish_clip();
            self.finished_at = Some(Instant::now());
            true
        } else {
            false
        }
    }

    fn finish_clip(&mut self) {
        if self.clip.take().is_some() {
            self.finished_at = Some(Instant::now());
        }
    }

    fn complete(&mut self, playback: u32, clip: u32, block: u64, generation: u64) {
        if self.generation == generation
            && self.active == Some(playback)
            && let Some(current) = &mut self.clip
            && current.id == clip
            && let Some(index) = current.scheduled.iter().position(|(id, _)| *id == block)
        {
            current.scheduled.remove(index);
            self.finished_at = Some(Instant::now());
        }
    }

    fn echo_expected(&self) -> bool {
        self.clip
            .as_ref()
            .is_some_and(|clip| !clip.scheduled.is_empty())
            || self.finished_at.is_some_and(|at| at.elapsed() < ECHO_TAIL)
    }
}

struct Player {
    node: Retained<AVAudioPlayerNode>,
    format: Retained<AVAudioFormat>,
}

struct AudioEngine {
    engine: Retained<AVAudioEngine>,
    players: Vec<Player>,
    rate: u32,
    software_echo: Option<SoftwareEcho>,
}

type Captured = Arc<Mutex<Vec<f32>>>;
type AudioTap = RcBlock<dyn Fn(NonNull<AVAudioPCMBuffer>, NonNull<AVAudioTime>)>;

fn timed_tap(stream: Tap) -> AudioTap {
    RcBlock::new(
        move |buffer: NonNull<AVAudioPCMBuffer>, time: NonNull<AVAudioTime>| unsafe {
            let time = time.as_ref();
            if !time.isHostTimeValid() {
                return;
            }
            let buffer = buffer.as_ref();
            let data = buffer.floatChannelData();
            if data.is_null() || buffer.frameLength() == 0 {
                return;
            }
            let format = buffer.format();
            let stride = if format.isInterleaved() {
                format.channelCount() as usize
            } else {
                1
            };
            if stride == 0 {
                return;
            }
            let Ok(mut stream) = stream.try_lock() else {
                return;
            };
            let samples = std::slice::from_raw_parts(
                (*data).as_ptr(),
                buffer.frameLength() as usize * stride,
            );
            stream.push(
                AVAudioTime::secondsForHostTime(time.hostTime()),
                samples,
                stride,
                format.sampleRate(),
            );
        },
    )
}

#[derive(Clone, Copy)]
enum EchoMode {
    System,
    SystemWithSpeakerFormat,
    Software,
}

impl AudioEngine {
    fn start() -> Result<(Self, Captured), String> {
        #[cfg(test)]
        if std::env::var_os("EFIR_TEST_FORCE_SOFTWARE_ECHO").is_some() {
            return Self::start_stable(EchoMode::Software);
        }
        // A failed voice-processing graph can leave the default input on an
        // aggregate device until Core Audio restores the hardware route.
        // Release each graph before waiting and reading the format again.
        let mut result = autoreleasepool(|_| Self::start_stable(EchoMode::System));
        for mode in [
            EchoMode::SystemWithSpeakerFormat,
            EchoMode::Software,
            EchoMode::Software,
        ] {
            if result.is_ok() {
                break;
            }
            thread::sleep(ROUTE_SETTLE);
            result = autoreleasepool(|_| Self::start_stable(mode));
        }
        result
    }

    fn start_stable(mode: EchoMode) -> Result<(Self, Captured), String> {
        let (audio, input) = Self::start_graph(mode)?;
        let started = Instant::now();
        loop {
            if !audio.is_running() {
                return Err("macOS остановила аудиодвижок при настройке устройства.".into());
            }
            if started.elapsed() >= START_SETTLE {
                return Ok((audio, input));
            }
            thread::sleep(Duration::from_millis(20));
        }
    }

    fn is_running(&self) -> bool {
        unsafe { self.engine.isRunning() }
    }

    fn start_graph(mode: EchoMode) -> Result<(Self, Captured), String> {
        unsafe {
            let engine = AVAudioEngine::new();
            let input = engine.inputNode();
            let output = engine.outputNode();
            let device_channels = output.outputFormatForBus(0).channelCount();
            let system = !matches!(mode, EchoMode::Software);
            if system {
                input
                    .setVoiceProcessingEnabled_error(true)
                    .map_err(audio_error)?;
            }
            let capture = input.outputFormatForBus(0);
            let rate = capture.sampleRate() as u32;
            let channels = capture.channelCount() as usize;
            if rate < 8_000 || channels == 0 {
                return Err("Нет доступного устройства ввода звука.".into());
            }
            let samples = Arc::new(Mutex::new(Vec::with_capacity(rate as usize)));
            let software_echo = (!system).then(SoftwareEcho::new);
            let tap: AudioTap = if let Some(echo) = &software_echo {
                timed_tap(Arc::clone(&echo.mic))
            } else {
                let interleaved = capture.isInterleaved();
                let captured = Arc::clone(&samples);
                RcBlock::new(
                    move |buffer: NonNull<AVAudioPCMBuffer>, _: NonNull<AVAudioTime>| {
                        let buffer = buffer.as_ref();
                        let data = buffer.floatChannelData();
                        let Ok(mut captured) = captured.try_lock() else {
                            return;
                        };
                        if !data.is_null() && captured.len() < rate as usize {
                            let stride = if interleaved { channels } else { 1 };
                            let input = std::slice::from_raw_parts(
                                (*data).as_ptr(),
                                buffer.frameLength() as usize * stride,
                            );
                            captured.extend(input.iter().step_by(stride).copied());
                        }
                    },
                )
            };
            let mixer = engine.mainMixerNode();
            let mut players = Vec::with_capacity(PLAYBACK_RATES.len());
            // Keep each synthesizer's sample rate in the same graph as the mic.
            // The mixer converts each input to the output device's format.
            for rate in PLAYBACK_RATES {
                let format = AVAudioFormat::initStandardFormatWithSampleRate_channels(
                    AVAudioFormat::alloc(),
                    f64::from(rate),
                    1,
                )
                .ok_or("Не удалось настроить формат голосового ответа.")?;
                let node = AVAudioPlayerNode::new();
                engine.attachNode(&node);
                engine.connect_to_format(&node, &mixer, Some(&format));
                players.push(Player { node, format });
            }
            if matches!(mode, EchoMode::SystemWithSpeakerFormat) && device_channels > 0 {
                // Some voice-processing routes require an explicit connection
                // at the capture clock with the hardware's speaker layout.
                let format = AVAudioFormat::initStandardFormatWithSampleRate_channels(
                    AVAudioFormat::alloc(),
                    capture.sampleRate(),
                    device_channels,
                )
                .ok_or("Не удалось настроить выход для системного эхоподавления.")?;
                engine.connect_to_format(&mixer, &output, Some(&format));
            }
            if let Some(echo) = &software_echo {
                let reference = timed_tap(Arc::clone(&echo.render));
                mixer.installTapOnBus_bufferSize_format_block(
                    0,
                    512,
                    None,
                    RcBlock::as_ptr(&reference),
                );
            }
            input.installTapOnBus_bufferSize_format_block(0, 512, None, RcBlock::as_ptr(&tap));
            if let Err(error) = engine.startAndReturnError() {
                engine.stop();
                input.removeTapOnBus(0);
                if software_echo.is_some() {
                    mixer.removeTapOnBus(0);
                }
                return Err(audio_error(error));
            }
            Ok((
                Self {
                    engine,
                    players,
                    rate,
                    software_echo,
                },
                samples,
            ))
        }
    }

    fn schedule(
        &self,
        playback: u32,
        clip: &Clip,
        block: u64,
        pcm: &[u8],
        generation: u64,
        callbacks: &mpsc::Sender<Command>,
    ) -> Result<(), String> {
        if pcm.is_empty() || pcm.len() % 2 != 0 || pcm.len() > 4_000_000 {
            return Err("Повреждён буфер голосового ответа.".into());
        }
        let index = PLAYBACK_RATES
            .iter()
            .position(|&rate| rate == clip.rate)
            .expect("validated clip rate");
        let player = &self.players[index];
        let frames = pcm.len() / 2;
        unsafe {
            let buffer = AVAudioPCMBuffer::initWithPCMFormat_frameCapacity(
                AVAudioPCMBuffer::alloc(),
                &player.format,
                frames as u32,
            )
            .ok_or("Не удалось подготовить звук ответа.")?;
            buffer.setFrameLength(frames as u32);
            let data = buffer.floatChannelData();
            if data.is_null() {
                return Err("Не удалось прочитать буфер звука.".into());
            }
            let output = std::slice::from_raw_parts_mut((*data).as_ptr(), frames);
            for (output, sample) in output.iter_mut().zip(pcm.as_chunks::<2>().0) {
                *output = i16::from_le_bytes(*sample) as f32 / 32768.0;
            }
            let clip = clip.id;
            let callbacks = callbacks.clone();
            let ended = RcBlock::new(move |_: AVAudioPlayerNodeCompletionCallbackType| {
                let _ = callbacks.send(Command::AudioEnded {
                    playback,
                    clip,
                    block,
                    generation,
                });
            });
            player
                .node
                .scheduleBuffer_completionCallbackType_completionHandler(
                    &buffer,
                    AVAudioPlayerNodeCompletionCallbackType::DataPlayedBack,
                    RcBlock::as_ptr(&ended),
                );
            if !player.node.isPlaying() {
                player.node.play();
            }
        }
        Ok(())
    }

    fn set_playback_volume(&self, volume: f32) {
        // Change player volume upstream of the echo reference tap.
        for player in &self.players {
            unsafe { player.node.setVolume(volume) };
        }
    }

    fn stop_audio(&self) {
        for player in &self.players {
            unsafe { player.node.stop() };
        }
    }
}

impl Drop for AudioEngine {
    fn drop(&mut self) {
        unsafe {
            self.engine.stop();
            self.stop_audio();
            self.engine.inputNode().removeTapOnBus(0);
            if self.software_echo.is_some() {
                self.engine.mainMixerNode().removeTapOnBus(0);
            }
        }
    }
}

fn pcm_data(wav: &[u8]) -> Result<(u32, &[u8]), String> {
    let count = |offset| {
        let bytes: [u8; 4] = wav.get(offset..offset + 4)?.try_into().ok()?;
        Some(u32::from_le_bytes(bytes) as usize)
    };
    // The local synthesizer writes the canonical 44-byte PCM header.
    let bytes = count(40).unwrap_or_default();
    if !wav.starts_with(b"RIFF")
        || wav.get(8..16) != Some(b"WAVEfmt ")
        || count(16) != Some(16)
        || wav.get(20..24) != Some(&[1, 0, 1, 0])
        || wav.get(34..40) != Some(b"\x10\x00data")
        || bytes == 0
        || bytes % 2 != 0
        || bytes > 4_000_000
    {
        return Err("Ожидается моно WAV от голосового движка.".into());
    }
    wav.get(44..44 + bytes)
        .map(|pcm| (count(24).unwrap_or_default() as u32, pcm))
        .ok_or_else(|| "Запись ответа повреждена.".into())
}

fn process_audio(
    mut audio: AudioEngine,
    mut input: Captured,
    requests: mpsc::Receiver<Command>,
    callbacks: &mpsc::Sender<Command>,
    events: &mut impl FnMut(LiveMicEvent),
) -> Result<(), String> {
    let mut buffer = Vec::new();
    let mut processed = Vec::new();
    let mut turns = TurnDetector::default();
    let mut vad = crate::live_voice::SpeechVad::new()?;
    let mut playback = Playback::default();
    let mut started = Instant::now();
    let mut rapid_restarts = 0;
    let mut restoring_audio = false;
    let mut playback_volume: f32 = 1.0;
    events(LiveMicEvent::SystemEchoCancellation(
        audio.software_echo.is_none(),
    ));
    loop {
        let command = requests.recv_timeout(Duration::from_millis(8));
        if matches!(
            command,
            Ok(Command::Stop) | Err(mpsc::RecvTimeoutError::Disconnected)
        ) {
            return Ok(());
        }
        if !audio.is_running() {
            if started.elapsed() >= Duration::from_secs(3) {
                rapid_restarts = 0;
            }
            if rapid_restarts >= 2 {
                return Err(
                    "macOS несколько раз остановила звук. Проверьте устройства ввода и вывода."
                        .into(),
                );
            }
            rapid_restarts += 1;
            if let Some(samples) = turns.finish_interrupted() {
                events(LiveMicEvent::Audio(pcm_wave(&samples)));
            }
            buffer.clear();
            processed.clear();
            vad.reset();
            playback.generation += 1;
            drop(audio);
            (audio, input) = AudioEngine::start().map_err(|error| {
                format!("Не удалось восстановить звук в живом разговоре. {error}")
            })?;
            started = Instant::now();
            audio.set_playback_volume(playback_volume);
            events(LiveMicEvent::SystemEchoCancellation(
                audio.software_echo.is_none(),
            ));
            if let (Some(id), Some(clip)) = (playback.active, &playback.clip) {
                restoring_audio = true;
                // Honor any stops queued while the audio graph was rebuilding.
                let _ = callbacks.send(Command::ResumeAudio {
                    playback: id,
                    clip: clip.id,
                    generation: playback.generation,
                });
            }
        }
        if let Some(echo) = &mut audio.software_echo {
            echo.drain(&mut processed, playback.echo_expected())?;
        } else {
            let mut captured = input.lock().map_err(audio_error)?;
            buffer.append(&mut captured);
            drop(captured);
            let frame_samples = audio.rate as usize * FRAME / WAV_RATE as usize;
            let consumed = (buffer.len() / frame_samples) * frame_samples;
            for frame in buffer[..consumed].chunks_exact(frame_samples) {
                processed.extend(resample(frame, FRAME));
            }
            buffer.drain(..consumed);
        }
        let consumed = (processed.len() / FRAME) * FRAME;
        for frame in processed[..consumed].chunks_exact(FRAME) {
            let pcm: [i16; FRAME] = frame.try_into().expect("fixed frame size");
            events(LiveMicEvent::Level(crate::live_voice::speech_level(&pcm)));
            let score = vad.predict(&pcm);
            match turns.push(pcm, score) {
                Some(TurnEvent::Start) => events(LiveMicEvent::Start),
                Some(TurnEvent::Resumed) => events(LiveMicEvent::Resumed),
                Some(TurnEvent::End(samples)) => {
                    events(LiveMicEvent::Audio(pcm_wave(&samples)));
                }
                None => {
                    if let Some((samples, hint)) = turns.preview() {
                        events(LiveMicEvent::Preview {
                            wav: pcm_wave(samples),
                            pause: Some(hint),
                            playback: playback.active,
                        });
                    } else if let Some(id) = playback.active
                        && let Some(samples) = turns.interrupt_preview()
                    {
                        events(LiveMicEvent::Preview {
                            wav: pcm_wave(samples),
                            pause: None,
                            playback: Some(id),
                        });
                    }
                }
            }
        }
        // Duck on the neural speech hint, before waiting for a full turn onset.
        // Only recognition can actually stop playback.
        let target = if playback.active.is_some() && (vad.detected() || turns.in_turn()) {
            DUCKED_VOLUME
        } else {
            1.0
        };
        if playback_volume != target {
            let difference = target - playback_volume;
            playback_volume += difference.clamp(-0.2, 0.1);
            audio.set_playback_volume(playback_volume);
        }
        processed.drain(..consumed);

        match command {
            Ok(Command::BeginReply(id)) if playback.can_play(id) => {
                if let Some(previous) = playback.active.filter(|previous| *previous < id) {
                    playback.interrupt(previous);
                    audio.stop_audio();
                    restoring_audio = false;
                }
                playback.active = Some(id);
            }
            Ok(Command::Queue {
                playback: id,
                clip,
                source,
                result,
            }) => {
                let queued = if playback.can_play(id) {
                    if let Some(previous) = playback.active.filter(|previous| *previous < id) {
                        playback.interrupt(previous);
                        audio.stop_audio();
                        restoring_audio = false;
                    }
                    Clip::new(clip, source).and_then(|current| {
                        for (block, pcm) in &current.scheduled {
                            audio.schedule(
                                id,
                                &current,
                                *block,
                                pcm,
                                playback.generation,
                                callbacks,
                            )?;
                        }
                        playback.active = Some(id);
                        playback.clip = Some(current);
                        Ok(true)
                    })
                } else {
                    Ok(false)
                };
                let started = matches!(queued, Ok(true));
                if result.send(queued).is_err() && started && playback.interrupt(id) {
                    audio.stop_audio();
                    restoring_audio = false;
                }
            }
            Ok(Command::StopAudio(id)) => {
                if playback.interrupt(id) {
                    audio.stop_audio();
                    restoring_audio = false;
                }
            }
            Ok(Command::AudioEnded {
                playback: id,
                clip,
                block,
                generation,
            }) => {
                playback.complete(id, clip, block, generation);
            }
            Ok(Command::ResumeAudio {
                playback: id,
                clip,
                generation,
            }) if playback.generation == generation && playback.active == Some(id) => {
                if let Some(current) = &playback.clip
                    && current.id == clip
                {
                    for (block, pcm) in &current.scheduled {
                        audio.schedule(id, current, *block, pcm, generation, callbacks)?;
                    }
                    restoring_audio = false;
                }
            }
            #[cfg(test)]
            Ok(Command::ResetEngine) => unsafe { audio.engine.stop() },
            _ => {}
        }
        if !restoring_audio && let (Some(id), Some(clip)) = (playback.active, &mut playback.clip) {
            while let Some(parts) = &clip.parts
                && clip.scheduled.len() < PLAYBACK_LOOKAHEAD
            {
                match parts.try_recv() {
                    Ok(pcm) if pcm.is_empty() => continue,
                    Ok(pcm) => {
                        let block = clip.next_block;
                        audio.schedule(id, clip, block, &pcm, playback.generation, callbacks)?;
                        clip.scheduled.push_back((block, pcm));
                        clip.next_block += 1;
                    }
                    Err(mpsc::TryRecvError::Empty) => break,
                    Err(mpsc::TryRecvError::Disconnected) => clip.parts = None,
                }
            }
            if clip.drained() {
                let clip = clip.id;
                playback.finish_clip();
                events(LiveMicEvent::AudioEnded { playback: id, clip });
            }
        }
    }
}

fn audio_error(error: impl std::fmt::Display) -> String {
    format!("Живой разговор: {error}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepts_the_vosk_wav_header_and_rejects_truncated_audio() {
        let mut wav = pcm_wave(&[123, -456]);
        wav[24..28].copy_from_slice(&22050_u32.to_le_bytes());
        wav[28..32].copy_from_slice(&44100_u32.to_le_bytes());
        assert_eq!(pcm_data(&wav).unwrap(), (22_050, &[123, 0, 56, 254][..]));
        wav.pop();
        assert!(pcm_data(&wav).is_err());
    }

    #[test]
    fn interruption_discards_late_audio_but_allows_next_answer() {
        let mut playback = Playback {
            active: Some(7),
            ..Playback::default()
        };
        assert!(playback.interrupt(7));
        assert!(!playback.can_play(7));
        assert!(playback.can_play(8));
    }

    #[test]
    fn recovery_ignores_completions_from_the_old_audio_engine() {
        let mut playback = Playback {
            active: Some(7),
            clip: Some(Clip {
                id: 2,
                rate: 22_050,
                parts: None,
                scheduled: VecDeque::from([(0, vec![0, 0]), (1, vec![0, 0])]),
                next_block: 2,
            }),
            generation: 1,
            ..Playback::default()
        };
        assert!(playback.echo_expected());
        playback.complete(7, 2, 0, 0);
        playback.complete(7, 2, 1, 1);
        assert!(!playback.clip.as_ref().unwrap().drained());
        playback.complete(7, 2, 0, 1);
        assert!(playback.clip.as_ref().unwrap().drained());
        assert!(playback.echo_expected());
        playback.finish_clip();
        playback.finished_at = Some(Instant::now() - ECHO_TAIL);
        assert!(!playback.echo_expected());
    }

    #[test]
    #[ignore = "requires macOS audio devices and microphone permission"]
    fn reconnects_the_native_audio_graph() {
        let voice = VoiceIo::default();
        let (send, receive) = mpsc::channel();
        voice
            .start(move |event| {
                let _ = send.send(event);
            })
            .unwrap();
        let mode = || {
            let deadline = Instant::now() + Duration::from_secs(8);
            while let Ok(event) =
                receive.recv_timeout(deadline.saturating_duration_since(Instant::now()))
            {
                match event {
                    LiveMicEvent::SystemEchoCancellation(enabled) => return enabled,
                    LiveMicEvent::Error(error) => panic!("{error}"),
                    _ => {}
                }
            }
            panic!("audio graph did not report its mode");
        };
        eprintln!("Initial echo cancellation: {}", mode());
        let wav = crate::microphone::pcm_wave_at(&[0; 22_050], 22_050);
        assert!(voice.queue(1, 1, wav).unwrap());
        assert!(voice.send(Command::ResetEngine).unwrap());
        eprintln!("Reconnected with echo cancellation: {}", mode());
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let event = receive
                .recv_timeout(deadline.saturating_duration_since(Instant::now()))
                .expect("queued audio did not finish after reconnecting");
            match event {
                LiveMicEvent::AudioEnded {
                    playback: 1,
                    clip: 1,
                } => break,
                LiveMicEvent::Error(error) => panic!("{error}"),
                _ => {}
            }
        }
        voice.stop().unwrap();
    }

    #[test]
    #[ignore = "acoustic check with built-in speakers, microphone permission and EFIR_TEST_ECHO_WAV"]
    fn streamed_speech_does_not_open_a_microphone_turn() {
        let path = std::env::var_os("EFIR_TEST_ECHO_WAV").expect("set EFIR_TEST_ECHO_WAV");
        let wav = std::fs::read(path).unwrap();
        let (rate, pcm) = pcm_data(&wav).unwrap();
        let voice = VoiceIo::default();
        let (send, receive) = mpsc::channel();
        voice
            .start(move |event| {
                let _ = send.send(event);
            })
            .unwrap();

        let stream = |id| {
            let (send, parts) = mpsc::channel();
            for block in pcm.chunks(rate as usize / 5 * 2) {
                send.send(block.to_vec()).unwrap();
            }
            drop(send);
            assert!(voice.stream(id, 1, rate, parts).unwrap());
        };
        let start = Instant::now();
        stream(1);

        let mut finished = false;
        let mut deadline = Instant::now() + Duration::from_secs(30);
        while let Ok(event) =
            receive.recv_timeout(deadline.saturating_duration_since(Instant::now()))
        {
            match event {
                LiveMicEvent::SystemEchoCancellation(enabled) => eprintln!("System AEC: {enabled}"),
                LiveMicEvent::AudioEnded {
                    playback: 1,
                    clip: 1,
                } => {
                    finished = true;
                    deadline = Instant::now() + Duration::from_secs(1);
                }
                LiveMicEvent::Start | LiveMicEvent::Audio(_) => {
                    panic!(
                        "microphone event at {:?}, playback finished: {finished}, duration: {:.2}s",
                        start.elapsed(),
                        pcm.len() as f64 / (f64::from(rate) * 2.0)
                    );
                }
                LiveMicEvent::Error(error) => panic!("{error}"),
                _ => {}
            }
        }
        assert!(finished, "stream did not finish");
        if let Some(near_end) = std::env::var_os("EFIR_TEST_NEAR_END_WAV") {
            stream(2);
            thread::sleep(Duration::from_secs(2));
            // An independent playback client simulates a second voice that
            // isn't present in the app's echo reference.
            let gain = std::env::var("EFIR_TEST_NEAR_END_GAIN").unwrap_or_else(|_| "1".into());
            let mut external = std::process::Command::new("/usr/bin/afplay")
                .args(["-v", &gain])
                .arg(near_end)
                .spawn()
                .unwrap();
            let deadline = Instant::now() + Duration::from_secs(12);
            let mut heard = false;
            let mut previewed_while_speaking = false;
            while let Ok(event) =
                receive.recv_timeout(deadline.saturating_duration_since(Instant::now()))
            {
                match event {
                    LiveMicEvent::Preview {
                        pause: None,
                        playback: Some(2),
                        ..
                    } => {
                        previewed_while_speaking = true;
                    }
                    LiveMicEvent::Audio(_) => {
                        heard = true;
                        break;
                    }
                    LiveMicEvent::AudioEnded {
                        playback: 2,
                        clip: 1,
                    } => break,
                    LiveMicEvent::Error(error) => panic!("{error}"),
                    _ => {}
                }
            }
            let _ = external.kill();
            let _ = external.wait();
            assert!(
                heard,
                "microphone did not capture independent speech over the answer"
            );
            assert!(
                previewed_while_speaking,
                "speech was only recognized after a pause"
            );
            voice.stop_audio(2).unwrap();
        }
        if let Some(expected) = std::env::var_os("EFIR_TEST_PHYSICAL_SPEECH") {
            let engine = crate::engine::Engine::new().unwrap();
            engine.speech.warm_recognition().unwrap();
            stream(3);
            // Give the listener time to respond, keeping this phrase in playback.
            let expected = expected.to_string_lossy().to_lowercase();
            let deadline = Instant::now() + Duration::from_secs(30);
            let mut recognized_while_playing = false;
            while let Ok(event) =
                receive.recv_timeout(deadline.saturating_duration_since(Instant::now()))
            {
                match event {
                    LiveMicEvent::Preview {
                        wav,
                        playback: Some(3),
                        ..
                    } => {
                        let text = engine.speech.transcribe(wav).unwrap().to_lowercase();
                        if text.contains(&expected) {
                            voice.stop_audio(3).unwrap();
                            recognized_while_playing = true;
                            break;
                        }
                    }
                    LiveMicEvent::AudioEnded { playback: 3, .. } => break,
                    LiveMicEvent::Error(error) => panic!("{error}"),
                    _ => {}
                }
            }
            assert!(
                recognized_while_playing,
                "the expected phrase was not recognized during playback"
            );
        }
        voice.stop().unwrap();
    }
}
