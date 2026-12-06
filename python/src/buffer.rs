// SPDX-License-Identifier: BSD-2-Clause

//! Execute one native, aligned, contiguous numeric lane. `PyO3` owns buffer
//! acquisition and dtype validation; adapters use library conversions otherwise.

use crate::args::normalize_kth;
use crate::containers::{Output, Request};
use crate::encoding::{
    NumericElem, argpartition_slice, argsort_slice, partition_slice, sort_slice,
};
use crate::pool::Threads;
use pyo3::buffer::{Element, PyUntypedBuffer};
use pyo3::exceptions::{PyRuntimeError, PyTypeError, PyValueError};
use pyo3::prelude::*;

/// The adapter supplies a single numeric lane with native byte order. External
/// storage remains pinned and the calling thread holds the GIL through all work.
/// Callers exclude simultaneous C-level access to the same storage.
pub(crate) fn execute_lane(a: &Bound<'_, PyAny>, request: Request<'_>) -> PyResult<Vec<usize>> {
    let buffer = PyUntypedBuffer::get(a).map_err(|err| PyTypeError::new_err(err.to_string()))?;
    if buffer.dimensions() != 1 || !buffer.is_c_contiguous() {
        return Err(PyTypeError::new_err("expected a contiguous numeric lane"));
    }
    if request.output != Output::Indices && buffer.readonly() {
        return Err(PyValueError::new_err("buffer is read-only"));
    }
    macro_rules! numeric {
        ($($ty:ty),*) => {$(
            if let Ok(typed) = buffer.as_typed::<$ty>() {
                return execute_typed(typed, request);
            }
        )*};
    }
    numeric!(i8, u8, i16, u16, i32, u32, i64, u64, f32, f64);
    Err(PyTypeError::new_err(
        "unsupported numeric dtype, byte order or alignment",
    ))
}

fn execute_typed<T: Element + NumericElem>(
    buffer: &pyo3::buffer::PyBuffer<T>,
    request: Request<'_>,
) -> PyResult<Vec<usize>> {
    if buffer.item_count() == 0 {
        return Ok(Vec::new());
    }
    let ranks = request
        .kth
        .map(|kth| normalize_kth(kth, buffer.item_count()))
        .transpose()?;
    if ranks.as_ref().is_some_and(Vec::is_empty) {
        return Ok(if request.output == Output::Indices {
            (0..buffer.item_count()).collect()
        } else {
            Vec::new()
        });
    }
    let mut pointer = buffer
        .as_slice_ptr()
        .ok_or_else(|| PyTypeError::new_err("expected contiguous storage"))?;
    let parallel = request.threads != Threads::Serial;
    // SAFETY: PyO3 validates type, alignment and contiguity and pins the export.
    // Only this branch creates a shared borrow; kernels only read source values.
    // The GIL is held until Rayon workers join. Foreign concurrent access is
    // excluded by the public call contract.
    if request.output == Output::Indices {
        // SAFETY: the validated pinned shared lane is read-only, as described above.
        let values = unsafe { pointer.as_ref() };
        return request
            .threads
            .run(|| match ranks.as_deref() {
                Some(ranks) => argpartition_slice(values, ranks, request.descending, parallel),
                None => argsort_slice(values, request.descending, parallel),
            })
            .map_err(|err| PyRuntimeError::new_err(err.to_string()));
    }
    // SAFETY: same pinning and layout checks; execute_lane also checked writable.
    // The adapter supplies an exclusive lane, with no Python callbacks during
    // this borrow and no overlapping worker slices.
    let values = unsafe { pointer.as_mut() };
    request
        .threads
        .run(|| match ranks.as_deref() {
            Some(ranks) => partition_slice(values, ranks, request.descending, parallel),
            None => sort_slice(values, request.descending, parallel),
        })
        .map_err(|err| PyRuntimeError::new_err(err.to_string()))?;
    Ok(Vec::new())
}
