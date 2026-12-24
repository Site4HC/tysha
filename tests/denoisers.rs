//! Checks every noise suppressor on a real voice.

mod common;

use common::fixture;
use tysha::audio::denoiser::{DeepFilter, Denoiser, Passthrough, Rnnoise, WithStrength};
use tysha::audio::framer::FRAME_SIZE;
use tysha::audio::offline::denoise_all;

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
        let (mut dot, mut energy) = (0.0, 0.0);
        for (a, b) in early.iter().zip(late) {
            dot += a * b;
            energy += a * a;
        }
        dot / f32::sqrt(energy)
    };
    // (similarity, lag), so that every similarity is computed only once
    let best = (0..=MAX_LAG).map(|lag| (similarity(lag), lag));
    best.max_by(|a, b| a.0.total_cmp(&b.0)).unwrap().1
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

fn engines() -> [Box<dyn Denoiser>; 2] {
    [
        Box::new(Rnnoise::new()),
        Box::new(DeepFilter::new().unwrap()),
    ]
}

fn assert_strength_keeps_the_timing(new_engine: impl Fn() -> Box<dyn Denoiser>) {
    let voice = &fixture("voice.wav")[..3 * SECOND];
    for strength in [0, 50, 100] {
        let engine = new_engine();
        let latency = engine.latency();
        let mut denoiser = WithStrength::new(engine, strength);
        let output = run(&mut denoiser, voice);
        let lag = measured_lag(voice, &output);
        println!("strength {strength}: reported {latency} measured {lag}");

        assert_eq!(denoiser.latency(), latency);
        assert!(lag.abs_diff(latency) <= LAG_TOLERANCE, "measured {lag}");
        if strength == 0 {
            // Not just similar: the same sound, only late.
            assert!(output[..latency].iter().all(|&s| s == 0.0));
            assert_eq!(output[latency..], voice[..voice.len() - latency]);
        }
    }
}

#[test]
fn changing_strength_does_not_shift_rnnoise() {
    assert_strength_keeps_the_timing(|| Box::new(Rnnoise::new()));
}

#[test]
fn changing_strength_does_not_shift_deep_filter() {
    assert_strength_keeps_the_timing(|| Box::new(DeepFilter::new().unwrap()));
}

#[test]
fn denoise_all_removes_the_latency() {
    let voice = &fixture("voice.wav")[..3 * SECOND];
    for engine in engines() {
        let output = denoise_all(&mut WithStrength::new(engine, 50), voice).unwrap();

        assert_eq!(output.len(), voice.len());
        // Neither late nor early.
        assert!(measured_lag(voice, &output) <= LAG_TOLERANCE);
        assert!(measured_lag(&output, voice) <= LAG_TOLERANCE);
    }
}

/// The end of a recording is pushed out of the model with silence, and the model must
/// not take that for a reason to stop.
#[test]
fn last_word_is_not_cut() {
    const LAST: usize = SECOND / 50;
    let voice = fixture("voice.wav");
    let loudest = (2 * SECOND..voice.len())
        .step_by(LAST)
        .max_by(|&a, &b| rms_db(&voice[a - LAST..a]).total_cmp(&rms_db(&voice[b - LAST..b])))
        .unwrap();
    let voice = &voice[..loudest];

    let output = denoise_all(&mut DeepFilter::new().unwrap(), voice).unwrap();
    let drop = rms_db(&voice[loudest - LAST..]) - rms_db(&output[loudest - LAST..]);
    println!("the last 20 ms dropped by {drop:.1} dB");
    assert!(drop <= 12.0, "the last 20 ms dropped by {drop} dB");
}
