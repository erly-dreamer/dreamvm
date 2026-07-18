# Advisory native-cost measurement

`scripts/native_cost_calibration.py` measures whether one eligible native
function's work is flat or grows over a maintainer-chosen input axis. It emits
reproducible evidence. It does not derive BEAM reductions, recommend a
descriptor cost, write a cost table, or change runtime accounting.

This is maintainer instrumentation, not a supported user command. The hidden
measurement subject exists so the script can invoke an exact linked shim. Run
it through the script rather than calling it directly.

## What can be measured

The script starts from the exact executable's `inspect native-costs --json`
census and fails closed unless every checked case binds all of these facts:

- the census semantic-inventory hash;
- the row's exact identity and semantic fingerprint;
- a stateless function authored with DREAM's `#[bif]` surface;
- default cost origin, normal scheduling, and descriptor-owned charging; and
- the `eligible-default-advisory` disposition.

Explicit costs, Rustler compatibility registrations, dirty functions,
split-owner or legacy registrations, process-aware functions, environment-
aware functions, and stale census rows are not measurement subjects. This
boundary prevents a physical-work observation from silently overriding an OTP
compatibility contract or timing a function without its required context.

Each case supplies one canonical ETF value containing the function's proper
argument list. The subject rejects the case if the ETF is non-canonical, has
the wrong arity, or if the function panics, raises, traps, yields, parks,
requests a callback, or reports body-owned reductions. Resources and invented
process or environment contexts are intentionally unsupported.

## Prepare checked cases

Build the executable to be measured and save its census:

```console
cargo build --release -p dreamvm-cli
target/release/dreamvm inspect native-costs --json > /tmp/native-cost-census.json
jq '.entries[] | select(.disposition == "eligible-default-advisory")' \
  /tmp/native-cost-census.json
```

Create a sidecar whose inventory hash, identity, and fingerprint are copied
verbatim from that census. Cases for one function and axis should include at
least three distinct `work_units` values. The ETF is a proper list of BEAM
arguments; for example, `836c0000000174000000006a` is the canonical ETF for a
one-argument list containing an empty map.

```json
{
  "schema_version": 1,
  "semantic_inventory_sha256": "<copy from the census>",
  "cases": [
    {
      "id": "empty-map",
      "identity": "<copy the complete census identity>",
      "fingerprint_sha256": "<copy the row fingerprint>",
      "axis": { "name": "map entries", "unit": "entry" },
      "work_units": 0,
      "args_etf_hex": "836c0000000174000000006a"
    }
  ]
}
```

The sidecar is deliberately hand-checked. Automatic sample synthesis would
need to understand semantic preconditions, resources, and worst-case paths;
this first slice does not pretend that Rust types supply those answers.

## Collect evidence

Linux `perf` must permit user-space instruction, cycle, and task-clock events.
Use the same release executable that supplied the sidecar fingerprints:

```console
scripts/native_cost_calibration.py \
  --executable target/release/dreamvm \
  --sidecar /tmp/native-cost-cases.json \
  > /tmp/native-cost-evidence.json
```

The collector hashes the executable after reading its census and again after
the final subject run. Both hashes must match the census executable hash. A
replacement or rebuild during collection invalidates the batch instead of
combining counters with stale subject provenance.

For each case, the script measures the target and an equal-arity raw-`Term`
no-op control at `N`, `2N`, and `4N` iterations. It alternates target/control
order, performs a fixed 64-call warmup inside each subject, fits instructions
against iteration count, and subtracts the control slope. At least three
rounds are required. The default is five.

`instructions:u` is the work observation. `cycles:u` and `task-clock:u` are
retained as diagnostics only. Hybrid-PMU instruction and cycle rows are
summed. An unavailable sibling-PMU row is ignored only when another PMU counted
the same logical event. A run is rejected if an event is entirely missing or
not counted, a counted row's running percentage is below 99%, the instruction
samples or per-round slopes exceed the selected noise threshold, an outcome
checksum changes, or the target slope is materially below its control.

## Read and preserve the result

The evidence packet records the census hash, exact executable hash and size,
pre/post immutability checks, entry fingerprints, census build runtime profile
and Rust target when available, sidecar digest, method parameters, raw counter
runs,
outcome checksums, fitted target and control slopes, and a digest over the
whole packet. Host provenance includes kernel and architecture, CPU model,
process affinity, `perf` version, and normalized `rustc -vV` details. Missing
build or tool provenance is an explicit unavailable record. Paths and
timestamps are not part of the evidence payload.

Grouped cases receive one of three advisory classifications:

- `flat`: body instructions stay within the configured relative range;
- `growing`: body instructions have a positive, stable fit against the named
  work axis; or
- `indeterminate`: the checked cases establish neither conclusion.

`recommended_descriptor_cost` is always `null`. Instructions are a useful
physical-work signal, but OTP reductions are a scheduler-semantic budget with
baseline calls, explicit consumption, continuation, and trap behavior. There
is no universal conversion from one to the other. A future cost policy must be
designed and differentially tested separately; this evidence must not be
installed as a runtime table.

The parser and reducer have canned tests that require no performance-counter
access:

```console
PYTHONDONTWRITEBYTECODE=1 python3 -m unittest \
  scripts/test_native_cost_calibration.py
```
