//! Host-clock ↔ sample-clock calibration (03 · Clocks, 12 §S8 "calibrated
//! monotonic clock, ≤ 2 ms drift over 120 s").
//!
//! A device's sample clock runs at its nominal rate only approximately. The
//! fit below estimates the real rate from (device sample, host ns) pairs and
//! reports two things: how far a naive nominal-rate projection drifts over the
//! run, and the worst residual of the calibrated (fitted) projection. The
//! second number is the one 12 §S8 gates.

/// Result of fitting host time against device sample position.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DriftReport {
    pub points: usize,
    pub span_s: f64,
    pub nominal_rate_hz: f64,
    /// Least-squares sample rate measured against the host clock.
    pub fitted_rate_hz: f64,
    /// `(fitted − nominal) / nominal`, parts per million.
    pub rate_error_ppm: f64,
    /// Host time elapsed minus nominal-rate time elapsed, at the last point
    /// (what an uncalibrated projection would be off by), ms.
    pub nominal_drift_ms: f64,
    /// Worst |host − calibrated projection| over the run, ms.
    pub calibrated_max_residual_ms: f64,
}

/// Fits `points` = (device sample, host ns), in order. `None` with < 2 points
/// or no sample spread.
pub fn fit_drift(points: &[(u64, u64)], nominal_rate_hz: f64) -> Option<DriftReport> {
    let (&(s0, t0), &(s_last, t_last)) = (points.first()?, points.last()?);
    if points.len() < 2 || s_last == s0 || nominal_rate_hz <= 0.0 {
        return None;
    }
    // Centered, one-pass (Welford) co-moments on offsets from the first point
    // keep the sums well-conditioned for long runs.
    let (mut n, mut mx, mut my, mut cxy, mut m2x) = (0.0f64, 0.0, 0.0, 0.0, 0.0);
    for &(s, t) in points {
        let x = s.wrapping_sub(s0) as f64;
        let y = t.wrapping_sub(t0) as f64;
        n += 1.0;
        let dx = x - mx;
        mx += dx / n;
        my += (y - my) / n;
        cxy += dx * (y - my);
        m2x += dx * (x - mx);
    }
    if m2x == 0.0 {
        return None;
    }
    let ns_per_sample = cxy / m2x;
    let intercept = my - ns_per_sample * mx;
    let mut worst = 0.0f64;
    for &(s, t) in points {
        let x = s.wrapping_sub(s0) as f64;
        let y = t.wrapping_sub(t0) as f64;
        worst = worst.max((y - (intercept + ns_per_sample * x)).abs());
    }
    let fitted_rate_hz = 1e9 / ns_per_sample;
    let dx = s_last.wrapping_sub(s0) as f64;
    let dy = t_last.wrapping_sub(t0) as f64;
    Some(DriftReport {
        points: points.len(),
        span_s: dy / 1e9,
        nominal_rate_hz,
        fitted_rate_hz,
        rate_error_ppm: (fitted_rate_hz - nominal_rate_hz) / nominal_rate_hz * 1e6,
        nominal_drift_ms: (dy - dx / nominal_rate_hz * 1e9) / 1e6,
        calibrated_max_residual_ms: worst / 1e6,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    // Protects the 12 §S8 clock gate's arithmetic: a 48 kHz device running
    // +50 ppm fast over 120 s drifts ~6 ms against a nominal projection, while
    // the calibrated fit recovers the rate and leaves only the timestamp jitter.
    #[test]
    fn recovers_rate_error_and_separates_drift_from_jitter() {
        let true_rate = 48_000.0 * (1.0 + 50e-6);
        let points: Vec<(u64, u64)> = (0..11_250u64)
            .map(|i| {
                let s = i * 512;
                let jitter = if i % 2 == 0 { 20_000.0 } else { -20_000.0 }; // ±20 µs
                let t = 7e12 + s as f64 / true_rate * 1e9 + jitter;
                (s, t as u64)
            })
            .collect();
        let r = fit_drift(&points, 48_000.0).expect("fit");
        assert!((r.rate_error_ppm - 50.0).abs() < 0.1, "{r:?}");
        assert!((r.nominal_drift_ms + 6.0).abs() < 0.1, "{r:?}");
        assert!(r.calibrated_max_residual_ms < 0.021, "{r:?}");
        assert!((r.span_s - 120.0).abs() < 0.1);
    }
}
