use std::collections::VecDeque;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use crate::microphone::WAV_RATE;
use std::io::Write;

pub const FRAME: usize = 256;
const PREROLL: usize = 24;
const ONSET: usize = 6;
const SHORT_TURN: usize = 75;
const SHORT_SILENCE: usize = 32;
const LONG_SILENCE: usize = 46;
const TAIL: usize = 10;
const PREVIEW_SILENCE: usize = 11; // 176 ms, just beyond the retained tail
#[cfg(target_os = "macos")]
const INTERRUPT_FIRST: usize = 32; // About 0.5 s, including the onset.
#[cfg(target_os = "macos")]
const INTERRUPT_INTERVAL: usize = 30;
#[cfg(target_os = "macos")]
const INTERRUPT_WINDOW: usize = 125;
const QUICK_SHORT: usize = 20; // 320 ms
const QUICK_QUESTION: usize = 22; // 352 ms
const QUICK_LONG: usize = 27; // 432 ms
const MAX_FRAMES: usize = 28 * WAV_RATE as usize / FRAME;

pub fn speech_level(frame: &[i16; FRAME]) -> f32 {
    let power = frame
        .iter()
        .map(|&sample| f32::from(sample).powi(2))
        .sum::<f32>();
    let rms = (power / FRAME as f32).sqrt() / 32768.0;
    ((rms - 0.006) * 7.0).clamp(0.0, 1.0).sqrt()
}

/// A neural speech gate complements Earshot's frame scores. The model runs on
/// the capture worker and its state is reset whenever audio capture is reset.
pub struct SpeechVad {
    earshot: earshot::Detector,
    silero: sherpa_onnx::VoiceActivityDetector,
    _model_file: tempfile::NamedTempFile,
}

impl SpeechVad {
    pub fn new() -> Result<Self, String> {
        let mut model = tempfile::NamedTempFile::new().map_err(|e| e.to_string())?;
        model
            .write_all(include_bytes!("../assets/silero-vad.onnx"))
            .map_err(|e| e.to_string())?;
        let config = sherpa_onnx::VadModelConfig {
            silero_vad: sherpa_onnx::SileroVadModelConfig {
                model: Some(model.path().to_string_lossy().into_owned()),
                threshold: 0.5,
                min_silence_duration: 0.1,
                min_speech_duration: 0.064,
                window_size: 512,
                max_speech_duration: 30.0,
            },
            sample_rate: WAV_RATE as i32,
            num_threads: 1,
            provider: Some("cpu".into()),
            ..Default::default()
        };
        let silero = sherpa_onnx::VoiceActivityDetector::create(&config, 32.0)
            .ok_or("Не удалось запустить Silero VAD.")?;
        Ok(Self {
            earshot: earshot::Detector::default(),
            silero,
            _model_file: model,
        })
    }

    pub fn reset(&mut self) {
        self.earshot = earshot::Detector::default();
        self.silero.reset();
    }

    #[cfg(target_os = "macos")]
    pub fn detected(&self) -> bool {
        self.silero.detected()
    }

    pub fn predict(&mut self, frame: &[i16; FRAME]) -> f32 {
        let audio: Vec<f32> = frame.iter().map(|&s| s as f32 / 32768.0).collect();
        self.silero.accept_waveform(&audio);
        while !self.silero.is_empty() {
            self.silero.pop();
        }
        let score = self.earshot.predict_i16(frame);
        if self.silero.detected() { score } else { 0.0 }
    }
}

/// A recognition result can shorten only the pause that produced it.
/// The audio thread never waits for the recognizer.
#[derive(Clone)]
pub struct PauseHint(Arc<AtomicUsize>);

impl PauseHint {
    pub(crate) fn new() -> Self {
        Self(Arc::new(AtomicUsize::new(LONG_SILENCE)))
    }

    pub fn ready(&self) -> bool {
        matches!(
            self.0.load(Ordering::Acquire),
            QUICK_SHORT | QUICK_QUESTION | QUICK_LONG
        )
    }

    pub fn same_pause(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }

    pub fn recognized(&self, text: &str) {
        let text = text.trim();
        if text.ends_with([',', ':', ';', '—', '-', '…']) || text.ends_with("...") {
            return;
        }
        let mut words = text
            .split(|c: char| !c.is_alphabetic() && !c.is_numeric())
            .filter(|word| !word.is_empty());
        let Some(first) = words.next() else { return };
        let last = words.next_back();
        // Punctuation alone is unreliable on partial audio (e.g. "А если?").
        const UNFINISHED: &str = "и но а или что чтобы если потому когда который которая которые \
            как ну в во на из за с со к по для про не бы например значит это слушай";
        const QUESTIONS: &str =
            "как что кто где куда когда почему зачем сколько какой какая какие можно";
        let ending = last.unwrap_or(first).to_lowercase();
        if UNFINISHED.split_whitespace().any(|w| w == ending) {
            return;
        }
        let start = first.to_lowercase();
        let frames = if last.is_none() {
            QUICK_SHORT
        } else if text.ends_with('?') || QUESTIONS.split_whitespace().any(|w| w == start) {
            QUICK_QUESTION
        } else {
            QUICK_LONG
        };
        // Zero marks a resumed utterance. A late recognition cannot revive it.
        let _ = self
            .0
            .compare_exchange(LONG_SILENCE, frames, Ordering::Release, Ordering::Relaxed);
    }
}

pub enum TurnEvent {
    Start,
    Resumed,
    End(Vec<i16>),
}

#[derive(Default)]
pub struct TurnDetector {
    leading: VecDeque<[i16; FRAME]>,
    current: Vec<i16>,
    voiced: usize,
    quiet: usize,
    longest_pause: usize,
    hint: Option<PauseHint>,
    #[cfg(target_os = "macos")]
    interrupt_at: usize,
}

impl TurnDetector {
    #[cfg(test)]
    pub fn has_speech(&self) -> bool {
        !self.current.is_empty() || self.voiced > 0
    }

    /// Start local recognition during the pause. The captured turn stays
    /// open, and subsequent speech will change the final waveform.
    pub fn preview(&mut self) -> Option<(&[i16], PauseHint)> {
        if self.quiet != PREVIEW_SILENCE || self.hint.is_some() {
            return None;
        }
        let hint = PauseHint::new();
        self.hint = Some(hint.clone());
        let end = self.current.len() - (PREVIEW_SILENCE - TAIL) * FRAME;
        Some((&self.current[..end], hint))
    }

    #[cfg(target_os = "macos")]
    pub fn in_turn(&self) -> bool {
        !self.current.is_empty()
    }

    /// Sample an ongoing turn without ending it or shortening its next pause.
    #[cfg(target_os = "macos")]
    pub fn interrupt_preview(&mut self) -> Option<&[i16]> {
        if self.current.is_empty() || self.quiet > 0 || self.current.len() < self.interrupt_at {
            return None;
        }
        let end = self.current.len();
        self.interrupt_at = end + INTERRUPT_INTERVAL * FRAME;
        Some(&self.current[end.saturating_sub(INTERRUPT_WINDOW * FRAME)..])
    }

    fn silence_limit(&self, duration: usize) -> usize {
        let short = duration <= SHORT_TURN;
        let normal = if short { SHORT_SILENCE } else { LONG_SILENCE };
        let Some(hint) = &self.hint else {
            return normal;
        };
        let suggested = hint.0.load(Ordering::Relaxed);
        // Keep 50% headroom over the longest pause within this utterance.
        suggested.max(self.longest_pause * 3 / 2).min(normal)
    }

    #[cfg(target_os = "macos")]
    pub fn finish_interrupted(&mut self) -> Option<Vec<i16>> {
        let previous = std::mem::take(self);
        if previous.current.is_empty() {
            return None;
        }
        let mut samples = previous.current;
        let trim = previous.quiet.saturating_sub(TAIL) * FRAME;
        samples.truncate(samples.len() - trim);
        samples.resize(samples.len().max(WAV_RATE as usize / 10), 0);
        Some(samples)
    }

    pub fn push(&mut self, frame: [i16; FRAME], score: f32) -> Option<TurnEvent> {
        if self.current.is_empty() {
            if self.leading.len() == PREROLL {
                self.leading.pop_front();
            }
            self.leading.push_back(frame);
            self.voiced = if score >= 0.6 { self.voiced + 1 } else { 0 };
            if self.voiced < ONSET {
                return None;
            }
            self.current.extend(self.leading.drain(..).flatten());
            #[cfg(target_os = "macos")]
            {
                self.interrupt_at = self.current.len() + (INTERRUPT_FIRST - ONSET) * FRAME;
            }
            return Some(TurnEvent::Start);
        }

        self.current.extend(frame);
        let mut event = None;
        if score >= 0.44 {
            self.longest_pause = self.longest_pause.max(self.quiet);
            if let Some(hint) = self.hint.take() {
                hint.0.store(0, Ordering::Release);
                event = Some(TurnEvent::Resumed);
            }
            self.quiet = 0;
        } else {
            self.quiet += 1;
        }
        let duration = self.current.len() / FRAME - self.quiet;
        if self.quiet >= self.silence_limit(duration) || self.current.len() >= MAX_FRAMES * FRAME {
            self.hint = None;
            self.longest_pause = 0;
            let trim = self.quiet.saturating_sub(TAIL) * FRAME;
            self.current.truncate(self.current.len() - trim);
            self.quiet = 0;
            self.voiced = 0;
            return Some(TurnEvent::End(std::mem::take(&mut self.current)));
        }
        event
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn neural_vad_rejects_silence_and_can_reset() {
        let mut vad = SpeechVad::new().expect("load bundled VAD");
        for _ in 0..100 {
            assert_eq!(vad.predict(&[0; FRAME]), 0.0);
        }
        vad.reset();
        assert_eq!(vad.predict(&[0; FRAME]), 0.0);
    }

    #[test]
    #[ignore = "requires EFIR_TEST_VAD_WAV: 16 kHz mono PCM speech fixture"]
    fn neural_vad_detects_speech_fixture() {
        let path = std::env::var("EFIR_TEST_VAD_WAV").unwrap();
        let mut reader = hound::WavReader::open(path).unwrap();
        assert_eq!(reader.spec().sample_rate, WAV_RATE);
        assert_eq!(reader.spec().channels, 1);
        let samples: Vec<i16> = reader.samples::<i16>().map(Result::unwrap).collect();
        let mut vad = SpeechVad::new().unwrap();
        let mut detector = TurnDetector::default();
        let started = samples.chunks_exact(FRAME).any(|frame| {
            let frame: [i16; FRAME] = frame.try_into().unwrap();
            matches!(
                detector.push(frame, vad.predict(&frame)),
                Some(TurnEvent::Start)
            )
        });
        assert!(started, "speech fixture was not detected");
    }

    #[test]
    fn short_noise_and_internal_pause_do_not_end_a_turn() {
        let mut detector = TurnDetector::default();
        for _ in 0..ONSET - 1 {
            assert!(detector.push([100; FRAME], 0.9).is_none());
        }
        assert!(detector.has_speech());
        assert!(detector.push([0; FRAME], 0.1).is_none());
        assert!(!detector.has_speech());
        for _ in 0..ONSET - 1 {
            assert!(detector.push([100; FRAME], 0.9).is_none());
        }
        assert!(matches!(
            detector.push([100; FRAME], 0.9),
            Some(TurnEvent::Start)
        ));
        for _ in 0..SHORT_SILENCE - 1 {
            assert!(detector.push([0; FRAME], 0.2).is_none());
        }
        assert!(detector.push([100; FRAME], 0.52).is_none());
        for _ in 0..SHORT_SILENCE - 1 {
            assert!(detector.push([0; FRAME], 0.2).is_none());
        }
        let Some(TurnEvent::End(samples)) = detector.push([0; FRAME], 0.2) else {
            panic!("expected the trailing pause to end the turn");
        };
        assert_eq!(samples.len(), (ONSET * 2 + SHORT_SILENCE + TAIL) * FRAME);
        assert!(!detector.has_speech());
    }

    #[test]
    fn releases_a_turn_after_512_ms_and_detects_a_continuation() {
        let mut detector = TurnDetector::default();
        for _ in 0..ONSET {
            detector.push([100; FRAME], 0.9);
        }
        let frame_ms = FRAME * 1000 / WAV_RATE as usize;
        for _ in 0..(512 / frame_ms) - 1 {
            assert!(detector.push([0; FRAME], 0.1).is_none());
        }
        assert!(matches!(
            detector.push([0; FRAME], 0.1),
            Some(TurnEvent::End(_))
        ));
        for _ in 0..ONSET - 1 {
            assert!(detector.push([100; FRAME], 0.9).is_none());
            assert!(detector.has_speech());
        }
        assert!(matches!(
            detector.push([100; FRAME], 0.9),
            Some(TurnEvent::Start)
        ));
    }

    #[test]
    fn allows_a_736_ms_pause_after_a_longer_turn() {
        let mut detector = TurnDetector::default();
        for _ in 0..SHORT_TURN + 1 {
            detector.push([100; FRAME], 0.9);
        }
        let frame_ms = FRAME * 1000 / WAV_RATE as usize;
        for _ in 0..(736 / frame_ms) - 1 {
            assert!(detector.push([0; FRAME], 0.1).is_none());
        }
        assert!(matches!(
            detector.push([0; FRAME], 0.1),
            Some(TurnEvent::End(_))
        ));
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn an_interrupted_capture_returns_the_pending_turn_once() {
        let mut detector = TurnDetector::default();
        for _ in 0..ONSET {
            detector.push([100; FRAME], 0.9);
        }
        let samples = detector.finish_interrupted().unwrap();
        assert!(samples.len() >= WAV_RATE as usize / 10);
        assert!(!detector.has_speech());
        assert!(detector.finish_interrupted().is_none());
    }

    #[test]
    #[cfg(target_os = "macos")]
    fn interruption_can_be_recognized_before_the_first_pause() {
        let mut detector = start_speaking(INTERRUPT_FIRST - 1);
        assert!(detector.interrupt_preview().is_none());
        assert!(detector.push([100; FRAME], 0.9).is_none());
        assert_eq!(
            detector.interrupt_preview().unwrap().len(),
            INTERRUPT_FIRST * FRAME
        );
        assert!(detector.preview().is_none());

        for _ in 1..INTERRUPT_INTERVAL {
            detector.push([100; FRAME], 0.9);
            assert!(detector.interrupt_preview().is_none());
        }
        detector.push([100; FRAME], 0.9);
        let sample = detector.interrupt_preview().unwrap().len();
        for _ in 0..LONG_SILENCE {
            if let Some(TurnEvent::End(samples)) = detector.push([0; FRAME], 0.1) {
                assert!(samples.len() > sample);
                return;
            }
        }
        panic!("the full utterance should still be delivered after previewing");
    }

    #[test]
    fn preview_matches_only_a_completed_pause() {
        for continued in [false, true] {
            let mut detector = TurnDetector::default();
            for _ in 0..ONSET {
                detector.push([100; FRAME], 0.9);
            }
            for _ in 0..PREVIEW_SILENCE {
                assert!(detector.push([0; FRAME], 0.1).is_none());
            }
            let preview = detector.preview().unwrap().0.to_vec();
            if continued {
                detector.push([200; FRAME], 0.9);
                assert!(detector.preview().is_none());
            }
            let mut latest = preview.clone();
            for _ in 0..SHORT_SILENCE {
                if let Some(TurnEvent::End(samples)) = detector.push([0; FRAME], 0.1) {
                    assert_eq!(samples == preview, !continued);
                    assert_eq!(samples, latest);
                    break;
                }
                if let Some((samples, _)) = detector.preview() {
                    latest = samples.to_vec();
                }
            }
            assert!(!detector.has_speech());
        }
    }

    fn start_speaking(frames: usize) -> TurnDetector {
        let mut detector = TurnDetector::default();
        for _ in 0..frames {
            detector.push([100; FRAME], 0.9);
        }
        detector
    }

    fn pause(detector: &mut TurnDetector, text: &str, frames: usize) -> Option<usize> {
        for frame in 1..=frames {
            if let Some(TurnEvent::End(_)) = detector.push([0; FRAME], 0.1) {
                return Some(frame);
            }
            if let Some((_, hint)) = detector.preview() {
                hint.recognized(text);
            }
        }
        None
    }

    #[test]
    fn fast_timing_requires_a_complete_preview() {
        for (text, expected) in [
            ("Сколько минут в часе", QUICK_QUESTION),
            ("Уже утро?", QUICK_QUESTION),
            ("Доброе утро", QUICK_LONG),
            ("А если?", LONG_SILENCE),
            ("Я думаю, что", LONG_SILENCE),
            ("Пожалуйста, ", LONG_SILENCE),
            ("", LONG_SILENCE),
        ] {
            let mut detector = start_speaking(SHORT_TURN + 1);
            assert_eq!(
                pause(&mut detector, text, LONG_SILENCE),
                Some(expected),
                "{text}"
            );
        }
        let mut short = start_speaking(ONSET);
        assert_eq!(
            pause(&mut short, "Привет", SHORT_SILENCE),
            Some(QUICK_SHORT)
        );
    }

    #[test]
    fn measured_pauses_allow_a_slow_speaker_to_continue() {
        let mut detector = start_speaking(60);
        // 416 and 592 ms pauses from a three-sentence voice sample.
        assert_eq!(pause(&mut detector, "Доброе утро", 26), None);
        for _ in 0..80 {
            detector.push([100; FRAME], 0.9);
        }
        assert_eq!(pause(&mut detector, "Слышишь, как поют птицы?", 37), None);
        detector.push([100; FRAME], 0.9);
        assert_eq!(
            pause(&mut detector, "Пойдём гулять", LONG_SILENCE),
            Some(LONG_SILENCE)
        );
        assert_eq!(detector.longest_pause, 0);
    }

    #[test]
    fn late_preview_cannot_end_a_different_pause() {
        let mut detector = start_speaking(SHORT_TURN + 1);
        for _ in 0..PREVIEW_SILENCE {
            detector.push([0; FRAME], 0.1);
        }
        let (_, stale) = detector.preview().unwrap();
        assert!(matches!(
            detector.push([100; FRAME], 0.9),
            Some(TurnEvent::Resumed)
        ));
        for _ in 0..PREVIEW_SILENCE {
            detector.push([0; FRAME], 0.1);
        }
        let (_, current) = detector.preview().unwrap();
        current.recognized("А если");
        stale.recognized("Привет");
        assert!(!stale.ready() && !current.ready());
        assert!(!current.same_pause(&stale));
        assert_eq!(
            pause(&mut detector, "", LONG_SILENCE),
            Some(LONG_SILENCE - PREVIEW_SILENCE)
        );
    }

    #[test]
    fn bounds_long_talk_without_a_pause() {
        let mut detector = TurnDetector::default();
        let mut ends = 0;
        for _ in 0..MAX_FRAMES {
            if let Some(TurnEvent::End(samples)) = detector.push([100; FRAME], 0.9) {
                assert_eq!(samples.len(), MAX_FRAMES * FRAME);
                ends += 1;
            }
        }
        assert_eq!(ends, 1);
    }
}
