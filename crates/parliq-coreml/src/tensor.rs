//! Typed `MLMultiArray` wrapper with stride-aware reads and writes.
//!
//! Core ML may hand back arrays whose rows are padded (ANE outputs are commonly 64-byte
//! aligned), so every access goes through the array's own strides. Callers see logical
//! row-major data.

use std::cell::RefCell;
use std::ffi::c_void;
use std::ptr::NonNull;

use block2::StackBlock;
use objc2::AllocAnyThread;
use objc2::rc::Retained;
use objc2_core_ml::{MLMultiArray, MLMultiArrayDataType};
use objc2_foundation::{NSArray, NSInteger, NSNumber};

use crate::CoreMlError;

/// Element types the probe and adapters use.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DType {
    F16,
    F32,
    F64,
    I32,
    I8,
}

impl DType {
    pub(crate) fn from_ml(dt: MLMultiArrayDataType) -> Option<Self> {
        Some(match dt {
            MLMultiArrayDataType::Float16 => Self::F16,
            MLMultiArrayDataType::Float32 => Self::F32,
            MLMultiArrayDataType::Float64 => Self::F64,
            MLMultiArrayDataType::Int32 => Self::I32,
            MLMultiArrayDataType::Int8 => Self::I8,
            _ => return None,
        })
    }

    fn to_ml(self) -> MLMultiArrayDataType {
        match self {
            Self::F16 => MLMultiArrayDataType::Float16,
            Self::F32 => MLMultiArrayDataType::Float32,
            Self::F64 => MLMultiArrayDataType::Float64,
            Self::I32 => MLMultiArrayDataType::Int32,
            Self::I8 => MLMultiArrayDataType::Int8,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::F16 => "f16",
            Self::F32 => "f32",
            Self::F64 => "f64",
            Self::I32 => "i32",
            Self::I8 => "i8",
        }
    }

    fn size(self) -> usize {
        match self {
            Self::F16 => 2,
            Self::F32 | Self::I32 => 4,
            Self::F64 => 8,
            Self::I8 => 1,
        }
    }
}

/// An owned `MLMultiArray`. Not `Send`: it stays on the engine thread.
pub struct Tensor {
    array: Retained<MLMultiArray>,
}

impl std::fmt::Debug for Tensor {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Tensor")
            .field("shape", &self.shape())
            .field("dtype", &self.dtype())
            .finish()
    }
}

pub(crate) fn ns_numbers(values: &[usize]) -> Retained<NSArray<NSNumber>> {
    let nums: Vec<Retained<NSNumber>> = values
        .iter()
        .map(|&v| NSNumber::new_isize(v.try_into().unwrap_or(isize::MAX)))
        .collect();
    NSArray::from_retained_slice(&nums)
}

pub(crate) fn usize_vec(values: &NSArray<NSNumber>) -> Vec<usize> {
    values
        .iter()
        .map(|n| usize::try_from(n.integerValue()).unwrap_or(0))
        .collect()
}

/// One contiguous run of elements: `len` logical elements starting at logical index `logical`,
/// stored from element offset `offset` with the innermost stride `step`.
struct Run {
    logical: usize,
    offset: usize,
    len: usize,
    step: usize,
}

/// Walks `shape` in row-major order and yields runs along the innermost axis.
fn for_each_run(shape: &[usize], strides: &[usize], mut f: impl FnMut(Run)) {
    if shape.is_empty() {
        f(Run {
            logical: 0,
            offset: 0,
            len: 1,
            step: 1,
        });
        return;
    }
    if shape.contains(&0) {
        return;
    }
    let last = shape.len() - 1;
    let inner = shape[last];
    let step = strides[last];
    let outer: usize = shape[..last].iter().product();
    let mut idx = vec![0usize; last];
    for o in 0..outer {
        let offset: usize = idx.iter().zip(strides).map(|(i, s)| i * s).sum();
        f(Run {
            logical: o * inner,
            offset,
            len: inner,
            step,
        });
        for d in (0..last).rev() {
            idx[d] += 1;
            if idx[d] < shape[d] {
                break;
            }
            idx[d] = 0;
        }
    }
}

impl Tensor {
    /// A zero-filled array with the given shape and type.
    pub fn zeros(shape: &[usize], dtype: DType) -> Result<Self, CoreMlError> {
        let ns_shape = ns_numbers(shape);
        // SAFETY: `initWithShape:dataType:error:` with a valid shape and a supported type.
        let array = unsafe {
            MLMultiArray::initWithShape_dataType_error(
                MLMultiArray::alloc(),
                &ns_shape,
                dtype.to_ml(),
            )
        }
        .map_err(|e| CoreMlError::Tensor(crate::error::ns_error_text(&e)))?;
        let t = Self { array };
        t.fill_zero()?;
        Ok(t)
    }

    pub(crate) fn from_array(array: Retained<MLMultiArray>) -> Self {
        Self { array }
    }

    pub(crate) fn array(&self) -> &MLMultiArray {
        &self.array
    }

    pub fn shape(&self) -> Vec<usize> {
        // SAFETY: plain property read.
        usize_vec(&*unsafe { self.array.shape() })
    }

    pub fn strides(&self) -> Vec<usize> {
        // SAFETY: plain property read.
        usize_vec(&*unsafe { self.array.strides() })
    }

    pub fn dtype(&self) -> Option<DType> {
        // SAFETY: plain property read.
        DType::from_ml(unsafe { self.array.dataType() })
    }

    /// Logical element count.
    pub fn len(&self) -> usize {
        self.shape().iter().product()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    fn dtype_or_err(&self) -> Result<DType, CoreMlError> {
        self.dtype()
            .ok_or_else(|| CoreMlError::Tensor("unsupported MLMultiArray data type".into()))
    }

    /// Runs `f(base, byte_len, strides)` with mutable access to the backing store.
    fn with_mut_bytes<R>(
        &self,
        f: impl FnOnce(*mut u8, usize, &[usize]) -> R,
    ) -> Result<R, CoreMlError> {
        let f = RefCell::new(Some(f));
        let out: RefCell<Option<R>> = RefCell::new(None);
        let block = StackBlock::new(
            |ptr: NonNull<c_void>, len: NSInteger, strides: NonNull<NSArray<NSNumber>>| {
                // SAFETY: Core ML passes a valid NSArray for the duration of the handler.
                let strides = usize_vec(unsafe { strides.as_ref() });
                if let Some(f) = f.borrow_mut().take() {
                    let len = usize::try_from(len).unwrap_or(0);
                    *out.borrow_mut() = Some(f(ptr.as_ptr().cast::<u8>(), len, &strides));
                }
            },
        );
        // SAFETY: the handler runs synchronously; the pointer is valid only inside it.
        unsafe { self.array.getMutableBytesWithHandler(&block) };
        out.into_inner()
            .ok_or_else(|| CoreMlError::Tensor("byte handler not called".into()))
    }

    /// Runs `f(base, byte_len)` with read access to the backing store.
    fn with_bytes<R>(&self, f: impl FnOnce(*const u8, usize) -> R) -> Result<R, CoreMlError> {
        let f = RefCell::new(Some(f));
        let out: RefCell<Option<R>> = RefCell::new(None);
        let block = StackBlock::new(|ptr: NonNull<c_void>, len: NSInteger| {
            if let Some(f) = f.borrow_mut().take() {
                let len = usize::try_from(len).unwrap_or(0);
                *out.borrow_mut() = Some(f(ptr.as_ptr().cast::<u8>().cast_const(), len));
            }
        });
        // SAFETY: the handler runs synchronously; the pointer is valid only inside it.
        unsafe { self.array.getBytesWithHandler(&block) };
        out.into_inner()
            .ok_or_else(|| CoreMlError::Tensor("byte handler not called".into()))
    }

    /// Zero-fills the whole backing store (padding included).
    pub fn fill_zero(&self) -> Result<(), CoreMlError> {
        self.with_mut_bytes(|base, len, _| {
            // SAFETY: `base..base+len` is the array's writable backing store.
            unsafe { std::ptr::write_bytes(base, 0, len) };
        })
    }

    /// Writes logical row-major `data`, converting to the array's element type.
    pub fn write_f32(&self, data: &[f32]) -> Result<(), CoreMlError> {
        let shape = self.shape();
        let n: usize = shape.iter().product();
        if data.len() != n {
            return Err(CoreMlError::Tensor(format!(
                "write of {} values into shape {shape:?}",
                data.len()
            )));
        }
        let dtype = self.dtype_or_err()?;
        self.with_mut_bytes(|base, len, strides| -> Result<(), CoreMlError> {
            check_extent(&shape, strides, dtype, len)?;
            for_each_run(&shape, strides, |r| {
                let src = &data[r.logical..r.logical + r.len];
                for (i, &v) in src.iter().enumerate() {
                    let at = (r.offset + i * r.step) * dtype.size();
                    // SAFETY: `check_extent` proved every strided element lies inside `len`.
                    unsafe { store(base.add(at), dtype, v) };
                }
            });
            Ok(())
        })?
    }

    /// Writes logical row-major integer `data` (for token ids, lengths, prompt ids).
    pub fn write_i32(&self, data: &[i32]) -> Result<(), CoreMlError> {
        if self.dtype_or_err()? == DType::I32 {
            let shape = self.shape();
            if data.len() != shape.iter().product::<usize>() {
                return Err(CoreMlError::Tensor(format!(
                    "write of {} values into shape {shape:?}",
                    data.len()
                )));
            }
            return self.with_mut_bytes(|base, len, strides| -> Result<(), CoreMlError> {
                check_extent(&shape, strides, DType::I32, len)?;
                for_each_run(&shape, strides, |r| {
                    for (i, &v) in data[r.logical..r.logical + r.len].iter().enumerate() {
                        let at = (r.offset + i * r.step) * 4;
                        // SAFETY: in bounds per `check_extent`; unaligned write is fine.
                        unsafe { base.add(at).cast::<i32>().write_unaligned(v) };
                    }
                });
                Ok(())
            })?;
        }
        #[allow(clippy::cast_precision_loss)]
        let as_f: Vec<f32> = data.iter().map(|&v| v as f32).collect();
        self.write_f32(&as_f)
    }

    /// Reads the logical row-major contents as `f32` into `out` (cleared first).
    pub fn read_f32(&self, out: &mut Vec<f32>) -> Result<(), CoreMlError> {
        let shape = self.shape();
        let strides = self.strides();
        let dtype = self.dtype_or_err()?;
        let n: usize = shape.iter().product();
        out.clear();
        out.resize(n, 0.0);
        self.with_bytes(|base, len| -> Result<(), CoreMlError> {
            check_extent(&shape, &strides, dtype, len)?;
            for_each_run(&shape, &strides, |r| {
                for (i, slot) in out[r.logical..r.logical + r.len].iter_mut().enumerate() {
                    let at = (r.offset + i * r.step) * dtype.size();
                    // SAFETY: in bounds per `check_extent`.
                    *slot = unsafe { load(base.add(at), dtype) };
                }
            });
            Ok(())
        })?
    }

    /// Convenience: the contents as a new `Vec<f32>`.
    pub fn to_f32_vec(&self) -> Result<Vec<f32>, CoreMlError> {
        let mut v = Vec::new();
        self.read_f32(&mut v)?;
        Ok(v)
    }
}

fn check_extent(
    shape: &[usize],
    strides: &[usize],
    dtype: DType,
    byte_len: usize,
) -> Result<(), CoreMlError> {
    if strides.len() != shape.len() {
        return Err(CoreMlError::Tensor(format!(
            "strides {strides:?} for shape {shape:?}"
        )));
    }
    if shape.contains(&0) {
        return Ok(());
    }
    let last: usize = shape.iter().zip(strides).map(|(d, s)| (d - 1) * s).sum();
    if (last + 1) * dtype.size() > byte_len {
        return Err(CoreMlError::Tensor(format!(
            "shape {shape:?} strides {strides:?} overrun {byte_len} bytes"
        )));
    }
    Ok(())
}

/// # Safety
/// `p` must be valid for a `dtype`-sized write.
unsafe fn store(p: *mut u8, dtype: DType, v: f32) {
    // SAFETY: caller guarantees `p` is writable for `dtype.size()` bytes.
    unsafe {
        match dtype {
            DType::F16 => p.cast::<u16>().write_unaligned(f32_to_f16_bits(v)),
            DType::F32 => p.cast::<f32>().write_unaligned(v),
            DType::F64 => p.cast::<f64>().write_unaligned(f64::from(v)),
            #[allow(clippy::cast_possible_truncation)]
            DType::I32 => p.cast::<i32>().write_unaligned(v as i32),
            #[allow(clippy::cast_possible_truncation)]
            DType::I8 => p.cast::<i8>().write_unaligned(v as i8),
        }
    }
}

/// # Safety
/// `p` must be valid for a `dtype`-sized read.
unsafe fn load(p: *const u8, dtype: DType) -> f32 {
    // SAFETY: caller guarantees `p` is readable for `dtype.size()` bytes.
    unsafe {
        match dtype {
            DType::F16 => f16_bits_to_f32(p.cast::<u16>().read_unaligned()),
            DType::F32 => p.cast::<f32>().read_unaligned(),
            #[allow(clippy::cast_possible_truncation)]
            DType::F64 => p.cast::<f64>().read_unaligned() as f32,
            #[allow(clippy::cast_precision_loss)]
            DType::I32 => p.cast::<i32>().read_unaligned() as f32,
            DType::I8 => f32::from(p.cast::<i8>().read_unaligned()),
        }
    }
}

/// IEEE 754 binary32 → binary16, round to nearest even.
pub(crate) fn f32_to_f16_bits(v: f32) -> u16 {
    let x = v.to_bits();
    let sign = ((x >> 16) & 0x8000) as u16;
    let exp = ((x >> 23) & 0xff) as i32;
    let man = x & 0x007f_ffff;
    if exp == 0xff {
        // Inf / NaN (keep NaN quiet).
        return sign | 0x7c00 | if man != 0 { 0x0200 } else { 0 };
    }
    let e = exp - 127 + 15;
    if e >= 0x1f {
        return sign | 0x7c00;
    }
    if e <= 0 {
        if e < -10 {
            return sign;
        }
        let m = man | 0x0080_0000;
        let shift = (14 - e) as u32;
        let half = 1u32 << (shift - 1);
        let rem = m & ((1u32 << shift) - 1);
        let mut h = m >> shift;
        if rem > half || (rem == half && (h & 1) == 1) {
            h += 1;
        }
        return sign | h as u16;
    }
    let mut h = ((e as u32) << 10) | (man >> 13);
    let rem = man & 0x1fff;
    if rem > 0x1000 || (rem == 0x1000 && (h & 1) == 1) {
        h += 1; // may carry into the exponent, which is the correct rounding
    }
    sign | h as u16
}

/// IEEE 754 binary16 → binary32 (exact).
pub(crate) fn f16_bits_to_f32(h: u16) -> f32 {
    let sign = u32::from(h & 0x8000) << 16;
    let exp = u32::from((h >> 10) & 0x1f);
    let man = u32::from(h & 0x03ff);
    let bits = match (exp, man) {
        (0, 0) => sign,
        (0, _) => {
            // Subnormal: normalise.
            let mut e = 127 - 15 + 1;
            let mut m = man;
            while m & 0x0400 == 0 {
                m <<= 1;
                e -= 1;
            }
            sign | (e << 23) | ((m & 0x03ff) << 13)
        }
        (0x1f, _) => sign | 0x7f80_0000 | (man << 13),
        _ => sign | ((exp + 127 - 15) << 23) | (man << 13),
    };
    f32::from_bits(bits)
}

#[cfg(test)]
mod tests {
    use super::*;

    // Protects: S1 valid-output check; FP16 encoder inputs/outputs must round-trip exactly.
    #[test]
    fn f16_conversion_round_trips_every_finite_half() {
        for h in 0u16..=0xffff {
            let exp = (h >> 10) & 0x1f;
            if exp == 0x1f {
                continue;
            }
            let back = f32_to_f16_bits(f16_bits_to_f32(h));
            // -0.0 and +0.0 keep their sign bit.
            assert_eq!(back, h, "half {h:#06x}");
        }
        assert_eq!(f32_to_f16_bits(1.0e6), 0x7c00);
        assert_eq!(f32_to_f16_bits(65520.0), 0x7c00);
        assert_eq!(f32_to_f16_bits(1.000_488_3), 0x3c00); // ties to even
    }
}
