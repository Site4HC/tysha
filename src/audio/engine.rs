//! Connects the microphone, the processing thread and the cable.

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};
use std::{fmt, io};

use anyhow::{Context, Result, anyhow};
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{BufferSize, Device, ErrorKind, Stream, StreamConfig};

use super::SAMPLE_RATE;
use super::denoiser::Denoiser;
use super::devices::{self, DeviceInfo, Direction, Format, find_cable_input, pick_microphone};
use super::meter::Level;
use super::pipeline::{Caller, PauseMeter, Pauses, Pipeline, PipelineEnds, Setup, Stats, connect};
use super::priority::AudioPriority;
use crate::logging::MinuteReport;

pub const DEFAULT_TARGET_MS: f64 = 20.0;

/// How long the processing thread sleeps when there is nothing to do.
const POLL: Duration = Duration::from_millis(1);
/// Attempts to open the devices are never closer than this.
const RETRY: Duration = Duration::from_secs(2);
/// A driver can stop without any error. Devices call back about every 10 ms, so after this
/// long without a call something is wrong.
const SILENCE_LIMIT: Duration = Duration::from_secs(2);
/// The same for the first call after opening.
const START_LIMIT: Duration = Duration::from_secs(5);

/// How often the engine looks after the devices.
const CHECK: Duration = Duration::from_millis(100);

/// Creates the denoiser on the thread that will use it, because it cannot move.
pub type DenoiserFactory = Arc<dyn Fn() -> Result<Box<dyn Denoiser>> + Send + Sync>;

#[derive(Clone, Debug, PartialEq)]
pub struct EngineOptions {
    /// A part of the name of the microphone. Without it the default one is used.
    pub mic: Option<String>,
    /// How much sound waits in the buffers on average.
    pub target_ms: f64,
    /// Size of the output buffer of Windows in frames, or whatever Windows likes best.
    pub cable_buffer: Option<u32>,
}

impl Default for EngineOptions {
    fn default() -> Self {
        Self {
            mic: None,
            target_ms: DEFAULT_TARGET_MS,
            cable_buffer: None,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum State {
    Waiting {
        reason: String,
    },
    Running {
        mic: String,
        format: Format,
        /// The virtual default microphone that was skipped.
        instead_of: Option<String>,
    },
}

impl State {
    fn starting() -> Self {
        Self::Waiting {
            reason: "starting".into(),
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Status {
    pub state: State,
    pub level: Level,
    pub waiting_ms: f32,
    pub correction_ppm: f32,
    pub underruns: u64,
    /// What went wrong and where, see `Stats`.
    pub dropped: u64,
    pub overflows: u64,
    pub xruns: u64,
    /// The longest pauses since the last call of `status`.
    pub pauses: Pauses,
    pub reconnects: u64,
    /// The sound works, but may break when the processor is busy.
    pub low_priority: bool,
}

impl fmt::Display for State {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Waiting { reason } => write!(f, "waiting: {reason}"),
            Self::Running {
                mic,
                format,
                instead_of,
            } => {
                write!(f, "microphone: {mic}, {format}")?;
                if let Some(default) = instead_of {
                    write!(f, " ({default} is the default, but it is virtual)")?;
                }
                Ok(())
            }
        }
    }
}

/// Everything except the state, in one line.
impl fmt::Display for Status {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "rms={:.1} peak={:.1} dBFS waiting={:.1}ms drift={:+.0}ppm \
             underruns={} dropped={} overflows={} xruns={} reconnects={} \
             pauses mic={:.1} cable={:.1} processing={:.1}ms",
            self.level.rms_db,
            self.level.peak_db,
            self.waiting_ms,
            // The sound is used up as much faster as the clock of the microphone is fast.
            -self.correction_ppm,
            self.underruns,
            self.dropped,
            self.overflows,
            self.xruns,
            self.reconnects,
            self.pauses.mic_ms,
            self.pauses.cable_ms,
            self.pauses.processing_ms
        )
    }
}

/// Works until it is dropped, whatever happens to the devices.
pub struct Engine {
    shared: Arc<Mutex<Shared>>,
    stats: Arc<Stats>,
    stop: Option<Sender<()>>,
    thread: Option<JoinHandle<()>>,
}

/// What the thread of the engine tells to `Engine::status`.
struct Shared {
    state: State,
    reconnects: u64,
    /// Since the last call of `status`.
    pauses: Pauses,
}

impl Engine {
    pub fn start(options: EngineOptions, new_denoiser: DenoiserFactory) -> Self {
        let shared = Arc::new(Mutex::new(Shared {
            state: State::starting(),
            reconnects: 0,
            pauses: Pauses::default(),
        }));
        let stats = Arc::<Stats>::default();
        let (stop, stopped) = mpsc::channel();
        let thread = {
            let (shared, stats) = (shared.clone(), stats.clone());
            let mut supervisor = Supervisor::new(SoundDevices {
                options,
                new_denoiser,
                stats: stats.clone(),
            });
            thread::spawn(move || {
                let start = Instant::now();
                let mut journal = Journal::default();
                loop {
                    let now = start.elapsed();
                    supervisor.tick(now);
                    let pauses = stats.take_pauses();
                    let (state, reconnects) = (&supervisor.state, supervisor.reconnects);
                    {
                        let mut shared = shared.lock().unwrap_or_else(PoisonError::into_inner);
                        shared.state = state.clone();
                        shared.reconnects = reconnects;
                        shared.pauses = shared.pauses.max(pauses);
                    }
                    journal.write(now, &stats, state, reconnects, pauses);
                    if stopped.recv_timeout(CHECK) != Err(RecvTimeoutError::Timeout) {
                        return;
                    }
                }
            })
        };
        Self {
            shared,
            stats,
            stop: Some(stop),
            thread: Some(thread),
        }
    }

    pub fn status(&self) -> Status {
        let mut shared = self.shared.lock().unwrap_or_else(PoisonError::into_inner);
        let pauses = std::mem::take(&mut shared.pauses);
        Status::new(&self.stats, shared.state.clone(), shared.reconnects, pauses)
    }
}

impl Status {
    fn new(stats: &Stats, state: State, reconnects: u64, pauses: Pauses) -> Self {
        Self {
            state,
            reconnects,
            pauses,
            level: stats.level(),
            waiting_ms: stats.waiting_ms(),
            correction_ppm: stats.correction_ppm(),
            underruns: stats.underruns(),
            dropped: stats.dropped(),
            overflows: stats.overflows(),
            xruns: stats.xruns(),
            low_priority: stats.low_priority(),
        }
    }
}

/// Decides what goes to the log. Works on the thread of the engine, never in a callback.
#[derive(Default)]
struct Journal {
    report: MinuteReport,
    /// Since the last line of the report.
    pauses: Pauses,
    state: Option<State>,
    low_priority: bool,
}

impl Journal {
    fn write(
        &mut self,
        now: Duration,
        stats: &Stats,
        state: &State,
        reconnects: u64,
        pauses: Pauses,
    ) {
        if self.state.as_ref() != Some(state) {
            tracing::info!("{state}");
            self.state = Some(state.clone());
        }
        if stats.low_priority() && !self.low_priority {
            tracing::warn!("Windows refused the audio priority, the sound may break");
        }
        self.low_priority = stats.low_priority();

        self.pauses = self.pauses.max(pauses);
        let since_last_line = self.pauses;
        let status = || Status::new(stats, state.clone(), reconnects, since_last_line);
        if let Some(line) = self.report.line(now, status) {
            tracing::info!("{line}");
            self.pauses = Pauses::default();
        }
    }
}

impl Drop for Engine {
    fn drop(&mut self) {
        // The thread notices that the other end of the channel is gone.
        self.stop.take();
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// Both devices and the processing thread, from opening to the first problem.
struct Session {
    state: State,
    problems: Receiver<String>,
    // The streams go first, so that nothing waits for a thread that has already stopped.
    _streams: [Stream; 2],
    _worker: Worker,
}

impl Session {
    fn open(
        options: &EngineOptions,
        new_denoiser: &DenoiserFactory,
        stats: &Arc<Stats>,
    ) -> Result<Self> {
        let devices = devices::list()?;
        let choice = choose(&devices, options)?;
        let mic_format = choice.setup.mic;
        let cable_format = Format {
            sample_rate: SAMPLE_RATE,
            channels: choice.setup.cable_channels,
        };
        stats.set_low_priority(false);
        let (mut writer, ends, mut reader) = connect(&choice.setup, stats.clone());
        let (error_sender, problems) = mpsc::channel();
        let worker = Worker::start(
            ends,
            new_denoiser.clone(),
            error_sender.clone(),
            stats.clone(),
        )?;

        // The threads of the callbacks belong to cpal, so only the callbacks themselves can
        // ask for the priority. They do it once, before their first sound.
        let mut mic_pauses = PauseMeter::new(Caller::Mic, stats.clone());
        let mut cable_pauses = PauseMeter::new(Caller::Cable, stats.clone());
        let (mut mic_priority, mic_stats) = (None, stats.clone());
        let (mut cable_priority, cable_stats) = (None, stats.clone());
        let mic_stream = open_device(choice.mic)?.build_input_stream(
            stream_config(mic_format, None),
            move |sound: &[f32], _: &_| {
                mic_priority
                    .get_or_insert_with(|| raise_priority(&mic_stats, AudioPriority::raise));
                mic_pauses.call(Instant::now());
                writer.write(sound);
            },
            on_error(stats, &error_sender, "microphone"),
            None,
        );
        let mic_stream =
            mic_stream.map_err(|error| explain_microphone(&choice.mic.name, &error.to_string()))?;
        let cable_stream = open_device(choice.cable)?.build_output_stream(
            stream_config(cable_format, options.cable_buffer),
            move |sound: &mut [f32], _: &_| {
                cable_priority
                    .get_or_insert_with(|| raise_priority(&cable_stats, AudioPriority::raise));
                let now = Instant::now();
                cable_pauses.call(now);
                reader.read(sound, now);
            },
            on_error(stats, &error_sender, "CABLE Input"),
            None,
        )?;
        cable_stream.play()?;
        mic_stream.play()?;

        Ok(Self {
            state: choice.state(),
            problems,
            _streams: [mic_stream, cable_stream],
            _worker: worker,
        })
    }
}

/// Which devices to open and how.
struct Choice<'a> {
    mic: &'a DeviceInfo,
    instead_of: Option<&'a DeviceInfo>,
    cable: &'a DeviceInfo,
    setup: Setup,
}

fn choose<'a>(devices: &'a [DeviceInfo], options: &EngineOptions) -> Result<Choice<'a>> {
    let picked = pick_microphone(devices, options.mic.as_deref())?;
    let cable = find_cable_input(devices)
        .context("no CABLE Input, install VB-Cable from https://vb-audio.com/Cable/")?;
    Ok(Choice {
        mic: picked.mic,
        instead_of: picked.instead_of,
        cable,
        setup: Setup {
            mic: known_format(picked.mic)?,
            cable_channels: known_format(cable)?.channels,
            target_ms: options.target_ms,
        },
    })
}

impl Choice<'_> {
    fn state(&self) -> State {
        State::Running {
            mic: self.mic.name.clone(),
            format: self.setup.mic,
            instead_of: self.instead_of.map(|default| default.name.clone()),
        }
    }
}

/// The same refusal in the two ways that Windows tells it.
const ACCESS_DENIED: [&str; 2] = ["(os error 5)", "(os error -2147024891)"];

/// Turns an error of Windows into something that a person can act on.
fn explain_microphone(name: &str, error: &str) -> anyhow::Error {
    // The text of the error is in the language of Windows, the number is not.
    if ACCESS_DENIED.iter().any(|code| error.contains(code)) {
        return anyhow!(
            "Windows does not let programs use the microphone. Open Settings > Privacy & \
             security > Microphone and turn on \"Microphone access\" and \"Let desktop apps \
             access your microphone\". To get there quickly, press Win+R and enter \
             ms-settings:privacy-microphone. Tysha will go on by itself. ({name}: {error})"
        );
    }
    anyhow!("cannot open {name}: {error}")
}

pub(super) fn known_format(device: &DeviceInfo) -> Result<Format> {
    let format = device.format.as_ref();
    format.copied().map_err(|error| match device.direction {
        Direction::Input => explain_microphone(&device.name, error),
        Direction::Output => anyhow!("cannot open {}: {error}", device.name),
    })
}

/// Only by ID. Windows moves streams of "the default device" to the new default by itself,
/// and that may be CABLE Output.
pub(super) fn open_device(info: &DeviceInfo) -> Result<Device> {
    cpal::default_host()
        .device_by_id(&info.id.parse()?)
        .with_context(|| format!("{} is gone", info.name))
}

pub(super) fn stream_config(format: Format, buffer: Option<u32>) -> StreamConfig {
    StreamConfig {
        channels: format.channels,
        sample_rate: format.sample_rate,
        buffer_size: buffer.map_or(BufferSize::Default, BufferSize::Fixed),
    }
}

/// `Xrun` means that Windows has dropped some sound of the microphone. Some drivers say so
/// even before the first sound, when nothing could be lost yet. After any other error the
/// stream is over, so a message does not disturb the sound.
fn on_error(
    stats: &Arc<Stats>,
    errors: &Sender<String>,
    device: &'static str,
) -> impl FnMut(cpal::Error) + Send + 'static {
    let (stats, errors) = (stats.clone(), errors.clone());
    let [calls_before, _] = stats.callbacks();
    move |error| match error.kind() {
        ErrorKind::Xrun => {
            if stats.callbacks()[0] > calls_before {
                stats.count_xrun();
            }
        }
        _ => {
            let _ = errors.send(format!("{device}: {error}"));
        }
    }
}

/// The sound goes on without the priority, but it may break when the processor is busy.
fn raise_priority(
    stats: &Stats,
    raise: impl FnOnce() -> io::Result<AudioPriority>,
) -> Option<AudioPriority> {
    let priority = raise().ok();
    if priority.is_none() {
        stats.set_low_priority(true);
    }
    priority
}

/// The processing thread. Stops when dropped.
struct Worker {
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl Worker {
    /// Returns when the denoiser is ready, because loading the model takes a while.
    fn start(
        ends: PipelineEnds,
        new_denoiser: DenoiserFactory,
        errors: Sender<String>,
        stats: Arc<Stats>,
    ) -> Result<Self> {
        let stop = Arc::<AtomicBool>::default();
        let (ready_sender, ready) = mpsc::channel();
        let thread = {
            let stop = stop.clone();
            thread::Builder::new()
                .name("tysha-audio".into())
                .spawn(move || {
                    let _report = ReportStop(errors.clone());
                    let pipeline = new_denoiser().and_then(|d| Pipeline::new(ends, d));
                    let mut pipeline = match pipeline {
                        Ok(pipeline) => pipeline,
                        Err(error) => return drop(ready_sender.send(Err(error))),
                    };
                    let _priority = raise_priority(&stats, AudioPriority::raise);
                    let _ = ready_sender.send(Ok(()));
                    let mut pauses = PauseMeter::new(Caller::Processing, stats);
                    if let Err(error) = process(&mut pipeline, &mut pauses, &stop) {
                        let _ = errors.send(format!("processing: {error:#}"));
                    }
                })?
        };
        let worker = Self {
            stop,
            thread: Some(thread),
        };
        ready
            .recv()
            .map_err(|_| anyhow!("the processing thread has crashed"))??;
        Ok(worker)
    }
}

/// Tells that the processing thread is over, even after a panic. The callbacks go on
/// without it, so nothing else would show that there is no sound any more.
struct ReportStop(Sender<String>);

impl Drop for ReportStop {
    fn drop(&mut self) {
        let _ = self.0.send("the processing thread has stopped".into());
    }
}

fn process(pipeline: &mut Pipeline, pauses: &mut PauseMeter, stop: &AtomicBool) -> Result<()> {
    while !stop.load(Relaxed) {
        let now = Instant::now();
        pauses.call(now);
        while pipeline.step(now)? {}
        thread::sleep(POLL);
    }
    Ok(())
}

impl Drop for Worker {
    fn drop(&mut self) {
        self.stop.store(true, Relaxed);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// Something that can be opened again after a problem.
trait Backend {
    type Session;

    fn open(&mut self) -> Result<Self::Session>;
    fn state(&self, session: &Self::Session) -> State;
    /// Why the session cannot go on, if it cannot.
    fn problem(&self, session: &Self::Session) -> Option<String>;
    /// How many times the microphone and the cable have called back.
    fn callbacks(&self, session: &Self::Session) -> [u64; 2];
}

/// Opens a real `Session`.
struct SoundDevices {
    options: EngineOptions,
    new_denoiser: DenoiserFactory,
    stats: Arc<Stats>,
}

impl Backend for SoundDevices {
    type Session = Session;

    fn open(&mut self) -> Result<Session> {
        Session::open(&self.options, &self.new_denoiser, &self.stats)
    }

    fn state(&self, session: &Session) -> State {
        session.state.clone()
    }

    fn problem(&self, session: &Session) -> Option<String> {
        session.problems.try_recv().ok()
    }

    fn callbacks(&self, _: &Session) -> [u64; 2] {
        self.stats.callbacks()
    }
}

/// Keeps a session open.
struct Supervisor<B: Backend> {
    backend: B,
    session: Option<B::Session>,
    state: State,
    reconnects: u64,
    has_worked: bool,
    /// Both devices of this session have called back.
    has_sound: bool,
    next_attempt: Duration,
    watched: [Watched; 2],
}

/// The last sign of life of one device.
#[derive(Clone, Copy, Default)]
struct Watched {
    callbacks: u64,
    /// `None` until the first look after opening.
    since: Option<Duration>,
    has_called: bool,
}

impl Watched {
    /// Notes new calls. `true` if there have been none for too long.
    fn is_silent(&mut self, callbacks: u64, now: Duration) -> bool {
        if self.callbacks != callbacks {
            self.callbacks = callbacks;
            self.since = Some(now);
            self.has_called = true;
        }
        let limit = if self.has_called {
            SILENCE_LIMIT
        } else {
            START_LIMIT
        };
        now - *self.since.get_or_insert(now) >= limit
    }
}

impl<B: Backend> Supervisor<B> {
    fn new(backend: B) -> Self {
        Self {
            backend,
            session: None,
            state: State::starting(),
            reconnects: 0,
            has_worked: false,
            has_sound: false,
            next_attempt: Duration::ZERO,
            watched: Default::default(),
        }
    }

    /// Call it often. `now` is the time since any fixed moment.
    fn tick(&mut self, now: Duration) {
        if self.session.is_some() {
            let Some(reason) = self.problem(now) else {
                return self.notice_sound();
            };
            tracing::warn!("lost the sound: {reason}");
            self.session = None;
            self.state = State::Waiting { reason };
        }
        if now < self.next_attempt {
            return;
        }
        self.next_attempt = now + RETRY;

        // cpal panics if a device disappears while it is being asked about.
        let opened = catch_unwind(AssertUnwindSafe(|| self.backend.open()));
        match opened.unwrap_or_else(|_| Err(anyhow!("opening the devices has crashed"))) {
            Ok(session) => {
                // The state stays `Waiting` until there is sound, see `notice_sound`.
                self.watched = self.backend.callbacks(&session).map(|callbacks| Watched {
                    callbacks,
                    ..Watched::default()
                });
                self.has_sound = false;
                self.session = Some(session);
            }
            Err(error) => {
                self.state = State::Waiting {
                    reason: format!("{error:#}"),
                };
            }
        }
    }

    /// A device can open without any error and never give or take sound, so opening alone
    /// is not a success.
    fn notice_sound(&mut self) {
        if let Some(session) = &self.session
            && !self.has_sound
            && self.watched.iter().all(|watched| watched.has_called)
        {
            self.has_sound = true;
            self.state = self.backend.state(session);
            self.reconnects += u64::from(self.has_worked);
            self.has_worked = true;
        }
    }

    fn problem(&mut self, now: Duration) -> Option<String> {
        let session = self.session.as_ref()?;
        if let Some(problem) = self.backend.problem(session) {
            return Some(problem);
        }
        let [mic, cable] = self.backend.callbacks(session);
        let mic = self.watched[0].is_silent(mic, now);
        let cable = self.watched[1].is_silent(cable, now);
        if mic {
            Some("the microphone has stopped without any error".into())
        } else if cable {
            Some("CABLE Input has stopped without any error".into())
        } else {
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::audio::denoiser::Passthrough;
    use crate::audio::framer::{FRAME_SIZE, Frame};
    use crate::audio::pipeline::MicWriter;

    const REALTEK: &str = "Microphone Array (Realtek(R) Audio)";
    const L80: &str = "Microphone (L80PRO)";
    const CABLE: &str = "CABLE Input (VB-Audio Virtual Cable)";

    fn device(name: &str, sample_rate: u32) -> DeviceInfo {
        let is_cable = name == CABLE;
        DeviceInfo {
            id: name.into(),
            name: name.into(),
            driver: if is_cable {
                "VB-Audio Virtual Cable"
            } else {
                ""
            }
            .into(),
            direction: if is_cable {
                Direction::Output
            } else {
                Direction::Input
            },
            format: Ok(Format {
                sample_rate,
                channels: 1,
            }),
            is_default: false,
        }
    }

    /// Chooses devices like the real one, but opens nothing.
    struct FakeBackend {
        options: EngineOptions,
        devices: Vec<DeviceInfo>,
        panics: bool,
        now: Duration,
        attempts: Vec<Duration>,
        problem: Option<String>,
        callbacks: [u64; 2],
    }

    impl Backend for FakeBackend {
        type Session = State;

        fn open(&mut self) -> Result<State> {
            self.attempts.push(self.now);
            assert!(!self.panics, "a panic inside cpal");
            let choice = choose(&self.devices, &self.options)?;
            self.problem = None;
            Ok(choice.state())
        }

        fn state(&self, session: &State) -> State {
            session.clone()
        }

        fn problem(&self, _: &State) -> Option<String> {
            self.problem.clone()
        }

        fn callbacks(&self, _: &State) -> [u64; 2] {
            self.callbacks
        }
    }

    impl Supervisor<FakeBackend> {
        fn fake(mic: Option<&str>, devices: &[DeviceInfo]) -> Self {
            Self::new(FakeBackend {
                options: EngineOptions {
                    mic: mic.map(Into::into),
                    ..EngineOptions::default()
                },
                devices: devices.into(),
                panics: false,
                now: Duration::ZERO,
                attempts: Vec::new(),
                problem: None,
                callbacks: [0; 2],
            })
        }

        /// Ticks every 100 ms, like the engine. `calling` tells which device calls back.
        fn run_with(&mut self, ms: u64, calling: [bool; 2]) {
            for _ in 0..ms / 100 {
                self.tick(self.backend.now);
                self.backend.now += CHECK;
                for (count, calling) in self.backend.callbacks.iter_mut().zip(calling) {
                    *count += if calling { 10 } else { 0 };
                }
            }
        }

        fn run(&mut self, ms: u64) {
            self.run_with(ms, [true; 2]);
        }

        /// The device is unplugged.
        fn lose(&mut self, name: &str) {
            self.backend.devices.retain(|device| device.name != name);
            self.backend.problem = Some(format!("{name}: unplugged"));
        }

        fn attempts_ms(&mut self) -> Vec<u128> {
            let attempts = std::mem::take(&mut self.backend.attempts);
            attempts.iter().map(Duration::as_millis).collect()
        }

        fn running(&self) -> Option<(&str, u32)> {
            match &self.state {
                State::Running { mic, format, .. } => Some((mic, format.sample_rate)),
                State::Waiting { .. } => None,
            }
        }

        fn reason(&self) -> &str {
            match &self.state {
                State::Waiting { reason } => reason,
                State::Running { mic, .. } => panic!("running with {mic}"),
            }
        }
    }

    #[test]
    fn opens_once_while_everything_works() {
        let devices = [device(REALTEK, 48_000), device(CABLE, 48_000)];
        let mut supervisor = Supervisor::fake(None, &devices);
        supervisor.run(60_000);

        assert_eq!(supervisor.attempts_ms(), [0]);
        assert_eq!(supervisor.running(), Some((REALTEK, 48_000)));
        assert_eq!(supervisor.reconnects, 0);
    }

    #[test]
    fn retries_every_two_seconds() {
        let mic = device(REALTEK, 48_000);
        let mut supervisor = Supervisor::fake(None, &[mic.clone(), device(CABLE, 48_000)]);
        supervisor.run(10_000);
        supervisor.attempts_ms();

        // At once, then every 2 s.
        supervisor.lose(REALTEK);
        supervisor.run(7_000);
        assert_eq!(supervisor.attempts_ms(), [10_000, 12_000, 14_000, 16_000]);
        assert_eq!(supervisor.reason(), "there is no real microphone");

        supervisor.backend.devices.push(mic);
        supervisor.run(10_000);
        assert_eq!(supervisor.attempts_ms(), [18_000]);
        assert_eq!(supervisor.running(), Some((REALTEK, 48_000)));
        assert_eq!(supervisor.reconnects, 1);
    }

    #[test]
    fn flapping_device_is_not_opened_more_often() {
        let devices = [device(REALTEK, 48_000), device(CABLE, 48_000)];
        let mut supervisor = Supervisor::fake(None, &devices);
        for _ in 0..60 {
            supervisor.backend.problem = Some("broken again".into());
            supervisor.run(100);
        }
        assert_eq!(supervisor.attempts_ms(), [0, 2_000, 4_000]);
    }

    #[test]
    fn reads_the_format_again() {
        let mut supervisor = Supervisor::fake(None, &[device(L80, 16_000), device(CABLE, 48_000)]);
        supervisor.run(5_000);
        assert_eq!(supervisor.running(), Some((L80, 16_000)));

        supervisor.lose(L80);
        supervisor.run(5_000);
        assert_eq!(supervisor.running(), None);
        supervisor.backend.devices.push(device(L80, 8_000));
        supervisor.run(2_000);
        assert_eq!(supervisor.running(), Some((L80, 8_000)));
    }

    #[test]
    fn silent_driver_is_reopened() {
        for calling in [[false, true], [true, false]] {
            let devices = [device(REALTEK, 48_000), device(CABLE, 48_000)];
            let mut supervisor = Supervisor::fake(None, &devices);
            supervisor.run(10_000);
            supervisor.attempts_ms();

            supervisor.run_with(1_900, calling);
            assert_eq!(supervisor.attempts_ms(), []);
            supervisor.run_with(400, calling);
            assert_eq!(supervisor.attempts_ms().len(), 1);
            supervisor.run(10_000);
            assert_eq!(supervisor.attempts_ms(), []);
            assert_eq!(supervisor.reconnects, 1);
        }
    }

    /// A Bluetooth microphone needs a few seconds to switch on.
    #[test]
    fn slow_start_is_not_silence() {
        let devices = [device(L80, 16_000), device(CABLE, 48_000)];
        let mut supervisor = Supervisor::fake(None, &devices);
        supervisor.run_with(4_000, [false, true]);
        supervisor.run(10_000);
        assert_eq!(supervisor.attempts_ms(), [0]);

        let mut supervisor = Supervisor::fake(None, &devices);
        supervisor.run_with(6_000, [false, true]);
        // Counted from the first look after opening.
        assert_eq!(supervisor.attempts_ms(), [0, 5_100]);
    }

    #[test]
    fn waits_for_the_chosen_microphone() {
        let devices = [
            device(REALTEK, 48_000),
            device(L80, 48_000),
            device(CABLE, 48_000),
        ];
        let mut supervisor = Supervisor::fake(Some("l80"), &devices);
        supervisor.run(1_000);
        supervisor.lose(L80);
        supervisor.run(60_000);
        assert_eq!(supervisor.reason(), "there is no such microphone");

        supervisor.backend.devices.push(device(L80, 48_000));
        supervisor.run(2_000);
        assert_eq!(supervisor.running(), Some((L80, 48_000)));
    }

    #[test]
    fn forbidden_microphone_tells_why_and_is_tried_again() {
        let mut mic = device(REALTEK, 48_000);
        mic.format = Err("Access is denied. (os error 5)".into());
        let mut supervisor = Supervisor::fake(None, &[mic, device(CABLE, 48_000)]);
        supervisor.run(5_000);
        assert_eq!(supervisor.attempts_ms(), [0, 2_000, 4_000]);
        assert!(supervisor.reason().contains("Access is denied"));
        assert!(supervisor.reason().contains("Privacy"));

        supervisor.backend.devices[0] = device(REALTEK, 48_000);
        supervisor.run(3_000);
        assert_eq!(supervisor.running(), Some((REALTEK, 48_000)));
    }

    #[test]
    fn denied_access_is_explained() {
        for code in ["-2147024891", "5"] {
            let error =
                format!("Failed to initialize audio client: Access is denied. (os error {code})");
            let text = explain_microphone(REALTEK, &error).to_string();
            assert!(text.starts_with("Windows does not let programs use the microphone"));
            assert!(text.contains("Let desktop apps access your microphone"));
            assert!(text.contains("ms-settings:privacy-microphone"));
        }

        // Another problem must not send the person to the wrong place.
        let text = explain_microphone(REALTEK, "the device is busy (os error 55)").to_string();
        assert_eq!(
            text,
            format!("cannot open {REALTEK}: the device is busy (os error 55)")
        );
    }

    /// Opening proves nothing: some devices open and then give no sound.
    #[test]
    fn running_means_that_both_devices_call_back() {
        let devices = [device(L80, 48_000), device(CABLE, 48_000)];
        let mut supervisor = Supervisor::fake(None, &devices);
        for _ in 0..300 {
            supervisor.run_with(100, [false, true]);
            assert_eq!(supervisor.running(), None);
        }
        assert!(supervisor.reason().contains("microphone has stopped"));
        assert_eq!(supervisor.reconnects, 0);

        supervisor.run(6_000);
        assert_eq!(supervisor.running(), Some((L80, 48_000)));
        assert_eq!(supervisor.reconnects, 0);

        // A short loss is visible too, otherwise nobody would know about it.
        supervisor.backend.problem = Some("unplugged".into());
        supervisor.run(100);
        assert_eq!(supervisor.running(), None);
        supervisor.run(200);
        assert_eq!(supervisor.running(), Some((L80, 48_000)));
        assert_eq!(supervisor.reconnects, 1);
    }

    /// Loading a large model can take longer than the first call may take.
    #[test]
    fn slow_opening_does_not_count_as_silence() {
        let devices = [device(REALTEK, 48_000), device(CABLE, 48_000)];
        let mut supervisor = Supervisor::fake(None, &devices);
        supervisor.run_with(100, [false; 2]);
        supervisor.backend.now += Duration::from_secs(10);
        supervisor.run_with(1_000, [false; 2]);
        supervisor.run(1_000);
        assert_eq!(supervisor.attempts_ms(), [0]);
        assert_eq!(supervisor.running(), Some((REALTEK, 48_000)));
    }

    #[test]
    fn missing_cable_is_not_fatal() {
        let mut supervisor = Supervisor::fake(None, &[device(REALTEK, 48_000)]);
        supervisor.run(5_000);
        assert!(supervisor.reason().contains("vb-audio.com"));

        supervisor.backend.devices.push(device(CABLE, 48_000));
        supervisor.run(2_000);
        assert_eq!(supervisor.running(), Some((REALTEK, 48_000)));
        // It has never worked before, so this is not a reconnect.
        assert_eq!(supervisor.reconnects, 0);
    }

    #[test]
    fn panic_inside_open_is_a_failed_attempt() {
        let devices = [device(REALTEK, 48_000), device(CABLE, 48_000)];
        let mut supervisor = Supervisor::fake(None, &devices);
        supervisor.backend.panics = true;
        supervisor.run(3_000);
        assert_eq!(supervisor.attempts_ms(), [0, 2_000]);
        assert!(supervisor.reason().contains("crashed"));

        supervisor.backend.panics = false;
        supervisor.run(2_000);
        assert_eq!(supervisor.running(), Some((REALTEK, 48_000)));
    }

    #[test]
    fn several_microphones_and_a_virtual_default_ask_to_choose() {
        let mut sonar = device("Sonar", 48_000);
        sonar.driver = "SteelSeries Sonar Virtual Audio Device".into();
        sonar.is_default = true;
        let mics = [sonar, device(REALTEK, 48_000), device(L80, 48_000)];
        let mut supervisor =
            Supervisor::fake(None, &[&mics[..], &[device(CABLE, 48_000)]].concat());
        supervisor.run(1_000);

        assert!(supervisor.reason().contains("--mic"));
        assert!(supervisor.reason().contains(L80));
    }

    #[test]
    fn dropped_sound_is_counted_only_after_the_start() {
        let setup = Setup {
            mic: Format {
                sample_rate: 48_000,
                channels: 1,
            },
            cable_channels: 2,
            target_ms: DEFAULT_TARGET_MS,
        };
        let stats = Arc::<Stats>::default();
        for xruns in [1, 2] {
            // The second time is a reconnect with the same counters.
            let (mut writer, _ends, _reader) = connect(&setup, stats.clone());
            let (sender, problems) = mpsc::channel();
            let mut on_error = on_error(&stats, &sender, "microphone");

            on_error(ErrorKind::Xrun.into());
            assert_eq!(stats.xruns(), xruns - 1);
            writer.write(&[0.0; 480]);
            on_error(ErrorKind::Xrun.into());
            assert_eq!(stats.xruns(), xruns);
            assert!(problems.try_recv().is_err());

            on_error(ErrorKind::DeviceNotAvailable.into());
            assert!(problems.try_recv().unwrap().starts_with("microphone: "));
        }
    }

    /// Works for a few frames and then crashes.
    struct Crashing(u32);

    impl Denoiser for Crashing {
        fn latency(&self) -> usize {
            0
        }

        fn process(&mut self, _: &Frame, _: &mut Frame) -> Result<()> {
            assert!(self.0 > 0, "a crash inside the denoiser");
            self.0 -= 1;
            Ok(())
        }
    }

    /// The processing thread is real, the devices are not: they keep calling back,
    /// whatever happens to the thread.
    struct ProcessingOnly {
        opened: u32,
        callbacks: u64,
    }

    impl Backend for ProcessingOnly {
        type Session = (Worker, Receiver<String>, MicWriter);

        fn open(&mut self) -> Result<Self::Session> {
            self.opened += 1;
            let setup = Setup {
                mic: Format {
                    sample_rate: 48_000,
                    channels: 1,
                },
                cable_channels: 2,
                target_ms: DEFAULT_TARGET_MS,
            };
            let (mut writer, ends, _) = connect(&setup, Arc::default());
            let (sender, problems) = mpsc::channel();
            let crashes = self.opened == 1;
            let new_denoiser: DenoiserFactory = Arc::new(move || {
                Ok(if crashes {
                    Box::new(Crashing(10))
                } else {
                    Box::new(Passthrough)
                })
            });
            let worker = Worker::start(ends, new_denoiser, sender, Arc::default())?;
            writer.write(&[0.0; 10 * FRAME_SIZE]);
            Ok((worker, problems, writer))
        }

        fn state(&self, _: &Self::Session) -> State {
            State::Running {
                mic: REALTEK.into(),
                format: Format {
                    sample_rate: 48_000,
                    channels: 1,
                },
                instead_of: None,
            }
        }

        fn problem(&self, (_, problems, _): &Self::Session) -> Option<String> {
            problems.try_recv().ok()
        }

        fn callbacks(&self, _: &Self::Session) -> [u64; 2] {
            [self.callbacks; 2]
        }
    }

    #[test]
    fn crash_of_the_processing_thread_reopens_the_session() {
        let mut supervisor = Supervisor::new(ProcessingOnly {
            opened: 0,
            callbacks: 0,
        });
        for tick in 0..60 {
            supervisor.tick(CHECK * tick);
            if tick == 20 {
                // It has worked so far, the next frame is one too many.
                assert_eq!(supervisor.backend.opened, 1);
                assert!(matches!(supervisor.state, State::Running { .. }));
                let (_, _, writer) = supervisor.session.as_mut().unwrap();
                writer.write(&[0.0; 2 * FRAME_SIZE]);
            }
            supervisor.backend.callbacks += 10;
            thread::sleep(Duration::from_millis(5));
        }

        assert_eq!(supervisor.reconnects, 1);
        assert_eq!(supervisor.backend.opened, 2);
        assert!(matches!(supervisor.state, State::Running { .. }));
    }

    #[test]
    fn refused_priority_is_only_a_warning() {
        let stats = Stats::default();
        assert!(!stats.low_priority());

        let refused = raise_priority(&stats, || Err(io::Error::other("refused")));
        assert!(refused.is_none());
        assert!(stats.low_priority());
    }

    #[test]
    fn formats_of_the_devices_reach_the_setup() {
        let devices = [device(L80, 16_000), device(CABLE, 44_100)];
        let options = EngineOptions {
            target_ms: 25.0,
            ..EngineOptions::default()
        };
        let choice = choose(&devices, &options).unwrap();

        assert_eq!(choice.setup.mic.sample_rate, 16_000);
        assert_eq!(choice.setup.target_ms, 25.0);
        assert_eq!(choice.cable.name, CABLE);
    }
}
