# `dreamvm-bif-traits`

Layer: 5 (see `crates/xtask/src/main.rs::layer_map`).

## Purpose

This crate defines the lexical boundary for stateless native BIFs. A `#[bif]`
body receives `NativeCall<'call>` and `BifArgs<'call>`, and returns
`NativeOutcome<'call>`. The call brand prevents an argument view or installed
result from outliving the call. The crate contains no process heap, scheduler,
or BIF implementation.

`NativeCall::return_prepared_atom_ref` checks the same call brand and terminal
preflight as the owned fixed-atom return. Its backend may consume an already
prepared owner after validating the borrowed identity. The default clones into
the original owned installer. The borrowed reference never becomes a result
or retained call owner.

`NativeCall::return_pid_ref` lends a canonical identity only for installation.
The exact Internal VM and numeric identity under the current process binding
may stage a rootless current-PID recipe;
settlement encodes the same interpreter PID under its actual heap's VM proof.
The recipe retains no PID, VM handle or pin. Other identities and backends use
the existing owned semantic builder after the same brand and terminal checks.

Native tuple and ordered atom-map returns project their branded handles directly
from the original slices into the canonical term builder. Required recipe
storage, complete fixed-key order validation and foreign-handle qualification
remain there; no temporary adapter vector or extra atom owner is retained.

The hidden owned-atom installer consumes the original atom on immediate
acceptance and returns that same owner on decline. The ordinary semantic-build
fallback therefore needs no speculative atom clone; call branding, terminal
preflight and destination refusal remain at their original boundaries.

The ordinary BIF inventory contains only this selected callback form. The
old owning `Term` and `Exception` callback, `Env` and `BifProcess` callback
registries, and native-spawn environment forwarder are retired. Process
effects and higher-order execution are owned by the process and interpreter
layers. A BIF that cannot be expressed by the lexical stateless contract uses
a named process or runtime operation with its own holder and terminal.
Every Cargo composition exposes this boundary; the crate has no migration
feature or alternate owning-value callback vocabulary.

Prepared binary ranges carry a private original-argument ordinal only when
lent directly by `BifArgs`. A return build resolves that ordinal through its
admitted argument cohort and uses the term owner's source-rooted match view.
Nested term projections and ranges whose source is not admitted keep the
portable path. The scalar ordinal grants no storage authority; the installer
qualifies the exact source carrier and window under the current lease.

## Public surface

- `NativeCall`, `BifArgs`, `TermScope`, and `TermRef` lend arguments through a
  destination owner. A body can inspect atoms, numbers, binaries, tuples,
  lists, resource payloads, and both equality relations without obtaining a raw
  execution word or another owning value.
- `TermRef::with_tuple` lends one branded `TupleRef` for related field reads.
  Its children retain the lexical call brand, so BIFs can pin several fields
  for one destination build while reusing the tuple's exact source coordinate.
- `NativeBuild`, `NativePinned`, and the typed build and exception outcomes
  prepare destination-owned results. Prepared roots remain tied to the call
  until installation or a contained failure terminal.
- `BadOption`, `BadType` and `TimerTime` preserve OTP's EEP 54 `badopt`,
  `badtype` and `time` causes with the original lexical call arguments. The
  scheduler builds the error-info map in the caller's destination under its
  complete inventory.
- The fixed `NoRuntime` exception preserves the catchable `error:no_runtime`
  result of a native I/O call made without an async runtime.
- `ErrorName` retains a static named error reason, including POSIX atoms, and
  `ExitBadarg` retains the exit class for the native socket option boundary.
- `SocketInvalidState` carries OTP's `{invalid, state}` reason when one
  process queues a second accept on the same modern listener. The scheduler
  builds that reason in the destination process with the native call frame.
- `SocketInvalidHow` pins the rejected lexical shutdown direction. The
  scheduler builds OTP's `{invalid, {how, How}}` reason with the original
  value in the destination process.
- `SocketInvalidData` retains the rejected lexical registry-control value.
  The same destination transaction builds OTP's `{invalid, {data, Value}}`
  reason while the complete inventory retains its source.
- `CryptoNifError` carries the pinned C source location, argument ordinal,
  and diagnostic text for a structured crypto private-NIF reason. The
  scheduler installs it with the original arguments and private-NIF frame.
- `BifRegistration` is the link-time inventory record for a higher-ranked
  stateless callback. Cost metadata and executable-embedded overlays resolve
  once during table construction; dispatch uses the completed model.
- `NifCallTermDocument` is an immutable source-free semantic document used
  by the selected Rustler bridge. Its bounded builder visits `OwnedTerm`
  without materializing the retired owning `Term` representation. Constructed
  list cells and maps retain immutable child documents. Flat list documents
  share one head vector and expose constant-size tail views, so a long vector
  has no recursive document drop chain. Map construction applies exact
  duplicate-key replacement before destination encoding. A
  constructed magic reference retains its resource payload shell while
  comparing by canonical reference identity.
  Binary arguments can retain an immutable backing window through the bounded
  visitor without retaining their Fragment or resident word. Native records
  preserve the observed VM atom indices and arrange document children in field
  definition order, including nested records; portable hashing uses the same
  indices to recover OTP's value order.
- `NifCallProcessEnv` lends native callbacks optional process identity, atom
  admission, source-free ETF decoding, and document sends without exposing a
  resident word or process table. Module initialization stages its sends until
  admission commits; ordinary normal and dirty callbacks settle sends before
  returning to the callback body. `NifCallOutcome` retains the actual return or
  exception across destination retries, including catchable `nif_panicked`.
- `NifResourceCallbackEnv` lends destructor and DOWN callbacks VM identity,
  atom admission, source-free ETF decoding, local process queries, and
  no-sender document delivery. UTF-8 and Latin-1 admission failures are typed
  `SystemLimit`; no raw term or caller process enters this environment.
- `TermRef::retain_resource` clones an opaque native resource handle from a
  lexical argument for socket and other asynchronous operations. The handle
  retains the allocation without retaining its process word or RegionSet owner;
  the consumer validates the payload type before using it.
- `ExportLookup`, `TraceMatchSpecTarget`, `TraceCodeBarrier`, `KernelMask`,
  `Sig`, `ProcessSummary`, and `MemoryStats` carry runtime-neutral vocabulary.
  `LocalPidDomain` is an opaque membership proof for a genuine local PID.

## Ownership and safety

`TermScopeBackend` is a hidden implementation seam supplied by the running
process. It lends lower `RegionSetTermRef` views only through higher-ranked
visitors. The lexical `TermRef` handle is copyable during its callback but is
neither `Send` nor `Sync`. It cannot reveal a raw word, owner coordinate, or
root slot. Structured walks are iterative, reserve before mutation, and
report typed storage or projection failures.
`TermRef::with_tuple` similarly lends a non-escaping, call-branded tuple view.
Its `TupleRef::with_element` children retain the same brand needed by
`NativeCall::pin`, while the underlying term owner validates the exact tuple
once for the complete field-read callback.
`TermRef::visit_atom_map_list` visits one named map list under that same call
borrow, projecting source-free fields without detaching its value. Its socket
consumer captures only validated source-address bytes for the host syscall.
`TermRef::atom_map_iodata` copies one named map value into initialized bytes
without lending a nested owner. Its iterative grammar accepts nested lists
and whole-byte binary tails, rejects active cycles, and permits shared tails.
`BifArgs::with_term_ref_pair` joins two arguments to the same resident owner.
Their call-branded `TermRef` views can answer physical tagged-word identity
as a boolean for `erts_debug:same/2`, without exposing either word.
`TermRef::bounded_map_pairs` returns a source-free bounded lexical view of
Flat or Hybrid map pairs for selected NIF argument decoding.
Native-record metadata is borrowed through `TermRef::with_native_record`;
`with_native_record_field` lends a field child only inside the same owner
read, so a BIF can return that child without detaching it. The metadata comes
from the source record's actual definition tuple. A shallow native-record
build retains that exact definition while applying field updates; it does not
synthesize another definition from equal metadata.

The runtime's `NativeCallBackend` joins the current process owner to the
complete argument cohort. It prepares returns and exceptions under that
owner; `NativeOutcome` carries the selected installed terminal, trap future,
yielding start, or mailbox-await start. This crate never schedules or publishes
one of those effects itself.

A hidden remaining-allowance query lends a scalar snapshot to bounded native
producers. Backends without an active invocation return zero; already charged
callback work reduces the snapshot. It grants no heap or scheduling authority.

A selected decoder can stage retained aligned bytes and scalar options as a
source-free result recipe. The original argument read ends before the runtime
attempts the shared measured cursor writer. Successful construction publishes
through the existing result target; unsupported work or capacity rejoins the
original yielding decoder. No mutable heap or execution word enters the BIF
body, and call branding and the single terminal latch remain unchanged.

Selected socket lifecycle callbacks can additionally borrow the scheduler's
source-free registry sender through that same backend. Preparation admits the
exact registered destination, canonical Arrival batch and owner-local action
storage before descriptor mutation. Commit publishes after mutation without
borrowing the Task or caller heap. The sender loan ends with the original
callback; it is neither retained by a future nor exposed as a general send API.
A publication incident returns to the call's original retirement-incident seat.
Unsupported off-slot test backends retain their existing native inbox producer.

Return-build installation transfers the already admitted scalar pin-ordinal
buffer into its backend in exact root order. The original backend still owns
the actual pinned terms across acceptance or refusal. The interpreter admits
argument storage before boxing that same buffer into its existing terminal;
it does not reserve or copy a second ordinal buffer. Public `NativeCall`
arguments, call brands and terminal-latch behavior are unchanged.

The private `NativeCall` retirement-incident handoff leaves an already staged
terminal unchanged. The selected stateless backend borrows the original cold
operation cohort's incident seat and retains its first incident without
allocation. Unsupported backends and already-retained refusals return the exact
payload with distinct typed reasons. The producer independently retires every
detached owner and contains later incidents.

Trace-session traversal preadmits its canonical extent of typed handle and
optional removed-row seats through the same `NativeCall` backend before any
weak upgrade or mutation. The validated one-shot resolver retains the exact
upgraded owner before a liveness result escapes. The allocation-free handoff retains the
removed `TraceRegistry` until the original stateless owner releases its heap
loan. This original-owner API uses the shared-layer `dreamvm-trace` vocabulary;
that crate depends only on terms and canonical symbols, preserving the layer
DAG. It introduces no registry, callback collector, or opaque graph owner.

The canonical sequential sibling cursor traversal keeps sequential comparison,
hashing and canonical map-pair traversal on one immutable bounded document's
sibling links. Constructed documents retain indexed child access, and public
random child projection remains unchanged. Stable key sorting, last-duplicate
selection and iterative task order are unchanged.

Owned binary returns preflight their complete cursor extent before moving
large buffers into retained backing. A binary pair includes both payloads and
its tuple in that check. Refused words or cold seats preserve the original
buffers; later refusal preserves the same retained backing for prepared-binary
fallback. Accepted large results share the original allocation, while values
through 64 bytes copy inline. `return_inline_binary` carries bounded bytes in
the writer itself, avoiding a temporary payload vector on a fitting return.

## BEAM behavior

`BifArgs` holds the exact evaluated argument cohort. `TermRef` equality,
ordering, integer classification, binary windows, and list traversal delegate
to selected RegionSet semantics. Cost metadata distinguishes explicit source
costs from macro defaults and permits a reviewed embedded override only for
an eligible normal descriptor-owned default. The dispatch table validates
exact overlay keys before use. `NativeCall` owns a saturating scalar receipt
for actual work beyond that descriptor. It survives a caught body panic or
refusal, drains to zero once, and never retains a process root or runtime
owner. The interpreter scales and charges that receipt before handling the
selected outcome; terminal installation retries do not repeat its charge.

The selected callback signature is intentionally distinct from Rustler's
external ABI. The Rustler bridge converts source-free documents and native
resource leases at its own boundary; this crate grants it no process-owner
projection or `Term` compatibility owner.

## Dependencies and verification

`dreamvm-term` supplies the selected value and identity vocabulary;
`dreamvm-error` supplies trap and yielding carriers; `erly-symbols` supplies
canonical atoms. `inventory` collects selected BIF registrations. The
scheduler-thread marker is only a scoped Rustler dispatch classifier.

Focused selected tests cover lexical projection, bounded construction,
trapping outcomes, registration cost precedence, semantic documents, and
opaque owner boundaries. Runtime crates run real `.beam` differential oracles
for observable BIF behavior. The final integrated candidate also runs the
workspace gate, nextest, and one preflight.

The export projection can return a fallible immutable batch of canonical
function identities for a trace operation. It reads the same callable snapshot
as dispatch and export membership; it neither installs breakpoints nor retains
a second registry. The runtime caller validates its publication generation
around that snapshot and handles allocation refusal before trace mutation.

Selected trace preparation debits visited flag cells, canonical function
snapshot extents, concrete key storage, and final registry scans against the
running slot before performing that work. Publication still holds one trace
write lock through its generation-qualified commit; it never yields while
locked. Retaining budget-limited preparation across service turns remains
unfinished.

Process-independent selected NIF environments expose no caller identity.
The optional self query follows OTP's `enif_self` refusal; the Rustler facade
preserves its documented panic when `Env::pid` is called without a process.
This representation does not activate custom tracer callback execution.

The process-independent NIF adapter borrows the existing resource callback
environment for VM atom, reference, decoding and no-sender delivery operations.
Its identity query remains None and it acquires no process storage or quota.

The purpose-specific trace admission cohort lends exact callback ownership and
scoped current-code publication exclusion across caller, queued request and
target service. It owns no tracer State or resident words. Callback invocation
uses the existing process-independent VM environment outside guards; the
publication capability invokes one prepared transaction after exact VM and
code qualification. Neither an extracted code owner nor reusable scalar
approval crosses this boundary. Cleanup incidents retain their owned payload
for contained caller retirement.

Meta-call callback transport moves the existing event owner through a typed
`SelectedMetaTraceCallbackOwner` interface between pre-match probes and trace
emission. Its implementation retains one loaded generation and resource
capability, completed probe outcomes and detached State. It carries no resident
words and does not acquire a tracer transaction permission. The interpreter
may retain this move-only owner through semantic retries; final retirement
belongs to the scheduler's postlease cleanup boundary.

A projected synchronous return classifies small integers and nil inside
the original qualified term borrow. These portable scalars use the existing
owner-scoped terminal and destination publication without creating a resident
pin or semantic build. Other projected values keep their original pinned
return, retry, inventory and source-retirement protocol. Fixed atom terminals
for irreversible effects still validate their exact preprepared destination.

`TermRef::bitstring_is_inline` forwards the term owner's qualified storage
observation within the original lexical call. It exposes no binary carrier,
descriptor coordinate or owner and does not classify from visible length.

Brand-checked small and nil returns share the existing owner-local immediate
terminals used by qualified term returns. Small values validate canonical
representability before backend admission. A declined terminal or invalid
small value retains the original semantic-build path and error precedence;
only successful installation latches the call. No recipe or root cohort is
allocated for an accepted immediate return.

Callback documents retain a canonical Port identity as a scalar subject.
The semantic view and selected NIF builder consume that same identity, so
Port trace_status probes use the actual Port rather than a substitute PID.

`MapValueRef` lends fields whose storage may be a resident word or an
immutable map Store root. Unlike a pinned native argument, it has no result
installation or ownership conversion. Scalar reads and nested tuple/list/map
reads remain inside higher-ranked callbacks and on the original thread.
Map lookup takes an explicit work bound; exceeding it is an error rather than
an absent field. Typed application decoders own only their decoded values.
