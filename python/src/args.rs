// SPDX-License-Identifier: BSD-2-Clause

//! Shared Python argument validation; lane bounds are checked after dispatch.

use crate::pool::Threads;
use pyo3::exceptions::{PyOverflowError, PyTypeError, PyValueError};
use pyo3::prelude::*;
use pyo3::types::{PyBool, PyByteArray, PyBytes, PyInt, PyString};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Axis {
    None,
    Index(isize),
}

pub(crate) fn parse_axis(obj: &Bound<'_, PyAny>, allow_none: bool) -> PyResult<Axis> {
    if obj.is_none() {
        return if allow_none {
            Ok(Axis::None)
        } else {
            Err(PyTypeError::new_err(
                "axis=None is not supported for in-place operations",
            ))
        };
    }
    reject_bool(obj, "axis")?;
    let index = obj.extract().map_err(|err: PyErr| {
        if err.is_instance_of::<PyOverflowError>(obj.py()) {
            PyValueError::new_err("axis is out of bounds")
        } else {
            err
        }
    })?;
    Ok(Axis::Index(index))
}

pub(crate) fn parse_descending(obj: &Bound<'_, PyAny>) -> PyResult<bool> {
    if obj.is_none() {
        return Ok(false);
    }
    if !obj.is_instance_of::<PyBool>() {
        return Err(PyTypeError::new_err("descending must be bool or None"));
    }
    obj.extract()
}

pub(crate) fn parse_threads(obj: &Bound<'_, PyAny>) -> PyResult<Threads> {
    if obj.is_none() {
        return Ok(Threads::Global);
    }
    reject_bool(obj, "threads")?;
    match obj.extract::<isize>() {
        Ok(n) if n < 1 => return Err(PyValueError::new_err("threads must be at least 1")),
        Ok(1) => return Ok(Threads::Serial),
        Ok(n) => return Ok(Threads::Fixed(n as usize)),
        Err(err) if !err.is_instance_of::<PyOverflowError>(obj.py()) => return Err(err),
        Err(_) => {}
    }
    let index = obj
        .py()
        .import("operator")?
        .getattr("index")?
        .call1((obj,))?;
    if index.lt(1)? {
        return Err(PyValueError::new_err("threads must be at least 1"));
    }
    match index.extract::<usize>()? {
        1 => Ok(Threads::Serial),
        n => Ok(Threads::Fixed(n)),
    }
}

pub(crate) fn parse_key<'py>(obj: &Bound<'py, PyAny>) -> PyResult<Option<Bound<'py, PyAny>>> {
    if obj.is_none() {
        Ok(None)
    } else if obj.is_callable() {
        Ok(Some(obj.clone()))
    } else {
        Err(PyTypeError::new_err("key must be callable or None"))
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum RawKth {
    Single(isize),
    Many(Vec<isize>),
}

pub(crate) fn parse_kth(obj: &Bound<'_, PyAny>) -> PyResult<RawKth> {
    fn rank(obj: &Bound<'_, PyAny>) -> PyResult<isize> {
        reject_bool(obj, "kth")?;
        obj.extract().map_err(|err: PyErr| {
            if err.is_instance_of::<PyOverflowError>(obj.py()) {
                PyValueError::new_err("kth is out of bounds")
            } else {
                err
            }
        })
    }
    reject_bool(obj, "kth")?;
    match rank(obj) {
        Ok(value) => return Ok(RawKth::Single(value)),
        Err(err) if !err.is_instance_of::<PyTypeError>(obj.py()) => return Err(err),
        Err(_) => {}
    }
    if obj.is_instance_of::<PyString>()
        || obj.is_instance_of::<PyBytes>()
        || obj.is_instance_of::<PyByteArray>()
    {
        return Err(PyTypeError::new_err(
            "kth must be an integer or a sequence of integers",
        ));
    }
    // Vec extraction accepts the sequence protocol, including NumPy arrays.
    let sequence = obj.extract::<Vec<Bound<'_, PyAny>>>()?;
    let ranks = sequence.iter().map(rank).collect::<PyResult<_>>()?;
    Ok(RawKth::Many(ranks))
}

/// Normalizes negative ranks, checks lane bounds, and sorts and deduplicates.
pub(crate) fn normalize_kth(raw: &RawKth, len: usize) -> PyResult<Vec<usize>> {
    let ranks = match raw {
        RawKth::Single(rank) => std::slice::from_ref(rank),
        RawKth::Many(ranks) => ranks,
    };
    let mut normalized = ranks
        .iter()
        .map(|&rank| {
            let index = if rank < 0 {
                len as i128 + rank as i128
            } else {
                rank as i128
            };
            if index < 0 || index >= len as i128 {
                Err(PyValueError::new_err("kth is out of bounds"))
            } else {
                Ok(index as usize)
            }
        })
        .collect::<PyResult<Vec<_>>>()?;
    normalized.sort_unstable();
    normalized.dedup();
    Ok(normalized)
}

fn reject_bool(obj: &Bound<'_, PyAny>, name: &str) -> PyResult<()> {
    if obj.is_instance_of::<PyBool>() {
        return Err(PyTypeError::new_err(format!("{name} must not be bool")));
    }
    if obj.is_instance_of::<PyInt>() {
        return Ok(());
    }
    if let Some(np) = crate::loaded_numpy(obj.py())?
        && let Ok(np_bool) = np.getattr("bool_")
        && obj.is_instance(&np_bool)?
    {
        return Err(PyTypeError::new_err(format!("{name} must not be bool")));
    }
    Ok(())
}
