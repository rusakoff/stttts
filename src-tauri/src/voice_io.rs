use std::ptr::NonNull;
use std::sync::{mpsc, Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use block2::RcBlock;
use objc2::rc::{autoreleasepool, Retained};
use objc2::AnyThread;
use objc2_avf_audio::{
    AVAudioEngine, AVAudioFormat, AVAudioPCMBuffer, AVAudioPlayerNode,
    AVAudioPlayerNodeCompletionCallbackType, AVAudioTime,
};

use crate::live_voice::{TurnDetector, TurnEvent, FRAME};
use crate::microphone::{check_permission, pcm_wave, resample, LiveMicEvent, WAV_RATE};

const AUDIO_RATE: f64 = 22_050.0;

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
    },
    StopAudio(u32),
    Stop,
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
                            process_audio(&engine, input, requests, &callbacks, &mut events)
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
            .recv_timeout(Duration::from_secs(3))
            .map_err(audio_error)?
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
}

impl Playback {
    fn can_play(&self, id: u32, talking: bool) -> bool {
        !talking && id > self.stopped && self.active.is_none_or(|active| id >= active)
    }

    fn interrupt(&mut self, id: u32) -> bool {
        self.stopped = self.stopped.max(id);
        if self.active.is_some_and(|active| active <= id) {
            self.active = None;
            true
        } else {
            false
        }
    }
}

struct AudioEngine {
    engine: Retained<AVAudioEngine>,
    player: Retained<AVAudioPlayerNode>,
    format: Retained<AVAudioFormat>,
    rate: u32,
}

type Captured = Arc<Mutex<Vec<f32>>>;

impl AudioEngine {
    fn start() -> Result<(Self, Captured), String> {
        Self::start_with_output(true).or_else(|_| Self::start_with_output(false))
    }

    fn start_with_output(use_device_channels: bool) -> Result<(Self, Captured), String> {
        // Both directions use the same voice-processing unit so its echo
        // canceller receives the signal actually sent to the speakers.
        unsafe {
            let engine = AVAudioEngine::new();
            let input = engine.inputNode();
            let output = engine.outputNode();
            // Read the hardware layout before switching the I/O units to voice mode.
            let speaker_channels = output.outputFormatForBus(0).channelCount();
            input
                .setVoiceProcessingEnabled_error(true)
                .map_err(audio_error)?;
            let capture = input.outputFormatForBus(0);
            let rate = capture.sampleRate() as u32;
            let channels = capture.channelCount() as usize;
            if rate < 8_000 || channels == 0 {
                return Err("Устройство ввода недоступно для эхоподавления.".into());
            }
            let interleaved = capture.isInterleaved();
            let samples = Arc::new(Mutex::new(Vec::with_capacity(rate as usize)));
            let captured = Arc::clone(&samples);
            let tap = RcBlock::new(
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
            );
            let format = AVAudioFormat::initStandardFormatWithSampleRate_channels(
                AVAudioFormat::alloc(),
                AUDIO_RATE,
                1,
            )
            .ok_or("Не удалось настроить формат голосового ответа.")?;
            let player = AVAudioPlayerNode::new();
            let mixer = engine.mainMixerNode();
            // Voice processing can expose extra microphone channels. Keep
            // the capture rate for voice I/O but mix to the speaker layout.
            let output_format = if use_device_channels && speaker_channels > 0 {
                AVAudioFormat::initStandardFormatWithSampleRate_channels(
                    AVAudioFormat::alloc(),
                    capture.sampleRate(),
                    speaker_channels,
                )
                .unwrap_or_else(|| capture.clone())
            } else {
                // Some routes require the same format on both voice I/O buses.
                capture.clone()
            };
            engine.attachNode(&player);
            engine.connect_to_format(&player, &mixer, Some(&format));
            engine.connect_to_format(&mixer, &output, Some(&output_format));
            input.installTapOnBus_bufferSize_format_block(0, 512, None, RcBlock::as_ptr(&tap));
            if let Err(error) = engine.startAndReturnError() {
                input.removeTapOnBus(0);
                return Err(audio_error(error));
            }
            Ok((
                Self {
                    engine,
                    player,
                    format,
                    rate,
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
                let _ = callbacks.send(Command::AudioEnded { playback, clip });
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
            self.player.stop();
            self.engine.inputNode().removeTapOnBus(0);
            self.engine.stop();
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
    audio: &AudioEngine,
    input: Captured,
    requests: mpsc::Receiver<Command>,
    callbacks: &mpsc::Sender<Command>,
    events: &mut impl FnMut(LiveMicEvent),
) -> Result<(), String> {
    let frame_samples = audio.rate as usize * FRAME / WAV_RATE as usize;
    let mut buffer = Vec::new();
    let mut turns = TurnDetector::default();
    let mut vad = earshot::Detector::default();
    let mut playback = Playback::default();
    let mut talking = false;
    loop {
        let command = requests.recv_timeout(Duration::from_millis(8));
        if matches!(
            command,
            Ok(Command::Stop) | Err(mpsc::RecvTimeoutError::Disconnected)
        ) {
            return Ok(());
        }
        if !unsafe { audio.engine.isRunning() } {
            return Err("Звуковое устройство отключилось. Запустите разговор снова.".into());
        }
        {
            let mut captured = input.lock().map_err(audio_error)?;
            buffer.append(&mut captured);
        }
        let consumed = (buffer.len() / frame_samples) * frame_samples;
        for frame in buffer[..consumed].chunks_exact(frame_samples) {
            let pcm: [i16; FRAME] = resample(frame, FRAME).try_into().expect("fixed frame size");
            let score = vad.predict_i16(&pcm);
            match turns.push(pcm, score) {
                Some(TurnEvent::Start) => {
                    talking = true;
                    if let Some(id) = playback.active {
                        playback.interrupt(id);
                        audio.stop_audio();
                        events(LiveMicEvent::BargeIn(id));
                    } else {
                        events(LiveMicEvent::Start);
                    }
                }
                Some(TurnEvent::End(samples)) => {
                    talking = false;
                    events(LiveMicEvent::Audio(pcm_wave(&samples)));
                }
                None => {}
            }
        }
        buffer.drain(..consumed);

        match command {
            Ok(Command::Queue {
                playback: id,
                clip,
                wav,
                result,
            }) => {
                let queued = if playback.can_play(id, talking) {
                    if let Some(previous) = playback.active.filter(|previous| *previous < id) {
                        playback.interrupt(previous);
                        audio.stop_audio();
                    }
                    audio.queue(&wav, id, clip, callbacks.clone()).map(|()| {
                        playback.active = Some(id);
                        true
                    })
                } else {
                    Ok(false)
                };
                let _ = result.send(queued);
            }
            Ok(Command::StopAudio(id)) => {
                if playback.interrupt(id) {
                    audio.stop_audio();
                }
            }
            Ok(Command::AudioEnded { playback: id, clip }) if playback.active == Some(id) => {
                events(LiveMicEvent::AudioEnded { playback: id, clip });
            }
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
            stopped: 0,
        };
        assert!(playback.interrupt(7));
        assert!(!playback.can_play(7, false));
        assert!(!playback.can_play(8, true));
        assert!(playback.can_play(8, false));
    }
}
