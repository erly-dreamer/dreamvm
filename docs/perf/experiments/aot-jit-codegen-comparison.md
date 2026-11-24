# AOT/JIT code-generation comparison

- **Lever**: use a completed deterministic AOT object and manifest as an
  offline view of shared lowering and backend output, then add a live JIT view
  only when a named optimization question requires it.
- **Status**: completed first maintainer diagnostic loop; matched capture,
  inspection, profile attribution, and a negative optimization-transfer result
  exist. No AOT user workflow exists.
- **Current state**: deterministic complete-module objects and manifests,
  generated static linking, exact runtime registration, and retained execution
  exist for the baseline target. `capture-native-code` now produces matched,
  source-attributed static and finalized-live records for one exact Entry
  definition. The first profile-selected subject rejects a local shared-codegen
  change and routes its residual to the runtime helper and term boundary.
  Further subjects are demand-led rather than required to complete this tool.
- **Safe/unsafe**: object and metadata inspection is safe and offline. Reading
  finalized JIT bytes and executing them remain inside the existing
  `dreamvm-jit-cranelift/unsafe-jit` boundary.

This note defines the diagnostic portion of the [AOT
compiler](../../design/native/aot-compilation.md). It remains maintainer-only
and opt-in. It does not create a stable telemetry API or make AOT a supported
user capability.

## Outcome and opportunity

A deterministic per-module object gives maintainers a stable file they can
inspect without warming a scheduler or retaining executable JIT memory.
Together with the artifact manifest and the planned diagnostic sidecar, it can
answer focused questions such as:

- which typed native definitions were admitted for one exact `.beam`
  generation, and which local-call edges and catalog entries they own;
- whether a lowering change removed a guard, helper call, spill, branch, or
  materialization on the intended definition;
- how much text and relocation data each definition role contributes;
- whether a compiler or flag change altered CLIF, instruction selection,
  register allocation, or only object packaging; and
- whether AOT's required PIC, frame-pointer, and non-colocated-libcall policy
  creates a code-generation trade-off worth measuring against the live JIT.

This is an introspection aid, not an assertion that AOT and JIT machine bytes
should match. ADR 0038 permits the arena-local JIT to retain a different
relocation and code model from the baseline AOT object. The products share
lowering; they do not necessarily share final encodings.

C BEAM remains the semantic oracle and external performance comparison. Its
assembly is optional hypothesis material, not a code-generation target. The
purpose of this workflow is to understand and improve DREAM's own generated
code.

## Current boundary

The landed seam performs the first paired comparison:

- `ArtifactModulePlan` retains the complete `PersistentArtifactKey`, orders a
  closed value-only definition graph, and identifies each definition by BEAM
  entry label plus `NativeFunctionRole`;
- `ArtifactFunctionSymbol` namespaces that identity with the complete artifact
  digest, yielding a deterministic linker name;
- every definition carries an explicit value-only recipe for its ordinary,
  specialized, SCC, fused, tail, or wrapper lowering shape;
- every current JIT body and wrapper submits completed CLIF through the same
  backend-neutral definition function; and
- compile-scoped observers retain dense BEAM and synthetic source attribution,
  semantic lowering decisions, completed CLIF, VCode, exact bytes, frame data,
  relocations, and final placement without changing ordinary compilation; and
- `cargo xtask capture-native-code` strictly loads one raw module, derives a
  current key from a reference runtime identity, compiles one exact Entry
  through static and live producers, verifies the shared evidence or one exact
  static-rejection/live-definition route, and persists both canonical `.ndg`
  records. Its matched-definition certificate exposes canonical CLIF,
  source-table, semantic-decision, and runtime-helper equality as separate
  dimensions. Its boundary-route certificate exposes the external call's BEAM
  offset and MFA, live dispatch-slot lowering, interpreter-trampoline fallback,
  and static-table BIF dispatch. Helper calls carry stable catalog ordinals and
  exact source attribution; static, live, and comparison identities must also
  share the helper ABI fingerprint.

The complete object emitter consumes every current recipe family and retains
per-definition code sizes, materials, local contexts, and relocations in the
manifest. The diagnostic records add the evidence intentionally excluded from
that runtime manifest. The bounded limitations are:

- the artifact planner retains only rejected entry labels, not exact rejection
  reasons;
- the first orchestration command accepts only the Entry role and does not yet
  construct roots for tail, fused, or wrapper definitions;
- rejection capture currently covers exact Entry-level external-call admission;
  other planner rejection families remain outside the orchestration command;
  and
- the first completed experiment ends at the required negative result, so no
  candidate compiler edit proceeds to an A/B optimization measurement.

## First completed experiment

The binary-parse attribution run (2026-08-01; historical log retained in Git
history) selected one exact `subsys_binparse:walk/2` Entry definition from a
quiet-host profile, captured its retained-static and finalized-live records,
proved shared lowering, and verified execution through both named symbols. Note:
pre-Wave-6 `dreamvm-jit-cranelift` references in this historical note map onto
`dreamvm-core-jit` today.
0.65% of AOT samples and 1.22% of JIT samples. Removing the whole body would
not clear the two-percent opportunity gate, and the earlier same-binary
type-fact experiment is neutral at -0.0030% instructions.

The result rejects a new guard or type-fact consumer for this definition. It
routes the larger cost to bit-match context and term ownership below
`shim_bs_match`, where a future feature-sized helper and representation design
could benefit both native tiers. This negative result completes the first
optimization-transfer loop without inventing a compiler change merely to
demonstrate the tooling.

## Optimization-transfer boundary

The two tiers do not need one owner for every planning input. The live JIT owns
hotness, runtime root selection, per-hook caches, and benchmark-only controls.
AOT owns exhaustive build roots and a fixed reproducible artifact policy. The
shared contract begins once a root and policy are selected:

| Layer | Transfer expectation |
| --- | --- |
| Canonical graph closure, definition roles, recipes, type lattice, helper ABI, materialization, guards, and CLIF lowering | Shared changes should reach both AOT and JIT. |
| Admission and inlining policy | Compare only under matched policy; JIT hotness and diagnostic controls may deliberately select a different graph. |
| Cranelift target flags, relocation and code model, object sections, linking, JIT memory placement, and publication | Backend-specific; measure separately and do not infer transfer. |
| Scheduler, mailbox, GC, term allocation, interpreter fallback, and unsupported native coverage | Outside local code generation; route the finding to the owning subsystem. |

The implementation currently has separate live-JIT planning and
`ArtifactModulePlanner` orchestration. The first sharing proof should expose
and compare their canonical definition and decision projections under a
matched policy. Refactor them to consume one backend-neutral lowered-definition
set only where that removes duplicated graph, recipe, or lowering decisions;
do not force JIT hotness or AOT reproducibility into the other tier.

## Exact reproducible comparison contract

One record covers one optimization question, one exact raw source identity,
one typed native definition, and one candidate change. A broad dump of every
module is not an experiment.

### Subject identity

Record all of the following before comparing output:

1. The exact `.beam` bytes and their loader-owned `RawBeamSha256`.
2. The human-readable module/function/arity, the BEAM entry label, and the
   `NativeFunctionRole`. MFA is navigation metadata; entry label plus role is
   the definition identity.
3. The complete canonical `PersistentArtifactKey` bytes and digest, not only a
   hand-written summary. Decode or accompany them with:
   - native ABI, manifest, lowering, helper, dispatch, admission, deopt,
     continuation, and cost schema versions;
   - compiler backend, exact version, and ordered shared flags;
   - target triple, object format, endianness, pointer width, CPU profile, and
     ordered ISA flags;
   - optimization level, calling convention, relocation model, code model,
     frame-pointer, unwind, function-section, and libcall-colocation policy;
   - OTP release, runtime profile, ordered runtime-archive hashes, features,
     capabilities, helper-ABI fingerprint, and BIF-ABI fingerprint.
4. The deterministic artifact symbol, catalog visibility, ordered local
   contexts, and any planner rejection reason.

A JIT `FuncId`, sanitized MFA filename, process address, or process-unique JIT
symbol is not a durable join key. The paired capture must map those live values
back to the raw source identity and `NativeFunctionIdentity` above.

### Inputs, commands, and outputs

The experiment record must preserve the exact source-tree identity, lockfile,
build profile, feature/capability set, emitter command, workload command, and
tool versions. Record `rustc -vV` and the versions of the object-inspection
tools. Hash the input, manifest, object, and every retained dump.

The initial x86_64 Linux ELF capture is an invocable maintainer command. The
reference manifest contributes only its exact `RuntimeIdentity`; the command
recomputes compiler, schema, target, and codegen policy from the current tree
and the exact raw BEAM input.

```console
cargo xtask capture-native-code module.beam \
  --runtime-manifest reference.manifest \
  --entry-label <exact-entry-label> \
  --role entry \
  --output <absent-or-empty-directory>

sha256sum -- module.beam <output-directory>/*.ndg
```

The command refuses a populated output directory and persists nothing until
both producers return exactly one definition record with matching source and
definition identity, MFA navigation, backend family, comparison key, recipe,
source table, semantic decisions, canonical completed CLIF, and Cranelift
version. It also rejects a reference runtime whose helper or BIF ABI fingerprint
does not match the inventories linked into the capture executable. Static PIC
policy, live host ISA policy, placement, relocations, and final bytes may differ
and remain visible. Repeat the capture into a second empty directory when exact
producer reproducibility is part of the question. Keep useful raw record sets
and digests in a working directory outside the repository. Each `.ndg` publication is atomic, but the two-file
capture is not a transactional filesystem pair. An I/O failure may leave the
first valid record in the otherwise dedicated directory; do not treat that
partial output as a comparison pair, and retry into a new empty directory
after fixing the failure.

One independently versioned diagnostic record can be inspected with exact
definition selectors:

```console
cargo xtask inspect-native-code definition.ndg \
  --artifact-digest <exact-artifact-or-comparison-sha256> \
  --entry-label <exact-entry-label> \
  --role <exact-native-role> \
  --objdump <exact-gnu-compatible-objdump>
```

Omit `--artifact-digest` only when the strict record has neither a static
product digest nor a live comparison key. The command rejects extra, missing,
or mismatched selectors before disassembly. Its raw-binary disassembly uses a
fixed zero address and retains the selected tool's complete version output.
The default tool is `objdump`; use `--objdump` to pin an experiment tool.
MFA text appears only as navigation and does not select a definition.

The maintainer capture command persists records only through an explicitly
created diagnostic directory after its matched-pair checks pass. The storage
name is fixed ASCII derived from the diagnostic schema, exact raw-BEAM source,
live or static product, producer fingerprint, artifact or live comparison
identity, entry label, and definition role. Rejections occupy a distinct
role-free namespace. The writer completes
and syncs a create-new temporary file in the same directory, then atomically
creates the final `.ndg` name without replacement. Repeating the exact payload
is idempotent. A different payload or non-file under the same identity is an
error, and no final path exposes partial bytes. On the baseline Linux
filesystem, the writer removes the temporary link and fsyncs the directory
before success. An identical retry repeats the directory sync after any
post-link sync failure. The storage contract does not alter the runtime
manifest, native ABI, or artifact identity.

### Valid pairings

Compare only outputs that name the same raw BEAM digest and typed definition.
Then classify the question before reading a diff:

- **Shared-lowering question**: require the same lowering/admission/cost schema
  and the same explicit definition recipe. Compare canonical completed CLIF.
- **Backend/codegen question**: require the same Cranelift version and list
  every target, ISA, and codegen-policy difference. AOT PIC versus JIT-local
  relocation is an explanatory axis, not noise to normalize away.
- **Candidate A/B**: change one named lever. Rebuild both sides from the same
  source input and re-establish their provenance; do not compare a fresh
  candidate with an old unkeyed dump.
- **Dynamic performance question**: use the static diff only to state the
  mechanism. A keep/reject verdict also needs native activation, correctness,
  counters, and interleaved wall-clock evidence from the existing performance
  rigs.

## Stable evidence and compiler-version evidence

The diagnostic sidecar is versioned independently from the runtime manifest
and native ABI. It has two deliberately different comparison levels:

- Exact completed CLIF, VCode, machine bytes, source ranges, and relocations
  are reproducibility evidence only when the complete persistent artifact key
  matches, including the Cranelift version, flags, target, and codegen policy.
- Definition identity, emission recipe, admission or rejection reason,
  available and consumed facts, emitted or elided guards, helper calls,
  materializations, and semantic exit paths form the stable decision record.
  A compiler upgrade may be compared through those versioned concepts, but it
  requires fresh structural and dynamic baselines.

Ordinary CI should validate deterministic capture and AOT/JIT shared-lowering
equivalence under one compiler identity. It should not carry golden assembly
or fail merely because a deliberate Cranelift upgrade selects different
instructions or registers.

## Source attribution and code layout

Each CLIF instruction emitted for a BEAM operation receives that operation's
original instruction offset as a Cranelift `SourceLoc`. Compiler-generated
instructions use explicit synthetic classes for entry and wrapper setup,
guards, reduction accounting, yields, errors, deoptimization, and material or
context plumbing. The compiled-code observer retains the resulting
machine-offset ranges, VCode when requested, code bytes, frame layout, and
relocations before DREAM clears the context.

Cold layout is an optimization decision, not merely diagnostic decoration.
Error and deopt blocks are candidates only after their source attribution is
correct. Yield blocks are not cold by default because long-running BEAM loops
reach them deliberately. Any `set_cold_block` change needs a named workload,
native activation proof, and dynamic evidence.

## Type and specialization evidence

The diagnostic record distinguishes three evidence classes:

1. **Verified bytecode facts.** Loader or lowering analysis proves the fact
   from the exact raw BEAM source. These facts may remove redundant checks when
   the proof remains valid at every entry and merge.
2. **Exact-generation facts.** Assembly or whole-module analysis proves a fact
   only for one committed generation and its guarded call edges. The artifact
   and dispatch generation guards bound its use; reload never inherits it
   implicitly.
3. **Observed profile hints.** Runtime observations may select a guarded
   specialization, but a miss must replay correctly. The profile identity and
   collection policy become artifact provenance whenever they can alter
   persistent AOT output.

Language-provided or application-level metadata that has not been verified
against bytecode is a hint, not proof. It cannot remove a semantic check.
Initially, profile-derived specializations stay keyed to one exact raw-BEAM
generation; cross-generation profile transfer needs a separate measured and
correctness-reviewed design.

## What offline artifacts can and cannot prove

| Conclusion | Offline object + manifest | Live JIT required |
|---|---|---|
| Artifact determinism, symbol stability, admitted definition graph | Yes | No |
| AOT section size, symbol size, relocations, imports, and static instruction shape | Yes | No |
| Shared CLIF changed for the same keyed definition and recipe | Yes, when the emitter retains the CLIF digest/view | No |
| The live JIT emitted these exact machine bytes | No | Yes |
| JIT warmup, admission controls, compile latency, cache behavior, or publication | No | Yes |
| Native activation, deoptimization, yield, invalidation, and reload behavior | No | Yes |
| Executed-path instruction counts, cycles, branch misses, and wall time | No | Yes |
| AOT execution correctness or performance | No | A linked AOT run, not merely JIT |

Offline disassembly can support a static path budget. It cannot establish branch frequency,
cache behavior, scheduler effects, or a speedup by itself.

## Minimal staged tooling ladder

Advance only as far as the current optimization question needs:

1. **Manual offline inspection.** Retain the current object and manifest and
   use `sha256sum`, `readelf`, and `objdump` for an immediate focused question.
2. **One-definition extraction.** Use `capture-native-code` for one exact Entry
   label and inspect either resulting record with `inspect-native-code`.
3. **Paired live capture.** The same capture command maps the finalized live
   definition to the exact raw-source, typed-definition, comparison-key,
   source-attribution, and shared-lowering evidence of the static side. Keep
   this opt-in maintainer path outside runtime telemetry.
4. **Optimization-transfer proof.** Use the existing focused correctness tests,
   activation assertions, counter scripts, and quiet-host runbook to test the
   mechanism suggested by the static diff in both AOT and JIT. Record a
   negative result when the measured cost belongs to runtime, scheduler,
   allocation, or native coverage instead. The first binary-parse loop records
   that negative result and routes it to runtime helper and term ownership.

No stage calls for a database, background collector, web UI, generalized query
language, long-term dump registry, or cross-host observability service.

## Experiment questions and metrics

A valid record starts with a question whose answer can change code or close a
lead. Examples include:

- Did a named lowering change remove the expected hot-path instruction or
  helper call without adding spills or branches elsewhere?
- Does AOT's PIC/non-colocated-libcall policy add a measurable call or load
  sequence relative to an otherwise matched live JIT definition?
- Did a Cranelift upgrade change register allocation, code size, or static hot-
  path instruction count for the named definition?
- Which definition role accounts for an object-size increase, and is it
  callable catalog text or an internal shared body?
- Are two identical emissions byte-for-byte stable, with the same symbols,
  section layout, relocations, and manifest graph?

Select the first transfer-proof workload by profile attribution, not solely by
its DREAM-to-OTP ratio. For example, the current ordinary `call_ext` row retires
more instructions than OTP but fewer cycles, so instruction count alone does
not make it a speed priority. Ring and `gen_server` remain dominated by process
and term machinery. A useful first subject must both execute an admitted native
definition and place meaningful samples or counters inside the selected code.

Collect the smallest metric set that answers the question:

- object and manifest SHA-256, total bytes, per-definition text bytes,
  relocation count, imported-symbol set, and definition/catalog counts;
- completed-CLIF digest plus static hot-path instruction, call, conditional-
  branch, load/store, and spill/reload counts;
- object-emission or JIT compilation time only when compile/build cost is the
  named question; and
- for a dynamic verdict, native activations, deopts/yields, `instructions:u`,
  cycles, branch misses when available, and interleaved wall time, with the
  workload's result checked against the interpreter and pinned OTP oracle.

## Stop conditions

Stop and record a negative or indeterminate result when any of these holds:

- there is no current optimization question, expected changed instruction
  shape, or keep/reject threshold;
- the subject is not admitted under both compared policies, lacks a complete
  emission recipe, or cannot be joined by exact raw source and typed definition;
- the artifact key, commands, tool versions, raw outputs, or JIT function bounds
  are incomplete;
- the observed difference is fully explained by a required target/relocation
  policy and no workload suggests that policy costs meaningful time or space;
- answering the next question would require a general telemetry store,
  dashboard, always-on collector, or public diagnostics contract;
- static inspection has no plausible dynamic consumer or cannot identify a
  specific implementation lever; or
- the work would widen native semantic coverage solely to make a diagnostic
  example compile.

The artifact is a diagnostic surface for the shared native compiler, not an
independent justification for widening native semantic coverage or adding a
general observability service.
