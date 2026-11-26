//! `AccelerateDecoderRunner`: the `decoder.parliq-bin` predictor + joint step with Apple
//! Accelerate (04 §4.1, S2b). The math lives once in `parliq_decode::NetRunner`; this file only
//! supplies the kernels: `cblas_sgemv` for the matrix-vector products, `cblas_sgemm` for a
//! chunk's encoder projections, and vForce/vDSP for the activations.

use parliq_decode::{DecoderWeights, NetRunner, StepKernels};
use std::os::raw::{c_float, c_int, c_long, c_ulong};
use std::sync::Arc;

const CBLAS_ROW_MAJOR: c_int = 101;
const CBLAS_NO_TRANS: c_int = 111;
const CBLAS_TRANS: c_int = 112;

#[link(name = "Accelerate", kind = "framework")]
unsafe extern "C" {
    fn cblas_sgemv(
        order: c_int,
        trans: c_int,
        m: c_int,
        n: c_int,
        alpha: c_float,
        a: *const c_float,
        lda: c_int,
        x: *const c_float,
        incx: c_int,
        beta: c_float,
        y: *mut c_float,
        incy: c_int,
    );
    fn cblas_sgemm(
        order: c_int,
        trans_a: c_int,
        trans_b: c_int,
        m: c_int,
        n: c_int,
        k: c_int,
        alpha: c_float,
        a: *const c_float,
        lda: c_int,
        b: *const c_float,
        ldb: c_int,
        beta: c_float,
        c: *mut c_float,
        ldc: c_int,
    );
    fn vDSP_vneg(a: *const c_float, ia: c_long, c: *mut c_float, ic: c_long, n: c_ulong);
    fn vDSP_vsadd(
        a: *const c_float,
        ia: c_long,
        b: *const c_float,
        c: *mut c_float,
        ic: c_long,
        n: c_ulong,
    );
    fn vvexpf(y: *mut c_float, x: *const c_float, n: *const c_int);
    fn vvrecf(y: *mut c_float, x: *const c_float, n: *const c_int);
    fn vvtanhf(y: *mut c_float, x: *const c_float, n: *const c_int);
}

/// Accelerate kernels with one preallocated scratch vector, so vForce never runs in place.
pub struct AccelerateKernels {
    tmp: Vec<f32>,
}

impl AccelerateKernels {
    pub fn new(max_len: usize) -> Self {
        Self {
            tmp: vec![0.0; max_len],
        }
    }
}

/// Dimensions here are at most a few thousand (checked when the pack loads), so they fit `int`.
fn int(n: usize) -> c_int {
    c_int::try_from(n).unwrap_or(c_int::MAX)
}

impl StepKernels for AccelerateKernels {
    fn affine(&mut self, a: &[f32], b: &[f32], x: &[f32], y: &mut [f32]) {
        let (rows, cols) = (y.len(), x.len());
        // Soundness guard for the FFI call below; NetRunner sizes every operand from the pack.
        assert!(a.len() == rows * cols && b.len() == rows && cols <= c_int::MAX as usize);
        y.copy_from_slice(b);
        // SAFETY: `a` is `rows × cols` row-major with lda = cols, `x` has `cols` and `y` `rows`
        // elements (asserted above); the buffers don't overlap (`y` is a unique borrow).
        unsafe {
            cblas_sgemv(
                CBLAS_ROW_MAJOR,
                CBLAS_NO_TRANS,
                int(rows),
                int(cols),
                1.0,
                a.as_ptr(),
                int(cols),
                x.as_ptr(),
                1,
                1.0,
                y.as_mut_ptr(),
                1,
            );
        }
    }

    fn affine_rows(&mut self, a: &[f32], b: &[f32], xs: &[f32], n: usize, ys: &mut [f32]) {
        if n == 0 {
            return;
        }
        let (rows, cols) = (b.len(), xs.len() / n);
        // Soundness guard for the FFI call below; NetRunner sizes every operand from the pack.
        assert!(
            a.len() == rows * cols
                && xs.len() == n * cols
                && ys.len() == n * rows
                && ys.len() <= c_int::MAX as usize
        );
        for y in ys.chunks_exact_mut(rows) {
            y.copy_from_slice(b);
        }
        // SAFETY: Y (n × rows) = X (n × cols) · Aᵀ (A is rows × cols) + Y, all row-major with
        // the leading dimensions given; lengths asserted above; `ys` is a unique borrow.
        unsafe {
            cblas_sgemm(
                CBLAS_ROW_MAJOR,
                CBLAS_NO_TRANS,
                CBLAS_TRANS,
                int(n),
                int(rows),
                int(cols),
                1.0,
                xs.as_ptr(),
                int(cols),
                a.as_ptr(),
                int(cols),
                1.0,
                ys.as_mut_ptr(),
                int(rows),
            );
        }
    }

    fn sigmoid(&mut self, v: &mut [f32]) {
        let n = v.len();
        assert!(n <= self.tmp.len());
        let tmp = &mut self.tmp[..n];
        let (ni, nu) = (int(n), n as c_ulong);
        let one = 1.0f32;
        // SAFETY: `v` and `tmp` both hold `n` elements and are distinct buffers; vDSP allows
        // in-place operation (`vsadd` on `v`), vForce reads one buffer and writes the other.
        unsafe {
            vDSP_vneg(v.as_ptr(), 1, tmp.as_mut_ptr(), 1, nu); // tmp = -v
            vvexpf(v.as_mut_ptr(), tmp.as_ptr(), &ni); // v = exp(-v)
            vDSP_vsadd(v.as_ptr(), 1, &one, v.as_mut_ptr(), 1, nu); // v = 1 + exp(-v)
            vvrecf(tmp.as_mut_ptr(), v.as_ptr(), &ni); // tmp = 1 / v
        }
        v.copy_from_slice(tmp);
    }

    fn tanh(&mut self, v: &mut [f32]) {
        let n = v.len();
        assert!(n <= self.tmp.len());
        let tmp = &mut self.tmp[..n];
        let ni = int(n);
        // SAFETY: `v` and `tmp` both hold `n` elements and are distinct buffers.
        unsafe { vvtanhf(tmp.as_mut_ptr(), v.as_ptr(), &ni) };
        v.copy_from_slice(tmp);
    }
}

/// The daily Nemotron EN decoder on macOS: [`NetRunner`] with Accelerate kernels.
pub type AccelerateDecoderRunner = NetRunner<AccelerateKernels>;

/// Builds an [`AccelerateDecoderRunner`] over shared weights.
pub fn accelerate_runner(w: Arc<DecoderWeights>) -> AccelerateDecoderRunner {
    NetRunner::with_kernels(w, AccelerateKernels::new)
}
