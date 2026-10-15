# Alias reply first-entry-preserving keyed lookup

The revision preserves the first iterator entry, stops singleton misses, and
uses the existing VM-qualified key for the remaining search. Empty and singleton
negative cases improve; populated misses/non-replies and later hits improve
substantially. The source adds no persistent state or local allocation path.
Selection remains subject to ordinary production correctness qualification.

Both normal release peers use the same revised committed source and 36 workload
shapes. Seven pinned A/A pairs precede seven interleaved A/B pairs per row,
with two retained warm samples. CPU is wait4 child user+system time; userspace
counters include the common launcher. Each worker constructs, claims and
destroys an independent kernel on CPU2 or CPUs2–5. Whole-command setup,
assertions and teardown are included. Constructed local registries exercise
the actual preparation consumer, not full alias publication, monitor lifecycle,
shared-VM throughput or application speed. All smoke digests agree; 522 selected
scheduler semantic tests and the process entry guard pass. Source/input fresh
eyes found no ownership or semantic blocker. Logs are embedded in the raw packet.

First-entry CPU changes range from -0.10% to +1.12%. Sparse first-entry one-owner
CPU is +1.117%, cycles +0.597%, with overlapping CPU ranges 391.915–410.381ms
baseline and 394.066–409.201ms candidate. Four-owner CPU is +0.302%. Sparse
iteration starts vary with randomized placement: even baseline A/A instructions
in the one-owner row differ -1.918%. Query IDs and all ranges are retained.
Disassembly confirms the matched first-entry path reaches the original paired
monitor lookup directly without calling the new key accessor; its empty bucket
group walk remains. This does not establish a sub-percent first-entry gain or
prove all small costs equal; the former 16–18% penalty is absent. The residual
small first-entry differences are unresolved within placement/host variability,
not omitted from the selection decision.

No builds or active child-agent work ran during timing. Prechecks captured
intermittent background activity; all selected cores were below 5% over five
seconds before starting. A/A CPU differences reach 3.375% on dense64 miss and
-2.610% on dense64 middle; large gains exceed that observed noise. Raw samples
retain per-CPU/host snapshots. No perfectly idle-host claim is made.

The [index](sched-alias-reply-first-entry-2026-10-15.json) and
[raw packet](sched-alias-reply-first-entry-2026-10-15.json.zst) retain commands,
inputs, source/build/binary bindings, controllers, assembly and all measurements.
Both layouts are unchanged; stack key construction introduces no local heap
allocation, and returned reference/PID owner retirement is unchanged. Peak RSS
samples do not establish a memory saving. Positive percentages mean more work/time.

| Work | Live | Prefill | Owners | AB instructions % | AB cycles % | AB CPU % | AA cycles % | AA CPU % |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| miss | 0 | 0 | 1 | -2.984 | -3.511 | -3.980 | -0.173 | -0.355 |
| miss | 0 | 0 | 4 | -3.097 | -3.804 | -3.956 | -0.024 | +0.370 |
| miss | 1 | 1 | 1 | -2.363 | -1.546 | -1.471 | -0.023 | -0.625 |
| miss | 1 | 1 | 4 | -2.440 | -2.551 | -3.011 | -0.001 | +0.553 |
| nonreply | 1 | 1 | 1 | -2.340 | -1.268 | -1.414 | +0.051 | -0.339 |
| nonreply | 1 | 1 | 4 | -2.417 | -1.512 | -2.142 | +0.034 | -0.545 |
| first | 1 | 1 | 1 | -0.824 | +0.104 | +0.652 | +0.034 | +0.734 |
| first | 1 | 1 | 4 | -0.834 | +0.036 | -0.099 | -0.036 | +0.015 |
| miss | 64 | 64 | 1 | -78.045 | -64.232 | -67.815 | +3.374 | +3.375 |
| miss | 64 | 64 | 4 | -79.386 | -66.549 | -67.561 | -0.119 | -0.256 |
| nonreply | 64 | 64 | 1 | -77.758 | -62.336 | -65.546 | +1.016 | +2.316 |
| nonreply | 64 | 64 | 4 | -79.048 | -65.695 | -66.452 | +0.491 | -0.645 |
| first | 64 | 64 | 1 | -0.822 | +0.036 | -0.001 | +0.023 | -0.212 |
| first | 64 | 64 | 4 | -0.834 | +0.066 | +0.108 | +0.052 | +0.108 |
| middle | 64 | 64 | 1 | -46.399 | -23.195 | -24.897 | -2.791 | -2.610 |
| middle | 64 | 64 | 4 | -47.409 | -25.013 | -25.278 | -0.499 | -0.552 |
| last | 64 | 64 | 1 | -65.373 | -46.798 | -48.375 | -1.240 | -1.124 |
| last | 64 | 64 | 4 | -66.275 | -48.048 | -48.494 | +0.237 | -0.298 |
| miss | 1024 | 1024 | 1 | -96.914 | -93.752 | -96.983 | +0.568 | +0.105 |
| miss | 1024 | 1024 | 4 | -98.059 | -96.524 | -97.203 | +0.120 | +0.667 |
| nonreply | 1024 | 1024 | 1 | -96.890 | -93.715 | -96.906 | -0.046 | -0.979 |
| nonreply | 1024 | 1024 | 4 | -98.034 | -96.468 | -97.140 | +0.329 | +0.196 |
| first | 1024 | 1024 | 1 | -0.822 | +0.331 | +0.436 | -0.082 | +0.085 |
| first | 1024 | 1024 | 4 | -0.833 | +0.131 | +0.085 | -0.054 | -0.174 |
| middle | 1024 | 1024 | 1 | -91.572 | -83.955 | -89.400 | -0.429 | -0.644 |
| middle | 1024 | 1024 | 4 | -93.648 | -88.639 | -89.824 | +0.010 | +0.042 |
| last | 1024 | 1024 | 1 | -95.623 | -91.451 | -94.547 | -0.091 | +0.497 |
| last | 1024 | 1024 | 4 | -96.735 | -94.113 | -94.748 | +0.338 | +0.347 |
| miss | 64 | 4096 | 1 | -83.241 | -69.276 | -72.101 | -0.423 | -1.035 |
| miss | 64 | 4096 | 4 | -84.664 | -71.806 | -72.302 | +0.597 | +0.444 |
| nonreply | 64 | 4096 | 1 | -83.513 | -68.203 | -71.018 | -0.055 | -0.947 |
| nonreply | 64 | 4096 | 4 | -84.466 | -70.740 | -71.305 | +0.078 | -0.218 |
| first | 64 | 4096 | 1 | +0.001 | +0.597 | +1.117 | -0.239 | +0.093 |
| first | 64 | 4096 | 4 | +0.287 | +0.318 | +0.302 | -0.358 | -0.581 |
| last | 64 | 4096 | 1 | -73.159 | -52.436 | -53.854 | +0.431 | -0.763 |
| last | 64 | 4096 | 4 | -74.273 | -54.090 | -54.250 | -0.689 | -0.678 |
