# SPDX-License-Identifier: BSD-2-Clause

"""Complete Python calls; pyperf owns workers, calibration, metadata and results."""

import random
from time import perf_counter

import pyperf
import tessera_order as ts

CASES = ("list-sort", "list-key", "list-inplace", "numpy-sort", "numpy-inplace",
         "numpy-argsort", "numpy-strided", "numpy-key")


def worker_args(cmd, args):
    cmd.extend(("--case", args.case, "--provider", args.provider, "--length", str(args.length)))


runner = pyperf.Runner(add_cmdline_args=worker_args)
runner.argparser.add_argument("--case", choices=CASES, default="numpy-sort")
runner.argparser.add_argument("--provider", choices=("tessera", "reference", "control"), default="tessera")
runner.argparser.add_argument("--length", type=int, default=65536)
args = runner.parse_args()
if args.length < 1:
    runner.argparser.error("--length must be positive")

# A fresh RNG and immutable source make every provider/worker see identical data.
rng = random.Random(1)
values = [rng.randrange(256) for _ in range(args.length * (2 if args.case == "numpy-strided" else 1))]
reference = args.provider == "reference"
runner.metadata.update(tessera_version=ts.__version__, core_version=ts.__core_version__,
                       tessera_extension=ts._core.__file__, case=args.case, length=args.length)

if args.case.startswith("list"):
    source = values
    snapshot = source.copy()
    key = (lambda value: value % 8) if args.case == "list-key" else None
    expected = sorted(source, key=key)
    if args.case == "list-inplace":
        # Both providers include identical input restoration in this complete call.
        def operation():
            result = source.copy()
            if reference:
                returned = result.sort()
            else:
                returned = ts.sort_inplace(result)
            return returned, result
        expected = (None, expected)
    else:
        operation = (lambda: sorted(source, key=key)) if reference else (lambda: ts.sort(source, key=key))
    def validate(result):
        assert result == expected
        assert source == snapshot
else:
    import numpy as np

    runner.metadata["numpy_version"] = np.__version__
    source = np.array(values, dtype="i8")
    if args.case == "numpy-strided":
        source = source[::-2]
    key = None
    if args.case == "numpy-key":
        records = np.empty(source.size, dtype=[("key", "i8"), ("index", "i8")])
        records["key"], records["index"] = source, np.arange(source.size)
        source = records
        key = lambda record: int(record["key"])
    assert source.size == args.length
    indices = np.argsort(source["key"] if key else source, kind="stable")
    expected_dtype = np.dtype(np.intp) if args.case == "numpy-argsort" else source.dtype
    expected = indices.astype(np.intp, copy=False) if args.case == "numpy-argsort" else source[indices]
    assert expected.shape == source.shape
    assert expected.dtype == expected_dtype
    if args.case == "numpy-inplace":
        def operation():
            result = source.copy()
            if reference:
                returned = result.sort(kind="stable")
            else:
                returned = ts.sort_inplace(result)
            return returned, result
    elif args.case == "numpy-argsort":
        operation = (lambda: np.argsort(source, kind="stable")) if reference else (lambda: ts.argsort(source))
    elif key:
        operation = (lambda: np.take(source, np.argsort(source["key"], kind="stable"))) if reference else (lambda: ts.sort(source, key=key))
    else:
        operation = (lambda: np.sort(source, kind="stable")) if reference else (lambda: ts.sort(source))
    source.flags.writeable = False
    def validate(result):
        if args.case == "numpy-inplace":
            returned, result = result
            assert returned is None
        assert isinstance(result, np.ndarray)
        assert result.shape == expected.shape
        assert result.dtype == expected_dtype
        assert result.tobytes() == expected.tobytes()


def measure(loops):
    # pyperf owns calibration and statistics; only complete calls enter the timer.
    elapsed = 0.0
    for _ in range(loops):
        start = perf_counter()
        result = operation()
        elapsed += perf_counter() - start
        validate(result)
        del result
    return elapsed

# Identical names let pyperf compare providers and the repeated Tessera control.
runner.bench_time_func(f"{args.case}/{args.length}", measure)
