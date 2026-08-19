#!/usr/bin/env python3
"""Median-per-cell reduction of the E6 three-arm sweep."""
import sys, statistics, collections

path = sys.argv[1] if len(sys.argv) > 1 else "/home/devuser/dream-slot-2-disk/e6/samples.tsv"
rows = collections.defaultdict(list)
loads = []
stamps = []
with open(path) as fh:
    cols = fh.readline().rstrip("\n").split("\t")
    for line in fh:
        f = line.rstrip("\n").split("\t")
        rec = dict(zip(cols, f))
        r, w, arm = rec["round"], rec["workload"], rec["arm"]
        ins, cyc, task, la = rec["instructions"], rec["cycles"], rec["task_clock_ms"], rec["loadavg1"]
        stamps.append((rec.get("start_iso", ""), rec.get("end_iso", "")))
        if "NA" in (ins, cyc, task):
            print(f"NA sample: {line.strip()}", file=sys.stderr); continue
        rows[(w, arm)].append((float(ins), float(cyc), float(task)))
        loads.append(float(la))

def med(w, arm, i):
    v = [s[i] for s in rows.get((w, arm), [])]
    return statistics.median(v) if v else float("nan")

arms = ["jit", "deny", "nojit"]
works = ["fib", "mutual", "tailchain", "ring", "gen_server", "callext", "callext_bif"]
works = [w for w in works if (w, "jit") in rows]

boot = {a: (med("boot", a, 0), med("boot", a, 1), med("boot", a, 2)) for a in arms}
print("boot baselines (median, subtracted from every row):")
for a in arms:
    print(f"  {a:6s} {boot[a][0]/1e9:8.3f} B ins  {boot[a][1]/1e9:8.3f} B cyc  {boot[a][2]:9.1f} ms task")
print()
print(f"samples per cell: { {k: len(v) for k, v in sorted(rows.items())} }")
print(f"loadavg1 over the sweep: min {min(loads):.1f} median {statistics.median(loads):.1f} max {max(loads):.1f}")
if stamps and stamps[0][0]:
    print(f"wall window: {stamps[0][0]} .. {stamps[-1][1]}")
print()

hdr = f"{'workload':<12} {'jit B ins':>11} {'deny B ins':>11} {'nojit B ins':>11} {'deny/jit':>9} {'nojit/jit':>10} {'nojit/deny':>11}"
print(hdr); print("-" * len(hdr))
for w in works:
    n = {a: med(w, a, 0) - boot[a][0] for a in arms}
    print(f"{w:<12} {n['jit']/1e9:11.3f} {n['deny']/1e9:11.3f} {n['nojit']/1e9:11.3f} "
          f"{n['deny']/n['jit']:9.2f} {n['nojit']/n['jit']:10.2f} {n['nojit']/n['deny']:11.3f}")
print()
hdr2 = f"{'workload':<12} {'jit ms':>10} {'deny ms':>10} {'nojit ms':>10} {'deny/jit':>9} {'nojit/jit':>10}   (task-clock, LOAD-CONTAMINATED)"
print(hdr2)
for w in works:
    t = {a: med(w, a, 2) - boot[a][2] for a in arms}
    print(f"{w:<12} {t['jit']:10.1f} {t['deny']:10.1f} {t['nojit']:10.1f} {t['deny']/t['jit']:9.2f} {t['nojit']/t['jit']:10.2f}")
print()
hdr3 = f"{'workload':<12} {'jit B cyc':>11} {'deny B cyc':>11} {'nojit B cyc':>11} {'deny/jit':>9} {'nojit/jit':>10}"
print(hdr3)
for w in works:
    c = {a: med(w, a, 1) - boot[a][1] for a in arms}
    print(f"{w:<12} {c['jit']/1e9:11.3f} {c['deny']/1e9:11.3f} {c['nojit']/1e9:11.3f} {c['deny']/c['jit']:9.2f} {c['nojit']/c['jit']:10.2f}")
print()
print("raw boot rows (not subtracted):")
for a in arms:
    v = rows.get(("boot", a), [])
    print(f"  {a:6s} ins {[f'{s[0]/1e6:.1f}M' for s in v]}  task {[f'{s[2]:.0f}ms' for s in v]}")
