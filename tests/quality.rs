//! Checks that noise suppression helps: a clean voice is mixed with real noise,
//! denoised, and compared with what went in.

mod common;

use std::thread;

use common::fixture;
use tysha::audio::denoiser::{DeepFilter, Denoiser, Passthrough, Rnnoise, WithStrength};
use tysha::audio::framer::{FRAME_SIZE, Frame};
use tysha::audio::offline::denoise_all;

/// How much louder the voice is than the noise.
const SNR_DB: f32 = 10.0;

/// The noise starts from this many different places and the worst result counts,
/// so that the test does not depend on which click falls into a pause.
const STARTS: usize = 4;

const KEYBOARD: &str = "noise_keyboard_328653.wav";
const FAN: &str = "noise_fan_475334.wav";
const CRISPS: &str = "noise_freesound_573577.wav";

const MIN_NOISE_DROP_DB: f32 = 15.0;
const MAX_VOICE_LOSS_DB: f32 = 4.0;
/// Crisps are not what we clean, and loud crunches are a known weak spot of
/// DeepFilterNet3, see ADR-0002. This only guards against getting worse.
const MIN_CRISPS_DROP_DB: f32 = 3.0;

#[derive(Debug, Clone, Copy)]
struct Quality {
    /// How much quieter the pauses became.
    noise_drop_db: f32,
    /// How much quieter the speech became, compared with the clean voice.
    voice_loss_db: f32,
}

impl Quality {
    fn is_good(&self) -> bool {
        self.noise_drop_db >= MIN_NOISE_DROP_DB && self.voice_loss_db <= MAX_VOICE_LOSS_DB
    }
}

/// Which frames of the clean voice are speech and which are pauses. The ones in
/// between, such as quiet ends of words, are in neither list.
struct Parts {
    speech: Vec<usize>,
    pauses: Vec<usize>,
}

fn find_parts(voice: &[f32]) -> Parts {
    const SPEECH_RANGE_DB: f32 = 25.0;
    const PAUSE_RANGE_DB: f32 = 40.0;
    /// Pauses start and end this many frames away from speech.
    const GUARD: usize = 5;

    let levels: Vec<f32> = voice
        .as_chunks::<FRAME_SIZE>()
        .0
        .iter()
        .map(|frame| rms_db(frame))
        .collect();
    let loudest = levels.iter().copied().fold(f32::MIN, f32::max);
    let is_speech = |i: usize| levels[i] >= loudest - SPEECH_RANGE_DB;
    let is_pause = |i: usize| {
        let around = i.saturating_sub(GUARD)..=(i + GUARD).min(levels.len() - 1);
        levels[i] <= loudest - PAUSE_RANGE_DB && !around.into_iter().any(is_speech)
    };
    Parts {
        speech: (0..levels.len()).filter(|&i| is_speech(i)).collect(),
        pauses: (0..levels.len()).filter(|&i| is_pause(i)).collect(),
    }
}

fn rms_db(samples: &[f32]) -> f32 {
    let power = samples.iter().map(|s| s * s).sum::<f32>() / samples.len() as f32;
    // The floor keeps pure silence from turning into minus infinity.
    10.0 * power.max(1e-12).log10()
}

/// The level of the chosen frames only.
fn level_db(samples: &[f32], frames: &[usize]) -> f32 {
    let chosen: Vec<f32> = frames
        .iter()
        .flat_map(|&i| &samples[i * FRAME_SIZE..(i + 1) * FRAME_SIZE])
        .copied()
        .collect();
    rms_db(&chosen)
}

type NewDenoiser = fn() -> Box<dyn Denoiser>;

/// The worst drop and the worst loss over all starts of the noise.
fn worst_quality(engine: &str, new_denoiser: NewDenoiser, noise: &str) -> Quality {
    let runs: Vec<Quality> = thread::scope(|scope| {
        let threads: Vec<_> = (0..STARTS)
            .map(|start| scope.spawn(move || measure(new_denoiser().as_mut(), noise, start)))
            .collect();
        threads.into_iter().map(|t| t.join().unwrap()).collect()
    });
    let worst = Quality {
        noise_drop_db: runs
            .iter()
            .map(|q| q.noise_drop_db)
            .fold(f32::MAX, f32::min),
        voice_loss_db: runs
            .iter()
            .map(|q| q.voice_loss_db)
            .fold(f32::MIN, f32::max),
    };
    println!("{engine} on {noise}: worst {worst:.1?}, all {runs:.1?}");
    worst
}

fn measure(denoiser: &mut dyn Denoiser, noise: &str, start: usize) -> Quality {
    let voice = fixture("voice.wav");
    let noise = fixture(noise);
    let Parts { speech, pauses } = find_parts(&voice);
    assert!(
        speech.len() >= 100 && pauses.len() >= 100,
        "the voice recording is not suitable for this test"
    );

    let gain_db = level_db(&voice, &speech) - rms_db(&noise) - SNR_DB;
    let gain = 10f32.powf(gain_db / 20.0);
    let noise_from_start = noise.iter().cycle().skip(noise.len() * start / STARTS);
    let noisy: Vec<f32> = voice
        .iter()
        .zip(noise_from_start)
        .map(|(voice, noise)| voice + noise * gain)
        .collect();
    let denoised = denoise_all(denoiser, &noisy).unwrap();

    Quality {
        noise_drop_db: level_db(&noisy, &pauses) - level_db(&denoised, &pauses),
        voice_loss_db: level_db(&voice, &speech) - level_db(&denoised, &speech),
    }
}

fn deep_filter() -> Box<dyn Denoiser> {
    let engine = Box::new(DeepFilter::new().unwrap());
    Box::new(WithStrength::new(engine, 100))
}

fn rnnoise() -> Box<dyn Denoiser> {
    Box::new(WithStrength::new(Box::new(Rnnoise::new()), 100))
}

fn passthrough() -> Box<dyn Denoiser> {
    Box::new(Passthrough)
}

#[test]
fn deep_filter_handles_a_keyboard() {
    let worst = worst_quality("df", deep_filter, KEYBOARD);
    assert!(worst.is_good(), "{worst:?}");
}

#[test]
fn deep_filter_handles_a_fan() {
    let worst = worst_quality("df", deep_filter, FAN);
    assert!(worst.is_good(), "{worst:?}");
}

#[test]
fn deep_filter_does_not_get_worse_on_crisps() {
    let worst = worst_quality("df", deep_filter, CRISPS);
    assert!(worst.noise_drop_db >= MIN_CRISPS_DROP_DB, "{worst:?}");
}

/// Proves that the tests above notice noise that was left in.
#[test]
fn passthrough_fails_the_quality_checks() {
    for noise in [KEYBOARD, FAN, CRISPS] {
        let worst = worst_quality("passthrough", passthrough, noise);
        assert!(!worst.is_good());
        assert!(worst.noise_drop_db < MIN_CRISPS_DROP_DB);
    }
}

/// Proves that the tests above notice a voice that was lost.
#[test]
fn silence_fails_the_quality_check() {
    struct Mute;

    impl Denoiser for Mute {
        fn latency(&self) -> usize {
            0
        }

        fn process(&mut self, _input: &Frame, output: &mut Frame) -> anyhow::Result<()> {
            output.fill(0.0);
            Ok(())
        }
    }

    assert!(!worst_quality("mute", || Box::new(Mute), FAN).is_good());
}

/// RNNoise has no thresholds of its own, the numbers are for comparison only.
#[test]
fn rnnoise_quality_is_reported() {
    for noise in [KEYBOARD, FAN, CRISPS] {
        worst_quality("rnnoise", rnnoise, noise);
    }
}
