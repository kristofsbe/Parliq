//! Stateful rational polyphase resampler to the canonical 16 kHz (03 · Clocks, step 3).
//!
//! Output sample `n` sits exactly at input time `n·M/L` (input samples from the stream's
//! first sample), so the filter's delay costs lookahead, never a coordinate shift. Phase is
//! exact across any split of the input: the result is identical whatever the block sizes.
//! Kaiser-windowed sinc, cutoff just under the lower Nyquist, coefficients precomputed per
//! phase; processing never allocates once the input buffer has grown to its working size.

/// Zero crossings of the sinc on each side of the centre.
const ZERO_CROSSINGS: f64 = 16.0;
/// Cutoff as a fraction of the lower Nyquist (leaves a transition band below it).
const ROLLOFF: f64 = 0.92;
const KAISER_BETA: f64 = 8.6;

pub struct Resampler {
    /// Upsample / downsample factors, reduced.
    l: u64,
    m: u64,
    /// Taps on each side of the centre, in input samples.
    half: usize,
    /// `l` phases × `2·half` taps.
    bank: Vec<f32>,
    /// Input not yet fully consumed; `buf[0]` is input index `buf_start`.
    buf: Vec<f32>,
    buf_start: u64,
    /// Total input samples received.
    received: u64,
    /// Next output index.
    produced: u64,
}

fn gcd(a: u64, b: u64) -> u64 {
    if b == 0 { a } else { gcd(b, a % b) }
}

/// Modified Bessel function of the first kind, order 0 (series).
fn bessel_i0(x: f64) -> f64 {
    let (mut sum, mut term, mut k) = (1.0, 1.0, 1.0);
    while term > 1e-12 * sum {
        term *= (x / (2.0 * k)).powi(2);
        sum += term;
        k += 1.0;
    }
    sum
}

impl Resampler {
    pub fn new(input_hz: u32, output_hz: u32) -> Self {
        let g = gcd(u64::from(input_hz), u64::from(output_hz)).max(1);
        let (l, m) = (u64::from(output_hz) / g, u64::from(input_hz) / g);
        // Cutoff in cycles per input sample.
        let fc = 0.5 * (l as f64 / m as f64).min(1.0) * ROLLOFF;
        let passthrough = l == m;
        let half = if passthrough {
            1
        } else {
            (ZERO_CROSSINGS / (2.0 * fc)).ceil() as usize
        };
        let taps = 2 * half;
        let mut bank = vec![0.0f32; l as usize * taps];
        let i0b = bessel_i0(KAISER_BETA);
        for p in 0..l as usize {
            let row = &mut bank[p * taps..(p + 1) * taps];
            if passthrough {
                // Output n = input n exactly: tap `half - 1` (offset 0).
                row[half - 1] = 1.0;
                continue;
            }
            let frac = p as f64 / l as f64;
            let mut sum = 0.0;
            for (k, slot) in row.iter_mut().enumerate() {
                // Distance from the output position to this tap's input sample.
                let d = frac + half as f64 - 1.0 - k as f64;
                let x = 2.0 * fc * d;
                let sinc = if x.abs() < 1e-12 {
                    1.0
                } else {
                    (std::f64::consts::PI * x).sin() / (std::f64::consts::PI * x)
                };
                let r = d / half as f64;
                let w = if r.abs() >= 1.0 {
                    0.0
                } else {
                    bessel_i0(KAISER_BETA * (1.0 - r * r).sqrt()) / i0b
                };
                let h = sinc * w;
                *slot = h as f32;
                sum += h;
            }
            for slot in row.iter_mut() {
                *slot = (f64::from(*slot) / sum) as f32;
            }
        }
        Self {
            l,
            m,
            half,
            bank,
            buf: Vec::new(),
            buf_start: 0,
            received: 0,
            produced: 0,
        }
    }

    /// Input samples needed past an output's position before it can be produced.
    pub fn lookahead(&self) -> usize {
        self.half
    }

    /// Outputs produced so far (the next output's `SampleIndex`).
    pub fn produced(&self) -> u64 {
        self.produced
    }

    /// Feeds input and appends every output that is now fully determined.
    pub fn process(&mut self, input: &[f32], out: &mut Vec<f32>) {
        self.buf.extend_from_slice(input);
        self.received += input.len() as u64;
        self.produce(self.received, u64::MAX, out);
    }

    /// Produces outputs below index `end` while their last tap index is below `available`.
    fn produce(&mut self, available: u64, end: u64, out: &mut Vec<f32>) {
        let taps = 2 * self.half;
        while self.produced < end {
            let pos = self.produced * self.m;
            let i = pos / self.l;
            let p = (pos % self.l) as usize;
            // Taps cover input indices i - half + 1 ..= i + half.
            if i + self.half as u64 >= available {
                break;
            }
            let row = &self.bank[p * taps..(p + 1) * taps];
            let first = i as i64 - self.half as i64 + 1;
            let mut acc = 0.0f32;
            for (k, h) in row.iter().enumerate() {
                let j = first + k as i64;
                if j < self.buf_start as i64 {
                    continue; // before the stream: silence
                }
                let at = (j as u64 - self.buf_start) as usize;
                if let Some(x) = self.buf.get(at) {
                    acc += h * x;
                }
            }
            out.push(acc);
            self.produced += 1;
        }
        // Drop input no future output can reach.
        let next_first = ((self.produced * self.m) / self.l).saturating_sub(self.half as u64);
        if next_first > self.buf_start {
            let n = ((next_first - self.buf_start) as usize).min(self.buf.len());
            self.buf.drain(..n);
            self.buf_start += n as u64;
        }
    }

    /// Ends the stream: outputs up to (exclusive) `end` are produced, treating input past the
    /// last received sample as silence. Used only when the source stopped early (03: the
    /// invented suffix is recorded by the caller).
    pub fn finish_to(&mut self, end: u64, out: &mut Vec<f32>) {
        self.produce(u64::MAX, end, out);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sine(hz: f64, rate: f64, n: usize) -> Vec<f32> {
        (0..n)
            .map(|i| (2.0 * std::f64::consts::PI * hz * i as f64 / rate).sin() as f32 * 0.5)
            .collect()
    }

    fn rms(v: &[f32]) -> f64 {
        (v.iter().map(|x| f64::from(*x).powi(2)).sum::<f64>() / v.len() as f64).sqrt()
    }

    // Protects 03 step 3: exact phase across callback splits (block sizes never change output).
    #[test]
    fn output_is_identical_for_any_block_split() {
        for rate in [48_000, 44_100] {
            let x = sine(440.0, f64::from(rate), rate as usize / 2);
            let mut a = Resampler::new(rate, 16_000);
            let mut whole = Vec::new();
            a.process(&x, &mut whole);
            let mut b = Resampler::new(rate, 16_000);
            let mut split = Vec::new();
            for chunk in x.chunks(509) {
                b.process(chunk, &mut split);
            }
            assert_eq!(whole, split, "{rate} Hz");
        }
    }

    // Protects 03 step 3: output n sits at input time n·M/L (no delay), passband kept,
    // alias band removed.
    #[test]
    fn passband_is_aligned_and_alias_band_is_rejected() {
        let rate = 48_000.0;
        let x = sine(1_000.0, rate, 48_000);
        let mut r = Resampler::new(48_000, 16_000);
        let mut y = Vec::new();
        r.process(&x, &mut y);
        let expect = sine(1_000.0, 16_000.0, y.len());
        let err: f64 = y[200..y.len() - 200]
            .iter()
            .zip(&expect[200..y.len() - 200])
            .map(|(a, b)| f64::from(a - b).abs())
            .fold(0.0, f64::max);
        assert!(
            err < 2e-3,
            "1 kHz differs from the ideal 16 kHz sine by {err}"
        );

        // 12 kHz would alias to 4 kHz at 16 kHz.
        let mut r = Resampler::new(48_000, 16_000);
        let mut y = Vec::new();
        r.process(&sine(12_000.0, rate, 48_000), &mut y);
        let atten = 20.0 * (rms(&y[200..y.len() - 200]) / (0.5 / 2f64.sqrt())).log10();
        assert!(atten < -70.0, "alias only {atten:.1} dB down");
    }

    #[test]
    fn passthrough_at_16k_and_counts_follow_the_ratio() {
        let x = sine(300.0, 16_000.0, 1_000);
        let mut r = Resampler::new(16_000, 16_000);
        let mut y = Vec::new();
        r.process(&x, &mut y);
        assert_eq!(&y[..], &x[..y.len()]);
        assert!(x.len() - y.len() <= r.lookahead());

        let mut r = Resampler::new(44_100, 16_000);
        let mut y = Vec::new();
        r.process(&vec![0.0; 44_100], &mut y);
        r.finish_to(16_000, &mut y);
        assert_eq!(y.len(), 16_000);
    }
}
