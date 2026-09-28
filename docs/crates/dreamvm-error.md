# dreamvm-error

Layer: 5

## Purpose

`dreamvm-error` defines the values shared by BEAM exception handling and
native BIF dispatch. It is a synchronous, sans-I/O crate: the interpreter and
scheduler execute these protocols, while this crate owns their common data.

The name reflects the crate's original focus. Native outcomes and resumable
BIF state also live here because the process, interpreter, macro, and BIF
crates all need them from a lower layer.

## Exception contract

`Exception` is the process-local BEAM exception value. It carries:

- the `Error`, `Exit`, or `Throw` class;
- OTP-compatible `freason` flags and a prebuilt reason-code index;
- the caught reason term;
- typed stack frames; and
- optional terms used by `error/2,3`, EEP-54 metadata, synthetic `undef`
  frames, uncaught errors, and `raise/3`.

Named constructors such as `badarg`, `noproc`, `badmap`, and `notsup` produce
OTP's expanded reason and preserve its reason-code index. `error`, `exit`, and
`throw` accept arbitrary reasons. New runtime code should use a named
constructor whenever OTP defines a corresponding `EXC_*` code; constructing
the same atom through generic `error` loses that metadata.

`error/2` and `error/3` keep the caught reason separate from the top-frame
argument list. The interpreter uses the extra fields to reproduce OTP's
observable stacktrace. `raise/3` stores its supplied trace verbatim rather than
rebuilding one from the live call stack.

An innermost frame OTP reports for a runtime path that has no BEAM callee frame
travels in one of two slots. Almost every such frame is an MFA, and
`with_synthetic_top_frame` carries it as module, function, and args-or-arity so
the stacktrace builder keeps the location slot under its own control. The
exception is a frame OTP does not shape as an MFA at all:
`error_handler:crash(Fun, Args)` reports `{Fun, Args, []}` for a local fun whose
module has no current generation, three elements naming the fun value.
`with_prebuilt_top_frame` carries such a frame already assembled and the builder
emits it verbatim. At most one of the two is set, and
`undef_with_lambda_frame` is the named constructor that pairs the second with
`undef`.

`ExceptionFlags` exposes read-only diagnostics for OTP's packed layout. Raw
flag and reason-code mutation is crate-private so a caller cannot silently set
class bits, reserved bits, or an undefined code index.

## Ownership

In the legacy configuration, an ordinary `Exception` may contain terms backed
by a process arena and must not cross an ownership boundary unchanged.
`OffHeapException::detach` copies every term into owned storage;
`into_exception` materializes it for the receiving owner. Unconverted dirty,
code-service, and manual producer paths still use that pair. The type and its
public export are absent under `term-heap-kernel-migration`; selected code
cannot retain it as a shadow transfer authority.

Under `term-heap-kernel-migration`, `ResidentException` is the process-local
holder. Its required reason and optional stacktrace-related values occupy one
fixed inline array of owner-qualified `ExecutionWord` slots. One schema names
the live roles in order, and the complete `RootInventory` visitor is the only
consumer allowed to borrow those slots. The holder exposes neither a raw word
nor a root slice.

`OwnedException` is the move-only transfer form for selected detached work. It
joins scalar class, flags, stack metadata, and the same ordered role schema to
one validated `OwnedTermCohort`. Compound fields therefore share at most one
immutable Fragment backing and preserve aliases. Construction rejects a
cohort whose arity does not match the schema. Resident installation consumes
the intact cohort and scalar metadata together, so callers cannot publish
exception fields through separate heap transactions.

`ResumeContext` can likewise return one `OwnedTerm` verbatim or admit it as
the sole retained role of a prepared result build. Both operations remain
single-use destination terminals. The enclosing build is prepared before the
destination attempt and the scheduler imports the owner under the resident's
complete root inventory.

Rootless asynchronous failures use `resume::raise_build`. Its callback runs
only under that same single-use destination context, builds one fresh reason,
and publishes the resident exception without retaining a term, execution
word, or heap authority in the detached recipe.

`ResidentExceptionInstallMetadata` also defines four allocation-complete
resident schemas used by selected interpreter terminals. BIF `badarg` joins
the reason, synthetic MFA frame, arguments, and EEP-54 error-info map in one
ordered transaction. `function_clause` joins its reason and the failing
argument list while leaving the live frame walk responsible for function
identity and source location. Re-raise joins the original reason and provided
stacktrace without rebuilding the caught trace. Local-fun `undef` joins its
reason and prebuilt `{Fun, Args, []}` top frame; its tail variant omits only the
discarded live raise-site frame. The resident holder can expose the schemas'
typed role order to the complete root inventory, but never its raw slots.
The selected stateless-BIF schema accepts every named OTP reason used by the
lexical call boundary, including `case_clause` and the contained
`rust_panic`. A contained Rust panic remains an ordinary catchable error;
OTP's panic flag continues to mean uncatchable process termination.

Bit-syntax construction uses the same resident exception transaction for its
EEP-54 terminal. The cause is the exact
`{Segment, Type, Error, Offender}` value expected by `format_bs_fail` in
`erl_erts_errors`. An offender may be a rewritten resident holder root, an
activated module-literal coordinate under its retained execution owner, or a
resolved small scalar such as an invalid float width. This crate carries that
typed selection without owning the writable writer or exposing a process word.
The scheduler retains the construction holder until the exception reason,
top frame, cause, formatter function, and formatter module commit together, so
allocation retry cannot replace the original `badarg` or `system_limit`.

With `unsafe-arena` enabled, `Exception::detach_from_arena` performs the same
copy for an escaping in-place exception. `term_roots_mut` visits every
collectable term so the copying collector can trace and rewrite it. Adding a
term field requires updating all three paths and their completeness tests.

`StackTrace` holds at most eight most-recent-first typed frames, matching OTP's
default. The interpreter's live stacktrace builder remains the source of truth
for BEAM-visible frame materialization. `CatchFrame` records the label and
stack/heap watermarks needed by interpreter unwinding; this crate does not
perform that unwind.

## Native dispatch

`NativeOutcome` is the internal BIF result protocol:

- `Return` continues with a term;
- `Except` raises an exception;
- `Trap` parks on asynchronous work;
- `Yielding` retains bounded CPU work for the next runnable scheduler turn;
- `AwaitMailbox` parks on a runtime-managed selective receive; and
- `ApplyFunCall` resumes a higher-order BIF after its callback runs.

The type is public only because it crosses crate boundaries and is hidden from
the application facade. It is not `Clone`: trap futures and mailbox
continuations are single-owner computations. `into_sync_result` is a test and
harness convenience for BIFs known to be synchronous; using it on a parking or
yielding outcome is a caller invariant violation and panics.

`YieldingBifContinuation` is the process-owned protocol for bounded CPU work.
Each `resume` reports reductions for the completed slice and either yields or
finishes. A CPU-only `Yielded` step remains runnable and does not enter
`TrapWaiting`. A selected continuation may instead finish its process-root
projection with a `Trap` step, transferring only host-owned state into one
cancellable async future before the process parks. The legacy configuration
enumerates retained `Term` fields through `term_roots_mut` and pairs that
visitor with the immutable `term_root_count` declaration.

The selected configuration instead admits a scalar or host-owned
`YieldingBifSeed` and binds its declared argument or nil sources to opaque
`YieldingRootId` values. The interpreter owns the generational slab and every
resident execution word behind those IDs. Only occupied slab slots enter the
complete root inventory. A continuation has no selected term or
execution-word visitor. It operates through one nonescaping
`YieldingResumeContext`, which provides purpose-bound projection, comparison,
retention, release, build, return, and raise operations without revealing a
resident word. Its bounded scalar projections expose only whole-byte binary
lengths and windows or small integers. The map snapshot batch request reports
the exact committed association count through the same destination. A backend
without batch support delegates to its one-entry terminal.

A binary window is lent through an HRTB callback. The object-safe destination
must invoke that callback exactly once when it reports success and not at all
when it reports absence; the context rejects every contradictory result as
`BackendInvariant`. The paired
form applies the same law to two windows and permits both roots to name the
same resident value.
ETF continuations use additional typed projections on that same context. They
can classify a root, read identity and fun or native-record metadata, retain
environment and field children, stream bitstring windows, obtain the VM
identity domain, admit atoms and exports, and recover or save a MagicRef
association. These operations expose semantic values and fresh root IDs, never
resident execution words or heap authority. A pending MagicRef save retains
its reference and payload until the destination confirms publication, and the
encoder advances its cursor only after that confirmation. Terminal bad option,
malformed input, and resource-limit results use the same single-use resident
return or exception settlement as other yielding BIFs.

Selected `prim_file:list_dir/1` uses the yielding-to-trap form. Its continuation
projects the path while the caller owns the roots, then transfers raw host data
to the blocking worker. Completion carries `FilenameWarning` descriptions and
one process-independent return-plan source. `PrimFileListDirResumeRequest`
keeps those rootless sources together until one destination either prepares
and publishes the complete warning-and-return transaction, retains the intact
request for a prepublication retry, or retires it. The protocol exposes no
`Term`, execution word, resident route, or VM capability and cannot replay the
filesystem operation.

The binary-window retained-root convenience composes that lexical loan with
the existing semantic term-plan transaction. Its HRTB callback seals an owned
plan from the borrowed bytes and the declared local-root cohort, the byte loan
ends, and only then can the destination install the plan into the target root.
An unavailable window invokes no build. Projection, build, and installation
failure leave the retained target unchanged. This is a convenience over the
existing destination operations, not another destination method or root
authority.
`length/1` has a dedicated terminal
that installs the original argument and `erl_erts_errors` metadata in the late
improper-list exception without reconstructing a detached argument list.

`DeferredMessageBuilder` is the corresponding internal protocol for a message
whose payload must be constructed directly in the receiving mailbox's
residency. Each bounded slice reports its reductions and roots; completion
replaces an arrival-ordered signal placeholder with one or more messages. The
builder is deliberately not `Send`, so the process stays on its owner scheduler
until construction finishes. The socket parser or other producer owns the
algorithm; this crate owns only the cross-layer continuation vocabulary. Its
`term_root_count` has the same immutable, exact, enumeration-checked contract
as a yielding continuation.

`MailboxAwait` matches refs only at the fixed positions used by OTP reply,
monitor, and timer messages. It never runs a user predicate while scanning a
mailbox. One- and two-ref protocols stay allocation-free; larger ref sets are
supported. Cleanup state owns any monitor or reply alias created by the
protocol and must be released on match, timeout, or interruption. The
inverse-gated raw request carries no callback or result policy; selected
protocol results are built by `MailboxResumeRecipe` under the process heap.

### Selected term-boundary migration

The selected feature keeps resident and suspended ownership as separate
protocols. `ResidentException` owns process-local execution-word roles, while
`OwnedException` owns one process-independent term cohort for a later atomic
resident install. The latter enters a native resume only through a recipe's
`ResumeContext::raise_owned_exception` call. It is not a trap-completion arm.

`TrapFuture` is a `Send` future whose only completion shape is:

```text
TrapCompletion::Resume(Box<dyn ResumeRecipe + Send>)
```

`ResumeRecipe` owns typed `Send + 'static` plain data and may own exact detached
resources, `DetachedTerm`, `OwnedTerm`, or `OwnedException`. Return and
exception values remain inside that consuming recipe; they are not additional
`TrapCompletion` variants. The recipe consumes itself under
`ResumeContext<'_>`. That context supplies one exact scheduler destination and
can atomically return a detached value, an owned value, or a prepared build, or
raise one `OwnedException`. `raise_owned_terms_build` is the sibling terminal
for ordered owned roles plus one enclosing `PreparedTermBuildPlan`. The
scheduler imports those roles and builds the exception only after joining the
destination's complete root inventory. It cannot return or retain an
`ExecutionWord`, `TermRef`, process heap, or root handle.

The selected-only `resume::return_detached`, `resume::return_owned`, and
`resume::raise_owned` adapters cover the common cases where a producer already
owns the exact move-only result, complete shared return cohort, or exception
cohort. Each uses one private consuming recipe and delegates only to the
matching `ResumeContext` terminal. The detached adapter reaches
`ResumeDestination::install_return_detached_term`, whose scheduler consumer
imports the value under the destination's complete root inventory without
first promoting it to shared ownership. These adapters do not add another
`TrapCompletion` arm.

Rootless destination construction uses the sibling `resume::return_build`,
`resume::return_tuple`, and `resume::return_list` adapters. The general adapter
consumes one HRTB builder callback and its plain host DTOs exactly once. The
tuple adapter consumes a fixed array of branded fields inside that same
invocation, while the list adapter folds one flat homogeneous DTO sequence.
No `BuiltTerm` crosses the HRTB invocation. The adapters retain no resident
roots, describe no recursive term tree, and create no construction macro or
root authority.

`ResumeContext` is single-use and thread-bound. Its independent terminal latch
moves from `Unattempted` to `Failed` before an install, then to `Returned` or
`Raised` only after destination publication commits. The scheduler consumes
that latch after ordinary return or unwind, so dropping a disposition or
returning a contradictory error cannot hide a committed result. Build,
destination, or exception-install rejection leaves the terminal failed and
publishes no partial X0 or exception holder.

The process's `MailboxAwait` state owns one move-only `MailboxResumeRecipe`
while parked, beside reference identities, deadline, cleanup authority, and
scan state. The recipe contains no raw `ExecutionWord` or `TermRef`, but may own
typed plain data and exact detached resources. It has zero mutable process-word
roots; zero-root does not mean scalar-only or ownership-free.

Resolution takes the complete await state before the recipe consumes exactly
one of `Message(TermRef<'_>)`, `TimedOut`, or `Interrupted` under the same
`ResumeContext`. Successful installation commits builder transfers.
Construction failure, panic containment, or destination-install failure rolls
back unpublished allocations and releases acquired or untransferred resources
once. Cancellation and process exit take and drop the recipe without invoking
it. Await-install failure consumes and retires the candidate recipe exactly
once, returns a typed failure without the recipe, and leaves no parked owner.
Raw and state-returning built-ins construct through the context builder. The
old raw trap and mailbox-result constructors are deleted in the selected
migration build; neither trap nor mailbox-await support is disabled.

Selected `YieldingBifContinuation` implementations remain non-`Send`, but
retain only scalar or host state plus opaque `YieldingRootId` values. The
interpreter slab, not the continuation, owns and enumerates their execution
words. `DeferredMessageBuilder` is a separate process-owned protocol: selected
builders still expose their actual resident execution-word fields through its
exact root visitor. Neither protocol becomes an async future or a Fragment
owner.

`TrapCompletion`, `ResumeContext`, `YieldingRootId`, and the interpreter slab
are internal kernel coordination. They do not replace the typed `#[bif]`,
codec, `TermRef`, `OwnedTerm`, and standard return or raise surfaces used by
native authors. Higher layers adapt those authoring verbs to this crate's
single-use terminals without exposing a root identifier or execution word.

This vocabulary is a bounded authority cut. It does not claim that every
dirty, code-service, mailbox, or manual native producer has joined the recipe
and resident-exception boundary. Those routes retain their existing explicit
owners until their complete producer and consumer boundary migrates.

`ApplyFunContinuation` stores resumable state for higher-order list, map, and
ETS operations. Algorithm drivers live in their BIF crates. Every stored term
must pass through `visit_term_roots_mut`; the visitor avoids collector-time
iterator allocation. The arena build also detaches the continuation before it
survives another scheduler slot. `term_root_count` is exhaustive over the same
typed variants and supplies the scheduler's nonmutating capacity declaration.

`ApplyFunExecution` describes whether the selected callback is entered,
awaiting callable-generation admission, or, in the default runtime, waiting
to enter the shared MFA dispatcher or an absent module's load flight. The
default external-MFA carrier owns the exact fun and ordered arguments before
registers, a sentinel, or a callee owner are installed. Wrapper and activation
refusals restore that carrier without replaying the higher-order BIF. A stock
autoload fallthrough converts it to the unentered external-autoload carrier,
which retains the same roots but no sentinel, callee owner, or instruction
pointer. Both carriers participate in the exhaustive root and arena-detach
contracts.

`BifFn`, `BifRegistration`, `BifVisibility`, and `BifDeclaration` are the
shared stateless-BIF inventory vocabulary. `BifVisibility` distinguishes an
ordinary externally resolvable body from an OTP-style private NIF helper that
only its loaded module's local stub may bind. `BifCostModel` is the executable
descriptor vocabulary:
`Constant` holds flat costs and `NativeCallback` holds both the dynamic callback
and its authored expression. Keeping the expression with the callback gives
dispatch and census code one authoritative representation. `extra_reductions`
lets a synchronous whole-term walk report work discovered by its single
traversal. Charges saturate at `u32::MAX` and are drained immediately after
dispatch.

`BifCostMetadata` is the cold audit vocabulary attached to registrations. It
records `DeclaredBifCostProvenance`, `ReductionChargeOwner`, `BifSchedule`, the
authoring surface, and the source cost expression's kind. Non-callback source
spelling lives there; a dynamic expression lives only in
`BifCostModel::NativeCallback`. The metadata has const constructors and
deliberately has no `Default` implementation. Manual registrations that cannot
supply the source evidence are marked legacy and incomplete. It is descriptive:
runtime dispatch does not branch on it. `EmbeddedBifCostOverlay` is the narrow
construction-time exception: its resolver reads the declaration axes once to
admit only normal, descriptor-owned DREAM defaults, then returns an executable
model plus `SourceExplicit`, `EmbeddedOverlay`, or `SourceDefault` provenance.
Its exact key is pole + MFA + native package + Rust origin.

`BifRegistration` also retains its declaring Cargo package and Rust module path
so an executable-level census can distinguish linked declarations without
using function-pointer addresses. Cross-inventory composition belongs to the
executable composition root, not this foundation crate.

Under `term-heap-kernel-migration`, `BifFn` and `BifRegistration` are absent.
The selected stateless executable inventory lives in `dreamvm-bif-traits` and
does not admit an owning `Term` argument slice. Declaration metadata,
visibility, and the shared cost-policy vocabulary remain in this crate.

## Other public types

`AppEnvLookupError` preserves a concrete runtime source without exposing
interpreter or ETS error types through application-configuration APIs. A
missing application key remains an ordinary optional result; this error means
the lookup itself failed.

## Deferred

- Migrate workspace uses of the historical `*_no_interner` constructors to
  the clean names, then remove the hidden aliases. The old atom-interner API
  was unused and has been removed.
- Replace generic `Exception::error(atom)` calls with named constructors where
  OTP defines a prebuilt code. Crypto contains many historical `badarg` and
  `notsup` examples; the visible reasons are correct, but their internal
  reason-code metadata is currently zero.
- Decide whether `Exception`'s public fields should become read-only accessors
  plus focused builders. Direct mutation is useful to the interpreter today,
  but it also permits inconsistent flag/optional-field combinations.
- Revisit a lower shared execution-protocol crate if continuation growth makes
  the current `dreamvm-error` placement harder to understand than the added
  crate and dependency edges.

## Out of scope

- Bytecode unwinding and live frame materialization belong to
  `dreamvm-interp`.
- Link, monitor, signal, and mailbox execution belong to `dreamvm-process` and
  the scheduler.
- BIF authoring, argument decoding, and panic isolation belong to the BIF
  macro and traits crates.
- Crash reports and logging sinks belong to the operations layers.

## Verification

Unit and integration tests cover every defined reason code used by a public
constructor, reason shapes, primary flags, bounded stacktrace behavior,
ownership round trips, complete root traversal, application-error sources,
and reduction accounting. The committed oracle checks exception class and
reason shapes against the OTP version pinned in `mise.toml`.

Run:

```bash
cargo test -p dreamvm-error
cargo test -p dreamvm-error --features unsafe-arena
cargo test -p dreamvm-error --doc
```

End-to-end unwind, mailbox-await, CPU-yielding, and higher-order continuation
behavior is covered by the interpreter and scheduler suites. Follow the
[working loop](../process/loop.md) for checkpoint and integration validation.
