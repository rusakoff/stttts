#[cfg(not(target_os = "macos"))]
use crate::live_voice::{FRAME, TurnDetector, TurnEvent};
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{FromSample, SampleFormat, SizedSample};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::thread::{self, JoinHandle};
use std::time::Duration;
#[cfg(not(target_os = "macos"))]
use std::time::Instant;

const MAX_SECONDS: usize = 30;
pub const WAV_RATE: u32 = 16_000;

#[derive(Default)]
pub struct Microphone {
    capture: Mutex<Option<Capture>>,
}

struct Capture {
    stop: mpsc::Sender<()>,
    audio: JoinHandle<Result<Vec<u8>, String>>,
    level: Arc<AtomicU32>,
    #[cfg(not(target_os = "macos"))]
    live: Option<Arc<Mutex<LiveGate>>>,
}

#[cfg(not(target_os = "macos"))]
#[derive(Default)]
struct LiveGate {
    muted: bool,
    resume_at: Option<Instant>,
}

pub enum LiveMicEvent {
    Start,
    Resumed,
    Preview(Vec<u8>, crate::live_voice::PauseHint),
    Audio(Vec<u8>),
    Error(String),
    Closed,
    #[cfg(target_os = "macos")]
    SystemEchoCancellation(bool),
    #[cfg(target_os = "macos")]
    AudioEnded {
        playback: u32,
        clip: u32,
    },
}

impl Microphone {
    pub fn start(&self) -> Result<(), String> {
        self.start_capture(
            #[cfg(not(target_os = "macos"))]
            None,
            |stop, data, rate| {
                let _ = stop.recv_timeout(Duration::from_secs((MAX_SECONDS + 1) as u64));
                let mut data = data.lock().map_err(audio_error)?;
                if let Some(error) = data.error.take() {
                    return Err(error);
                }
                wave(&data.mono, rate)
            },
        )
    }

    #[cfg(not(target_os = "macos"))]
    pub fn start_live(
        &self,
        mut events: impl FnMut(LiveMicEvent) + Send + 'static,
    ) -> Result<(), String> {
        let gate = Arc::new(Mutex::new(LiveGate::default()));
        self.start_capture(Some(Arc::clone(&gate)), move |stop, data, rate| {
            if let Err(error) = listen_live(stop, data, rate, &gate, &mut events) {
                events(LiveMicEvent::Error(error));
            }
            events(LiveMicEvent::Closed);
            Ok(Vec::new())
        })
    }

    #[cfg(not(target_os = "macos"))]
    pub fn set_live_muted(&self, muted: bool) -> Result<bool, String> {
        let capture = self.capture.lock().map_err(audio_error)?;
        let Some(gate) = capture.as_ref().and_then(|capture| capture.live.as_ref()) else {
            return Ok(false);
        };
        let mut gate = gate.lock().map_err(audio_error)?;
        gate.muted = muted;
        gate.resume_at = (!muted).then(|| Instant::now() + Duration::from_millis(220));
        Ok(true)
    }

    fn start_capture(
        &self,
        #[cfg(not(target_os = "macos"))] live: Option<Arc<Mutex<LiveGate>>>,
        run: impl FnOnce(mpsc::Receiver<()>, Arc<Mutex<Samples>>, u32) -> Result<Vec<u8>, String>
        + Send
        + 'static,
    ) -> Result<(), String> {
        let mut capture = self.capture.lock().map_err(audio_error)?;
        if capture.is_some() {
            return Err("Микрофон уже записывает.".into());
        }
        check_permission()?;
        let (ready_send, ready_receive) = mpsc::channel();
        let (stop, stop_receive) = mpsc::channel();
        let level = Arc::new(AtomicU32::new(0));
        let thread_level = Arc::clone(&level);
        let audio = thread::Builder::new()
            .name("microphone".into())
            .spawn(move || {
                let (stream, data, rate) = match input_stream(thread_level) {
                    Ok(input) => input,
                    Err(error) => {
                        let _ = ready_send.send(Err(error.clone()));
                        return Err(error);
                    }
                };
                if ready_send.send(Ok(())).is_err() {
                    return Err("Запись отменена.".into());
                }
                let result = run(stop_receive, data, rate);
                drop(stream);
                result
            })
            .map_err(audio_error)?;
        ready_receive
            .recv_timeout(Duration::from_secs(8))
            .map_err(|_| {
                "Не удалось запустить микрофон. Проверьте устройство ввода.".to_owned()
            })??;
        *capture = Some(Capture {
            stop,
            audio,
            level,
            #[cfg(not(target_os = "macos"))]
            live,
        });
        Ok(())
    }

    pub fn stop(&self) -> Result<Vec<u8>, String> {
        let mut guard = self.capture.lock().map_err(audio_error)?;
        let capture = guard.take().ok_or("Запись микрофона не запущена.")?;
        let _ = capture.stop.send(());
        capture
            .audio
            .join()
            .map_err(|_| "Запись микрофона прервалась.".to_owned())?
    }

    pub fn level(&self) -> f32 {
        self.capture
            .try_lock()
            .ok()
            .and_then(|capture| {
                capture
                    .as_ref()
                    .map(|capture| capture.level.load(Ordering::Relaxed))
            })
            .map(f32::from_bits)
            .unwrap_or(0.0)
    }
}

struct Samples {
    mono: Vec<f32>,
    error: Option<String>,
}

fn input_stream(level: Arc<AtomicU32>) -> Result<(cpal::Stream, Arc<Mutex<Samples>>, u32), String> {
    let device = cpal::default_host()
        .default_input_device()
        .ok_or("Микрофон не найден. Проверьте устройство ввода.")?;
    let supported = device.default_input_config().map_err(audio_error)?;
    let config = supported.config();
    let rate = config.sample_rate.0;
    let limit = rate as usize * MAX_SECONDS;
    let data = Arc::new(Mutex::new(Samples {
        mono: Vec::with_capacity(limit),
        error: None,
    }));
    let stream = match supported.sample_format() {
        SampleFormat::F32 => build::<f32>(&device, &config, &data, level, limit),
        SampleFormat::F64 => build::<f64>(&device, &config, &data, level, limit),
        SampleFormat::I8 => build::<i8>(&device, &config, &data, level, limit),
        SampleFormat::I16 => build::<i16>(&device, &config, &data, level, limit),
        SampleFormat::I24 => build::<cpal::I24>(&device, &config, &data, level, limit),
        SampleFormat::I32 => build::<i32>(&device, &config, &data, level, limit),
        SampleFormat::I64 => build::<i64>(&device, &config, &data, level, limit),
        SampleFormat::U8 => build::<u8>(&device, &config, &data, level, limit),
        SampleFormat::U16 => build::<u16>(&device, &config, &data, level, limit),
        SampleFormat::U32 => build::<u32>(&device, &config, &data, level, limit),
        SampleFormat::U64 => build::<u64>(&device, &config, &data, level, limit),
        _ => return Err("Микрофон использует неподдерживаемый звуковой формат.".into()),
    }
    .map_err(audio_error)?;
    stream.play().map_err(audio_error)?;
    Ok((stream, data, rate))
}

fn build<T: SizedSample>(
    device: &cpal::Device,
    config: &cpal::StreamConfig,
    data: &Arc<Mutex<Samples>>,
    level: Arc<AtomicU32>,
    limit: usize,
) -> Result<cpal::Stream, cpal::BuildStreamError>
where
    f32: FromSample<T>,
{
    let samples = Arc::clone(data);
    let errors = Arc::clone(data);
    let channels = usize::from(config.channels);
    device.build_input_stream(
        config,
        move |input: &[T], _| {
            let Ok(mut data) = samples.lock() else { return };
            let remaining = limit.saturating_sub(data.mono.len());
            let mut peak = 0.0_f32;
            for frame in input.chunks_exact(channels).take(remaining) {
                let sample = frame
                    .iter()
                    .map(|value| value.to_sample::<f32>())
                    .sum::<f32>()
                    / channels as f32;
                peak = peak.max(sample.abs());
                data.mono.push(sample);
            }
            level.store(peak.to_bits(), Ordering::Relaxed);
        },
        move |error| {
            if let Ok(mut data) = errors.lock() {
                data.error = Some(audio_error(error));
            }
        },
        None,
    )
}

#[cfg(not(target_os = "macos"))]
fn listen_live(
    stop: mpsc::Receiver<()>,
    data: Arc<Mutex<Samples>>,
    rate: u32,
    gate: &Mutex<LiveGate>,
    events: &mut impl FnMut(LiveMicEvent),
) -> Result<(), String> {
    let frame_samples = rate as usize * FRAME / WAV_RATE as usize;
    let mut buffer = Vec::new();
    let mut detector = TurnDetector::default();
    let mut vad = earshot::Detector::default();
    let mut was_muted = false;
    while let Err(mpsc::RecvTimeoutError::Timeout) = stop.recv_timeout(Duration::from_millis(12)) {
        {
            let mut input = data.lock().map_err(audio_error)?;
            if let Some(error) = input.error.take() {
                return Err(error);
            }
            buffer.append(&mut input.mono);
        }
        let gate = gate.lock().map_err(audio_error)?;
        let muted = gate.muted || gate.resume_at.is_some_and(|until| Instant::now() < until);
        if muted {
            if !was_muted {
                detector = TurnDetector::default();
                vad = earshot::Detector::default();
            }
            was_muted = true;
            buffer.clear();
            continue;
        }
        was_muted = false;
        let consumed = (buffer.len() / frame_samples) * frame_samples;
        for frame in buffer[..consumed].chunks_exact(frame_samples) {
            let pcm = resample(frame, FRAME);
            let pcm: [i16; FRAME] = pcm.try_into().expect("fixed frame size");
            let score = vad.predict_i16(&pcm);
            match detector.push(pcm, score) {
                Some(TurnEvent::Start) => {
                    events(LiveMicEvent::Start);
                }
                Some(TurnEvent::Resumed) => events(LiveMicEvent::Resumed),
                Some(TurnEvent::End(samples)) => {
                    events(LiveMicEvent::Audio(pcm_wave(&samples)));
                }
                None => {
                    if let Some((samples, hint)) = detector.preview() {
                        events(LiveMicEvent::Preview(pcm_wave(samples), hint));
                    }
                }
            }
        }
        buffer.drain(..consumed);
    }
    Ok(())
}

fn wave(samples: &[f32], rate: u32) -> Result<Vec<u8>, String> {
    let frames = samples.len() * WAV_RATE as usize / rate as usize;
    if frames < WAV_RATE as usize / 10 {
        return Err("Запись слишком короткая. Удерживайте микрофон включённым чуть дольше.".into());
    }
    Ok(pcm_wave(&resample(samples, frames)))
}

pub(crate) fn pcm_wave(samples: &[i16]) -> Vec<u8> {
    pcm_wave_at(samples, WAV_RATE)
}

pub(crate) fn pcm_wave_at(samples: &[i16], rate: u32) -> Vec<u8> {
    let frames = samples.len();
    let bytes = frames as u32 * 2;
    let mut wav = Vec::with_capacity(44 + bytes as usize);
    wav.extend(b"RIFF");
    wav.extend((36 + bytes).to_le_bytes());
    wav.extend(b"WAVEfmt ");
    wav.extend(16_u32.to_le_bytes()); // PCM format chunk size
    wav.extend(1_u16.to_le_bytes()); // PCM
    wav.extend(1_u16.to_le_bytes()); // Mono
    wav.extend(rate.to_le_bytes());
    wav.extend((rate * 2).to_le_bytes());
    wav.extend(2_u16.to_le_bytes()); // Bytes per frame
    wav.extend(16_u16.to_le_bytes()); // Bits per sample
    wav.extend(b"data");
    wav.extend(bytes.to_le_bytes());

    for sample in samples {
        wav.extend(sample.to_le_bytes());
    }
    wav
}

pub(crate) fn resample(samples: &[f32], frames: usize) -> Vec<i16> {
    let step = samples.len() as f64 / frames as f64;
    let mut pcm = Vec::with_capacity(frames);
    for frame in 0..frames {
        let begin = frame as f64 * step;
        let end = (begin + step).min(samples.len() as f64);
        let mut total = 0.0;
        let first = begin.floor() as usize;
        let last = end.ceil() as usize;
        for (offset, sample) in samples[first..last].iter().enumerate() {
            let index = (first + offset) as f64;
            let overlap = end.min(index + 1.0) - begin.max(index);
            total += *sample as f64 * overlap;
        }
        let scaled = (total / step).clamp(-1.0, 1.0) * i16::MAX as f64;
        pcm.push(scaled.round() as i16);
    }
    pcm
}

fn audio_error(error: impl std::fmt::Display) -> String {
    format!("Микрофон: {error}")
}

#[cfg(target_os = "macos")]
pub(crate) fn check_permission() -> Result<(), String> {
    use block2::RcBlock;
    use objc2_av_foundation::{AVAuthorizationStatus, AVCaptureDevice, AVMediaTypeAudio};

    // Audio is a system-provided AVMediaType. The completion block owns its sender.
    let media = unsafe { AVMediaTypeAudio }.ok_or("Системный микрофон недоступен.")?;
    let status = unsafe { AVCaptureDevice::authorizationStatusForMediaType(media) };
    let allowed = match status {
        AVAuthorizationStatus::Authorized => true,
        AVAuthorizationStatus::NotDetermined => {
            let (send, receive) = mpsc::channel();
            let callback = RcBlock::new(move |granted: objc2::runtime::Bool| {
                let _ = send.send(granted.as_bool());
            });
            unsafe {
                AVCaptureDevice::requestAccessForMediaType_completionHandler(media, &callback)
            };
            receive
                .recv_timeout(Duration::from_secs(90))
                .unwrap_or(false)
        }
        _ => false,
    };
    if allowed {
        Ok(())
    } else {
        Err("Разрешите «Эфиру» доступ к микрофону в «Системные настройки → Конфиденциальность и безопасность → Микрофон».".into())
    }
}

#[cfg(not(target_os = "macos"))]
fn check_permission() -> Result<(), String> {
    Ok(())
}
