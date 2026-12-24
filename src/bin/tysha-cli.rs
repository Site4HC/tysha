//! Developer tool: lists sound devices, sends the microphone to the cable, denoises WAV
//! files and measures how fast the denoisers run on this computer.

use std::fs;
use std::path::Path;
use std::process::ExitCode;
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, ensure};
use df::tract::RuntimeParams;
use tracing_appender::non_blocking::WorkerGuard;
use tysha::audio::SAMPLE_RATE;
use tysha::audio::denoiser::{DeepFilter, Denoiser, Passthrough, Rnnoise, WithStrength};
use tysha::audio::devices::{self, DeviceInfo, Direction, find_cable_input, pick_microphone};
use tysha::audio::engine::{self, DEFAULT_TARGET_MS, EngineOptions, State};
use tysha::audio::framer::{FRAME_SIZE, Frame};
use tysha::audio::offline::denoise_all;
use tysha::audio::pipeline::resampler_delay_ms;
use tysha::audio::probe::{Probe, Summary, compare};
use tysha::audio::wav::{read_mono_48k, write_mono_48k};
use tysha::logging;

const USAGE: &str = "\
Usage: tysha-cli devices
       tysha-cli run [--mic <part of the name>] [--buffer-ms 5..100] [--cable-buffer 128..4800]
       tysha-cli latency --mic <part of the name> [--buffer-ms 5..100] [--cable-buffer 128..4800]
       tysha-cli latency --mic <part of the name> --against <part of the name>
       tysha-cli latency --cable [--cable-buffer 128..4800]
       tysha-cli denoise <in.wav> <out.wav> [--strength 0..100] [--engine df|rnnoise]
       tysha-cli bench";

const FRAME_MS: f64 = 10.0;

const BENCH_FRAMES: usize = 1000;
/// The first frames run on cold caches, so they are left out of the numbers.
const WARMUP_FRAMES: usize = 50;

fn main() -> Result<ExitCode> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.iter().map(String::as_str).collect::<Vec<_>>()[..] {
        ["bench"] => bench()?,
        ["devices"] => print!("{}", describe_devices(&devices::list()?)),
        ["run", ref options @ ..] => match parse_run(options) {
            Some(options) => run(options),
            None => return Ok(print_usage()),
        },
        ["latency", ref options @ ..] => match parse_latency(options) {
            Some(test) => return latency(test),
            None => return Ok(print_usage()),
        },
        ["denoise", ref options @ ..] => match parse_denoise(options) {
            Some(options) => denoise(&options)?,
            None => return Ok(print_usage()),
        },
        _ => return Ok(print_usage()),
    }
    Ok(ExitCode::SUCCESS)
}

fn print_usage() -> ExitCode {
    eprintln!("{USAGE}");
    ExitCode::from(2)
}

/// `None` if there is anything wrong with the options.
fn parse_run(args: &[&str]) -> Option<EngineOptions> {
    let mut mic = None;
    let mut target_ms = DEFAULT_TARGET_MS;
    let mut cable_buffer = None;

    let mut args = args.iter();
    while let Some(&arg) = args.next() {
        let value = *args.next()?;
        match arg {
            "--mic" => mic = Some(value.into()),
            "--buffer-ms" => {
                let ms = value.parse::<u8>().ok();
                target_ms = ms.filter(|ms| (5..=100).contains(ms))?.into();
            }
            "--cable-buffer" => cable_buffer = Some(parse_frames(value)?),
            _ => return None,
        }
    }
    Some(EngineOptions {
        mic,
        target_ms,
        cable_buffer,
    })
}

fn parse_frames(value: &str) -> Option<u32> {
    let frames = value.parse().ok();
    frames.filter(|frames| (128..=4800).contains(frames))
}

/// Without the log the sound still works, so a problem with it is only a warning.
fn start_log() -> Option<WorkerGuard> {
    let dir = logging::default_dir()?;
    match logging::init(&dir) {
        Ok(guard) => {
            println!("log: {}", dir.display());
            Some(guard)
        }
        Err(error) => {
            println!("warning: there will be no log: {error:#}");
            None
        }
    }
}

/// Works until Ctrl+C.
fn run(options: EngineOptions) {
    let _log = start_log();
    let engine = engine::Engine::start(options, Arc::new(|| Ok(Box::new(Passthrough))));
    let mut shown = None;
    let mut warned = false;
    loop {
        thread::sleep(Duration::from_secs(1));
        let status = engine.status();
        if shown.as_ref() != Some(&status.state) {
            println!("{}", status.state);
            shown = Some(status.state.clone());
        }
        if status.low_priority && !warned {
            println!("warning: Windows refused the audio priority, the sound may break");
            warned = true;
        }
        if matches!(status.state, State::Running { .. }) {
            println!("{status}");
        }
    }
}

#[derive(Debug, PartialEq)]
enum LatencyTest {
    /// From the microphone through Tysha to CABLE Output.
    WholeWay(EngineOptions),
    /// How much later one microphone hears the same sound than another.
    Microphones { mic: String, against: String },
    /// Only VB-Cable with the output buffer of Windows.
    Cable { buffer: Option<u32> },
}

/// `None` if there is anything wrong with the options.
fn parse_latency(args: &[&str]) -> Option<LatencyTest> {
    match args {
        ["--cable"] => Some(LatencyTest::Cable { buffer: None }),
        ["--cable", "--cable-buffer", frames] => Some(LatencyTest::Cable {
            buffer: Some(parse_frames(frames)?),
        }),
        ["--mic", mic, "--against", against] => Some(LatencyTest::Microphones {
            mic: (*mic).into(),
            against: (*against).into(),
        }),
        _ => {
            let options = parse_run(args)?;
            options
                .mic
                .is_some()
                .then_some(LatencyTest::WholeWay(options))
        }
    }
}

const LATENCY_SECONDS: u64 = 24;
/// The model looks this far ahead. Collecting a frame is already a part of the measurement.
const MODEL_LOOKAHEAD_MS: f64 = 30.0;
const MAX_LATENCY_MS: u32 = 130;
const GOAL_LATENCY_MS: u32 = 100;

fn latency(test: LatencyTest) -> Result<ExitCode> {
    let devices = devices::list()?;
    let cable_output = || {
        let mut inputs = devices.iter().filter(|d| d.direction == Direction::Input);
        let cable = inputs.find(|device| device.is_vb_cable());
        cable.context("no CABLE Output, install VB-Cable from https://vb-audio.com/Cable/")
    };
    match test {
        LatencyTest::WholeWay(options) => {
            let mic = pick_microphone(&devices, options.mic.as_deref())?.mic;
            let engine = engine::Engine::start(options, Arc::new(|| Ok(Box::new(Passthrough))));
            println!("Speak or clap for {LATENCY_SECONDS} seconds.");
            let mut waiting_ms = Vec::new();
            let probes = [Probe::record(mic)?, Probe::record(cable_output()?)?];
            let probes = record(probes, || {
                let status = engine.status();
                if let State::Running { .. } = status.state {
                    waiting_ms.push(f64::from(status.waiting_ms));
                }
            })?;
            let status = engine.status();
            ensure!(!waiting_ms.is_empty(), "{}", status.state);

            // The first seconds are not typical yet.
            let settled = &waiting_ms[waiting_ms.len() / 4..];
            let buffers_ms = settled.iter().sum::<f64>() / settled.len() as f64;
            let mic_rate = mic.format.as_ref().map_or(SAMPLE_RATE, |f| f.sample_rate);
            let Some(whole) = report("microphone -> CABLE Output", &probes)? else {
                return Ok(ExitCode::FAILURE);
            };
            let resampler_ms = resampler_delay_ms(mic_rate);
            // The first sample of a packet waits for the whole packet, the last one does not.
            let mic_ms = probes[0].delivery_ms() - probes[0].packet_ms() / 2.0;
            let rest_ms = whole.median_ms - mic_ms - buffers_ms - resampler_ms;
            println!("  microphone to our callback:    {mic_ms:5.1} ms");
            println!("  our buffers:                   {buffers_ms:5.1} ms");
            println!("  resampler:                     {resampler_ms:5.1} ms");
            println!("  output of Windows and VB-Cable:{rest_ms:5.1} ms");
            // A program that listens to the cable gets the sound in packets too.
            let program_ms = probes[1].delivery_ms();
            println!("{}", describe_total(whole.median_ms));
            println!("CABLE Output -> a program that listens: {program_ms:.1} ms more");
            println!(
                "not included: the microphone itself and the radio of a wireless headset, \
                 everything before Windows gets the sound"
            );
            println!("holes in the sound at CABLE Output: {}", probes[1].holes());
            println!(
                "underruns={} dropped={} overflows={} xruns={}",
                status.underruns, status.dropped, status.overflows, status.xruns
            );
        }
        LatencyTest::Microphones { mic, against } => {
            let mic = pick_microphone(&devices, Some(&mic))?.mic;
            let against = pick_microphone(&devices, Some(&against))?.mic;
            println!("Put both microphones side by side and clap for {LATENCY_SECONDS} seconds.");
            let probes = record([Probe::record(against)?, Probe::record(mic)?], || {})?;
            let what = format!("{} after {}", mic.name, against.name);
            if report(&what, &probes)?.is_none() {
                return Ok(ExitCode::FAILURE);
            }
        }
        LatencyTest::Cable { buffer } => {
            let input = find_cable_input(&devices).context("no CABLE Input")?;
            println!("Playing quiet noise into the cable for {LATENCY_SECONDS} seconds.");
            let output = Probe::record(cable_output()?)?;
            let probes = record([Probe::play_noise(input, buffer)?, output], || {})?;
            let Some(cable) = report("inside VB-Cable", &probes)? else {
                return Ok(ExitCode::FAILURE);
            };
            let buffer_ms = probes[0].delivery_ms();
            println!("  output buffer of Windows before it: {buffer_ms:.1} ms");
            println!("  together: {:.1} ms", buffer_ms + cable.median_ms);
            println!("holes in the sound at CABLE Output: {}", probes[1].holes());
        }
    }
    Ok(ExitCode::SUCCESS)
}

/// The limits count from the microphone to CABLE Output, see ADR-0005.
fn describe_total(to_cable_output_ms: f64) -> String {
    format!(
        "with the neural network about {:.0} ms, the limit is {MAX_LATENCY_MS}, the goal is {GOAL_LATENCY_MS}",
        to_cable_output_ms + MODEL_LOOKAHEAD_MS
    )
}

/// Records for the whole time and calls `watch` ten times a second.
fn record(mut probes: [Probe; 2], mut watch: impl FnMut()) -> Result<[Probe; 2]> {
    let start = Instant::now();
    while start.elapsed().as_secs() < LATENCY_SECONDS {
        thread::sleep(Duration::from_millis(100));
        probes.iter_mut().for_each(Probe::collect);
        watch();
    }
    for probe in &probes {
        probe.stop()?;
    }
    Ok(probes)
}

fn report(what: &str, [reference, late]: &[Probe; 2]) -> Result<Option<Summary>> {
    if !reference.has_good_stamps() || !late.has_good_stamps() {
        println!("note: a driver gives wrong time stamps, the real number is up to 10 ms higher");
    }
    let summary = compare(reference.recording(), late.recording())?;
    match &summary {
        Some(summary) => println!(
            "{what}: {:.1} ms ({:.1} to {:.1}, {} good windows)",
            summary.median_ms, summary.min_ms, summary.max_ms, summary.good_windows
        ),
        None => println!("{what}: too little sound to compare, be louder"),
    }
    Ok(summary)
}

enum Engine {
    DeepFilter,
    Rnnoise,
}

struct DenoiseOptions<'a> {
    input: &'a Path,
    output: &'a Path,
    strength: u8,
    engine: Engine,
}

/// `None` if there is anything wrong with the options.
fn parse_denoise<'a>(args: &[&'a str]) -> Option<DenoiseOptions<'a>> {
    let mut paths = Vec::new();
    let mut strength = 100;
    let mut engine = Engine::DeepFilter;

    let mut args = args.iter();
    while let Some(&arg) = args.next() {
        match arg {
            "--strength" => strength = args.next()?.parse().ok().filter(|&s| s <= 100)?,
            "--engine" => {
                engine = match *args.next()? {
                    "df" => Engine::DeepFilter,
                    "rnnoise" => Engine::Rnnoise,
                    _ => return None,
                }
            }
            _ if arg.starts_with("--") => return None,
            _ => paths.push(Path::new(arg)),
        }
    }
    let [input, output] = paths[..] else {
        return None;
    };
    Some(DenoiseOptions {
        input,
        output,
        strength,
        engine,
    })
}

fn denoise(options: &DenoiseOptions) -> Result<()> {
    // Compares real locations, because one file can be written as `a.wav` and `.\A.wav`.
    if let (Ok(input), Ok(output)) = (
        fs::canonicalize(options.input),
        fs::canonicalize(options.output),
    ) {
        ensure!(
            input != output,
            "the input and the output are the same file, the recording would be lost"
        );
    }

    let recording = read_mono_48k(options.input)?;
    let engine: Box<dyn Denoiser> = match options.engine {
        Engine::DeepFilter => Box::new(DeepFilter::new()?),
        Engine::Rnnoise => Box::new(Rnnoise::new()),
    };
    let mut denoiser = WithStrength::new(engine, options.strength);

    let start = Instant::now();
    let denoised = denoise_all(&mut denoiser, &recording)?;
    let elapsed = start.elapsed().as_secs_f64();
    write_mono_48k(options.output, &denoised)?;

    let duration = recording.len() as f64 / f64::from(SAMPLE_RATE);
    println!(
        "duration_s={duration:.2} processing_s={elapsed:.2} rtf={:.3}",
        elapsed / duration
    );
    Ok(())
}

fn describe_devices(devices: &[DeviceInfo]) -> String {
    let section = |direction| -> String {
        let devices = devices
            .iter()
            .filter(|device| device.direction == direction);
        devices.map(describe_device).collect()
    };
    format!(
        "Microphones:\n{}\nOutputs:\n{}\n{}",
        section(Direction::Input),
        section(Direction::Output),
        describe_choice(devices)
    )
}

fn describe_device(device: &DeviceInfo) -> String {
    let format = match &device.format {
        Ok(format) => format.to_string(),
        Err(error) => format!("unknown format ({error})"),
    };
    let is_input = device.direction == Direction::Input;
    let is_cable_input = find_cable_input(std::slice::from_ref(device)).is_some();
    let marks: String = [
        (device.is_default, " [default]"),
        (device.is_virtual(), " [virtual]"),
        (
            is_input && device.is_vb_cable(),
            " [never used as a microphone]",
        ),
        (is_cable_input, " [Tysha sends the sound here]"),
    ]
    .into_iter()
    .filter_map(|(applies, mark)| applies.then_some(mark))
    .collect();
    format!("  {}, {format}{marks}\n", device.name)
}

/// What Tysha would do now without any options, or what is in the way.
fn describe_choice(devices: &[DeviceInfo]) -> String {
    let mic = pick_microphone(devices, None);
    let cable = find_cable_input(devices);
    let mut text = String::new();
    match &mic {
        Ok(picked) => {
            if let Some(default) = picked.instead_of {
                text += &format!("{} is the default, but it is virtual\n", default.name);
            }
        }
        Err(error) => text += &format!("No microphone yet: {error}\n"),
    }
    if cable.is_none() {
        text += "No CABLE Input: install VB-Cable from https://vb-audio.com/Cable/\n";
    }
    if let (Ok(picked), Some(cable)) = (&mic, cable) {
        text += &format!("Tysha would use: {} -> {}\n", picked.mic.name, cable.name);
    }
    text
}

fn bench() -> Result<()> {
    let profile = if cfg!(debug_assertions) {
        "debug"
    } else {
        "release"
    };
    println!("profile={profile} frames={BENCH_FRAMES} warmup={WARMUP_FRAMES}");

    // With the thresholds of the library (`default`) DeepFilterNet skips some of its
    // networks when a frame is almost pure noise or almost clean. The bench input is
    // pure noise, so `default` shows the cost of a pause between words, not of speech.
    // With `worst` all networks run on every frame, and the speed target is checked
    // there. `work` has the thresholds that Tysha uses. They skip nothing either, so
    // any difference between `work` and `worst` is only measurement noise.
    let default = RuntimeParams::default_with_ch(1);
    let worst = RuntimeParams::default_with_ch(1).with_thresholds(-100., 100., 100.);

    let frames = noise_frames(BENCH_FRAMES);
    bench_engine(
        "df mode=default",
        DeepFilter::with_params(&default)?,
        &frames,
    )?;
    bench_engine("df mode=work", DeepFilter::new()?, &frames)?;
    bench_engine("df mode=worst", DeepFilter::with_params(&worst)?, &frames)?;
    bench_engine("rnnoise", Rnnoise::new(), &frames)
}

fn bench_engine(name: &str, mut denoiser: impl Denoiser, frames: &[Frame]) -> Result<()> {
    let stats = summarize(&time_frames(&mut denoiser, frames)?[WARMUP_FRAMES..]);
    println!(
        "engine={name} mean_ms={:.3} p99_ms={:.3} max_ms={:.3} rtf={:.3}",
        stats.mean_ms, stats.p99_ms, stats.max_ms, stats.rtf
    );
    Ok(())
}

/// Returns the time each frame took, in ms.
fn time_frames(denoiser: &mut dyn Denoiser, frames: &[Frame]) -> Result<Vec<f64>> {
    let mut denoised = [0.0; FRAME_SIZE];
    let mut frame_ms = Vec::with_capacity(frames.len());
    for frame in frames {
        let start = Instant::now();
        denoiser.process(frame, &mut denoised)?;
        frame_ms.push(start.elapsed().as_secs_f64() * 1000.0);
        ensure!(
            denoised.iter().all(|s| s.is_finite()),
            "the model returned broken samples"
        );
    }
    Ok(frame_ms)
}

struct Stats {
    mean_ms: f64,
    /// 99 out of 100 frames were at least this fast (nearest-rank percentile).
    p99_ms: f64,
    max_ms: f64,
    /// Real-time factor: the share of real time spent on processing, 1.0 is the limit.
    rtf: f64,
}

fn summarize(frame_ms: &[f64]) -> Stats {
    let mut sorted = frame_ms.to_vec();
    sorted.sort_by(f64::total_cmp);

    let mean_ms = sorted.iter().sum::<f64>() / sorted.len() as f64;
    Stats {
        mean_ms,
        p99_ms: sorted[(sorted.len() * 99).div_ceil(100) - 1],
        max_ms: sorted[sorted.len() - 1],
        rtf: mean_ms / FRAME_MS,
    }
}

/// Repeatable noise between -0.1 and 0.1 (xorshift32), the same on every run.
fn noise_frames(count: usize) -> Vec<Frame> {
    let mut seed = 1u32;
    let mut next_sample = || {
        seed ^= seed << 13;
        seed ^= seed >> 17;
        seed ^= seed << 5;
        (seed as f32 / u32::MAX as f32 - 0.5) * 0.2
    };
    (0..count)
        .map(|_| std::array::from_fn(|_| next_sample()))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use tysha::audio::devices::Format;
    use tysha::audio::engine::Status;
    use tysha::audio::meter::Level;
    use tysha::audio::pipeline::Pauses;

    #[test]
    fn run_options_are_parsed() {
        let options = |mic: Option<&str>, target_ms| {
            Some(EngineOptions {
                mic: mic.map(Into::into),
                target_ms,
                cable_buffer: None,
            })
        };
        assert_eq!(parse_run(&[]), options(None, 20.0));
        assert_eq!(parse_run(&["--mic", "l80"]), options(Some("l80"), 20.0));
        assert_eq!(
            parse_run(&["--buffer-ms", "5", "--mic", "l80"]),
            options(Some("l80"), 5.0)
        );
        assert_eq!(parse_run(&["--buffer-ms", "100"]), options(None, 100.0));

        let cable_buffer = |frames| parse_run(&["--cable-buffer", frames])?.cable_buffer;
        assert_eq!(cable_buffer("480"), Some(480));
        for bad in ["127", "4801", "abc"] {
            assert_eq!(parse_run(&["--cable-buffer", bad]), None);
        }
    }

    #[test]
    fn total_is_compared_with_the_limits() {
        assert_eq!(
            describe_total(131.2),
            "with the neural network about 161 ms, the limit is 130, the goal is 100"
        );
    }

    #[test]
    fn latency_options_are_parsed() {
        let whole = |target_ms| {
            Some(LatencyTest::WholeWay(EngineOptions {
                mic: Some("l80".into()),
                target_ms,
                cable_buffer: None,
            }))
        };
        assert_eq!(parse_latency(&["--mic", "l80"]), whole(20.0));
        assert_eq!(
            parse_latency(&["--mic", "l80", "--buffer-ms", "60"]),
            whole(60.0)
        );
        assert_eq!(
            parse_latency(&["--mic", "l80", "--against", "realtek"]),
            Some(LatencyTest::Microphones {
                mic: "l80".into(),
                against: "realtek".into(),
            })
        );
        let cable = |buffer| Some(LatencyTest::Cable { buffer });
        assert_eq!(parse_latency(&["--cable"]), cable(None));
        assert_eq!(
            parse_latency(&["--cable", "--cable-buffer", "480"]),
            cable(Some(480))
        );

        let bad: [&[&str]; 7] = [
            &[],
            &["--mic"],
            &["--against", "realtek"],
            &["--cable", "--mic", "l80"],
            &["--mic", "l80", "--against"],
            &["--mic", "l80", "--against", "realtek", "--buffer-ms", "20"],
            &["--mic", "l80", "--buffer-ms", "4"],
        ];
        for options in bad {
            assert_eq!(parse_latency(options), None, "{options:?}");
        }
    }

    #[test]
    fn status_is_one_line() {
        let status = Status {
            state: State::Waiting {
                reason: String::new(),
            },
            level: Level {
                rms_db: -32.14,
                peak_db: -18.35,
            },
            waiting_ms: 19.84,
            // The sound is used up faster, so the clock of the microphone is fast.
            correction_ppm: -41.8,
            underruns: 1,
            dropped: 2,
            overflows: 3,
            xruns: 4,
            reconnects: 5,
            pauses: Pauses {
                mic_ms: 10.12,
                cable_ms: 11.0,
                processing_ms: 1.96,
            },
            low_priority: false,
        };
        assert_eq!(
            status.to_string(),
            "rms=-32.1 peak=-18.4 dBFS waiting=19.8ms drift=+42ppm \
             underruns=1 dropped=2 overflows=3 xruns=4 reconnects=5 \
             pauses mic=10.1 cable=11.0 processing=2.0ms"
        );
    }

    #[test]
    fn state_names_the_microphone_or_the_problem() {
        let mut state = State::Running {
            mic: "Realtek".into(),
            format: Format {
                sample_rate: 48_000,
                channels: 2,
            },
            instead_of: None,
        };
        assert_eq!(state.to_string(), "microphone: Realtek, 48000 Hz, 2 ch");
        if let State::Running { instead_of, .. } = &mut state {
            *instead_of = Some("Sonar".into());
        }
        assert_eq!(
            state.to_string(),
            "microphone: Realtek, 48000 Hz, 2 ch (Sonar is the default, but it is virtual)"
        );
        let reason = "it is gone".into();
        assert_eq!(State::Waiting { reason }.to_string(), "waiting: it is gone");
    }

    fn device(direction: Direction, name: &str, driver: &str, is_default: bool) -> DeviceInfo {
        DeviceInfo {
            id: name.into(),
            name: name.into(),
            driver: driver.into(),
            direction,
            format: Ok(Format {
                sample_rate: 48_000,
                channels: 2,
            }),
            is_default,
        }
    }

    fn mic(name: &str, driver: &str, is_default: bool) -> DeviceInfo {
        device(Direction::Input, name, driver, is_default)
    }

    fn cable_input() -> DeviceInfo {
        let driver = "VB-Audio Virtual Cable";
        device(Direction::Output, "CABLE Input", driver, false)
    }

    #[test]
    fn devices_are_shown_with_marks() {
        let mut broken = mic("Webcam", "USB Audio", false);
        broken.format = Err("it is busy".into());
        let text = describe_devices(&[
            cable_input(),
            mic("Realtek", "Realtek(R) Audio", true),
            mic("CABLE Output", "VB-Audio Virtual Cable", false),
            mic("Sonar", "SteelSeries Sonar Virtual Audio Device", false),
            broken,
        ]);

        assert_eq!(
            text,
            "\
Microphones:
  Realtek, 48000 Hz, 2 ch [default]
  CABLE Output, 48000 Hz, 2 ch [virtual] [never used as a microphone]
  Sonar, 48000 Hz, 2 ch [virtual]
  Webcam, unknown format (it is busy)

Outputs:
  CABLE Input, 48000 Hz, 2 ch [virtual] [Tysha sends the sound here]

Tysha would use: Realtek -> CABLE Input
"
        );
    }

    #[test]
    fn devices_explain_a_skipped_default() {
        let text = describe_devices(&[
            mic("Sonar", "SteelSeries Sonar Virtual Audio Device", true),
            mic("Realtek", "Realtek(R) Audio", false),
            cable_input(),
        ]);

        assert!(
            text.contains("Tysha would use: Realtek -> CABLE Input\n"),
            "{text}"
        );
        assert!(
            text.contains("Sonar is the default, but it is virtual"),
            "{text}"
        );
    }

    #[test]
    fn devices_ask_to_choose_and_to_install_the_cable() {
        let text = describe_devices(&[
            mic("Realtek", "Realtek(R) Audio", false),
            mic("L80PRO", "USB Audio", false),
        ]);

        assert!(
            text.contains("choose one of these with --mic:\n  Realtek\n  L80PRO"),
            "{text}"
        );
        assert!(text.contains("vb-audio.com"), "{text}");
        assert!(!text.contains("would use"), "{text}");
    }

    #[test]
    fn summarize_reports_mean_p99_max_and_rtf() {
        // Slowest first: the result must not depend on the order of frames.
        let frame_ms: Vec<f64> = (1..=100).rev().map(f64::from).collect();
        let stats = summarize(&frame_ms);

        assert_eq!(
            (stats.mean_ms, stats.p99_ms, stats.max_ms),
            (50.5, 99.0, 100.0)
        );
        assert!((stats.rtf - 5.05).abs() < 1e-9);
    }

    /// The model skips its networks on silence, which would fake a fast result.
    #[test]
    fn noise_frames_are_loud_enough_to_be_processed() {
        let frames = noise_frames(1000);

        assert_eq!(frames.len(), 1000);
        for frame in &frames {
            let power = frame.iter().map(|x| x * x).sum::<f32>() / 480.0;
            assert!(power > 1e-7);
            assert!(frame.iter().all(|x| x.abs() <= 0.1));
        }
    }
}
