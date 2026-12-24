//! Noise suppressors behind one interface.

use std::collections::VecDeque;

use anyhow::Result;
use df::tract::{DfParams, DfTract, RuntimeParams};
use ndarray::{ArrayView2, ArrayViewMut2};
use nnnoiseless::DenoiseState;

use super::framer::{FRAME_SIZE, Frame};

/// Not `Send`, because DeepFilterNet cannot move between threads: create it on the
/// thread that will use it.
pub trait Denoiser {
    /// How many samples the output lags behind the input.
    fn latency(&self) -> usize;

    fn process(&mut self, input: &Frame, output: &mut Frame) -> Result<()>;
}

/// Changes nothing. Shows what the sound is like without noise suppression.
pub struct Passthrough;

impl Denoiser for Passthrough {
    fn latency(&self) -> usize {
        0
    }

    fn process(&mut self, input: &Frame, output: &mut Frame) -> Result<()> {
        *output = *input;
        Ok(())
    }
}

/// RNNoise: a small and fast model.
pub struct Rnnoise {
    state: Box<DenoiseState<'static>>,
}

impl Rnnoise {
    /// It wants samples in the range of 16-bit integers, not between -1 and 1.
    const SCALE: f32 = 32_768.0;

    pub fn new() -> Self {
        Self {
            state: DenoiseState::new(),
        }
    }
}

impl Default for Rnnoise {
    fn default() -> Self {
        Self::new()
    }
}

impl Denoiser for Rnnoise {
    /// It joins windows of two frames, so the output is one frame late.
    fn latency(&self) -> usize {
        FRAME_SIZE
    }

    fn process(&mut self, input: &Frame, output: &mut Frame) -> Result<()> {
        let scaled = input.map(|sample| sample * Self::SCALE);
        self.state.process_frame(output, &scaled);
        for sample in output {
            *sample /= Self::SCALE;
        }
        Ok(())
    }
}

/// DeepFilterNet3 with the model built into the program.
pub struct DeepFilter {
    model: DfTract,
}

impl DeepFilter {
    /// The model guesses how far the voice is above the noise, in dB. Below the first
    /// limit it mutes everything, above the other two it changes less or nothing. The
    /// guess is always between -15 and 35, so with these limits it never skips work.
    /// The defaults of the library (-10, 30, 20) are faster in pauses, but mute speech
    /// together with loud clicks. The limits are from the authors' own programs, see
    /// ADR-0002.
    const THRESHOLDS_DB: [f32; 3] = [-15.0, 35.0, 35.0];

    /// Loads the model, which takes about half a second.
    pub fn new() -> Result<Self> {
        let [mute, clean, almost_clean] = Self::THRESHOLDS_DB;
        let params = RuntimeParams::default_with_ch(1).with_thresholds(mute, clean, almost_clean);
        Self::with_params(&params)
    }

    pub fn with_params(params: &RuntimeParams) -> Result<Self> {
        let model = DfTract::new(DfParams::default(), params)?;
        Ok(Self { model })
    }
}

impl Denoiser for DeepFilter {
    /// Joining windows costs a part of a frame, looking ahead costs whole frames.
    fn latency(&self) -> usize {
        let model = &self.model;
        model.fft_size - model.hop_size + model.lookahead * model.hop_size
    }

    fn process(&mut self, input: &Frame, output: &mut Frame) -> Result<()> {
        let noisy = ArrayView2::from_shape((1, FRAME_SIZE), input)?;
        let enhanced = ArrayViewMut2::from_shape((1, FRAME_SIZE), output)?;
        self.model.process(noisy, enhanced)?;
        Ok(())
    }
}

/// Limits how much of the noise a denoiser may remove, from 0 (nothing) to 100 (all).
///
/// Mixes some of the original sound back in, the same way for every denoiser. The
/// original is delayed by the latency of the denoiser, otherwise every sound would be
/// heard twice. That is also why strength 0 is late, and DeepFilterNet's own
/// `set_atten_lim` is not used: with 0 it returns the sound without any delay.
pub struct WithStrength {
    inner: Box<dyn Denoiser>,
    dry_share: f32,
    /// The original sound that is waiting for its denoised version.
    dry: VecDeque<f32>,
}

impl WithStrength {
    pub fn new(inner: Box<dyn Denoiser>, strength: u8) -> Self {
        Self {
            dry_share: dry_share(strength),
            dry: vec![0.0; inner.latency()].into(),
            inner,
        }
    }
}

impl Denoiser for WithStrength {
    fn latency(&self) -> usize {
        self.inner.latency()
    }

    fn process(&mut self, input: &Frame, output: &mut Frame) -> Result<()> {
        self.inner.process(input, output)?;
        self.dry.extend(input);
        for (sample, dry) in output.iter_mut().zip(self.dry.drain(..FRAME_SIZE)) {
            *sample = dry * self.dry_share + *sample * (1.0 - self.dry_share);
        }
        Ok(())
    }
}

/// How much of the original sound to keep. Every step of strength lets the noise drop
/// by 0.4 dB more, and 100 has no limit.
fn dry_share(strength: u8) -> f32 {
    if strength >= 100 {
        return 0.0;
    }
    10f32.powf(-0.4 * f32::from(strength) / 20.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dry_share_follows_the_scale() {
        // 0.4 dB per step: 50 lets the noise drop by 20 dB, 100 has no limit.
        for (strength, share) in [(0, 1.0), (25, 0.316_228), (50, 0.1), (100, 0.0), (255, 0.0)] {
            let actual = dry_share(strength);
            assert!((actual - share).abs() < 1e-6, "{strength}: {actual}");
        }
    }
}
