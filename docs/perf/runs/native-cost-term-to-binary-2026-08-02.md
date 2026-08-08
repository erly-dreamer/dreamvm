# Native cost observation for `erlang:term_to_binary/1`: 2026-08-02

This campaign isolates the encode half of the maintained ETF round-trip
workload. `erlang:term_to_binary/1` has strongly growing physical instruction
work over the reviewed proper-list cell sweep. The result does not replace,
recommend, or rewrite its explicit authoritative reduction policy.

## Subject and method

The checked sidecar binds exactly one stateless `erlang:term_to_binary/1`
census row and the term family `lists:duplicate(N, 256)` at 0, 64, 256, 1,024,
and 4,000 cells. Repeating the integer 256 avoids ETF byte-list compaction and
keeps proper-list cells as the single work axis. Pinned OTP 29.0.1 supplied the
exact result and outcome hashes for every case.

The accepted run pins the release executable and collector to CPU 0, uses
10,000 base iterations with 2x and 4x levels, interleaves five rounds, and
requires at most 2% instruction spread. Every hardware event ran at least 99%
of the time. The executable SHA-256 is
`ec1726de1039532f4fdbc5ba07356e60160774ba0c18e4fb261000ae0ab7284f`
and was verified before and after measurement.

## Result

| Proper-list cells | Body instructions per call |
| ---: | ---: |
| 0 | 852.823 |
| 64 | 19,903.937 |
| 256 | 68,344.518 |
| 1,024 | 259,093.896 |
| 4,000 | 998,334.209 |

The accepted full-range model is:

```text
body instructions = 3,360.225 + 248.826395 * proper-list cells
```

The fit has R squared `0.9999868238`. The independent 0 through 1,024-cell
sensitivity fit is 2,830.739 fixed instructions plus 250.648970 instructions
per cell, with R squared `0.9998339904`. Both fits clear the campaign's 0.99
gate. The close slopes and accepted sensitivity range make a single
large-point artifact unlikely, but this remains a bounded-range physical-work
characterization rather than a universal model.

Worst per-level instruction spread is 0.0101%, and worst across-round
instruction-slope spread is 0.3940%. The collector therefore classifies the
family as `growing`. Cycles and task clock remain diagnostic only; their worst
per-level spreads are 16.31% and 35.45%, respectively, so this packet makes no
latency claim.

The policy fields remain:

- policy disposition: `source-explicit-authoritative`;
- observation disposition: `advisory-physical-work-only`;
- recommendation status: `no-policy-recommendation`; and
- recommended descriptor cost: null.

This confirms that one constant descriptor does not describe the physical
encoding work. It does not establish a BEAM reduction value, make the native
body preemptible, or authorize an overlay. A policy change still requires
scheduler-semantics and fairness evidence plus explicit review.

## Retained packets

- `native-cost-term-to-binary-census-2026-08-02.json.zst` is the exact
  executable census.
- `native-cost-term-to-binary-sidecar-2026-08-02.json` is the checked input
  plan.
- `native-cost-term-to-binary-evidence-2026-08-02.json` is the accepted
  evidence packet.
- `native-cost-term-to-binary-oracle-verification-2026-08-02.json` records the
  pinned OTP oracle match.
- `native-cost-term-to-binary-verification-2026-08-02.json` records both fit
  gates and the accepted observational disposition.
- `native-cost-term-to-binary-diagnostic-2026-08-02.txt` is the diagnostic
  stream from the collector. It is zero bytes, and that is the evidence: the
  collector emitted no diagnostics. Keep the file. An empty artifact here
  records a clean run, while a missing one records nothing at all.

The evidence packet has file SHA-256
`b51b00220af94c8abb0453c00b154e94f16bd084bfd09710f934447be230be04`
and internal canonical evidence digest
`177cbe41360d5cd94fadce98dfb0645f50bef048f8205e5b0b6265a17adffd31`.
