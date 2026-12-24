use std::f32::consts::TAU;
use std::fs;
use std::path::PathBuf;

use hound::{SampleFormat, WavReader, WavSpec, WavWriter};
use tysha::audio::wav::{read_mono_48k, write_mono_48k};

fn temp_path(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(name)
}

fn spec(channels: u16, sample_rate: u32, bits_per_sample: u16) -> WavSpec {
    WavSpec {
        channels,
        sample_rate,
        bits_per_sample,
        sample_format: SampleFormat::Int,
    }
}

fn float_spec() -> WavSpec {
    WavSpec {
        sample_format: SampleFormat::Float,
        ..spec(1, 48_000, 32)
    }
}

fn write<S: hound::Sample + Copy>(name: &str, spec: WavSpec, samples: &[S]) -> PathBuf {
    let path = temp_path(name);
    let mut writer = WavWriter::create(&path, spec).unwrap();
    for &sample in samples {
        writer.write_sample(sample).unwrap();
    }
    writer.finalize().unwrap();
    path
}

fn assert_close(actual: &[f32], expected: &[f32], tolerance: f32) {
    assert_eq!(actual.len(), expected.len());
    for (i, (a, e)) in actual.iter().zip(expected).enumerate() {
        assert!((a - e).abs() <= tolerance, "sample {i}: {a} != {e}");
    }
}

fn sine_1khz(sample_rate: u32) -> Vec<f32> {
    (0..sample_rate)
        .map(|i| 0.5 * (TAU * 1000.0 * i as f32 / sample_rate as f32).sin())
        .collect()
}

#[test]
fn reads_every_bit_depth() {
    for bits in [16u16, 24, 32] {
        let half = 1i32 << (bits - 2);
        let name = format!("int{bits}.wav");
        let path = write(&name, spec(1, 48_000, bits), &[half, -half / 2]);
        assert_close(
            &read_mono_48k(&path).unwrap(),
            &[0.5, -0.25],
            1.0 / 32_768.0,
        );
    }

    let path = write("float32.wav", float_spec(), &[0.5f32, -0.25]);
    assert_close(&read_mono_48k(&path).unwrap(), &[0.5, -0.25], 0.0);
}

#[test]
fn mixes_stereo_to_mono() {
    let stereo = WavSpec {
        channels: 2,
        ..float_spec()
    };
    let path = write("stereo.wav", stereo, &[0.5f32, -0.1, 0.0, 0.4]);
    assert_close(&read_mono_48k(&path).unwrap(), &[0.2, 0.2], 1e-6);
}

#[test]
fn resamples_without_shift() {
    let ideal = sine_1khz(48_000);
    for rate in [11_025, 16_000, 22_050, 44_100, 96_000] {
        let wav_spec = WavSpec {
            sample_rate: rate,
            ..float_spec()
        };
        let path = write(&format!("sine{rate}.wav"), wav_spec, &sine_1khz(rate));
        let resampled = read_mono_48k(&path).unwrap();

        assert_eq!(resampled.len(), 48_000, "{rate} Hz");
        // The edges ring a little, because the sine starts and stops abruptly.
        assert_close(&resampled[4_800..43_200], &ideal[4_800..43_200], 0.01);
    }
}

#[test]
fn rejects_bad_files() {
    let not_wav = temp_path("text.wav");
    fs::write(&not_wav, "this is not a sound").unwrap();
    let bad_files = [
        (
            write::<i16>("empty.wav", spec(1, 48_000, 16), &[]),
            "no sound",
        ),
        (
            write("nan.wav", float_spec(), &[0.0f32, f32::NAN]),
            "broken",
        ),
        (
            write("too_loud.wav", float_spec(), &[0.0f32, 1e20]),
            "broken",
        ),
        (
            write("three.wav", spec(3, 48_000, 16), &[0i16, 0, 0]),
            "3 channels",
        ),
        (write("slow.wav", spec(1, 1_000, 16), &[0i16]), "1000 Hz"),
        (
            write("fast.wav", spec(1, 1_000_000, 16), &[0i16]),
            "1000000 Hz",
        ),
        (not_wav, "not a WAV file"),
        (temp_path("missing.wav"), "missing.wav"),
    ];
    for (path, reason) in bad_files {
        let error = format!("{:#}", read_mono_48k(&path).unwrap_err());
        assert!(error.contains(reason), "{error}");
        // The user must see which file is bad.
        let name = path.file_name().unwrap().to_str().unwrap();
        assert!(error.contains(name), "{error}");
    }
}

#[test]
fn writes_24_bit_mono_and_clamps() {
    let path = temp_path("written.wav");
    write_mono_48k(&path, &[0.25, 1.5, -1.5]).unwrap();

    assert_eq!(WavReader::open(&path).unwrap().spec(), spec(1, 48_000, 24));
    assert_close(&read_mono_48k(&path).unwrap(), &[0.25, 1.0, -1.0], 1e-6);
}
