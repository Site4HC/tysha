//! Checks every noise suppressor on a real voice.

mod common;

use common::fixture;
use tysha::audio::denoiser::{DeepFilter, Denoiser, Passthrough, Rnnoise};
use tysha::audio::framer::FRAME_SIZE;

const SECOND: usize = 48_000;
/// The filters inside the models change the wave a little, so the best match may
/// be a sample or two away.
const LAG_TOLERANCE: usize = 2;

/// Output exactly as the denoiser gives it, with its delay still inside.
fn run(denoiser: &mut dyn Denoiser, input: &[f32]) -> Vec<f32> {
    let mut output = vec![0.0; input.len()];
    for (from, to) in input
        .as_chunks::<FRAME_SIZE>()
        .0
        .iter()
        .zip(output.as_chunks_mut::<FRAME_SIZE>().0)
    {
        denoiser.process(from, to).unwrap();
    }
    output
}

/// How many samples `output` is behind `input`: the shift at which they look most alike.
fn measured_lag(input: &[f32], output: &[f32]) -> usize {
    const MAX_LAG: usize = 2_400;
    let late = &output[SECOND..2 * SECOND];
    let similarity = |lag: usize| {
        let early = &input[SECOND - lag..2 * SECOND - lag];
        let dot: f32 = early.iter().zip(late).map(|(a, b)| a * b).sum();
        let energy: f32 = early.iter().map(|a| a * a).sum();
        dot / energy.sqrt()
    };
    (0..=MAX_LAG)
        .max_by(|&a, &b| similarity(a).total_cmp(&similarity(b)))
        .unwrap()
}

fn assert_real_latency(denoiser: &mut dyn Denoiser, expected: usize) {
    let voice = &fixture("voice.wav")[..3 * SECOND];
    let lag = measured_lag(voice, &run(denoiser, voice));
    println!("reported {} measured {lag}", denoiser.latency());

    assert_eq!(denoiser.latency(), expected);
    assert!(lag.abs_diff(expected) <= LAG_TOLERANCE, "measured {lag}");
}

fn rms_db(samples: &[f32]) -> f32 {
    let power = samples.iter().map(|s| s * s).sum::<f32>() / samples.len() as f32;
    10.0 * power.log10()
}

#[test]
fn passthrough_has_no_latency() {
    assert_real_latency(&mut Passthrough, 0);
}

#[test]
fn rnnoise_latency_is_real() {
    assert_real_latency(&mut Rnnoise::new(), 480);
}

#[test]
fn deep_filter_latency_is_real() {
    assert_real_latency(&mut DeepFilter::new().unwrap(), 1440);
}

/// RNNoise wants samples up to 32768. With samples up to 1 it takes everything for
/// silence and lets the noise through without any error.
#[test]
fn rnnoise_uses_the_right_scale() {
    // xorshift32, scaled to -0.1..0.1
    let mut seed = 1u32;
    let noise: Vec<f32> = std::iter::repeat_with(|| {
        seed ^= seed << 13;
        seed ^= seed >> 17;
        seed ^= seed << 5;
        (seed as f32 / u32::MAX as f32 - 0.5) * 0.2
    })
    .take(2 * SECOND)
    .collect();
    let cleaned = run(&mut Rnnoise::new(), &noise);
    let drop = rms_db(&noise[SECOND..]) - rms_db(&cleaned[SECOND..]);
    // White noise is hard for RNNoise: about 4 dB with the right scale, 0 dB with a wrong one.
    assert!(drop >= 2.0, "white noise dropped by only {drop} dB");

    let voice = fixture("voice.wav");
    let change = rms_db(&run(&mut Rnnoise::new(), &voice)) - rms_db(&voice);
    assert!(change.abs() <= 6.0, "voice changed by {change} dB");
}
