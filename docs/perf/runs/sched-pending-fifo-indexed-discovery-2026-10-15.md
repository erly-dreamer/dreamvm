# Pending FIFO indexed-discovery comparison

Explicit logical indexing removes the out-of-line deque iterator helpers
from both discovery searches. Deferred Service improves, including the
64-entry case that regressed before. Other small operations still regress;
this does not qualify replacing all six pending indices with deques.

Both peers use matched normal-library release builds and the same thirty
inputs. Seven pinned interleaved A/A pairs precede seven A/B pairs per row.
Workers own independent kernels on their final threads; whole-command CPU
includes setup, assertions and destruction. These are operation measurements,
not application throughput. The [index](sched-pending-fifo-indexed-discovery-2026-10-15.json)
and [raw packet](sched-pending-fifo-indexed-discovery-2026-10-15.json.zst)
retain all samples, ranges, source/build identities, smoke digests, headers,
RSS samples, controllers, disassembly and host snapshots.

The host had intermittent background CPU activity before timing, including
one 5-second interval with 9.037% busy time on CPU4. No Cargo/rustc/nextest
process was present and the reviewer remained idle. A/A CPU changes below
show observed noise; this campaign does not support sub-percent claims or
a perfectly idle-host claim. The substantial remaining small-operation
regressions also appeared in the separately measured guard-only shape.

Positive percentages mean more work/time.

| Work | Population/owner | Prefix | Owners | AB instructions % | AB cycles % | AB CPU % | AA cycles % | AA CPU % |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| deferred | 1 | 0 | 1 | +1.777 | -0.180 | -0.599 | +0.389 | -0.046 |
| deferred | 1 | 0 | 4 | +2.034 | -1.272 | -1.280 | +0.106 | -0.002 |
| deferred | 64 | 0 | 1 | -17.678 | -11.694 | -16.236 | -1.077 | -0.492 |
| deferred | 64 | 0 | 4 | -20.816 | -15.286 | -16.338 | +0.104 | +0.338 |
| deferred | 10000 | 0 | 1 | -82.825 | -80.665 | -81.923 | +0.032 | -0.106 |
| deferred | 10000 | 0 | 4 | -84.933 | -83.079 | -81.562 | +0.186 | +0.342 |
| due | 0 | 0 | 1 | +6.228 | +2.251 | +5.895 | -0.642 | -0.237 |
| due | 0 | 0 | 4 | +7.773 | +7.764 | +8.318 | -0.335 | -2.082 |
| due | 1 | 0 | 1 | +0.272 | -1.603 | -1.295 | -0.241 | -0.290 |
| due | 1 | 0 | 4 | +0.309 | -1.511 | -1.060 | -0.129 | -0.189 |
| due | 10000 | 0 | 1 | -82.485 | -71.760 | -73.050 | -0.481 | -0.230 |
| due | 10000 | 0 | 4 | -83.897 | -73.926 | -72.556 | -0.203 | -0.304 |
| rotate | 1 | 0 | 1 | +15.644 | +12.860 | +21.466 | +0.118 | -0.014 |
| rotate | 1 | 0 | 4 | +17.481 | +19.757 | +21.549 | -0.007 | +0.335 |
| restore | 1 | 0 | 1 | +3.807 | +5.605 | +7.458 | +0.416 | +0.764 |
| restore | 1 | 0 | 4 | +4.061 | +6.788 | +7.692 | +0.216 | +0.425 |
| cancel | 1 | 0 | 1 | +5.700 | +6.434 | +6.948 | +0.344 | +0.330 |
| cancel | 1 | 0 | 4 | +6.083 | +7.405 | +7.962 | +0.492 | +0.654 |
| custody | 1 | 0 | 1 | +23.217 | +9.550 | +13.572 | -0.245 | +0.080 |
| custody | 1 | 0 | 4 | +25.584 | +13.394 | +14.700 | +0.055 | -0.022 |
| deferred | 64 | 3 | 1 | -6.690 | -3.905 | -5.333 | -0.792 | -0.151 |
| deferred | 64 | 3 | 4 | -7.745 | -5.318 | -5.389 | -0.064 | -0.196 |
| pids | 0 | 0 | 1 | +40.463 | -0.411 | +0.523 | -0.299 | -0.374 |
| pids | 0 | 0 | 4 | +57.481 | -0.064 | -0.274 | +0.360 | +0.582 |
| pids | 1 | 0 | 1 | +5.500 | +4.114 | +6.075 | -0.159 | -0.016 |
| pids | 1 | 0 | 4 | +7.406 | +5.866 | +7.037 | -0.147 | -0.708 |
| pids | 64 | 0 | 1 | +2.786 | +1.747 | +1.001 | -0.123 | +0.645 |
| pids | 64 | 0 | 4 | +3.593 | +1.113 | +2.091 | +0.043 | +0.143 |
| pids | 1024 | 0 | 1 | +0.400 | -0.060 | -0.111 | +0.026 | -0.076 |
| pids | 1024 | 0 | 4 | +0.498 | +0.346 | -0.273 | -0.087 | -0.113 |

All thirty smoke digests match and exact final order/membership agree.
Requested capacities remain stable; the index header remains 80 versus 72
bytes, or 48 extra bytes across six indices. These typed extents do not
measure allocator usable bytes or establish RSS savings.

Rotation has no out-of-line iterator helper calls after this change, but
grows to 1938 bytes versus Vec’s 1385. The outer Service-due function is
335 bytes in both. Code generation explains a tested hypothesis; timing
and the remaining operation costs determine the container decision.
