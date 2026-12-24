//! Measures how loud the sound is.

/// Loudness in dBFS: 0 is the loudest possible sound.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Level {
    pub rms_db: f32,
    pub peak_db: f32,
}

impl Level {
    pub const SILENCE: Self = Self {
        rms_db: -100.0,
        peak_db: -100.0,
    };
}

#[derive(Default)]
pub struct Meter {
    power_sum: f64,
    count: usize,
    peak: f32,
}

impl Meter {
    pub fn push(&mut self, samples: &[f32]) {
        for &sample in samples {
            self.power_sum += f64::from(sample * sample);
            self.peak = self.peak.max(sample.abs());
        }
        self.count += samples.len();
    }

    /// The level of everything pushed since the last call.
    pub fn take(&mut self) -> Level {
        let Self {
            power_sum,
            count,
            peak,
        } = std::mem::take(self);
        let rms = (power_sum / count.max(1) as f64).sqrt() as f32;
        Level {
            rms_db: to_db(rms),
            peak_db: to_db(peak),
        }
    }
}

fn to_db(amplitude: f32) -> f32 {
    (20.0 * amplitude.log10()).max(Level::SILENCE.rms_db)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sine(amplitude: f32) -> Vec<f32> {
        let step = std::f32::consts::TAU / 48.0;
        (0..4800)
            .map(|i| amplitude * (i as f32 * step).sin())
            .collect()
    }

    #[test]
    fn measures_a_sine() {
        let mut meter = Meter::default();
        for part in sine(0.5).chunks(480) {
            meter.push(part);
        }
        let level = meter.take();

        assert!((level.peak_db + 6.0).abs() <= 0.1, "{level:?}");
        assert!((level.rms_db + 9.0).abs() <= 0.1, "{level:?}");
    }

    #[test]
    fn silence_and_nothing_are_the_lowest_level() {
        let mut meter = Meter::default();
        assert_eq!(meter.take(), Level::SILENCE);
        meter.push(&[0.0; 480]);
        assert_eq!(meter.take(), Level::SILENCE);
    }

    #[test]
    fn take_starts_over() {
        let mut meter = Meter::default();
        meter.push(&sine(0.5));
        meter.take();
        meter.push(&sine(0.05));

        assert!((meter.take().peak_db + 26.0).abs() <= 0.1);
    }
}
