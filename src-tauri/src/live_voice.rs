use std::collections::VecDeque;

use crate::microphone::WAV_RATE;

pub const FRAME: usize = 256;
const PREROLL: usize = 16;
const ONSET: usize = 6;
const SILENCE: usize = 52;
const TAIL: usize = 10;
const MAX_FRAMES: usize = 28 * WAV_RATE as usize / FRAME;

pub enum TurnEvent {
    Start,
    End(Vec<i16>),
}

#[derive(Default)]
pub struct TurnDetector {
    leading: VecDeque<[i16; FRAME]>,
    current: Vec<i16>,
    voiced: usize,
    quiet: usize,
}

impl TurnDetector {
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
            return Some(TurnEvent::Start);
        }

        self.current.extend(frame);
        self.quiet = if score >= 0.44 { 0 } else { self.quiet + 1 };
        if self.quiet >= SILENCE || self.current.len() >= MAX_FRAMES * FRAME {
            let trim = self.quiet.saturating_sub(TAIL) * FRAME;
            self.current.truncate(self.current.len() - trim);
            self.quiet = 0;
            self.voiced = 0;
            return Some(TurnEvent::End(std::mem::take(&mut self.current)));
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn short_noise_and_internal_pause_do_not_end_a_turn() {
        let mut detector = TurnDetector::default();
        for _ in 0..ONSET - 1 {
            assert!(detector.push([100; FRAME], 0.9).is_none());
        }
        assert!(detector.push([0; FRAME], 0.1).is_none());
        for _ in 0..ONSET - 1 {
            assert!(detector.push([100; FRAME], 0.9).is_none());
        }
        assert!(matches!(
            detector.push([100; FRAME], 0.9),
            Some(TurnEvent::Start)
        ));
        for _ in 0..SILENCE - 1 {
            assert!(detector.push([0; FRAME], 0.2).is_none());
        }
        assert!(detector.push([100; FRAME], 0.52).is_none());
        for _ in 0..SILENCE - 1 {
            assert!(detector.push([0; FRAME], 0.2).is_none());
        }
        let Some(TurnEvent::End(samples)) = detector.push([0; FRAME], 0.2) else {
            panic!("expected the trailing pause to end the turn");
        };
        assert_eq!(samples.len(), (ONSET * 2 + SILENCE + TAIL) * FRAME);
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
