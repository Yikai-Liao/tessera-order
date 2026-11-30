// SPDX-License-Identifier: BSD-2-Clause

//! `NumPy` owns array layout, allocation and dtype-aware element movement.

use super::{Output, Request, keys};
use crate::args::{Axis, normalize_kth};
use crate::buffer;
use crate::encoding::NumericKeys;
use numpy::{PyUntypedArray, PyUntypedArrayMethods};
use pyo3::exceptions::{PyTypeError, PyValueError};
use pyo3::prelude::*;
use pyo3::types::{PyDict, PyList, PySlice, PyString, PyTuple};

pub(super) fn detect<'py>(a: &Bound<'py, PyAny>) -> PyResult<Option<Bound<'py, PyAny>>> {
    let Some(np) = crate::loaded_numpy(a.py())? else {
        return Ok(None);
    };
    Ok(a.is_instance(&np.getattr("ndarray")?)?.then_some(np))
}

fn base<'py>(a: &Bound<'py, PyAny>, np: &Bound<'py, PyAny>) -> PyResult<Bound<'py, PyAny>> {
    let ndarray = np.getattr("ndarray")?;
    ndarray.getattr("view")?.call1((a, &ndarray))
}

fn axis(a: &Bound<'_, PyAny>, requested: Axis) -> PyResult<Option<usize>> {
    let ndim = a.cast::<PyUntypedArray>()?.ndim();
    match requested {
        Axis::None => Ok(None),
        Axis::Index(raw) => {
            let index = if raw < 0 {
                ndim as i128 + raw as i128
            } else {
                raw as i128
            };
            if index < 0 || index >= ndim as i128 {
                Err(PyValueError::new_err("axis is out of bounds"))
            } else {
                Ok(Some(index as usize))
            }
        }
    }
}

fn empty<'py>(
    np: &Bound<'py, PyAny>,
    shape: &[usize],
    dtype: &Bound<'py, PyAny>,
) -> PyResult<Bound<'py, PyAny>> {
    let kwargs = PyDict::new(np.py());
    kwargs.set_item("dtype", dtype)?;
    let output = np
        .getattr("empty")?
        .call((shape.to_vec(),), Some(&kwargs))?;
    let output = base(&output, np)?;
    if output.cast::<PyUntypedArray>()?.shape() != shape || !output.getattr("dtype")?.eq(dtype)? {
        return Err(PyTypeError::new_err("output array does not match request"));
    }
    writable(&output, np)?;
    Ok(output)
}

/// `NumPy` owns exact overlap analysis for writable strided layouts.
fn writable(a: &Bound<'_, PyAny>, np: &Bound<'_, PyAny>) -> PyResult<()> {
    let flags = a.getattr("flags")?;
    if !flags.getattr("writeable")?.extract::<bool>()? {
        return Err(PyValueError::new_err("array is read-only"));
    }
    let array = a.cast::<PyUntypedArray>()?;
    if array.len() == 0
        || array.dtype().getattr("itemsize")?.extract::<usize>()? == 0
        || flags.getattr("c_contiguous")?.extract::<bool>()?
        || flags.getattr("f_contiguous")?.extract::<bool>()?
    {
        return Ok(());
    }
    for (dimension, &len) in array.shape().iter().enumerate() {
        if len <= 1 {
            continue;
        }
        let slices = |start, stop| -> PyResult<Bound<'_, PyTuple>> {
            let mut indices = Vec::with_capacity(array.ndim());
            for d in 0..array.ndim() {
                indices.push(if d == dimension {
                    PySlice::new(a.py(), start, stop, 1)
                } else {
                    PySlice::new(a.py(), 0, isize::MAX, 1)
                });
            }
            PyTuple::new(a.py(), indices)
        };
        let left = a.get_item(slices(0, (len / 2) as isize)?)?;
        let right = a.get_item(slices((len / 2) as isize, len as isize)?)?;
        let overlap = np
            .getattr("shares_memory")?
            .call1((left, right))
            .map_err(|err| {
                PyValueError::new_err(format!("unsupported layout overlap analysis: {err}"))
            })?;
        if overlap.extract::<bool>()? {
            return Err(PyValueError::new_err("buffer has overlapping elements"));
        }
    }
    Ok(())
}

/// Stream C-order coordinates without retaining per-position indices or a view
/// of storage that callbacks may resize. `ndindex` materializes axis ranges in
/// `NumPy` 2.5; `nditer` over a broadcast scalar keeps only dimensional state.
fn coordinates<'py>(
    np: &Bound<'py, PyAny>,
    shape: &[usize],
) -> PyResult<impl Iterator<Item = PyResult<Bound<'py, PyAny>>> + 'py> {
    let dummy = np
        .getattr("broadcast_to")?
        .call1((0, PyTuple::new(np.py(), shape)?))?;
    let kwargs = PyDict::new(np.py());
    kwargs.set_item("flags", ["multi_index", "zerosize_ok"])?;
    kwargs.set_item("order", "C")?;
    let iterator = np.getattr("nditer")?.call((dummy,), Some(&kwargs))?;
    Ok(iterator
        .try_iter()?
        .map(move |value| value.and_then(|_| iterator.getattr("multi_index"))))
}

/// Move the selected axis last; basic indexing then exposes one native lane.
fn lanes<'py>(
    a: &Bound<'py, PyAny>,
    np: &Bound<'py, PyAny>,
    axis: Option<usize>,
) -> PyResult<Box<dyn Iterator<Item = PyResult<Bound<'py, PyAny>>> + 'py>> {
    let Some(axis) = axis else {
        return Ok(Box::new(std::iter::once(a.call_method1("ravel", ("C",)))));
    };
    let moved = np.getattr("moveaxis")?.call1((a, axis, -1))?;
    let shape = moved.cast::<PyUntypedArray>()?.shape().to_vec();
    let indices = coordinates(np, &shape[..shape.len() - 1])?;
    Ok(Box::new(indices.map(move |index| moved.get_item(index?))))
}

/// Copy POD as opaque records when `NumPy` authorizes that view. Reference-bearing
/// and custom dtypes retain `NumPy`'s own lifecycle-aware representation.
fn snapshot<'py>(
    a: &Bound<'py, PyAny>,
    np: &Bound<'py, PyAny>,
) -> PyResult<(Bound<'py, PyAny>, bool)> {
    let size = a.getattr("dtype")?.getattr("itemsize")?;
    let void = np.getattr("dtype")?.call1((("V", size),))?;
    match a.call_method1("view", (void,)) {
        Ok(bytes) => Ok((bytes.call_method0("copy")?, true)),
        Err(_) => Ok((a.call_method0("copy")?, false)),
    }
}

pub(super) fn execute(
    a: &Bound<'_, PyAny>,
    np: &Bound<'_, PyAny>,
    request: Request<'_>,
    key: Option<&Bound<'_, PyAny>>,
) -> PyResult<Py<PyAny>> {
    let py = a.py();
    let source = base(a, np)?;
    let array = source.cast::<PyUntypedArray>()?;
    let shape = array.shape().to_vec();
    let strides = array.strides().to_vec();
    let dtype = source.getattr("dtype")?;
    if key.is_none() {
        let kind: String = dtype.getattr("kind")?.extract()?;
        let size = dtype.getattr("itemsize")?.extract::<usize>()?;
        if !matches!(
            (kind.as_str(), size),
            ("i" | "u", 1 | 2 | 4 | 8) | ("f", 4 | 8)
        ) {
            return Err(PyTypeError::new_err("unsupported numeric array dtype"));
        }
    }
    let axis = axis(&source, request.axis)?;
    let lane_len = axis.map_or(array.len(), |axis| shape[axis]);
    let ranks = request
        .kth
        .map(|raw| normalize_kth(raw, lane_len))
        .transpose()?;
    if request.output == Output::Inplace {
        writable(&source, np)?;
    }
    let out_shape = if axis.is_none() {
        vec![array.len()]
    } else {
        shape.clone()
    };
    if array.len() == 0 {
        return if request.output == Output::Inplace {
            Ok(py.None())
        } else {
            Ok(empty(
                np,
                &out_shape,
                &if request.output == Output::Indices {
                    np.getattr("intp")?
                } else {
                    dtype
                },
            )?
            .unbind())
        };
    }
    if let Some(key) = key {
        let (saved, raw) = snapshot(&source, np)?;
        let data = data_pointer(array);
        let metadata_unchanged = || -> PyResult<()> {
            let current = a.cast::<PyUntypedArray>()?;
            if current.shape() != shape
                || current.strides() != strides
                || data_pointer(current) != data
                || !current.dtype().eq(&dtype)?
            {
                return Err(PyValueError::new_err("array modified during sort"));
            }
            Ok(())
        };
        let unchanged = || -> PyResult<()> {
            metadata_unchanged()?;
            let live = base(a, np)?;
            let equal = if raw {
                live.call_method0("tobytes")?
                    .eq(saved.call_method0("tobytes")?)?
            } else {
                same_elements(&live, &saved)?
            };
            if !equal {
                return Err(PyValueError::new_err("array modified during sort"));
            }
            Ok(())
        };
        let mut scalars = keys::ScalarTypes::new(py)?;
        let mut numeric = Vec::new();
        // Flattened callbacks must read live records, including non-contiguous
        // structured views. NumPy owns C-order indexing at every dimensionality.
        let mut source_lanes = if axis.is_none() {
            Box::new(std::iter::once(Ok(source.clone())))
                as Box<dyn Iterator<Item = PyResult<Bound<'_, PyAny>>>>
        } else {
            lanes(&source, np, axis)?
        };
        loop {
            metadata_unchanged()?;
            let Some(lane) = source_lanes.next() else {
                break;
            };
            let lane = lane?;
            let mut values: Box<dyn Iterator<Item = PyResult<Bound<'_, PyAny>>>> = if axis.is_none()
            {
                let indices = coordinates(np, &shape)?;
                Box::new(indices.map(move |index| lane.get_item(index?)))
            } else {
                Box::new(lane.try_iter()?)
            };
            let mut keys = NumericKeys::Empty;
            loop {
                // A callback can reallocate even when it restores shape and values.
                // Validate before advancing any iterator backed by the old storage.
                metadata_unchanged()?;
                let Some(value) = values.next() else { break };
                let result = key.call1((value?,));
                if result.is_err() {
                    unchanged()?;
                }
                if let Err(err) = scalars.push(&mut keys, &result?) {
                    unchanged()?;
                    return Err(err);
                }
            }
            numeric.push(keys);
        }
        unchanged()?;
        let indices = keys::order_lanes(py, &numeric, ranks.as_deref(), request)?;
        unchanged()?;
        let output = if request.output == Output::Inplace {
            let live = base(a, np)?;
            writable(&live, np)?;
            live
        } else {
            empty(
                np,
                &out_shape,
                &if request.output == Output::Indices {
                    np.getattr("intp")?
                } else {
                    dtype.clone()
                },
            )?
        };
        if request.output != Output::Inplace
            && np
                .getattr("shares_memory")?
                .call1((&source, &output))?
                .extract::<bool>()?
        {
            return Err(PyValueError::new_err("output buffer aliases the input"));
        }
        unchanged()?;
        let target = if raw && request.output != Output::Indices {
            output.call_method1("view", (saved.getattr("dtype")?,))?
        } else {
            output.clone()
        };
        let destination_axis = axis.or(Some(0));
        let destination = lanes(&target, np, destination_axis)?;
        if request.output == Output::Indices {
            for (dst, order) in destination.zip(&indices) {
                let dst = dst?;
                np.getattr("copyto")?
                    .call1((&dst, PyList::new(py, order)?))?;
            }
        } else {
            for ((dst, src), order) in destination.zip(lanes(&saved, np, axis)?).zip(&indices) {
                let (dst, src) = (dst?, src?);
                let values = src.call_method1("take", (PyList::new(py, order)?,))?;
                np.getattr("copyto")?.call1((&dst, values))?;
            }
        }
        return Ok(if request.output == Output::Inplace {
            py.None()
        } else {
            output.unbind()
        });
    }
    let output = if request.output == Output::Inplace {
        source.clone()
    } else {
        empty(
            np,
            &out_shape,
            &if request.output == Output::Indices {
                np.getattr("intp")?
            } else {
                dtype.clone()
            },
        )?
    };
    if request.output != Output::Inplace
        && np
            .getattr("shares_memory")?
            .call1((&source, &output))?
            .extract::<bool>()?
    {
        return Err(PyValueError::new_err("output buffer aliases the input"));
    }
    // Eight-byte longdouble uses buffer format `g`, which PyO3 cannot type.
    // A same-width NumPy view keeps its bits and byte order while exposing `d`.
    let longdouble_bytes = dtype.getattr("itemsize")?.extract::<usize>()?;
    let (source, target) =
        if dtype.getattr("char")?.extract::<String>()? == "g" && longdouble_bytes == 8 {
            let double = np
                .getattr("dtype")?
                .call1(("f8",))?
                .call_method1("newbyteorder", (dtype.getattr("byteorder")?,))?;
            (
                source.call_method1("view", (&double,))?,
                if request.output == Output::Indices {
                    output.clone()
                } else {
                    output.call_method1("view", (&double,))?
                },
            )
        } else {
            (source, output.clone())
        };
    let destination = lanes(&target, np, axis.or(Some(0)))?;
    let dtype = source.getattr("dtype")?;
    let native = dtype.call_method1("newbyteorder", ("=",))?;
    let is_native = dtype.eq(&native)?;
    let direct = |lane: &Bound<'_, PyAny>| -> PyResult<bool> {
        let flags = lane.getattr("flags")?;
        Ok(is_native
            && flags.getattr("aligned")?.extract::<bool>()?
            && flags.getattr("c_contiguous")?.extract::<bool>()?)
    };
    for (src, dst) in lanes(&source, np, axis)?.zip(destination) {
        let (src, dst) = (src?, dst?);
        let lane = if request.output == Output::Indices && direct(&src)? {
            src.clone()
        } else if request.output != Output::Indices && direct(&dst)? {
            if request.output == Output::Copy {
                np.getattr("copyto")?.call1((&dst, &src))?;
            }
            dst.clone()
        } else {
            let kwargs = PyDict::new(py);
            kwargs.set_item("dtype", &native)?;
            np.getattr("array")?.call((&src,), Some(&kwargs))?
        };
        let indices = buffer::execute_lane(
            &lane,
            Request {
                axis: Axis::Index(0),
                ..request
            },
        )?;
        if request.output == Output::Indices {
            np.getattr("copyto")?
                .call1((&dst, PyList::new(py, indices)?))?;
        } else if !lane.is(&dst) {
            np.getattr("copyto")?.call1((&dst, lane))?;
        }
    }
    Ok(if request.output == Output::Inplace {
        py.None()
    } else {
        output.unbind()
    })
}

fn data_pointer(array: &Bound<'_, PyUntypedArray>) -> *mut std::ffi::c_char {
    // SAFETY: rust-numpy validated the ndarray and this thread holds the GIL.
    // Read only the current allocation address; never dereference its storage.
    unsafe { (*numpy::npyffi::_PyArray_GET_ITEM_DATA(array.as_array_ptr())).data }
}

/// Compare fields rather than struct padding, and object identities rather than
/// Python equality. Owned copies keep object slots alive throughout callbacks.
fn same_elements(live: &Bound<'_, PyAny>, saved: &Bound<'_, PyAny>) -> PyResult<bool> {
    if !live.getattr("shape")?.eq(saved.getattr("shape")?)?
        || !live.getattr("dtype")?.eq(saved.getattr("dtype")?)?
    {
        return Ok(false);
    }
    let dtype = saved.getattr("dtype")?;
    let names = dtype.getattr("names")?;
    if !names.is_none() {
        for name in names.try_iter()? {
            let name = name?;
            if !same_elements(&live.get_item(&name)?, &saved.get_item(&name)?)? {
                return Ok(false);
            }
        }
        return Ok(true);
    }
    let kind: String = dtype.getattr("kind")?.extract()?;
    if kind == "O" || kind == "T" {
        for (a, b) in live
            .call_method1("ravel", ("C",))?
            .try_iter()?
            .zip(saved.call_method1("ravel", ("C",))?.try_iter()?)
        {
            let (a, b) = (a?, b?);
            if !a.is(&b)
                && !(kind == "T"
                    && a.is_instance_of::<PyString>()
                    && b.is_instance_of::<PyString>()
                    && a.eq(&b)?)
            {
                return Ok(false);
            }
        }
        return Ok(true);
    }
    // NumPy performs the byte copy; Rust never interprets dtype padding as u8.
    live.call_method0("tobytes")?
        .eq(saved.call_method0("tobytes")?)
}
