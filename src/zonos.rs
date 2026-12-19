use base64::{Engine as _, engine::general_purpose::STANDARD};
use reqwest::blocking::{Client, Response};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::fs;
use std::io::{BufRead, BufReader, Read};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc;
use std::time::{Duration, SystemTime};
use uuid::Uuid;

pub const PCM_RATE: u32 = 22_050;
const MODEL: &str = "gguf/backbone-ptq.gguf";

fn error(err: impl std::fmt::Display) -> String {
    format!("ZONOS3-Mini: {err}")
}

pub fn binary(script: &Path) -> PathBuf {
    #[cfg(windows)]
    if let Ok(exe) = std::env::current_exe() {
        return exe.with_file_name("zonos3-server.exe");
    }
    let root = script
        .ancestors()
        .nth(2)
        .unwrap_or_else(|| Path::new(env!("CARGO_MANIFEST_DIR")));
    if root.file_name().is_some_and(|name| name == "Resources") {
        root.with_file_name("MacOS").join("zonos3-server")
    } else {
        root.join("target/zonos-native/zonos3-server")
    }
}

struct Speaker {
    updated: SystemTime,
    size: u64,
    id: String,
}

pub struct Server {
    child: Child,
    client: Client,
    address: String,
    token: String,
    speakers: HashMap<PathBuf, Speaker>,
    warmed: bool,
}

impl Server {
    pub fn spawn(executable: &Path, model: &Path) -> Result<Self, String> {
        let client = Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(Duration::from_secs(3))
            .timeout(Duration::from_secs(90))
            .build()
            .map_err(error)?;
        let token = Uuid::new_v4().simple().to_string();
        let mut command = Command::new(executable);
        command
            .arg(model.join(MODEL))
            .args([
                "--host",
                "127.0.0.1",
                "--port",
                "0",
                "--gpu",
                "--batch",
                "2",
                "--zac-threads",
                "1",
            ])
            .env("ZONOS3_ACCESS_TOKEN", &token)
            .env("ZONOS3_PREFIX_STREAM_FIRST_CHUNK_FRAMES", "2")
            .env("ZONOS3_PREFIX_STREAM_CHUNK_FRAMES", "8")
            .env("EFIR_MONITOR_STDIN", "1")
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::piped());
        if std::env::var_os("ZONOS3_FFMPEG").is_none()
            && let Some(ffmpeg) = ["/opt/homebrew/bin/ffmpeg", "/usr/local/bin/ffmpeg"]
                .into_iter()
                .find(|path| Path::new(path).is_file())
        {
            command.env("ZONOS3_FFMPEG", ffmpeg);
        }
        let child = command.spawn().map_err(error)?;
        let mut server = Self {
            child,
            client,
            address: String::new(),
            token,
            speakers: HashMap::new(),
            warmed: false,
        };
        let stderr = server.child.stderr.take().expect("piped ZONOS stderr");
        let (send, receive) = mpsc::channel();
        std::thread::Builder::new()
            .name("zonos-stderr".into())
            .spawn(move || {
                let mut ready = Some(send);
                let mut failure = "процесс завершился при запуске.".to_owned();
                for line in BufReader::new(stderr).lines().map_while(Result::ok) {
                    if let Some(port) = line
                        .strip_prefix("zonos3-server: listening on http://127.0.0.1:")
                        .and_then(|tail| tail.split_whitespace().next())
                        .and_then(|port| port.parse::<u16>().ok())
                        .filter(|&port| port != 0)
                    {
                        if let Some(send) = ready.take() {
                            let _ = send.send(Ok(port));
                        }
                    } else if line.starts_with("error:") {
                        failure = line;
                    }
                }
                if let Some(send) = ready {
                    let _ = send.send(Err(error(failure)));
                }
            })
            .map_err(error)?;
        let port = receive
            .recv_timeout(Duration::from_secs(60))
            .map_err(|_| error("движок не запустился вовремя."))??;
        server.address = format!("http://127.0.0.1:{port}");
        Ok(server)
    }

    pub fn running(&mut self) -> bool {
        matches!(self.child.try_wait(), Ok(None))
    }

    fn post(&self, path: &str, body: Value) -> Result<Response, String> {
        let response = self
            .client
            .post(format!("{}{path}", self.address))
            .bearer_auth(&self.token)
            .header("X-TTS-Session-ID", "efir")
            .json(&body)
            .send()
            .map_err(error)?;
        if response.status().is_success() {
            return Ok(response);
        }
        let status = response.status();
        let detail = response.json::<Value>().ok().and_then(|body| {
            body.get("detail").map(|detail| {
                detail
                    .as_str()
                    .map_or_else(|| detail.to_string(), str::to_owned)
            })
        });
        Err(error(detail.unwrap_or_else(|| status.to_string())))
    }

    fn speaker(&mut self, reference: &Path) -> Result<String, String> {
        let meta = reference.metadata().map_err(error)?;
        let updated = meta.modified().map_err(error)?;
        if let Some(speaker) = self.speakers.get(reference)
            && speaker.updated == updated
            && speaker.size == meta.len()
        {
            return Ok(speaker.id.clone());
        }
        let audio = fs::read(reference).map_err(error)?;
        let body = self.post(
            "/v2/speakers",
            json!({"speaker_audio_base64": STANDARD.encode(audio), "speaker_audio_name": "recording.wav"}),
        )?.json::<Value>().map_err(error)?;
        let id = body["id"]
            .as_str()
            .ok_or_else(|| error("голос не зарегистрирован."))?
            .to_owned();
        self.speakers.insert(
            reference.to_owned(),
            Speaker {
                updated,
                size: meta.len(),
                id: id.clone(),
            },
        );
        Ok(id)
    }

    pub fn warm(&mut self, reference: &Path) -> Result<(), String> {
        // The first generation also computes this voice's embedding. Once
        // warmed, a cached profile switches without an extra spoken phrase.
        if self.warmed && self.speakers.contains_key(reference) {
            return Ok(());
        }
        self.stream("Сегодня назначим две встречи.", reference, |_| true)
    }

    pub fn stream(
        &mut self,
        text: &str,
        reference: &Path,
        send: impl FnMut(Vec<u8>) -> bool,
    ) -> Result<(), String> {
        self.stream_report(text, reference, send, |_| {})
    }

    pub fn stream_report(
        &mut self,
        mut text: &str,
        reference: &Path,
        mut send: impl FnMut(Vec<u8>) -> bool,
        mut report: impl FnMut(&str),
    ) -> Result<(), String> {
        let speaker = self.speaker(reference)?;
        loop {
            let end = crate::sentences::speech_chunk_end(text, 360);
            let fragment = text[..end].trim();
            report(fragment);
            let mut response = self.post(
                "/v2/generate",
                json!({
                    "text": fragment, "language": "ru", "speaker_mode": "embedding",
                    "speaker_embedding_id": speaker, "stream": true, "format": "pcm",
                    "stream_decode": "prefix", "stream_codebooks": 10
                }),
            )?;
            if !read_pcm(&mut response, fragment, &mut send)? {
                return Ok(());
            }
            self.warmed = true;
            text = text[end..].trim_start();
            if text.is_empty() {
                return Ok(());
            }
        }
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn read_pcm(
    source: &mut impl Read,
    text: &str,
    send: &mut impl FnMut(Vec<u8>) -> bool,
) -> Result<bool, String> {
    let mut audio = Playback::default();
    let mut bytes = [0; 8192];
    let mut pending = 0;
    loop {
        let received = source.read(&mut bytes[pending..]).map_err(error)?;
        if received == 0 {
            break;
        }
        let size = pending + received;
        // The server sends 44.1 kHz float32 mono. Preserve pairs across TCP
        // reads when converting to the app's fixed 22.05 kHz playback clock.
        let complete = size / 8 * 8;
        let mut samples = Vec::with_capacity(complete / 8);
        for pair in bytes[..complete].chunks_exact(8) {
            let first = f32::from_le_bytes(pair[..4].try_into().unwrap());
            let second = f32::from_le_bytes(pair[4..].try_into().unwrap());
            if !first.is_finite() || !second.is_finite() {
                return Err(error("движок вернул повреждённый звук."));
            }
            samples.push((first + second) * 0.5);
        }
        if !samples.is_empty() && !audio.push(samples, send) {
            return Ok(false);
        }
        bytes.copy_within(complete..size, 0);
        pending = size - complete;
    }
    if pending != 0 {
        return Err(error("поток звука оборвался."));
    }
    audio.finish(text, send)
}

#[derive(Default)]
struct Playback {
    opening: Vec<f32>,
    gain: Option<f32>,
    target_gain: f32,
    level_window: Vec<f32>,
    trailing: usize,
    audible: bool,
}

impl Playback {
    fn push(&mut self, samples: Vec<f32>, send: &mut impl FnMut(Vec<u8>) -> bool) -> bool {
        if self.gain.is_some() {
            return self.emit(&samples, send);
        }
        self.opening.extend(samples);
        let onset = self
            .opening
            .iter()
            .position(|sample| sample.abs() > 0.001)
            .unwrap_or(self.opening.len());
        self.opening
            .drain(..onset.saturating_sub((PCM_RATE as usize + 12) / 25));
        if self.opening.len() < (PCM_RATE as usize * 18) / 100 {
            return true;
        }
        self.flush_opening(send)
    }

    fn flush_opening(&mut self, send: &mut impl FnMut(Vec<u8>) -> bool) -> bool {
        let samples = std::mem::take(&mut self.opening);
        if samples.is_empty() || samples.iter().all(|sample| sample.abs() <= 0.001) {
            return true;
        }
        self.target_gain = speech_gain(&samples);
        self.gain = Some(self.target_gain);
        self.emit(&samples, send)
    }

    fn emit(&mut self, samples: &[f32], send: &mut impl FnMut(Vec<u8>) -> bool) -> bool {
        let mut gain = self.gain.unwrap_or(1.0);
        let mut bytes = Vec::with_capacity(samples.len() * 2);
        for &sample in samples {
            self.level_window.push(sample);
            if self.level_window.len() == PCM_RATE as usize / 2 {
                let power = self
                    .level_window
                    .iter()
                    .map(|value| value * value)
                    .sum::<f32>()
                    / self.level_window.len() as f32;
                if power > 0.0001 {
                    let desired = speech_gain(&self.level_window);
                    // Correct gently, keeping normal emphasis within a phrase.
                    self.target_gain = (gain * 0.65 + desired * 0.35).clamp(0.25, 4.0);
                }
                self.level_window.clear();
            }
            gain += (self.target_gain - gain) / (PCM_RATE as f32 * 0.15);
            let scaled = sample * gain;
            // A soft knee keeps strong transients below the playback ceiling.
            let amplitude = scaled.abs();
            let peak = if amplitude <= 0.7 {
                amplitude
            } else {
                0.7 + 0.192 * ((amplitude - 0.7) / 0.192).tanh()
            };
            let pcm = (peak.copysign(scaled) * 32768.0).round() as i16;
            if pcm.unsigned_abs() > 200 {
                self.audible = true;
                self.trailing = 0;
            } else {
                self.trailing += 1;
            }
            bytes.extend_from_slice(&pcm.to_le_bytes());
        }
        self.gain = Some(gain);
        send(bytes)
    }

    fn finish(
        mut self,
        text: &str,
        send: &mut impl FnMut(Vec<u8>) -> bool,
    ) -> Result<bool, String> {
        if !self.flush_opening(send) {
            return Ok(false);
        }
        if !self.audible {
            return Err(error("модель не вернула речь."));
        }
        let text = text.trim_end_matches([' ', '"', '»', '”']);
        let millis = if text.ends_with("...") || text.ends_with('…') {
            480
        } else if text.ends_with(['?', '!']) {
            350
        } else if text.ends_with('.') {
            280
        } else {
            0
        };
        let pause = ((PCM_RATE as usize * millis + 500) / 1000).saturating_sub(self.trailing);
        Ok(pause == 0 || send(vec![0; pause * 2]))
    }
}

fn speech_gain(samples: &[f32]) -> f32 {
    // BS.1770 K weighting at the playback rate. Two biquads, matching the
    // shelf and high-pass used by the other speech workers.
    fn filter(
        input: impl Iterator<Item = f64>,
        b: [f64; 3],
        a: [f64; 2],
    ) -> impl Iterator<Item = f64> {
        let (mut z1, mut z2) = (0.0, 0.0);
        input.map(move |x| {
            let y = b[0] * x + z1;
            z1 = b[1] * x - a[0] * y + z2;
            z2 = b[2] * x - a[1] * y;
            y
        })
    }
    fn coefficients(frequency: f64, q: f64) -> (f64, f64, f64, [f64; 2]) {
        let k = (std::f64::consts::PI * frequency / PCM_RATE as f64).tan();
        let damping = k / q;
        let scale = 1.0 + damping + k * k;
        (
            k,
            damping,
            scale,
            [2.0 * (k * k - 1.0) / scale, (1.0 - damping + k * k) / scale],
        )
    }
    let (k, damping, scale, a) = coefficients(1681.97445, 0.70717524);
    let shelf = 10_f64.powf(3.99984 / 20.0);
    let middle = shelf.powf(0.49966677);
    let shelf_audio = filter(
        samples.iter().map(|&sample| f64::from(sample)),
        [
            (shelf + middle * damping + k * k) / scale,
            2.0 * (k * k - shelf) / scale,
            (shelf - middle * damping + k * k) / scale,
        ],
        a,
    );
    let (_, _, _, a) = coefficients(38.13547, 0.50032704);
    let level = filter(shelf_audio, [1.0, -2.0, 1.0], a)
        .map(|sample| sample * sample)
        .sum::<f64>()
        / samples.len() as f64;
    let lufs = -0.691 + 10.0 * level.log10();
    10_f64.powf((-21.5 - lufs).min(12.0) / 20.0) as f32
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gain_adjusts_smoothly_after_a_quiet_opening() {
        let tone = |amplitude: f32, count: usize| {
            (0..count)
                .map(|i| {
                    amplitude
                        * (2.0 * std::f32::consts::PI * 440.0 * i as f32 / PCM_RATE as f32).sin()
                })
                .collect::<Vec<_>>()
        };
        let mut playback = Playback::default();
        let mut output = Vec::new();
        let mut collect = |pcm: Vec<u8>| {
            output.extend(pcm);
            true
        };
        assert!(playback.push(tone(0.01, PCM_RATE as usize / 5), &mut collect));
        let initial_gain = playback.gain.unwrap();
        assert!(playback.push(tone(0.25, PCM_RATE as usize * 2), &mut collect));
        assert!(playback.gain.unwrap() < initial_gain);
        assert!(playback.target_gain < initial_gain);
    }
}
