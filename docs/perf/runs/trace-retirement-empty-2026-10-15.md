# Empty trace-retirement hint rejected, 2026-10-15

Reject the private atomic empty-queue hint. The complete retained gen_server
comparison produces identical results, but every A/B metric range overlaps.
No qualified improvement justifies the additional derived state and
synchronization obligations. Preserve the committed experiment and raw
evidence in Git; remove its feature, hint and inactive selection.

The [complete samples and identities](trace-retirement-empty-2026-10-15.json)
use ordinary release products from the same frozen
`experiment/trace-retirement-empty` source. Only the direct default-off
`dreamvm-bif-erlang/perf-trace-retirement-empty` feature differs. There is no
facade forwarding or production activation.

## Source question and controls

The [earlier gen_server profile](genserver-attribution-2026-10-15.md)
motivates an empty-pop fast path at the actual trace-session retirement queue.
The candidate publishes a derived pending hint under the original queue lock
before the existing scheduler wakes. Pop clears it under that same lock only
when the original queue becomes empty. An observed false avoids the queue
lock; the queue itself remains authoritative.

Reservation, cancellation, bounded drain, producer/consumer races and wake
controls pass, including the default-off control. Real pinned-OTP trace and
destination-refusal controls, strict owning lint, formatter and fresh source
review pass. Semantic validity alone does not establish a performance benefit.

## Complete matched comparison

All active workers acknowledge a CPU pause; the integrator checks that no
build or test process remains. Commands run on CPU 2, with powersave observed
before and after. Both warmups, seven A/A pairs and seven interleaved A/B pairs
return exactly `300000` on the unchanged `ping_pong_bench:run(300000)` input.
Workers resume immediately after the comparison finishes.

Child CPU is Linux wait4 user-plus-system CPU for the CLI. User-mode hardware
counters and scheduled perf task-clock include its Python observation wrapper
and CLI. Startup, all authored request/reply work and shutdown remain timed.
This is a same-source local comparison without historical or pinned-OTP timing
controls, rather than a refreshed recovery row.

| Metric | A/A control medians | A/A change | A/B control | A/B candidate | A/B change |
| --- | ---: | ---: | ---: | ---: | ---: |
| User instructions, billions | 185.5264 / 185.5416 | +0.0082% | 185.5382 | 185.5356 | -0.0014% |
| Child CPU, ms | 21,198.200 / 21,234.905 | +0.1732% | 21,210.577 | 21,150.433 | -0.2836% |
| User cycles, billions | 98.2269 / 98.4591 | +0.2363% | 98.3770 | 98.0294 | -0.3534% |
| Peak RSS, KiB | 139,084 / 138,576 | -0.3652% | 138,972 | 139,688 | +0.5152% |

A/B CPU ranges are 21,025.917 to 21,875.435 ms for control and 21,015.274 to
21,466.325 ms for candidate. All A/A and A/B ranges overlap for instructions,
CPU, cycles and RSS. The data do not establish time equivalence, a qualified
speed change or a footprint change. There is no fixed percentage retention
threshold; this candidate adds code and state without demonstrated value.
