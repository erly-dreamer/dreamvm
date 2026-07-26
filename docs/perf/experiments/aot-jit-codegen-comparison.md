# AOT/JIT code-generation comparison

- **Lever**: use a completed deterministic AOT object and manifest as an
  offline view of shared lowering and backend output, then add a live JIT view
  only when a named optimization question requires it.
- **Status**: design note; blocked until deterministic object emission exists.
- **Current state**: the canonical per-module artifact plan and the shared
  completed-CLIF definition seam now include explicit value-only recipes for
  every admitted definition shape, but DREAM has no object emitter, manifest
  product, static-link consumer, runtime AOT registry, or AOT user workflow.
- **Safe/unsafe**: object and metadata inspection is safe and offline. Reading
  finalized JIT bytes and executing them remain inside the existing
  `dreamvm-jit-cranelift/unsafe-jit` boundary.

This note does not widen the [AOT program](../../plans/aot.md). AOT remains
unavailable while the internal object path is built. This records one bounded
diagnostic opportunity for after object emission is complete; it promises
neither that tooling nor a delivery date.

## Outcome and opportunity

A deterministic per-module object would give maintainers a stable file they
can inspect without warming a scheduler or retaining executable JIT memory.
Together with the artifact manifest, it could answer focused questions such
as:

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

## Current boundary

The landed seam is enough to define an honest future comparison:

- `ArtifactModulePlan` retains the complete `PersistentArtifactKey`, orders a
  closed value-only definition graph, and identifies each definition by BEAM
  entry label plus `NativeFunctionRole`;
- `ArtifactFunctionSymbol` namespaces that identity with the complete artifact
  digest, yielding a deterministic linker name;
- every definition carries an explicit value-only recipe for its ordinary,
  specialized, SCC, fused, tail, or wrapper lowering shape;
- every current JIT body and wrapper submits completed CLIF through the same
  backend-neutral definition function; and
- focused tests prove canonical recipe topology and matching live-compiler
  definition counts for the initial graph shapes.

It is not enough to run the comparison today. There is no persistent object or
manifest to inspect. The first comparison must stay within whatever definition
family the initial emitter actually supports and must consume the canonical
recipe rather than infer lowering shape from JIT compilation order. Exact
recipe-to-lowering parity remains an object-consumer acceptance requirement.

## Exact reproducible comparison contract

One record covers one optimization question, one raw module generation, one
typed native definition, and one candidate change. A broad dump of every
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
symbol is not a durable join key. A future paired capture must map those live
values back to the raw source identity and `NativeFunctionIdentity` above.

### Inputs, commands, and outputs

The experiment record must preserve the exact source-tree identity, lockfile,
build profile, feature/capability set, emitter command, workload command, and
tool versions. Record `rustc -vV` and the versions of the object-inspection
tools. Hash the input, manifest, object, and every retained dump.

Once an object and manifest exist, the minimum offline capture for the initial
x86_64 Linux ELF target is command-shaped as follows. The object-emitter line
must be copied verbatim from the future internal harness; this note does not
invent one while AOT is unavailable.

```console
# Run the future object-emission harness twice from identical inputs.
<exact object-emitter command for repeat-a>
<exact object-emitter command for repeat-b>

sha256sum -- module.beam module.manifest module.o
readelf -W -h -S -s -r module.o > module.readelf.txt
objdump -drw -Mintel --no-show-raw-insn module.o > module.objdump.txt
```

The two independent emissions must produce identical manifest and object
digests before the object is used as reproducibility evidence. Preserve the
unnormalized tool output. A derived view may remove addresses or section
offsets for readability, but it must name the normalizer and retain the raw
input and digest.

The current live JIT diagnostic is opt-in:

```console
DREAM_JIT_DUMP_DIR=<empty-dump-directory> <exact focused workload command>
```

It writes CLIF plus finalized `.bin`/`.meta` files when code-size discovery is
available. For a function-bounded machine-code comparison, the metadata must
say `size_source: perf-map` and `truncated: false`; the `/proc/self/maps`
fallback can include unrelated following code and is not valid evidence for
function size or byte equality. Use the exact `objdump` command written into
the `.meta` file, preserve activation counters separately, and record the host
kernel, CPU, affinity, scheduler settings, environment controls, and workload
result.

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
| AOT execution correctness or performance | No; not until a linked executable exists | A future live AOT run, not merely JIT |

Offline disassembly can support a static path budget, as in the existing
[ideal-code study](../ideal/README.md). It cannot establish branch frequency,
cache behavior, scheduler effects, or a speedup by itself.

## Minimal staged tooling ladder

Advance only as far as the current optimization question needs:

1. **Manual offline inspection.** After the AOT emitter exists, retain its
   object and manifest and use `sha256sum`, `readelf`, and `objdump`. This is the
   default and may be sufficient permanently.
2. **One-definition extraction.** If manual output is repeatedly ambiguous,
   add a small deterministic command or script that selects one artifact digest
   plus entry-label/role and emits its manifest row, CLIF digest, symbol,
   section bytes, relocations, and tool provenance. Keep the raw object as the
   authority.
3. **Paired live capture.** Only for a JIT-versus-AOT codegen question, extend
   diagnostics enough to map one live JIT definition to the same raw-source and
   typed-definition identity. Reuse `DREAM_JIT_DUMP_DIR`; do not add a service
   or stable application telemetry API.
4. **Dynamic validation.** Use the existing focused correctness tests,
   activation assertions, counter scripts, and quiet-host runbook to test the
   mechanism suggested by the static diff.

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
- the work would widen object emission solely to build introspection tooling
  beyond the active delivery slice.

The artifact is a convenient diagnostic surface only after it exists for the
AOT product's own correctness and startup goals. Observability is not an
independent justification for expanding AOT scope.
