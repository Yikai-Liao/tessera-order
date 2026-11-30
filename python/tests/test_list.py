# SPDX-License-Identifier: BSD-2-Clause

import math
import multiprocessing
import os
import struct
import sys
import threading
from decimal import Decimal
from fractions import Fraction

import pytest
import tessera_order as ts


def assert_list_partition(result, expected, ranks, key=None, descending=False):
    ranks = [ranks] if isinstance(ranks, int) else ranks
    ranks = sorted({rank % len(expected) for rank in ranks})
    assert len(result) == len(expected)
    for rank in ranks:
        assert result[rank] is expected[rank]
    for lo, hi in zip([-1, *ranks], [*ranks, len(expected)]):
        assert sorted(map(id, result[lo + 1 : hi])) == sorted(
            map(id, expected[lo + 1 : hi])
        )
    reordered = sorted(result, key=key, reverse=descending)
    assert all(x is y for x, y in zip(reordered, expected))


def assert_index_partition(indices, order, ranks, index_key, descending=False):
    ranks = [ranks] if isinstance(ranks, int) else ranks
    ranks = sorted({rank % len(order) for rank in ranks})
    assert sorted(indices) == list(range(len(order)))
    for rank in ranks:
        assert indices[rank] == order[rank]
    for lo, hi in zip([-1, *ranks], [*ranks, len(order)]):
        assert sorted(indices[lo + 1 : hi]) == sorted(order[lo + 1 : hi])
    # Stable sort by actual ordering key must preserve equal-key source order in every region.
    assert sorted(indices, key=index_key, reverse=descending) == order


def check_operations(a, key=None, descending=False, threads=1):
    order = sorted(
        range(len(a)),
        key=lambda i: key(a[i]) if key else a[i],
        reverse=descending,
    )
    expected = [a[i] for i in order]
    ranks = sorted({0, len(a) // 2, len(a) - 1}) if a else []
    opts = dict(key=key, descending=descending, threads=threads)
    before = a.copy()
    result = ts.sort(a, **opts)
    assert len(result) == len(expected)
    assert all(x is y for x, y in zip(result, expected))
    assert ts.argsort(a, **opts) == order
    assert_list_partition(
        ts.partition(a, ranks, **opts), expected, ranks, key, descending
    )
    assert_index_partition(
        ts.argpartition(a, ranks, **opts),
        order,
        ranks,
        lambda i: key(a[i]) if key else a[i],
        descending,
    )
    assert len(a) == len(before)
    assert all(x is y for x, y in zip(a, before))

    work = a.copy()
    assert ts.sort_inplace(work, **opts) is None
    assert len(work) == len(expected)
    assert all(x is y for x, y in zip(work, expected))
    work = a.copy()
    assert ts.partition_inplace(work, ranks, **opts) is None
    assert_list_partition(work, expected, ranks, key, descending)


@pytest.mark.parametrize(
    "values",
    [
        [],
        [7],
        [3, -1, 3, 0, 2],
        [True, False, True],
        [0, 2**63, 1, 2**64 - 1],
        [-1, 2**64, -(2**127), 2**127 - 1],
        [2**127, 0, 2**128 - 1, 2**64],
        [2**128 - 1, 2**127, 0],
    ],
)
def test_numeric_operations(values):
    check_operations(values)


@pytest.mark.parametrize("descending", [False, True])
@pytest.mark.parametrize("threads", [1, 2])
def test_subclasses_and_duplicate_references(descending, threads):
    class Int(int):
        pass

    class Float(float):
        pass

    a, b = Int(2), Int(1)
    check_operations([a, b, a, Int(2), False], descending=descending, threads=threads)
    check_operations(
        [Float(2.0), Float(-1.0), Float(2.0)], descending=descending, threads=threads
    )
    objects = [{"score": 3}, {"score": 1}, {"score": 3}]
    check_operations(
        [*objects, objects[0]],
        key=lambda x: x["score"],
        descending=descending,
        threads=threads,
    )


@pytest.mark.parametrize("descending", [False, True])
@pytest.mark.parametrize("threads", [1, 2])
def test_float_bits(descending, threads):
    bits = [0x7FF0000000000001, 0xFFF8000000000017, 0x7FF8000000000031]
    nans = [struct.unpack("d", struct.pack("Q", b))[0] for b in bits]
    a = [*nans, 3.0, -0.0, 0.0, -math.inf, -2.0, math.inf, -0.0, *nans]
    values = [ts.sort(a, descending=descending, threads=threads)]
    indices = ts.argsort(a, descending=descending, threads=threads)
    values.append([a[i] for i in indices])
    copy = a.copy()
    assert ts.sort_inplace(copy, descending=descending, threads=threads) is None
    values.append(copy)
    expected_order = sorted(
        range(len(a)),
        key=lambda i: (math.isnan(a[i]), -a[i] if descending else a[i]),
    )
    expected = [a[i] for i in expected_order]
    for result in values:
        assert all(x is y for x, y in zip(result, expected))
        assert b"".join(struct.pack("d", x) for x in result) == b"".join(
            struct.pack("d", x) for x in expected
        )
    for kth in (0, -1, [0, 3, -1]):
        indices = ts.argpartition(a, kth, descending=descending, threads=threads)
        part = ts.partition(a, kth, descending=descending, threads=threads)
        inplace = a.copy()
        ts.partition_inplace(inplace, kth, descending=descending, threads=threads)
        float_key = lambda x: (math.isnan(x), -x if descending else x)
        assert_index_partition(
            indices, expected_order, kth, lambda i: float_key(a[i]), False
        )
        for result in (part, inplace):
            assert_list_partition(result, expected, kth, float_key, False)


@pytest.mark.parametrize(
    "values,error",
    [
        ([2**200], OverflowError),
        ([-(2**200)], OverflowError),
        ([-1, 2**127], OverflowError),
        ([2**127, -1], OverflowError),
        ([1, 2.0], TypeError),
        ([1.0, 2], TypeError),
        ([Decimal(1)], TypeError),
        ([Fraction(1)], TypeError),
        (["1"], TypeError),
        ([1j], TypeError),
    ],
)
def test_invalid_keys_leave_input_untouched(values, error):
    for key in (None, lambda x: x):
        a = values.copy()
        with pytest.raises(error):
            ts.sort_inplace(a, key=key)
        assert all(x is y for x, y in zip(a, values))


@pytest.mark.parametrize("length", [0, 1, 7])
def test_exact_key_calls(length):
    a = list(range(length))
    for call in (ts.sort, ts.sort_inplace, ts.argsort):
        calls = []
        call(a.copy(), key=lambda x: calls.append(x) or x)
        assert calls == a
    for call in (ts.partition, ts.partition_inplace, ts.argpartition):
        calls = []
        call(a.copy(), [], key=lambda x: calls.append(x) or x)
        assert calls == a


def test_axis_and_rank_validation_before_callbacks():
    a = [3, 1, 2]

    def key(_):
        pytest.fail("key called before argument validation")

    for axis in (-2, 1):
        with pytest.raises(ValueError):
            ts.sort(a, axis=axis, key=key)
    for kth in (len(a), -len(a) - 1):
        with pytest.raises(ValueError):
            ts.partition(a, kth, key=key)
    with pytest.raises(TypeError):
        ts.sort_inplace(a, axis=None, key=key)
    with pytest.raises(TypeError):
        ts.partition_inplace(a, 0, axis=None, key=key)
    for axis in (-1, 0, None):
        assert ts.sort(a, axis=axis) == [1, 2, 3]
        assert ts.argsort(a, axis=axis) == [1, 2, 0]


@pytest.mark.parametrize(
    "edit,expected",
    [
        (lambda a: a.append(7), [3, 1, 2, 7]),
        (lambda a: a.pop(), [3, 1]),
        (lambda a: a.reverse(), [2, 1, 3]),
        (lambda a: a.__setitem__(0, 99), [99, 1, 2]),
    ],
)
def test_reentrant_mutation_preserved(edit, expected):
    a = [3, 1, 2]
    edited = False

    def key(x):
        nonlocal edited
        if not edited:
            edit(a)
            edited = True
        return x

    with pytest.raises(ValueError, match="list modified during sort"):
        ts.sort_inplace(a, key=key)
    assert a == expected


def test_key_exception_leaves_input_untouched():
    a = [3, 1, 2, 1]

    def broken(x):
        if x == 2:
            raise RuntimeError("key failed")
        return x

    with pytest.raises(RuntimeError, match="key failed"):
        ts.sort_inplace(a, key=broken)
    assert a == [3, 1, 2, 1]


@pytest.mark.parametrize("kth", [0, -1, [0, -1, 2, 2], []])
def test_partition_ranks(kth):
    a = [3, 1, 2, 1]
    order = sorted(range(len(a)), key=a.__getitem__)
    expected = [a[i] for i in order]
    assert_list_partition(ts.partition(a, kth), expected, kth)
    assert_index_partition(ts.argpartition(a, kth), order, kth, a.__getitem__)
    work = a.copy()
    assert ts.partition_inplace(work, kth) is None
    assert_list_partition(work, expected, kth)
    if kth == []:
        assert ts.partition(a, kth) == a
        assert ts.argpartition(a, kth) == list(range(len(a)))
        assert work == a


def test_key_exception_after_mutation_reports_mutation():
    a = [3, 1, 2]

    def broken(_):
        a[0] = 9
        raise RuntimeError("callback failed after edit")

    with pytest.raises(ValueError, match="list modified during sort"):
        ts.sort_inplace(a, key=broken)
    assert a == [9, 1, 2]


@pytest.mark.parametrize("threads", [1, 2])
def test_large_lists(threads):
    a = [(i * 1777) % 100003 for i in range(20_003)]
    expected = sorted(a)
    assert ts.sort(a, threads=threads) == expected
    assert [a[i] for i in ts.argsort(a, threads=threads)] == expected
    objects = [(x, i) for i, x in enumerate(a)]
    result = ts.sort(objects, key=lambda x: x[0], descending=True, threads=threads)
    assert result == sorted(objects, key=lambda x: x[0], reverse=True)
    expected_order = sorted(range(len(a)), key=a.__getitem__)
    ranks = [0, 10000, -1]
    assert_list_partition(ts.partition(a, ranks, threads=threads), expected, ranks)
    assert_index_partition(
        ts.argpartition(a, ranks, threads=threads), expected_order, ranks, a.__getitem__
    )
    work = a.copy()
    assert ts.partition_inplace(work, ranks, threads=threads) is None
    assert_list_partition(work, expected, ranks)


@pytest.mark.parametrize(
    "call",
    [
        ts.sort_inplace,
        lambda a, threads: ts.partition_inplace(a, len(a) // 2, threads=threads),
    ],
)
@pytest.mark.parametrize("threads", [1, 2])
def test_no_key_concurrent_replacement(call, threads):
    observed_rejection = False
    for attempt in range(5):
        size = 300_007 * (attempt + 1)
        a = [(i * 1777) % size for i in range(size)]
        replacement = 10**12 + 7 + attempt
        ready = threading.Event()
        start = threading.Lock()
        start.acquire()

        def replace():
            ready.set()
            with start:
                a[0] = replacement

        worker = threading.Thread(target=replace)
        worker.start()
        ready.wait(timeout=5)
        interval = sys.getswitchinterval()
        try:
            # Hold the GIL until the Rust call detaches so the waiting thread
            # replaces an element during the detached ordering window.
            sys.setswitchinterval(60)
            start.release()
            try:
                call(a, threads=threads)
            except ValueError as err:
                assert "list modified during sort" in str(err)
                observed_rejection = True
        finally:
            sys.setswitchinterval(interval)
            worker.join(timeout=10)
        assert not worker.is_alive()
        if observed_rejection:
            assert a[0] is replacement
            break
        # Even if the edit landed strictly before or after the call, it must never be lost.
        assert any(item is replacement for item in a)
    assert observed_rejection


def _sort_after_fork(connection):
    try:
        from array import array

        # Exceed the core's 1 MiB parallel threshold so threads=None actually
        # dispatches work to Rayon rather than taking the serial fallback.
        n = 200_000
        a = array("q", ((i * 1777) % 100_003 for i in range(n)))
        expected = array("q", sorted(a))
        for threads in (2, None, 1):
            assert ts.sort(a, threads=threads) == expected
        connection.send(None)
    except BaseException as error:
        connection.send(repr(error))
    finally:
        connection.close()


@pytest.mark.skipif(os.name != "posix", reason="requires POSIX fork")
def test_parallel_pools_after_fork(monkeypatch):
    from array import array

    monkeypatch.setenv("RAYON_NUM_THREADS", "2")
    n = 200_000
    a = array("q", ((i * 1777) % 100_003 for i in range(n)))
    expected = array("q", sorted(a))
    for threads in (2, None):
        assert ts.sort(a, threads=threads) == expected
    context = multiprocessing.get_context("fork")

    def run_fork_check():
        parent, child = context.Pipe(duplex=False)
        worker = context.Process(target=_sort_after_fork, args=(child,))
        worker.start()
        child.close()
        try:
            assert parent.poll(20), "child sort hung after inheriting Rayon pools"
            assert parent.recv() is None
            worker.join(timeout=5)
            assert worker.exitcode == 0
        finally:
            if worker.is_alive():
                worker.terminate()
                worker.join(timeout=5)
            parent.close()

    run_fork_check()

    # Also fork while another parent thread repeatedly replaces the cached pool,
    # ensuring the child never locks an inherited parent mutex.
    stop = threading.Event()
    active = threading.Event()

    def churn_pools():
        small = [3, 1, 2, 0]
        width = 2
        while not stop.is_set():
            ts.sort(small, threads=width)
            active.set()
            width = 3 if width == 2 else 2

    churner = threading.Thread(target=churn_pools)
    churner.start()
    try:
        assert active.wait(timeout=5)
        for _ in range(3):
            run_fork_check()
    finally:
        stop.set()
        churner.join(timeout=10)
    assert not churner.is_alive()
