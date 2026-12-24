//! Denoises a whole recording at once, for `tysha-cli` and tests only.

use anyhow::Result;

use super::denoiser::Denoiser;
use super::framer::{FRAME_SIZE, Framer};

/// The result is as long as the input and lines up with it in time.
pub fn denoise_all(denoiser: &mut dyn Denoiser, input: &[f32]) -> Result<Vec<f32>> {
    let latency = denoiser.latency();
    let mut framer = Framer::new();
    framer.push(input);
    // Silence pushes the end of the recording out of the denoiser.
    framer.push(&vec![0.0; latency]);

    let mut output = Vec::with_capacity(input.len() + latency + FRAME_SIZE);
    let mut denoised = [0.0; FRAME_SIZE];
    while let Some(frame) = framer.next_frame().or_else(|| framer.flush()) {
        denoiser.process(&frame, &mut denoised)?;
        output.extend_from_slice(&denoised);
    }
    output.drain(..latency);
    output.truncate(input.len());
    Ok(output)
}

#[cfg(test)]
mod tests {
    use std::collections::VecDeque;

    use super::*;
    use crate::audio::denoiser::Passthrough;
    use crate::audio::framer::Frame;

    /// Only delays the sound, like a denoiser that found no noise.
    struct Delay(VecDeque<f32>);

    impl Denoiser for Delay {
        fn latency(&self) -> usize {
            1440
        }

        fn process(&mut self, input: &Frame, output: &mut Frame) -> Result<()> {
            self.0.extend(input);
            output.fill_with(|| self.0.pop_front().unwrap());
            Ok(())
        }
    }

    #[test]
    fn denoise_all_keeps_length_and_position() {
        for len in [0, 1, 479, 480, 481, 10_000] {
            let input: Vec<f32> = (1..=len).map(|i| i as f32).collect();
            let mut delay = Delay(vec![0.0; 1440].into());

            assert_eq!(denoise_all(&mut Passthrough, &input).unwrap(), input);
            assert_eq!(denoise_all(&mut delay, &input).unwrap(), input);
        }
    }
}
