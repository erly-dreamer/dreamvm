# dreamvm-native-statepoint

Layer: 7 (see `crates/xtask/src/main.rs::layer_map`)

## Purpose

`dreamvm-native-statepoint` owns DREAM's backend-neutral, data-only contract
for native statepoint descriptors and fail-closed descriptor verification. It
turns one exact `dreamvm-ir::CompilerExecutionIr` plus sealed compiler evidence
into an immutable transient certificate. Live JIT and object AOT planning must
consume this same authority rather than derive parallel root, action, effect,
or reconstruction facts.

This crate is safe Rust and sans I/O. It compiles no machine code, publishes no
artifact, binds no VM generation, and executes no process.

## Scope

- Versioned logical statepoint values, storage bounds, canonical locations,
  synchronization inventories, reconstruction requirements, reduction and
  interrupt policy vocabulary, and exact source identities.
- A fail-closed verifier that joins semantic IR with sealed compiler evidence
  and returns no partial certificate.
- A transient certificate that borrows the complete compiler execution IR and
  requires exact semantic equality when rebound.
- Exact owned semantic actions and effects. Exception recipes use verified
  references into the exact action inventory rather than consulting borrowed
  IR or duplicating frame-transfer payloads.
- The bounded deterministic backend-dataflow liveness producer for exact
  whole-instruction logical-register roots.
- Exact structural counters and requested-memory evidence for the schema and
  bounded backend-dataflow producer.

## Out of scope

### Out of domain

- BEAM instruction semantics and control-flow analysis. `dreamvm-ir` remains
  their sole authority.
- Cranelift lowering, register allocation, object emission, executable-memory
  ownership, and machine-code inspection. These belong to
  `dreamvm-jit-cranelift` and later backend adapters.
- Native artifact encoding, helper ABI, executable symbols, and VM-neutral
  artifact identity. These belong to `dreamvm-native-code`.
- A borrowed process execution capability. `ExecutionState<'run>` must be
  constructed beside the real scheduler `RunLease`, published activation, and
  root inventory.
- A cold side-exit owner. `NativeExitRecord` must be constructed beside the
  real compact spill, resident-state transfer, attachment pins, reduction and
  effect state, and code-binding lease.
- Compiler admission, cache selection, runtime publication, dispatch, and
  generated execution.

### Deferred

- Durable certificates wait for a canonical semantic fingerprint and an
  independently verified runtime binding. The current certificate borrows the
  complete execution overlay and cannot enter an object manifest.
- Production evidence constructors remain absent until their owning compiler
  analyses exist. Missing storage, materialization, synchronization, action,
  effect, exception, reduction, or interrupt evidence rejects rather than
  selecting a default.
- Single-commit effects remain blocked until one authority supplies exact
  prepare, commit-receipt, post-commit, and resume policy. The static schema
  does not invent a runtime phase carrier or infer a commit from an opcode.
- Internal instruction subsites remain rejected until semantic IR attributes
  their exact CFG actions.
- Runtime binding and publication wait for the scheduler-local bank, exact
  activation spill, unified root inventory, and code-lifetime protocols.

## Authority and dependency direction

The crate depends only on `dreamvm-ir` among DREAM runtime crates. The
descriptor retains source-stable semantic identities and logical values. It
does not retain packed atom indices, registry-local BIF handles, VM pointers,
module generations, literal attachments, helper addresses, executable text,
or scheduler epochs.

`dreamvm-jit-cranelift` depends downward on this crate for both live and object
compiler products. A later scheduler runtime may also depend on this crate's
verified data without depending on Cranelift. VM-local `CodeBinding` authority
is an independent later join, never inferred from a source digest or
descriptor ordinal.

## Invariants

- `CompilerExecutionIr` is the only source of reachability, structural state,
  logical accesses, statepoints, actions, effects, and unresolved proofs.
- Descriptor construction is private to the verifier. Public callers can read
  a certificate but cannot forge one with plausible fields.
- Every compiler result names one exact source, subsite, and statepoint reason.
- Root, materialization, synchronization input, synchronization output, and
  reload inventories remain separate sparse sets.
- Every root is a dynamic term word with one writable canonical location and
  also appears in the materialization inventory.
- Every allowed action and exception reconstruction input is materialized.
- Every action requirement retains its exact `ExecutionAction`, including
  source, target, outcome kind, register definitions, and frame transfer.
  Every effect requirement retains its exact `SemanticEffect` and protocol.
- Exception action ordinals are bounds-checked references into that exact
  action inventory, so handler and restore-frame semantics remain available
  without a second copy.
- An absent compiler inventory is different from a proved empty inventory.
- Proof-dependent facts, unsupported subsites, duplicate identities, invalid
  locations, and missing policy reject the complete certificate.
- Missing reduction and interrupt policy has no sentinel descriptor value.
  Missing single-commit phase and receipt policy is a separate typed blocker.
- Descriptor and blocker order follows canonical source order. Hash maps and
  sets are lookup aids only.

## Performance budget

Descriptor verification runs outside generated execution. Its work is linear
or sorting-bounded in the exact semantic and compiler inventories. The
backend-dataflow producer bounds one function to 100 million deterministic
work units and 256 MiB of requested analysis storage, with checked counter and
byte arithmetic. Schema counters, requested byte products and sums, and the
primary verifier indexes use checked arithmetic and fallible reservation.
The blocker inventory reserves before every growth and retains an emergency
slot for the typed allocation blocker, then omits later diagnostics. A
terminal resource failure outside an active blocker pass, including checked
post-verification observation, is represented without allocating a diagnostic
vector. Unavailable allocator overhead is not fabricated.

## Verification

- Real `.beam` fixtures prove sparse and prefix roots, handler and trim frame
  transfers, exact source identity, and lossless execution-IR binding.
- Mutation tests remove, duplicate, reorder, mistype, or misattribute every
  evidence family and require a typed rejection with no partial certificate.
- Boundary tests cover large sparse register indices, checked work and memory
  limits, invalid frame mappings, and allocation failure paths that can be
  exercised deterministically.
- Real handler fixtures prove that exception recipes resolve to retained exact
  actions carrying the authoritative handler-frame restore. Real mailbox
  fixtures prove that missing single-commit policy rejects explicitly.
- Both default and term-kernel migration feature graphs consume the same safe
  descriptor implementation.
- `just gate` remains the commit checkpoint. Production generated execution is
  unchanged by this crate.
