# Alias reply unconditional keyed lookup

The direct keyed replacement is not selected: empty, singleton and first-entry
lookups regress despite large gains on populated misses and later hits. The
finding remains open for a first-entry check followed by keyed fallback; this
packet rejects only the unconditional replacement.

Both peers use the same committed source and 36 prospective inputs. The normal
optimized library has neither test configuration nor optional observers. Each
row has seven pinned interleaved A/A pairs followed by seven A/B pairs, plus two
retained warm samples. CPU is child user+system time; userspace counters include
the common Python launcher. Each worker owns an independent kernel, pinned to
CPU2 or CPUs2–5. Setup, assertions and teardown are included. Constructed local
reference registries exercise actual reply-demonitor preparation, not alias
message publication, full monitor lifecycle, shared-VM throughput or application
speed. Map iteration ranks are fixed but randomized query IDs are recorded.

All 36 smoke digests agree. Candidate correctness separately passed 522 selected
scheduler tests, including real aliases and pinned-OTP monitor/send controls,
and the process stored-wrapper/domain guard. Fresh-eyes source/input review
found no ownership or semantic blocker. No storage layout changes; local key
construction uses bounded stack fields and borrowed lookup. Reference/PID
retirement is unchanged. Peak RSS samples do not establish memory savings.

Host prechecks recorded intermittent background work, including 18% on CPU5.
Timing began after all four selected cores were below 5% over five seconds;
there were no Cargo/rustc/nextest processes or active child-agent work. Raw
per-sample host snapshots, A/A ranges and output are retained; no perfectly idle
host or sub-percent gain is claimed.

The [index](sched-alias-reply-keyed-2026-10-15.json) and
[raw packet](sched-alias-reply-keyed-2026-10-15.json.zst) retain exact inputs,
commands/controllers, source/build/binary identities, snapshots and samples.
Positive percentages mean more time/work.

| Work | Live | Prefill | Owners | AB instructions % | AB cycles % | AB CPU % | AA cycles % | AA CPU % |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| miss | 0 | 0 | 1 | +19.618 | +26.213 | +27.631 | +0.034 | +1.059 |
| miss | 0 | 0 | 4 | +20.365 | +27.707 | +27.783 | -0.039 | -0.185 |
| miss | 1 | 1 | 1 | +47.406 | +36.483 | +38.595 | +0.248 | +0.647 |
| miss | 1 | 1 | 4 | +49.007 | +36.899 | +36.789 | +0.371 | +0.409 |
| nonreply | 1 | 1 | 1 | +48.805 | +41.508 | +45.106 | +0.055 | +0.174 |
| nonreply | 1 | 1 | 4 | +50.437 | +46.602 | +47.571 | -0.295 | -0.702 |
| first | 1 | 1 | 1 | +19.995 | +17.297 | +16.980 | -0.090 | -0.109 |
| first | 1 | 1 | 4 | +20.261 | +17.339 | +17.630 | -0.046 | +0.189 |
| miss | 64 | 64 | 1 | -79.554 | -65.564 | -69.697 | +1.123 | +0.732 |
| miss | 64 | 64 | 4 | -80.896 | -69.199 | -70.175 | -0.035 | +0.176 |
| nonreply | 64 | 64 | 1 | -79.243 | -64.287 | -67.781 | +0.292 | -0.390 |
| nonreply | 64 | 64 | 4 | -80.574 | -67.679 | -68.521 | -0.323 | -0.144 |
| first | 64 | 64 | 1 | +19.991 | +16.784 | +16.605 | -0.036 | +0.134 |
| first | 64 | 64 | 4 | +20.259 | +17.051 | +17.157 | +0.030 | +0.088 |
| middle | 64 | 64 | 1 | -48.300 | -26.537 | -28.418 | +1.839 | +0.901 |
| middle | 64 | 64 | 4 | -49.355 | -28.318 | -28.749 | +0.143 | +0.027 |
| last | 64 | 64 | 1 | -66.578 | -48.965 | -51.187 | +0.290 | +0.091 |
| last | 64 | 64 | 4 | -67.534 | -49.960 | -50.471 | -0.399 | -0.080 |
| miss | 1024 | 1024 | 1 | -97.020 | -93.913 | -97.185 | +0.583 | +0.975 |
| miss | 1024 | 1024 | 4 | -98.165 | -96.735 | -97.398 | +0.069 | +0.148 |
| nonreply | 1024 | 1024 | 1 | -96.995 | -93.806 | -97.064 | -1.042 | -0.706 |
| nonreply | 1024 | 1024 | 4 | -98.140 | -96.624 | -97.315 | +0.101 | +0.095 |
| first | 1024 | 1024 | 1 | +19.961 | +16.973 | +17.024 | +0.352 | +0.263 |
| first | 1024 | 1024 | 4 | +20.228 | +17.188 | +17.370 | -0.099 | -0.144 |
| middle | 1024 | 1024 | 1 | -91.770 | -84.200 | -89.734 | +0.040 | -0.134 |
| middle | 1024 | 1024 | 4 | -93.849 | -88.974 | -90.185 | -0.091 | -0.776 |
| last | 1024 | 1024 | 1 | -95.722 | -91.453 | -94.653 | -0.406 | -0.687 |
| last | 1024 | 1024 | 4 | -96.837 | -94.234 | -94.899 | -0.070 | -0.513 |
| miss | 64 | 4096 | 1 | -85.101 | -71.778 | -74.655 | -0.568 | -0.879 |
| miss | 64 | 4096 | 4 | -86.104 | -74.515 | -75.012 | +0.700 | -0.068 |
| nonreply | 64 | 4096 | 1 | -84.882 | -70.468 | -73.508 | +0.755 | +0.496 |
| nonreply | 64 | 4096 | 4 | -85.845 | -73.061 | -73.539 | +0.193 | -0.106 |
| first | 64 | 4096 | 1 | +18.415 | +16.993 | +16.916 | -0.268 | -1.054 |
| first | 64 | 4096 | 4 | +17.716 | +16.416 | +15.830 | -0.493 | -0.714 |
| last | 64 | 4096 | 1 | -74.724 | -54.436 | -56.238 | -0.583 | -0.263 |
| last | 64 | 4096 | 4 | -75.501 | -56.183 | -56.351 | -0.106 | -0.115 |
