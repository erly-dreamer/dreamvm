# Classic accept zero gate: current-runtime comparison

Select the table-local installed-accept count. When it is zero, the ordinary
PortTable skips the two classic-socket scans; populated accepts, pending message
and delivery FIFO checks retain their original behavior. Installation,
detachment, restoration, close and shutdown account for the same operations.
The private comparator is removed; current replay uses only
`classic-accept-poll-bench`.

The ordinary source passed 125 Port tests, one doctest, both scheduler wiring
tests and the affected lints. Its normal release executable passed all fourteen
full-work replays and 29 original normal-exit checks; all 430 normalized
artifacts match the measured candidate after removing only its decision flag.
This canonical executable is 57,906,664 bytes. The feature-peer ELF sizes below
describe the measured builds, rather than this later executable. These replays
add semantic qualification, with no new comparative timing.

Measured source: `ece32def1be2a1e67d18e5d6f731325bdb97baf2`. The immutable external
packet is `/home/dhedlund/dream-slot-3-disk/perf/port-classic-accept-zero-gate-current-runtime-2026-10-15`.
It retains source/config/dependency/environment/tool/input hashes, actual Cargo
artifacts and profiles, frozen ELFs, quiet evidence, raw records and semantic
receipts. Both peers have matching normalized 430-artifact graphs; only the
private Port gate feature differs. Owning libraries are normal release
(test=false, opt3, debug0, assertions/overflow checks off), without observers.
The harness-free bench artifact truthfully has Cargo profile test=true.

Fourteen fixed rows use seven AA pairs and seven alternating AB/BA pairs after
a warm pair, pinned to CPUs2–5 on a quiet host. All 420 records validate exact
work and lifecycle receipts: 840 active instructions/cycles counters and 420
perf task-clock counters are 100% scheduled; 840 inactive hybrid counters are
excluded. The 28 reduced smokes observe 58 original normal exits; full records
observe 870. CPU below is the wait4 descendant user+system total, and RSS is
whole-command max RSS. Perf counters include the Python wrapper and descendants.

All deltas are percentages of median B relative to median A. AA columns compare
the baseline with itself; they establish noise rather than another policy.

| Row | CPU ms A→B | CPU Δ% | Cycles Δ% | Instructions Δ% | AA CPU/C/I Δ% |
|---|---:|---:|---:|---:|---:|
| idle-s0-owners1 | 22.272→23.012 | +3.323 | +1.200 | -0.032 | +1.088/+0.350/-0.002 |
| idle-s1-owners1 | 23.030→23.437 | +1.767 | +1.557 | -0.212 | +1.380/+0.368/+0.013 |
| idle-s64-owners1 | 46.529→45.987 | -1.165 | -1.467 | -4.310 | +1.042/-1.336/-0.024 |
| idle-s4096-owners1 | 2389.448→2144.502 | -10.251 | -12.200 | -8.528 | -3.155/-0.806/+0.056 |
| idle-s0-owners4 | 40.065→40.248 | +0.457 | -0.099 | -0.008 | +0.744/-0.152/+0.003 |
| idle-s1-owners4 | 40.988→41.327 | +0.827 | +0.603 | -0.100 | -0.325/-0.731/+0.028 |
| idle-s64-owners4 | 70.508→70.216 | -0.414 | -0.799 | -1.143 | +0.329/-0.147/-0.120 |
| idle-s4096-owners4 | 1786.938→1748.068 | -2.175 | -3.226 | -2.811 | -0.046/-0.636/+0.183 |
| pending-s64-owners1 | 50.506→50.944 | +0.867 | +0.528 | -0.024 | -0.485/-0.185/+0.036 |
| pending-s64-owners4 | 73.594→71.892 | -2.313 | -0.832 | -0.127 | -0.087/-0.287/+0.066 |
| ready-s64-owners1 | 47.607→47.409 | -0.416 | +0.114 | -0.574 | +0.200/-0.003/-0.032 |
| canceled-s64-owners1 | 23.270→23.901 | +2.712 | -0.253 | -0.381 | -1.618/-0.158/-0.063 |
| refused-s64-owners1 | 27.799→26.793 | -3.619 | -0.642 | -0.701 | +0.199/+0.467/-0.134 |
| compute-s64-owners1 | 34.000→34.029 | +0.085 | -0.724 | -0.088 | +1.667/+0.532/-0.028 |

Both 4096-descriptor idle targets have disjoint CPU/cycles/instructions ranges
and all seven pairs favorable. Every other CPU/cycles range overlaps. Retain
zero1 CPU +3.323% (5/7 adverse), one1 +1.767% (4/7) and canceled +2.712% (4/7)
as uncertain control costs; they do not establish a stable regression or gain.
For the two idle4096 targets, CPU ranges in milliseconds are:

- idle-s4096-owners1: A 2294.609–2410.915; B 2021.361–2168.324.
- idle-s4096-owners4: A 1765.170–1799.414; B 1730.416–1758.933.

The reported stop interval ends at each original controller's normal exit; it
is a component wall interval, not whole-command elapsed time. Selected adverse
median changes all have overlapping ranges:

| Row | Stop µs A→B | Δ% | Adverse pairs |
|---|---:|---:|---:|
| idle-s1-owners1 | 2508.515→3425.152 | +36.541 | 4/7 |
| refused-s64-owners1 | 191284.859→198237.101 | +3.634 | 6/7 |
| idle-s4096-owners4 | 2645780.551→2679615.032 | +1.279 | 6/7 |

PortTable grows 544→552 bytes (+8 per home). ELF size changes
57,906,712→57,898,016 bytes (−8,696 fixed bytes). Every RSS range overlaps;
median changes range from −556 to +660 KiB, supporting no memory saving claim.

The consumer constructs real canonical descriptors, runs production scheduler
drains, and retains populated Pending, Ready, canceled, refused and compute
controls. Shared-VM homes validate original Port ownership/home and normal
owner-exit cleanup. One Tokio worker shares CPU2 with the primary home. Commands
include construction, I/O readiness, barriers, full validation and teardown;
these results do not isolate scan cost or establish application throughput,
scheduler scaling or whole-command wall speedup. New file-tracer pending/close
work remains before the gate and is not suppressed by a zero accept count.
The measured idle benefit pays for the small derived scalar and accounting;
positive-path CPU/cycle uncertainty and stop costs remain explicit.
