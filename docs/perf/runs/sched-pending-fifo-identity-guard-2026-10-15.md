# Pending FIFO identity-rotation guard comparison

The identity guard preserves a singleton suffix without remove/push_back.
This shape remains slower on small real Service operations and the full
pending_pids drain. Large-backlog improvements do not qualify its common
small-queue costs. Indexed discovery is a separate, still untested revision.

Both peers use the same normal-library release workload and inputs. Each
row has seven pinned interleaved A/A pairs followed by seven A/B pairs.
One or four workers each own an independent kernel; these are operation
measurements, not shared-VM or application throughput. CPU is child user plus
system time. Source snapshots, build features, all samples, smoke results,
host metadata, assembly diagnostics and process RSS samples are embedded in
the [raw packet](sched-pending-fifo-identity-guard-2026-10-15.json.zst).
The [index](sched-pending-fifo-identity-guard-2026-10-15.json) binds hashes and
contains medians and ranges. Positive changes mean more work/time.

| Work | Population/owner | Prefix | Owners | AB instructions % | AB cycles % | AB CPU % | AA cycles % | AA CPU % |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| deferred | 1 | 0 | 1 | +13.389 | +26.106 | +31.502 | +0.283 | +0.901 |
| deferred | 1 | 0 | 4 | +15.456 | +30.742 | +32.328 | -0.039 | -0.057 |
| deferred | 64 | 0 | 1 | -9.157 | +10.553 | +14.993 | +0.028 | +0.168 |
| deferred | 64 | 0 | 4 | -10.802 | +13.566 | +15.019 | -0.061 | +0.004 |
| deferred | 10000 | 0 | 1 | -82.638 | -80.415 | -81.830 | +0.093 | +0.709 |
| deferred | 10000 | 0 | 4 | -84.744 | -82.700 | -81.243 | +0.140 | +0.132 |
| due | 0 | 0 | 1 | +6.245 | +3.421 | +8.406 | -0.401 | +0.323 |
| due | 0 | 0 | 4 | +7.776 | +5.148 | +7.971 | -0.040 | +0.141 |
| due | 1 | 0 | 1 | +1.398 | +3.461 | +3.983 | -0.097 | +0.144 |
| due | 1 | 0 | 4 | +1.520 | +4.014 | +4.256 | +0.113 | +0.126 |
| due | 10000 | 0 | 1 | -82.405 | -71.252 | -72.487 | -0.351 | -0.706 |
| due | 10000 | 0 | 4 | -83.814 | -73.729 | -72.256 | +0.052 | +0.180 |
| rotate | 1 | 0 | 1 | +65.238 | +67.804 | +109.957 | +0.269 | +0.401 |
| rotate | 1 | 0 | 4 | +72.818 | +99.024 | +112.308 | -0.078 | +0.031 |
| restore | 1 | 0 | 1 | +3.809 | +4.382 | +4.813 | -0.364 | -0.892 |
| restore | 1 | 0 | 4 | +4.063 | +5.068 | +5.552 | -0.301 | -0.042 |
| cancel | 1 | 0 | 1 | +5.709 | +6.344 | +7.552 | +0.367 | +1.485 |
| cancel | 1 | 0 | 4 | +6.084 | +6.630 | +6.741 | -0.268 | +0.004 |
| custody | 1 | 0 | 1 | +23.227 | +9.916 | +14.371 | -0.099 | -0.005 |
| custody | 1 | 0 | 4 | +25.588 | +13.342 | +14.845 | -0.101 | -0.020 |
| deferred | 64 | 3 | 1 | -4.712 | +12.893 | +18.622 | +0.621 | +0.152 |
| deferred | 64 | 3 | 4 | -5.448 | +16.714 | +18.246 | +0.065 | -0.110 |
| pids | 0 | 0 | 1 | +40.433 | +1.668 | +2.944 | -0.109 | -0.751 |
| pids | 0 | 0 | 4 | +57.502 | +0.327 | -0.263 | -0.157 | -0.702 |
| pids | 1 | 0 | 1 | +5.555 | +3.633 | +6.365 | -0.049 | +0.048 |
| pids | 1 | 0 | 4 | +7.497 | +6.120 | +6.624 | +0.070 | -0.055 |
| pids | 64 | 0 | 1 | +2.755 | +1.242 | +2.197 | +0.063 | -0.126 |
| pids | 64 | 0 | 4 | +3.590 | +1.261 | +1.621 | -0.058 | +0.308 |
| pids | 1024 | 0 | 1 | +0.368 | +0.196 | +0.326 | +0.120 | +0.031 |
| pids | 1024 | 0 | 4 | +0.500 | +0.058 | -0.212 | +0.185 | -0.208 |

The deque header is 80 versus 72 bytes per index, or 48 extra bytes for
six indices. Requested capacities and membership capacities stay stable
through each workload. This does not establish allocator usable-byte or
RSS savings. All thirty smoke digests match between peers.

Post-campaign assembly shows out-of-line iterator helpers in the deque
discovery searches where Vec searches are inline. This is a concrete lead
for a separate indexed-discovery candidate, not proof of the entire cost.
The guard shape is rejected on its own matched measurements.
