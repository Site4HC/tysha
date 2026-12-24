//! Records devices together with the time of every packet, for `tysha-cli latency` only.
//! The sound stays in memory and is gone when the measurement ends.

use std::ops::RangeInclusive;
use std::time::{Duration, Instant};

use anyhow::Result;
use cpal::traits::{DeviceTrait, StreamTrait};
use cpal::{Stream, StreamInstant};
use ringbuf::traits::{Consumer, Producer, Split};
use ringbuf::{HeapCons, HeapProd, HeapRb};

use super::SAMPLE_RATE;
use super::devices::{DeviceInfo, Format};
use super::engine::{known_format, open_device, stream_config};
use super::latency::{Recording, find_delay};

/// Long enough to have a few words or claps inside.
const WINDOW: Duration = Duration::from_secs(2);
/// The first second is full of devices that are still waking up.
const WARMUP: Duration = Duration::from_secs(1);
/// From -50 to 300 ms.
const LAGS: RangeInclusive<isize> = -2_400..=14_400;
/// Fewer good windows than this prove nothing.
const MIN_WINDOWS: usize = 5;
/// No driver holds sound back for longer than this, so such a time stamp is wrong.
const MAX_DELIVERY_MS: f64 = 200.0;
const STAMP_TOLERANCE_MS: f64 = 1.0;

/// Space for a second of sound: `collect` is called much more often.
const RING_SECONDS: usize = 1;
const RING_PACKETS: usize = 1000;

/// Less than half a step of 24 bits.
const SILENCE: f32 = 5e-8;
const MIN_HOLE: usize = SAMPLE_RATE as usize / 1000;

/// Loud enough to be found, quiet enough for whoever listens to the cable.
const NOISE_AMPLITUDE: f32 = 0.05;

#[derive(Clone, Copy)]
struct Packet {
    /// When Windows says that the first sample was recorded or will be played.
    stamp: Duration,
    /// When our callback was called.
    called: Instant,
    len: usize,
}

/// A device that is being recorded, or that plays noise which is remembered.
pub struct Probe {
    stream: Stream,
    sound: HeapCons<f32>,
    packets: HeapCons<Packet>,
    /// The same moment on the clock of the time stamps and on ours.
    clock: (Duration, Instant),
    is_input: bool,
    by_stamps: Recording,
    by_callbacks: Recording,
    /// From the time stamp to the callback, or from the callback to the time stamp.
    deliveries_ms: Vec<f64>,
    packets_ms: Vec<f64>,
    sample_rate: u32,
}

impl Probe {
    /// Records any input, even CABLE Output: nothing of this is sent anywhere.
    pub fn record(device: &DeviceInfo) -> Result<Self> {
        let format = known_format(device)?;
        let channels = usize::from(format.channels);
        Self::start(format, true, |mut sound, mut packets| {
            Ok(open_device(device)?.build_input_stream(
                stream_config(format, None),
                move |interleaved: &[f32], info: &cpal::InputCallbackInfo| {
                    let mono = interleaved
                        .chunks_exact(channels)
                        .map(|frame| frame.iter().sum::<f32>() / frame.len() as f32);
                    let _ = packets.try_push(Packet {
                        stamp: since_start(info.timestamp().capture),
                        called: Instant::now(),
                        len: sound.push_iter(mono),
                    });
                },
                |_| {},
                None,
            )?)
        })
    }

    /// Plays noise into the cable.
    pub fn play_noise(device: &DeviceInfo, buffer: Option<u32>) -> Result<Self> {
        let format = Format {
            sample_rate: SAMPLE_RATE,
            channels: known_format(device)?.channels,
        };
        let channels = usize::from(format.channels);
        Self::start(format, false, |mut sound, mut packets| {
            let mut seed = 1u32;
            Ok(open_device(device)?.build_output_stream(
                stream_config(format, buffer),
                move |interleaved: &mut [f32], info: &cpal::OutputCallbackInfo| {
                    let called = Instant::now();
                    let mut len = 0;
                    for frame in interleaved.chunks_exact_mut(channels) {
                        // xorshift32
                        seed ^= seed << 13;
                        seed ^= seed >> 17;
                        seed ^= seed << 5;
                        let sample = (seed as f32 / u32::MAX as f32 - 0.5) * 2.0;
                        frame.fill(sample * NOISE_AMPLITUDE);
                        len += usize::from(sound.try_push(frame[0]).is_ok());
                    }
                    let _ = packets.try_push(Packet {
                        stamp: since_start(info.timestamp().playback),
                        called,
                        len,
                    });
                },
                |_| {},
                None,
            )?)
        })
    }

    fn start(
        format: Format,
        is_input: bool,
        open: impl FnOnce(HeapProd<f32>, HeapProd<Packet>) -> Result<Stream>,
    ) -> Result<Self> {
        let rate = format.sample_rate as usize;
        let (sound_in, sound) = HeapRb::new(rate * RING_SECONDS).split();
        let (packets_in, packets) = HeapRb::new(RING_PACKETS).split();
        let stream = open(sound_in, packets_in)?;
        stream.play()?;
        Ok(Self {
            clock: (since_start(stream.now()), Instant::now()),
            is_input,
            stream,
            sound,
            packets,
            by_stamps: Recording::new(format.sample_rate),
            by_callbacks: Recording::new(format.sample_rate),
            deliveries_ms: Vec::new(),
            packets_ms: Vec::new(),
            sample_rate: format.sample_rate,
        })
    }

    /// Takes what the callback has left. Call it several times a second.
    pub fn collect(&mut self) {
        while let Some(packet) = self.packets.try_pop() {
            let mut samples = vec![0.0; packet.len];
            self.sound.pop_slice(&mut samples);
            let (clock, instant) = self.clock;
            // The first packets are older than `clock`.
            let called = if packet.called >= instant {
                clock + (packet.called - instant)
            } else {
                clock.saturating_sub(instant - packet.called)
            };
            let length = Duration::from_secs_f64(packet.len as f64 / f64::from(self.sample_rate));
            // The last sample of a packet cannot come later than the callback.
            let recorded = called.saturating_sub(length);
            self.by_callbacks
                .push(if self.is_input { recorded } else { called }, &samples);
            self.by_stamps.push(packet.stamp, &samples);
            let delivery_ms = (called.as_secs_f64() - packet.stamp.as_secs_f64()) * 1000.0;
            self.deliveries_ms.push(if self.is_input {
                delivery_ms
            } else {
                -delivery_ms
            });
            self.packets_ms.push(length.as_secs_f64() * 1000.0);
        }
    }

    pub fn stop(&self) -> Result<()> {
        Ok(self.stream.pause()?)
    }

    /// Lined up by the time stamps of the driver, or by our callbacks if those are wrong.
    /// Then every packet counts as recorded at the last possible moment, so the real latency
    /// is longer, not shorter.
    pub fn recording(&self) -> &Recording {
        if self.has_good_stamps() {
            &self.by_stamps
        } else {
            &self.by_callbacks
        }
    }

    /// Pieces of the sound that are missing at this point.
    pub fn holes(&self) -> usize {
        count_holes(self.by_callbacks.samples())
    }

    pub fn has_good_stamps(&self) -> bool {
        // The first sample of a packet waits at least until the packet is full.
        let min_ms = if self.is_input {
            self.packet_ms() - STAMP_TOLERANCE_MS
        } else {
            0.0
        };
        are_possible(&self.deliveries_ms, min_ms)
    }

    /// How long the first sample of a packet needs between Windows and the callback.
    pub fn delivery_ms(&self) -> f64 {
        if self.has_good_stamps() {
            median(self.deliveries_ms.clone()).unwrap_or(0.0)
        } else {
            self.packet_ms()
        }
    }

    pub fn packet_ms(&self) -> f64 {
        let packet = median(self.packets_ms.clone());
        packet.unwrap_or(0.0)
    }
}

/// Sound cannot come before it was recorded, or be played before it was given.
fn are_possible(deliveries_ms: &[f64], min_ms: f64) -> bool {
    let is_possible = |ms: &&f64| (min_ms..MAX_DELIVERY_MS).contains(*ms);
    let possible = deliveries_ms.iter().filter(is_possible).count();
    possible > 0 && possible * 10 >= deliveries_ms.len() * 9
}

fn since_start(instant: StreamInstant) -> Duration {
    Duration::from_nanos(u64::try_from(instant.as_nanos()).unwrap_or(u64::MAX))
}

/// The latency in ms over many windows.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Summary {
    pub median_ms: f64,
    pub min_ms: f64,
    pub max_ms: f64,
    pub good_windows: usize,
}

/// How late `late` is behind `reference`. `None` if there was too little sound for that.
pub fn compare(reference: &Recording, late: &Recording) -> Result<Option<Summary>> {
    let mut delays_ms = Vec::new();
    if let (Some(a), Some(b)) = (reference.span(), late.span()) {
        let mut start = a.start.max(b.start) + WARMUP;
        while start + WINDOW <= a.end.min(b.end) {
            if let (Some(early), Some(late)) =
                (reference.cut(start, WINDOW)?, late.cut(start, WINDOW)?)
                && let Some(delay) = find_delay(&early, &late, LAGS)
            {
                delays_ms.push(delay.samples as f64 * 1000.0 / f64::from(SAMPLE_RATE));
            }
            start += WINDOW;
        }
    }
    Ok(summarize(delays_ms))
}

fn summarize(mut delays_ms: Vec<f64>) -> Option<Summary> {
    if delays_ms.len() < MIN_WINDOWS {
        return None;
    }
    delays_ms.sort_by(f64::total_cmp);
    Some(Summary {
        median_ms: median(delays_ms.clone())?,
        min_ms: delays_ms[0],
        max_ms: delays_ms[delays_ms.len() - 1],
        good_windows: delays_ms.len(),
    })
}

/// Counts pieces of perfect silence of 1 ms and more inside the sound. A real microphone is
/// never perfectly silent, so there a buffer has run dry, ours or one of Windows.
fn count_holes(samples: &[f32]) -> usize {
    // The first second after the first sound is still a part of the start.
    let first = samples.iter().position(|sample| sample.abs() > SILENCE);
    let start = first.map_or(samples.len(), |first| first + SAMPLE_RATE as usize);
    let mut holes = 0;
    let mut silent = None;
    for sample in samples.iter().skip(start) {
        if sample.abs() > SILENCE {
            holes += usize::from(silent.is_some_and(|len| len >= MIN_HOLE));
            silent = Some(0);
        } else if let Some(len) = &mut silent {
            *len += 1;
        }
    }
    holes
}

/// A few strange values change it much less than the average.
fn median(mut values: Vec<f64>) -> Option<f64> {
    values.sort_by(f64::total_cmp);
    values.get(values.len() / 2).copied()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn holes_are_counted() {
        let sound = [0.001, -0.002, 0.0, 0.003].repeat(1_000);
        let silence = |len| vec![0.0; len];

        assert_eq!(count_holes(&sound), 0);
        assert_eq!(count_holes(&[]), 0);
        // Settling right after the start is not a hole.
        let start = [&sound[..], &silence(480), &sound, &silence(480), &sound].concat();
        assert_eq!(count_holes(&start), 0);
        let sound = sound.repeat(13);
        // Before the first sound and after the last one nothing is missing.
        assert_eq!(
            count_holes(&[silence(9_000), sound.clone(), silence(9_000)].concat()),
            0
        );
        let holes = [
            &sound[..],
            &silence(480),
            &sound,
            &silence(48),
            &sound,
            &silence(20),
            &sound,
        ];
        assert_eq!(count_holes(&holes.concat()), 2);
    }

    #[test]
    fn impossible_time_stamps_are_noticed() {
        assert!(are_possible(&[10.0, 11.0, 0.5], 0.0));
        // A packet of 10 ms cannot be ready 0.5 ms after its first sample.
        assert!(!are_possible(&[0.5; 20], 10.0));
        assert!(are_possible(&[11.7; 20], 10.0));
        // One strange packet at the start is normal.
        assert!(are_possible(&[&[-3.0][..], &[10.0; 20]].concat(), 10.0));
        assert!(!are_possible(&[-3.0; 20], 0.0));
        assert!(!are_possible(&[5_000.0; 20], 0.0));
        assert!(!are_possible(&[], 0.0));
    }

    #[test]
    fn summary_needs_enough_windows() {
        assert_eq!(summarize(vec![40.0; 4]), None);
        assert_eq!(
            summarize(vec![41.0, 39.0, 90.0, 40.0, 42.0]),
            Some(Summary {
                median_ms: 41.0,
                min_ms: 39.0,
                max_ms: 90.0,
                good_windows: 5,
            })
        );
    }

    #[test]
    fn compare_finds_the_latency_of_a_recording() {
        let mut seed = 1u32;
        let sound: Vec<f32> = std::iter::repeat_with(|| {
            seed ^= seed << 13;
            seed ^= seed >> 17;
            seed ^= seed << 5;
            (seed as f32 / u32::MAX as f32 - 0.5) * 0.2
        })
        .take(14 * 48_000)
        .collect();
        let record = |late_by: Duration, len: usize| {
            let mut recording = Recording::new(48_000);
            for (i, packet) in sound[..len].chunks(480).enumerate() {
                let time = Duration::from_millis(5_000 + 10 * i as u64) + late_by;
                recording.push(time, packet);
            }
            recording
        };
        let latency = Duration::from_micros(37_500);

        let summary = compare(
            &record(Duration::ZERO, sound.len()),
            &record(latency, sound.len()),
        );
        let summary = summary.unwrap().unwrap();
        assert!((summary.median_ms - 37.5).abs() < 0.1, "{summary:?}");
        assert!(summary.good_windows >= 5);

        let too_short = record(latency, 5 * 48_000);
        let nothing = Recording::new(48_000);
        for late in [too_short, nothing] {
            assert_eq!(
                compare(&record(Duration::ZERO, sound.len()), &late).unwrap(),
                None
            );
        }
    }
}
