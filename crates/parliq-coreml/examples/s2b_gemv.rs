//! S2b predictor-kernel bench (12-spikes.md §S2b, 04 §4.1): one Nemotron EN predictor step's
//! matrix-vector products (2 layers, hidden 640, 4 gates) with each weight layout and precision
//! considered for `AccelerateDecoderRunner`. Synthetic weights of the real shapes; prints one
//! JSON document (p50/p10 µs over 400 steps after 50 warm-up steps).
//!
//! ```text
//! cargo run --release -p parliq-coreml --example s2b_gemv
//! ```
//!
//! Variants: `fp32_concat` (`[W_ih | W_hh]` per layer, 26.2 MB, `cblas_sgemv`), `fp32_table`
//! (layer 0's input half as a per-token table, so `W_hh0` + `[W_ih1 | W_hh1]`, 19.7 MB, the
//! shipped layout), `fp16_vimage` (FP16 storage, `vImageConvert_Planar16FtoPlanarF` per
//! 256-row block, then `cblas_sgemv`), `bf16_portable` (BF16 storage, plain-Rust fused widen +
//! multiply-add) and `fp16_fused_asm` (FP16 storage, inline-asm `fcvtl` + `fmla`, 4 rows at a
//! time; aarch64 only). `fp16_max_abs_err` is the FP16 kernel's largest deviation from the
//! FP32 product on layer 1.

fn main() {
    #[cfg(target_os = "macos")]
    bench::run();
    #[cfg(not(target_os = "macos"))]
    eprintln!("s2b_gemv needs macOS (Accelerate)");
}

#[cfg(target_os = "macos")]
mod bench {
    use std::os::raw::{c_float, c_int, c_ulong, c_void};
    use std::time::Instant;

    const H: usize = 640;
    const ROWS: usize = 4 * H;

    #[repr(C)]
    struct VImageBuffer {
        data: *mut c_void,
        height: c_ulong,
        width: c_ulong,
        row_bytes: usize,
    }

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
        fn vImageConvert_Planar16FtoPlanarF(
            src: *const VImageBuffer,
            dst: *const VImageBuffer,
            flags: u32,
        ) -> isize;
        fn vImageConvert_PlanarFtoPlanar16F(
            src: *const VImageBuffer,
            dst: *const VImageBuffer,
            flags: u32,
        ) -> isize;
    }

    fn sgemv(a: &[f32], cols: usize, x: &[f32], y: &mut [f32]) {
        let rows = y.len();
        assert!(a.len() == rows * cols && x.len() == cols);
        // SAFETY: shapes asserted above; `y` is a unique borrow.
        unsafe {
            cblas_sgemv(
                101,
                111,
                rows as c_int,
                cols as c_int,
                1.0,
                a.as_ptr(),
                cols as c_int,
                x.as_ptr(),
                1,
                0.0,
                y.as_mut_ptr(),
                1,
            );
        }
    }

    fn buf<T>(p: *const T, rows: usize, cols: usize) -> VImageBuffer {
        VImageBuffer {
            data: p as *mut c_void,
            height: rows as c_ulong,
            width: cols as c_ulong,
            row_bytes: cols * std::mem::size_of::<T>(),
        }
    }

    fn to_f16(a: &[f32]) -> Vec<u16> {
        let mut out = vec![0u16; a.len()];
        // SAFETY: one row of `a.len()` elements in and out.
        unsafe {
            vImageConvert_PlanarFtoPlanar16F(
                &buf(a.as_ptr(), 1, a.len()),
                &buf(out.as_mut_ptr(), 1, a.len()),
                0,
            );
        }
        out
    }

    fn gemv_f16_vimage(w: &[u16], cols: usize, x: &[f32], y: &mut [f32], tmp: &mut [f32]) {
        let block = tmp.len() / cols;
        for (r0, yb) in (0..y.len()).step_by(block).zip(y.chunks_mut(block)) {
            let n = yb.len();
            let src = &w[r0 * cols..(r0 + n) * cols];
            // SAFETY: `src` holds n × cols FP16 values and `tmp` at least as many f32 slots.
            unsafe {
                vImageConvert_Planar16FtoPlanarF(
                    &buf(src.as_ptr(), n, cols),
                    &buf(tmp.as_mut_ptr(), n, cols),
                    0,
                );
            }
            sgemv(&tmp[..n * cols], cols, x, yb);
        }
    }

    fn gemv_bf16(w: &[u16], cols: usize, x: &[f32], y: &mut [f32]) {
        for (yr, row) in y.iter_mut().zip(w.chunks_exact(cols)) {
            let mut acc = [0f32; 16];
            for (rc, xc) in row.as_chunks::<16>().0.iter().zip(x.as_chunks::<16>().0) {
                for k in 0..16 {
                    acc[k] += f32::from_bits(u32::from(rc[k]) << 16) * xc[k];
                }
            }
            *yr = acc.iter().sum();
        }
    }

    #[cfg(target_arch = "aarch64")]
    fn gemv_f16_asm(w: &[u16], cols: usize, x: &[f32], y: &mut [f32]) {
        assert!(cols.is_multiple_of(8) && x.len() == cols && w.len() == y.len() * cols);
        assert!(y.len().is_multiple_of(4));
        for (r, out) in y.as_chunks_mut::<4>().0.iter_mut().enumerate() {
            let w0 = w[4 * r * cols..].as_ptr();
            let mut acc = [0f32; 4];
            // SAFETY: rows 4r..4r+4 of `w` and all of `x` hold `cols` elements each (asserted);
            // the loop reads 8 per row per iteration and `cols` is a positive multiple of 8;
            // `acc` takes one 16-byte store. Every clobbered vector register is declared.
            unsafe {
                std::arch::asm!(
                    "movi v16.4s, #0", "movi v17.4s, #0", "movi v18.4s, #0", "movi v19.4s, #0",
                    "movi v20.4s, #0", "movi v21.4s, #0", "movi v22.4s, #0", "movi v23.4s, #0",
                    "2:",
                    "ld1 {{v4.4s, v5.4s}}, [{x}], #32",
                    "ldr q0, [{w0}], #16", "ldr q1, [{w1}], #16",
                    "ldr q2, [{w2}], #16", "ldr q3, [{w3}], #16",
                    "fcvtl v24.4s, v0.4h", "fcvtl2 v25.4s, v0.8h",
                    "fcvtl v26.4s, v1.4h", "fcvtl2 v27.4s, v1.8h",
                    "fcvtl v28.4s, v2.4h", "fcvtl2 v29.4s, v2.8h",
                    "fcvtl v30.4s, v3.4h", "fcvtl2 v31.4s, v3.8h",
                    "fmla v16.4s, v24.4s, v4.4s", "fmla v17.4s, v25.4s, v5.4s",
                    "fmla v18.4s, v26.4s, v4.4s", "fmla v19.4s, v27.4s, v5.4s",
                    "fmla v20.4s, v28.4s, v4.4s", "fmla v21.4s, v29.4s, v5.4s",
                    "fmla v22.4s, v30.4s, v4.4s", "fmla v23.4s, v31.4s, v5.4s",
                    "subs {n}, {n}, #8",
                    "b.ne 2b",
                    "fadd v16.4s, v16.4s, v17.4s", "fadd v18.4s, v18.4s, v19.4s",
                    "fadd v20.4s, v20.4s, v21.4s", "fadd v22.4s, v22.4s, v23.4s",
                    "faddp v16.4s, v16.4s, v18.4s", "faddp v20.4s, v20.4s, v22.4s",
                    "faddp v16.4s, v16.4s, v20.4s",
                    "str q16, [{o}]",
                    x = inout(reg) x.as_ptr() => _,
                    w0 = inout(reg) w0 => _,
                    w1 = inout(reg) w0.add(cols) => _,
                    w2 = inout(reg) w0.add(2 * cols) => _,
                    w3 = inout(reg) w0.add(3 * cols) => _,
                    n = inout(reg) cols => _,
                    o = in(reg) acc.as_mut_ptr(),
                    out("v0") _, out("v1") _, out("v2") _, out("v3") _, out("v4") _, out("v5") _,
                    out("v16") _, out("v17") _, out("v18") _, out("v19") _,
                    out("v20") _, out("v21") _, out("v22") _, out("v23") _,
                    out("v24") _, out("v25") _, out("v26") _, out("v27") _,
                    out("v28") _, out("v29") _, out("v30") _, out("v31") _,
                    options(nostack),
                );
            }
            *out = acc;
        }
    }

    fn time(mut f: impl FnMut()) -> serde_json::Value {
        for _ in 0..50 {
            f();
        }
        let mut v: Vec<f64> = (0..400)
            .map(|_| {
                let t = Instant::now();
                f();
                t.elapsed().as_secs_f64() * 1e6
            })
            .collect();
        v.sort_by(f64::total_cmp);
        serde_json::json!({ "p50_us": v[v.len() / 2], "p10_us": v[v.len() / 10] })
    }

    fn synthetic(n: usize, seed: u32) -> Vec<f32> {
        (0..n)
            .map(|i| {
                let u = (i as u32).wrapping_mul(2_654_435_761).wrapping_add(seed);
                (u as f32 / u32::MAX as f32 - 0.5) * 0.1
            })
            .collect()
    }

    pub fn run() {
        let (ih0, hh0, w1) = (
            synthetic(ROWS * H, 1),
            synthetic(ROWS * H, 2),
            synthetic(ROWS * 2 * H, 3),
        );
        let concat0: Vec<f32> = ih0
            .as_chunks::<H>()
            .0
            .iter()
            .zip(hh0.as_chunks::<H>().0)
            .flat_map(|(a, b)| a.iter().chain(b).copied())
            .collect();
        let x: Vec<f32> = (0..2 * H).map(|i| (i as f32 * 0.01).sin()).collect();
        let mut y = vec![0f32; ROWS];
        let mut out = serde_json::Map::new();
        out.insert(
            "fp32_concat".into(),
            time(|| {
                sgemv(&concat0, 2 * H, &x, &mut y);
                sgemv(&w1, 2 * H, &x, &mut y);
            }),
        );
        out.insert(
            "fp32_table".into(),
            time(|| {
                sgemv(&hh0, H, &x[..H], &mut y);
                sgemv(&w1, 2 * H, &x, &mut y);
            }),
        );
        let (h_hh0, h_w1) = (to_f16(&hh0), to_f16(&w1));
        let mut tmp = vec![0f32; 256 * 2 * H];
        out.insert(
            "fp16_vimage".into(),
            time(|| {
                gemv_f16_vimage(&h_hh0, H, &x[..H], &mut y, &mut tmp);
                gemv_f16_vimage(&h_w1, 2 * H, &x, &mut y, &mut tmp);
            }),
        );
        let bf = |a: &[f32]| -> Vec<u16> { a.iter().map(|v| (v.to_bits() >> 16) as u16).collect() };
        let (b_hh0, b_w1) = (bf(&hh0), bf(&w1));
        out.insert(
            "bf16_portable".into(),
            time(|| {
                gemv_bf16(&b_hh0, H, &x[..H], &mut y);
                gemv_bf16(&b_w1, 2 * H, &x, &mut y);
            }),
        );
        #[cfg(target_arch = "aarch64")]
        {
            out.insert(
                "fp16_fused_asm".into(),
                time(|| {
                    gemv_f16_asm(&h_hh0, H, &x[..H], &mut y);
                    gemv_f16_asm(&h_w1, 2 * H, &x, &mut y);
                }),
            );
            let mut exact = vec![0f32; ROWS];
            sgemv(&w1, 2 * H, &x, &mut exact);
            gemv_f16_asm(&h_w1, 2 * H, &x, &mut y);
            let err = exact
                .iter()
                .zip(&y)
                .map(|(a, b)| (a - b).abs())
                .fold(0f32, f32::max);
            out.insert("fp16_max_abs_err".into(), err.into());
        }
        let doc = serde_json::json!({
            "shapes": "2 layers x [2560 x 640 | 2560 x 1280], hidden 640",
            "variants": out,
        });
        println!("{}", serde_json::to_string_pretty(&doc).unwrap_or_default());
    }
}
