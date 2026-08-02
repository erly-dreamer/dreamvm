# AOT startup and multi-VM baseline: 2026-08-02

This campaign separates AOT execution value from VM startup, bundle
construction, and process-level sharing. Retained AOT materially reduces the
work of the measured recursive module, but it does not improve realistic OTP
boot. No archive or catalog-reuse implementation clears the evidence gate.
The repeated boot JIT work does clear the narrower gate for a diagnostic-only
boot-closure inventory and publication-contract study.

## Subject and method

The generated release embeds the committed `rec_mutual.beam` fixture and runs
each VM with one scheduler. The matched fallback executable differs only by an
empty static catalog and link plan. Minimal-runtime counters prove the selected
interpreter, retained-AOT, and dynamic-JIT tier independently for every VM.
OTP-runtime counters remain observational because boot can compile unrelated
functions.

The wall campaign uses ten rotated repetitions. Resource medians use seven
held-process repetitions. Populations are 1, 2, 8, and 20 VMs. In-process rows
compare one cloned application/runtime bundle with a fresh bundle per VM.
Separate-process controls always construct one bundle per process and run both
round-major sequential and simultaneous coordinator modes.

The focused perf campaign uses seven repetitions at the ready, JIT-trigger,
and warm-call boundaries. Every event ran at 100%. Instruction relative
standard deviation is at most 0.11% in the focused in-process rows. The N=20
OTP cycle relative standard deviations are at most 0.47%.

The host was Linux 7.1.3 on x86-64 with Rust and Cargo 1.94.0. The source tree
was clean, and the generated subjects were built before retained measurement.
The AOT executable is 92,777,264 bytes and the fallback executable is
92,750,408 bytes, a 26,856-byte AOT increase. The hard loader-population gate
matched every in-process scenario group.

## In-process wall and memory results

The terminal boundary includes ready, eight threshold calls, and one warm
`fib(20)` call in each VM.

| Runtime | VMs | Tier | Terminal median | Ready median | PSS median |
| --- | ---: | --- | ---: | ---: | ---: |
| Minimal | 1 | Interpreter | 8.580 ms | 2.502 ms | 39,328 KiB |
| Minimal | 1 | AOT | 7.151 ms | 2.914 ms | 40,330 KiB |
| Minimal | 1 | Dynamic JIT | 8.334 ms | 2.462 ms | 42,991 KiB |
| Minimal | 20 | Interpreter | 102.816 ms | 47.004 ms | 300,236 KiB |
| Minimal | 20 | AOT | 68.229 ms | 44.628 ms | 300,618 KiB |
| Minimal | 20 | Dynamic JIT | 99.507 ms | 46.097 ms | 317,823 KiB |
| OTP | 1 | Interpreter | 144.545 ms | 134.864 ms | 125,543 KiB |
| OTP | 1 | AOT | 140.123 ms | 131.881 ms | 132,752 KiB |
| OTP | 1 | Dynamic JIT | 152.310 ms | 142.983 ms | 132,444 KiB |
| OTP | 20 | Interpreter | 2,546.330 ms | 2,478.240 ms | 1,050,473 KiB |
| OTP | 20 | AOT | 2,658.208 ms | 2,620.224 ms | 1,066,290 KiB |
| OTP | 20 | Dynamic JIT | 2,666.084 ms | 2,601.416 ms | 1,081,610 KiB |

At N=20, minimal AOT reaches the terminal boundary 33.6% faster than the
interpreter while ready is only 5.1% faster. The measured execution, not VM
startup, creates the large improvement. The OTP result reverses direction:
AOT is 4.4% slower at the terminal boundary and 5.7% slower at ready.

Clone and factory ready medians are generally within a few percent at larger
populations. At N=20, switching from clone to factory changes ready by less
than 4% in every minimal tier and less than 2% in every OTP tier. Bundle
construction is not the dominant multi-VM startup cost in this subject.

In-process PSS grows by roughly 13.7 MiB per additional minimal VM for
interpreter and AOT, and by roughly 49 MiB per additional OTP VM. AOT adds
only 382 KiB over interpreter at N=20 in the minimal row. It adds 15,817 KiB
in the OTP row, about 1.5% of the population PSS.

## Focused physical-work result

These rows compare each tier with the interpreter at the same boundary.

| Runtime | VMs | Boundary | AOT instructions | AOT cycles | Dynamic instructions | Dynamic cycles |
| --- | ---: | --- | ---: | ---: | ---: | ---: |
| Minimal | 1 | Ready | +0.51% | -7.00% | +0.09% | -4.34% |
| Minimal | 1 | Warm | -71.50% | -39.21% | -47.31% | -3.55% |
| Minimal | 20 | Ready | +0.09% | -0.64% | +0.40% | -3.90% |
| Minimal | 20 | Warm | -77.93% | -49.01% | -51.37% | -7.35% |
| OTP | 1 | Ready | +4.39% | +7.21% | +4.34% | +7.95% |
| OTP | 1 | Warm | -0.39% | +5.96% | +1.08% | +9.52% |
| OTP | 20 | Ready | +4.53% | +7.00% | +4.45% | +7.26% |
| OTP | 20 | Warm | -0.40% | +5.21% | +1.11% | +6.58% |

Minimal ready work is effectively identical across tiers. The large warm AOT
gain therefore measures native execution directly. OTP ready pays a stable
native-tier setup cost: AOT and dynamic JIT both add about 4.5% instructions
and 7% cycles at N=20. By the warm boundary AOT recovers instruction parity,
but not the cycle cost.

The simultaneous process-per-VM perf control reaches the same conclusion.
At N=20 OTP ready, AOT adds 4.34% instructions and 6.11% cycles, while dynamic
JIT adds 4.28% and 7.18%. The repeated overhead outside the shared address
space argues against an in-process bundle-clone explanation.

Current application AOT does not cover the boot closure. Before ready, every
OTP-profile VM reports exactly 636 dynamic native completions and 9 cache
insertions in both AOT and dynamic modes. The totals scale exactly to 12,720
completions and 180 insertions at N=20. Loader diagnostics also put
resolve, prepare, and publish at roughly 50% of N=1 ready and 46% of N=20
ready. Parse and lower are nested inside prepare and account for roughly 41%
and 38%, so they must not be added to the prepare total. These are credible
ceilings for diagnostic boot-closure coverage, not evidence that the current
application catalog accelerates boot.

## Process-per-VM control

Simultaneous startup is an operational latency result, not a direct peer for
sequential in-process startup. PSS is the memory authority because summed RSS
double-counts shared executable pages.

| Runtime | Tier | Sequential N=20 | Concurrent N=20 | In-process N=20 PSS | Concurrent N=20 PSS |
| --- | --- | ---: | ---: | ---: | ---: |
| Minimal | Interpreter | 143.642 ms | 17.189 ms | 300,236 KiB | 401,355 KiB |
| Minimal | AOT | 114.270 ms | 14.655 ms | 300,618 KiB | 386,807 KiB |
| Minimal | Dynamic JIT | 143.904 ms | 16.956 ms | 317,823 KiB | 367,130 KiB |
| OTP | Interpreter | 2,695.105 ms | 181.864 ms | 1,050,473 KiB | 1,237,777 KiB |
| OTP | AOT | 2,707.684 ms | 187.982 ms | 1,066,290 KiB | 1,268,759 KiB |
| OTP | Dynamic JIT | 2,729.639 ms | 186.957 ms | 1,081,610 KiB | 1,274,416 KiB |

The separate-process minimal PSS samples have large dispersion, with N=20
MADs from 19 to 59 MiB in the concurrent rows. They support only the broad
conclusion that process-per-VM populations consume more memory than the
in-process design. The OTP separation is clearer and remains above in-process
PSS for every tier.

## Decision

- Retain AOT as a hot-code execution capability and performance microscope.
- Do not claim a time-to-first-boot improvement. Current OTP startup instead
  exposes about 4.5% extra instructions and 7% extra cycles from native-tier
  setup.
- Do not implement process-global bundle reuse or loader reuse from this
  campaign. Clone versus factory construction is too small, and the startup
  gate does not clear.
- Open only a diagnostic inventory for the exact observed boot closure. Record
  admission coverage, rejection reasons, native and material sizes, fallback
  needs, catalog installation, hook creation, dispatch setup, and unrelated
  boot compilation.
- Keep loader-integrated runtime AOT closed until that inventory establishes
  useful coverage and a written exact-generation publication contract exists.
- Keep one-process-many-VMs as the preferred memory topology. AOT does not
  remove the per-process runtime and allocator cost.

## Retained packets

The exact wall/resource packet is compressed because the uncompressed JSON
contains every raw loader and child record. Inspect it with:

```console
zstd -dc docs/perf/runs/aot-multivm-wall-resource-2026-08-02.json.zst \
  | jq .
```

The focused in-process counter packet remains plain JSON. The process-control
counter packet is compressed. Their file names are:

- `aot-multivm-wall-resource-2026-08-02.json.zst`;
- `aot-multivm-perf-focused-2026-08-02.json`; and
- `aot-multivm-perf-process-control-2026-08-02.json.zst`.

The packets retain exact executable, fixture, archive, manifest, object,
source-bundle, toolchain, and clean-tree identities. They also retain raw perf
file hashes, rotated samples, per-child tier counters, loader-population
digests, and the coordinator-separated resource records.
