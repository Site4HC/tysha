//! Cuts a stream of samples into frames of the size the noise suppressors need.

use std::collections::VecDeque;

/// 10 ms of mono sound at 48 kHz.
pub const FRAME_SIZE: usize = 480;
pub type Frame = [f32; FRAME_SIZE];

/// Takes chunks of any size and gives back full frames, in order.
#[derive(Default)]
pub struct Framer {
    pending: VecDeque<f32>,
}

impl Framer {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn push(&mut self, samples: &[f32]) {
        self.pending.extend(samples);
    }

    /// The next full frame, or `None` until enough samples have been pushed.
    pub fn next_frame(&mut self) -> Option<Frame> {
        if self.pending.len() < FRAME_SIZE {
            return None;
        }
        self.take_padded()
    }

    /// The samples that did not fill a frame, padded with silence.
    /// Call it after `next_frame` has returned `None`.
    pub fn flush(&mut self) -> Option<Frame> {
        self.take_padded()
    }

    fn take_padded(&mut self) -> Option<Frame> {
        if self.pending.is_empty() {
            return None;
        }
        let mut frame = [0.0; FRAME_SIZE];
        let available = self.pending.len().min(FRAME_SIZE);
        for (slot, sample) in frame.iter_mut().zip(self.pending.drain(..available)) {
            *slot = sample;
        }
        Some(frame)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const INPUT_LEN: usize = 10_000;

    /// 0, 1, 2, ...: a lost or repeated sample is visible at once.
    fn counting_samples(len: usize) -> Vec<f32> {
        (0..len).map(|i| i as f32).collect()
    }

    fn assert_keeps_every_sample(mut next_chunk_size: impl FnMut() -> usize) {
        let input = counting_samples(INPUT_LEN);
        let mut framer = Framer::new();
        let mut frames = Vec::new();
        let mut rest = &input[..];
        while !rest.is_empty() {
            let (chunk, tail) = rest.split_at(next_chunk_size().min(rest.len()));
            framer.push(chunk);
            frames.extend(std::iter::from_fn(|| framer.next_frame()));
            rest = tail;
        }

        assert_eq!(frames.len(), 20);
        assert_eq!(frames.concat(), input[..9_600]);
        let tail = framer.flush().unwrap();
        assert_eq!(tail[..400], input[9_600..]);
        assert!(tail[400..].iter().all(|&s| s == 0.0));
    }

    #[test]
    fn chunks_of_any_size_keep_every_sample() {
        for size in [1, 7, 479, 480, 481, 1000, INPUT_LEN] {
            assert_keeps_every_sample(|| size);
        }
    }

    #[test]
    fn chunks_of_changing_size_keep_every_sample() {
        for seed in 1..=100u32 {
            // xorshift32, sizes from 0 to 2000
            let mut state = seed;
            assert_keeps_every_sample(|| {
                state ^= state << 13;
                state ^= state >> 17;
                state ^= state << 5;
                state as usize % 2001
            });
        }
    }

    #[test]
    fn flush_without_leftover_returns_none() {
        let mut framer = Framer::new();
        assert_eq!(framer.flush(), None);

        framer.push(&counting_samples(960));
        assert!(framer.next_frame().is_some());
        assert!(framer.next_frame().is_some());
        assert_eq!(framer.next_frame(), None);
        assert_eq!(framer.flush(), None);

        framer.push(&[1.0]);
        assert!(framer.flush().is_some());
        assert_eq!(framer.flush(), None);
    }
}
