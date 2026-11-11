# Young cursor codec screens, 2026-11-11

Borrowed decoding now constructs supported ETF scalars, lists, tuples and maps
through the transactional young writer. It retains aligned input independently
of the heap loan, measures known storage, and retries ordinary heap service on
capacity refusal. Large-map inner nodes finish after their keys. Logical work
and inspected bytes have independent admission bounds derived from the actual
caller allowance; unbilled bignum scans cannot bypass physical admission.

The ordinary release improves the existing ETF round trip relative to the
post-M7 product. This screen does not establish original pre-C1/C3 recovery,
completion of the construction cut, or release acceptance.

## Matched round trip

Both binaries use ordinary release defaults and the same pinned-OTP fixtures.
The candidate includes borrowed scalar and map construction with work-based
admission. A serialized, pinned-core comparison uses symmetric warmups and
interleaved A/A and A/B controls. Each arm has three measured samples. CPU is
child user plus system time from `wait4`; instructions are user hardware counts.
Complete stdout agrees with live pinned OTP, including the CRC and newline.
No competing build, test or measurement runs during timing. An unrelated
persistent BEAM service remains running; this is not host-wide quiescence.

| Iterations | M7 instructions M | Cursor instructions M | Change | M7 CPU ms | Cursor CPU ms |
| --- | ---: | ---: | ---: | ---: | ---: |
| 10 | 2790.4 | 2286.6 | -18.06% | 161.7 | 146.1 |
| 500 | 71802.7 | 60114.4 | -16.28% | 3375.0 | 3033.6 |

CPU ranges separate in these matched samples. The larger A/A CPU medians differ
by 0.35%; their instruction medians differ by less than 0.001%. These controls
do not qualify tail latency, scaling or other workloads.

## Forecast miss and phase controls

The canonical input is 85,316 bytes. A fixed 64 KiB direct-input cutoff excludes
it entirely. Admission now follows the caller's work and physical traversal
bounds instead, retaining the ordinary sliced continuation on refusal.

Separate existing codec controls use the same term and input, with exact live
OTP stdout. These are single paired counter screens, supporting attribution
rather than a precise CPU comparison.

| Phase, 500 iterations | M7 instructions M | Cursor instructions M | Change |
| --- | ---: | ---: | ---: |
| Encode only | 29146.2 | 29148.5 | +0.008% |
| Decode only | 28141.5 | 16551.5 | -41.19% |

The unchanged encoder alone exceeds the proposed 10,000-15,000 M instruction
forecast for the entire round trip. The sampled ordinary candidate reaches the
borrowed measure and common writer; exact equality, encoding and shared term
projection remain substantial costs. A decode-only improvement therefore does
not establish that round-trip target. Encoding continuation work retains its
separate owner in the performance plan.

## Binary-split consumer

A separate matched comparison isolates fitting split batches against the same
construction implementation using prepared-plan split output. It uses the
ordinary defaults and the same controls as the round-trip comparison above,
with three samples per arm and exact live pinned-OTP stdout. The workload
retains its original 1 MiB input and verifies field sum, matches, parts and
part bytes.

| Iterations | Prepared output instructions M | Cursor output instructions M | Change | Prepared CPU ms | Cursor CPU ms |
| --- | ---: | ---: | ---: | ---: | ---: |
| 20 | 7988.3 | 7659.9 | -4.11% | 377.7 | 360.6 |
| 200 | 72230.4 | 69310.7 | -4.04% | 3192.4 | 2988.0 |

CPU ranges separate in these samples. The larger A/A CPU medians differ by
0.09%; instruction medians differ by less than 0.001%. This comparison isolates
the split consumer and is not a historical recovery comparison.

The result remains above the proposed 48,000-56,000 M instruction target.
The sampled ordinary candidate is dominated by scalar binary native readers,
match evaluators and callback dispatch. Those actual consumers retain further
work; the split-output change alone does not establish the target.

## Replay

Build the ordinary release:

```bash
cargo build --release -p dreamvm-cli --bin dreamvm
```

Freeze both comparison binaries, verify that competing work has stopped, and use `scripts/perf-fixed-compare.py` with `--task-cpu wait4-total`,
complete expected stdout, and the same logical core for both arms.

Run `subsys_etf:run/1` at 10 and 500 iterations from the committed fixture.
Use `subsys_etf:encode_only/1` and `subsys_etf:decode_only/1` at the same inputs
for phase controls. The separate split comparison runs `subsys_binparse:run/2`
with 1,048,576 bytes and 20 or 200 iterations. Generate expected stdout with the
pinned OTP and load fixtures with `-pz`; retain exact complete-output checks.
Keep captures outside the repository.
