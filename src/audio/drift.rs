//! Keeps the amount of waiting sound steady while the microphone and the cable run on
//! slightly different clocks. See ADR-0003.

/// 0.1 %, which shifts the pitch by 1.7 cents. Nobody hears that.
pub const MAX_CORRECTION: f64 = 0.001;

/// Sound comes in packets of 10 ms or more, so single readings jump. This evens them out.
const SMOOTHING_MS: f64 = 4000.0;
/// Correction for every ms of difference from the target. Twice as much follows every
/// late packet, half as much needs more than a minute to learn the drift.
const PROPORTIONAL: f64 = 1e-4;
/// Correction that every ms of difference adds each second. It learns the drift itself.
const INTEGRAL: f64 = 2.5e-6;

pub struct DriftController {
    target_ms: f64,
    smoothed_ms: Option<f64>,
    learned: f64,
}

impl DriftController {
    pub fn new(target_ms: f64) -> Self {
        Self {
            target_ms,
            smoothed_ms: None,
            learned: 0.0,
        }
    }

    /// Forgets how much was waiting, but keeps what it has learned about the clocks.
    pub fn restart(&mut self) {
        self.smoothed_ms = None;
    }

    /// Call it regularly with the average amount of sound that waited since the last call.
    /// Returns what to multiply the resampling ratio by. Below 1 the sound is used up faster.
    pub fn update(&mut self, waiting_ms: f64, elapsed_ms: f64) -> f64 {
        let previous = self.smoothed_ms.unwrap_or(waiting_ms);
        let weight = elapsed_ms / (SMOOTHING_MS + elapsed_ms);
        let smoothed = previous + (waiting_ms - previous) * weight;
        self.smoothed_ms = Some(smoothed);

        let excess_ms = smoothed - self.target_ms;
        let learned = self.learned + excess_ms * INTEGRAL * elapsed_ms / 1000.0;
        let wanted = excess_ms * PROPORTIONAL + learned;
        let correction = wanted.clamp(-MAX_CORRECTION, MAX_CORRECTION);
        // At the limit there is nothing to learn: the difference is not from the clocks.
        if correction == wanted {
            self.learned = learned;
        }
        1.0 - correction
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const TARGET_MS: f64 = 20.0;
    const PACKET_MS: f64 = 10.0;

    /// A buffer between two devices with different clocks, without any sound.
    struct Simulation {
        controller: DriftController,
        /// How much faster the microphone is.
        drift_ppm: f64,
        ratio: f64,
        waiting_ms: f64,
        now_ms: u64,
        packets: u64,
        next_packet_ms: f64,
        seed: u32,
    }

    /// Averages over one second.
    struct Second {
        waiting_ms: f64,
        correction_ppm: f64,
    }

    impl Simulation {
        fn new(controller: DriftController, drift_ppm: f64) -> Self {
            Self {
                controller,
                drift_ppm,
                ratio: 1.0,
                waiting_ms: TARGET_MS,
                now_ms: 0,
                packets: 0,
                next_packet_ms: 0.0,
                seed: 1,
            }
        }

        /// From -5 to 5 ms (xorshift32).
        fn jitter_ms(&mut self) -> f64 {
            self.seed ^= self.seed << 13;
            self.seed ^= self.seed >> 17;
            self.seed ^= self.seed << 5;
            (f64::from(self.seed) / f64::from(u32::MAX) - 0.5) * 10.0
        }

        fn run_second(&mut self) -> Second {
            let (mut waiting_sum, mut correction_sum, mut frame_sum) = (0.0, 0.0, 0.0);
            for _ in 0..1000 {
                self.now_ms += 1;
                while self.next_packet_ms <= self.now_ms as f64 {
                    self.waiting_ms += PACKET_MS * self.ratio;
                    self.packets += 1;
                    let on_time = self.packets as f64 * PACKET_MS / (1.0 + self.drift_ppm / 1e6);
                    self.next_packet_ms = on_time + self.jitter_ms();
                }
                if self.now_ms.is_multiple_of(10) {
                    self.waiting_ms -= PACKET_MS;
                }
                waiting_sum += self.waiting_ms;
                frame_sum += self.waiting_ms;
                if self.now_ms.is_multiple_of(10) {
                    self.ratio = self.controller.update(frame_sum / 10.0, 10.0);
                    frame_sum = 0.0;
                }
                correction_sum += (self.ratio - 1.0) * 1e6;
            }
            Second {
                waiting_ms: waiting_sum / 1000.0,
                correction_ppm: correction_sum / 1000.0,
            }
        }

        /// The packets come at random moments, so the target is checked against the
        /// average over a second.
        fn assert_steady(&mut self, seconds: usize) -> f64 {
            let mut correction_sum = 0.0;
            for second in 0..seconds {
                let Second {
                    waiting_ms,
                    correction_ppm,
                } = self.run_second();
                assert!(
                    (waiting_ms - TARGET_MS).abs() <= 2.0,
                    "{waiting_ms:.2} ms waiting at second {second}"
                );
                correction_sum += correction_ppm;
            }
            correction_sum / seconds as f64
        }
    }

    #[test]
    fn an_hour_of_drift_is_corrected() {
        for drift_ppm in [100.0, -100.0] {
            let mut simulation = Simulation::new(DriftController::new(TARGET_MS), drift_ppm);
            for _ in 0..60 {
                simulation.run_second();
            }
            let correction_ppm = simulation.assert_steady(3540);

            // A fast microphone needs its sound to be used up faster.
            assert!(
                (correction_ppm + drift_ppm).abs() <= 20.0,
                "corrected by {correction_ppm:.1} ppm"
            );
        }
    }

    #[test]
    fn no_drift_means_no_correction() {
        let mut simulation = Simulation::new(DriftController::new(TARGET_MS), 0.0);
        for _ in 0..60 {
            simulation.run_second();
        }
        let correction_ppm = simulation.assert_steady(600);

        assert!(correction_ppm.abs() < 5.0, "{correction_ppm:.1} ppm");
    }

    #[test]
    fn correction_never_exceeds_the_limit() {
        for (waiting_ms, limit) in [(0.0, 1.0 + MAX_CORRECTION), (500.0, 1.0 - MAX_CORRECTION)] {
            let mut controller = DriftController::new(TARGET_MS);
            let ratios: Vec<f64> = (0..6000)
                .map(|_| controller.update(waiting_ms, 10.0))
                .collect();

            let allowed = 1.0 - MAX_CORRECTION..=1.0 + MAX_CORRECTION;
            assert!(ratios.iter().all(|ratio| allowed.contains(ratio)));
            assert_eq!(*ratios.last().unwrap(), limit);
        }
    }

    #[test]
    fn restart_keeps_the_learned_drift() {
        let mut simulation = Simulation::new(DriftController::new(TARGET_MS), 100.0);
        for _ in 0..120 {
            simulation.run_second();
        }
        simulation.controller.update(500.0, 10.0);
        simulation.controller.restart();

        let correction_ppm = (simulation.controller.update(TARGET_MS, 10.0) - 1.0) * 1e6;
        assert!(
            (correction_ppm + 100.0).abs() <= 20.0,
            "{correction_ppm:.1} ppm"
        );
    }

    #[test]
    fn recovers_after_saturation() {
        for waiting_ms in [0.0, 500.0] {
            let mut controller = DriftController::new(TARGET_MS);
            for _ in 0..6000 {
                controller.update(waiting_ms, 10.0);
            }
            let mut simulation = Simulation::new(controller, 0.0);
            for _ in 0..60 {
                simulation.run_second();
            }
            simulation.assert_steady(60);
        }
    }
}
