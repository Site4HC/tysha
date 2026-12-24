//! Measures how late one recording is behind another, for `tysha-cli` and tests only.
//!
//! Windows puts the time on every packet of sound, for all devices from the same clock.
//! So two recordings can be lined up in time, and the shift at which they look most alike
//! is the latency between them. The recordings stay in memory.

use std::ops::RangeInclusive;
use std::time::Duration;

use anyhow::Result;

use super::SAMPLE_RATE;
use super::wav::resample_to_48k;

/// How much the best shift must look like the reference, from 0 to 1.
const MIN_SIMILARITY: f32 = 0.3;
/// Another shift that is almost as good means that nobody knows which one is right.
const MAX_RIVAL: f32 = 0.95;
/// Shifts this close to the best one are the same peak.
const PEAK_WIDTH: isize = SAMPLE_RATE as isize / 1000;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Delay {
    /// At 48 kHz. Negative if `late` is actually early.
    pub samples: isize,
    /// 1 for the same sound, 0 for nothing in common.
    pub similarity: f32,
}

/// Finds how many samples `late` is behind `reference`. `None` if they have nothing in
/// common, or if several shifts are equally good, like for a steady tone.
pub fn find_delay(
    _reference: &[f32],
    _late: &[f32],
    _lags: RangeInclusive<isize>,
) -> Option<Delay> {
    None
}

/// Mono sound together with the time of every packet.
pub struct Recording {
    sample_rate: u32,
    samples: Vec<f32>,
    /// The time of the first sample of a packet, and where it is in `samples`.
    packets: Vec<(Duration, usize)>,
}

impl Recording {
    pub fn new(sample_rate: u32) -> Self {
        Self {
            sample_rate,
            samples: Vec::new(),
            packets: Vec::new(),
        }
    }

    pub fn push(&mut self, time: Duration, samples: &[f32]) {
        self.packets.push((time, self.samples.len()));
        self.samples.extend_from_slice(samples);
    }

    /// The part that starts at `start`, at 48 kHz. `None` if it was not recorded.
    pub fn cut(&self, _start: Duration, _length: Duration) -> Result<Option<Vec<f32>>> {
        Ok(None)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const LAGS: RangeInclusive<isize> = -2_400..=14_400;

    /// A voice would do too, but this is here and always the same (xorshift32).
    fn noise(len: usize) -> Vec<f32> {
        let mut seed = 1u32;
        std::iter::repeat_with(|| {
            seed ^= seed << 13;
            seed ^= seed >> 17;
            seed ^= seed << 5;
            (seed as f32 / u32::MAX as f32 - 0.5) * 0.2
        })
        .take(len)
        .collect()
    }

    /// Slow changes only, so that it survives any sample rate.
    fn rumble(seconds: f64, sample_rate: u32, start: f64) -> Vec<f32> {
        (0..(seconds * f64::from(sample_rate)) as usize)
            .map(|i| {
                let t = start + i as f64 / f64::from(sample_rate);
                let wave = |hz: f64| (std::f64::consts::TAU * hz * t).sin();
                (0.1 * (wave(37.0 + 20.0 * t) + wave(211.3 - 13.0 * t) + wave(603.7 * t))) as f32
            })
            .collect()
    }

    #[test]
    fn silence_has_no_delay() {
        let sound = noise(48_000);
        let silence = vec![0.0; 48_000];
        assert_eq!(find_delay(&sound, &silence, LAGS), None);
        assert_eq!(find_delay(&silence, &sound, LAGS), None);
        assert_eq!(find_delay(&silence, &silence, LAGS), None);
    }

    #[test]
    fn steady_tone_is_ambiguous() {
        let tone: Vec<f32> = (0..48_000)
            .map(|i| (i as f32 * std::f32::consts::TAU / 48.0).sin())
            .collect();
        assert_eq!(find_delay(&tone, &tone, LAGS), None);
    }

    #[test]
    fn too_short_recordings_have_no_delay() {
        let sound = noise(1_000);
        assert_eq!(find_delay(&sound, &sound, LAGS), None);
        assert_eq!(find_delay(&[], &[], LAGS), None);
    }

    /// Records the same event with two devices: own sample rate, own packets, and the
    /// second one hears everything later.
    #[test]
    fn recordings_line_up_by_time() {
        const DELAY: f64 = 0.0375;
        let record = |sample_rate: u32, packet: usize, first_sample_at: f64, late_by: f64| {
            let mut recording = Recording::new(sample_rate);
            let sound = rumble(4.0, sample_rate, first_sample_at - late_by);
            for (i, samples) in sound.chunks(packet).enumerate() {
                let time = first_sample_at + (i * packet) as f64 / f64::from(sample_rate);
                recording.push(Duration::from_secs_f64(time), samples);
            }
            recording
        };
        let mic = record(16_000, 320, 100.003, 0.0);
        let cable = record(48_000, 480, 100.017, DELAY);

        let window = |recording: &Recording| {
            let start = Duration::from_secs_f64(101.0);
            let sound = recording.cut(start, Duration::from_secs(2)).unwrap();
            sound.unwrap()
        };
        let delay = find_delay(&window(&mic), &window(&cable), LAGS).unwrap();
        assert!((delay.samples - 1_800).abs() <= 3, "{delay:?}");
    }

    #[test]
    fn cut_gives_only_what_was_recorded() {
        let mut recording = Recording::new(48_000);
        recording.push(Duration::from_secs(5), &vec![0.1; 48_000]);
        let cut = |start: f64| {
            let start = Duration::from_secs_f64(start);
            recording.cut(start, Duration::from_millis(500)).unwrap()
        };

        assert_eq!(cut(5.2).unwrap().len(), 24_000);
        assert_eq!(cut(4.9), None);
        assert_eq!(cut(5.6), None);
        let empty = Recording::new(48_000);
        assert_eq!(empty.cut(Duration::ZERO, Duration::from_secs(1)).unwrap(), None);
    }

    /// Lost sound leaves a hole. A window over it would give a wrong latency.
    #[test]
    fn cut_refuses_a_hole() {
        let mut recording = Recording::new(48_000);
        for packet in 0..200u64 {
            let hole = if packet >= 100 { 30 } else { 0 };
            recording.push(Duration::from_millis(packet * 10 + hole), &[0.1; 480]);
        }
        let cut = |ms| recording.cut(Duration::from_millis(ms), Duration::from_millis(400));

        assert!(cut(100).unwrap().is_some());
        assert!(cut(800).unwrap().is_none());
        assert!(cut(1_200).unwrap().is_some());
    }
}
