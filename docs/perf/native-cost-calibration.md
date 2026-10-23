# Advisory native-cost measurement

The current runtime refuses the standalone measurement subject: lexical BIF
callbacks need an actual process call context. The replaced raw shim engine
has been deleted. `inspect native-costs --json` still reports declarations.
The procedure and results below preserve historical measurement evidence;
they do not authorize recreating a raw callback engine.

Keep temporary census, case and measurement files in an on-disk working
directory outside the checkout. These files can include host diagnostics;
retain them only while useful for analysis. Commit a concise sanitized finding
with the relevant command, settings and limits, following the
[performance policy](../stewardship/performance.md).

`scripts/native_cost_calibration.py` measures whether one observable native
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
- a constant model, normal scheduling, descriptor-owned charging, and no
  capability; and
- either a source default or a source-explicit policy disposition.

Source-explicit policy stays authoritative even when its physical work is
observed. Rustler compatibility registrations, dirty functions, dynamic cost
callbacks, split-owner or legacy registrations, process-aware functions,
environment-aware functions, capability-bearing entries, and stale census rows
are not measurement subjects. This boundary prevents an observation from
timing a function without its required context. The evidence format separately
records policy and observation dispositions, so measurement cannot look like
permission to replace a source declaration.

Each case supplies one canonical ETF value containing the function's proper
argument list and declares `repeatable-side-effect-free`. This is a reviewed
maintainer contract: the subject will invoke the same entry and arguments many
times without setup or teardown. The subject rejects the case if the ETF is
non-canonical, has the wrong arity, or if the function panics, raises, traps,
yields, parks, requests a callback, or reports body-owned reductions. Resources
and invented process or environment contexts are intentionally unsupported.

## Prepare checked cases

Build the executable to be measured and save its census:

```console
cargo build --release -p dreamvm-cli
target/release/dreamvm inspect native-costs --json > /tmp/native-cost-census.json
jq '.entries[] | select(.pole == "stateless") \
  | select(.evaluated_shape == "constant") \
  | select(.schedule == "normal" and .charge_owner == "descriptor") \
  | select(.capability == null) \
  | select(.disposition == "eligible-default-advisory" \
        or .disposition == "source-explicit-authoritative")' \
  /tmp/native-cost-census.json
```

Create a sidecar whose inventory hash, identity, and fingerprint are copied
verbatim from that census. Cases for one function and axis should include at
least three distinct `work_units` values. The ETF is a proper list of BEAM
arguments; for example, `836c0000000174000000006a` is the canonical ETF for a
one-argument list containing an empty map.

```json
{
  "schema_version": 2,
  "semantic_inventory_sha256": "<copy from the census>",
  "cases": [
    {
      "id": "empty-map",
      "identity": "<copy the complete census identity>",
      "fingerprint_sha256": "<copy the row fingerprint>",
      "execution_contract": "repeatable-side-effect-free",
      "axis": { "name": "map entries", "unit": "entry" },
      "work_units": 0,
      "args_etf_hex": "836c0000000174000000006a"
    }
  ]
}
```

The sidecar is deliberately hand-checked. The execution contract is a review
assertion rather than inferred purity. Automatic sample synthesis would need
to understand semantic preconditions, resources, side effects, and worst-case
paths; this slice does not pretend that Rust types supply those answers.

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

Each evidence row copies the census's `policy_disposition` and separately
records `observation_disposition` as `advisory-physical-work-only`.
`recommended_descriptor_cost` is always `null`, and `recommendation_status` is
`no-policy-recommendation`. Instructions are a useful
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

## `binary:encode_hex/1` observational campaign

This prepared native-cost campaign observes the existing explicit
`binary:encode_hex/1` policy. It does not review or replace that policy. The
bounded preparer selects exactly the stateless DREAM BIF row from the saved
census and requires its explicit authoritative disposition, normal schedule,
descriptor charge ownership, and absent capability. It produces canonical ETF
for binary inputs of 0, 64, 1,024, and 16,384 bytes. The largest target call
allocates a 32 KiB result; with the collector defaults, the largest subject run
performs 4,000 calls.

Prepare the release executable, census, and checked sidecar before quieting the
host. Resolve the Cargo target through metadata so the same commands work with
the repository's per-worktree target isolation:

```console
CARGO_TARGET=$(cargo metadata --no-deps --format-version 1 \
  | python3 -c 'import json,sys; print(json.load(sys.stdin)["target_directory"])')
CAMPAIGN_DIR="${PERF_WORK_DIR:?set an external working directory}/encode-hex-1"
DREAMVM_BIN="$CARGO_TARGET/release/dreamvm"
mkdir -p "$CAMPAIGN_DIR"

cargo build --release -p dreamvm-cli
"$DREAMVM_BIN" inspect native-costs --json \
  > "$CAMPAIGN_DIR/census.json"
python3 scripts/native_cost_encode_hex_campaign.py \
  --census "$CAMPAIGN_DIR/census.json" \
  > "$CAMPAIGN_DIR/sidecar.json"
```

Do not rebuild or replace the executable after saving the census. Wait until
other agents and builds have stopped. The following process check must print no
workloads, and the ordinary quiet-host checks still apply:

```console
pgrep -af '([c]argo|[r]ustc|[p]erf|[d]reamvm|native_cost_calibration.py)' || true
uptime
```

On this measurement host, CPUs 0 through 7 are separate homogeneous physical
cores. Verify that topology with `lscpu -e` on another host before changing the
affinity. Then collect the retained packet with every method parameter
explicit:

```console
taskset -c 0-7 python3 scripts/native_cost_calibration.py \
  --executable "$DREAMVM_BIN" \
  --sidecar "$CAMPAIGN_DIR/sidecar.json" \
  --base-iterations 1000 \
  --rounds 5 \
  --noise-threshold 0.02 \
  > "$CAMPAIGN_DIR/evidence.json"
```

The collector rereads the executable census, validates every generated case,
and verifies the executable digest before and after the campaign. Keep the
census, case definitions and diagnostics together outside the checkout while
they are useful for analysis. A noise
rejection is not evidence for either classification; rerun the complete
campaign on a quiet host. The evidence must retain
`source-explicit-authoritative`, `advisory-physical-work-only`, a null
`recommended_descriptor_cost`, and `no-policy-recommendation`.

The preparer and collector have a combined no-perf focused check:

```console
PYTHONDONTWRITEBYTECODE=1 python3 -m unittest \
  scripts/test_native_cost_calibration.py \
  scripts/test_native_cost_encode_hex_campaign.py
```

## `erlang:term_to_binary/1` observational campaign

The first retained run of this campaign is recorded in
[native-cost-term-to-binary-2026-08-02.md](runs/native-cost-term-to-binary-2026-08-02.md).
It is accepted observational evidence and leaves the explicit source cost
unchanged. The commands below remain the reproduction procedure.

This bounded campaign isolates the encode half of the maintained ETF
round-trip workload. It observes `erlang:term_to_binary/1` over proper lists;
it does not attribute the broad row's decode, checksum, Erlang loop, proplist,
bignum, binary-leaf, or VM-tier work. The source's explicit descriptor cost of
1 remains authoritative. OTP's `erts/emulator/beam/external.c` keeps the
ordinary fast-path baseline separate from context-owned encode work, so a
physical instruction slope is not permission to change reductions.

The exact term family is `lists:duplicate(N, 256)` at 0, 64, 256, 1,024, and
4,000 proper-list cells. Repeating one fixed `INTEGER_EXT` value avoids both a
representation transition and ETF's byte-list `STRING_EXT` compaction along
the work axis, while the largest case reaches the deep-list component of
`subsys_etf`. Its raw `term_to_binary` result is 20,007 bytes. The largest
subject process performs 40,000 calls, and the complete campaign starts 150
interleaved perf subjects.

The checked oracle records exact result and outcome hashes from OTP 29.0.1.
Create the campaign directory and verify the oracle before preparing the
release subject:

```console
CARGO_TARGET=$(cargo metadata --no-deps --format-version 1 \
  | python3 -c 'import json,sys; print(json.load(sys.stdin)["target_directory"])')
CAMPAIGN_DIR="${PERF_WORK_DIR:?set an external working directory}/term-to-binary-1"
DREAMVM_BIN="$CARGO_TARGET/release/dreamvm"
CAMPAIGN_ORACLE=scripts/fixtures/native-cost-term-to-binary-oracle.json
mkdir -p "$CAMPAIGN_DIR"

python3 scripts/native_cost_term_to_binary_campaign.py verify-otp \
  --oracle "$CAMPAIGN_ORACLE" \
  --erl "$(mise which erl)" \
  > "$CAMPAIGN_DIR/oracle-verification.json"
```

Then build and bind the exact release executable. The preparer rejects any
drift from a stateless, normal, descriptor-owned, capability-free DREAM BIF
with literal and evaluated cost 1 and `source-explicit-authoritative`
disposition:

```console
cargo build --release -p dreamvm-cli
"$DREAMVM_BIN" inspect native-costs --json \
  > "$CAMPAIGN_DIR/census.json"
python3 scripts/native_cost_term_to_binary_campaign.py prepare \
  --census "$CAMPAIGN_DIR/census.json" \
  --oracle "$CAMPAIGN_ORACLE" \
  > "$CAMPAIGN_DIR/sidecar.json"
```

Do not rebuild or replace the executable after saving the census. Wait for a
quiet host and confirm that CPU 0 is an appropriate physical core:

```console
pgrep -af '([c]argo|[r]ustc|[p]erf|[d]reamvm|native_cost_calibration.py)' || true
lscpu -e
uptime
```

The retained attempt starts at 10,000 calls because the earlier encode-hex
campaign showed that 1,000 calls did not separate small-call slopes reliably
from fixed process and control work. Keep the 2% gate and pin the complete
collector to CPU 0:

```console
timeout 30m taskset -c 0 python3 scripts/native_cost_calibration.py \
  --executable "$DREAMVM_BIN" \
  --sidecar "$CAMPAIGN_DIR/sidecar.json" \
  --base-iterations 10000 \
  --rounds 5 \
  --noise-threshold 0.02 \
  > "$CAMPAIGN_DIR/evidence.candidate.json" \
  2> "$CAMPAIGN_DIR/diagnostic.txt"
```

Do not rename the candidate packet until the campaign verifier accepts it:

```console
python3 scripts/native_cost_term_to_binary_campaign.py verify \
  --census "$CAMPAIGN_DIR/census.json" \
  --sidecar "$CAMPAIGN_DIR/sidecar.json" \
  --evidence "$CAMPAIGN_DIR/evidence.candidate.json" \
  --oracle "$CAMPAIGN_ORACLE" \
  > "$CAMPAIGN_DIR/verification.json"
mv "$CAMPAIGN_DIR/evidence.candidate.json" \
  "$CAMPAIGN_DIR/evidence.json"
```

In addition to the collector's exact executable, counter, outcome, and 2%
instruction-stability gates, verification requires the recorded OTP outcome
for every case, CPU 0 affinity, a positive full-range affine fit with R squared
at least 0.99, and the same positive 0.99 gate over the 0 through 1,024-cell
sensitivity range. A sensitivity rejection may indicate a threshold or second
axis. Preserve it as a diagnostic; do not tune the cases after seeing the
result or present the full-range line as a universal model.

Stop without retained evidence on an oracle mismatch, census or executable
drift, collector rejection, 30-minute timeout, or a second quiet CPU 0 noise
rejection. An accepted flat or indeterminate collector result also ends this
affine campaign honestly; it is not a reason to weaken the verification gate.
Instructions are the classification signal. Cycles and task-clock remain
diagnostic only.

Keep census, case definitions, oracle checks and diagnostics together in the
external session directory while useful; do not commit compressed captures. The evidence and summary
must retain `source-explicit-authoritative`,
`advisory-physical-work-only`, a null `recommended_descriptor_cost`, and
`no-policy-recommendation`. They do not authorize a source edit, overlay,
generated row, or instruction-to-reduction conversion.

The preparer, oracle, verifier, and collector have a combined no-perf focused
check:

```console
PYTHONDONTWRITEBYTECODE=1 python3 -m unittest \
  scripts/test_native_cost_calibration.py \
  scripts/test_native_cost_term_to_binary_campaign.py
```

## First policy review: CRC32 required bounded execution first

The first concrete family reviewed for a growing cost model was
`erlang:crc32/1,2`. It is a useful example of why measured work and scheduler
policy must remain separate.

At first glance it looks close to ideal: both functions run on a normal
scheduler, declare an explicit cost of 10, and do work that grows with the
total byte length of their iodata argument. Restricting evidence inputs to one
flat binary would give the calibrator an unambiguous byte axis without
inventing a size measure for nested lists. The public argument is still a raw
`Term`, rather than a bounded typed codec argument, so the family does not meet
that preferred admission shape.

The pinned OTP source makes an affine descriptor insufficient. DREAM now
implements the missing bounded behavior:

| Boundary | OTP 29 | DREAM |
| --- | --- | --- |
| Work per reduction | 10 bytes (`BYTES_PER_REDUCTION`) | 10 bytes |
| Work per scheduler turn | At most `10 * CONTEXT_REDS` bytes | At most 40,000 bytes for a 4,000-reduction slice |
| Remaining input | Traps to `crc32/2` after exhausting the turn | Resumes a checksum-specific continuation |
| Current declared owner | Body and continuation cooperate | Continuation owns byte work; explicit descriptor baseline remains 10 |

The exact OTP anchors are
`erts/emulator/beam/erl_bif_chksum.c::{BYTES_PER_REDUCTION,
CHUNK_PER_SCHEDULE,do_chksum,crc32_1,crc32_2}`: `do_chksum` returns the
unprocessed tail, both entry points call `BUMP_REDS(res /
BYTES_PER_REDUCTION)`, and remaining input causes `BUMP_ALL_REDS` followed by
a trap to `crc32/2`. DREAM's anchors are
`dreamvm-bif-erlang/src/checksum.rs::{bif_crc32_1,bif_crc32_2,
Crc32Continuation}`. The continuation walks nested iodata without flattening
the whole value, retains unfinished terms and a partial binary as roots, and
charges each completed slice. It stages list bytes in a fixed buffer so byte
lists do not pay one hasher call per element.

Before this continuation existed, charging an affine cost around the
synchronous body would have improved the eventual reduction count but not
restored fairness. That is why the family was rejected as the first affine row
and the bounded continuation was implemented instead.

The acceptance fixture now runs unchanged on pinned OTP and DREAM. With one
scheduler it compares flat, nested, and seeded results, a `badarg` reached
after a full first slice, and nonzero sibling progress during a checksum larger
than 40,000 bytes. Direct tests separately pin the exact slice boundary, root
rewriting, retained binary allocation, and mixed list/binary order.

This does not authorize an affine overlay row. The source still declares its
explicit baseline cost of 10 and marks continuation ownership; reviewing that
baseline is separate from the byte-work policy and from instruction-count
measurement.
