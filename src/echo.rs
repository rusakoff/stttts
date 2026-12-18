use std::sync::{Arc, Mutex};

use sonora::config::EchoCanceller;
use sonora::{AudioProcessing, Config, StreamConfig};

use crate::microphone::WAV_RATE;

const RATE: usize = WAV_RATE as usize;
const BLOCK: usize = RATE / 100;
const HISTORY: usize = RATE * 2;
const REFERENCE_WAIT: usize = BLOCK * 8;
const QUIET_RESET: usize = BLOCK * 25;
const STARTUP_GUARD: usize = BLOCK * 12;

type Samples = [i16; BLOCK];
pub type Tap = Arc<Mutex<Timeline>>;

/// A bounded ring indexed by the common CoreAudio host clock at 16 kHz.
pub struct Timeline {
    slots: Vec<(usize, i16)>,
    first: Option<usize>,
    end: usize,
}

impl Timeline {
    fn new() -> Self {
        Self {
            slots: vec![(usize::MAX, 0); HISTORY],
            first: None,
            end: 0,
        }
    }

    pub fn push(&mut self, time: f64, input: &[f32], stride: usize, rate: f64) {
        if stride == 0 || !time.is_finite() || time < 0.0 || !rate.is_finite() || rate <= 0.0 {
            return;
        }
        let frames = input.len() / stride;
        if frames == 0 {
            return;
        }
        let start = time * RATE as f64;
        let scale = rate / RATE as f64;
        let first = start.ceil() as usize;
        let end = (start + frames as f64 / scale).ceil() as usize;
        self.first.get_or_insert(first);
        for sample in first..end {
            let position = (sample as f64 - start) * scale;
            let index = (position as usize).min(frames - 1);
            let next = (index + 1).min(frames - 1);
            let a = input[index * stride];
            let b = input[next * stride];
            let value = a + (b - a) * (position.fract() as f32);
            self.slots[sample % HISTORY] = (sample, (value.clamp(-1.0, 1.0) * 32767.0) as i16);
        }
        self.end = self.end.max(end);
    }

    fn block(&self, start: usize) -> (Samples, usize) {
        let mut present = 0;
        let samples = std::array::from_fn(|i| {
            let at = start + i;
            let (index, sample) = self.slots[at % HISTORY];
            if index == at {
                present += 1;
                sample
            } else {
                0
            }
        });
        (samples, present)
    }
}

pub struct SoftwareEcho {
    pub mic: Tap,
    pub render: Tap,
    next: Option<usize>,
    dsp: AudioProcessing,
    quiet: usize,
    guard: usize,
}

impl SoftwareEcho {
    pub fn new() -> Self {
        let stream = StreamConfig::new(WAV_RATE, 1);
        Self {
            mic: Arc::new(Mutex::new(Timeline::new())),
            render: Arc::new(Mutex::new(Timeline::new())),
            next: None,
            dsp: AudioProcessing::builder()
                .config(Config {
                    echo_canceller: Some(EchoCanceller::default()),
                    ..Config::default()
                })
                .capture_config(stream)
                .render_config(stream)
                .build(),
            quiet: QUIET_RESET,
            guard: 0,
        }
    }

    pub fn drain(&mut self, output: &mut Vec<i16>, playing: bool) -> Result<(), String> {
        loop {
            let (start, end, near, near_count) = {
                let mic = self.mic.lock().map_err(|error| error.to_string())?;
                let Some(first) = mic.first else {
                    return Ok(());
                };
                let start = self.next.unwrap_or(first / BLOCK * BLOCK);
                let oldest = mic.end.saturating_sub(HISTORY / 2).div_ceil(BLOCK) * BLOCK;
                let start = start.max(oldest);
                if start + BLOCK > mic.end {
                    return Ok(());
                }
                let (samples, count) = mic.block(start);
                (start, mic.end, samples, count)
            };
            let (far, far_count) = self
                .render
                .lock()
                .map_err(|error| error.to_string())?
                .block(start);
            let reference_ready = far_count >= BLOCK - 4;
            if playing && !reference_ready && end - start < REFERENCE_WAIT {
                // Render and capture taps may deliver the same interval on different callbacks.
                return Ok(());
            }
            self.next = Some(start + BLOCK);
            let clean = self.cancel(&near, &far)?;
            if near_count == 0 || (playing && !reference_ready) {
                output.extend([0; BLOCK]);
            } else {
                output.extend(clean);
            }
        }
    }

    fn cancel(&mut self, near: &Samples, far: &Samples) -> Result<Samples, String> {
        let mut unused = [0; BLOCK];
        let mut clean = [0; BLOCK];
        self.dsp
            .process_render_i16(far, &mut unused)
            .and_then(|_| self.dsp.process_capture_i16(near, &mut clean))
            .map_err(|error| format!("Программное эхоподавление: {error}"))?;

        if far.iter().any(|sample| sample.unsigned_abs() > 64) {
            if self.quiet >= QUIET_RESET {
                // Avoid treating the first playback frames as speech while AEC3 acquires the path.
                self.guard = STARTUP_GUARD;
            }
            self.quiet = 0;
        } else {
            self.quiet = (self.quiet + BLOCK).min(QUIET_RESET);
        }
        if self.guard > 0 {
            self.guard -= BLOCK;
            clean.fill(0);
        }
        Ok(clean)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn aligns_render_and_capture_by_host_time_even_at_different_rates() {
        let mut echo = SoftwareEcho::new();
        let mut output = Vec::new();
        echo.mic.lock().unwrap().push(1.0, &[0.0; 480], 1, 48_000.0);
        echo.drain(&mut output, true).unwrap();
        assert!(output.is_empty());

        // The stereo output tap may arrive after the mono microphone tap.
        echo.render
            .lock()
            .unwrap()
            .push(1.0, &[0.0; 960], 2, 48_000.0);
        echo.drain(&mut output, true).unwrap();
        assert_eq!(output, [0; BLOCK]);
    }

    #[test]
    fn rejects_delayed_echo_but_keeps_an_independent_signal() {
        let mut echo = SoftwareEcho::new();
        let mut seed = 1_u32;
        let render: Vec<i16> = (0..RATE * 5)
            .map(|_| {
                seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                ((seed >> 16) as i16) / 3
            })
            .collect();
        let delay = RATE / 25;
        let mut echo_power = 0.0;
        let mut residual_power = 0.0;
        let mut wanted_power = 0.0;
        let mut in_phase = 0.0;
        let mut quadrature = 0.0;

        for start in (0..render.len()).step_by(BLOCK) {
            let far = render[start..start + BLOCK].try_into().unwrap();
            let reflected: Samples = std::array::from_fn(|i| {
                (start + i)
                    .checked_sub(delay)
                    .map_or(0, |at| render[at] / 2)
            });
            let user: Samples = std::array::from_fn(|i| {
                if start >= 4 * RATE {
                    let t = (start + i) as f32 / RATE as f32;
                    (3200.0 * (t * 680.0 * std::f32::consts::TAU).sin()) as i16
                } else {
                    0
                }
            });
            let near = std::array::from_fn(|i| reflected[i] + user[i]);
            let clean = echo.cancel(&near, &far).unwrap();
            if (3 * RATE..4 * RATE).contains(&start) {
                for (raw, filtered) in reflected.iter().zip(clean) {
                    echo_power += f64::from(*raw).powi(2);
                    residual_power += f64::from(filtered).powi(2);
                }
            }
            if start >= 4 * RATE + 4 * BLOCK {
                for (i, (raw, filtered)) in user.iter().zip(clean).enumerate() {
                    wanted_power += f64::from(*raw).powi(2);
                    let phase = (start + i) as f64 / RATE as f64 * 680.0 * std::f64::consts::TAU;
                    in_phase += f64::from(*raw) * f64::from(filtered);
                    quadrature += 3200.0 * phase.cos() * f64::from(filtered);
                }
            }
        }
        assert!(
            residual_power < echo_power * 0.1,
            "residual ratio: {}",
            residual_power / echo_power
        );
        // AEC3 latency can alter the phase of a tone. The result should
        // retain a substantial correlated component even with overlapping echo.
        let amplitude = in_phase.hypot(quadrature) / wanted_power;
        assert!(amplitude > 0.2, "user amplitude ratio: {amplitude}");
    }
}
