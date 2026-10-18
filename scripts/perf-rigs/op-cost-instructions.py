#!/usr/bin/env python3
"""Instructions per iteration of each op_cost_probe loop.

usage: op-cost-instructions.py DREAMVM_BINARY [kind ...]

Each kind runs at N=1000 (startup control) and at a larger N chosen so the
difference is at least 1.5G user instructions; the per-iteration cost is the
difference divided by the extra iterations. Counts are `instructions:u`, so the
result does not depend on host load. Compile the probe first:
    erlc -o OUTDIR scripts/perf-rigs/op_cost_probe.erl
and run from OUTDIR (or pass -pa through DREAM_PROBE_DIR).
"""
import os
import subprocess
import sys

KINDS = [
    ("add", 2_000_000), ("element", 2_000_000), ("setelement", 200_000),
    ("tuple", 200_000), ("cons", 200_000), ("fun_", 100_000),
    ("remote", 100_000), ("is_key_int", 50_000), ("get_atom", 50_000),
    ("map_put", 20_000), ("length", 50_000), ("reverse8", 20_000),
    ("member8", 50_000), ("binpart", 50_000), ("atom_to_list", 50_000),
    ("ets_lookup", 20_000), ("phash2", 20_000), ("spawn_proc", 500),
    ("send_self", 5_000),
]


def instructions(binary, kind, n):
    probe_dir = os.environ.get("DREAM_PROBE_DIR", ".")
    cmd = ["perf", "stat", "-e", "instructions:u", "-x,", binary, "erl", "-noshell",
           "-pa", probe_dir, "-eval", f"op_cost_probe:run({kind},{n}), halt()."]
    out = subprocess.run(cmd, capture_output=True, text=True)
    for line in out.stderr.splitlines():
        if "instructions" in line:
            return int(line.split(",")[0])
    raise SystemExit(f"no instruction count for {kind}: {out.stderr}")


def main():
    binary = sys.argv[1]
    wanted = set(sys.argv[2:])
    base = min(instructions(binary, "add", 1000) for _ in range(3))
    for kind, n in KINDS:
        if wanted and kind not in wanted:
            continue
        while True:
            delta = instructions(binary, kind, n) - base
            if delta > 1.5e9 or n > 300_000_000:
                break
            n *= 4 if delta < 3e8 else 2
        print(f"{kind:12s} {delta / n:12.0f} instr/iter (N={n})", flush=True)


if __name__ == "__main__":
    main()
