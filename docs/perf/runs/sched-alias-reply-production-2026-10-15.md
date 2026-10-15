# Alias reply selected production qualification

The ordinary production lookup retains the first-entry check, stops singleton
misses, and uses the existing qualified key for the remaining search. Both
experiment selectors are deleted. The selected source preserves the measured
algorithm. This final 16-row replay retains empty/singleton, dense/sparse first
hits and populated miss/later-hit controls at one and four owners.

Baseline is the retained ordinary scan peer from the matched 36-row revision;
candidate is freshly built after deleting selector cfgs. Both enable the same
scheduler `alias-lookup-bench` feature. Baseline's process helper feature was
deleted by promotion; the accessor is ordinary in the candidate. Exact source,
feature/build and binary identities are retained, rather than claiming binary
identity with the experimental candidate. The maintained harness is unchanged.
Normal libraries have no test configuration or optional observers. Seven pinned
A/A pairs precede seven interleaved A/B pairs per row, plus two warm samples.
CPU is child user+system time; userspace counters include the common launcher.
Workers own independent kernels on CPU2 or CPUs2–5. Setup, assertions and
teardown are included; constructed local registries exercise real preparation,
not full alias publication, lifecycle, shared-VM throughput or application speed.
The broader [36-row revision](sched-alias-reply-first-entry-2026-10-15.md)
qualifies dense/sparse non-reply and middle-hit controls separately.

Final first-hit CPU medians range from -0.011% to +0.712%; these small differences
remain unresolved within host/placement variability, rather than called parity
or speedups. Empty CPU is about4% lower, singleton misses about2.2–2.5% lower,
and non-reply singleton CPU0.4–1.7% lower. Large populated gains persist. The
former unconditional candidate's16–48% small penalties are absent. No build or
active reviewer CPU work ran during timing. All selected cores were below5%
over five seconds before starting; A/A and raw host snapshots retain noise.
All16 smoke digests and every timed digest agree.

Ordinary correctness:191 process tests and478 scheduler-library tests pass;
522 selected observer-enabled alias/monitor/pinned-OTP controls also pass.
Process and observer scheduler all-target Clippy, ordinary bench Clippy,
native-only scheduler compilation and formatter pass. An initial ordinary
integration command failed because cross_sched_alias_send used an observer-only
mailbox hook without declaring its feature requirement; the manifest now
requires that feature, and the observer control passes. Native compilation
retains existing warnings; no native lint-clean claim is made. Fresh-eyes review
approved source, identity/domain/owner contracts and the final selector removal.

RSS rises7.66–15.23% for these component binaries: retain this measured cost.
Initial singleton rollup samples show888KiB anonymous memory for both peers;
executable-file residency is6256 versus8400KiB in the repeated full-smaps sample.
The binary section total grows8236bytes, mostly text. File-page layout/residency
is a plausible explanation for RSS, not a proven application-memory effect.
The measured file-backed cost is accepted alongside the lookup gains; no zero
footprint or application RSS saving is claimed.

Separate heaptrack diagnostics are not timing evidence. Singleton positive
controls at1000 and10000 iterations each make125 allocation calls and peak
at131.45Kbytes in both peers. Dense1024 miss controls each make143 calls and
peak at862.21Kbytes. Sparse live64/prefill4096 four-owner later-hit controls
each make489 calls and peak at12.03Mbytes. Source review confirms no new local
allocation path or persistent field, with unchanged returned reference/PID
retirement. Heaptrack itself adds overhead; its RSS is not used for selection.
Reports, traces, scripts and process maps are retained in the raw packet.

The [index](sched-alias-reply-production-2026-10-15.json) and
[raw packet](sched-alias-reply-production-2026-10-15.json.zst) retain every sample,
range, command, controller, input and source/build/binary identity. Positive
percentages mean more time/work. RSS columns are absolute A/B medians in KiB.

| Work | Live | Prefill | Owners | AB instructions % | AB cycles % | AB CPU % | AA cycles % | AA CPU % | A RSS KiB | B RSS KiB |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| miss | 0 | 0 | 1 | -2.983 | -3.471 | -3.976 | +0.007 | +0.025 | 11436 | 12312 |
| miss | 0 | 0 | 4 | -3.096 | -3.768 | -4.006 | -0.048 | -0.046 | 11436 | 12444 |
| miss | 1 | 1 | 1 | -2.358 | -1.840 | -2.496 | -0.079 | -0.147 | 11436 | 12540 |
| miss | 1 | 1 | 4 | -2.439 | -1.904 | -2.177 | +0.048 | +0.063 | 11436 | 12568 |
| nonreply | 1 | 1 | 1 | -2.337 | -0.072 | -0.402 | -0.546 | +0.106 | 11420 | 12676 |
| nonreply | 1 | 1 | 4 | -2.416 | -1.355 | -1.712 | +0.239 | +0.027 | 11436 | 12716 |
| first | 1 | 1 | 1 | -0.824 | +0.354 | +0.318 | +0.056 | +0.202 | 11436 | 12648 |
| first | 1 | 1 | 4 | -0.834 | +0.173 | +0.211 | +0.090 | +0.087 | 11436 | 12724 |
| first | 64 | 64 | 1 | -0.821 | +0.155 | +0.495 | +0.062 | +0.007 | 11436 | 12820 |
| first | 64 | 64 | 4 | -0.834 | +0.167 | -0.011 | +0.007 | -0.010 | 11480 | 13228 |
| miss | 1024 | 1024 | 1 | -96.915 | -93.731 | -96.962 | -0.866 | +0.223 | 11436 | 13132 |
| miss | 1024 | 1024 | 4 | -98.059 | -96.579 | -97.243 | +0.220 | +0.240 | 13412 | 14924 |
| last | 1024 | 1024 | 1 | -95.620 | -91.379 | -94.488 | +0.176 | +0.372 | 11436 | 13004 |
| last | 1024 | 1024 | 4 | -96.735 | -94.112 | -94.769 | -0.383 | -0.265 | 13468 | 14732 |
| first | 64 | 4096 | 1 | -1.416 | +0.711 | +0.712 | -0.355 | -0.411 | 12436 | 14308 |
| first | 64 | 4096 | 4 | -0.461 | +0.249 | +0.484 | +0.220 | +0.240 | 20668 | 23124 |
