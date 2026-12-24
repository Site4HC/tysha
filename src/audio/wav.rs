//! Reads and writes WAV files, for `tysha-cli` and tests only.

use std::ops::RangeInclusive;
use std::path::Path;

use anyhow::{Context, Result, ensure};
use hound::{SampleFormat, WavReader, WavSpec, WavWriter};
use rubato::audioadapter_buffers::direct::InterleavedSlice;
use rubato::{Fft, FixedSync, Resampler};

use super::SAMPLE_RATE;

/// The largest 24-bit sample, and how many steps there are from 0 to 1.
const MAX_24_BIT: i32 = (1 << 23) - 1;
const STEPS_24_BIT: f32 = (1 << 23) as f32;

/// Anything else is a damaged header, not a real recording.
const SAMPLE_RATES: RangeInclusive<u32> = 4_000..=768_000;

/// Float files may go a little above 1, but not this far. Absurd samples overflow
/// inside the denoisers and break everything that comes after them.
const MAX_SAMPLE: f32 = 1000.0;

const MIN_RESAMPLER_CHUNK: usize = 1024;

/// Reads a mono or stereo WAV of any sample rate as 48 kHz mono.
pub fn read_mono_48k(path: &Path) -> Result<Vec<f32>> {
    read(path).with_context(|| format!("cannot read {}", path.display()))
}

/// Writes a 24-bit WAV. Samples louder than 1 are cut to 1.
pub fn write_mono_48k(path: &Path, samples: &[f32]) -> Result<()> {
    write(path, samples).with_context(|| format!("cannot write {}", path.display()))
}

fn read(path: &Path) -> Result<Vec<f32>> {
    let reader = WavReader::open(path).map_err(|error| match error {
        hound::Error::FormatError(reason) => anyhow::anyhow!("not a WAV file: {reason}"),
        other => other.into(),
    })?;
    let spec = reader.spec();
    ensure!(
        spec.channels == 1 || spec.channels == 2,
        "the file has {} channels, only mono and stereo are supported",
        spec.channels
    );
    ensure!(
        SAMPLE_RATES.contains(&spec.sample_rate),
        "the sample rate {} Hz is not supported",
        spec.sample_rate
    );

    let interleaved: Vec<f32> = match spec.sample_format {
        SampleFormat::Float => reader.into_samples::<f32>().collect::<Result<_, _>>()?,
        SampleFormat::Int => {
            let full_scale = 2f32.powi(i32::from(spec.bits_per_sample) - 1);
            reader
                .into_samples::<i32>()
                .map(|sample| Ok(sample? as f32 / full_scale))
                .collect::<Result<_, hound::Error>>()?
        }
    };
    ensure!(!interleaved.is_empty(), "there is no sound in the file");
    ensure!(
        interleaved.iter().all(|s| s.abs() <= MAX_SAMPLE),
        "the file has broken samples (NaN, infinity or far too loud)"
    );

    let channels = usize::from(spec.channels);
    let mono: Vec<f32> = interleaved
        .chunks_exact(channels)
        .map(|frame| frame.iter().sum::<f32>() / channels as f32)
        .collect();
    if spec.sample_rate == SAMPLE_RATE {
        return Ok(mono);
    }
    resample_to_48k(&mono, spec.sample_rate)
}

pub(super) fn resample_to_48k(samples: &[f32], sample_rate: u32) -> Result<Vec<f32>> {
    let (from, to) = (sample_rate as usize, SAMPLE_RATE as usize);
    // rubato works in blocks of this many input samples. With an odd total it puts
    // the middle of its filter half a sample off, so the chunk has an even number of them.
    let block = from / gcd(from, to);
    let chunk = MIN_RESAMPLER_CHUNK.next_multiple_of(2 * block);
    let mut resampler = Fft::<f32>::new(from, to, chunk, 1, FixedSync::Both)?;
    let input = InterleavedSlice::new(samples, 1, samples.len())?;
    // Unlike `process`, this also removes the delay of the resampler.
    let mut resampled = resampler
        .process_all(&input, samples.len(), None)?
        .take_data();
    resampled.truncate((samples.len() * to).div_ceil(from));
    Ok(resampled)
}

fn gcd(a: usize, b: usize) -> usize {
    if b == 0 { a } else { gcd(b, a % b) }
}

fn write(path: &Path, samples: &[f32]) -> Result<()> {
    let spec = WavSpec {
        channels: 1,
        sample_rate: SAMPLE_RATE,
        bits_per_sample: 24,
        sample_format: SampleFormat::Int,
    };
    let mut writer = WavWriter::create(path, spec)?;
    for sample in samples {
        let steps = (sample * STEPS_24_BIT).round() as i32;
        writer.write_sample(steps.clamp(-MAX_24_BIT - 1, MAX_24_BIT))?;
    }
    writer.finalize()?;
    Ok(())
}
