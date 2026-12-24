//! Checks the search for the latency on a real voice.

mod common;

use std::ops::RangeInclusive;

use common::fixture;
use tysha::audio::latency::find_delay;

const LAGS: RangeInclusive<isize> = -2_400..=14_400;
const LEN: usize = 96_000;

/// `voice` heard `delay` samples later, or earlier if negative.
fn delayed(voice: &[f32], delay: isize) -> Vec<f32> {
    let start = 10_000;
    voice[(start as isize - delay) as usize..][..LEN].to_vec()
}

#[test]
fn finds_a_known_delay() {
    let voice = fixture("voice.wav");
    let reference = delayed(&voice, 0);
    for delay in [0, 1, 480, 1931, 9_000, -700] {
        let found = find_delay(&reference, &delayed(&voice, delay), LAGS).unwrap();
        assert!((found.samples - delay).abs() <= 2, "{delay}: {found:?}");
        assert!(found.similarity > 0.9, "{found:?}");
    }
}

/// Like a Bluetooth microphone: nothing above 8 kHz is left. Every third sample is what a
/// microphone of 16 kHz keeps, and straight lines between them are a crude resampler.
#[test]
fn finds_the_delay_after_16_khz() {
    let voice = fixture("voice.wav");
    let late = delayed(&voice, 1_931);
    let kept: Vec<f32> = late.iter().copied().step_by(3).collect();
    let crude: Vec<f32> = kept
        .windows(2)
        .flat_map(|w| [w[0], (2.0 * w[0] + w[1]) / 3.0, (w[0] + 2.0 * w[1]) / 3.0])
        .collect();
    let reference = &delayed(&voice, 0)[..crude.len()];

    let found = find_delay(reference, &crude, LAGS).unwrap();
    assert!((found.samples - 1_931).abs() <= 10, "{found:?}");
}

#[test]
fn different_sounds_have_no_delay() {
    let voice = fixture("voice.wav");
    let fan = fixture("noise_fan_475334.wav");
    assert_eq!(find_delay(&voice[..LEN], &fan[..LEN], LAGS), None);
}

/// Another program or the room adds noise, the delay is still there.
#[test]
fn noise_does_not_hide_the_delay() {
    let voice = fixture("voice.wav");
    let keyboard = fixture("noise_keyboard_328653.wav");
    let late: Vec<f32> = delayed(&voice, 1_931)
        .iter()
        .zip(&keyboard)
        .map(|(voice, noise)| voice + 0.3 * noise)
        .collect();
    let found = find_delay(&delayed(&voice, 0), &late, LAGS).unwrap();
    assert!((found.samples - 1_931).abs() <= 2, "{found:?}");
}
