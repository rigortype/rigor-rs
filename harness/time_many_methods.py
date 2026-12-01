#!/usr/bin/env python3
"""Time the many-small-methods scaling shape of rigor-rs#980.

Each generated method carries the three control-flow shapes the issue names —
an `if`/`else` whose then arm is `raise`, a `begin`/`rescue`, and a `case` —
plus unique unresolved `foo{i}` calls. The issue's 6,000-method file takes
minutes on master; the growth only becomes visible across several sizes.

Usage:
  python3 harness/time_many_methods.py
  python3 harness/time_many_methods.py --sizes 400,800,1600,3200
  python3 harness/time_many_methods.py --leading-raise --timeout 300
"""

from __future__ import annotations

import argparse
import subprocess
import sys
import tempfile
import time
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
DEFAULT_SIZES = [400, 800, 1600, 3200]


def generate(n: int, leading_raise: bool = False) -> str:
    lines: list[str] = []
    if leading_raise:
        lines.append("def raise(*); end")
    for i in range(n):
        lines.append(
            f'''def m{i}
  if rand > 0
    raise "x"
  else
    foo{i}
  end
  begin
    foo{i}_body
  rescue
    foo{i}_rescued
  end
  case foo{i}_subject
  when 1
    foo{i}_case
  else
    foo{i}_else
  end
end
'''
        )
    return "\n".join(lines)


def time_one(rigor: Path, src: str, timeout: float) -> tuple[float, int]:
    with tempfile.TemporaryDirectory() as tmp:
        path = Path(tmp) / "many_methods.rb"
        path.write_text(src)
        t0 = time.perf_counter()
        try:
            proc = subprocess.run(
                [str(rigor), "check", str(path)],
                cwd=tmp,
                stdout=subprocess.DEVNULL,
                stderr=subprocess.DEVNULL,
                timeout=timeout,
            )
        except subprocess.TimeoutExpired:
            return timeout, -1
        return time.perf_counter() - t0, proc.returncode


def main(argv: list[str]) -> int:
    ap = argparse.ArgumentParser(description=__doc__)
    ap.add_argument(
        "--bin",
        default=str(ROOT / "target/release/rigor"),
        help="release rigor binary (default: target/release/rigor)",
    )
    ap.add_argument("--timeout", type=float, default=180.0)
    ap.add_argument(
        "--sizes",
        default=",".join(str(n) for n in DEFAULT_SIZES),
        help="comma-separated method counts",
    )
    ap.add_argument(
        "--leading-raise",
        action="store_true",
        help="prepend `def raise(*); end`, the issue's slower variant",
    )
    args = ap.parse_args(argv[1:])
    rigor = Path(args.bin)
    if not rigor.is_file():
        print(f"missing binary: {rigor} (cargo build --release)", file=sys.stderr)
        return 2
    sizes = [int(part) for part in args.sizes.split(",") if part]
    if len(sizes) < 2:
        print("need at least two sizes", file=sys.stderr)
        return 2

    print("| methods | time | exit | growth vs previous |")
    print("|---:|---:|---:|---:|")
    previous: tuple[int, float] | None = None
    for n in sizes:
        dt, rc = time_one(rigor, generate(n, args.leading_raise), args.timeout)
        tag = "TIMEOUT" if rc == -1 else f"{dt:.2f}"
        growth = "—"
        if previous and previous[1] > 0 and rc != -1 and previous[1] < args.timeout:
            size_ratio = n / previous[0]
            growth = f"×{dt / previous[1]:.2f} for ×{size_ratio:.2f} methods"
        print(f"| {n} | {tag} s | {rc} | {growth} |")
        sys.stdout.flush()
        if rc != -1:
            previous = (n, dt)
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv))
