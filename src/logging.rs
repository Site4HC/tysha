//! Writes a log file: what happens to the devices, and the counters once a minute.
//! Never the sound itself.

use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context, Result};
use tracing_appender::non_blocking::WorkerGuard;
use tracing_appender::rolling::{RollingFileAppender, Rotation};

use crate::audio::engine::{State, Status};

const KEPT_DAYS: usize = 7;
const MINUTE: Duration = Duration::from_secs(60);

/// `%APPDATA%\Tysha\logs`
pub fn default_dir() -> Option<PathBuf> {
    let app_data = PathBuf::from(std::env::var_os("APPDATA")?);
    Some(app_data.join("Tysha").join("logs"))
}

/// Starts the log for the whole program. It works until the result is dropped.
pub fn init(dir: &Path) -> Result<WorkerGuard> {
    std::fs::create_dir_all(dir)
        .with_context(|| format!("cannot create the folder {}", dir.display()))?;
    let file = RollingFileAppender::builder()
        .rotation(Rotation::DAILY)
        .filename_prefix("tysha")
        .filename_suffix("log")
        .max_log_files(KEPT_DAYS)
        .build(dir)?;
    let (writer, guard) = tracing_appender::non_blocking(file);
    let subscriber = tracing_subscriber::fmt()
        .with_writer(writer)
        .with_ansi(false)
        .with_target(false)
        .finish();
    tracing::subscriber::set_global_default(subscriber)?;
    Ok(guard)
}

/// Turns the ever growing counters into one line per minute.
#[derive(Default)]
pub struct MinuteReport {
    minutes: u32,
    /// Underruns, dropped, overflows, xruns and reconnects at the last line.
    before: [u64; 5],
}

impl MinuteReport {
    /// `now` is the time since the start. `status` has the pauses since the last line.
    pub fn line(&mut self, now: Duration, status: impl FnOnce() -> Status) -> Option<String> {
        if now < MINUTE * (self.minutes + 1) {
            return None;
        }
        // Not `+= 1`: after a long sleep of the computer one line is enough.
        self.minutes = (now.as_secs() / MINUTE.as_secs()) as u32;

        let mut status = status();
        let counters = [
            &mut status.underruns,
            &mut status.dropped,
            &mut status.overflows,
            &mut status.xruns,
            &mut status.reconnects,
        ];
        for (counter, before) in counters.into_iter().zip(&mut self.before) {
            let total = *counter;
            *counter = total - *before;
            *before = total;
        }
        Some(match &status.state {
            State::Running { .. } => format!("{}; {status}", status.state),
            State::Waiting { .. } => status.state.to_string(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::audio::devices::Format;
    use crate::audio::engine::State;
    use crate::audio::meter::Level;
    use crate::audio::pipeline::Pauses;

    fn status(underruns: u64) -> Status {
        Status {
            state: State::Running {
                mic: "Realtek".into(),
                format: Format {
                    sample_rate: 48_000,
                    channels: 2,
                },
                instead_of: None,
            },
            level: Level {
                rms_db: -32.14,
                peak_db: -18.42,
            },
            waiting_ms: 19.84,
            correction_ppm: -41.8,
            underruns,
            dropped: 2 * underruns,
            overflows: 0,
            xruns: 0,
            reconnects: 0,
            pauses: Pauses {
                mic_ms: 10.12,
                cable_ms: 11.0,
                processing_ms: 1.96,
            },
            low_priority: false,
        }
    }

    #[test]
    fn one_line_per_minute_with_the_counts_of_that_minute() {
        let mut report = MinuteReport::default();
        let mut lines = Vec::new();
        // Ticks every 100 ms for 180 s, one underrun every 20 s, none in the last minute.
        for tick in 1..=1800 {
            let underruns = (tick / 200).min(6);
            let now = Duration::from_millis(100 * tick);
            lines.extend(report.line(now, || status(underruns)));
        }

        assert_eq!(lines.len(), 3);
        for line in &lines[..2] {
            assert!(line.contains("underruns=3 dropped=6 overflows=0"), "{line}");
        }
        assert!(lines[2].contains("underruns=0 dropped=0"), "{}", lines[2]);
    }

    #[test]
    fn line_has_only_numbers_about_the_sound() {
        let mut report = MinuteReport::default();
        let line = report.line(Duration::from_secs(60), || status(1));

        assert_eq!(
            line.unwrap(),
            "microphone: Realtek, 48000 Hz, 2 ch; rms=-32.1 peak=-18.4 dBFS \
             waiting=19.8ms drift=+42ppm underruns=1 dropped=2 overflows=0 xruns=0 \
             reconnects=0 pauses mic=10.1 cable=11.0 processing=2.0ms"
        );
    }

    #[test]
    fn waiting_has_no_numbers() {
        let mut report = MinuteReport::default();
        let reason = "there is no such microphone".to_string();
        let mut waiting = status(1);
        waiting.state = State::Waiting { reason };
        let line = report.line(Duration::from_secs(60), || waiting);

        assert_eq!(line.unwrap(), "waiting: there is no such microphone");
    }

    #[test]
    fn default_folder_is_in_appdata() {
        let dir = default_dir().unwrap();
        assert!(dir.ends_with(r"Tysha\logs"), "{}", dir.display());
    }
}
