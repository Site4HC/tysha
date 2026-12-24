//! The way of the sound between the two audio callbacks:
//!
//! `MicWriter` (microphone callback) -> buffer -> `Pipeline` (its own thread) -> buffer
//! -> `CableReader` (cable callback).
//!
//! The callbacks only copy: no memory allocation, no locks, no logs.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering::Relaxed};

use std::time::Instant;

use anyhow::Result;
use ringbuf::traits::{Consumer, Observer, Producer, Split};
use ringbuf::{HeapCons, HeapProd, HeapRb};
use rubato::audioadapter_buffers::direct::InterleavedSlice;
use rubato::{
    Adjustable, Async, FixedAsync, Resampler, SincInterpolationParameters, WindowFunction,
};

use super::SAMPLE_RATE;
use super::denoiser::Denoiser;
use super::devices::Format;
use super::drift::{DriftController, MAX_CORRECTION};
use super::framer::{FRAME_SIZE, Frame};
use super::meter::{Level, Meter};

/// Size of each of the two buffers. Only a small part of it is normally in use.
const BUFFER_MS: usize = 200;
/// After a stall more sound may wait than needed. Above this it is thrown away at once,
/// because the drift correction would need minutes for it.
const MAX_EXTRA_MS: usize = 30;

/// Longer filters keep more of the highest tones, but add delay: half of this many
/// samples of the microphone.
const FILTER_LEN: usize = 64;

/// How much later the sound comes out of the resampler.
pub fn resampler_delay_ms(mic_rate: u32) -> f64 {
    FILTER_LEN as f64 / 2.0 * 1000.0 / f64::from(mic_rate)
}

/// Absurd samples from a driver would stay in the filters and spoil all later sound.
const MAX_SAMPLE: f32 = 1000.0;

/// How long to measure the waiting sound after every start before the extra is dropped.
const SETTLING_FRAMES: u32 = 20;

const FRAME_MS: f64 = 10.0;
/// The whole buffer of Windows. It cannot play longer without asking.
const MAX_OVERDUE_MS: f64 = 22.0;
/// `Stats` get new averages once a second.
const FRAMES_PER_REPORT: u32 = 100;

const SAMPLES_PER_MS: usize = SAMPLE_RATE as usize / 1000;

pub struct Setup {
    pub mic: Format,
    pub cable_channels: u16,
    /// How much sound waits in the buffers on average. Less is faster, more is safer.
    pub target_ms: f64,
}

/// What the threads tell about themselves. Outlives reconnects, so the counters only grow.
pub struct Stats {
    mic_callbacks: AtomicU64,
    cable_callbacks: AtomicU64,
    low_priority: AtomicBool,
    underruns: AtomicU64,
    dropped: AtomicU64,
    overflows: AtomicU64,
    xruns: AtomicU64,
    /// The longest pauses in microseconds since they were last taken.
    pauses: [AtomicU32; 3],
    waiting_ms: AtomicF32,
    correction_ppm: AtomicF32,
    rms_db: AtomicF32,
    peak_db: AtomicF32,
}

#[derive(Default)]
struct AtomicF32(AtomicU32);

impl AtomicF32 {
    fn get(&self) -> f32 {
        f32::from_bits(self.0.load(Relaxed))
    }

    fn set(&self, value: f32) {
        self.0.store(value.to_bits(), Relaxed);
    }
}

impl Default for Stats {
    fn default() -> Self {
        let stats = Self {
            mic_callbacks: AtomicU64::default(),
            cable_callbacks: AtomicU64::default(),
            low_priority: AtomicBool::default(),
            underruns: AtomicU64::default(),
            dropped: AtomicU64::default(),
            overflows: AtomicU64::default(),
            xruns: AtomicU64::default(),
            pauses: Default::default(),
            waiting_ms: AtomicF32::default(),
            correction_ppm: AtomicF32::default(),
            rms_db: AtomicF32::default(),
            peak_db: AtomicF32::default(),
        };
        stats.set_level(Level::SILENCE);
        stats
    }
}

impl Stats {
    /// How many times the cable got silence, because the sound was late.
    pub fn underruns(&self) -> u64 {
        self.underruns.load(Relaxed)
    }

    /// How many times `CableReader` threw sound away, because too much of it was waiting.
    /// Up to a frame that `Pipeline` drops once after every start is not counted.
    pub fn dropped(&self) -> u64 {
        self.dropped.load(Relaxed)
    }

    /// How many times a buffer was full, so that new sound did not fit.
    pub fn overflows(&self) -> u64 {
        self.overflows.load(Relaxed)
    }

    /// How many times Windows lost sound of the microphone before giving it to us.
    pub fn xruns(&self) -> u64 {
        self.xruns.load(Relaxed)
    }

    /// The longest pauses since the last call.
    pub fn take_pauses(&self) -> Pauses {
        let [mic, cable, processing] = self
            .pauses
            .each_ref()
            .map(|pause| pause.swap(0, Relaxed) as f32 / 1000.0);
        Pauses {
            mic_ms: mic,
            cable_ms: cable,
            processing_ms: processing,
        }
    }

    /// How many times the microphone and the cable have called back.
    pub fn callbacks(&self) -> [u64; 2] {
        [&self.mic_callbacks, &self.cable_callbacks].map(|count| count.load(Relaxed))
    }

    /// Windows has refused to treat at least one thread as an audio thread.
    pub fn low_priority(&self) -> bool {
        self.low_priority.load(Relaxed)
    }

    pub(super) fn set_low_priority(&self, low_priority: bool) {
        self.low_priority.store(low_priority, Relaxed);
    }

    /// Average over the last second.
    pub fn waiting_ms(&self) -> f32 {
        self.waiting_ms.get()
    }

    pub fn correction_ppm(&self) -> f32 {
        self.correction_ppm.get()
    }

    /// Level of the microphone during the last second.
    pub fn level(&self) -> Level {
        Level {
            rms_db: self.rms_db.get(),
            peak_db: self.peak_db.get(),
        }
    }

    fn set_level(&self, level: Level) {
        self.rms_db.set(level.rms_db);
        self.peak_db.set(level.peak_db);
    }

    pub(super) fn count_xrun(&self) {
        self.xruns.fetch_add(1, Relaxed);
    }
}

/// The longest time between two calls of each thread. The microphone and the cable normally
/// call every 10 ms, the processing thread wakes up every 1-2 ms.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Pauses {
    pub mic_ms: f32,
    pub cable_ms: f32,
    pub processing_ms: f32,
}

impl Pauses {
    /// The longer one of each.
    pub fn max(self, other: Self) -> Self {
        Self {
            mic_ms: self.mic_ms.max(other.mic_ms),
            cable_ms: self.cable_ms.max(other.cable_ms),
            processing_ms: self.processing_ms.max(other.processing_ms),
        }
    }
}

#[derive(Clone, Copy)]
pub enum Caller {
    Mic,
    Cable,
    Processing,
}

/// Measures the pauses between the calls of one thread. Allocates and locks nothing.
pub struct PauseMeter {
    caller: Caller,
    last: Option<Instant>,
    stats: Arc<Stats>,
}

impl PauseMeter {
    pub fn new(caller: Caller, stats: Arc<Stats>) -> Self {
        Self {
            caller,
            last: None,
            stats,
        }
    }

    pub fn call(&mut self, now: Instant) {
        if let Some(last) = self.last.replace(now) {
            let pause = now.duration_since(last).as_micros();
            let pause = u32::try_from(pause).unwrap_or(u32::MAX);
            self.stats.pauses[self.caller as usize].fetch_max(pause, Relaxed);
        }
    }
}

impl Link {
    fn micros(&self, now: Instant) -> u64 {
        now.saturating_duration_since(self.created).as_micros() as u64
    }
}

/// Lives in the callback of the microphone.
pub struct MicWriter {
    ring: HeapProd<f32>,
    channels: usize,
    stats: Arc<Stats>,
}

/// Lives in the callback of the cable.
pub struct CableReader {
    ring: HeapCons<f32>,
    channels: usize,
    target: usize,
    /// `false` while the sound is being collected before the start or after an underrun.
    playing: bool,
    link: Arc<Link>,
    stats: Arc<Stats>,
}

/// What `CableReader` tells `Pipeline`.
struct Link {
    /// How many times the cable has started to play.
    starts: AtomicUsize,
    /// When the cable last asked for sound, in microseconds after `created`.
    last_read_us: AtomicU64,
    created: Instant,
}

/// Everything that `Pipeline` needs. Unlike `Pipeline`, it can move between threads.
pub struct PipelineEnds {
    mic: HeapCons<f32>,
    cable: HeapProd<f32>,
    mic_rate: u32,
    target_ms: f64,
    link: Arc<Link>,
    stats: Arc<Stats>,
}

pub fn connect(setup: &Setup, stats: Arc<Stats>) -> (MicWriter, PipelineEnds, CableReader) {
    let mic_capacity = setup.mic.sample_rate as usize * BUFFER_MS / 1000;
    let (mic_in, mic_out) = HeapRb::new(mic_capacity).split();
    let (cable_in, cable_out) = HeapRb::new(BUFFER_MS * SAMPLES_PER_MS).split();
    let link = Arc::new(Link {
        starts: AtomicUsize::default(),
        last_read_us: AtomicU64::default(),
        created: Instant::now(),
    });
    let writer = MicWriter {
        ring: mic_in,
        channels: setup.mic.channels.into(),
        stats: stats.clone(),
    };
    let reader = CableReader {
        ring: cable_out,
        channels: setup.cable_channels.into(),
        target: (setup.target_ms * SAMPLES_PER_MS as f64) as usize,
        playing: false,
        link: link.clone(),
        stats: stats.clone(),
    };
    let ends = PipelineEnds {
        mic: mic_out,
        cable: cable_in,
        mic_rate: setup.mic.sample_rate,
        target_ms: setup.target_ms,
        link,
        stats,
    };
    (writer, ends, reader)
}

impl MicWriter {
    /// Mixes the channels to mono and puts the sound into the buffer.
    pub fn write(&mut self, interleaved: &[f32]) {
        self.stats.mic_callbacks.fetch_add(1, Relaxed);
        let mono = interleaved.chunks_exact(self.channels).map(|frame| {
            let sample = frame.iter().sum::<f32>() / frame.len() as f32;
            // Also false for NaN.
            if sample.abs() <= MAX_SAMPLE {
                sample
            } else {
                0.0
            }
        });
        let count = mono.len();
        if self.ring.push_iter(mono) < count {
            self.stats.overflows.fetch_add(1, Relaxed);
        }
    }
}

impl CableReader {
    /// Fills all channels with the same sound, or with silence if there is none.
    pub fn read(&mut self, interleaved: &mut [f32], now: Instant) {
        self.link.last_read_us.store(self.link.micros(now), Relaxed);
        self.stats.cable_callbacks.fetch_add(1, Relaxed);
        let wanted = interleaved.len() / self.channels;
        // Enough for this read and the target after it.
        let enough = wanted + self.target.next_multiple_of(FRAME_SIZE);
        let available = self.ring.occupied_len();
        let too_much = available > enough + MAX_EXTRA_MS * SAMPLES_PER_MS;

        if !self.playing && available < enough {
            interleaved.fill(0.0);
            return;
        }
        if self.playing && too_much {
            self.stats.dropped.fetch_add(1, Relaxed);
        }
        if !self.playing || too_much {
            // What is left after this read stays in whole frames, because frames is how
            // the sound comes and goes. A part of a frame would wait here forever and only
            // add delay. This leaves up to a frame more than needed, and `Pipeline` drops
            // that as soon as it has measured it.
            let rest = available - wanted;
            let keep = if too_much {
                enough - wanted + FRAME_SIZE
            } else {
                rest - rest % FRAME_SIZE
            };
            self.ring.skip(rest - keep);
            self.playing = true;
            self.link.starts.fetch_add(1, Relaxed);
        }

        // Mono first, then spread over the channels from the end.
        let (mono, _) = interleaved.split_at_mut(wanted);
        let got = self.ring.pop_slice(mono);
        mono[got..].fill(0.0);
        for i in (0..wanted).rev() {
            let sample = interleaved[i];
            interleaved[i * self.channels..][..self.channels].fill(sample);
        }
        if available < wanted {
            self.playing = false;
            self.stats.underruns.fetch_add(1, Relaxed);
        }
    }
}

/// Turns the sound of the microphone into frames of 48 kHz, corrects the clock drift and
/// removes the noise.
pub struct Pipeline {
    ends: PipelineEnds,
    resampler: Async<f32>,
    drift: DriftController,
    denoiser: Box<dyn Denoiser>,
    meter: Meter,
    input: Vec<f32>,
    /// The last known number of starts of the cable.
    starts: usize,
    /// Waiting sound during the first frames after a start.
    settling: Average,
    settling_frames_left: u32,
    /// Samples of the microphone that should be dropped.
    extra: usize,
    /// Waiting sound, measured at every step since the last frame.
    waiting: Average,
    waiting_for_report: Average,
    frames_since_report: u32,
}

#[derive(Default)]
struct Average {
    sum: f64,
    count: u32,
}

impl Average {
    fn push(&mut self, value: f64) {
        self.sum += value;
        self.count += 1;
    }

    fn take(&mut self) -> Option<f64> {
        let Self { sum, count } = std::mem::take(self);
        (count > 0).then(|| sum / f64::from(count))
    }
}

impl Pipeline {
    /// Call it on the processing thread: a denoiser cannot move between threads.
    pub fn new(ends: PipelineEnds, denoiser: Box<dyn Denoiser>) -> Result<Self> {
        let filter = SincInterpolationParameters::new(FILTER_LEN, WindowFunction::BlackmanHarris2);
        let resampler = Async::new_sinc(
            f64::from(SAMPLE_RATE) / f64::from(ends.mic_rate),
            1.0 + 2.0 * MAX_CORRECTION,
            &filter,
            FRAME_SIZE,
            1,
            FixedAsync::Output,
        )?;
        Ok(Self {
            input: vec![0.0; resampler.input_frames_max()],
            resampler,
            drift: DriftController::new(ends.target_ms),
            ends,
            denoiser,
            meter: Meter::default(),
            starts: 0,
            settling: Average::default(),
            settling_frames_left: 0,
            extra: 0,
            waiting: Average::default(),
            waiting_for_report: Average::default(),
            frames_since_report: 0,
        })
    }

    /// Processes one frame. `false` if there is not enough sound yet.
    /// Call it regularly, about every ms: the drift correction relies on that.
    pub fn step(&mut self, now: Instant) -> Result<bool> {
        self.extra -= self.ends.mic.skip(self.extra);
        let needed = self.resampler.input_frames_next();
        if self.ends.mic.occupied_len() < needed {
            let waiting_ms = self.waiting_ms(now);
            self.waiting.push(waiting_ms);
            self.waiting_for_report.push(waiting_ms);
            return Ok(false);
        }

        let input = &mut self.input[..needed];
        self.ends.mic.pop_slice(input);
        let mut frame: Frame = [0.0; FRAME_SIZE];
        self.resampler.process_into_buffer(
            &InterleavedSlice::new(input, 1, needed)?,
            &mut InterleavedSlice::new_mut(&mut frame, 1, FRAME_SIZE)?,
            None,
        )?;
        self.meter.push(&frame);

        let mut denoised: Frame = [0.0; FRAME_SIZE];
        self.denoiser.process(&frame, &mut denoised)?;
        if self.ends.cable.push_slice(&denoised) < FRAME_SIZE {
            self.ends.stats.overflows.fetch_add(1, Relaxed);
        }

        // Two frames in a row have no step without a frame between them.
        if let Some(waiting_ms) = self.waiting.take() {
            self.control_waiting(waiting_ms)?;
        }
        self.report();
        Ok(true)
    }

    fn control_waiting(&mut self, waiting_ms: f64) -> Result<()> {
        let starts = self.ends.link.starts.load(Relaxed);
        if starts != self.starts {
            // What was before has nothing to do with the clocks.
            self.starts = starts;
            self.drift.restart();
            self.settling = Average::default();
            self.settling_frames_left = SETTLING_FRAMES;
        } else if self.settling_frames_left > 0 {
            self.settling.push(waiting_ms);
            self.settling_frames_left -= 1;
            if self.settling_frames_left == 0 {
                let average_ms = self.settling.take().unwrap_or(waiting_ms);
                let extra_ms = (average_ms - self.ends.target_ms).max(0.0);
                self.extra = (extra_ms * f64::from(self.ends.mic_rate) / 1000.0) as usize;
            }
        } else if starts > 0 {
            let correction = self.drift.update(waiting_ms, FRAME_MS);
            self.resampler
                .set_resample_ratio_relative(correction, true)?;
            let ppm = (correction - 1.0) * 1e6;
            self.ends.stats.correction_ppm.set(ppm as f32);
        }
        Ok(())
    }

    /// All the sound that waits in both buffers, as if the cable took it evenly.
    ///
    /// Sometimes Windows skips a call, plays from its own buffer, and later asks for twice
    /// as much. Until then we have 10 ms too much and Windows has 10 ms too little. Nothing
    /// is wrong with the clocks, so the part that is overdue does not count.
    fn waiting_ms(&self, now: Instant) -> f64 {
        let link = &self.ends.link;
        let last_read_us = link.last_read_us.load(Relaxed);
        let since_read_ms = link.micros(now).saturating_sub(last_read_us) as f64 / 1000.0;
        // While the cable is not calling at all, there is nothing to even out.
        let since_read_ms = since_read_ms.min(MAX_OVERDUE_MS);
        // On average half of the usual pause has passed since the last call.
        let overdue_ms = since_read_ms - FRAME_MS / 2.0;

        let mic = self.ends.mic.occupied_len() as f64 * 1000.0 / f64::from(self.ends.mic_rate);
        let cable = self.ends.cable.occupied_len() as f64 / SAMPLES_PER_MS as f64;
        mic + cable - overdue_ms
    }

    fn report(&mut self) {
        self.frames_since_report += 1;
        if self.frames_since_report < FRAMES_PER_REPORT {
            return;
        }
        self.frames_since_report = 0;
        let stats = &self.ends.stats;
        stats.set_level(self.meter.take());
        if let Some(waiting_ms) = self.waiting_for_report.take() {
            stats.waiting_ms.set(waiting_ms as f32);
        }
    }
}
