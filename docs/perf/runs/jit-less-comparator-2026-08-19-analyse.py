#!/usr/bin/env python3
"""Median-per-cell reduction for the JIT-less subsystem, daemon and application sweeps.

Usage: analyse.py subsys|daemon|app <samples.tsv>

Every table is boot- or control-subtracted per arm, medians across rounds.
`instructions` carries the verdict; task-clock and cycles are colour and are
contaminated whenever the sweep ran on a loaded host.
"""
import sys, csv, statistics, collections

KIND = sys.argv[1]
PATH = sys.argv[2]

samples = collections.defaultdict(list)
loads, stamps = [], []
checks = collections.Counter()
with open(PATH) as fh:
    for rec in csv.DictReader(fh, delimiter="\t"):
        key = (rec["row"], rec["arm"])
        if "check" in rec:
            checks[(rec["row"], rec["arm"], rec["check"])] += 1
        if "NA" in (rec["instructions"], rec["cycles"], rec["task_clock_ms"]):
            print(f"NA sample: {rec}", file=sys.stderr)
            continue
        samples[key].append((float(rec["instructions"]), float(rec["cycles"]),
                             float(rec["task_clock_ms"])))
        loads.append(float(rec["loadavg1"]))
        stamps.append((rec["start_iso"], rec["end_iso"]))

def med(row, arm, idx):
    vals = [s[idx] for s in samples.get((row, arm), [])]
    return statistics.median(vals) if vals else float("nan")

def spread(row, arm, idx=0):
    vals = [s[idx] for s in samples.get((row, arm), [])]
    if len(vals) < 2 or min(vals) == 0:
        return float("nan")
    return 100.0 * (max(vals) - min(vals)) / min(vals)

if KIND == "subsys":
    ARMS = (sys.argv[3].split(",") if len(sys.argv) > 3 else ["jit", "deny", "nojit", "otp"])
    ROWS = ["socket_recv_binary", "socket_recv_list", "tls_record", "binary_parse",
            "zlib_codec", "etf_roundtrip", "timer_churn", "counters_add_s1", "counters_add_s4"]
    base = lambda row, arm: ("boot_s4" if row.endswith("s4") else "boot_s1", arm)
elif KIND == "daemon":
    ARMS = (sys.argv[3].split(",") if len(sys.argv) > 3 else ["jit", "deny", "nojit", "otp"])
    ROWS = [f"{w}_s{s}" for s in (1, 2, 4) for w in ("pingpong", "fib", "mixed")]
    base = lambda row, arm: (f"boot_s{row.rsplit('_s', 1)[1]}", arm)
else:
    ARMS = ["jit", "deny", "nojit", "oracle"]
    ROWS = ["eex200", "plug", "mixrebuild"]
    base = lambda row, arm: ({"eex200": "eex0", "plug": "plug0",
                              "mixrebuild": "mixnoop"}[row], arm)

if KIND == "daemon":  # the daemon census keys rows by (row, schedulers)
    merged = collections.defaultdict(list)
    with open(PATH) as fh:
        for rec in csv.DictReader(fh, delimiter="\t"):
            if "NA" in (rec["instructions"], rec["cycles"], rec["task_clock_ms"]):
                continue
            merged[(f"{rec['row']}_s{rec['schedulers']}", rec["arm"])].append(
                (float(rec["instructions"]), float(rec["cycles"]), float(rec["task_clock_ms"])))
    samples = merged

present = [r for r in ROWS if (r, ARMS[0]) in samples]
print(f"census: {PATH}")
print(f"samples per cell: {sorted({(k[0], k[1]): len(v) for k, v in samples.items()}.items())[:4]} ...")
if loads:
    print(f"loadavg1 over the sweep: min {min(loads):.1f} median {statistics.median(loads):.1f} max {max(loads):.1f}")
if stamps:
    print(f"wall window: {stamps[0][0]} .. {stamps[-1][1]}")
bad = {k: v for k, v in checks.items() if k[2] not in ("ok", "?") and not k[2].startswith("beam_bytes=")}
if checks:
    print(f"correctness checks: {'all ok' if not bad else bad}")
    seen = {k[2] for k in checks if k[2].startswith("beam_bytes=")}
    if seen:
        print(f"plug artifact identity: {sorted(seen)}")
print()

def net_of(row):
    out = {}
    for arm in ARMS:
        b = base(row, arm)
        out[arm] = med(row, arm, 0) - med(*b, 0) if b[0] else med(row, arm, 0)
    return out

REF = ARMS[3] if len(ARMS) > 3 else None
hdr = f"{'row':<20}" + "".join(f"{a + ' B':>11}" for a in ARMS) + f"{'nojit/jit':>11}"
if "deny" in ARMS:
    hdr += f"{'nojit/deny':>12}{'deny/jit':>10}"
print(hdr); print("-" * len(hdr))
for row in present:
    net = net_of(row)
    line = f"{row:<20}" + "".join(f"{net[a]/1e9:11.3f}" for a in ARMS)
    line += f"{net['nojit']/net['jit']:11.2f}"
    if "deny" in ARMS:
        line += f"{net['nojit']/net['deny']:12.3f}{net['deny']/net['jit']:10.3f}"
    print(line)
print()

if KIND == "app":
    print("whole-process medians, NOT control subtracted (the status page's shape):")
    print(f"{'row':<20}" + "".join(f"{a + ' B':>11}" for a in ARMS) + f"{'nojit/jit':>11}")
    for row in ["eex0", "eex200", "plug0", "plug", "mixnoop", "mixrebuild"]:
        if (row, "jit") not in samples:
            continue
        raw = {a: med(row, a, 0) for a in ARMS}
        cells = "".join(f"{'':>11}" if raw[a] != raw[a] else f"{raw[a]/1e9:11.3f}" for a in ARMS)
        print(f"{row:<20}{cells}{raw['nojit']/raw['jit']:11.2f}")
    print()

if REF and REF not in ("jit", "deny", "nojit"):
    print(f"{'row':<20}{'jit/ref':>10}{'nojit/ref':>11}   (ratio against {REF})")
    for row in present:
        net = net_of(row)
        if net[REF] > 0:
            print(f"{row:<20}{net['jit']/net[REF]:10.2f}{net['nojit']/net[REF]:11.2f}")
    print()

print("per-cell instruction spread across rounds (max-min over min, %):")
extra = [f"boot_s{s}" for s in (1, 2, 4)] if KIND != "app" else ["eex0", "plug0", "mixnoop"]
for row in present + [r for r in extra if any((r, a) in samples for a in ARMS)]:
    line = "  " + f"{row:<20}"
    for arm in ARMS:
        if (row, arm) in samples:
            line += f"{arm}={spread(row, arm):.3f}%  "
    print(line)
print()

print("task-clock (ms) and cycles, COLOUR ONLY -- contaminated by host load:")
hdr3 = f"{'row':<20}{'jit ms':>11}{'nojit ms':>11}{'ratio':>8}{'jit B cyc':>12}{'nojit B cyc':>13}{'ratio':>8}"
print(hdr3)
for row in present:
    t, c = {}, {}
    for arm in ("jit", "nojit"):
        b = base(row, arm)
        t[arm] = med(row, arm, 2) - med(*b, 2)
        c[arm] = med(row, arm, 1) - med(*b, 1)
    print(f"{row:<20}{t['jit']:11.1f}{t['nojit']:11.1f}{t['nojit']/t['jit']:8.2f}"
          f"{c['jit']/1e9:12.3f}{c['nojit']/1e9:13.3f}{c['nojit']/c['jit']:8.2f}")
print()
print("raw subtracted baselines (median):")
seen = set()
for row in present:
    for arm in ARMS:
        b = base(row, arm)
        if b in seen or b[0] is None:
            continue
        seen.add(b)
        print(f"  {b[0]:<14} {b[1]:<7} {med(*b, 0)/1e9:9.3f} B ins  {med(*b, 2):9.1f} ms task")
