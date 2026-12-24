mod common;

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use common::fixture;
use hound::{WavReader, WavSpec};
use tysha::audio::wav::{read_mono_48k, write_mono_48k};

const VOICE: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/voice.wav");

fn tysha_cli(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_tysha-cli"))
        .args(args)
        .output()
        .unwrap()
}

/// A path for a file that does not exist yet.
fn new_file(name: &str) -> PathBuf {
    let path = Path::new(env!("CARGO_TARGET_TMPDIR")).join(name);
    let _ = fs::remove_file(&path);
    path
}

fn stderr(output: &Output) -> String {
    String::from_utf8(output.stderr.clone()).unwrap()
}

fn assert_prints_usage(args: &[&str]) {
    let output = tysha_cli(args);
    let stderr = stderr(&output);

    assert_eq!(output.status.code(), Some(2), "{args:?}");
    assert!(stderr.contains("Usage: tysha-cli devices"), "{stderr}");
    assert!(stderr.contains("tysha-cli denoise"), "{stderr}");
    assert!(stderr.contains("tysha-cli bench"), "{stderr}");
}

#[test]
fn no_command_prints_usage() {
    assert_prints_usage(&[]);
}

#[test]
fn unknown_command_prints_usage() {
    assert_prints_usage(&["foo"]);
}

/// The computers of the CI have no sound card, so an error is fine there, a crash is not.
#[test]
fn devices_does_not_crash() {
    let output = tysha_cli(&["devices"]);
    let stderr = stderr(&output);

    match output.status.code() {
        Some(0) => assert!(String::from_utf8_lossy(&output.stdout).contains("Microphones:")),
        code => assert_eq!(code, Some(1), "{stderr}"),
    }
    assert!(!stderr.contains("panicked"), "{stderr}");
}

#[test]
fn bad_options_print_usage() {
    let out = new_file("bad_options.wav");
    let out = out.to_str().unwrap();
    let bad_options: [&[&str]; 9] = [
        &["--strength", "101"],
        &["--strength", "-1"],
        &["--strength", "abc"],
        &["--strength"],
        &["--engine", "foo"],
        &["--engine"],
        &["--foo"],
        &["third.wav"],
        &["--strength", "50", "third.wav"],
    ];
    for options in bad_options {
        assert_prints_usage(&[&["denoise", VOICE, out], options].concat());
    }
    assert_prints_usage(&["denoise"]);
    let bad_run_options: [&[&str]; 7] = [
        &["--mic"],
        &["--buffer-ms"],
        &["--buffer-ms", "4"],
        &["--buffer-ms", "101"],
        &["--buffer-ms", "abc"],
        &["--foo"],
        &["l80"],
    ];
    for options in bad_run_options {
        assert_prints_usage(&[&["run"], options].concat());
    }
    assert_prints_usage(&["latency"]);
    assert_prints_usage(&["denoise", VOICE]);
    assert!(!Path::new(out).exists());
}

fn assert_strength_0_keeps_the_sound(engine: &str) {
    let out = new_file(&format!("strength_0_{engine}.wav"));
    let options = ["--strength", "0", "--engine", engine];
    let output = tysha_cli(&[&["denoise", VOICE, out.to_str().unwrap()], &options[..]].concat());
    assert!(output.status.success(), "{}", stderr(&output));

    let WavSpec {
        channels,
        sample_rate,
        bits_per_sample,
        ..
    } = WavReader::open(&out).unwrap().spec();
    assert_eq!((channels, sample_rate, bits_per_sample), (1, 48_000, 24));

    let (voice, denoised) = (fixture("voice.wav"), read_mono_48k(&out).unwrap());
    assert_eq!(denoised.len(), voice.len());
    for (a, b) in denoised.iter().zip(&voice) {
        assert!((a - b).abs() <= 1e-4);
    }
}

#[test]
fn strength_0_keeps_the_sound_with_deep_filter() {
    assert_strength_0_keeps_the_sound("df");
}

#[test]
fn strength_0_keeps_the_sound_with_rnnoise() {
    assert_strength_0_keeps_the_sound("rnnoise");
}

#[test]
fn deep_filter_at_full_strength_is_the_default() {
    let input = new_file("one_second.wav");
    write_mono_48k(&input, &fixture("voice.wav")[..48_000]).unwrap();
    let denoise = |name: &str, options: &[&str]| {
        let out = new_file(name);
        let paths = ["denoise", input.to_str().unwrap(), out.to_str().unwrap()];
        let output = tysha_cli(&[&paths, options].concat());
        assert!(output.status.success(), "{}", stderr(&output));
        fs::read(out).unwrap()
    };

    let by_default = denoise("default.wav", &[]);
    assert!(by_default == denoise("df_100.wav", &["--strength", "100", "--engine", "df"]));
    assert!(by_default != denoise("rnnoise_100.wav", &["--engine", "rnnoise"]));
    assert!(by_default != denoise("df_50.wav", &["--strength", "50"]));
}

#[test]
fn refuses_to_overwrite_the_input() {
    let input = new_file("precious.wav");
    fs::copy(VOICE, &input).unwrap();
    let same_file = input.parent().unwrap().join(".").join("PRECIOUS.wav");

    for out in [&input, &same_file] {
        let paths = [input.to_str().unwrap(), out.to_str().unwrap()];
        let output = tysha_cli(&["denoise", paths[0], paths[1], "--engine", "rnnoise"]);

        assert_eq!(output.status.code(), Some(1));
        assert!(stderr(&output).contains("same file"), "{}", stderr(&output));
        assert!(fs::read(&input).unwrap() == fs::read(VOICE).unwrap());
    }
}

#[test]
fn bad_input_leaves_no_output() {
    let not_wav = new_file("not_a_sound.wav");
    fs::write(&not_wav, "this is not a sound").unwrap();
    let out = new_file("no_output.wav");

    for input in [not_wav, new_file("no_such_file.wav")] {
        let output = tysha_cli(&["denoise", input.to_str().unwrap(), out.to_str().unwrap()]);

        assert_eq!(output.status.code(), Some(1));
        let name = input.file_name().unwrap().to_str().unwrap();
        assert!(stderr(&output).contains(name), "{}", stderr(&output));
        assert!(!out.exists());
    }
}
