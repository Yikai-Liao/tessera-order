# SPDX-License-Identifier: BSD-2-Clause

import array
import importlib.util
import os
import struct
import subprocess
import sys

import pytest
import tessera_order as ts
from test_list import assert_index_partition


def assert_array_partition(result, expected, ranks, key=None, descending=False):
    ranks = [ranks] if isinstance(ranks, int) else ranks
    ranks = sorted({rank % len(expected) for rank in ranks})
    assert result.typecode == expected.typecode
    assert len(result) == len(expected)
    for rank in ranks:
        assert result[rank] == expected[rank]
    for lo, hi in zip([-1, *ranks], [*ranks, len(expected)]):
        assert sorted(result[lo + 1 : hi], key=key, reverse=descending) == list(
            expected[lo + 1 : hi]
        )
    assert sorted(result, key=key, reverse=descending) == list(expected)


@pytest.mark.parametrize("typecode", "bBhHiIlLqQfd")
@pytest.mark.parametrize("descending", [False, True])
def test_array_operations(typecode, descending):
    a = array.array(typecode, [3, 1, 3, 0, 2, 1])
    before = a.tobytes()
    order = sorted(range(len(a)), key=a.__getitem__, reverse=descending)
    expected = array.array(typecode, (a[i] for i in order))
    opts = dict(descending=descending, threads=2)
    ranks = [0, -1, 2, 2]
    assert ts.sort(a, **opts) == expected
    assert ts.argsort(a, **opts) == order
    assert_array_partition(
        ts.partition(a, ranks, **opts), expected, ranks, descending=descending
    )
    assert_index_partition(
        ts.argpartition(a, ranks, **opts), order, ranks, a.__getitem__, descending
    )
    assert a.tobytes() == before
    work = a[:]
    assert ts.sort_inplace(work, **opts) is None
    assert work == expected
    work = a[:]
    assert ts.partition_inplace(work, ranks, **opts) is None
    assert_array_partition(work, expected, ranks, descending=descending)
    assert ts.partition(a, [], **opts) == a
    assert ts.argpartition(a, [], **opts) == list(range(len(a)))


def test_empty_and_argument_errors():
    empty = array.array("d")
    assert ts.sort(empty) == empty
    assert ts.argsort(empty) == []
    assert ts.sort_inplace(empty) is None
    assert ts.partition(empty, [], threads=sys.maxsize) == empty
    assert ts.argpartition(empty, []) == []
    assert ts.partition_inplace(empty, []) is None
    with pytest.raises(ValueError):
        ts.partition(empty, 0)
    unicode_empty = array.array("u")
    assert (
        ts.sort(unicode_empty, key=lambda _: pytest.fail("key called")) == unicode_empty
    )
    with pytest.raises(TypeError, match="unsupported numeric dtype"):
        ts.sort(unicode_empty)
    a = array.array("i", [2, 1])
    assert ts.partition_inplace(a, [], threads=sys.maxsize) is None
    assert a.tolist() == [2, 1]
    assert ts.argpartition(a, [], threads=sys.maxsize) == [0, 1]
    for axis in (-1, 0, None):
        assert ts.sort(a, axis).tolist() == [1, 2]
    for axis in (-2, 1, 2**200, -(2**200)):
        with pytest.raises(ValueError):
            ts.sort(a, axis=axis)
    for threads, error in (
        (True, TypeError),
        (1.0, TypeError),
        ("2", TypeError),
        (0, ValueError),
        (-(2**200), ValueError),
        (2**200, OverflowError),
    ):
        with pytest.raises(error):
            ts.sort(a, threads=threads)
    with pytest.raises(TypeError):
        ts.sort_inplace(a, axis=None)
    with pytest.raises(TypeError):
        ts.partition_inplace(a, 0, axis=None)
    for unsupported in ((2, 1), memoryview(a), "21", {2, 1}):
        with pytest.raises(TypeError):
            ts.sort(unsupported)
    for code in ("u", "w"):
        if code in array.typecodes:
            for values in ("ba", ""):
                with pytest.raises(TypeError):
                    ts.sort(array.array(code, values))


def test_index_threads():
    class Index:
        def __index__(self):
            return 2

    assert ts.sort(array.array("i", [2, 1]), threads=Index()).tolist() == [1, 2]


def test_numpy_free_import():
    # Fail even an attempted NumPy import, in an interpreter with a fresh cache.
    script = """
import sys
class BlockNumpy:
    def find_spec(self, fullname, *args):
        if fullname.split('.')[0] == 'numpy':
            raise AssertionError('NumPy import attempted')
sys.meta_path.insert(0, BlockNumpy())
import tessera_order as ts
from array import array
for a in ([3, 1, 2], array('i', [3, 1, 2])):
    for key in (None, lambda x: x):
        assert list(ts.sort(a, key=key)) == [1, 2, 3]
        assert ts.argsort(a, key=key) == [1, 2, 0]
        assert list(ts.partition(a, 1, key=key)) == [1, 2, 3]
        assert ts.argpartition(a, 1, key=key) == [1, 2, 0]
        work = a[:]
        assert ts.sort_inplace(work, key=key) is None
        assert list(work) == [1, 2, 3]
        work = a[:]
        assert ts.partition_inplace(work, 1, key=key) is None
        assert list(work) == [1, 2, 3]
assert 'numpy' not in sys.modules
"""
    env = os.environ.copy()
    spec = importlib.util.find_spec("tessera_order")
    env["PYTHONPATH"] = os.path.dirname(os.path.dirname(spec.origin))
    subprocess.run([sys.executable, "-c", script], env=env, check=True, timeout=30)


@pytest.mark.parametrize(
    "typecode,values,key",
    [
        ("i", [3, -1, -3, 2, 0, -1], abs),
        ("d", [3.5, -1.5, -3.5, 2.5, 0.0], abs),
        ("u", "cabac", ord),
        ("w", "cabac", ord),
    ],
)
@pytest.mark.parametrize("descending", [False, True])
def test_key_operations(typecode, values, key, descending):
    if typecode not in array.typecodes:
        pytest.skip("typecode unavailable on this Python")
    a = array.array(typecode, values)
    order = sorted(range(len(a)), key=lambda i: key(a[i]), reverse=descending)
    expected = array.array(typecode, (a[i] for i in order))
    before = a.tobytes()
    ranks = [0, 2, -1]

    def run(operation, *args):
        calls = []
        result = operation(
            *args,
            key=lambda value: calls.append(value) or key(value),
            descending=descending,
        )
        assert calls == list(a)
        return result

    result = run(ts.sort, a)
    assert result.typecode == a.typecode
    assert result == expected
    assert run(ts.argsort, a) == order
    assert_array_partition(
        run(ts.partition, a, ranks), expected, ranks, key, descending
    )
    assert_index_partition(
        run(ts.argpartition, a, ranks), order, ranks, lambda i: key(a[i]), descending
    )
    assert a.tobytes() == before
    work = a[:]
    assert run(ts.sort_inplace, work) is None
    assert work == expected
    work = a[:]
    assert run(ts.partition_inplace, work, ranks) is None
    assert_array_partition(work, expected, ranks, key, descending)


@pytest.mark.parametrize("mutation", ["append", "pop", "replace"])
def test_key_mutation(mutation):
    a = array.array("i", [3, 1, 2])
    edited = []

    def key(x):
        if not edited:
            if mutation == "append":
                a.append(4)
            elif mutation == "pop":
                a.pop()
            else:
                a[1] = 9
            edited.extend(a)
        return x

    with pytest.raises(ValueError, match="array modified during sort"):
        ts.sort_inplace(a, key=key)
    assert list(a) == edited


def test_key_validation():
    for length in (0, 1):
        a = array.array("i", range(length))
        calls = []
        ts.sort(a, key=lambda x: calls.append(x) or x)
        assert calls == list(a)
    a = array.array("i", [3, 1, 2])
    before = a.tobytes()
    for error, key in ((TypeError, lambda x: "bad"), (OverflowError, lambda x: 2**200)):
        with pytest.raises(error):
            ts.sort_inplace(a, key=key)
    calls = []

    def broken(x):
        calls.append(x)
        if len(calls) == 2:
            raise RuntimeError("key failed")
        return x

    with pytest.raises(RuntimeError, match="key failed"):
        ts.sort_inplace(a, key=broken)
    assert a.tobytes() == before
    for axis in (1, -2):
        with pytest.raises(ValueError):
            ts.sort(a, axis=axis, key=lambda _: pytest.fail("key before validation"))
    with pytest.raises(ValueError):
        ts.partition(a, len(a), key=lambda _: pytest.fail("key before validation"))


def test_copy_validation_precedes_allocation():
    class CopyTrap(array.array):
        def __copy__(self):
            pytest.fail("copy before validation")

    for kwargs in ({"axis": 1}, {}):
        with pytest.raises((TypeError, ValueError)):
            ts.sort(CopyTrap("u", "abc"), **kwargs)
    with pytest.raises(ValueError):
        ts.partition(CopyTrap("i", [3, 1, 2]), 3)


@pytest.mark.parametrize("threads", [1, 2])
def test_large_key_arrays(threads):
    a = array.array("i", ((i * 1777) % 100003 for i in range(20_003)))
    order = sorted(range(len(a)), key=lambda i: -a[i])
    assert ts.argsort(a, key=lambda x: -x, threads=threads) == order
    assert list(ts.sort(a, key=lambda x: -x, threads=threads)) == [a[i] for i in order]
    b = a[:]
    assert ts.sort_inplace(b, key=lambda x: -x, threads=threads) is None
    assert list(b) == [a[i] for i in order]


def test_key_element_mutation_before_error():
    a = array.array("i", [3, 1, 2])

    def key(x):
        a[1] = 9
        raise RuntimeError("callback failed after edit")

    with pytest.raises(ValueError, match="array modified during sort"):
        ts.sort_inplace(a, key=key)
    assert list(a) == [3, 9, 2]


@pytest.mark.parametrize("key", [None, lambda x: x])
def test_subclass_operations_use_stored_values(key):
    class Misleading(array.array):
        def __copy__(self):
            return array.array("i", [9, 8, 7])

        def __getitem__(self, index):
            return -super().__getitem__(index)

        def __len__(self):
            return 0

    a = Misleading("i", [3, 1, 2])
    result = ts.sort(a, key=key)
    assert array.array.tolist(result) == [1, 2, 3]
    assert result.typecode == "i"
    assert ts.argsort(a, key=key) == [1, 2, 0]
    assert array.array.tolist(a) == [3, 1, 2]
    assert ts.sort_inplace(a, key=key) is None
    assert array.array.tolist(a) == [1, 2, 3]


@pytest.mark.skipif(sys.version_info < (3, 12), reason="PEP 688 requires Python 3.12+")
@pytest.mark.parametrize("key", [None, lambda x: x])
def test_subclass_buffer_override_does_not_replace_storage(key):
    other = array.array("i", [10, 20, 30])

    class ExportOther(array.array):
        def __buffer__(self, flags):
            return memoryview(other)

    a = ExportOther("i", [3, 1, 2])
    assert array.array.tolist(ts.sort(a, key=key)) == [1, 2, 3]
    assert ts.argsort(a, key=key) == [1, 2, 0]
    assert array.array.tolist(a) == [3, 1, 2]
    assert ts.sort_inplace(a, key=key) is None
    assert array.array.tolist(a) == [1, 2, 3]
    assert list(other) == [10, 20, 30]


@pytest.mark.parametrize(
    "typecode,bits", [("f", "7f800001"), ("d", "7ff0000000000001")]
)
def test_key_permutation_preserves_signaling_nan_bits(typecode, bits):
    # Python float conversion can quiet float32 signaling NaNs. Move stored bytes.
    nan_bytes = bytes.fromhex(bits)
    if sys.byteorder == "little":
        nan_bytes = nan_bytes[::-1]
    a = array.array(typecode)
    finite_bytes = struct.pack("=" + typecode, 1.0)
    a.frombytes(nan_bytes + finite_bytes)
    expected = finite_bytes + nan_bytes
    assert ts.sort(a, key=lambda value: value).tobytes() == expected
    assert a.tobytes() == nan_bytes + finite_bytes
    assert ts.sort_inplace(a, key=lambda value: value) is None
    assert a.tobytes() == expected
