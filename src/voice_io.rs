use std::ptr::NonNull;
use std::sync::{Arc, Mutex, mpsc};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use block2::RcBlock;
use objc2::AnyThread;
use objc2::rc::{Retained, autoreleasepool};
use objc2_avf_audio::{
    AVAudioEngine, AVAudioFormat, AVAudioPCMBuffer, AVAudioPlayerNode,
    AVAudioPlayerNodeCompletionCallbackType, AVAudioTime,
};

use crate::echo::{SoftwareEcho, Tap};
use crate::live_voice::{FRAME, TurnDetector, TurnEvent};
use crate::microphone::{LiveMicEvent, WAV_RATE, check_permission, pcm_wave, resample};

const AUDIO_RATE: f64 = 22_050.0;
const START_SETTLE: Duration = Duration::from_millis(450);
const ROUTE_SETTLE: Duration = Duration::from_millis(300);
const ECHO_TAIL: Duration = Duration::from_millis(180);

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
        wav: Vec<u8>,
        result: mpsc::Sender<Result<bool, String>>,
    },
    AudioEnded {
        playback: u32,
        clip: u32,
        generation: u64,
    },
    ResumeAudio {
        playback: u32,
        clip: u32,
        generation: u64,
    },
    HoldInput(u32),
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
        let (result, response) = mpsc::channel();
        if !self.send(Command::Queue {
            playback,
            clip,
            wav,
            result,
        })? {
            return Ok(false);
        }
        response
            .recv_timeout(Duration::from_secs(6))
            .map_err(audio_error)?
    }

    pub fn hold_input(&self, playback: u32) -> Result<(), String> {
        self.send(Command::HoldInput(playback)).map(drop)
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

struct Clip {
    id: u32,
    wav: Vec<u8>,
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

    fn complete(&mut self, playback: u32, clip: u32, generation: u64) -> bool {
        if self.generation == generation
            && self.active == Some(playback)
            && self.clip.as_ref().is_some_and(|current| current.id == clip)
        {
            self.finish_clip();
            return true;
        }
        false
    }

    // Keep input locked across generation, gaps between clips and the echo tail.
    fn ignores_input(&self) -> bool {
        self.active.is_some() || self.echo_expected()
    }

    fn echo_expected(&self) -> bool {
        self.clip.is_some() || self.finished_at.is_some_and(|at| at.elapsed() < ECHO_TAIL)
    }
}

struct AudioEngine {
    engine: Retained<AVAudioEngine>,
    player: Retained<AVAudioPlayerNode>,
    format: Retained<AVAudioFormat>,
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

impl AudioEngine {
    fn start() -> Result<(Self, Captured), String> {
        // A failed voice-processing graph can leave the default input on an
        // aggregate device until Core Audio restores the hardware route.
        // Release each graph before waiting and reading the format again.
        let mut result = autoreleasepool(|_| Self::start_stable(true));
        for system_echo in [true, false, false] {
            if result.is_ok() {
                break;
            }
            thread::sleep(ROUTE_SETTLE);
            result = autoreleasepool(|_| Self::start_stable(system_echo));
        }
        result
    }

    fn start_stable(echo_cancellation: bool) -> Result<(Self, Captured), String> {
        let (audio, input) = Self::start_graph(echo_cancellation)?;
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

    fn start_graph(echo_cancellation: bool) -> Result<(Self, Captured), String> {
        unsafe {
            let engine = AVAudioEngine::new();
            let input = engine.inputNode();
            if echo_cancellation {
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
            let software_echo = (!echo_cancellation).then(SoftwareEcho::new);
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
            let format = AVAudioFormat::initStandardFormatWithSampleRate_channels(
                AVAudioFormat::alloc(),
                AUDIO_RATE,
                1,
            )
            .ok_or("Не удалось настроить формат голосового ответа.")?;
            let player = AVAudioPlayerNode::new();
            let mixer = engine.mainMixerNode();
            // Let the engine track the output hardware's format on the mixer-to-output link.
            engine.attachNode(&player);
            engine.connect_to_format(&player, &mixer, Some(&format));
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
                    player,
                    format,
                    rate,
                    software_echo,
                },
                samples,
            ))
        }
    }

    fn queue(
        &self,
        wav: &[u8],
        playback: u32,
        clip: u32,
        generation: u64,
        callbacks: mpsc::Sender<Command>,
    ) -> Result<(), String> {
        let pcm = pcm_data(wav)?;
        let frames = pcm.len() / 2;
        // The input is the app's mono PCM WAV and the destination is a mono float buffer.
        unsafe {
            let buffer = AVAudioPCMBuffer::initWithPCMFormat_frameCapacity(
                AVAudioPCMBuffer::alloc(),
                &self.format,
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
            let ended = RcBlock::new(move |_: AVAudioPlayerNodeCompletionCallbackType| {
                let _ = callbacks.send(Command::AudioEnded {
                    playback,
                    clip,
                    generation,
                });
            });
            self.player
                .scheduleBuffer_completionCallbackType_completionHandler(
                    &buffer,
                    AVAudioPlayerNodeCompletionCallbackType::DataPlayedBack,
                    RcBlock::as_ptr(&ended),
                );
            if !self.player.isPlaying() {
                self.player.play();
            }
        }
        Ok(())
    }

    fn stop_audio(&self) {
        unsafe { self.player.stop() };
    }
}

impl Drop for AudioEngine {
    fn drop(&mut self) {
        unsafe {
            self.engine.stop();
            self.player.stop();
            self.engine.inputNode().removeTapOnBus(0);
            if self.software_echo.is_some() {
                self.engine.mainMixerNode().removeTapOnBus(0);
            }
        }
    }
}

fn pcm_data(wav: &[u8]) -> Result<&[u8], String> {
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
        || count(24) != Some(AUDIO_RATE as usize)
        || wav.get(34..40) != Some(b"\x10\x00data")
        || bytes == 0
        || bytes % 2 != 0
        || bytes > 4_000_000
    {
        return Err("Ожидается моно WAV от Vosk TTS.".into());
    }
    wav.get(44..44 + bytes)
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
    let mut vad = earshot::Detector::default();
    let mut playback = Playback::default();
    let mut started = Instant::now();
    let mut rapid_restarts = 0;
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
            vad = earshot::Detector::default();
            playback.generation += 1;
            drop(audio);
            (audio, input) = AudioEngine::start().map_err(|error| {
                format!("Не удалось восстановить звук в живом разговоре. {error}")
            })?;
            started = Instant::now();
            events(LiveMicEvent::SystemEchoCancellation(
                audio.software_echo.is_none(),
            ));
            if let (Some(id), Some(clip)) = (playback.active, &playback.clip) {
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
        if playback.ignores_input() {
            buffer.clear();
            processed.clear();
        }
        let consumed = (processed.len() / FRAME) * FRAME;
        for frame in processed[..consumed].chunks_exact(FRAME) {
            let pcm: [i16; FRAME] = frame.try_into().expect("fixed frame size");
            let score = vad.predict_i16(&pcm);
            match turns.push(pcm, score) {
                Some(TurnEvent::Start) => events(LiveMicEvent::Start),
                Some(TurnEvent::Resumed) => events(LiveMicEvent::Resumed),
                Some(TurnEvent::End(samples)) => {
                    events(LiveMicEvent::Audio(pcm_wave(&samples)));
                }
                None => {
                    if let Some((samples, hint)) = turns.preview() {
                        events(LiveMicEvent::Preview(pcm_wave(samples), hint));
                    }
                }
            }
        }
        processed.drain(..consumed);

        match command {
            Ok(Command::HoldInput(id)) if playback.can_play(id) => {
                if let Some(previous) = playback.active.filter(|previous| *previous < id) {
                    playback.interrupt(previous);
                    audio.stop_audio();
                }
                playback.active = Some(id);
                turns = TurnDetector::default();
                vad = earshot::Detector::default();
                buffer.clear();
                processed.clear();
            }
            Ok(Command::Queue {
                playback: id,
                clip,
                wav,
                result,
            }) => {
                let queued = if playback.can_play(id) {
                    if let Some(previous) = playback.active.filter(|previous| *previous < id) {
                        playback.interrupt(previous);
                        audio.stop_audio();
                    }
                    audio
                        .queue(&wav, id, clip, playback.generation, callbacks.clone())
                        .map(|()| {
                            playback.active = Some(id);
                            playback.clip = Some(Clip { id: clip, wav });
                            true
                        })
                } else {
                    Ok(false)
                };
                let started = matches!(queued, Ok(true));
                if result.send(queued).is_err() && started && playback.interrupt(id) {
                    audio.stop_audio();
                }
            }
            Ok(Command::StopAudio(id)) => {
                if playback.interrupt(id) {
                    audio.stop_audio();
                }
            }
            Ok(Command::AudioEnded {
                playback: id,
                clip,
                generation,
            }) => {
                if playback.complete(id, clip, generation) {
                    events(LiveMicEvent::AudioEnded { playback: id, clip });
                }
            }
            Ok(Command::ResumeAudio {
                playback: id,
                clip,
                generation,
            }) if playback.generation == generation && playback.active == Some(id) => {
                if let Some(current) = &playback.clip
                    && current.id == clip
                {
                    audio.queue(&current.wav, id, clip, generation, callbacks.clone())?;
                }
            }
            #[cfg(test)]
            Ok(Command::ResetEngine) => unsafe { audio.engine.stop() },
            _ => {}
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
        assert_eq!(pcm_data(&wav).unwrap(), &[123, 0, 56, 254]);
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
            clip: Some(Clip { id: 2, wav: vec![] }),
            generation: 1,
            ..Playback::default()
        };
        assert!(playback.echo_expected());
        assert!(!playback.complete(7, 2, 0));
        assert!(playback.clip.is_some());
        assert!(playback.complete(7, 2, 1));
        assert!(playback.echo_expected());
        playback.finished_at = Some(Instant::now() - ECHO_TAIL);
        assert!(playback.ignores_input(), "pause between clips");
        assert!(playback.interrupt(7));
        assert!(playback.ignores_input(), "speaker echo tail");
        playback.finished_at = Some(Instant::now() - ECHO_TAIL);
        assert!(!playback.echo_expected());
        assert!(!playback.ignores_input());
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
        let mut wav = pcm_wave(&[0; AUDIO_RATE as usize]);
        wav[24..28].copy_from_slice(&(AUDIO_RATE as u32).to_le_bytes());
        wav[28..32].copy_from_slice(&(2 * AUDIO_RATE as u32).to_le_bytes());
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
    #[ignore = "acoustic check on macOS with speech fixtures and built-in speakers"]
    fn independent_speech_cannot_interrupt_the_answer() {
        let exe = std::env::current_exe().unwrap();
        let fixtures = exe.ancestors().nth(2).unwrap().join("Resources");
        let wav = std::fs::read(fixtures.join("assistant.wav")).unwrap();
        let voice = VoiceIo::default();
        let (send, receive) = mpsc::channel();
        voice
            .start(move |event| {
                let _ = send.send(event);
            })
            .unwrap();
        assert!(matches!(
            receive.recv_timeout(Duration::from_secs(3)).unwrap(),
            LiveMicEvent::SystemEchoCancellation(false)
        ));
        let wait_for = |expected| {
            let deadline = Instant::now() + Duration::from_secs(12);
            while let Ok(event) =
                receive.recv_timeout(deadline.saturating_duration_since(Instant::now()))
            {
                match event {
                    LiveMicEvent::AudioEnded { playback, clip: 1 } => {
                        assert_eq!(playback, expected);
                        return;
                    }
                    LiveMicEvent::Start | LiveMicEvent::Audio(_) => {
                        panic!("microphone accepted a turn during playback")
                    }
                    LiveMicEvent::Error(error) => panic!("{error}"),
                    _ => {}
                }
            }
            panic!("acoustic playback did not reach event {expected}");
        };
        voice.hold_input(1).unwrap();
        assert!(voice.queue(1, 1, wav.clone()).unwrap());
        wait_for(1);
        assert!(voice.queue(2, 1, wav).unwrap());
        thread::sleep(Duration::from_millis(650));
        assert!(
            !receive
                .try_iter()
                .any(|event| matches!(event, LiveMicEvent::Start | LiveMicEvent::Audio(_))),
            "assistant audio interrupted itself before the second voice"
        );
        let mut near = std::process::Command::new("/usr/bin/afplay")
            .arg(fixtures.join("near-end.wav"))
            .spawn()
            .unwrap();
        wait_for(2);
        near.wait().unwrap();
        voice.stop().unwrap();
    }
}
