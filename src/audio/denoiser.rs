//! Noise suppressors behind one interface.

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
    /// Loads the model, which takes about half a second.
    pub fn new() -> Result<Self> {
        Self::with_params(&RuntimeParams::default_with_ch(1))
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
