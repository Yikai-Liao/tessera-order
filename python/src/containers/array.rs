// SPDX-License-Identifier: BSD-2-Clause

use super::{Output, Request, keys, validate_1d};
use crate::buffer;
use crate::encoding::NumericKeys;
use pyo3::exceptions::PyValueError;
use pyo3::prelude::*;
use pyo3::sync::PyOnceLock;
use pyo3::types::{PyBytes, PyList, PySlice, PyType};

static ARRAY: PyOnceLock<Py<PyType>> = PyOnceLock::new();

fn array_type<'py>(py: Python<'py>) -> PyResult<&'py Bound<'py, PyType>> {
    Ok(ARRAY
        .get_or_try_init(py, || {
            Ok::<_, PyErr>(
                py.import("array")?
                    .getattr("array")?
                    .cast_into::<PyType>()?
                    .unbind(),
            )
        })?
        .bind(py))
}

pub(super) fn is_array(a: &Bound<'_, PyAny>) -> PyResult<bool> {
    a.is_instance(array_type(a.py())?)
}

/// Bypass Python 3.12+ subclass buffer overrides. No export survives a key
/// callback, so callbacks can resize the input and mutation checks can report it.
fn storage<'py>(a: &Bound<'py, PyAny>, ty: &Bound<'py, PyType>) -> PyResult<Bound<'py, PyAny>> {
    if ty.hasattr("__buffer__")? {
        ty.getattr("__buffer__")?
            .call1((a, pyo3::ffi::PyBUF_STRIDES | pyo3::ffi::PyBUF_FORMAT))
    } else {
        Ok(a.clone())
    }
}

pub(super) fn execute(
    a: &Bound<'_, PyAny>,
    request: Request<'_>,
    key: Option<&Bound<'_, PyAny>>,
) -> PyResult<Py<PyAny>> {
    let py = a.py();
    let ty = array_type(py)?;
    let len: usize = ty.getattr("__len__")?.call1((a,))?.extract()?;
    let ranks = validate_1d(request, len)?;
    if len == 0 {
        if key.is_none() {
            let itemsize: usize = ty
                .getattr("itemsize")?
                .call_method1("__get__", (a, ty))?
                .extract()?;
            let typecode = ty.getattr("typecode")?.call_method1("__get__", (a, ty))?;
            let probe = ty.call1((typecode,))?;
            probe.call_method1("frombytes", (PyBytes::new(py, &vec![0; itemsize]),))?;
            buffer::execute_lane(
                &storage(&probe, ty)?,
                Request {
                    output: Output::Indices,
                    threads: crate::pool::Threads::Serial,
                    ..request
                },
            )?;
        }
        return Ok(match request.output {
            Output::Copy => ty.getattr("__copy__")?.call1((a,))?.unbind(),
            Output::Inplace => py.None(),
            Output::Indices => PyList::empty(py).into_any().unbind(),
        });
    }
    if let Some(key) = key {
        return execute_key(a, ty, request, key, ranks.as_deref());
    }
    let output = if request.output == Output::Copy {
        ty.getattr("__copy__")?.call1((a,))?
    } else {
        a.clone()
    };
    let indices = buffer::execute_lane(&storage(&output, ty)?, request)?;
    Ok(match request.output {
        Output::Inplace => py.None(),
        Output::Copy => output.unbind(),
        Output::Indices => PyList::new(py, indices)?.into_any().unbind(),
    })
}

fn execute_key<'py>(
    a: &Bound<'py, PyAny>,
    ty: &Bound<'py, PyType>,
    request: Request<'_>,
    key: &Bound<'_, PyAny>,
    ranks: Option<&[usize]>,
) -> PyResult<Py<PyAny>> {
    let py = a.py();
    // The stdlib snapshot owns the values used for both keys and movement.
    let snapshot = ty.getattr("__copy__")?.call1((a,))?;
    let saved_bytes = snapshot.call_method0("tobytes")?;
    let length = ty.getattr("__len__")?;
    let len: usize = snapshot.len()?;
    let unchanged = || {
        if length.call1((a,))?.extract::<usize>()? != len
            || !ty.getattr("tobytes")?.call1((a,))?.eq(&saved_bytes)?
        {
            Err(PyValueError::new_err("array modified during sort"))
        } else {
            Ok(())
        }
    };
    let mut scalars = keys::ScalarTypes::new(py)?;
    let mut numeric = NumericKeys::Empty;
    for i in 0..len {
        if length.call1((a,))?.extract::<usize>()? != len {
            return Err(PyValueError::new_err("array modified during sort"));
        }
        let result = key.call1((snapshot.get_item(i)?,));
        if result.is_err() {
            unchanged()?;
        }
        if let Err(err) = scalars.push(&mut numeric, &result?) {
            unchanged()?;
            return Err(err);
        }
    }
    let indices = keys::order_lanes(py, &[numeric], ranks, request)?;
    unchanged()?;
    if request.output == Output::Indices {
        return Ok(PyList::new(py, &indices[0])?.into_any().unbind());
    }
    // Reorder complete byte records with stdlib operations: scalar float
    // conversion can quiet signaling NaNs and lose their original payload bits.
    let itemsize: usize = snapshot.getattr("itemsize")?.extract()?;
    let pieces = PyList::empty(py);
    for &index in &indices[0] {
        pieces.append(saved_bytes.get_item(PySlice::new(
            py,
            (index * itemsize) as isize,
            ((index + 1) * itemsize) as isize,
            1,
        ))?)?;
    }
    let output = ty.call1((snapshot.getattr("typecode")?,))?;
    output.call_method1(
        "frombytes",
        (PyBytes::new(py, b"").call_method1("join", (pieces,))?,),
    )?;
    if request.output == Output::Inplace {
        unchanged()?;
        ty.getattr("__setitem__")?
            .call1((a, PySlice::full(py), output))?;
        Ok(py.None())
    } else {
        Ok(output.unbind())
    }
}
