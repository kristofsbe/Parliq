//! The predictor + joint step over a [`DecoderWeights`] pack (04 §4.1, S2b).
//!
//! [`NetRunner`] holds the math once; a [`StepKernels`] backend supplies the matrix-vector
//! products and activations. [`CpuDecoderRunner`] is the portable reference (plain Rust), and
//! `parliq-coreml` plugs in Accelerate (`cblas_sgemv`, vForce) on macOS.
//!
//! Math (NeMo `RNNTDecoder.predict` + `RNNTJoint` in eval mode, verified against the pinned
//! checkpoint's config and PyTorch's own modules by `tools/convert/decoder_bin.py`):
//!
//! ```text
//! x_0 = embed[token]                       (blank row = 0, so the blank prime = zero input)
//! per layer l: z = W_l·[x_l | h_l] + b_l;  i, f, o = σ(z_i, z_f, z_o);  g = tanh(z_g)
//!              c_l' = f⊙c_l + i⊙g;  h_l' = o⊙tanh(c_l');  x_{l+1} = h_l'
//! pred_out = h_{L-1}'
//! logits   = W_out·relu(W_enc·enc_t + b_enc + W_pred·pred_out + b_pred) + b_out
//! ```
//!
//! The encoder projection only changes with the frame and the predictor projection only with
//! the emitted token, so both are cached and reused while their input is bit-identical; the
//! result is the same as recomputing them. Every buffer is allocated at construction: a step
//! allocates nothing.

use crate::{DecodeError, DecoderRunner, DecoderSpec, DecoderWeights, LstmState};
use std::sync::Arc;

/// The numeric primitives a [`NetRunner`] needs. Callers guarantee the slice shapes in the
/// method docs (the runner checks them once against the pack).
pub trait StepKernels {
    /// `y = a·x + b` for row-major `a` with `y.len()` rows and `x.len()` columns;
    /// `a.len() == y.len() * x.len()` and `b.len() == y.len()`.
    fn affine(&mut self, a: &[f32], b: &[f32], x: &[f32], y: &mut [f32]);
    /// `v = 1 / (1 + exp(-v))`, elementwise. `v.len() <= max_len` given at construction.
    fn sigmoid(&mut self, v: &mut [f32]);
    /// `v = tanh(v)`, elementwise. `v.len() <= max_len` given at construction.
    fn tanh(&mut self, v: &mut [f32]);
}

/// Plain-Rust kernels. Sixteen independent accumulators let the compiler vectorize the dot
/// product without reassociation flags.
#[derive(Clone, Debug, Default)]
pub struct PortableKernels;

impl PortableKernels {
    pub fn new(_max_len: usize) -> Self {
        Self
    }
}

fn dot(a: &[f32], x: &[f32]) -> f32 {
    const L: usize = 16;
    let mut acc = [0.0f32; L];
    let (ac, ar) = a.as_chunks::<L>();
    let (xc, xr) = x.as_chunks::<L>();
    for (ra, rx) in ac.iter().zip(xc) {
        for k in 0..L {
            acc[k] += ra[k] * rx[k];
        }
    }
    let mut tail = 0.0;
    for (p, q) in ar.iter().zip(xr) {
        tail += p * q;
    }
    // Pairwise reduction of the lanes.
    let mut w = L;
    while w > 1 {
        w /= 2;
        for k in 0..w {
            acc[k] += acc[k + w];
        }
    }
    acc[0] + tail
}

impl StepKernels for PortableKernels {
    fn affine(&mut self, a: &[f32], b: &[f32], x: &[f32], y: &mut [f32]) {
        let cols = x.len();
        for ((yr, row), br) in y.iter_mut().zip(a.chunks_exact(cols)).zip(b) {
            *yr = br + dot(row, x);
        }
    }

    fn sigmoid(&mut self, v: &mut [f32]) {
        for x in v {
            *x = 1.0 / (1.0 + (-*x).exp());
        }
    }

    fn tanh(&mut self, v: &mut [f32]) {
        for x in v {
            *x = x.tanh();
        }
    }
}

/// The portable reference runner (and the Windows/Linux decoder later).
pub type CpuDecoderRunner = NetRunner<PortableKernels>;

/// The predictor + joint step over shared weights with backend `K`.
pub struct NetRunner<K> {
    w: Arc<DecoderWeights>,
    k: K,
    /// `[x | h]` input of one LSTM layer.
    xh: Vec<f32>,
    gates: Vec<f32>,
    /// Scratch for `tanh(c)` and the next layer's input.
    tmp: Vec<f32>,
    x: Vec<f32>,
    enc_key: Vec<f32>,
    enc_proj: Vec<f32>,
    enc_valid: bool,
    pred_key: Vec<f32>,
    pred_proj: Vec<f32>,
    pred_valid: bool,
    hidden: Vec<f32>,
}

fn same_bits(a: &[f32], b: &[f32]) -> bool {
    a.len() == b.len() && a.iter().zip(b).all(|(x, y)| x.to_bits() == y.to_bits())
}

impl<K: StepKernels> NetRunner<K> {
    /// Builds a runner; `make_kernels` gets the longest activation vector (`4 · pred_dim`).
    pub fn with_kernels(w: Arc<DecoderWeights>, make_kernels: impl FnOnce(usize) -> K) -> Self {
        let (h, enc, j) = (w.spec.pred_dim, w.spec.enc_dim, w.joint_dim);
        Self {
            k: make_kernels(4 * h),
            xh: vec![0.0; 2 * h],
            gates: vec![0.0; 4 * h],
            tmp: vec![0.0; h],
            x: vec![0.0; h],
            enc_key: vec![0.0; enc],
            enc_proj: vec![0.0; j],
            enc_valid: false,
            pred_key: vec![0.0; h],
            pred_proj: vec![0.0; j],
            pred_valid: false,
            hidden: vec![0.0; j],
            w,
        }
    }

    pub fn weights(&self) -> &Arc<DecoderWeights> {
        &self.w
    }
}

impl NetRunner<PortableKernels> {
    pub fn new(w: Arc<DecoderWeights>) -> Self {
        Self::with_kernels(w, PortableKernels::new)
    }
}

impl<K: StepKernels> DecoderRunner for NetRunner<K> {
    fn spec(&self) -> &DecoderSpec {
        &self.w.spec
    }

    fn step_predictor(
        &mut self,
        token_id: u32,
        state: &mut LstmState,
        pred_out: &mut [f32],
    ) -> Result<(), DecodeError> {
        let w = &*self.w;
        let h = w.spec.pred_dim;
        let n = w.spec.lstm_layers * h;
        if state.h.len() != n || state.c.len() != n || pred_out.len() != h {
            return Err(DecodeError::Shape(format!(
                "LSTM state {}/{} and output {} for {} layers of {h}",
                state.h.len(),
                state.c.len(),
                pred_out.len(),
                w.spec.lstm_layers
            )));
        }
        let tok = token_id as usize;
        let row = w
            .embed
            .get(tok * h..(tok + 1) * h)
            .ok_or_else(|| DecodeError::Runner(format!("token {token_id} out of range")))?;
        self.x.copy_from_slice(row);
        for (l, layer) in w.lstm.iter().enumerate() {
            let (hl, cl) = (
                &mut state.h[l * h..(l + 1) * h],
                &mut state.c[l * h..(l + 1) * h],
            );
            self.xh[..h].copy_from_slice(&self.x);
            self.xh[h..].copy_from_slice(hl);
            self.k.affine(&layer.w, &layer.b, &self.xh, &mut self.gates);
            let (ifg, o) = self.gates.split_at_mut(3 * h);
            let (if_, g) = ifg.split_at_mut(2 * h);
            self.k.sigmoid(if_);
            self.k.tanh(g);
            self.k.sigmoid(o);
            let (i, f) = if_.split_at(h);
            for k in 0..h {
                cl[k] = f[k] * cl[k] + i[k] * g[k];
            }
            self.tmp.copy_from_slice(cl);
            self.k.tanh(&mut self.tmp);
            for k in 0..h {
                hl[k] = o[k] * self.tmp[k];
            }
            self.x.copy_from_slice(hl);
        }
        pred_out.copy_from_slice(&self.x);
        Ok(())
    }

    fn step_joint(
        &mut self,
        enc_t: &[f32],
        pred_out: &[f32],
        logits_out: &mut [f32],
    ) -> Result<(), DecodeError> {
        let w = &*self.w;
        if enc_t.len() != w.spec.enc_dim
            || pred_out.len() != w.spec.pred_dim
            || logits_out.len() != w.spec.vocab_size + 1
        {
            return Err(DecodeError::Shape(format!(
                "joint inputs {}/{} and logits {}",
                enc_t.len(),
                pred_out.len(),
                logits_out.len()
            )));
        }
        if !(self.enc_valid && same_bits(&self.enc_key, enc_t)) {
            self.k.affine(&w.enc_w, &w.enc_b, enc_t, &mut self.enc_proj);
            self.enc_key.copy_from_slice(enc_t);
            self.enc_valid = true;
        }
        if !(self.pred_valid && same_bits(&self.pred_key, pred_out)) {
            self.k
                .affine(&w.pred_w, &w.pred_b, pred_out, &mut self.pred_proj);
            self.pred_key.copy_from_slice(pred_out);
            self.pred_valid = true;
        }
        for ((hd, e), p) in self
            .hidden
            .iter_mut()
            .zip(&self.enc_proj)
            .zip(&self.pred_proj)
        {
            *hd = (e + p).max(0.0);
        }
        self.k.affine(&w.out_w, &w.out_b, &self.hidden, logits_out);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::DecoderState;
    use std::path::PathBuf;

    // Protects S2b: the caches never change a result. A fresh runner per call (nothing cached)
    // and one long-lived runner give bit-identical logits on the same trajectory.
    #[test]
    fn cached_projections_equal_recomputation() {
        let w = Arc::new(DecoderWeights::from_bytes(&crate::weights::tests::tiny()).unwrap());
        let mut warm = CpuDecoderRunner::new(w.clone());
        let mut st = DecoderState::start(&mut warm).unwrap();
        let frames = [[0.3f32, -1.0, 0.5], [0.3, -1.0, 0.5], [1.5, 0.2, -0.7]];
        let mut a = vec![0.0; 4];
        let mut b = vec![0.0; 4];
        for (n, enc) in frames.iter().enumerate() {
            for tok in [n as u32 % 3, 2] {
                warm.step_joint(enc, &st.pred_out, &mut a).unwrap();
                CpuDecoderRunner::new(w.clone())
                    .step_joint(enc, &st.pred_out, &mut b)
                    .unwrap();
                assert!(same_bits(&a, &b), "frame {n} token {tok}");
                warm.step_predictor(tok, &mut st.lstm, &mut st.pred_out)
                    .unwrap();
            }
        }
    }

    #[derive(serde::Deserialize)]
    struct Golden {
        steps: Vec<GoldenStep>,
    }

    #[derive(serde::Deserialize)]
    struct GoldenStep {
        token: u32,
        pred_out: Vec<f32>,
        h: Vec<f32>,
        c: Vec<f32>,
        enc: Vec<f32>,
        logits: Vec<f32>,
    }

    /// Largest |a - b| relative to max(1, |b|).
    fn max_rel(a: &[f32], b: &[f32]) -> f32 {
        a.iter()
            .zip(b)
            .map(|(x, y)| (x - y).abs() / y.abs().max(1.0))
            .fold(0.0, f32::max)
    }

    /// Checks `runner` against the PyTorch golden from `tools/convert/decoder_bin.py --golden`.
    /// Returns the worst relative error seen on (state, logits).
    fn check_golden(runner: &mut dyn DecoderRunner, golden_json: &str) -> (f32, f32) {
        let g: Golden = serde_json::from_str(golden_json).unwrap();
        let spec = runner.spec().clone();
        let n = spec.lstm_layers * spec.pred_dim;
        let mut st = LstmState {
            h: vec![0.0; n],
            c: vec![0.0; n],
        };
        let mut pred = vec![0.0; spec.pred_dim];
        let mut logits = vec![0.0; spec.logits_len()];
        let (mut s_err, mut l_err) = (0.0f32, 0.0f32);
        for s in &g.steps {
            runner.step_predictor(s.token, &mut st, &mut pred).unwrap();
            runner.step_joint(&s.enc, &pred, &mut logits).unwrap();
            s_err = s_err
                .max(max_rel(&pred, &s.pred_out))
                .max(max_rel(&st.h, &s.h))
                .max(max_rel(&st.c, &s.c));
            l_err = l_err.max(max_rel(&logits, &s.logits));
        }
        (s_err, l_err)
    }

    fn pack_dir() -> Option<PathBuf> {
        std::env::var_os("PARLIQ_DECODER_DIR").map(PathBuf::from)
    }

    // Protects S2b decoder parity: the portable runner equals PyTorch's nn.LSTM / nn.Linear on
    // the converted checkpoint. The golden runs in float64, so this measures our FP32 rounding
    // only: dot products of up to 1,280 terms through nine recurrent steps (|c| reaches ~5)
    // measured 3.2e-6 (state) and 2.3e-7 (logits) relative to max(1, |x|) on desk-1. 1e-5 keeps
    // a 3x margin.
    #[test]
    #[ignore = "needs decoder.parliq-bin + decoder-golden.json in PARLIQ_DECODER_DIR"]
    fn cpu_runner_matches_pytorch_golden() {
        let dir = pack_dir().expect("set PARLIQ_DECODER_DIR");
        let w = Arc::new(DecoderWeights::load(&dir.join("decoder.parliq-bin")).unwrap());
        let golden = std::fs::read_to_string(dir.join("decoder-golden.json")).unwrap();
        let (s, l) = check_golden(&mut CpuDecoderRunner::new(w), &golden);
        eprintln!("cpu vs pytorch: state rel err {s:e}, logits rel err {l:e}");
        assert!(s < 1e-5 && l < 1e-5, "state {s:e}, logits {l:e}");
    }
}
