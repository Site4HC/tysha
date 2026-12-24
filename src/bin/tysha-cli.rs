//! Developer tool: lists sound devices, sends the microphone to the cable, denoises WAV
//! files and measures how fast the denoisers run on this computer.

use std::fs;
use std::path::Path;
use std::process::ExitCode;
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{Result, ensure};
use df::tract::RuntimeParams;
use tysha::audio::SAMPLE_RATE;
use tysha::audio::denoiser::{DeepFilter, Denoiser, Passthrough, Rnnoise, WithStrength};
use tysha::audio::devices::{
    self, DeviceInfo, Direction, Format, find_cable_input, pick_microphone,
};
use tysha::audio::engine::{self, DEFAULT_TARGET_MS, EngineOptions, State, Status};
use tysha::audio::framer::{FRAME_SIZE, Frame};
use tysha::audio::offline::denoise_all;
use tysha::audio::wav::{read_mono_48k, write_mono_48k};

const USAGE: &str = "\
Usage: tysha-cli devices
       tysha-cli run [--mic <part of the name>] [--buffer-ms 5..100]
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

    let mut args = args.iter();
    while let Some(&arg) = args.next() {
        let value = *args.next()?;
        match arg {
            "--mic" => mic = Some(value.into()),
            "--buffer-ms" => {
                let ms = value.parse::<u8>().ok();
                target_ms = ms.filter(|ms| (5..=100).contains(ms))?.into();
            }
            _ => return None,
        }
    }
    Some(EngineOptions { mic, target_ms })
}

/// Works until Ctrl+C.
fn run(options: EngineOptions) {
    let engine = engine::Engine::start(options, Arc::new(|| Ok(Box::new(Passthrough))));
    let mut shown = None;
    let mut warned = false;
    loop {
        thread::sleep(Duration::from_secs(1));
        let status = engine.status();
        if shown.as_ref() != Some(&status.state) {
            println!("{}", describe_state(&status.state));
            shown = Some(status.state.clone());
        }
        if status.low_priority && !warned {
            println!("warning: Windows refused the audio priority, the sound may break");
            warned = true;
        }
        if matches!(status.state, State::Running { .. }) {
            println!("{}", describe_status(&status));
        }
    }
}

fn describe_state(state: &State) -> String {
    match state {
        State::Waiting { reason } => format!("waiting: {reason}"),
        State::Running {
            mic,
            format,
            instead_of,
        } => {
            let note = instead_of
                .as_ref()
                .map(|default| format!(" ({default} is the default, but it is virtual)"));
            format!(
                "microphone: {mic}, {}{}",
                describe_format(*format),
                note.unwrap_or_default()
            )
        }
    }
}

fn describe_status(status: &Status) -> String {
    format!(
        "rms={:.1} peak={:.1} dBFS waiting={:.1}ms drift={:+.0}ppm \
         underruns={} dropped={} overflows={} xruns={} reconnects={} \
         pauses mic={:.1} cable={:.1} processing={:.1}ms",
        status.level.rms_db,
        status.level.peak_db,
        status.waiting_ms,
        // The sound is used up as much faster as the clock of the microphone is fast.
        -status.correction_ppm,
        status.underruns,
        status.dropped,
        status.overflows,
        status.xruns,
        status.reconnects,
        status.pauses.mic_ms,
        status.pauses.cable_ms,
        status.pauses.processing_ms
    )
}

fn describe_format(format: Format) -> String {
    format!("{} Hz, {} ch", format.sample_rate, format.channels)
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
    let format = match device.format {
        Some(format) => describe_format(format),
        None => "unknown format".into(),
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
    use tysha::audio::meter::Level;
    use tysha::audio::pipeline::Pauses;

    #[test]
    fn run_options_are_parsed() {
        let options = |mic: Option<&str>, target_ms| {
            Some(EngineOptions {
                mic: mic.map(Into::into),
                target_ms,
            })
        };
        assert_eq!(parse_run(&[]), options(None, 20.0));
        assert_eq!(parse_run(&["--mic", "l80"]), options(Some("l80"), 20.0));
        assert_eq!(
            parse_run(&["--buffer-ms", "5", "--mic", "l80"]),
            options(Some("l80"), 5.0)
        );
        assert_eq!(parse_run(&["--buffer-ms", "100"]), options(None, 100.0));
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
            describe_status(&status),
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
        assert_eq!(
            describe_state(&state),
            "microphone: Realtek, 48000 Hz, 2 ch"
        );
        if let State::Running { instead_of, .. } = &mut state {
            *instead_of = Some("Sonar".into());
        }
        assert_eq!(
            describe_state(&state),
            "microphone: Realtek, 48000 Hz, 2 ch (Sonar is the default, but it is virtual)"
        );
        let reason = "it is gone".into();
        assert_eq!(
            describe_state(&State::Waiting { reason }),
            "waiting: it is gone"
        );
    }

    fn device(direction: Direction, name: &str, driver: &str, is_default: bool) -> DeviceInfo {
        DeviceInfo {
            id: name.into(),
            name: name.into(),
            driver: driver.into(),
            direction,
            format: Some(Format {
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
        broken.format = None;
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
  Webcam, unknown format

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
