# Generated AOT multi-VM measurement

This runbook measures which startup, loading, and compilation costs repeat
when several DREAM VMs live in one process. It covers an internal generated
AOT boundary. It does not make AOT a supported user workflow.

Use an on-disk Cargo target and session work directory outside the checkout
for reports, traces, counter files and build diagnostics. In the commands
below, `<external-work-dir>` means that session directory. Keep raw captures
there while useful; commit only concise sanitized findings and useful commands.

## Offline boot-closure inventory

Before extending the live measurement to a full boot closure, the maintainer
inventory command can project exactly what the current static compiler admits
from one observed successful boot population:

```console
cargo xtask boot-aot-inventory \
  --transcript <dream-json-load-transcript> \
  --runtime-manifest <reference-artifact.manifest> \
  --runtime-archive otp=<runtime.zip> \
  --application-archive app=<application.zip> \
  --output <external-work-dir>/boot-aot-inventory.json
```

Repeat `--runtime-archive NAME=PATH` and
`--application-archive NAME=PATH` in loader order. That order is retained as
provenance, but does not silently choose an overlay winner. Each published
module must occur in exactly one supplied `<app>/ebin/<module>.beam` archive
entry. A missing entry or duplicate across any archive is an error. The
runtime archive name-to-digest map must exactly equal the `RuntimeIdentity`
carried by the canonical reference manifest. Application archive identities
are recorded independently because they are not a `RuntimeIdentity` field.

The transcript must be JSON-lines tracing from one initial successful DREAM
load population through the explicit `AOT multi-VM ready boundary` marker.
The harness runs that diagnostic subject only through `ready` and rejects a
missing, duplicate, mismatched, or non-terminal marker. It therefore cannot
silently include a later application call. Each module appears exactly once
at the `module resolved`, `module prepared`, and `module generation published`
boundaries, all three populations match, and publication is `loaded`. The
archive entry's size and parsed module atom must match that observation. The
inventory re-parses and lowers those exact bytes with the real linked BIF
table and invokes the compiler's value-only `project_static_module_aot` seam.

The resulting schema-v1 packet records:

- transcript, reference-manifest, ordered archive, and runtime identities;
- `LoadedModuleInfo`, including the exact MD5 and optional `on_load` MFA;
- raw BEAM SHA-256 and every source function's admitted identity or typed
  rejection phase, reason, detail, source, and local dependency label;
- every generated definition's role, final object code size, material count,
  material byte size and identity, local contexts, and relocations;
- canonical external-call edges and exact instruction offsets from lowered IR;
  and
- per-module and population coverage ceilings, bytecode-fallback ceilings,
  generated code bytes, material bytes, and relocation counts.

`content_sha256` is the SHA-256 of compact canonical JSON with that field set
to JSON `null`. Repeating the command over identical inputs must reproduce the
same packet and hash.

This packet is deliberately offline. It neither loads nor publishes an AOT
artifact, and it supplies no runtime hook, catalog, or dispatch attribution.
Those observations require a later live measurement joined by exact module
and artifact identities. Do not infer that an admitted definition ran merely
because it appears in this inventory.

## Native text-artifact corpus packet

`cargo xtask native-text-corpus` turns a canonical observed boot plus named
BEAM populations into the representative, load-agnostic evidence used by the
selected inert P3 byte envelope. It reuses `boot-aot-inventory`'s exact
transcript, reference-manifest, archive, runtime-identity, and linked-ABI
resolver. Named BEAM roots and relative-path list files extend that population
without putting host paths in the packet.

```console
cargo xtask native-text-corpus \
  --population otp-ready-plus-apps \
  --transcript <external-work-dir>/otp-ready-loader.jsonl \
  --runtime-manifest <external-work-dir>/reference.manifest \
  --runtime-archive otp=<external-work-dir>/otp-runtime.zip \
  --application-archive app=<external-work-dir>/application.zip \
  --beam-root fixtures=crates/dreamvm-test-fixtures/fixtures \
  --beam-list product=<external-work-dir>/product-beams.list \
  --output <external-work-dir>/native-text-corpus.json
```

The command invokes a non-default, tool-only JIT adapter. It consumes one
exact `PreparedTextArtifactBuild`, emits the real object through the
diagnostic-only exact-size buffer, traverses the real P1 load and P2 seal,
copies pointer-free ledger and accounting values, and drops the final artifact
before returning. It does not clone or replan the prepared handoff and exports
no object, map, address, owner, store, binding, publication, or invocation
authority.

The self-hashed packet retains per-module raw and artifact identity, typed
terminals, declarations, exact actuals, slack, lifecycle accounting, failures,
and unavailable costs. Provenance includes a self-fingerprinted current
provider and ABI tuple, compiler and tool build identity, typed host support,
and target page size. The path-free build basis is exact only when source
revision and dirty state, rustc identity, Cargo profile, target, and the
complete relevant feature basis are available. Actuals retain protections,
requested and verified
alignment evidence, and cache, pipeline, source-map, and platform-unwind
dispositions. Every observation shape and applicable load, object, scratch,
final-owner, map, mapped-byte, relocation, and terminal-retirement equation is
validated before packet hashing. P1 failures carry exact created-map extents
and applied relocations. P2 failures carry exact draft-map extents and the full
planned relocation inventory. Late observation-join failures retain completed
safe actuals and lifecycle evidence; early joins carry no loader evidence.
Load-order and unique-artifact
aggregates contain checked lifecycle totals and conservation alongside checked
sums, maxima, and nearest-rank percentiles. The unique-key high-water is a
phase ledger whose conservative envelope adds prior retained bytes, the
current retained owner and mappings, and the current P1/P2 transient peak. A
required unique candidate without actuals, any saturated dependent accounting,
or unavailable build, host, or page evidence makes that result explicitly
unavailable. Exact duplicate parseable module generations are reported;
unparseable inputs are not grouped by raw digest. Differently hashed
generations with the same module identity, source-provenance drift,
normalized-path aliases, any symlink in a list or target path, and traversal
fail closed. Packet labels are printable and path-free. These counters and byte
extents do not require a quiet host.

The output buffer sees the exact serialized size before attempting its output
allocation. The focused feasibility case presents a 2,391-byte bound to the
2,392-byte `arith` object and receives a typed rejection with no output
allocation and no P1 load attempt. An exact 2,392-byte bound succeeds. This
proves only that a future object-output envelope can fail before allocating
the serialized buffer. It does not bound allocations Cranelift owns before
serialization.

The initial x86_64 Linux, 4,096-byte-page goldens are:

| Fixture | Source | Definitions | Rejected | Local bindings | Recipe members | Identity heap | Object |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| `arith` | 7 | 5 | 2 | 0 | 0 | 1,281 | 2,392 |
| `rec_mutual` | 17 | 19 | 4 | 13 | 13 | 4,143 | 23,296 |
| `sieve` | 5 | 2 | 3 | 1 | 1 | 734 | 2,040 |
| `jit_shared_callout_literals` | 9 | 5 | 4 | 3 | 2 | 1,333 | 6,464 |

| Fixture | Text mapped | Material mapped | Sealed metadata | Retained requested | P1 scratch | P2 scratch | Transient peak |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| `arith` | 4,096 | 0 | 2,092 | 6,188 | 1,336 | 1,456 | 3,728 |
| `rec_mutual` | 20,480 | 0 | 5,419 | 25,899 | 5,550 | 3,624 | 28,846 |
| `sieve` | 4,096 | 0 | 1,815 | 5,911 | 804 | 1,264 | 2,844 |
| `jit_shared_callout_literals` | 4,096 | 4,096 | 3,141 | 11,333 | 3,064 | 2,360 | 9,528 |

Each successful row records one load terminal, one draft and final-owner
terminal, and exact map and mapped-byte creation and retirement. Repeating an
observation produces the same pointer-free value. The all-rejected `d1c_stub`
fixture terminates before preparation or emission with three source entries
and three rejected entries. A deliberately corrupted object terminates at P1
and conserves its object owner without creating a map.

Run the focused evidence with:

```console
cargo test -p dreamvm-jit-cranelift --lib text_artifact_budget
```

These four rows and the committed small corpus golden do not select production
limits. The representative production-envelope run covers the complete pinned
OTP installation plus one generated application and selects fixed conservative
per-artifact declarations and VM-local aggregate byte reservations. The corpus
is sequential, so the in-flight and waiter limits are conservative admission
policy rather than measured facts. The exact population, compiler fallbacks,
unavailable dimensions, and selected values are recorded in
[the native-text production-envelope run](runs/native-text-production-envelope-2026-08-09.md).
RSS, allocator metadata, reference-count headers, page tables, kernel mapping
metadata, parser containers, seal-container spare capacity, and shared observer
allocation remain typed unavailable. The limits and checked arithmetic are
inert: there is no P3 owner, store, singleflight, production hook, P4 binding,
publication, or invocation path.

The harness assembles a production ejected project containing the committed
`rec_mutual.beam`, then replaces only the ejected main with a measurement
subject. It builds that subject twice:

- linked AOT keeps the generated static catalog and object link plan;
- matched fallback uses valid empty catalog and link-plan inputs while keeping
  the application archive, runtime archive, dependencies, release profile, and
  measurement main unchanged.

Interpreter and dynamic-JIT rows use the fallback executable. The interpreter
row does not register the leaf-JIT factory. The dynamic row does. The AOT row
uses the linked executable and registers the same factory.

## Smoke run

The default is deliberately small: one VM, the cloned bundle path, one wall
sample, and one perf repetition across minimal and OTP runtime profiles.

```console
just perf-aot-multivm
```

For a quick correctness and structure check without hardware counters or
procfs and loader diagnostics:

```console
python3 scripts/perf-aot-multivm.py \
  --vm-counts 1 \
  --bundle-strategies clone \
  --wall-repetitions 1 \
  --skip-perf \
  --skip-resources
```

The retained evidence run should explicitly request the intended population
and repetitions:

```console
python3 scripts/perf-aot-multivm.py \
  --vm-counts 1,2,8,20 \
  --bundle-strategies clone,factory \
  --process-topologies in-process,separate-sequential,separate-concurrent \
  --wall-repetitions 10 \
  --resource-repetitions 7 \
  --perf-repetitions 7 \
  --perf-phases ready,jit-trigger,warm-call \
  --report <external-work-dir>/aot-multivm.json
```

`--reuse-generated` reuses both copied measurement executables only when its
retained provenance manifest exactly matches the current revision, dirty
state, source inputs, generated catalog and archives, compiler, target,
profile, release CLI, and subject hashes. `--skip-cli-build` likewise requires
a matching provenance record written by an earlier harness-owned CLI build.
This prevents a current report from inheriting stale executable identities.
A custom
`--work-root` must resolve to a child of the worktree Cargo target's
`perf-aot-multivm` directory. The harness validates that ownership before any
recursive removal and rejects the ownership root itself, outside paths, and
symlink escapes.

## Exact Ready definition attribution

`--ready-native-definition RAW_BEAM_SHA256:ENTRY_LABEL:ROLE` replaces the
performance matrix with one held, in-process Ready capture. Select exactly one
execution mode, runtime profile, bundle strategy, process topology, and VM
count. The initial interface accepts `entry` and `fused-call`; every other
role fails before the subject starts.

The generated subject installs one process-wide `NativeBoundaryProbe` before
it constructs a runtime bundle or VM. Its selector combines the exact raw BEAM
SHA-256, entry label, and role with an impossible BEAM source offset and
impossible external target. The latter dimensions deliberately cannot match a
real site. The subject fails if any callsite or BIF-body phase count is nonzero.
It retains only definition-level static attempts, dynamic attempts, native
completions, native deoptimizations, and native resumes.

The terminal Ready trace marker and stdout subject record both carry the same
selector and snapshot. The harness joins them to the same PID, scenario,
counters, and elapsed boundary before writing a schema-v1 diagnostic report.
Normal matrix subjects, markers, and schema-v3 reports omit this optional
object entirely.

After the compiler-determinism fix and this harness change are integrated,
stage the nine exact selector rows as tab-separated name, raw digest, entry
label, and role fields. Run one fresh build followed by provenance-checked
reuse for the remaining rows:

```bash
selector_file=<external-work-dir>/otp-ready-native-definitions.tsv
report_root=<external-work-dir>/otp-ready-native-definitions
mkdir -p "$report_root"
first=1
while IFS=$'\t' read -r name raw_beam_sha256 entry_label role; do
  reuse=()
  if (( first == 0 )); then
    reuse=(--reuse-generated --skip-cli-build)
  fi
  python3 scripts/perf-aot-multivm.py \
    --execution-modes dynamic \
    --runtime-profiles otp \
    --bundle-strategies clone \
    --process-topologies in-process \
    --vm-counts 1 \
    --ready-native-definition \
      "${raw_beam_sha256}:${entry_label}:${role}" \
    --report "$report_root/${name}.json" \
    "${reuse[@]}"
  first=0
done < "$selector_file"
```

Do not infer an invocation count from diagnostic dump filenames. Repeated
compilations of one definition can replace the same file. The selected Ready
snapshot is the route-count authority; persisted CLIF or machine records are
identity and code evidence.

## Process and phase model

One subject process starts the selected number of VMs sequentially and retains
all of them until the terminal boundary. Every VM explicitly uses one online
scheduler. The JIT hook is scheduler-thread local and lazy, but this harness
does not yet observe hook construction or identity. Calls visit VMs in
round-robin order.
Repeated wall and resource samples rotate execution mode, runtime profile,
bundle strategy, process topology, and VM population order so the interpreter
and any one population do not permanently occupy the same measurement
position.

The bundle strategies have exact meanings:

- `clone` constructs one validated `RuntimeBundle`, then clones it for every
  VM;
- `factory` constructs a fresh application and runtime bundle for every VM.

The separate-process controls start N child processes with one VM and one
factory-built bundle in each child. There is no cross-process clone case. OS
sharing of executable and library pages is measured through proportional set
size instead. Two coordinator modes answer different questions:

- `separate-sequential` starts one child and waits for its ready boundary
  before starting the next. It then visits one child at a time for each call
  round. This is the fairness control for the in-process subject's sequential
  VM startup and round-robin calls.
- `separate-concurrent` launches every child before waiting for the ready
  population and broadcasts each call step before collecting replies. It is
  the operational simultaneous-start result, not a direct wall-time peer for
  sequential in-process startup.

The coordinator and every child use a versioned JSON-lines protocol. Children
cannot advance without the matching command. Calls one through seven preserve
the exact threshold ladder as distinct steps, so the sequential coordinator
runs child 0 through child N for each round instead of allowing one child to
run ahead. The population reaches a boundary only after every child has
acknowledged it. A malformed response, timeout, early exit, or wrong answer
terminates and reaps the whole child process group.

Every run records these cumulative boundaries:

- `ready`: every VM has returned from `Vm::start_blocking`;
- `first_call`: one `rec_mutual:mf(2)` call has completed on every VM;
- `pre_jit`: seven total `mf(2)` calls have completed on every VM;
- `jit_trigger`: the eighth `mf(2)` call has completed on every VM;
- `warm_call`: one `mf(20)` call has returned `6765` on every VM.

The subject flushes its JSON record and exits without dropping the VMs. This
keeps VM teardown out of cumulative phase subtraction. A held run waits after
the final JSON record so the parent can sample Linux procfs, then uses the same
exit boundary. Warm-call resource rows retain that existing terminal boundary.
Loader diagnostics use a separate held `ready` execution. Its report, ready
counter snapshot, resources, PID, and validated terminal marker stay beside
the transcript in `loader_runs`, so the loader population and boundary facts
come from one execution.

## Counter contract

The minimal and OTP profiles answer different questions.

The minimal profile contains the assembled application without OTP boot work.
It is the exact tier-certification lane. It fails unless:

- interpreter counters remain flat;
- AOT calls increase retained attempts and completions without inserting
  dynamic cache entries or completing dynamically;
- dynamic calls remain interpreted through call seven, then insert native
  entries and complete dynamically on call eight; and
- every VM returns the expected values through the warm call.

For a separate-process row, the same assertions apply independently to every
child before counters are aggregated. The report retains each child's delta
from its own ready snapshot and their population sum. A population total
cannot hide a child that used the wrong execution tier.

The OTP profile is the realistic startup and loading lane. Its counters are
observational only. Kernel and stdlib boot work can create the scheduler-local
hook and compile unrelated functions before `ready`; background work can also
advance process-global counters later. The report labels this limitation and
never treats an OTP counter delta as exact target identity. Correct answers and
loader populations remain hard gates.

## Evidence

The JSON report retains:

- the committed BEAM fixture identity, generated application and OTP runtime
  archive identities, byte sizes, and SHA-256 digests, with an explicit absent
  runtime archive for the minimal profile;
- the subject target triple and release profile;
- the clean first AOT subject build and incremental fallback subject build as
  separately labeled timings, plus exact executable inventories;
- ordered wall samples, cumulative subject timings, medians, and median
  absolute deviations;
- subject counter snapshots at every completed boundary;
- `instructions:u`, `cycles:u`, and `task-clock:u` cumulative perf rows;
- repeated process minor and major faults, RSS, PSS, peak RSS, and
  shared/private clean and dirty memory at the held warm boundary, with raw
  samples and robust summaries; and
- aggregated code-loader resolve, archive read, parse, lower, prepare, and
  publish diagnostics through the explicit ready marker, paired with the same
  execution's subject report, ready counters, and process resources.

Module populations and their digests must match across execution modes for
every runtime, bundle, and VM-count scenario. This is a hard gate, not an
observational comparison. OTP JIT counters remain observational and do not
tier-certify a particular function. Normal same-run loader joins do not supply
JIT-hook identity, per-hook catalog reconciliation, generation binding,
dispatch-slot, or typed runtime-fallback observations. The opt-in exact Ready
definition report adds attempt, completion, deoptimization, and resume
attribution for one durable definition. It still does not observe hook
construction, catalog reconciliation, generation binding, or dispatch-slot
state.

The perf parser rejects event runtime below 99 percent. Instruction counts
remain useful physical-work evidence under light host activity. Wall, cycle,
and memory conclusions require a quiet host and retained raw samples.

Separate-process memory is sampled while all children remain resident at the
terminal barrier. Summed child PSS is the population memory authority because
it apportions shared pages. Summed RSS and summed shared mappings are retained
as diagnostics and explicitly double-count shared pages. Private pages and
minor and major fault events are additive. Coordinator PSS, RSS, CPU time, and
faults are recorded separately and never added to the DREAM population.

Perf starts the coordinator itself as the measured command before it creates
children. Linux command-mode inheritance therefore covers the coordinator,
all child processes, and their scheduler threads. The harness never passes
`--no-inherit` and does not attach after startup, which would miss early work.
Coordinator work remains in the raw perf result because process creation and
protocol handling are part of the observed separate-process topology. The
separate resource record keeps coordinator evidence distinct so its scale is
visible without presenting noisy subtraction as an authoritative result.

Loader population matching remains an in-process hard gate. Separate-process
rows retain exact child counter and answer gates, but do not merge independent
child log files into a synthetic loader population.
