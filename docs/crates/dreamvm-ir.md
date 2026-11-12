# dreamvm-ir

Layer: 6 (see `crates/xtask/src/main.rs::layer_map`)

`dreamvm-ir` turns a structurally loaded BEAM module into the typed instruction
and metadata shape used by DREAM's interpreter and JIT. It is a sans-I/O crate:
lowering is a synchronous data transformation, and execution remains in the
runtime layers above it.

This crate is an internal VM boundary, not part of the application-facing Rust
SDK. Applications normally load code through `dreamvm-native`, the assembled
runtime, or the scheduler's module-loading APIs.

Instrumented body `debug_line` instructions retain their location and live X
register extent in the portable instruction image. When present, `debug_line`
item indices link with the loader's decoded `DbgB` debugger metadata to build the
cooked portable ETF term list for `code:get_debug_info/1`, stored in
`BreakpointLineTable::debug_info`. Entry instrumentation is removed during
lowering; ordinary source and coverage markers carry location only. Runtime
debugger suspension belongs to the interpreter.

## Lowering a module

`lower` is the canonical `ModuleRepr -> DreamModule` pass. It walks functions
in code order and:

- builds one complete canonical atom image and stores executable atom fields as
  private module-relative loci;
- converts variable-shaped disassembler operands into typed `Instruction`
  fields;
- resolves stateless and process-aware BIF targets where possible;
- preserves source literal provenance and builds one portable module-term
  image without creating runtime terms;
- builds label, function, export, source-line, record, and type-fact metadata;
- retains the complete ordered local-fun declaration table and builds its
  eager sorted canonical projection;
- retains source-opcode provenance when one atomic tail call expands into two
  executable instructions;
- rewrites local `nif_start` stubs through the loader-only native resolver,
  including OTP helpers that ordinary external MFA lookup must not expose;
- fuses the tail-position `call_fun` sequences recognized by the OTP loader;
  and
- rejects every dangling label before returning the module.

One bytecode instruction may produce zero, one, or several IR instructions.
For example, `call_last` becomes `Deallocate` followed by `CallOnly`, while
markers with no runtime meaning may disappear. Consumers must use the lowered
instruction offsets and maps rather than assuming a one-to-one relation with
the original bytecode stream.

Lowering starts with the loader's immutable `LitT` image and preserves that
exact source prefix. It appends portable ETF roots and zero-environment local
fun records in deterministic lowering order. The result owns no DREAM `Term`,
process heap, Fragment, VM identity, or installed-generation authority.
Runtime qualification and generation lifetime remain responsibilities of the
runtime layers above this crate.

## Instructions and operands

`Instruction` is a fixed-width Rust enum whose variants carry the fields needed
by one operation. The interpreter does not decode a generic operand vector in
its dispatch loop. Variable-length payloads such as tuple elements, binary
segments, and `select_val` cases use owned vectors; the cold `MakeFun3` payload
is boxed so it does not determine the size of every instruction.

Source operands use `Operand`:

- `Literal(Box<ModuleValue>)` contains an inline portable scalar or an exact
  coordinate in the module's portable atom or term image; and
- `Register(Register)` names an X or Y register.

`ModuleValue` keeps small integers and nil inline. An atom is
`ModuleValue::Atom(ModuleAtomIndex)`, an exact coordinate in this module's
portable atom image. Every other literal form is
`ModuleValue::Image(ModuleTermIndex)`, an exact coordinate in the complete
`PortableModuleTermImage`. `ModuleTermIndex` is not merely a source `LitT`
index, so it is deliberately distinct from the loader's `LiteralIndex`.

`ModuleAtomIndex` and `ModuleTermIndex` each contain a private image identity
as well as an ordinal. The ordinal alone is not a value coordinate. An index
from another module is rejected even when both images have an entry at the
same ordinal. The image's `get` methods recover portable source data, while
`project_dense` joins a coordinate to an equally sized activated value image
only after checking the exact image identity. Runtime code must use those
projections rather than extracting or reconstructing an ordinal.

The same rule covers `select_val`: every case key is a `ModuleValue`, so atom
and image-backed cases remain portable coordinates rather than VM values or
detached snapshots. Lowering, semantic analysis, relocation, and native
material collection resolve a coordinate against its containing module. They
never treat an equal ordinal from another module as interchangeable.

`Register` and `FReg` remain distinct because BEAM float registers hold raw
doubles and are not process-heap roots. `Label` similarly separates control
flow targets from integers. Label zero is `Label::NO_FAIL`, the sentinel used
by operations that raise instead of branching.

Binary matching and construction use typed secondary structures:

- `BsMatchCommand` represents one decoded command in the combined `bs_match`
  instruction;
- `BsConstructSegment` represents one segment of `bs_create_bin`; and
- `BsFieldFlags` carries the byte order, signedness, and native-order flags.

Unknown opcodes fail with `IrError::UnsupportedOpcode`. A partially understood
opcode must not be lowered as a no-op merely to let a module load.

`MAX_RECEIVE_TIMEOUT_MS` is the single receive-instruction timeout bound.
Static outcome analysis and the interpreter both use it, so a literal beyond
the limit carries an exception edge and runtime execution raises
`error:timeout_value`. It does not govern BIF timers or native mailbox-await
deadlines, which have distinct contracts.

OTP preserves a positive compact integer that exceeds the host word in a
`bs_match` bit-count position as the valueless `TAG_o` operand. DREAM lowers
that semantic impossibility to the operand-free
`BsMatchCommand::NeverMatches` marker. The complete source command is still
shape-checked before the marker is published, and every later command is still
lowered so malformed unreachable data remains a typed loader error. Negative
big integers and oversized values in live counts, units, registers, equality
values, or other positional fields remain errors rather than match failures.

Fixed integer and binary commands name their width as `size * unit`, exactly
as OTP's `bs_match` generator expands them. Lowering checks that complete
product against the `usize` bit-position domain used by `BinaryMatchContext`.
A positive product outside that domain is also `NeverMatches`; it cannot name
any representable source field. `ensure_at_least` is deliberately different:
its size is already a bit count and its unit constrains the residue after that
fixed prefix, so the two fields are not multiplied.

`NeverMatches` makes the combined instruction atomic failure-only control
flow. It defines no registers, reaches only the fail edge (or the exception
edge for `Label::NO_FAIL`), rolls back speculative match-context progress, and
makes every later command semantically unreachable. This IR distinction keeps
a valid but unsatisfiable pattern separate from corrupt bytecode.

The pinned OTP compiler currently emits a wide combined-command bit count only
as `ensure_exactly`. Wide source sizes in integer, binary, equality, skip, and
prefix shapes use legacy standalone instructions. DREAM still applies the
same defensive classification to every semantic bit-count position in a
decoded combined list, including an unrepresentable fixed-field product in
hand-assembled input, while preserving the compiler's standalone dynamic
field-size path.

Heap reservations remain explicit in the IR. `allocate_heap` becomes
`AllocateHeap`, preserving its stack, heap-word, and live-register operands;
`test_heap` becomes `TestHeap` with the requested words and live extent. Runtime
consumers check the requested capacity before executing the construction that
follows. Keeping the word count here avoids making the interpreter or JIT
reconstruct allocation intent from later instructions.

## Instruction analysis facts

`Instruction` exposes allocation-free visitors for exact term-register and
float-register uses and definitions. These facts include operands carried in
typed fields and BEAM conventions that are otherwise implicit: call argument
and result registers, fun and apply operands, `send`, `return`, binary
construction payloads, and float-register transfers. GC `live` hints are not
semantic reads and remain outside this surface. Visitors may report the same
register more than once when an instruction reads it more than once; consumers
that need sets own their storage and deduplication policy.

A definition is a concrete instruction write, including an invalid-value write
such as `send` performs to X(1). It is not a complete invalidation set: calls
write their result to X(0), but their semantic invalidation of other X and float
registers needs separate edge-transfer facts. Frame exits similarly change
Y-register lifetime without writing values. These visitors are therefore exact
value-access facts, but are not sufficient by themselves to build a backward
liveness pass.

`InstructionFlow` classifies normal semantic control flow without duplicating
the execution opcode enum. `visit_label_targets` reports concrete branch,
call, handler, receive, and suspend targets while excluding `Label::NO_FAIL`,
which is a raise sentinel rather than a target. Both surfaces match
`Instruction` exhaustively so adding an instruction requires an explicit facts
decision.

`DreamModule::function_instruction_range` and
`function_instruction_ranges` provide the canonical executable slice for each
function. A slice starts at its entry label and ends before the following
function's complete prologue. Consumers must use these ranges rather than
rescanning for `FuncInfo` or inferring an end from label numbering.

`DreamModule::analyze_function` composes these instruction facts into an owned
`FunctionFacts` value. It contains:

- the canonical module-global instruction range, source-stable semantic
  identity, and canonical MFA for every instruction in it;
- reachability plus `NoFrame` or exact `Open { slots }` frame state;
- active catch or try handler state, including the frame restored on an
  exception;
- outcome-specific CFG edges for branches, selects, jumps, calls, tails,
  returns, exceptions, runtime completion, and receive resumption;
- exact term and float definitions, caller-saved clobbers, and logical frame
  transfer on each edge;
- exact structural pre-state and ordered source/target actions only at internal
  sites whose validator prerequisites are proven, with typed unresolved facts
  for unavailable sites;
- orthogonal logical heap, frame, handler, mailbox, receive-marker, call,
  suspension, send-commit, and raise effects; and
- statepoint root contracts, including each allocating subsite within a
  combined `BsMatch` command list and each conditional allocation within
  `CatchEnd`.

Structural propagation drains the complete function worklist and rejects any
incompatible join before internal-site analysis begins. The internal phase
therefore reads one immutable, completed state and edge snapshot. It never
publishes blockers or actions derived from a partial CFG, while retaining the
original traversal order for observable unresolved-proof ordering.

`StatepointRoots` is the single source of liveness authority at a statepoint.
`LiveXPrefix(n)` carries an opcode's exact `X(0)..X(n)` contract,
`Exact(registers)` carries a potentially sparse register set, and
`BackendDataflow` requires the compiler to derive roots from its own dataflow.
Heap ensure effects describe capacity only. They do not duplicate a live prefix
or override the statepoint root contract.

`Exact` owns a `Vec<Register>` so bounded compiler producers can reserve and
charge cloned root capacity fallibly without an implicit vector-to-box shrink
allocation. Consumers read it as a slice and must not infer semantics from
capacity. This transient execution-IR representation is not serialized into a
native artifact and is not a stable ABI.

The per-command `bs_match` statepoints are DREAM semantic locations. OTP 29's
loader expands the command list and may hoist one aggregate `test_heap` before
the first heap-needing command. The logical command sites do not claim that
OTP places a physical heap test at every command. Their root contracts and
heap effects remain visible even when an exact command-local pre-state and
action inventory is unavailable.

Semantic analysis does not infer success-only behavior merely because OTP 29
normally emits integer, binary, skip, and get-tail commands in ensured form. It
replays the command-list `Ensured` argument used by `beam_validator`, beginning
at zero. `ensure_at_least` accepts every positive context unit and replaces
`Ensured` with its encoded size. `ensure_exactly` replaces it with its encoded
stride. Equality widths are limited to 64 bits. Equality and skip subtract
their encoded width or stride. Fixed integer and binary extraction subtract
the encoded `Size`, not `Size * Unit`. Source bit-field limits are separate
compiler and loader obligations; this replay does not invent a 256-unit cap.
`get_tail` obtains its concrete tail unit from the outer context type and resets
`Ensured` to zero. Once any command is intrinsically invalid or unsupported,
every later command receives a typed prior-command gap; a later ensure cannot
make an OTP-invalid list certifiable again.

The outer `bs_match` validator also proves that the context register has the
concrete match-context type and that the whole Y frame is initialized before
an allocating command. The current structural IR owns neither proof. It also
does not own the concrete context unit required by `get_tail`. Literal context
operands are invalid; X and Y context registers fail closed with a missing type
proof. Consequently every current allocating command site has roots and an
effect but no exact internal pre-state, actions, or native certificate,
including commands with `live = 0`.

OTP `verify_live/2` accepts a live count from 0 through 1023 and additionally
proves that every X register below that count is initialized. Retaining an X
context inside the prefix is necessary but not sufficient. A reachable command
with `live > 0` therefore records `LivePrefixInitializationUnproven` in addition
to its outer prerequisite gaps. Function arity and compiler provenance are not
used as substitutes for missing proof. A context outside the live prefix or an
invalid live count poisons the suffix because the validator rejects it;
unavailable analyzer authority alone does not rewrite the otherwise valid
`Ensured` replay. Ensure and literal-match failure remains represented by the
instruction-wide branch outcome. Forward-looking folded UTF command variants
are not emitted by the pinned compiler. A reachable occurrence records
`UnresolvedOutcomeProof::FoldedBsMatchUtfCommand`, poisons its suffix, and
likewise remains unavailable for native admission.

One private forward collector-safety analysis runs only after structural CFG
completion. It distinguishes unreachable, proof-unavailable, and known states;
tracks semantic X(0)..X(1022), Y(0)..Y(1023), exception-path Y safety, and the
future match-context plus nonzero tail-unit fact. X(1023) remains loader
scratch and either out-of-range register makes the affected proof unavailable.
Transfers explicitly model
copies, swaps, overwrites, Y allocation and initialization, caller clobbers,
exception setup, and exact frame restoration. Its workspace has fallible
allocation plus fixed memory and work bounds.

`catch_end` now derives its stacktrace and exit-tuple sites only when an
exception-capable path reaches it with every restored Y slot collector-safe.
A proven normal-only path exposes neither site nor an unresolved proof. The
two runtime-conditional construction sites retain separate source identities
and exact fallthrough actions until class-specific proof exists. A missing
exception-path initialization proof remains
`WholeFrameYInitializationUnavailable`. `bs_match` keeps its existing
fail-closed boundary until the pending physical-write authority is available.

The pass is skipped for a function with no reachable `catch_end`, its only
current consumer. This avoids allocating collector-safety workspace on the
ordinary semantic-only path while preserving one shared forward-pass boundary
for later internal-site consumers.

Analysis validates structural rules only on reachable instructions. This is
necessary because length-preserving loader rewrites leave dead residual
instructions in the canonical range. A reachable join with incompatible frame
or handler state remains a typed `AnalysisError`; it is never pruned to make an
invalid shape pass. Function facts still retain use, definition, effect,
liveness, and source information for unreachable instructions.

`NoFrame` remains distinct from `Open { slots: 0 }`. Returning calls require an
open frame, tail calls validate their exact closing shape, and receive waits
preserve either valid state. Static local calls must name a canonical function
entry with matching arity.
Branches and jumps into another canonical function are rejected as non-local
control targets. The only exception is OTP's recognized `function_clause`
prologue, which analysis models as an exception outcome rather than shared code.

`put_map_assoc` retains a failure outcome because executable IR does not carry
OTP validator proof that its source is a map. This is conservative even though
validated OTP output normally establishes that proof before the instruction.

`FrameTransfer` describes logical BEAM state only. It does not choose stack
layout, root slots, safepoint encoding, term representation, or a native ABI.
Those physical choices remain compiler responsibilities.

Generic direct BIF effects fail closed. The current registry supplies dispatch
identity and arity, but not verified purity, trapping, or no-return behavior,
so semantic facts retain an opaque runtime boundary and the opcode's possible
failure or raise outcomes. Opcode-constrained `bif0` is the exception: it names
the infallible `self/0` or `node/0` operations and has ordinary fallthrough with
no statepoint. Lowering rejects any other MFA in a `bif0` operand rather than
letting that opcode-level proof escape onto an arbitrary runtime call.
Consumers must not infer a stronger contract from another BIF's MFA.

One pinned OTP module currently exposes a deliberate proof boundary. The OTP
validator permits a garbage deallocation operand on an atomic `call_last` or
`call_ext_last` when call-return analysis proves that the target never returns.
DREAM currently lowers that atomic opcode to adjacent `Deallocate` and tail-call
instructions, but its BIF metadata has no call-return behavior fact. Lowering
therefore retains the exact source pairing. If the encoded size disagrees with
the known frame, `FunctionFacts` keeps the edge reachable and reports
`UnresolvedOutcomeProof::AtomicTailCallDeallocation`; only the dependent frame
transfer and following pre-state are marked proof-dependent. Ordinary adjacent
instructions, standalone deallocations, and contradictory joins remain hard
errors. A future call-return behavior fact or atomic execution IR can discharge
this dependency without an MFA special case.

Optional compiler analysis does not yet represent multiple path-qualified
frame states at one terminal. OTP can share a literal or X-register `Badmatch`
after paths with different Y-frame trims, as the `native_spawn_contract` and
`classic_descriptor_lifecycle` fixtures demonstrate. Whole-function analysis
retains `IncompatibleJoin` while ordinary bytecode execution remains supported.
Fixture coverage recognizes only an in-function label and metadata-only prefix
ending in that exact X-only raise; it grants no executable or native facts.
Y-dependent terminals, returns and other operations remain unexpected failures.
Extending these facts requires preserving each incoming frame, collector
contract and exception transfer, rather than choosing one predecessor's state.

## Compiler execution overlay

`FunctionFacts::compiler_execution_ir` projects the semantic facts into an
owned `CompilerExecutionIr` for shared AOT/JIT planning. The projection is a
logical overlay rather than another opcode definition:

- `ExecutionInstruction` points to the authoritative lowered instruction by
  source-stable function identity and module-global offset. It retains the
  instruction's reachability, accesses, definitions, and ordered orthogonal
  effects without copying its term-bearing operands.
- `InstructionSite` is the canonical exact location for an action source or
  target. It combines one source-stable instruction with its instruction,
  command, or conditional-construction subsite without parallel fields that
  can disagree.
- `ExecutionAction` projects one reachable CFG outcome, its optional exact
  site target, and its complete logical register and frame transfer.
  Statically known external and intercept targets use canonical
  `erly_symbols::Mfa`; local targets use source labels; `fun` and `apply`
  retain typed dynamic arity.
- `ExecutionStatepoint` projects one exact root contract at an instruction,
  `bs_match` command, or conditional `catch_end` subsite. Prefix and sparse
  roots are complete opcode contracts. `BackendDataflow` makes the compiler's
  own dataflow authoritative when the opcode supplies no independent set.
- `ExecutionInstruction::statepoint_facts` joins one statepoint with its exact
  structural pre-state and ordered actions. Whole-instruction statepoints use
  the existing CFG actions. Internal statepoints use only analyzer-owned
  subsite facts and never borrow the aggregate instruction action set. The join
  fails closed unless every returned action names that exact site as its source.

The overlay keeps dead residual instructions and unresolved source proofs
explicit. It does not classify effects into replay-safe groups or select term
storage, root slots, stack maps, spills, synchronization masks, helper calling
conventions, side-exit records, or a native ABI. Those decisions require the
later running-state and backend work. The interpreter's `Instruction` match
remains the semantic authority.

The current overlay is owned and cloned from `FunctionFacts`, so compiler peak
memory can temporarily contain both representations. Requested-byte reporting
for the overlay covers its projected instruction, subsite, action, and direct
payload storage only. It excludes the simultaneous `FunctionFacts` owner,
allocator headers, and capacity slack. The duplication is deleted or measured
as one combined compiler peak when compilation moves to a single consuming
semantic owner; it is not descriptor or process-resident memory.

`CompilerExecutionIr` is source-stable. It contains no `AtomIndex`, `BifRef`,
compiler-context address, or other VM-local dispatch state, so independent
loads of identical raw BEAM produce equal overlays even when their packed atom
indices and BIF registry slots differ. `ModuleSemanticIdentity` preserves the
raw digest, or the process-local discriminator for synthetic source, while the
overlay separately preserves the canonical function MFA and entry label.

`CompilerExecutionIr::bind` is the explicit VM-local resolution seam. It
validates the semantic module identity, canonical MFA, function entry, exact
instruction range, and source sequence before returning a borrowed
`CompilerExecutionBinding`. The binding resolves source offsets into the
storage-owning `DreamModule`, and its Rust lifetimes prevent either the module
or overlay from being released while that authority remains usable. This is a
planning prerequisite, not the runtime ownership split selected by ADR 0050.
The code server owns generation lifecycle and the exact module and literal
owner. The VM-local `NativeCodeService` owns the artifact store and exact
`CodeBinding` entry, whose binding leases the code-server-owned literal owner
and compatible text and owns imports, helpers, dispatch cells, and epochs.
Every activation or continuation owns its outstanding `CodeBindingLease`.

The feature-gated current Cranelift observation packet consumes this binding
seam directly. It retains each `ExecutionStatepoint` unchanged, including
reason, instruction subsite, and root contract, beside source-attributed
current-emitter evidence. The join does not turn semantic liveness into a
physical spill, stack map, frame field, or target statepoint descriptor. Those
backend quantities remain separate or explicitly unavailable until RA-6
selects and proves a storage strategy.

The feature-gated RA-6 register-storage tournament consumes the same bound
overlay unchanged. Its one-pass canonical source replay preserves logical
uses, definitions, actions, effects, statepoint subsites, and exact root
contracts while comparing physical storage policies outside this crate. A
`BackendDataflow` contract takes a separately counted full-logical-extent
fallback in that shadow; the tournament does not promote that fallback into an
IR fact or backend map. The later statepoint liveness producer consumes the
same overlay independently and never treats tournament output as semantic
evidence. See the
[running-register storage tournament](../perf/experiments/register-storage-tournament.md)
for the retained work and density evidence.

The first statepoint liveness producer now resolves whole-instruction
`BackendDataflow` inputs from this overlay. It runs one bounded backward
fixed-point over exact term uses and outcome transfers. Logical registers are
represented by the canonical sparse vocabulary actually named by verified
facts, ordered X then Y, rather than a bank sized from the greatest encoded
register index. Instruction-input timing is explicit: the result describes
values live before definitions and outcome commit, and cannot be reused for an
internal `bs_match` or `catch_end` subsite.

Exception edges retain an exact, analyzer-owned `FrameRestore` relation. Its
private fields make the relation non-forgeable outside semantic analysis;
consumers can read the source and restored logical sizes and map one target Y
coordinate back to its source coordinate. For source size `S`, restored size
`T`, and `d = T - S`, target `Y(t)` maps to source `Y(t - d)` exactly when
`d <= t < T`. The leading `d` target slots were removed before the exception
edge and have no source-side logical register. An index at least `T` is outside
the restored frame.

The analyzer derives this relation from its internal `(slots, removed)` frame
coordinates. It checks `source_removed >= restored_removed`, equal physical
extent on both sides, and all narrowing before constructing the public fact.
This composes arbitrary trim chains and handlers installed after an earlier
trim. `CompilerExecutionIr` clones the typed relation with its complete action,
so source identity and restore mapping remain a lossless projection rather
than an opcode inference.

The VM-neutral overlay source key may key reusable semantic analysis. It must
never key executable material or recover a VM-local binding. Any executable
cache must include the explicit runtime code-generation and lifetime authority
defined by the JIT and AOT architecture.

## Module representation

`DreamModule` owns one module generation. Its data includes:

- the module name and functions in code order;
- a flat instruction vector and dense `LabelOffsets` table;
- compact lowered external-call indices, separate from declared imports;
- one complete `PortableModuleTermImage` containing the exact source `LitT`
  prefix followed by deterministic appended roots;
- reflection metadata from `ExpT`, `Attr`, `CInf`, and the module digest;
- cold source identity copied verbatim from the loader;
- sparse source locations from the `Line` chunk;
- trusted compiler-proven operand facts from supported `Type` chunks;
- lowering provenance for expanded atomic tail calls; and
- native-record definitions from the OTP 29 `Recs` chunk.

The flat instruction vector gives the interpreter one module-local program
counter. `function_at_ip` and `location_at_ip` recover function and source
information for stacktraces without putting source metadata on every
instruction.

Lowering, relocatable decoding and synthetic construction bind each static
external call to a compact import slot. Activation constructs its descriptors
without adding a portable module header or table. These derived slots carry no VM or
code authority and are reconstructed rather than serialized. Runtime activation
checks the exact module/function loci and arity before using a slot; unused
declared imports retain their original loader table and ordering.

Function resolution has two deliberately different paths:

- `resolve_function` can resolve any local function and supports internal
  runtime operations; and
- `resolve_exported_function` admits only the module's export set and is the
  correct path for external MFA calls.

Using the local resolver for a cross-module call would make private functions
callable and diverge from BEAM semantics.

Both indexes retain owned canonical `(Atom, arity)` keys but accept a borrowed
lookup probe. Dispatch therefore uses the canonical identity directly without
cloning the Arc-backed atom on every resolution.

Canonical hidden native-entry images delegate with `CallExtOnly`. The image
retains the target MFA for dispatch and introspection but publishes no helper
return continuation. A root native entry therefore has no caller; an entry
with a real incoming continuation preserves that continuation through values,
traps, yields, exceptions, and call/return tracing. The interpreter owns those
ordinary tail-call transitions and their source-preserving retries.
The original constructor marks these catalog images as native process entry.
Activation retains that exact image, so exception capture distinguishes its
internal instruction coordinates from a BEAM caller without comparing names
or instruction shapes. Catalogs regenerate per VM; relocatable encoding
refuses them instead of losing this runtime origin. Ordinary loaded and
constructed module encoding remains unchanged.

Module-local caches are derived from immutable module data:

- function, exported-function, and entry-offset indexes are built lazily;
- dense bounded small-integer `select_val` tables receive an index whose
  lookup accepts only the already-projected `i64` scalar, while small or sparse
  tables retain their linear representation;
- external user-code callsites cache an entry offset under both the VM code
  epoch and module-table snapshot identity; and
- the optional JIT can mark interpreter-only callsites in a monotone bitmap.

The entry-offset index answers `function_at_ip`, which names the function
owning an instruction offset. Its stated consumer was exception capture, but
the JIT's local-call hook resolves every non-skipped `call` / `call_only`
callee through it, so it is a per-call lookup and searches the ascending index
rather than scanning the function list.

The external-call cache stores integers rather than a module reference. A hit
is valid only under the caller's current module-table snapshot, so stale slots
cannot pin purged code or dispatch into a different generation.

`DreamModule::with_defaults` exists for focused tests that construct IR by
hand. Real code loading should use `lower`, which populates reflection,
ownership, source, and validation data that the convenience constructor leaves
empty.

### Portable module-term image

The loader's `PortableModuleLiteralImage` supplies the exact source prefix.
Lowering validates every literal occurrence against its retained
`LiteralIndex`, then records a complete-image `ModuleTermIndex` in the IR.
Equal values from distinct source positions remain distinct roots. Repeated
uses of one source position retain that position; lowering performs no
semantic-equality pooling.

Before lowering instruction occurrences, the pass appends one
`PortableLocalFun` for each exact zero-environment `FunT` row in declaration
order. Rows remain distinct even when their modern logical identity is equal.
Instruction operands then append boxed ETF values as encountered. Attributes
and compile information follow the instruction pass. Native-record defaults
either retain their exact source `LitT` root or remain an inline
`ModuleValue`. This order is deterministic and is the image order encoded by
the relocatable module boundary.

`PortableModuleTermImage` contains only portable ETF graphs and portable local
fun metadata. The latter records module-relative declaration identity but owns
no callable-generation lease, loaded module, executable target, cache, or
ambient lookup authority. This crate neither activates the image in a VM nor
claims that CodeServer or interpreter holder integration is complete.

Every canonical atom reachable through an inline `ModuleValue`, a portable
local fun, or a nested ETF identity belongs to the module's atom image.
Lowering interns occurrences as it creates them instead of relying on decoded
chunk inventories to be complete. Artifact encoding and decoding validate the
same closure, and attributes and compile-information selectors must name ETF
roots rather than local-fun entries.

Executable atom fields and `ModuleValue::Atom` store branded
`ModuleAtomIndex` coordinates. Image-backed values store branded
`ModuleTermIndex` coordinates. Activation projects each coordinate through
the exact image that minted it and a complete dense destination image. A
foreign coordinate or mismatched destination extent fails before indexing,
so an activated generation cannot obtain a value from another portable
module merely because the ordinals agree.

## Reflection and source metadata

`ModuleMetadata` carries the exports, portable-image indices for attributes and
compile information, OTP MD5, and cold `BeamSourceIdentity`. Lowering copies
raw source identity verbatim;
`DreamModule::with_defaults` and other hand-built modules remain explicitly
`Synthetic`. Each synthetic construction also receives a process-local
`SyntheticModuleGeneration`: cloning a module preserves the discriminator,
while constructing a new module receives a fresh one. Runtime caches use it to
separate synthetic generations, but it is never serialized or accepted as
persistent artifact identity. Source identity is artifact provenance, not an
OTP reflection field, and is semantically separate from the module MD5.
`DreamModule::semantic_identity` projects these existing fields into the
source-stable identity used by `FunctionSourceIdentity`: raw modules use their
exact BEAM digest, while synthetic modules add their process-local generation
discriminator. No second digest or generation token is created. This identity
is safe for reusable semantic facts, but is deliberately insufficient for
executable cache entries or VM-local code bindings.
Exports are emitted in function-definition order, matching OTP's runtime
function table rather than the on-disk `ExpT` order.

`LineMap` stores only source-location changes. The module's own source is
reported as `<module>.erl`, while named files from the line chunk retain their
recorded path. Modules compiled without line information return no location.
The coverage and line-debugger markers (`executable_line` from
`cover:compile_beam/1`, `debug_line` from `erlc +beam_debug_info`) carry a
location index in the same space as `line`. Coverage markers lower to `Line`;
body debugger markers lower to `DebugLine` with their original live X extent.
Their locations enter `LineMap` exactly as OTP's loader records them in the
module line table. The `entry`-kind `debug_line` is the one exception: OTP
deletes it before it can contribute an entry, and lowering emits nothing for it.

`BreakpointLineTable` is the companion side table naming which of those markers
the line debugger may arm: `(function index, source line)` for every `line`-kind
`debug_line`, and nothing else. It is what lets `erl_debugger:breakpoints/1,3`
enumerate a module and `erl_debugger:breakpoint/3` separate "no such line" from
"that line cannot hold a breakpoint". Empty for every module compiled without
`+beam_debug_info`. The table qualifies armable locations; the original `DebugLine` instruction
retains the register extent needed by runtime suspension.

`RecordDef` and `RecordFieldDef` describe OTP 29 native records. A default is
an inline `ModuleValue` or an exact index in the module's portable image.
Record visibility is kept with the definition so external construction can
enforce `-export_record`.

## Relocatable module boundary

This crate owns the exhaustive, versioned wire representation of one lowered
module. `encode_relocatable_module`, `prepare_relocatable_module`, and
`decode_relocatable_module` are an internal artifact seam consumed by exact-
source code-server admission and the CLI's deterministic build-time OTP image
producer. These functions are intentionally not a public boot-image promise or
multi-module envelope.

Schema version 10 uses a fixed magic, little-endian fixed-width scalar fields,
`u64` collection lengths, and explicit tags for every `Instruction`,
`Operand`, `ModuleValue`, portable image entry, register, binary command,
binary segment, type fact, and optional value. Both instruction matches are
compile-time exhaustive, so adding an IR variant forces an explicit schema
decision in the encoder and decoder. Portable ETF entries use deterministic,
version-prefixed ETF whose complete nested atom closure is checked against the
module image. Executable atom fields, inline atom values, and portable local-fun
identities use ordinals into that canonical UTF-8 name table. Direct BIF
operands use stable MFAs and are resolved against the destination registry.

The wire format records atom and term-image ordinals only inside the complete
module payload that defines their image. Decoding first constructs that
payload's images, then mints every `ModuleAtomIndex`, `ModuleTermIndex`, and
`ModuleValue` coordinate against those exact images. The current Rust
representation therefore does not make an ordinal globally meaningful and
does not change schema 12's bytes. A future change that alters the encoded
meaning or omits the containing image requires a schema-version change rather
than a compatibility inference.

Schema 12 carries the exact source `LitT` prefix, every deterministic appended
ETF or local-fun root, and all complete-image indices used by operands,
metadata, record defaults, and select cases. It additionally retains debugger
body-marker liveness and rejects schema 10 before any VM
activation. The current schema also carries the complete ordered `FunT`
declaration table, including unreferenced and duplicate rows. Lowering
validates the entire table before portable module publication. A
canonical `(index, callable arity)` projection keeps the first row's signed
legacy index and uniqueness word while the last row supplies the actual
function and label target. Every `MakeFun3` site is joined to that projection
and retains its source row's capture count. Canonical-key duplicates are
retained only at distinct labels; a second row claiming one target label
rejects before publication, matching the OTP loader. Wire resolution
additionally requires raw BEAM provenance and the exact 16-byte module digest,
including an all-zero digest. Synthetic modules never gain wire-resolution
authority.

Schema 12 also carries the source `Code` header's label count. Lowering and
decoding reject any label definition outside `0 < label < label_count`, as OTP's
loader does (`emu_load.c`, "invalid label num"), which bounds the dense
label-offset table by the declared count instead of by an operand. A repeated
definition is also rejected ("label defined more than once").

`DreamModule::owns_local_fun` answers whether a callable generation owns one
closure's logical ErlFunEntry identity. It compares the closure digest with
this generation's `beam_lib:md5/1` value under the same raw-provenance
requirement. CodeServer admission checks current first, so an identical-byte
reload is deliberately indistinguishable and current wins. Old is consulted
only when a distinct current does not own the logical identity. A closure with
no digest (a synthetic module's `make_fun3`, a hand-built closure, or
`erlang:make_fun/3`) has no digest discriminator, and any generation owns it.

Schema 6 added the `BreakpointLineTable` beside the line map, as
`(function index, line)` pairs validated against the decoded function list.
The current schema retains allocation liveness operands on `put_record`,
`put_map_assoc`, and `put_map_exact`. It also persists the exact lowered offsets
paired by an atomic source `call_last` or `call_ext_last`, so decoding cannot
mistake an arbitrary adjacent `Deallocate` and tail call for one source opcode.
Binary match-start instructions retain their distinct branch, `no_fail`, and
`resume` modes. In particular, `resume` is an existing-context move or no-op,
not a fresh match-context allocation with an encoded failure label.

The payload preserves the complete BEAM import table in declaration order as a
top-level `DreamModule::imports` field. Imports are runtime linkage input, not
reflection metadata: keeping them outside `ModuleMetadata` lets artifact
binding reconstruct OTP export-entry visibility even when an import is never
reached by a lowered instruction. Schema 3 added this field; schema 12 rejects
every older payload before module decoding.

The schema-2 `NifStart` rule remains in schema 12: `NifStart` at a function body
head and the live `NifStartBifIntercept` form
share one canonical wire marker. The payload carries neither producer-side
native coverage nor a numeric BIF handle. Binding resolves the containing MFA
against the destination registry and reconstructs the intercept, using the
containing `FunctionIr` arity, when current native coverage exists; otherwise
the marker remains ordinary `NifStart`, allowing the compiler stub to retain
its normal `undef` behavior. An intercepted form is valid only at that function
head and must agree with the containing arity. Ordinary `NifStart` instructions
elsewhere remain ordinary instructions and are not candidates for rebinding.

The module atom image is the sole schema namespace. Lowering builds it from
actual occurrences, including direct-BIF MFAs and every identity nested in ETF
graphs. Encoding rejects any module value, local-fun identity, record, BIF, or
nested ETF atom absent from that image. The identity-free `AtomAdmissionPlan`
is derived from the image rather than recording mutations of a live table.

`prepare_relocatable_module` parses the complete payload against its own atom
image, checks all bounds, UTF-8, tags, ETF trees, required BIF MFAs, labels,
metadata selectors, atom closure, and trailing bytes, and builds a structurally
valid portable module without a destination atom table. Its prepared value
exposes the proved atom plan and loader metadata. The second pass resolves BIF
MFAs but still performs no atom admission. `decode_relocatable_module` is the
convenience path through those phases. Code-server admission may therefore
fall back to the same selected raw BEAM after either phase fails.

The payload carries functions, instructions, exports, the complete portable
module-term image, portable indices for attributes and compile metadata, MD5,
line maps, optional trusted type facts, native-record definitions, and
source-opcode lowering provenance. It deliberately omits
packed atom indices, numeric BIF handles, source identity, synthetic
generation, label offsets, function/export/entry caches, select caches, call
caches, JIT state, native pointers, and epochs. The complete local-fun table,
its canonical projection, and the exact zero-environment local-fun image
entries are payload data, not lazy caches.
Source identity is supplied by the admitting artifact owner; all safe derived
tables are rebuilt from decoded content.

The layer-7 `dreamvm-boot-image` crate carries these bytes as an
opaque per-module payload. Directory/envelope versioning, archive pairing,
code-path policy, fallback behavior, and runtime installation remain outside
this crate. The CLI now produces an exact-source OTP artifact and the code
server consumes the prepared boundary for admission, but no executable carrying
or activation workflow exists. The public assembly guide documents that
producer-only boundary; crate rustdoc remains the internal codec reference.

## Compiler-proven type facts

OTP's `Type` chunk can attach proven operand types and numeric bounds to
bytecode operands. Lowering projects the facts that DREAM's JIT can consume
into the sparse `OperandTypeFacts` side table keyed by instruction offset and
`OperandRole`. It does not change the instruction stream.

DREAM currently accepts the version 3 and version 4 chunk semantics used by
the pinned OTP line. Older, absent, unknown, or explicitly disabled facts
produce an empty table, so runtime guards remain in place. The facts may affect
optimized values but never memory safety. `DREAM_JIT_NO_TYPE_FACTS` disables
the table at module-load time for diagnosis and performance comparison. Raw
lowering and artifact admission use the same exported trust decision.

## Errors and trust boundary

The loader performs structural format validation before this crate runs.
Lowering still treats loaded module contents as a fallible format boundary.
`IrError` distinguishes:

- unsupported opcodes;
- wrong operand counts, tags, or ranges;
- disassembler failures;
- unresolved BIF operands;
- references to missing labels;
- an atom image that cannot be allocated or indexed; and
- malformed module-level ETF metadata.

Error messages include the owning opcode or chunk when one exists. Do not turn
a user-supplied operand mismatch into a framework panic.

## Current limitations

Opcode coverage grows with real BEAM inputs. Unsupported operations remain a
typed load error until their complete lowering and execution semantics are
implemented.

Receive-marker instructions preserve correct selective-receive behavior but
do not yet implement OTP's scan-position optimization. Reserve returns the
`undefined` sentinel and bind, use, and clear do not move the inbox cursor.
This is a performance limitation rather than a message-ordering exception.

Large dense integer `select_val` tables are indexed. Other table shapes remain
linear unless a real workload justifies another representation. The committed
fixture corpus currently contains no safely removable register moves; the
regression test intentionally reopens that optimization only if the corpus
changes.

## Layer boundaries

This crate depends on:

- `dreamvm-loader` for `ModuleRepr`;
- `dreamvm-term` for canonical in-VM atom wrappers, BIF references, and the BIF
  resolve/symbolize seams;
- `erly-beam-disasm`, `erly-etf`, and `erly-symbols` for decoded BEAM data and
  portable ETF values, literal provenance, and canonical identities; and
- `num-bigint`, `rustc-hash`, and `thiserror` for lowering support.

It must remain free of scheduler ownership, process mailboxes, Tokio, I/O
drivers, and interpreter execution. The interpreter owns opcode behavior and
reduction costs. The JIT owns native code generation. The code server and
module table own generation lifetime, replacement, and purge policy.
The layer-7 `dreamvm-boot-image` crate depends on this crate for the
relocatable payload, but this crate does not own its multi-module envelope,
archive pairing, code-path admission, or raw fallback policy.

## Verification

The crate's tests combine constructed operand-shape cases with real `.beam`
fixtures. Integration binaries are named for their seam: `lower_constructed`
(per-operand and per-opcode lowering), `lower_fixtures` (real fixtures and the
factorial snapshot), `analysis_facts` and `analysis_contracts` (semantic facts
and their rejection contracts), `literals`, `native_records`, `debug_lines`,
`move_elimination_assessment`, `relocatable`, and the smaller boot-scan and
cache-reload binaries. Builders shared between them live in `tests/support/`. The loader-to-IR test pins raw source-identity propagation and the
synthetic default for hand-built modules. The factorial snapshot pins a stable
internal instruction rendering; it is a regression check for DREAM's
representation, not an OTP oracle.
Focused semantic-fact checks cover recursive calls and branch joins, exact
frame opening, trimming, and closing in `bif_reduction_cost:reds/1`, try-handler
restoration and `try_case` X-register invalidation in
`try_catch_test:safe_divide/2`, conditional sparse `catch_end` roots and exact
collector-safe subsite facts in `try_catch_test:catch_throw/1`, receive message
and timeout resumes, fused fun-tail dead residuals, and per-command `bs_match`
liveness with actions withheld for exact outer prerequisite gaps. A constructed
exception path with one uninitialized restored Y slot pins the typed
whole-frame Y-initialization blocker.
Constructed command lists pin OTP's encoded-size replay, positive ensure-unit
boundaries, context and Y-initialization blockers, invalid suffix poisoning,
and the typed folded UTF outcome.
Compiler-overlay checks preserve exact send and mailbox commit effects and
actions in `trace_events`, plus every allocating command statepoint and its
fail-closed missing site facts in `bin_match`. A
constructed multi-VM binding checks prove one equal source-stable overlay
resolves each load's distinct packed atoms and `BifRef`, and rejects a wrong
source, MFA, range, or source sequence. Compile-fail examples prove the binding
cannot outlive either borrowed input. Constructed malformed functions prove
that standalone frame mismatches, cross-function control targets, and
contradictory joins remain typed errors. The complete real-fixture corpus is
analyzed as an executable-opcode census and pins the one explicit no-return
tail-call proof dependency described above.
The relocatable schema corpus constructs and round-trips every current
instruction, operand, module value, portable image entry, binary command,
binary segment, operand role, fact kind, and fact-bound shape. Focused tests
prove that equal source literals retain distinct indices, repeated occurrences
reuse the exact source root, each zero-environment `FunT` row contributes one
root, schemas 9 through 11 reject before module decoding, and schema 12 preserves the
complete image and every reference to it. Corruption tests cover payload,
instruction, collection, string, and ETF limits; truncation; unknown primary
and secondary tags; dangling labels; trailing bytes; hidden atom identities;
wrong-kind metadata selectors; and missing required BIFs before VM activation.
A pinned factorial `.beam` separately proves deterministic bytes and equal
compiler overlays across independent portable module construction, then binds
the original overlay to the relocated module material.
An `application_controller` round trip separately proves that atomic tail-call
lowering provenance survives artifact binding and produces the same unresolved
outcome fact.
Behavioral compatibility is checked by executing lowered modules through the
interpreter's differential suites.

The focused checks are:

```bash
cargo test -p dreamvm-ir
cargo test -p dreamvm-ir --doc
```

Set `DREAMVM_UPDATE_SNAPSHOT=1` only when an intentional IR change requires
regenerating `tests/fixtures/factorial_ir.snap`, and review the resulting diff.
Changes to observable instruction semantics also need the owning interpreter or
JIT tests and the relevant OTP differential before the integrated candidate is
accepted. Follow the [working loop](../process/loop.md) for broader validation
cadence.
