#!/usr/bin/env python3
"""Differential check: walk-spike --numstat output vs `git log --numstat` oracle.

Usage: compare_numstat.py <spike-output-file> <git-log-output-file>

Both inputs are sequences of:
    commit <hex>
    <added>\t<deleted>\t<path>
Git compresses renames as `pre/{old => new}/post` (or bare `old => new`);
we expand those to "old_path => new_path" to match the spike's format.
"""
import re
import sys

BRACE_RE = re.compile(r"^(.*)\{(.*) => (.*)\}(.*)$")


def normalize_path(path: str) -> str:
    m = BRACE_RE.match(path)
    if m:
        pre, old, new, post = m.groups()
        src = f"{pre}{old}{post}".replace("//", "/")
        dst = f"{pre}{new}{post}".replace("//", "/")
        return f"{src} => {dst}"
    return path  # covers both plain paths and uncompressed "old => new"


def parse(fname: str) -> dict[str, set[tuple[str, str, str]]]:
    commits: dict[str, set] = {}
    cur = None
    with open(fname) as f:
        for line in f:
            line = line.rstrip("\n")
            if not line:
                continue
            if line.startswith("commit "):
                cur = line.split()[1]
                commits[cur] = set()
            elif cur is not None:
                parts = line.split("\t", 2)
                if len(parts) == 3:
                    a, d, path = parts
                    commits[cur].add((a, d, normalize_path(path)))
    return commits


def main() -> int:
    spike = parse(sys.argv[1])
    oracle = parse(sys.argv[2])
    shared = set(spike) & set(oracle)
    only_spike = set(spike) - set(oracle)
    only_oracle = set(oracle) - set(spike)
    mismatched = 0
    shown = 0
    for c in sorted(shared):
        if spike[c] != oracle[c]:
            mismatched += 1
            if shown < 10:
                shown += 1
                print(f"MISMATCH {c}")
                for rec in sorted(oracle[c] - spike[c]):
                    print(f"  oracle only: {rec}")
                for rec in sorted(spike[c] - oracle[c]):
                    print(f"  spike only:  {rec}")
    print("---")
    print(f"commits compared:   {len(shared)}")
    print(f"matching exactly:   {len(shared) - mismatched}")
    print(f"mismatched:         {mismatched}")
    print(f"only in spike:      {len(only_spike)}")
    print(f"only in oracle:     {len(only_oracle)}")
    if only_spike and len(only_spike) <= 5:
        print(f"  spike-only commits: {sorted(only_spike)}")
    if only_oracle and len(only_oracle) <= 5:
        print(f"  oracle-only commits: {sorted(only_oracle)}")
    return 1 if (mismatched or only_spike or only_oracle) else 0


if __name__ == "__main__":
    sys.exit(main())
