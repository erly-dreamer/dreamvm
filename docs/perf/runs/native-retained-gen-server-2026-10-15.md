# Retained native gen_server activation rejected, 2026-10-15

Keep scoped term-control execution disabled by default. On the unchanged
300,000-call gen_server workload, enabling it increases median child CPU by
19.48 percent and user instructions by 13.43 percent. Both ranges are disjoint
from control; the A/A noise ranges overlap. Correct native execution does not
establish a useful production activation.

The [complete samples, identities and profiles](native-retained-gen-server-2026-10-15.json)
describe ordinary release products from the same frozen
`experiment/native-retained-gen-server-20261015` source. Control uses the CLI
defaults; candidate adds only the direct
`dreamvm-jit-cranelift/scoped-term-control-jit` feature. The later event-driven
native service cut is absent from both products.

## Consumer and method

The owning runtime test uses the ordinary asynchronous compilation worker and
requires actual native returns from the retained counter, a natural pending
heap check, and the unchanged 5,000-call result. Independent pinned OTP returns
the same result. Original transaction controls cover roots, moving collection,
linked callbacks, trace takeover, reload, cancellation and resource retirement.
These are functional qualifications, separate from release timing.

Every timed run uses the original command and must print exactly `300000`:

```text
dreamvm run crates/dreamvm-test-fixtures/fixtures/ping_pong_bench.beam \
  ping_pong_bench:run/1 300000 \
  --pa crates/dreamvm-test-fixtures/fixtures \
  --pa crates/dreamvm-test-fixtures/fixtures/otp
```

All workers acknowledge CPU holds. The integrator verifies no remaining
build/test workload, pins commands to CPU 2, and observes powersave before and
after. Two warmups, seven A/A pairs and seven alternating A/B pairs finish
inside the external bound. All thirty stdout checks pass. Workers resume
after the separate diagnostic captures finish and their processes are reaped.

Child CPU is wait4 user-plus-system time for the whole CLI child, including
startup and shutdown. User instructions, cycles and perf task-clock include
the Python observation wrapper and inherited workload. Peak RSS covers the
CLI child, not allocator attribution or resident process density.

Candidate stderr also includes eighteen `defining function` INFO messages per
measured run, versus none in control. Compilation and the existing default
logging remain part of this whole-command comparison. The result does not
isolate steady-state native execution or assign the slowdown to dispatch alone.

## Complete matched result

| Metric | A/A control medians | A/A change | A/B control | A/B candidate | A/B change |
| --- | ---: | ---: | ---: | ---: | ---: |
| User instructions, billions | 185.5566 / 185.5338 | -0.0123% | 185.5349 | 210.4458 | +13.4265% |
| Child CPU, ms | 20,991.216 / 21,020.729 | +0.1406% | 21,011.278 | 25,104.471 | +19.4809% |
| User cycles, billions | 97.5196 / 97.4090 | -0.1134% | 97.3724 | 117.4679 | +20.6378% |
| Peak RSS, KiB | 138,620 / 138,336 | -0.2049% | 138,336 | 141,532 | +2.3103% |

Control CPU ranges from 20,828.649 to 21,052.841 ms; candidate ranges from
24,896.437 to 26,076.545 ms. Instructions and cycles also have disjoint A/B
ranges. All A/A ranges overlap. A/B RSS ranges overlap, so the higher RSS median
does not establish a qualified footprint change.

This is a same-source feature comparison without a historical or OTP timing
leg. It does not refresh an original recovery row, qualify fairness or density,
or establish the cost of the newer native service implementation.

## Diagnostic direction

Separate ordinary-release runs record user cycles at 199 Hz with 16 KiB DWARF
stack captures. Control has 4,266 samples and candidate 5,078; neither reports
lost samples, and both return `300000`. The sidecar retains flat self reports,
raw hashes and executable identities. These runs are diagnostic, not additional
timing samples.

Both flat profiles retain dispatcher, generation validation, ArcSwap and
scheduler work. Candidate self samples include dispatcher instruction handling
(4.04 percent), dispatcher slot handling (3.04 percent), generation-key lookup
(2.77 percent), and ArcSwap debt-list access (2.63 percent). These percentages
do not isolate which operation causes the additional work. Attribute that work
through the actual native transaction before choosing another physical policy;
do not infer a gain from native return counts alone.
