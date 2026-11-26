//! Stateful log-mel front end (05 §2.1–2.2): the NeMo `AudioToMelSpectrogramPreprocessor`
//! of the FastConformer models, computed incrementally over one contiguous stream.
//!
//! Frame `m` is the STFT of the pre-emphasised stream centred on sample `m * hop` (NeMo's
//! `center=True` with constant zero padding), so the frames a stream yields do not depend on
//! how the samples are split into pushes: live, batch and replay see identical mel. Each
//! frame is `ln(mel_power + 2^-24)` over `n_mels` Slaney-normalised triangular filters, with
//! no per-feature normalisation (`feature_norm: none`, streaming Nemotron).
//!
//! The FFT, power and filterbank run in `f64` and round once to `f32`, so the output
//! matches an `f64` reference to `< 1e-4` (the 05 parity rule); the bundled Core ML
//! preprocessor computes the same graph in FP16 and is only a loose cross-check.
//!
//! Portable pure Rust (R2c): no allocation per frame after construction.

use std::f64::consts::PI;

/// NeMo FastConformer preprocessor settings (05 §2.2).
#[derive(Clone, Debug, PartialEq)]
pub struct MelConfig {
    pub sample_rate: u32,
    pub n_fft: usize,
    pub win_length: usize,
    pub hop: usize,
    pub n_mels: usize,
    pub preemph: f64,
    pub log_guard: f64,
}

impl MelConfig {
    /// Nemotron Speech Streaming EN / Parakeet: 512-point FFT, 25 ms Hann, 10 ms hop,
    /// 128 Slaney mel bins, pre-emphasis 0.97, log guard 2^-24.
    pub fn nemo_128() -> Self {
        Self {
            sample_rate: 16_000,
            n_fft: 512,
            win_length: 400,
            hop: 160,
            n_mels: 128,
            preemph: 0.97,
            log_guard: (2.0f64).powi(-24),
        }
    }
}

/// Real FFT of a power-of-two length `n` through one `n / 2`-point complex FFT.
struct RealFft {
    n: usize,
    /// Bit-reversal permutation of the half-length FFT.
    rev: Vec<usize>,
    /// `e^{-2πik/(n/2)}` for the half-length FFT.
    tw_half: Vec<(f64, f64)>,
    /// `e^{-2πik/n}` for the split step.
    tw_full: Vec<(f64, f64)>,
    z: Vec<(f64, f64)>,
}

impl RealFft {
    fn new(n: usize) -> Self {
        assert!(n.is_power_of_two() && n >= 4, "FFT length {n}");
        let h = n / 2;
        let bits = h.trailing_zeros();
        let rev = (0..h)
            .map(|i| i.reverse_bits() >> (usize::BITS - bits))
            .collect();
        let tw = |len: usize, k: usize| {
            let a = -2.0 * PI * k as f64 / len as f64;
            (a.cos(), a.sin())
        };
        Self {
            n,
            rev,
            tw_half: (0..h / 2).map(|k| tw(h, k)).collect(),
            tw_full: (0..h).map(|k| tw(n, k)).collect(),
            z: vec![(0.0, 0.0); h],
        }
    }

    /// Writes `|X[k]|^2` for `k = 0..=n/2` of the real input `x` (length `n`).
    fn power(&mut self, x: &[f64], out: &mut [f64]) {
        let h = self.n / 2;
        for (i, z) in self.z.iter_mut().enumerate() {
            let j = self.rev[i];
            *z = (x[2 * j], x[2 * j + 1]);
        }
        let mut len = 2;
        while len <= h {
            let half = len / 2;
            let step = h / len;
            for block in self.z.chunks_exact_mut(len) {
                let (lo, hi) = block.split_at_mut(half);
                for (k, (a, b)) in lo.iter_mut().zip(hi.iter_mut()).enumerate() {
                    let (wr, wi) = self.tw_half[k * step];
                    let (tr, ti) = (b.0 * wr - b.1 * wi, b.0 * wi + b.1 * wr);
                    *b = (a.0 - tr, a.1 - ti);
                    *a = (a.0 + tr, a.1 + ti);
                }
            }
            len *= 2;
        }
        // Split the packed spectrum: X[k] = E[k] + W^k O[k].
        let (z0r, z0i) = self.z[0];
        out[0] = (z0r + z0i) * (z0r + z0i);
        out[h] = (z0r - z0i) * (z0r - z0i);
        for k in 1..h {
            let (ar, ai) = self.z[k];
            let (br, bi) = self.z[h - k];
            // E = (Z[k] + conj Z[h-k]) / 2, O = (Z[k] - conj Z[h-k]) / 2i
            let (er, ei) = (0.5 * (ar + br), 0.5 * (ai - bi));
            let (or, oi) = (0.5 * (ai + bi), -0.5 * (ar - br));
            let (wr, wi) = self.tw_full[k];
            let (xr, xi) = (er + or * wr - oi * wi, ei + or * wi + oi * wr);
            out[k] = xr * xr + xi * xi;
        }
    }
}

/// Slaney mel scale (librosa `htk=False`).
fn hz_to_mel(f: f64) -> f64 {
    let f_sp = 200.0 / 3.0;
    let min_log_hz = 1000.0;
    if f < min_log_hz {
        f / f_sp
    } else {
        min_log_hz / f_sp + (f / min_log_hz).ln() / ((6.4f64).ln() / 27.0)
    }
}

fn mel_to_hz(m: f64) -> f64 {
    let f_sp = 200.0 / 3.0;
    let min_log_mel = 1000.0 / f_sp;
    if m < min_log_mel {
        m * f_sp
    } else {
        1000.0 * (((6.4f64).ln() / 27.0) * (m - min_log_mel)).exp()
    }
}

/// One triangular filter: weights for bins `start..start + w.len()`.
struct Filter {
    start: usize,
    w: Vec<f64>,
}

/// librosa `filters.mel(sr, n_fft, n_mels, fmin=0, fmax=sr/2, norm="slaney")`, sparse.
fn slaney_filterbank(c: &MelConfig) -> Vec<Filter> {
    let bins = c.n_fft / 2 + 1;
    let sr = f64::from(c.sample_rate);
    let fft_hz: Vec<f64> = (0..bins).map(|k| k as f64 * sr / c.n_fft as f64).collect();
    let (lo, hi) = (hz_to_mel(0.0), hz_to_mel(sr / 2.0));
    let pts: Vec<f64> = (0..c.n_mels + 2)
        .map(|i| mel_to_hz(lo + (hi - lo) * i as f64 / (c.n_mels + 1) as f64))
        .collect();
    (0..c.n_mels)
        .map(|i| {
            let (l, m, r) = (pts[i], pts[i + 1], pts[i + 2]);
            let norm = 2.0 / (r - l);
            let dense: Vec<f64> = fft_hz
                .iter()
                .map(|&f| {
                    let lower = (f - l) / (m - l);
                    let upper = (r - f) / (r - m);
                    lower.min(upper).max(0.0) * norm
                })
                .collect();
            let start = dense.iter().position(|&w| w > 0.0).unwrap_or(0);
            let end = dense
                .iter()
                .rposition(|&w| w > 0.0)
                .map_or(start, |e| e + 1);
            Filter {
                start,
                w: dense[start..end].to_vec(),
            }
        })
        .collect()
}

/// Incremental log-mel over one stream that starts at its sample 0.
pub struct StatefulMel {
    cfg: MelConfig,
    /// The Hann window (`periodic=False`), zero-padded and centred to `n_fft`.
    window: Vec<f64>,
    filters: Vec<Filter>,
    fft: RealFft,
    /// Pre-emphasised samples of the centre-padded stream from `buf_start` on.
    buf: Vec<f64>,
    /// Padded-stream index of `buf[0]` (the stream's sample `s` is padded index `s + n_fft/2`).
    buf_start: usize,
    /// The previous raw sample, for pre-emphasis.
    prev: f64,
    /// Frames emitted so far.
    frames: u64,
    frame: Vec<f64>,
    power: Vec<f64>,
}

impl StatefulMel {
    pub fn new(cfg: MelConfig) -> Self {
        let off = (cfg.n_fft - cfg.win_length) / 2;
        let mut window = vec![0.0; cfg.n_fft];
        let denom = (cfg.win_length - 1) as f64;
        for i in 0..cfg.win_length {
            window[off + i] = 0.5 - 0.5 * (2.0 * PI * i as f64 / denom).cos();
        }
        let filters = slaney_filterbank(&cfg);
        let mut buf = Vec::with_capacity(cfg.n_fft * 4);
        // `center=True`, constant padding: n_fft/2 zeros before the first sample.
        buf.resize(cfg.n_fft / 2, 0.0);
        Self {
            window,
            filters,
            fft: RealFft::new(cfg.n_fft),
            buf,
            buf_start: 0,
            prev: 0.0,
            frames: 0,
            frame: vec![0.0; cfg.n_fft],
            power: vec![0.0; cfg.n_fft / 2 + 1],
            cfg,
        }
    }

    pub fn config(&self) -> &MelConfig {
        &self.cfg
    }

    /// Frames emitted so far; frame `m` is centred on stream sample `m * hop`.
    pub fn frames(&self) -> u64 {
        self.frames
    }

    /// Stream samples pushed so far.
    pub fn samples(&self) -> u64 {
        (self.buf_start + self.buf.len() - self.cfg.n_fft / 2) as u64
    }

    /// Stream samples needed before frame `m` can be emitted (its right half-window).
    pub fn samples_for_frame(&self, m: u64) -> u64 {
        m * self.cfg.hop as u64 + (self.cfg.n_fft / 2) as u64
    }

    /// Appends samples and writes every frame they complete to `out`, frame-major
    /// (`n_mels` values per frame).
    pub fn push(&mut self, samples: &[f32], out: &mut Vec<f32>) {
        for &s in samples {
            let x = f64::from(s);
            self.buf.push(x - self.cfg.preemph * self.prev);
            self.prev = x;
        }
        self.emit(out);
    }

    /// Like [`push`](Self::push) with `n` zero samples (lead-in, trailing silence).
    pub fn push_zeros(&mut self, n: usize, out: &mut Vec<f32>) {
        let mut left = n;
        // First zero still carries -preemph * prev; the rest are exact zeros.
        if left > 0 {
            self.buf.push(-self.cfg.preemph * self.prev);
            self.prev = 0.0;
            left -= 1;
        }
        self.buf.resize(self.buf.len() + left, 0.0);
        self.emit(out);
    }

    fn emit(&mut self, out: &mut Vec<f32>) {
        let (n_fft, hop) = (self.cfg.n_fft, self.cfg.hop);
        loop {
            let at = self.frames as usize * hop;
            let Some(off) = at.checked_sub(self.buf_start) else {
                break;
            };
            if off + n_fft > self.buf.len() {
                break;
            }
            for ((f, &x), &w) in self
                .frame
                .iter_mut()
                .zip(&self.buf[off..off + n_fft])
                .zip(&self.window)
            {
                *f = x * w;
            }
            self.fft.power(&self.frame, &mut self.power);
            for fl in &self.filters {
                let e: f64 =
                    fl.w.iter()
                        .zip(&self.power[fl.start..])
                        .map(|(w, p)| w * p)
                        .sum();
                // f32 ln: < 1e-6 absolute in log-mel, and cheaper than f64.
                out.push(((e + self.cfg.log_guard) as f32).ln());
            }
            self.frames += 1;
        }
        // Keep only what the next frame still needs.
        let next = self.frames as usize * hop;
        if next > self.buf_start {
            let drop = (next - self.buf_start).min(self.buf.len());
            self.buf.drain(..drop);
            self.buf_start += drop;
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    /// Deterministic speech-like test signal: a few harmonics with a slow envelope + noise.
    fn signal(n: usize, seed: u64) -> Vec<f32> {
        let mut s = seed;
        (0..n)
            .map(|i| {
                s = s
                    .wrapping_mul(6364136223846793005)
                    .wrapping_add(1442695040888963407);
                let noise = ((s >> 33) as f64 / (1u64 << 31) as f64 - 0.5) * 0.01;
                let t = i as f64 / 16_000.0;
                let env = 0.5 + 0.5 * (2.0 * PI * 3.0 * t).sin();
                let v = env
                    * (0.3 * (2.0 * PI * 180.0 * t).sin()
                        + 0.1 * (2.0 * PI * 900.0 * t).sin()
                        + 0.05 * (2.0 * PI * 2500.0 * t).sin())
                    + noise;
                // Canonical PCM: i16 / 32768.
                ((v * 32768.0).round() / 32768.0) as f32
            })
            .collect()
    }

    /// Direct f64 reference of NeMo's preprocessor over a whole clip: pre-emphasis, centre
    /// zero padding, windowed DFT by definition (no FFT), Slaney mel, ln(x + 2^-24).
    /// Returns `floor(n / hop)` frames (NeMo's valid length), frame-major.
    fn reference(x: &[f32], c: &MelConfig) -> Vec<f32> {
        let y: Vec<f64> = (0..x.len())
            .map(|i| {
                let p = if i == 0 { 0.0 } else { f64::from(x[i - 1]) };
                f64::from(x[i]) - c.preemph * p
            })
            .collect();
        let pad = c.n_fft / 2;
        let mut padded = vec![0.0; pad];
        padded.extend(&y);
        padded.resize(padded.len() + pad, 0.0);
        let off = (c.n_fft - c.win_length) / 2;
        let win: Vec<f64> = (0..c.n_fft)
            .map(|i| {
                if i < off || i >= off + c.win_length {
                    0.0
                } else {
                    0.5 - 0.5 * (2.0 * PI * (i - off) as f64 / (c.win_length - 1) as f64).cos()
                }
            })
            .collect();
        let fb = slaney_filterbank(c);
        let frames = x.len() / c.hop;
        let mut out = Vec::new();
        for m in 0..frames {
            let seg = &padded[m * c.hop..m * c.hop + c.n_fft];
            let pow: Vec<f64> = (0..=c.n_fft / 2)
                .map(|k| {
                    let (mut re, mut im) = (0.0, 0.0);
                    for (n, (&s, &w)) in seg.iter().zip(&win).enumerate() {
                        let a = -2.0 * PI * (k * n) as f64 / c.n_fft as f64;
                        re += s * w * a.cos();
                        im += s * w * a.sin();
                    }
                    re * re + im * im
                })
                .collect();
            for f in &fb {
                let e: f64 = f.w.iter().zip(&pow[f.start..]).map(|(w, p)| w * p).sum();
                out.push((e + c.log_guard).ln() as f32);
            }
        }
        out
    }

    // Protects 05 §2.2's numerical parity rule: the streaming mel matches an f64 reference
    // of NeMo's preprocessor to max |Δ| < 1e-4 on every valid frame.
    #[test]
    fn matches_direct_dft_reference() {
        let c = MelConfig::nemo_128();
        // Trailing digital silence is part of the stream (the engine appends it as signal,
        // so it is pre-emphasised like any sample), hence the reference sees it too.
        let mut x = signal(16_000 / 4, 7);
        x.extend(std::iter::repeat_n(0.0, c.n_fft));
        let want = reference(&x, &c);
        let mut mel = StatefulMel::new(c.clone());
        let mut got = Vec::new();
        mel.push(&x[..x.len() - c.n_fft], &mut got);
        mel.push_zeros(c.n_fft, &mut got);
        // Every frame of the clip proper is out (the reference also counts frames whose window
        // runs past the appended zeros; the stream hasn't reached those yet).
        assert!(got.len() >= (x.len() - c.n_fft) / c.hop * c.n_mels);
        let worst = want
            .iter()
            .zip(&got)
            .map(|(a, b)| (a - b).abs())
            .fold(0.0f32, f32::max);
        assert!(worst < 1e-4, "max |Δ| {worst}");
    }

    // Protects 03 acceptance 6c / 05 §2.1 (live = batch): the frames don't depend on how the
    // stream is split into pushes, zero pushes included, down to the bit.
    #[test]
    fn push_split_does_not_change_frames() {
        let c = MelConfig::nemo_128();
        let mut x = vec![0.0f32; 2_560];
        x.extend(signal(16_000, 3));
        let whole = {
            let mut m = StatefulMel::new(c.clone());
            let mut out = Vec::new();
            m.push(&x, &mut out);
            out
        };
        for sizes in [&[1usize][..], &[160], &[17_920], &[7, 333, 1_000, 2]] {
            let mut m = StatefulMel::new(c.clone());
            let mut out = Vec::new();
            let mut i = 0;
            let mut k = 0;
            // The lead-in goes through push_zeros, as the engine does.
            m.push_zeros(2_560, &mut out);
            i += 2_560;
            while i < x.len() {
                let n = sizes[k % sizes.len()].min(x.len() - i);
                m.push(&x[i..i + n], &mut out);
                i += n;
                k += 1;
            }
            assert_eq!(out, whole, "pushes of {sizes:?}");
            assert_eq!(m.samples(), x.len() as u64);
        }
    }

    // Protects the frame accounting the engine's chunker relies on (05 §2.2): frame m is out
    // as soon as the stream reaches m*hop + n_fft/2 samples, and not before.
    #[test]
    fn frame_m_needs_its_right_half_window() {
        let c = MelConfig::nemo_128();
        let mut m = StatefulMel::new(c);
        let mut out = Vec::new();
        let need = m.samples_for_frame(111) as usize;
        m.push_zeros(need - 1, &mut out);
        assert_eq!(m.frames(), 111);
        m.push_zeros(1, &mut out);
        assert_eq!(m.frames(), 112);
        assert_eq!(out.len(), 112 * 128);
        // Digital silence is ln(2^-24) in every bin.
        let silence = (2.0f64).powi(-24).ln() as f32;
        assert!(out.iter().all(|&v| (v - silence).abs() < 1e-6));
    }

    // Protects 05 §2.2's front end against the filterbank NeMo loads: values from
    // librosa 0.11.0 `filters.mel(sr=16000, n_fft=512, n_mels=128, norm="slaney")` (f64).
    #[test]
    fn filterbank_matches_librosa_slaney() {
        let fb = slaney_filterbank(&MelConfig::nemo_128());
        assert_eq!(fb.len(), 128);
        let total: f64 = fb.iter().flat_map(|f| f.w.iter()).sum();
        assert!((total - 4.090487641211889).abs() < 1e-9, "sum {total}");
        let cases: [(usize, usize, &[f64]); 4] = [
            (0, 1, &[0.028377542974119204]),
            (1, 1, &[0.01438900822987297, 0.013988534744246243]),
            (10, 8, &[0.02957896343099936]),
            (
                64,
                54,
                &[
                    0.01121670581095207,
                    0.018818283166961453,
                    0.0006491445198316474,
                ],
            ),
        ];
        for (i, start, w) in cases {
            assert_eq!(fb[i].start, start, "filter {i}");
            assert_eq!(fb[i].w.len(), w.len(), "filter {i}");
            for (a, b) in fb[i].w.iter().zip(w) {
                assert!((a - b).abs() < 1e-12, "filter {i}: {a} vs {b}");
            }
        }
        assert_eq!((fb[127].start, fb[127].w.len()), (244, 12));
        assert!((fb[127].w[6] - 0.005223188431655863).abs() < 1e-12);
    }
}
