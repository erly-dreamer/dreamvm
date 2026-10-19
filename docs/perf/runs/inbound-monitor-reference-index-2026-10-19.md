# Inbound monitor reference index, 2026-10-19

The per-peer inbound remote-monitor table now keeps its `Vec` as the payload
and ordering authority and uses a derived `HashMap` from reference to first row
and duplicate count for membership, name binding, and queued terminal lookup.
The map is rebuilt after stable removals; `swap_remove` updates the moved and
removed references. Prepared admissions reserve both containers before
publication. The accepted implementation preserves first-match duplicate
semantics, name-monitor resolution, refusal/retry behavior, and wire fan-out
order.

## Decision and evidence boundary

The fixed-work `exit_fanout` consumer showed large improvements for the 4,096
entry name, unresolved-name, and PID/demonitor workloads. Small populations
also exposed real costs: the singleton and steady 64 × 64 name workload used
more child CPU, and the large rows used more whole-child peak RSS. The large
workload gains are substantial enough for the owning Distribution table, while
the accepted costs remain visible here. This evidence does not establish an
application-wide weighted result, named-VM routing performance, end-to-end OTP
distribution performance, or an allocator-level cause for RSS changes.

A prior component-identity epoch failed on its first `name-empty` functional
run with `NodeIdentityCollision` and is excluded as a whole. The results below
contain all 15 valid blocks from the later component-identity epoch, with no
sample exclusions.

## Matched build and fixture

Both ordinary optimized builds used the same clean DREAM source, Erly checkout,
Cargo lock, and default feature graph. The only arm difference was that B
enabled the then-direct `dreamvm-distribution/indexed-inbound-monitors`
feature; the selected production implementation is that measured B path. The
Cargo lock SHA-256 was
`c05933a06d6243e83f9423b8e7d8d9363a961092c7de663ed23c66edcd17b9e6`. The
frozen A executable was 6,971,232 bytes, SHA-256
`521bc1e5cba2675f363dbfebc7fdf19329991985a12b006d5b525aa1698f2d3b`; frozen B
was 6,993,544 bytes, SHA-256
`bbf66ee4e75d98c2a92c1a42d161d28f1266136533d313748717c3af39c926ad`. Source,
Erly, and lock observations stayed unchanged through both builds and the
functional batch. Rust 1.95.0 built both arms.

The 26 functional legs (13 rows × A/B) all returned status zero, empty stderr,
and the exact expected two-line output, including row counts, terminal frames,
cohort barriers, and digest. The component fixture runs its loopback endpoints
in one host process. Its monitor inbox belongs to a standalone
`nonode@nohost` identity, distinct from the handshake endpoint names. It
exercises the real wire codec, peer send/receive, inbox admission, and
per-peer relationship table, while bypassing production node peer selection
and registered-name lookup. It is not an end-to-end named-VM or OTP
qualification.

The exact matched release commands were:

```sh
cargo build --release --locked -p dreamvm-distribution --bench exit_fanout --message-format=json-render-diagnostics
cargo build --release --locked -p dreamvm-distribution --bench exit_fanout --features dreamvm-distribution/indexed-inbound-monitors --message-format=json-render-diagnostics
```

## Workloads and measurements

Each row is a fixed-work command on one peer pair. The repeated rows reuse the
same pair. `N` is the number of measured A/A or A/B pairs for each phase; the
singleton name and steady 64 × 64 rows each received one additional seven-pair
follow-up, for N=14. Other rows have N=7.

The supervisor pinned the workload to CPU 2 and used CPU 6 for host monitoring.
Each block had two warm records and seven paired repetitions per phase; the
host quiet gate and 250 ms monitor sampling passed. There are 15 blocks, 450
raw records, 30 warm records, 420 measured invocations, 105 A/A pairs, and 105
A/B pairs. No records were excluded. A/A runs the baseline executable on both
legs and measures order/host variation; A/B compares the baseline with the
indexed executable. Within each pair the leg order alternated. For each metric,
the effect is the median of paired `100 × (B/A − 1)` percentages. The 95%
interval uses 10,000 bootstrap resamples with `Random(20261018).choices`, reset
per phase and metric, taking sorted zero-based entries 249 and 9,749.
The two N=14 rows concatenate their initial seven-pair block followed by the
seven-pair follow-up before this paired calculation.

`task-clock` below is direct workload-child CPU from `wait4` in milliseconds.
Cycles and instructions are perf counters for the `taskset`/shim/C-collector/
workload launch chain; they exclude the outer comparator. Peak RSS is the
`wait4` high-water mark for the direct workload child in KiB. It is not an
allocation count or a claim about retained memory. Perf task-clock was also
recorded as a diagnostic but is not included in these decision tables.

For each cell, values are `leg A median → leg B median; paired effect [95%
interval]`. In A/A both legs use the control executable; in A/B leg A uses the
control and leg B uses the indexed executable.

### A/A control phase

| Workload | Task CPU (ms) | Cycles | Instructions | Peak RSS (KiB) |
| --- | --- | --- | --- | --- |
| `name-empty` (empty registered-name cohort; N=7) | 0.8690 → 0.8810; +1.381% [-5.274, +4.190] | 56.593M → 56.763M; -0.049% [-0.742, +0.998] | 89.860M → 89.884M; -0.033% [-0.095, +0.096] | 5644 → 5600; -0.709% [-1.571, +0.357] |
| `name-singleton` (one name-target admission/bind/exit; N=14) | 0.8765 → 0.8660; -3.205% [-6.229, +2.074] | 56.427M → 56.517M; -0.034% [-0.704, +0.652] | 89.890M → 89.930M; +0.038% [-0.008, +0.063] | 5650 → 5662; +0.177% [-1.117, +0.707] |
| `name-64` (64 name-target monitors; N=7) | 1.1470 → 1.1310; -3.051% [-4.820, -0.265] | 57.334M → 57.527M; -0.114% [-0.530, +0.494] | 92.138M → 92.108M; -0.043% [-0.097, +0.150] | 5664 → 5636; -0.070% [-0.774, +1.256] |
| `name-4096` (4,096 name-target monitors; N=7) | 22.4930 → 22.6530; +1.428% [-3.381, +3.748] | 167.204M → 167.930M; +1.022% [-2.700, +1.822] | 593.685M → 593.730M; +0.013% [-0.002, +0.018] | 9220 → 9312; -0.299% [-2.651, +2.137] |
| `noproc-singleton` (one unresolved name monitor / noproc; N=7) | 0.8940 → 0.8780; -2.208% [-3.982, +0.114] | 56.632M → 56.416M; -0.613% [-0.897, -0.073] | 89.922M → 89.892M; -0.066% [-0.172, -0.003] | 5632 → 5628; -0.213% [-2.344, +0.923] |
| `noproc-64` (64 unresolved name monitors / noproc; N=7) | 1.1470 → 1.1570; -0.523% [-1.051, -0.083] | 57.456M → 57.590M; +0.012% [-0.699, +0.526] | 92.222M → 92.173M; -0.050% [-0.081, +0.006] | 5680 → 5660; +0.491% [-1.055, +0.714] |
| `noproc-4096` (4,096 unresolved name monitors / noproc; N=7) | 17.5770 → 17.6070; +0.624% [-0.688, +1.360] | 141.026M → 140.418M; -0.253% [-0.501, +0.617] | 413.287M → 413.273M; +0.003% [-0.004, +0.016] | 9348 → 9196; -0.892% [-2.049, +0.044] |
| `duplicate-noproc-64` (64 duplicate refs / first-row noproc; N=7) | 1.1380 → 1.1230; -1.565% [-6.037, +1.792] | 57.536M → 57.428M; -0.487% [-0.990, +0.260] | 92.054M → 91.967M; -0.091% [-0.101, +0.071] | 5680 → 5636; -0.979% [-1.972, +1.786] |
| `pid-demonitor-singleton` (one PID monitor removed by DEMONITOR_P; N=7) | 0.8650 → 0.8650; +0.000% [-4.391, +4.265] | 56.216M → 56.158M; +0.090% [-1.093, +0.461] | 89.866M → 89.864M; +0.017% [-0.070, +0.102] | 5588 → 5672; +1.861% [+0.000, +4.713] |
| `pid-demonitor-64` (64 PID monitors with DEMONITOR_P; N=7) | 1.1730 → 1.1510; +1.508% [-4.351, +3.581] | 57.419M → 57.684M; +0.009% [-0.173, +0.600] | 92.199M → 92.213M; +0.012% [-0.080, +0.049] | 5580 → 5528; -0.504% [-2.055, +2.079] |
| `pid-demonitor-4096` (4,096 PID monitors with DEMONITOR_P; N=7) | 23.7150 → 23.5460; -0.880% [-2.826, +1.962] | 173.652M → 172.779M; +0.166% [-2.813, +0.763] | 596.762M → 596.746M; +0.009% [-0.013, +0.018] | 9644 → 9576; -0.948% [-1.694, +1.125] |
| `name-steady-64x64` (64 cohorts × 64 name monitors; N=14) | 25.7625 → 25.7450; -0.124% [-0.993, +0.936] | 124.461M → 124.651M; +0.372% [-0.154, +0.952] | 246.861M → 246.891M; -0.003% [-0.030, +0.057] | 5670 → 5694; +0.139% [-0.488, +2.471] |
| `name-steady-256x64` (64 cohorts × 256 name monitors; N=7) | 80.8660 → 80.5130; -0.398% [-1.265, -0.085] | 346.306M → 347.595M; +0.372% [+0.133, +0.881] | 829.249M → 829.141M; -0.024% [-0.031, -0.004] | 6020 → 6028; -0.199% [-2.259, +1.479] |

### A/B comparison phase

| Workload | Task CPU (ms) | Cycles | Instructions | Peak RSS (KiB) |
| --- | --- | --- | --- | --- |
| `name-empty` (empty registered-name cohort; N=7) | 0.8750 → 0.8640; -1.482% [-4.270, -0.115] | 56.532M → 56.485M; +0.013% [-0.502, +0.814] | 89.844M → 89.860M; +0.010% [-0.082, +0.180] | 5624 → 5680; +1.059% [-0.213, +2.149] |
| `name-singleton` (one name-target admission/bind/exit; N=14) | 0.8760 → 0.8915; +2.092% [+0.113, +4.879] | 56.438M → 56.613M; +0.251% [-0.364, +1.106] | 89.928M → 89.886M; -0.022% [-0.105, +0.058] | 5644 → 5682; +0.739% [-0.420, +2.406] |
| `name-64` (64 name-target monitors; N=7) | 1.1440 → 1.1760; +2.553% [-2.764, +4.039] | 57.435M → 57.545M; +0.344% [-0.034, +0.526] | 92.074M → 92.201M; +0.176% [+0.063, +0.187] | 5576 → 5592; +0.287% [-1.757, +2.201] |
| `name-4096` (4,096 name-target monitors; N=7) | 22.4170 → 12.4660; -44.227% [-44.600, -44.052] | 167.480M → 113.795M; -31.990% [-32.467, -31.904] | 593.683M → 238.547M; -59.819% [-59.830, -59.817] | 9204 → 9772; +6.231% [+4.090, +6.769] |
| `noproc-singleton` (one unresolved name monitor / noproc; N=7) | 0.8660 → 0.8760; +3.424% [-1.134, +4.745] | 56.341M → 56.244M; -0.075% [-0.234, +0.170] | 89.974M → 89.915M; -0.060% [-0.119, +0.035] | 5636 → 5600; +0.070% [-1.197, +1.675] |
| `noproc-64` (64 unresolved name monitors / noproc; N=7) | 1.1560 → 1.1730; +0.609% [-1.023, +4.218] | 57.373M → 57.563M; +0.379% [+0.144, +0.460] | 92.168M → 92.455M; +0.297% [+0.181, +0.365] | 5604 → 5668; +0.852% [-1.000, +1.723] |
| `noproc-4096` (4,096 unresolved name monitors / noproc; N=7) | 17.5170 → 12.9430; -25.987% [-27.695, -25.438] | 139.900M → 116.114M; -17.121% [-17.358, -16.997] | 413.313M → 246.810M; -40.285% [-40.296, -40.272] | 9220 → 9752; +5.404% [+4.069, +6.977] |
| `duplicate-noproc-64` (64 duplicate refs / first-row noproc; N=7) | 1.1410 → 1.1680; +1.580% [-4.305, +2.907] | 57.486M → 57.432M; -0.262% [-1.014, -0.015] | 92.081M → 92.165M; +0.070% [-0.059, +0.144] | 5640 → 5680; +0.865% [-1.553, +3.476] |
| `pid-demonitor-singleton` (one PID monitor removed by DEMONITOR_P; N=7) | 0.8880 → 0.9040; +1.802% [-3.636, +5.046] | 56.432M → 56.640M; +0.448% [+0.251, +0.531] | 89.884M → 89.878M; +0.042% [-0.015, +0.098] | 5636 → 5580; -0.436% [-1.830, +0.712] |
| `pid-demonitor-64` (64 PID monitors with DEMONITOR_P; N=7) | 1.1650 → 1.1750; +1.021% [-0.087, +1.106] | 57.439M → 57.481M; +0.067% [-0.189, +0.209] | 92.242M → 92.363M; +0.117% [+0.062, +0.241] | 5640 → 5676; -0.070% [-1.071, +2.128] |
| `pid-demonitor-4096` (4,096 PID monitors with DEMONITOR_P; N=7) | 23.2100 → 13.1480; -43.882% [-44.069, -42.211] | 171.078M → 117.061M; -31.911% [-32.510, -31.356] | 596.721M → 244.745M; -58.985% [-59.000, -58.975] | 9640 → 10300; +7.427% [+6.545, +10.610] |
| `name-steady-64x64` (64 cohorts × 64 name monitors; N=14) | 25.7225 → 25.9900; +0.983% [+0.720, +1.187] | 124.430M → 125.832M; +1.179% [+0.892, +1.465] | 246.908M → 251.104M; +1.711% [+1.680, +1.725] | 5668 → 5696; -0.322% [-1.901, +2.952] |
| `name-steady-256x64` (64 cohorts × 256 name monitors; N=7) | 81.6310 → 79.7240; -1.736% [-2.455, -0.954] | 347.303M → 342.535M; -1.415% [-1.795, -1.336] | 829.241M → 778.829M; -6.081% [-6.096, -6.054] | 6040 → 6076; +0.594% [-2.063, +0.861] |

The 4,096-entry A/B rows cut child CPU by 44.227% for name binding/exit,
25.987% for unresolved-name terminal handling, and 43.882% for PID monitor
admission/demonitor/exit. The 64 cohorts of 256 repeated name monitors cut
child CPU by 1.736%. At the same time, the 4,096-entry rows raised direct-
workload-child peak RSS by 5.404–7.427% (about 532–660 KiB). The N=14
singleton name row raised child CPU
by 2.092% (0.876 to 0.8915 ms; 95% interval +0.113% to +4.879%), and the N=14
64 × 64 steady name row raised child CPU by 0.983% (25.7225 to 25.990 ms;
+0.720% to +1.187%), with cycles and instructions also higher in that row.
These small-workload costs remain part of the selected trade.

The selected default implementation passed the full
`cargo nextest run --locked -p dreamvm-distribution` crate suite (173 passed,
none skipped) and strict all-target Clippy for `dreamvm-distribution`.
