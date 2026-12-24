//! Connects the microphone, the processing thread and the cable.

use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use anyhow::{Context, Result, anyhow};
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{BufferSize, Device, ErrorKind, Stream, StreamConfig};

use super::SAMPLE_RATE;
use super::denoiser::Denoiser;
use super::devices::{self, DeviceInfo, Format, find_cable_input, pick_microphone};
use super::meter::Level;
use super::pipeline::{Pipeline, PipelineEnds, Setup, Stats, connect};

pub const DEFAULT_TARGET_MS: f64 = 20.0;

/// How long the processing thread sleeps when there is nothing to do.
const POLL: Duration = Duration::from_millis(1);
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

#[derive(Clone, Debug, PartialEq)]
pub struct Status {
    pub state: State,
    pub level: Level,
    pub waiting_ms: f32,
    pub correction_ppm: f32,
    pub underruns: u64,
    pub overruns: u64,
}

/// Works until it is dropped.
pub struct Engine {
    state: Arc<Mutex<State>>,
    stats: Arc<Stats>,
    stop: Option<Sender<()>>,
    thread: Option<JoinHandle<()>>,
}

impl Engine {
    pub fn start(options: EngineOptions, new_denoiser: DenoiserFactory) -> Self {
        let state = Arc::new(Mutex::new(State::Waiting {
            reason: "starting".into(),
        }));
        let stats = Arc::<Stats>::default();
        let (stop, stopped) = mpsc::channel();
        let thread = {
            let (state, stats) = (state.clone(), stats.clone());
            thread::spawn(move || run(&options, &new_denoiser, &state, &stats, &stopped))
        };
        Self {
            state,
            stats,
            stop: Some(stop),
            thread: Some(thread),
        }
    }

    pub fn status(&self) -> Status {
        let state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        Status {
            state: state.clone(),
            level: self.stats.level(),
            waiting_ms: self.stats.waiting_ms(),
            correction_ppm: self.stats.correction_ppm(),
            underruns: self.stats.underruns(),
            overruns: self.stats.overruns(),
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

fn run(
    options: &EngineOptions,
    new_denoiser: &DenoiserFactory,
    state: &Mutex<State>,
    stats: &Arc<Stats>,
    stopped: &Receiver<()>,
) {
    let set_state = |new| *state.lock().unwrap_or_else(PoisonError::into_inner) = new;
    let session = match Session::open(options, new_denoiser, stats) {
        Ok(session) => session,
        Err(error) => {
            return set_state(State::Waiting {
                reason: format!("{error:#}"),
            });
        }
    };
    set_state(session.state.clone());
    while stopped.recv_timeout(CHECK) == Err(mpsc::RecvTimeoutError::Timeout) {
        if let Ok(reason) = session.errors.try_recv() {
            return set_state(State::Waiting { reason });
        }
    }
}

/// Both devices and the processing thread, from opening to the first problem.
struct Session {
    state: State,
    errors: Receiver<String>,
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
        let picked = pick_microphone(&devices, options.mic.as_deref())?;
        let cable = find_cable_input(&devices)
            .context("no CABLE Input, install VB-Cable from https://vb-audio.com/Cable/")?;
        let format = known_format(picked.mic)?;
        let cable_format = Format {
            sample_rate: SAMPLE_RATE,
            channels: known_format(cable)?.channels,
        };

        let setup = Setup {
            mic: format,
            cable_channels: cable_format.channels,
            target_ms: options.target_ms,
        };
        let (mut writer, ends, mut reader) = connect(&setup, stats.clone());
        let (error_sender, errors) = mpsc::channel();
        let worker = Worker::start(ends, new_denoiser.clone(), error_sender.clone())?;

        let mic_stream = open_device(picked.mic)?.build_input_stream(
            config(format),
            move |sound: &[f32], _: &_| writer.write(sound),
            on_error(stats, &error_sender, "microphone"),
            None,
        )?;
        let cable_stream = open_device(cable)?.build_output_stream(
            config(cable_format),
            move |sound: &mut [f32], _: &_| reader.read(sound),
            on_error(stats, &error_sender, "CABLE Input"),
            None,
        )?;
        cable_stream.play()?;
        mic_stream.play()?;

        Ok(Self {
            state: State::Running {
                mic: picked.mic.name.clone(),
                format,
                instead_of: picked.instead_of.map(|default| default.name.clone()),
            },
            errors,
            _streams: [mic_stream, cable_stream],
            _worker: worker,
        })
    }
}

fn known_format(device: &DeviceInfo) -> Result<Format> {
    device
        .format
        .with_context(|| format!("{} does not tell its format, it may be busy", device.name))
}

/// Only by ID. Windows moves streams of "the default device" to the new default by itself,
/// and that may be CABLE Output.
fn open_device(info: &DeviceInfo) -> Result<Device> {
    cpal::default_host()
        .device_by_id(&info.id.parse()?)
        .with_context(|| format!("{} is gone", info.name))
}

fn config(format: Format) -> StreamConfig {
    StreamConfig {
        channels: format.channels,
        sample_rate: format.sample_rate,
        buffer_size: BufferSize::Default,
    }
}

/// `Xrun` means that Windows has dropped some sound. After any other error the stream is
/// over, so a message does not disturb the sound.
fn on_error(
    stats: &Arc<Stats>,
    errors: &Sender<String>,
    device: &'static str,
) -> impl FnMut(cpal::Error) + Send + 'static {
    let (stats, errors) = (stats.clone(), errors.clone());
    move |error| match error.kind() {
        ErrorKind::Xrun => stats.count_overrun(),
        _ => {
            let _ = errors.send(format!("{device}: {error}"));
        }
    }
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
    ) -> Result<Self> {
        let stop = Arc::<AtomicBool>::default();
        let (ready_sender, ready) = mpsc::channel();
        let thread = {
            let stop = stop.clone();
            thread::Builder::new()
                .name("tysha-audio".into())
                .spawn(move || {
                    let pipeline = new_denoiser().and_then(|d| Pipeline::new(ends, d));
                    let mut pipeline = match pipeline {
                        Ok(pipeline) => pipeline,
                        Err(error) => return drop(ready_sender.send(Err(error))),
                    };
                    let _ = ready_sender.send(Ok(()));
                    if let Err(error) = process(&mut pipeline, &stop) {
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

fn process(pipeline: &mut Pipeline, stop: &AtomicBool) -> Result<()> {
    while !stop.load(Relaxed) {
        while pipeline.step()? {}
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
