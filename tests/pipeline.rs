//! Runs the whole way of the sound without any devices, on simulated clocks.

use std::sync::Arc;
use std::time::{Duration, Instant};

use tysha::audio::denoiser::Passthrough;
use tysha::audio::devices::Format;
use tysha::audio::meter::Level;
use tysha::audio::pipeline::{
    CableReader, Caller, MicWriter, PauseMeter, Pauses, Pipeline, Setup, Stats, connect,
};

const MS: i64 = 1_000_000;
const SECOND: i64 = 1000 * MS;
const MAX_PACKET_MS: usize = 30;
const TONE_HZ: usize = 1000;
const AMPLITUDE: f32 = 0.5;

#[derive(Clone, Copy)]
enum Skips {
    Never,
    EverySecond,
    /// For as many seconds every second call, then for as many seconds none.
    InTurns(i64),
    /// One call out of so many.
    Rarely(i64),
}

struct Simulation {
    stats: Arc<Stats>,
    writer: MicWriter,
    pipeline: Pipeline,
    reader: CableReader,
    mic: Format,
    /// How much faster the microphone is.
    drift_ppm: f64,
    packet_ms: usize,
    jitter_ms: f64,
    /// Whole periods of the tone and one packet more, so that a packet can start anywhere.
    tone: Vec<f32>,
    tone_period: usize,
    /// How many samples the microphone has recorded.
    recorded: usize,
    /// Broken values instead of the tone.
    broken: Option<f32>,
    mic_on: bool,
    processing_on: bool,
    packets: u64,
    next_packet: i64,
    now: i64,
    start: Instant,
    /// Sometimes Windows does not ask for sound, and asks for twice as much 10 ms later.
    skips: Skips,
    skipped: bool,
    seed: u32,
    /// What the cable got, one channel.
    heard: Vec<f32>,
    keep_heard: bool,
}

fn mono(sample_rate: u32) -> Format {
    Format {
        sample_rate,
        channels: 1,
    }
}

fn gcd(a: usize, b: usize) -> usize {
    if b == 0 { a } else { gcd(b, a % b) }
}

impl Simulation {
    fn new(mic: Format, target_ms: f64) -> Self {
        Self::with_stats(mic, target_ms, Arc::default())
    }

    fn with_stats(mic: Format, target_ms: f64, stats: Arc<Stats>) -> Self {
        assert_eq!(mic.channels, 1);
        let setup = Setup {
            mic,
            cable_channels: 2,
            target_ms,
        };
        let (writer, ends, reader) = connect(&setup, stats.clone());
        let rate = mic.sample_rate as usize;
        let step = std::f64::consts::TAU * TONE_HZ as f64 / rate as f64;
        let tone_period = rate / gcd(rate, TONE_HZ);
        Self {
            stats,
            writer,
            pipeline: Pipeline::new(ends, Box::new(Passthrough)).unwrap(),
            reader,
            mic,
            drift_ppm: 0.0,
            packet_ms: 10,
            jitter_ms: 3.0,
            tone_period,
            tone: (0..tone_period + rate * MAX_PACKET_MS / 1000)
                .map(|i| AMPLITUDE * (i as f64 * step).sin() as f32)
                .collect(),
            recorded: 0,
            broken: None,
            mic_on: true,
            processing_on: true,
            packets: 0,
            next_packet: 0,
            now: 0,
            start: Instant::now(),
            skips: Skips::Never,
            skipped: false,
            seed: 1,
            heard: Vec::new(),
            keep_heard: true,
        }
    }

    /// xorshift32
    fn jitter(&mut self) -> i64 {
        self.seed ^= self.seed << 13;
        self.seed ^= self.seed >> 17;
        self.seed ^= self.seed << 5;
        let share = f64::from(self.seed) / f64::from(u32::MAX) * 2.0 - 1.0;
        (share * self.jitter_ms * MS as f64) as i64
    }

    fn deliver_packet(&mut self) {
        let frames = self.mic.sample_rate as usize * self.packet_ms / 1000;
        let start = self.recorded % self.tone_period;
        let packet = &self.tone[start..start + frames];
        if self.mic_on {
            match self.broken {
                Some(broken) => self.writer.write(&vec![broken; frames]),
                None => self.writer.write(packet),
            }
        }
        self.recorded += frames;
        self.packets += 1;
        let period = (self.packet_ms as i64 * MS) as f64 / (1.0 + self.drift_ppm / 1e6);
        self.next_packet = (self.packets as f64 * period) as i64 + self.jitter();
    }

    /// Moves the time in steps of 1 ms, like the processing thread that wakes up every ms.
    fn run(&mut self, duration: i64) {
        let end = self.now + duration;
        let mut buffer = [0.0; 4 * 480];
        while self.now < end {
            self.now += MS;
            let now = self.start + Duration::from_nanos(self.now as u64);
            while self.next_packet <= self.now {
                self.deliver_packet();
            }
            if self.processing_on {
                while self.pipeline.step(now).unwrap() {}
            }
            if self.now % (10 * MS) == 0 {
                if !self.skipped && self.skips_now() {
                    self.skipped = true;
                    continue;
                }
                let samples = if self.skipped { 4 * 480 } else { 2 * 480 };
                self.skipped = false;
                self.reader.read(&mut buffer[..samples], now);
                if self.keep_heard {
                    self.heard.extend(buffer[..samples].iter().step_by(2));
                }
            }
        }
    }

    fn skips_now(&self) -> bool {
        match self.skips {
            Skips::Never => false,
            Skips::EverySecond => true,
            Skips::InTurns(seconds) => self.now / SECOND / seconds % 2 == 0,
            Skips::Rarely(calls) => self.now / (10 * MS) % calls == 0,
        }
    }

    fn run_and_listen(&mut self, duration: i64) -> Vec<f32> {
        self.heard.clear();
        self.run(duration);
        std::mem::take(&mut self.heard)
    }

    /// Underruns and everything that was thrown away.
    fn glitches(&self) -> (u64, u64) {
        let stats = &self.stats;
        (stats.underruns(), stats.dropped() + stats.overflows())
    }
}

/// A click is a jump that the tone itself cannot make.
fn assert_no_clicks(sound: &[f32]) {
    let largest_step = AMPLITUDE * std::f32::consts::TAU * TONE_HZ as f32 / 48_000.0;
    for (i, pair) in sound.windows(2).enumerate() {
        let step = (pair[1] - pair[0]).abs();
        assert!(step <= largest_step * 1.1, "a jump of {step} at sample {i}");
    }
}

fn rms_db(sound: &[f32]) -> f32 {
    10.0 * (sound.iter().map(|s| s * s).sum::<f32>() / sound.len() as f32).log10()
}

fn frequency(sound: &[f32]) -> f64 {
    let rising = sound.windows(2).filter(|w| w[0] < 0.0 && w[1] >= 0.0);
    rising.count() as f64 * 48_000.0 / sound.len() as f64
}

fn an_hour_with_drift(drift_ppm: f64) {
    const TARGET_MS: f64 = 20.0;
    let mut simulation = Simulation::new(mono(48_000), TARGET_MS);
    simulation.drift_ppm = drift_ppm;
    simulation.run(60 * SECOND);
    let after_start = simulation.glitches();
    assert_eq!(after_start, (0, 0));

    let mut last = simulation.heard.pop().unwrap();
    for second in 60..3600 {
        let mut sound = simulation.run_and_listen(SECOND);
        sound.insert(0, last);
        assert_no_clicks(&sound);
        last = sound[sound.len() - 1];

        let waiting_ms = f64::from(simulation.stats.waiting_ms());
        assert!(
            (waiting_ms - TARGET_MS).abs() <= 5.0,
            "{waiting_ms} ms waiting at second {second}"
        );
    }
    assert_eq!(simulation.glitches(), after_start);
    let correction_ppm = f64::from(simulation.stats.correction_ppm());
    assert!(
        (correction_ppm + drift_ppm).abs() <= 20.0,
        "{correction_ppm} ppm"
    );
}

#[test]
fn an_hour_with_a_fast_microphone() {
    an_hour_with_drift(100.0);
}

#[test]
fn an_hour_with_a_slow_microphone() {
    an_hour_with_drift(-100.0);
}

fn assert_keeps_the_pitch(sample_rate: u32) {
    let mut simulation = Simulation::new(mono(sample_rate), 20.0);
    simulation.drift_ppm = 100.0;
    simulation.run(60 * SECOND);
    let sound = simulation.run_and_listen(60 * SECOND);

    assert_eq!(simulation.glitches(), (0, 0));
    assert_no_clicks(&sound);
    let hz = frequency(&sound);
    assert!((hz - TONE_HZ as f64).abs() <= 1.0, "{hz} Hz");
    let change_db = rms_db(&sound) - 20.0 * (AMPLITUDE / 2f32.sqrt()).log10();
    assert!(change_db.abs() <= 0.5, "changed by {change_db} dB");
}

#[test]
fn microphone_of_8_khz_keeps_the_pitch() {
    assert_keeps_the_pitch(8_000);
}

#[test]
fn microphone_of_16_khz_keeps_the_pitch() {
    assert_keeps_the_pitch(16_000);
}

#[test]
fn microphone_of_44_1_khz_keeps_the_pitch() {
    assert_keeps_the_pitch(44_100);
}

#[test]
fn microphone_of_48_khz_keeps_the_pitch() {
    assert_keeps_the_pitch(48_000);
}

#[test]
fn microphone_of_96_khz_keeps_the_pitch() {
    assert_keeps_the_pitch(96_000);
}

/// Sends a constant value through and returns what comes out at the end.
fn send_constant(mic_frame: &[f32], cable_channels: u16) -> Vec<f32> {
    let setup = Setup {
        mic: Format {
            sample_rate: 48_000,
            channels: mic_frame.len() as u16,
        },
        cable_channels,
        target_ms: 20.0,
    };
    let (mut writer, ends, mut reader) = connect(&setup, Arc::default());
    let mut pipeline = Pipeline::new(ends, Box::new(Passthrough)).unwrap();
    let packet = mic_frame.repeat(480);
    let mut heard = vec![9.0; 480 * usize::from(cable_channels)];
    for _ in 0..50 {
        writer.write(&packet);
        while pipeline.step(Instant::now()).unwrap() {}
        reader.read(&mut heard, Instant::now());
    }
    heard
}

#[test]
fn stereo_becomes_mono() {
    for sample in send_constant(&[0.5, -0.1], 1) {
        assert!((sample - 0.2).abs() < 1e-3, "{sample}");
    }
}

#[test]
fn mono_goes_to_every_channel() {
    for channels in [1, 2, 8] {
        for sample in send_constant(&[0.3], channels) {
            assert!((sample - 0.3).abs() < 1e-3, "{sample}, {channels} channels");
        }
    }
}

#[test]
fn bluetooth_bursts_do_not_break_the_sound() {
    let mut simulation = Simulation::new(mono(16_000), 40.0);
    simulation.packet_ms = 30;
    simulation.drift_ppm = -100.0;
    simulation.run(600 * SECOND);

    assert_eq!(simulation.glitches(), (0, 0));
    let sound = &simulation.heard[48_000..];
    assert_no_clicks(sound);
    assert!(rms_db(sound) > -10.0);
}

#[test]
fn format_changes_while_running() {
    let stats = Arc::new(Stats::default());
    let mut underruns = 0;
    for sample_rate in [16_000, 8_000, 48_000] {
        let mut simulation = Simulation::with_stats(mono(sample_rate), 20.0, stats.clone());
        simulation.run(5 * SECOND);
        let sound = simulation.run_and_listen(5 * SECOND);
        let hz = frequency(&sound);
        assert!((hz - TONE_HZ as f64).abs() <= 1.0, "{hz} Hz");

        // The microphone disappears, so the old session runs dry.
        simulation.mic_on = false;
        simulation.run(SECOND);
        underruns += 1;
        assert_eq!(stats.underruns(), underruns);
    }
}

#[test]
fn silent_microphone_counts_one_underrun() {
    let mut simulation = Simulation::new(mono(48_000), 20.0);
    simulation.run(10 * SECOND);
    assert_eq!(simulation.glitches(), (0, 0));

    simulation.mic_on = false;
    simulation.run(SECOND);
    let silence = simulation.run_and_listen(4 * SECOND);
    assert!(silence.iter().all(|&s| s == 0.0));

    simulation.mic_on = true;
    simulation.run(SECOND);
    let sound = simulation.run_and_listen(10 * SECOND);
    assert_no_clicks(&sound);
    assert!(rms_db(&sound) > -10.0);
    assert_eq!(simulation.glitches(), (1, 0));
}

#[test]
fn long_stall_does_not_leave_a_delay() {
    let mut simulation = Simulation::new(mono(48_000), 20.0);
    simulation.run(60 * SECOND);
    simulation.processing_on = false;
    simulation.run(300 * MS);
    simulation.processing_on = true;
    simulation.run(SECOND);
    // The recovery itself may break the sound once more, but only in the first second.
    let glitches = simulation.glitches();
    assert!((1..=2).contains(&glitches.0), "{glitches:?}");
    assert!(glitches.1 > 0);

    simulation.run(SECOND);
    let waiting_ms = simulation.stats.waiting_ms();
    assert!((waiting_ms - 20.0).abs() <= 5.0, "{waiting_ms} ms waiting");
    let sound = simulation.run_and_listen(10 * SECOND);
    assert_no_clicks(&sound);
    assert_eq!(simulation.glitches(), glitches);
}

#[test]
fn broken_samples_do_not_stay() {
    for broken in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY, f32::MAX] {
        let mut simulation = Simulation::new(mono(48_000), 20.0);
        simulation.run(SECOND);
        simulation.broken = Some(broken);
        simulation.run(SECOND);
        simulation.broken = None;
        simulation.run(SECOND);

        assert!(simulation.heard.iter().all(|s| s.abs() <= 1.0));
        let sound = simulation.run_and_listen(SECOND);
        assert_no_clicks(&sound);
        assert!(rms_db(&sound) > -10.0);
        assert!(simulation.stats.level().peak_db > -7.0);
    }
}

#[test]
fn large_requests_of_the_cable_are_not_underruns() {
    // Windows asks for its whole buffer at the start, and that is more than a frame.
    let setup = Setup {
        mic: mono(48_000),
        cable_channels: 1,
        target_ms: 20.0,
    };
    let stats = Arc::new(Stats::default());
    let (mut writer, ends, mut reader) = connect(&setup, stats.clone());
    let mut pipeline = Pipeline::new(ends, Box::new(Passthrough)).unwrap();
    let mut started = false;
    for _ in 0..100 {
        writer.write(&[0.1; 480]);
        while pipeline.step(Instant::now()).unwrap() {}
        let mut request = vec![0.0; if started { 480 } else { 1056 }];
        reader.read(&mut request, Instant::now());
        started |= request.iter().any(|&s| s != 0.0);
    }

    assert!(started);
    assert_eq!((stats.underruns(), stats.dropped()), (0, 0));
}

#[test]
fn level_is_silence_before_any_sound() {
    assert_eq!(Stats::default().level(), Level::SILENCE);
}

/// Some microphones start with everything they have collected while opening. Nothing was
/// playing yet, so nobody can hear that a part of it is gone.
#[test]
fn burst_at_the_start_is_not_an_overrun() {
    let mut simulation = Simulation::new(mono(48_000), 20.0);
    simulation.writer.write(&[0.0; 150 * 48]);
    simulation.run(2 * SECOND);
    assert_eq!(simulation.glitches(), (0, 0));

    simulation.run(SECOND);
    let waiting_ms = simulation.stats.waiting_ms();
    assert!((waiting_ms - 20.0).abs() <= 5.0, "{waiting_ms} ms waiting");
}

/// Different causes, different counters.
#[test]
fn dropped_sound_and_full_buffers_are_counted_apart() {
    let mut simulation = Simulation::new(mono(48_000), 20.0);
    simulation.run(SECOND);
    // 60 ms at once: too much is waiting, but the buffers are not full.
    simulation.writer.write(&[0.0; 60 * 48]);
    simulation.run(100 * MS);
    assert_eq!(simulation.stats.dropped(), 1);
    assert_eq!(simulation.stats.overflows(), 0);

    // More than the whole buffer of the microphone.
    simulation.run(SECOND);
    simulation.writer.write(&[0.0; 250 * 48]);
    assert_eq!(simulation.stats.dropped(), 1);
    assert_eq!(simulation.stats.overflows(), 1);
    assert_eq!(simulation.stats.xruns(), 0);
}

#[test]
fn longest_pause_of_every_thread_is_kept() {
    let stats = Arc::new(Stats::default());
    let start = Instant::now();
    let call = |meter: &mut PauseMeter, ms: &[u64]| {
        for &ms in ms {
            meter.call(start + Duration::from_millis(ms));
        }
    };
    let [mut mic, mut cable, mut processing] = [Caller::Mic, Caller::Cable, Caller::Processing]
        .map(|caller| PauseMeter::new(caller, stats.clone()));
    // The first call has nothing to be compared with.
    call(&mut mic, &[1000, 1010, 1035, 1045]);
    call(&mut cable, &[0, 10, 21]);
    call(&mut processing, &[5]);
    let pauses = stats.take_pauses();
    assert_eq!(
        pauses,
        Pauses {
            mic_ms: 25.0,
            cable_ms: 11.0,
            processing_ms: 0.0
        }
    );

    // Taking starts over, but the time of the last call is not forgotten.
    call(&mut mic, &[1057]);
    call(&mut processing, &[7]);
    let later = stats.take_pauses();
    assert_eq!(
        (later.mic_ms, later.cable_ms, later.processing_ms),
        (12.0, 0.0, 2.0)
    );
    assert_eq!(later.max(pauses).mic_ms, 25.0);
}

/// When Windows skips a call, it plays from its own buffer. No sound is lost or added, so
/// there is nothing to correct.
fn assert_steady_with_skips(skips: Skips) {
    let mut simulation = Simulation::new(mono(48_000), 20.0);
    simulation.skips = skips;
    simulation.drift_ppm = 50.0;
    simulation.run(60 * SECOND);
    assert_eq!(simulation.glitches(), (0, 0));
    let (mut furthest_ms, mut strongest_ppm) = (0f32, 0f32);
    for _ in 60..180 {
        let sound = simulation.run_and_listen(SECOND);
        assert_no_clicks(&sound);
        let stats = &simulation.stats;
        furthest_ms = furthest_ms.max((stats.waiting_ms() - 20.0).abs());
        strongest_ppm = strongest_ppm.max((stats.correction_ppm() + 50.0).abs());
    }
    println!("{furthest_ms} ms from the target, {strongest_ppm} ppm from the drift");
    assert_eq!(simulation.glitches(), (0, 0));
    assert!(furthest_ms <= 2.0, "{furthest_ms} ms from the target");
    assert!(strongest_ppm <= 100.0, "{strongest_ppm} ppm from the drift");
}

#[test]
fn skipped_calls_in_turns_do_not_disturb() {
    assert_steady_with_skips(Skips::InTurns(3));
}

/// The longer a turn, the more time the correction has to follow a false alarm.
#[test]
fn long_turns_of_skipped_calls_do_not_disturb() {
    assert_steady_with_skips(Skips::InTurns(15));
}

#[test]
fn rare_skipped_calls_do_not_disturb() {
    assert_steady_with_skips(Skips::Rarely(70));
}

#[test]
fn constantly_skipped_calls_do_not_disturb() {
    assert_steady_with_skips(Skips::EverySecond);
}

#[test]
fn callbacks_are_counted() {
    let mut simulation = Simulation::new(mono(48_000), 20.0);
    simulation.mic_on = false;
    simulation.run(SECOND);
    assert_eq!(simulation.stats.callbacks(), [0, 100]);
}
