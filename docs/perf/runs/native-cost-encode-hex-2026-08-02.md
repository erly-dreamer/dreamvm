# Native cost observation for `binary:encode_hex/1`: 2026-08-02

This campaign demonstrates a bounded observational use of the native-cost
surface. `binary:encode_hex/1` has a strongly linear physical instruction cost
over the reviewed byte-size sweep. The result does not rewrite, recommend, or
replace its explicit authoritative reduction policy.

## Subject and method

The checked sidecar binds exactly one stateless `binary:encode_hex/1` census
row and deterministic binary inputs of 0, 64, 1,024, and 16,384 bytes. Every
case uses the `repeatable-side-effect-free` execution contract and the input
byte count as its physical-work axis.

The accepted run pins the release executable and collector to CPU 0, uses
10,000 base iterations with 2x and 4x levels, interleaves five rounds, and
requires at most 2% instruction spread. Every perf event ran at least 99% of
the time. The executable SHA-256 is
`eac8f583e102095fef56fd54464e1bd1b20bbc4c0759e6b0a484fe107dc8935d`
and was verified before and after measurement.

Two preliminary 1,000-base-iteration attempts were rejected before producing
evidence. Their terminal diagnostics reported across-round slope spreads of
2.26% with affinity across CPUs 0 through 7 and 3.49% on CPU 0, both above the
2% gate. Those diagnostics were not retained, so they are quality-control
history rather than part of the accepted packet. The 10,000-base run increases
the signal relative to fixed process and control work without weakening the
acceptance threshold.

## Result

| Input bytes | Body instructions per call |
| ---: | ---: |
| 0 | 657.801 |
| 64 | 2,207.223 |
| 1,024 | 24,428.134 |
| 16,384 | 382,448.228 |

The accepted linear model is:

```text
body instructions = 648.148 + 23.302930 * input bytes
```

The fit has R squared `0.9999998908`. Worst per-level instruction spread is
0.0132%, and worst across-round slope spread is 0.4171%. The collector
classifies the family as `growing` because it has a positive work-unit slope
and stable linear fit.

The policy fields remain:

- policy disposition: `source-explicit-authoritative`;
- observation disposition: `advisory-physical-work-only`;
- recommendation status: `no-policy-recommendation`; and
- recommended descriptor cost: null.

This is evidence that a constant descriptor charge does not describe physical
work. It is not evidence that DREAM should automatically mutate the reduction
charge. Any policy review still needs BEAM-semantic scheduling evidence and an
explicit human decision.

Cycles and task-clock are diagnostic only in this packet; their worst
per-level spreads are 19.3% and 29.0%. The four-point range also gives the
16 KiB case substantial leverage over the fit. Treat the slope as a bounded
physical-work characterization, not a universal latency or cost model. The
census lacks assembled-build provenance, although executable digest and size
are verified before and after measurement.

## Retained packets

- `native-cost-encode-hex-census-2026-08-02.json.zst` is the exact executable
  census.
- `native-cost-encode-hex-sidecar-2026-08-02.json` is the checked input plan.
- `native-cost-encode-hex-evidence-2026-08-02.json` is the accepted evidence
  packet.

The evidence packet has SHA-256
`e51d0cb21e3dd8ef9ed88443b14c00efbd1be7788a68f358154a69592a6785f1`
and internal canonical evidence digest
`322d514ba28872d98d9eaf4c25c754b79000ca8502c2abd2efe1e1a677751a9b`.
The compressed census can be inspected with `zstd -dc`.
