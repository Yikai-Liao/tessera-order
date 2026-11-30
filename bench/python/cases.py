# SPDX-License-Identifier: BSD-2-Clause

"""Complete Python calls; pyperf owns workers, calibration, metadata and results."""

import random

import pyperf
import tessera_order as ts

CASES = ("list-sort", "list-inplace", "numpy-sort", "numpy-argsort", "numpy-strided", "numpy-key")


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
values = [rng.randrange(256) for _ in range(args.length)]
reference = args.provider == "reference"
runner.metadata.update(tessera_version=ts.__version__, core_version=ts.__core_version__,
                       tessera_extension=ts._core.__file__, case=args.case, length=args.length)

if args.case.startswith("list"):
    source = values
    expected = sorted(source)
    if args.case == "list-inplace":
        # Both providers include identical input restoration in this complete call.
        def operation():
            result = source.copy()
            if reference:
                result.sort()
            else:
                ts.sort_inplace(result)
            return result
    else:
        operation = (lambda: sorted(source)) if reference else (lambda: ts.sort(source))
    assert operation() == expected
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
    indices = np.argsort(source["key"] if key else source, kind="stable")
    expected = indices if args.case == "numpy-argsort" else source[indices]
    if args.case == "numpy-argsort":
        operation = (lambda: np.argsort(source, kind="stable")) if reference else (lambda: ts.argsort(source))
    elif key:
        operation = (lambda: np.take(source, np.argsort(source["key"], kind="stable"))) if reference else (lambda: ts.sort(source, key=key))
    else:
        operation = (lambda: np.sort(source, kind="stable")) if reference else (lambda: ts.sort(source))
    assert operation().tobytes() == expected.tobytes()
    source.flags.writeable = False

# Identical names let pyperf compare providers and the repeated Tessera control.
runner.bench_func(f"{args.case}/{args.length}", operation)
