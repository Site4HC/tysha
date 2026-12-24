//! Records devices together with the time of every packet, for `tysha-cli latency` only.
//! The sound stays in memory and is gone when the measurement ends.

use std::ops::RangeInclusive;
use std::time::Duration;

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
const MAX_DELIVERY: Duration = Duration::from_millis(200);

/// Space for a second of sound: `collect` is called much more often.
const RING_SECONDS: usize = 1;
const RING_PACKETS: usize = 1000;

/// Loud enough to be found, quiet enough for whoever listens to the cable.
const NOISE_AMPLITUDE: f32 = 0.05;

#[derive(Clone, Copy)]
struct Packet {
    /// When Windows recorded or got the first sample.
    time: Duration,
    /// How long the packet needed from there to the callback, or from the callback to there.
    delivery: Duration,
    len: usize,
}

/// A device that is being recorded, or that plays noise which is remembered.
pub struct Probe {
    stream: Stream,
    sound: HeapCons<f32>,
    packets: HeapCons<Packet>,
    pub recording: Recording,
    deliveries: Vec<Duration>,
    longest_packet: usize,
    sample_rate: u32,
}

impl Probe {
    /// Records any input, even CABLE Output: nothing of this is sent anywhere.
    pub fn record(device: &DeviceInfo) -> Result<Self> {
        let format = known_format(device)?;
        let channels = usize::from(format.channels);
        Self::start(format, |mut sound, mut packets| {
            Ok(open_device(device)?.build_input_stream(
                stream_config(format),
                move |interleaved: &[f32], info: &cpal::InputCallbackInfo| {
                    let mono = interleaved
                        .chunks_exact(channels)
                        .map(|frame| frame.iter().sum::<f32>() / frame.len() as f32);
                    let len = sound.push_iter(mono);
                    let stamp = info.timestamp();
                    let _ = packets.try_push(Packet {
                        time: since_start(stamp.capture),
                        delivery: stamp.callback.saturating_duration_since(stamp.capture),
                        len,
                    });
                },
                |_| {},
                None,
            )?)
        })
    }

    /// Plays noise into the cable. The time of a packet is when it was handed to Windows.
    pub fn play_noise(device: &DeviceInfo) -> Result<Self> {
        let format = Format {
            sample_rate: SAMPLE_RATE,
            channels: known_format(device)?.channels,
        };
        let channels = usize::from(format.channels);
        Self::start(format, |mut sound, mut packets| {
            let mut seed = 1u32;
            Ok(open_device(device)?.build_output_stream(
                stream_config(format),
                move |interleaved: &mut [f32], info: &cpal::OutputCallbackInfo| {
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
                    let stamp = info.timestamp();
                    let _ = packets.try_push(Packet {
                        time: since_start(stamp.callback),
                        delivery: stamp.playback.saturating_duration_since(stamp.callback),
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
        open: impl FnOnce(HeapProd<f32>, HeapProd<Packet>) -> Result<Stream>,
    ) -> Result<Self> {
        let rate = format.sample_rate as usize;
        let (sound_in, sound) = HeapRb::new(rate * RING_SECONDS).split();
        let (packets_in, packets) = HeapRb::new(RING_PACKETS).split();
        let stream = open(sound_in, packets_in)?;
        stream.play()?;
        Ok(Self {
            stream,
            sound,
            packets,
            recording: Recording::new(format.sample_rate),
            deliveries: Vec::new(),
            longest_packet: 0,
            sample_rate: format.sample_rate,
        })
    }

    /// Takes what the callback has left. Call it several times a second.
    pub fn collect(&mut self) {
        while let Some(packet) = self.packets.try_pop() {
            let mut samples = vec![0.0; packet.len];
            self.sound.pop_slice(&mut samples);
            self.recording.push(packet.time, &samples);
            self.deliveries.push(packet.delivery);
            self.longest_packet = self.longest_packet.max(packet.len);
        }
    }

    pub fn stop(&self) -> Result<()> {
        Ok(self.stream.pause()?)
    }

    /// How long an average sample waits between Windows and the callback. The first sample
    /// of a packet waits the longest, the last one not at all.
    pub fn delivery_ms(&self) -> f64 {
        let sum: Duration = self.deliveries.iter().sum();
        let mean_ms = sum.as_secs_f64() * 1000.0 / self.deliveries.len().max(1) as f64;
        let packet_ms = self.longest_packet as f64 * 1000.0 / f64::from(self.sample_rate);
        (mean_ms - packet_ms / 2.0).max(0.0)
    }

    /// The driver gives believable time stamps.
    pub fn has_good_time(&self) -> bool {
        let is_good = |d: &Duration| !d.is_zero() && *d < MAX_DELIVERY;
        self.deliveries.iter().filter(|d| is_good(d)).count() * 10 >= self.deliveries.len() * 9
    }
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

fn summarize(_delays_ms: Vec<f64>) -> Option<Summary> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;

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
            assert_eq!(compare(&record(Duration::ZERO, sound.len()), &late).unwrap(), None);
        }
    }
}
