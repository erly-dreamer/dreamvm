# dreamvm-interp

The selected integer native backend uses bounded ABI 2.1 machine-child calls
through the existing entry requests, original bank/root loans and entered
escape transaction. The temporary machine-child feature selector is removed;
ordinary BEAM and interpreter-only compositions retain their existing feature
boundaries. Unsupported or refused admission preserves canonical dispatch.
This introduces no alternate process, generation, collection or observer owner.

Equality guards and arithmetic `is_lt`/`is_ge` guards decide through the
same borrowed readers as comparison BIFs, before requesting a lexical
semantic workspace. They do not retain an
instruction barrier, yield for comparison work, admit child roots, or charge
per-pair reductions. Generated term-control exact guards share that helper;
other semantic operations retain their existing lexical workspace.


An accepted receive wait discards its dead X-register values before returning
the wait outcome. Y slots and retained operation holders keep their original
root roles. A receive timeout is classified before that frontier; its original
process flag retains finite or infinity acceptance through unmatched wakes,
so reentry neither reads discarded arguments nor rearms a finite timer.
Zero timeouts, pending-message retries, errors and ordinary yields retain
their existing X-register behavior.

A successful selected self-GC external call commits its X0 result and retires
dead X values above it before the requested collection. Its original call
metadata distinguishes `call_ext` and tail external calls from inline BIF and
native-entry sites. Y slots and independent operation holders keep their
original root roles. This prevents the synchronous OTP GC wrapper's discarded
option record from surviving the collection merely through stale X storage.

Fitting selected monitor and demonitor external calls apply the same
post-return collection predicate as owning process-BIF settlement. A successful
non-tail call publishes its result and advances once before yielding for
existing collection pressure. Post-publication containment keeps its original
terminal precedence.

An unsent busy-port send retains the same selected send holder and original
argument roots. Its non-reusable attempt generation and instruction position
qualify the drain-only resume. Successful resumption retires that attempt and
returns to ordinary dispatch, which resolves the authored destination and
emits the next actual send attempt. Accepted writes are never replayed.

A canonical heavy BIF invoked by an authored external tail call retains its
wrapper Return receipt separately from body work. Its original process-call
metadata qualifies that debit after successful result publication. Running
self introspection uses the original call. Canonical foreign process-info
redirects to the real OTP receive helper and carries the original wrapper's
successful Return on the exact cold frame attachment; the helper pays its own
entry, receive and Return. Real trace metadata shares that attachment without
fabricating a trace mark or growing ordinary frames. Other asynchronous
admission attaches the receipt only to its genuine future's recipe. Refusal retains that recipe's
unspent receipt, and a synthetic close cannot inherit it after cancellation.
Non-tail and inline calls, synthetic native entries and custom providers
acquire no wrapper debit. A pending tail-return flag alone carries control
flow and cannot bill an already paid native Return again.

Fixed BIF opcodes resolved through a process-provider alias retain the original
inline call owner during scheduler settlement. Exact replay validation precedes
consumption of a completed terminal; only unfinished calls materialize and invoke
the provider. Completed return and exception replay uses the existing one-shot
consumer, including destination, code-owner and site qualification.

Remote `erts_internal:process_flag/3` materializes its original operands in
the existing inline process-call holder. The provider executes once, and its
rootless reference result stays in the existing one-shot terminal while the
original flag/value cohort detaches in bounded slices. The same running root
inventory refreshes the session across collection. Replay consumes that
terminal instead of invoking the provider or minting another reference.
The holder shares the completed immutable cohort with the issued signal and
retains its own share in the existing retirement owner until caller lease
restoration. Preparation refusal and rejected publication therefore cannot
perform the final resource drop under that lease. Cancellation moves the
original source and inert detach cancellation into the same retirement owner.

Native catalog entries exclude generated builtin coordinates from exception
frames. The original native-entry intercept distinguishes exported apply
instruction wrappers: their exact current function retains its genuine frame,
including behind a synthetic argument/error-info prefix. Ordinary call-fun
opcodes and other generated builtin entries keep their existing frame policy.

Native fun application uses the real embedded
`dreamvm_native_apply:apply/2` tail-call bridge for ordinary `apply/2`.
The unpublished original-heap X0 and X1 contain the fun and proper argument
list. Actual bridge code supplies current-function and exception coordinates
without loading OTP erlang code or injecting a dispatcher step. Its genuine
entry frame remains on badfun and badarity and is eliminated after successful
tail entry. Unresolved native MFAs use the same module's apply/3 entry with
original module/function atoms and a proper list in X0 through X2. The
ordinary opcode owns service replay, callable admission, errors and code loading for both
entries. No initial native loaded-only marker changes those rules.
Wire local-fun metadata resolves its lambda against that invocation's already
admitted callable owner. A current module snapshot cannot supply the old
generation's label. Missing matching lambda metadata follows ordinary badfun
materialization instead of entering an unresolved label.
No second fun resolver or dormant callable-generation lease is introduced.
Initial and called-body targets share ordinary loading policy.

ETS combined first/last lookup calls select a live endpoint from the same
version-bound raw-key cursor used by ordinary navigation. The existing selected
lookup retains that exact key and complete object cohort through bounded import
and postlease retirement. Endpoints need no anchor comparison; deleted fixed
seats are skipped before selection. Read-access and table validation use the
original point holder, without a second first/lookup observation.
Endpoint failures retain the original locator or access classification through
holder retirement. Their failing BIF frame uses the canonical ETS formatter and
the pinned `id`, `type`, or `access` cause, including direct process entry.
The same private public-point descriptors select ordinary calls and enumerate
their canonical OTP BIF subset into the native process-entry catalog, including
exact overload arities. A direct builtin spawn or hibernate target re-enters the
same selected operation rather than the loaded OTP stub. Higher-level wrappers,
including ETS folds, retain their original loaded BEAM entry and callback
continuations. Registration policy for other native providers is unchanged.

Native process-entry images retain ordinary tail dispatch and return custody.
Their constructor-owned origin makes the current internal instruction coordinate
absent from exception caller frames. The original synthetic failing-BIF frame,
including arguments and error info, remains in its exception roles. Explicit
user raises therefore have no caller at a root native entry, while a genuine
BIF failure retains its own frame. Real BEAM callback frames remain unchanged.

Selected execution snapshots read the current canonical VM backtrace depth at
both running and parked target owners. Execution capture follows the already
parsed keys: scalar-only requests still validate their dispatch owner but skip
frame reservation, call-stack walking and backtrace formatting. Requested
nonzero stacktraces and backtraces retain the same frame cap and projections,
including an empty current stacktrace at depth zero and configured depths
above the default. A simultaneously requested backtrace still captures its
prefix. No new snapshot owner or process-local depth cache is introduced. OTP's
`erl_bif_info.c::current_stacktrace` supplies the configured
`erts_backtrace_depth` to its frame builder. `current_location` is preserved
across applied process BIF execution by resolving the caller's module line table
at `self.ip` (or caller return IP), carrying `Option<(String, u32)>` into
`SelectedIntrospectExecutionSnapshot` for scheduler projection as `[{file, File}, {line, Line}]`
proplist entries, matching OTP `erl_bif_info.c::current_function` and `erts_build_mfa_item`.

Selected dictionary introspection shares one preparation helper between BEAM
and native execution homes. It pins original dictionary words under the same
heap scope and returns ordinals into the original transient pin vector. The
Lookup keys compare exactly, following OTP `erts_pd_hash_get`, so integer and
float keys remain distinct. The caller keeps pins alive through answer
construction; this seam adds no copied
dictionary, independently rooted words, or alternate snapshot algorithm.

The native-home dictionary seam moves the original dictionary Vec directly.
The detached owner keeps its key/value words in the complete root inventory of
the same original heap, including collection relocation. Installation requires
an empty interpreter dictionary and that heap's exclusive lease; the seam
creates no copied values or independent owning terms.

A local Rustler NIF marker requires its exact module generation to own loaded
resources. Before activation it advances into the original BEAM stub, preserving
that wrapper's exception instead of admitting a callback or faulting dispatch.
External Rustler calls select current code; local markers use their retained
generation.

The immutable native reader may reuse one successfully qualified fixed counter
result word and its borrowed canonical atom. A changed word requalifies through
the original early word check and later atom validation. The observation ends
with the reader before publication, suspension or collection. Provider,
visibility, cost, budget, result staging and the atomic effect stay fresh.

The same reader can carry its original fixed-atom owner through call preparation
and the existing `ReturnAtom` terminal, then reuse that owner after exact return
validation. The backend consumes its prepared owner only after checking the
borrowed identity. Failures retain ordinary retirement; no borrowed terminal
or new root shape is introduced. The owner retires with the reader.

The uninterrupted native reader may reuse one successful canonical argument-
forwarding shape for the same exact original word pair. Its immutable heap
loan excludes movement and graph-edge mutation. Provider identity and reduction
cost qualify every call, including reuse; another pair replaces the observation.
The scalar observation retires with the reader before publication, suspension
or collection. Failed probes retain ordinary canonical execution.

Successful interpreter instructions select one pending owner-local action
through the original resident backend. The selection consumes self-GC before
system-task yield before self-signal drain, leaving later requests pending.
Nonpreemptible execution retains both yield requests. Ordinary and inline
stateless completion use the same postlude; no shadow flag or queue is added.

Fitting Small arithmetic opcodes run directly when their resident semantic
holder is empty and the slot has no lexical workspace or an idle one. A
missing optional workspace carries no operation or instruction barrier and
does not require preparing a stateless BIF holder. Committing a paid call
clears that receipt's dispatch gate along with its owner; it does not raise
an empty obligation for the next instruction.

The native reader keeps one borrowed scalar match context/window for its exact
inert word. Reusing that word avoids repeated directory and window validation;
another word replaces the borrow. The term owner refreshes the original cursor
and commits it only after canonical outputs are prepared. The same evaluator
handles owned and borrowed sources. This view stays inside the uninterrupted
reader and drops before publication, collection or suspension.

Scalar native bit-syntax handoffs reuse the original match-context evaluator
under the invocation reader. Context type and backing bounds are checked before
reading; all output words are prepared before the original term owner commits
its cursor. Mismatch follows the exact loaded failure label without cursor
mutation. Unsupported commands, context creation and non-scalar output keep
ordinary before-instruction execution. The generated body has no binary address.

Whole stopped-owner transfer preadmits forward and source-local inverse
storage while the complete original interpreter inventory remains visitable.
Withdrawal preserves every original field, operation nonce and progress stage.
The inert carrier exposes no projection or resume authority. Restoration
qualifies all holders against the original installed heap before consuming its
unique receipt. Source rollback reuses its original inverse buffers. Scheduler
seating, complete inventory and RunLease remain separate required authorities;
this candidate does not enable production movement.

Ordinary `bs_match` nominates only its stopped instruction coordinate and
operation nonce for same-slot settlement. The original dispatch owner retains
its immutable command metadata. Destination reservation precedes the source
and old-destination snapshots; evaluation uses the canonical match evaluator.
A fitting tail transaction publishes the complete context-first result cohort
and advances once. Mismatch changes no destination. Capacity misses retire
only provisional plan and pin custody, then admit the original stateless holder
with the same nonce and exact deferred opcode debit, including a zero native
continuation debit. Its ordinary replay retains the original owner and snapshots.
Bounded ephemeral value and result scratch uses inline storage; wider command
groups retain fallible spill admission before extraction or construction.
Fitting destination receipts are retained from the original reservation pass,
before operand snapshots. Wider command groups preserve destination
reservation before fallible receipt-storage admission.

Fitting scalar match completion prepares its entire Small result cohort before
returning a cursor intent to the same source loan. The term owner commits that
bounded cursor before the interpreter publishes its already admitted register
slots. This avoids reopening the heap/window solely for a cursor update.
Mismatch, output refusal and ordinary non-scalar builds retain their original
publication ordering and opcode debit.

Ordinary local calls decline native BIF resolution when the current table has
no public provider for that module. Code-query and runtime-debugger helpers
are entered only at their admitted arities. Exact callee, trace, frame and
provider checks remain in their existing consumers.

Writable settlement and initialization requests keep their ordinary lexical
markers. Their inert transfer custody retains only the original scalar
generation, resume position and register extents, without projection or writer
authority. Restored requests still pass the original resident holder's
validation before settlement.

Process-call and materialized-target custody reuses the same exact rootless
interpreter conversion as the whole carrier. It preserves the original
generation, module ownership and destination coordinates. It exposes no
arguments or executable words, and restoration still requires the original
resident consumer's validation before use.

Stateless BIF request custody uses the same typed transfer contract for its
nested inline admission. The scheduler prepares forward and source-rollback
storage while the request remains live, then restores the same request flight
against the installed original heap before dispatch can resume.

Selected `code:get_object_code/1` reads the canonical code-path source without
loading or activating a module. Its retained code-service reply owns the raw
bytes and absolute filename through complete-root result publication. Missing
or unreadable sources and non-basename module names return `error`, matching
OTP's code-server query; virtual sources use the same code-path reader as loads.

Dynamic apply retains the original resident atom registry coordinates while
projecting its module and function. Loaded error-handler helpers republish
those exact canonical atoms; name-only lookup wrappers with dummy indices
cannot serve as resident return or argument words.

The inactive selected memory improper-tail plan qualifies the original public
`erlang:memory/1` BIF before building OTP's private `memory_1/2` argument and
recursive frames, the `memory/1` wrapper frame, and the current caller stack.
The tail remains an inventoried root; the memory record is source-free scalar
data captured by the eventual producer.

Ordinary `PutList` first attempts fitting construction through the dispatcher's
current heap lender. Its original dispatch owner and X/Y registers retain every
source. Register qualification precedes destination reservation and scalar
literal preparation; destination domain admission precedes atom resolution.
Resolved atoms preserve canonical identity, generation and reserved fields.
Successful nonmoving publication advances the destination, nonce and IP once,
retaining the instruction debit already paid by dispatch. Preparation refusal
restores the original unpaid budget. No collection or yield occurs in this loan.

Ordinary `PutTuple` uses the same lender and shared settlement preparation with
exact opcode, destination and arity coordinates. Its ordered register checks,
scalar preparation and atom resolution follow the same publication contract.
Module image operands, foreign module qualification or capacity misses retain
the original source-free request for stopped settlement and complete-root
fallback. The stopped wrapper charges only successful fitting publication;
promotion into the canonical stateless holder consumes the original nonce,
rather than reserving a second operation. No source loan crosses literal import,
collection or yield.

Canonical data-construction fallback selects its argument roots as the logical
prefix `0..root_count`, without allocating a duplicate ordinal array. The same
resident build terminal retains explicit ordered selections for native and BIF
recipes, including duplicates. Both selections pin words from the original
holder and preserve the plan's local-root ordering and retry protocol.

Selected `prim_file:open/2` receives the same original code-path virtual-reader
projection as selected loader reads. Its file continuation owns that snapshot;
no new registry or file-server dispatch is introduced.

Selected call and send trace admission reads the canonical resident sensitive
flag before snapshotting session routes. The registry retains associations so
clearing sensitivity restores tracing; no second suppression flag is stored.

The loaded `erlang:open_port/2` wrapper owns raw start-error translation.
Selected admission intercepts `erts_internal:open_port/2`; its retained Home
completion returns the original error atom only to that primitive caller.
The wrapper then raises with its original arguments and error information.

Original Port-start result completion validates the same inventoried source
and armed request before consuming either. Error completion resolves its atom
through the current term scope first; refusal retains the result seat and
continuation. Once the invoking task is gone, its original armed metadata
can retire independently after loans. The task's terminal cleanup retains
responsibility for its result root and tail credit.

Ordinary fresh binary construction retains phase-one admission and ordered put
failure precedence. After all puts, the same finalized writer root retains a
small completed payload while canonical inline destination installation retries.
The original holder inventories that root; retries cannot repeat encoding,
writer finalization or the copied-bit charge. Append writers and large ordinary
results retain their existing leased publication law. The inline distinction is
the pinned ordinary bitstring rule, not a separate driver packing policy.

Classic socket birth retains its parsed dormant plan in the original selected
port recipe. Its request keeps the exact module, IP and destination coordinates;
the original argument prefix remains in the ordinary interpreter inventory.
The recipe is an inactive prerequisite until scheduler publication and
postlease cancellation consume that same request.

Local asynchronous spawn reply tags are pinned through the exact retained
process-BIF call and rooted options role. The tag projection exposes no
execution word outside the current process term scope.
Selected `ets:info/1` shares the locator, access and result publication path
with `info/2`. A missing valid table returns `undefined`; a live table retains
its frozen ordinary metadata cohort until the caller's complete result plan
is installed. The aggregate excludes the separate binary-info iterator.

`BsGetPosition` publishes a qualified resident cursor directly when it fits
the canonical small integer range. It reads the source before writing an
aliased destination. Larger positions and activated operands retain the
canonical selected build path; no context cursor is mutated.

Selected socket open, accept, peeloff, close and registry-option callbacks
retain their rootless successful result under the original once-only terminal.
Their source-free registry sender is lent only by the scheduler-owned callback
path, so inline context dispatch declines those rows. Pure integer-range
validation retains its argument-based result under the ordinary build path;
no descriptor mutation precedes that result.

A source-selected non-tail counters add can invoke its original stateless
body against a pre-admitted fixed atom and X0 destination. The body retains
canonical argument/resource validation, cost evaluation and atomic update.
Its prepared `ok` terminal publishes directly after the lexical source closes,
without a rooted result holder. Wide scalar inputs, retained trace/semantic
state and unsupported contexts use ordinary admission. Pure argument rejection
keeps canonical exception-frame publication; this prototype may validate a
rejected resource again and does not qualify broader refusal or GC behavior.

Ordinary call admission reuses a VM-scoped empty-pattern observation only
while the original trace-pattern generation remains current. The initial
observation checks every call, meta and profiling pattern table under the
canonical registry lock. Retained trace evaluation and completed entry state
still use their original path; flags alone cannot create a matching pattern.

Running scalar-only matches evaluate under the original borrowed source.
Their completion retains only extracted small values and the checked cursor
position. Results requiring a build acquire the ordinary immutable snapshot
before staging their source-free recipe. Both routes use the same command
evaluator, destination reservation, opcode debit and cursor publication.

A successful binary-match result selects its admitted original context root
and updates its shared cursor only after the complete result cohort is ready.
Mismatch and preparation refusal leave the cursor unchanged. Plain binary
sources still construct a context through the qualified source-rooted builder.
The Rust snapshot builder keeps its independent, immutable source contract.
Running `BsMatch` with an existing context and small-integer outputs uses the
same evaluator and publishes checked scalar words into its preadmitted slots
without a heap build. Other outputs retain the canonical build transaction.

Starting a match from a qualified resident context copies that original word
to the destination without resetting its cursor, as OTP does. Plain binary and
activated sources retain canonical context construction.

Layer: 7 (`crates/xtask/src/main.rs::layer_map`)

UpdateRecord prepares its coordinate storage and checks update ordinals and
field bounds before the lexical source-arity read. Its rootless request retains
that scalar recipe. The installation consumer alone allocates and seals the
source-free build plan, including geometry and reachability validation, before
pins, literal preparation, or destination effects; retries retain the recipe.

Flat point insertion consumes one qualified scoped ordering result before
requesting a candidate key root when the immediate tuple comparison fits its
work budget. Both scoped and rooted results use the same insertion transition.
Unsupported candidates retain the ordinary key-root request and root inventory;
no child word or reader survives the service boundary.

Selected record materialization qualifies its exact execution owner, IP and
destination before lending register inputs as local pins. The same request
and allocation-free destination credit settle both fitting append and moving
fallback; no literal intermediate becomes an execution root.

Selected yielding BIFs retain the process layer's original generational root
slab. The interpreter keeps its continuation, projection and settlement owner;
only occupied slab words enter its exhaustive census and owner flight.

Detached TRACE source and expression settlement use the same original
`SourceRequest` and `SourceCache` adapter for evaluator-issued paths and
recipes. Its public runtime seam lends explicit tracee and continuation
metadata, retains source/build progress in the original transaction, and
exposes inert transfer custody without any interpreter or mailbox mutation.
Completed path and expression work remains on the same progress result when a
later operation rejects. Lower literal, projection and comparison failure work
joins that debit. Call and match-spec test consumers charge it before their
original terminal retirement; storage refusal retains its separate Pending
result and exact retry state.

Selected TRACE primitive invocation borrows the actual inventoried argument
seats, process term scope and canonical BIF table. The same adapter charges the
owning scheduling policy and records invocation before native dispatch; result
settlement retains the original holder and cannot invoke the callback again.
It does not require an interpreter instance or advance an instruction pointer.


Call routes retain their admitted immutable programs through scheduler retry;
a later provider publication cannot replay a preceding event. Not-yet-probed
meta routes qualify their exact canonical session and row revision before the
first callback. Status removal clears only that tracer, preserving the
installed breakpoint and match source. Ordinary post-match process flags and
session membership remain live observations.

Selected meta call continuations retain the accepted callback cohort through
match evaluation, then move that same owner to final event emission. Detached
route snapshots and callback owners use the existing post-lease retirement
receipt on cancellation, suppression and terminal completion. The transport
contains no execution words; argument sources retain their ordinary complete
root inventory.

Selected sends retain one admitted trace-route snapshot with the exact
request and resume IP. Later trace or module publication does not invalidate
that send. Completion still validates register and continuation mutations
before any event or payload becomes visible.

A selected Rustler load callback's accepted sends remain ordinary process
side effects even when that callback rejects the load or panics. The existing
initialization holder drains those effects before returning the load error;
only an accepted callback retains a registration transaction for publication.
Cancellation and teardown retain the same original owner and cleanup rules.

Selected module NIF initialization acquires the canonical code mutation
permission before beginning an attempt. A busy permission parks the exact
instruction and its source through the existing mutation retry holder. Only a
started attempt takes the permission. Nonstarted permission and finalized
attempt cleanup remain in one source-free retirement receipt until the slot
releases its code, heap and resident guards; another opcode cannot overwrite
that receipt.

Local calls to the real `code:which/1` and `code:where_is_file/1` entries
admit their existing selected query after normal tracing and frame setup.
The exact activated entry and argument guards qualify admission. The existing
asynchronous trap returns through the callee's frame, so service retries do
not resubmit the query or enter OTP's separate code-server request loop.

The OTP `code_server:is_loaded/1` leaf uses the same selected code-service
query as public `code:is_loaded/1`. This lets local calls within the real
`code` wrapper observe the canonical loaded-module authority without an ETS
module-directory mirror. Nonatom keys accepted by the private OTP lookup
return `false`; public wrapper guards retain their ordinary error behavior.

Ordered ETS next/previous compares each retained tree-search candidate through
the same inventoried semantic pair and import receipt. A yielded comparison
keeps that exact pair. After search, physical neighbor edges each consume the
existing bounded cursor turn; result-import refusal preserves the selected
node and its original root until postlease retirement.

## Purpose

`dreamvm-interp` executes lowered `DreamModule` instructions for one BEAM
process at a time. It owns register and call-stack
state, bytecode control flow, exception unwinding, reduction charging, and the
typed outcomes that return control to the scheduler.

The ordinary interpreter uses canonical execution words, inventoried resident
roots, lexical term access, and bounded destination-owned construction. There
is no migration selector or owning-term opcode backend. The retired extracted
guard, data, map, and atom opcode modules are absent; current opcode execution
and registered process providers own those boundaries.

Committed inline tail calls retire their physical Y range before lowering the
watermark. Autoload, callable admission, trace and terminal-error retries retain
the frame until entry or unwind commits. Synchronous tail returns scrub only
storage above every surviving caller or catch ceiling after restoring the
caller. The complete root inventory still scans the retained backing extent.

The interpreter owns bytecode semantics and canonical resident state. The
ordinary selected native provider may execute admitted integer regions under
the same active lender, exact generation binding and reduction contract.
Unsupported operations retain bytecode execution. Overall performance
recovery and final acceptance remain pending. `fconv` delegates bignum coercion to `dreamvm-term`'s
shared OTP-compatible machine-word limb conversion.

Local `call` and `call_only` to a function entry select its registered public
process or stateless BIF after preparing ordinary local tracing and return frames.
The lowered `call_last` uses the same tail path after deallocation. Argument
lending and parked completion use the existing native entry holder under the
callee's exact module generation and instruction position. This also covers
OTP wrappers such as `prim_file:write_file/3` calling local `open/2`, without
running a second native file implementation or constructing OTP's native
descriptor representation. Private NIF registrations remain available only
through the loader's binding of actual `nif_start` instructions.
The same local boundary lets `erts_internal:term_to_string/1` enter its
registered `/2` provider through the real OTP wrapper.
Local entry dispatch leaves a bound native entry to its actual NIF instruction
after label and line metadata. A retained callback therefore issues and resumes
at one instruction position rather than first issuing at the entry label.

A selected stateless native body can retain its first retirement incident in
its original cold operation cohort without replacing an already staged terminal.
The backend borrows that incident seat; it owns no separate collector. Terminal
retry preserves the same payload, and cold-owner withdrawal moves it into the
original preadmitted `StatelessSources` allocation. Postlease cleanup independently
retires all other sources and contains later incidents before reporting the first.
Existing trace/code incidents remain in their original retirement role. The inline
`StatelessRetirement` and idle process carrier extents do not change. Primitive
trace and direct process-BIF backends without an original stateless cohort return
an exact typed unsupported refusal.

Completed scalar construction metadata owns no source. A plain completed
cohort can retire under an independent loan of its exact module record.
Tail-call completion keeps the original opcode loan through retirement even
when return changes the current module. Owning source fields and failure
paths retain postlease retirement.

Explicit session destroy and readback reserve the canonical traversal extent
of typed handle and optional original-row sources in their cold stateless cohort
before weak upgrades or removal. Immutable minted weak IDs identify candidates
without transiently upgrading unrelated sessions; actual liveness still uses
an upgrade retained in the original source before returning its scalar result. The backend borrows that vector and retains
the exact removed `TraceRegistry` without allocation. Cold withdrawal moves the
same backing into `StatelessSources`, where registry owner retirement runs after
all heap and resident loans, preserves the first incident, and independently
contains later incidents. Only cold admitted allocations gain these fields;
inline retirement and idle process extents remain unchanged.

Selected `erlang:demonitor/2` dispatch with a valid `flush` option resolves
the pinned OTP
`erts_internal:flush_monitor_messages/3` export before reserving its call
holder. A missing module uses the ordinary scheduler autoload and instruction
retry, before any monitor effect can publish. Failed autoload consumes the
existing refusal hint instead of retrying indefinitely. Flush settlement keeps
OTP's receive body as its single selective-message authority.
Converted notification sources canceled before that receive loop join the
existing trace-cleanup holder. The original builder and token retire together
after heap and resident restoration, including terminal and whole-owner
transfer paths. An empty flush needs no holder; a sourceful terminal must
already own its exact retirement capacity before withdrawing any source.
Preflight identifies the already selected process-BIF declaration by its slot.
Flush availability uses canonical protocol atoms and borrowed activated-module
metadata, without constructing temporary dispatch ownership for the probe.

Configuration-FD calls retain their existing call owner in lazily allocated
storage. Its allocation is admitted fallibly before publishing the request or
performing cache, import or detach effects. Ordinary stateless BIF cohorts
retain only an optional pointer for this configuration-specific state. The same
mutable root visitor, retries and terminal retirement reach the retained call.

Stateless opcode replay validates the original admitted holder's exact site,
IP, target, destination, failure label, tail mode, module owner and argument
extent before consuming its terminal. It does not allocate or refill a
replacement argument array. Fresh calls retain their original fallible argument,
destination and cold-owner admission; the original request generation and
terminal are still qualified by the existing settlement and consume validators.

`init:script_name/0` builds the seeded boot path through the selected charlist
terminal, including normal and tail-call replay. A missing startup seed is a
typed dispatch refusal; the interpreter does not fabricate a boot filename.

`init:script_id/0` returns the actual owning boot script header as two
charlists through the same selected compatibility builder. Its immutable
identity lives in `InitArgs`; helper BootExecutor scripts do not overwrite
it. The CLI also seeds the selected installation root beside this
boot metadata before BEAM execution. Code root/lib queries, both init root
views, and release checks read that same value; path edits cannot replace it.
Hosts without installation metadata retain their existing fallback and do not
acquire a stable-root guarantee. The embedded root remains virtual, not a
readable physical runtime tree. Before a boot script is loaded, the selected result is `[]`, matching
OTP's initial init state. CLI boot loading and embedded application boot
seed their own header before executing the script.

After explicit system boot admission, `init:notify_when_started/1` uses the
loaded OTP request and the original init relay owns its phase and authored
subscriptions. An uncompleted explicit erlangrc gate instead retains its
arbitrary authored target in the existing selected call argument roots. An armed gate admits bounded cohort
detachment under the complete running inventory before preparing the answer
and publishing the detached subscription atomically. A started gate prepares
`started` without detaching or validating the target's send shape. The genuine
init relay performs each completion send, preserving late registered-name
lookup, duplicate subscriptions, reverse request order, and ordinary send
failure semantics. Gate reset withdraws detached targets before retirement
outside its mutex; retries retain the exact call and detach session. Completed
or cancelled notification source owners transfer into the existing postlease
cleanup receipt. A withdrawn session is inert cancellation state, never a
resumable root authority; cleanup runs after the resident and heap guards end.
Per-target retirement continues after a panic and contains later incidents.

## Runtime boundary

The interpreter runs a process slot. It does not own the run queue or decide
which process runs next. `dreamvm-sched` supplies a `ProcessBifCtx`, invokes the
dispatcher, and handles its terminal outcome:

- a value or uncaught exception finishes the process;
- `Yielded` returns an exhausted or explicitly surrendered slot to the run
  queue, and selected `erlang:yield/0` reaches that terminal through its
  ProcessBIF disposition with `fcalls` intact;
- mailbox and timeout waits park the process until the matching wakeup;
- `Trapped` lets an asynchronous BIF finish without blocking the scheduler;
- a CPU-yielding BIF retains its continuation and returns an ordinary
  `Yielded` handoff after each bounded slice;
- `ModuleNotLoaded` asks the scheduler to load code and retry the instruction;
- hibernation either preserves the caller or installs a replacement MFA, then
  waits for a message;
- debugger and introspection requests park at explicit safe points.

The yielding origin retains its actual stateless admission site beside the
original `BifRef` and exception argument roots. Running-trace projection uses
the original table row for call admissions; inline BIF opcodes keep the caller.
A recipe-authored private-trap arity becomes observable only after the exact
active yielded continuation restores successfully. This is scalar state in
the same origin, not a second frame or root owner. Exception reconstruction
continues to use the unchanged public source identity and argument cohort.

A parked display-string or regex worker retains the same yielding argument
and root holder. Its mutually exclusive parked purpose contains scalar
publication coordinates only. Regex completion restores a bounded result
builder without publishing X0 or finishing a tail call; the final builder
slice performs that terminal. Failed completion retires the parked holder
before the scheduler installs its owner-minted failure.

The selected global-regex terminal transfers to the loaded `re:grun/3` export
with the original subject, compiled pattern and pinned options tuple. The
existing stateless holder roots the helper X prefix and original code owner
before the native body and slab retire. Ordinary named and target export
preflight then owns module loading, save-calls and tracing, including yielding
trace expressions in the now-vacant native slot. The same resolved helper
generation supplies both entry preflight and committed execution. Its normal
Return frame uses the continuation already advanced by native admission;
retained sentinel and trace frames preserve their metadata. Refusal retains
that holder rather than reconstructing the native invocation. The helper's
real entry and Return own their ordinary debits.

This split is load-bearing. An opcode handler must never block a scheduler
thread while waiting for I/O, another process, or module loading.

Public `erlang:trace/3` executes the loaded OTP wrapper, including tracer
module loading and public error normalization. Its call to selected
`erts_internal:trace/3` enters the same rooted, bounded producer as session
trace/4. That producer retains the canonical destination and code transaction
before parsing flags or changing target associations. SessionMap prepares
conflicting-tracer validation, partial-disable association preservation, and
aggregate process flags before either authority changes. Port events use the
existing scheduler trace publication and driver framing; self-tracer event
suppression remains an event-delivery decision.

The selected hidden fiber bootstrap has one purpose constructor in
`ProcessImpl`. It initializes the nil register bank and scalar deposit token
inside the exact process term scope, then returns only the complete interpreter
owner. No standalone execution word or compatibility term crosses that
construction boundary.

The process boundary also completes `ets:internal_request_all/0`: ETS supplies
the node-local directory snapshot, while the interpreter uses the live process
table to mint the request reference and enqueue the exact scheduler-count
reply messages before returning it. The single canonical directory is carried
in one reply and the remaining replies carry empty lists; the unordered reply
union contains each public handle once. Each mailbox credit and complete result
plan precedes its publication, and retained progress advances only afterward.
The frozen directory retires through the existing postlease ETS cleanup seat.
Keeping that step here avoids giving storage process-mailbox authority.

## Native execution and object inspection

Accepted local calls can hand qualified small-integer recursion to the selected
native consumer under the original scheduler execution loan. Unsupported
regions continue through interpreter dispatch. Native suspension publishes
current and parent terms into original interpreter banks and frames, which
remain part of the canonical root inventory. The former owning-term hooks and
parked-parent zero-root reservations are deleted. Offline object inspection
uses the canonical cost model without granting binding or invocation authority.

Selected native call tracing and profiling are qualified against pinned OTP:
activation and deactivation transitions for call tracing, return tracing
(`return_trace`), exception tracing (`exception_trace`), and profiling
(`call_count`, `call_time`, and `call_memory` activation, pause, restart, and
clear) operate across local compiled functions and native BIFs. Dynamic dispatch
seams (`apply/3` and higher-order primitives like `lists:map/2`) observe active
trace patterns and restore baseline untraced execution upon deactivation.


Selected call tracing prepares one argument list from the exact live register
prefix in the process heap, then detaches that list through the bounded cohort
session. Its source root and detach roots participate in the complete running
inventory. Every route observes the same canonical immutable argument source,
and publication retries retain its existing destination recipe before callee
entry. Repeated match variables retain the ETS semantic request while the
existing term comparison workspace resolves exact source paths in bounded
slices. Qualified literal cursors feed the existing bounded term build session; the
scheduler publishes the retained plan as one canonical source for exact
comparison. Magnitude limbs transfer into that same plan without a second
copy, and storage refusal retains the exact pending step. These builder and
immutable sources carry no resident words. Map patterns resolve their qualified
keys through that same literal source and the existing bounded exact lookup
cursor. Found values remain canonical owners cached by exact ETS path and key
node, so later child paths retain their source without rescanning or copying
the graph. Cache search consumes one retained entry per unit. The running
source service publishes nested Store descriptors once and retains them on
storage refusal; a refusal never replies that the key is missing. The cache
belongs to one route evaluation and is cleared before the next route. Guards and body expressions use the same semantic
holder and selected primitive
services; return and exception routes retain their exact session marks through
once-only publication. The ETS workspace remains the sole match evaluator and
also supplies table-predicate evaluation for selected ETS deletion.

Call and message trace programs share the same logical stack capture over the
original dispatch owner and continuation frames. A running send captures its
process dump before program evaluation and retains the bytes with that event
through source, primitive and publication retries. The capture does not admit
a replacement module or retain resident words. Taskless Rust senders have no
BEAM continuation stack to project.

## Process state

Runtime-state calls use registered selected providers and purpose-bound
intercepts. The inverse generic dispatcher, its owning value/exception outcome,
and its raw argument-vector call path are deleted. Remaining selected runtime
families still need full valid-input closure; no generic owning fallback supplies
their missing observations.
The unused owning statistics and match-spec-test sub-dispatchers are deleted
with their generic caller. Current selected providers, semantic cursors, and
real BEAM evidence own the remaining family closure.

`ProcessImpl<P>` contains the execution state that belongs to one BEAM process:

- a grow-on-demand X-register bank with a logical limit of `X_REG_COUNT`;
- a Y-register stack and `y_top` watermark;
- floating-point registers;
- the current module and instruction offset;
- return, catch, trace, and exception state;
- the mailbox cursor and pending CPU and higher-order-BIF continuations;
- the previous CPU sample used by that process's `cpu_sup:util/0,1` calls;
- reductions, receive timers, hibernation state, and scheduler handoff data.

Selected `init_yregs` execution fills only the listed in-range live Y slots
with the process owner's exact nil word, then advances the instruction once.
It performs no allocation or lexical term read while mutating the frame.
Selected `swap` likewise exchanges exact resident X/Y words inside the process
holder after validating both coordinates and admitting any X-bank growth.

Selected persistent-term calls retain one generation-stamped resident holder
at the original call instruction. Its operation fixes the source roles:
`get/1`, `get/2`, and `erase/1` retain only the key, while `put/2` and
`put_new/2` retain key then value in one cohort detach session. That write
session selects forced literal copying before child materialization and
sealing; read and erase key detachment retain their original purpose. Snapshot,
measurement, imported result, and `badarg` states remain in that holder until
one same-instruction terminal consumes it. Every nonterminal stage returns the
same request to the scheduler; allocation retry and collection therefore
preserve the arguments, completed detachment, and other completed pre-table
stages. A selected table allocation failure restores the exact cohort and
retries `Action::Point`; work inside that failed table attempt may repeat.

Table-owned lookup results retain their original value source through the
existing holder and shared import batch. Snapshot keys have ordinary copy
purpose while values retain that source; list and pair containers stay fresh.
Opaque Store children use the same resident map-child copy transaction with
the value's original qualification. Literal lineage, late publication and the
retired-value release consumer still need their complete parity qualification.

Ordinary selected lexical pair and hash operations use a separate rooted
semantic holder when an operand graph reaches a resident Hybrid map. It owns
the exact operand words and each descendant admitted by the shared Hybrid
schedule. The lower workspace retains only role coordinates and semantic
progress. Collection rewrites the holder roots through `RootInventory`, then
refreshes the workspace's publication-relative identities while preserving
its schedule and cursor. Success, guard branching, exception, cancellation,
and fatal containment each retire the holder once.

For a fresh resident Equality or Ordering pair, the interpreter first lends
the exact base roots from a call-local two-word slice. A Ready result retires
the semantic workspace without publishing those words into the process root
holder. If the bounded operation needs another slice, capacity, or a resident
descendant root, the interpreter promotes the same workspace and its original
operand roots into that holder before returning to the scheduler. Existing
resident retries continue from the retained cursor and root roles.

Selected nonempty `trace_pattern` source compilation follows the same resident
ownership law without sharing the lexical semantic holder. The call first
installs one bounded source-detach session for X1 and yields so the next slot
recounts that new root. Collection rewrites and refreshes the session before
detachment resumes. Only the completed one-role owned cohort enters the match
compiler, and publication, rejection, cancellation, and fatal containment each
consume the trace holder once. The initial scheduler handoff restores the
pre-instruction reduction budget; bounded detachment and compilation retain
their own work charges, while same-instruction replay pays the call cost once.
The original compiler may request materialization of its normalized execution
source after conditional whole-source match-variable rewriting. That plan
uses the same generation and resume-IP-qualified source handoff. Generic
semantic service does not replace this request. Trace readback retains the
original specification while execution uses the normalized immutable source.
The selected call-count flag joins the same plan and publication generation.
Canonical matched function rows come from the existing export projection;
its snapshot holds the module writer while reading the published callable
cohort. A generation change during compilation refreshes those rows before
publication. Profiling-only nonempty programs are rejected after compilation,
and local match programs may accompany call counting. No second profile
registry or callable authority is introduced.
The default-session `trace_pattern('receive', Source, [])` selects the receive
match-spec target and publishes its immutable program to the receive event
slot at one trace generation. The receive route snapshots that program at
enqueue. Evaluation and destination-owned event publication remain separate.
Public `erlang:trace_pattern/3` executes its loaded OTP wrapper, including
`ensure_tracer_module_loaded(meta, Flags)` and inherited error normalization.
Runtime interception admits both `erts_internal:trace_pattern/3` and `/4`
before the loaded OTP NIF stubs. Both enter the existing retained source and
publication protocol. Calls made by the actual public wrapper remain visible
to ordinary call tracing and profiling.

The session-scoped private `erts_internal:trace_pattern/4` preadmits the original
compile holder and its cleanup backing before acquiring a live session handle.
The same cold holder retains that exact handle through flag parsing, source
compilation and publication retries. Flags replay does not resolve a replacement
session. Terminal rejection, cancellation and completed publication move the
whole original holder into the existing postlease retirement receipt, which
independently retires its session, tracer and code owners after runtime loans.
Publication checks the session again under the trace registry lock; a destroyed
session raises the OTP `session` cause instead of writing into the default
session. This operation-specific backing does not widen the idle process carrier.

`Process` aliases `ProcessImpl`, which uses `LatencyPolicy` directly. The
scheduler keeps process ownership outside this crate and lends the interpreter
the tables and services required for the current slot.

The current module must be saved together with an instruction offset whenever
a process parks. An offset has meaning only within the module that issued the
wait. The mailbox-await regression tests pin this for cross-module calls.

This holds for every park, including the ones a slot takes before it runs any
instruction. A slot begins by adopting the saved module as the current one, so
a park returned from that entry sequence owes the same save as one taken from
the dispatch loop. The hard-purge kill phase is the case that exercises it: it
reaps its victims in bounded batches and re-parks the purging process between
them, from the slot's entry sequence rather than from an instruction.

### VM-scoped services

`ProcessBifCtx` is the interpreter's view of scheduler-owned VM state. It
carries call-scoped `ResidentOps`, code server and code path, ETS and
persistent-term registries, ports, tracing state, default native application
environment access,
distribution queues, and the per-VM registries needed by process-aware BIFs.
The context no longer exposes `ProcessTable`. `ResidentOps` supplies semantic
resident, liveness, delivery, timer, and lifecycle effects plus owned
observations for one call. It cannot dereference to raw storage, lend a
resident or collection, cross a thread, or outlive the call. Production binds
those operations from the current `RunLease` and `ResidentStore`; a bare
`ProcessTable` remains only the lower-layer reference backend.

Selected execution refreshes `os_mon` configuration from the resident ETS
registry's immutable `ac_tab` host query before its native callback. This
private compatibility effect supplies portable values to the `os_mon` parser;
it is not an `EnvOps` or SDK app-env authority.

`ProcessBifCtx` carries the resident ETS registry. Selected `ets:*` calls use
the process-owned settlement holder; loaded `ets.beam` handles wrapper calls.
The holder occupies one fallibly admitted cold allocation. Admission precedes
destination reservation and generation consumption; nested fold callbacks move
that same allocation into and out of their lexical parking cohort. Current and
parked holders retain their existing root visitor and count contracts. Crossed
callbacks withdraw immutable owners into their already admitted retirement
receipts, which retire iteratively outside the lease. The cancellation join
still requires immutable detach and insert-batch extraction to remove scrubbed
execution-coordinate carriers from that source-only receipt.
The interpreter has no inverse ETS BIF or higher-order dispatch table.
`ets:match/2` uses the same pattern and snapshot traversal as object matching.
Successful rows retain canonical object-node owners in numeric variable order.
The holder charges each slot extraction and each nested-list build slice before
the ordinary result import publishes the list. No process-heap word enters the
pattern matcher or survives outside the inventoried process holder.
Exported `erts_internal:ets_raw_first/1`, `ets_raw_next/2`, and
`ets_super_user/1` use the same process-owned holder. The super-user flag is
caller-local and changes only after its `ok` result is installed; it permits
the subsequent raw table walk across ordinary ownership checks. A frozen
resident table cursor advances one object per
charged step; each key enters the process through the ETS import terminal.
`raw_next/2` compares its rooted argument with each candidate under the heap
owner. Hash tables require the anchor key to exist and skip duplicate bag
keys; ordered sets choose the first greater key even when the anchor is absent.
Hash fold continuations retain the original immutable cursor across physical
scan slices. Deleted fixation anchors consume reductions even when no table
object is returned. The original per-object semantic charge remains separate.
Binary-info likewise charges attempted physical snapshot steps before mapping
a source refusal, then retains its existing semantic visitor receipts.

`erts_internal:ets_lookup_binary_info/2` reuses that exact-key selection and
the bounded binary-info result builder. An absent key yields an empty cursor
without scanning unrelated table objects.

Ordered navigation and select/fold cursors borrow the original table's static
physical path through the same selected holder. Ordinary ordered read queries
qualify the cached top key before root search; insert/delete queries invalidate
the seat instead. Update validation uses uncached root search and leaves the
static path intact through validation. The original update recipe accumulates
OTP's no-resize verdict for every intermediate operation, including repeated
counter positions, and qualifies the existing-row publication only after full
validation. Immediate updates and uncompressed same-sized bigint/float copies
preserve the path. Heap-bit in-place preservation remains unqualified because
the selected binary window does not retain the caller's OTP HEAP_BITS versus
SUB_BITS representation; logical bit length alone cannot establish that law.
Capacity refusal retains the original request and candidate, and comparison yield retains the path and whole immutable tree. Completed or
cancelled holders release the seat through their existing postlease source
retirement, without lending process words to the table publication.

A traced native BIF tail call retains its original source-IP continuation,
matching OTP's traced `call_light_bif_only` normal-call return before the
wrapper returns. The existing native-origin mark and canonical OTP C-BIF classification
qualify that semantic caller; native extensions retain their prior behavior.
The existing tail frame publishes once before re-returning through the outer
frame. A resolved BEAM handoff clears native origin before applying ordinary
same-session tail collapse. This adds no event route or replacement frame.

`lists:reverse/1` follows the admitted OTP wrapper through ordinary bytecode
dispatch; only its genuine `reverse/2` leaf is a native BIF. The same wrapper
owns short-list clauses and observable nested call/return tracing in every
mode, without a trace-only dispatch alternative. `lists:suffix/2` likewise
executes its admitted OTP wrapper, with real `nthtail/2` entry and length
validation through the existing bounded native primitive.

`ssl:filter_cipher_suites/2` follows the loaded OTP wrapper through ordinary
bytecode dispatch. The interpreter carries no SSL higher-order BIF table or
SSL-specific apply-fun continuation.

Trace-pattern installation reaches the sole `dreamvm-ets` trace compiler
through this call-scoped service boundary before registry publication. The
interpreter evaluates admitted function-call source with the same Call target
used during validation. Program-generation inconsistencies fail through the
typed selected boundary; resource refusal retains the admitted continuation
for retry. Send and receive event patterns are emitted
by the BIF trace layer and are outside this call evaluator.

The current selected call-trace source boundary remains incomplete until the
full semantic and terminal consumers are joined. `ProcessBifCtx` must carry the current `VmRegistries`;
constructed contexts retain `None` and fail closed. Every OTP-valid entry
route, including local calls and tails, synthetic and cross-module calls,
direct and higher-order funs, dynamic apply, intercepts, and native BIFs, runs
one shared same-instruction preflight. Named targets must exist in the exact VM
export catalog before a trace holder can be installed. The preflight snapshots
the ordered routes and their exact registry generation, downcasts each
immutable program to the selected ETS implementation, and drives its evaluator
under the process reduction budget.

The ordered intercept chain uses the same module prefilter in debug and
release builds. Ordinary library calls skip its reject-only predicates;
selected modules retain the existing intercept order. Debugger rerouting and
call preflight remain ahead of that filter. Socket owner handover admits
`gen_tcp`, `gen_udp`, and `gen_sctp`.

Selected BEAM-frame return tracing retains every session's immutable call
snapshot. Return admission precedes the frame pop, and the same counted trace
source role detaches X0 once for all return-from destinations. The existing
publication continuation orders each session's return-from before return-to,
then permits the caller CP and module to change. Tail return-to collapse tests
session identity, as OTP's trace frame does. Exception preparation reserves the
complete mark vector before moving snapshots; abort restores each mark to its
exact frame and route slot. The existing process and port event recipe is the
sole return encoder. Native and intercepted calls transfer completion marks
through the actual return frame; exact caller ownership and invocation
metadata prevent duplicate entry evaluation. A named call that resolves to
BEAM code consumes the same preflight frame before installing its ordinary
continuation, clearing native-only completion metadata. The real frame owns
the original mark, so a later traced tail call can see and share that session's
return-to continuation rather than publish a duplicate. This applies to both
scheduler-backed and registry-free module dispatch.
Direct `erlang:apply/2,3` calls are transparent apply instructions, matching
OTP's loader rewrite. Only their actual target enters call-trace preflight;
its same-instruction trace continuation replays under the existing dynamic
argument owner without a competing outer apply admission. Dynamic calls to
an apply export retain their ordinary entry semantics.
The real strict-monotonic process-tracer law checks call, terminal and running
event order without body replay. Return marks retain timestamp mode rather
than an entry clock; terminal constructors sample their actual event and the
built-in process route selects its timestamp at unpublished delivery
preparation. Published events are never restamped or clamped. All nine
`Mix.Tasks.Profile.Fprof` task modes (`eval`, `script`, `callers`, `details`
and process filtering, `sort acc` and `sort own`, `warmup`, `trace_to_file`,
`.profile/2` return value, and missing target errors) pass their accounting
and output assertions against paired pinned OTP controls in
`dream_elixir_mix_fprof_diff`, without negative-counter diagnostics.
Trapped and yielding tail calls under active `return_to` tracing retain
their sentinel return mark without duplicate frame retirement:
`resume_via_sentinel_return` leaves trace-emission re-entry to the canonical
`direct_tail_return_pending` path rather than re-arming itself, avoiding
double-popping caller stack frames.
Complete trace-stream parity and Port/custom tracer retry chronology remain
unqualified.

The complete upstream ExUnit harness (`test_helper.exs` plus
`profile.fprof_test.exs` compiling 11 inline modules via `Code.compile_quoted`)
is bounded only by general interpreted compiler throughput; an existing process
snapshot observes active SSA compilation (`beam_ssa_opt:sub_arg/2`), rather
than an engine or profiling stall. Historical corpus verdicts remain unchanged
until the full helper is qualified.
Exception unwind and hibernate
retire completed-entry metadata. Silent executes at its body expression and
current session flags govern call and terminal emission. Enable, disable and
trace body actions bind their flag inputs to the same yielding root slab and
reuse the selected trace membership publication transaction. The existing
flag-list parser processes disable before enable without replaying a committed
mutation. Caller-line and current-stack recipes consume frozen logical
continuation metadata through the same canonical result builder. The compiler
captures the calling VM's backtrace depth; later flag changes cannot alter
that program's stack-depth clamp. Caller-line uses undefined for absent source
locations; stack capture skips trace frames and consecutive duplicate CPs.
The complete ordinary trace boundary must still be verified before its old
reader family can retire.

Pattern source selection uses the existing ETS evaluator for container shape,
qualified literals, repeated variables and exact map-key lookup. Guard and
body expression recipes use bounded canonical input projection and the existing
term build session for tuples, lists and maps. Map keys remain literal as in
OTP. Ordinary selected primitives borrow purpose-owned operand seats and
publish their results into the same counted, rewritten trace root role.
Rootless terminal plans retain their once-only decision across inventory retry;
transaction-local pins settle within the invocation lease. Yielding primitives
use the existing single yielding slab with an exact trace result destination.
The dispatcher resumes that slab before bytecode, so traced callback entry
cannot replace a suspended ordinary yielding owner. Special trace actions,
process-aware primitives and complete return-route fanout still require their
own joined consumers before raw trace authority can retire.

An emitting match freezes the tracee, MFA, argument payload or arity, and timestamp in a
destination recipe. Argument routes first build one list from the exact live
X-register prefix under the selected process heap. The same-instruction holder
inventories that list and its bounded cohort-detach roots. Every route then
uses the completed canonical owned source; retries preserve its cursor and
never independently copy the argument graph for another route.
The scheduler must acknowledge tracer-mailbox publication at the same
instruction before the interpreter pushes a return frame, changes the callee
IP, invokes a native body, or enters BEAM code. A bytecode higher-order callback
leaves its arguments and captures in the ordinary X-register roots and retains
only a rootless entry coordinate while publication is pending. A default native
higher-order external callback instead roots its original fun and ordered
arguments in an unentered carrier. The next slot installs those arguments, one
sentinel, and one-shot in-flight state before entering the shared `CallFunLast`
funnel. Wrapper and activation retries restore the same carrier, so retry
cannot invoke a body or emit an event twice.

A traced function is reported however dispatch reached it. OTP has one
breakpoint, on the callee's code entry, and a traced BIF export is re-dispatched
through that entry rather than called directly. DREAM has no single export
entry: an MFA resolves through the static BIF table, the process-BIF table, the
the selected ETS point transaction, the ordered intercept chain, the fun-apply a
higher-order caller drives, or the `apply` opcode a run-time function name
compiles to, and each is a separate arrival at the same callee.
Every one of them runs the call-entry seam, so which internal table happens to
own a function is not something a tracer can observe, and each entry has
exactly one owner, so nothing is counted twice. The selected event preflight
runs before the intercept chain. The legacy profiling seam is the one route
whose interval accounting finishes after an intercept body, because which arm
claims an MFA is only decidable by running the chain. It still charges every
class: a cursor opened after the body would misattribute, but a finished call
carries both ends of its own interval, so the seam charges the interval
directly, flushing the caller as of the call's start and resuming it at the
return.

The `call` event itself does not have to wait for that seam. An arm whose body
delivers something (a `send` event, a message, a port command) would otherwise
publish it before the `call` event OTP orders first, so such an arm
delivers the event at its own claim point, where the claim is already decided
and no claim predicate is duplicated. The division between the arms that must
and the arms that need not is enforced rather than trusted: a debug build counts
intercept calls whose `call` event is still owed, and the trace crate's single
delivery seam asserts that none is, so an arm that delivers without committing
fails the test suite instead of reordering silently.

A traced call's argument list is normalized once, where it is built, and that
one list serves both the match-spec run and the delivered trace message. The
normalization that matters is the binary match context: the compiler reuses a
recursive binary walker's match context as the callee's argument register
rather than materializing a fresh sub-binary, so an argument register can hold
one at a traced call. A match context is an internal value with a live read
position, never a user-visible term, so it is published as an ordinary
bitstring of its unconsumed bits (the same term C BEAM copies out of one),
leaving the context's own position untouched.

Binary-match result plans admit the original argument as their source role.
Immutable context sources and large matched views retain its qualified carrier
through installation, collection and retirement. Cursor and range preparation
cannot substitute for that root qualification. Writable sources keep the
pinned immutable extraction path; small and unaligned byte-binary extraction
keeps its copy policy.

The first C3 service split is also in production: a separate
`ProcessServicesCtx` supplies the exact VM identity and node-global
registered-name registry. Production slots borrow the `ProcessServices` handle
rooted by `ProcessKernel`, so constructing a BIF context clones no shared
handle. Isolated unit-test contexts may own their handle. Reference minting,
node identity, local-PID canonicalization, and name lookup use this narrow
capability; they cannot inspect or mutate resident state.

Scheduler information combines fixed slot metadata with live registry reads.
Selected `system_info(system_logger)` reads the VM's rootless logger
destination and builds the atom or PID under the caller's resident result
holder. Selected `system_flag(system_logger, Value)` accepts only `logger`,
`undefined`, or a local PID. Its exact request retains only that scalar
destination across a retry; other flag keys continue through their own
dispatch routes.
In particular, `system_info(dirty_cpu_schedulers_online)` reads the mutable
per-VM compatibility cell changed by `system_flag/2`, rather than recomputing
the initial count from `SchedulerInfo`. Detached test contexts fall back to the
slot snapshot. DREAM still has no separate dirty-CPU execution pool; this
readback is an OTP-compatible state contract, not topology reporting.

Build-capability queries describe the compiled runtime rather than VM state.
`system_info(lock_checking)` is false because DREAM has no lock-order-checking
build. Rust's `debug_assertions` setting is DREAM's equivalent of ERTS DEBUG:
it controls `system_info(debug_compiled)` and selects `debug` rather than `opt`
for `build_type` and `emu_type`. Reading the capability itself remains correct
for custom Cargo profiles that configure assertions independently of
optimization. The selected ProcessBIF producer forwards these scalar queries
through one rootless build-query effect. The running owner installs the atom
under the exact call terminal; the old owning-Term build-capability arms are
removed. `emu_flavor` reports `emu` for the running interpreter, and the
canonical emulator CLI probe covers the complete static family. The CPU topology family uses
one scalar hierarchy renderer to prepare caller build plans from either the
existing detection cache or a validated canonical VM override, and provides
internal term build plans for `{internal_cpu_topology, Query}` using 7-tuples
`{cpu, Node, Processor, ProcessorNode, Core, Thread, Logical}` coordinates. Host-level system queries
(`decentralized_counter_groups_map`, `reader_groups_map`, `cpu_quota`, and
`check_io`) are resolved directly through `HostSystemInfo` inspection without
invoking scheduler state.

VM-specific state must arrive through this context or an explicit `Arc`.
Independent VMs must not discover one another through a process-global cache.
The typed `InitStartedGate`, `CodeLoadEpoch`, prepared-code registry, and BIF
registries follow that rule. Embedded resources opened through OTP's non-raw
file API follow it as well: the dispatcher asks the VM's `CodePath` for a
temporary host path rather than using interpreter-global storage. This keeps
the ordinary file-device protocol while tying cleanup and cache identity to
the VM-owned resolver.

Process-aware native BIFs send exit signals through the ordinary queued BEAM
signal path. They never remove another resident directly; the target's
scheduler drains the signal and owns terminal cleanup through the consuming
Store close transaction.

Rustler's normal-call `Env::send` uses the distinct `BifProcess::nif_send`
route. `ProcessImpl` supplies the current caller and enters the shared exact
NIF-send executor. Dirty Rustler sends enter that executor from the caller's
scheduler-owned synchronous effect drain. The executor delegates exact
local-pid admission to the current resident owner, emits ordinary process send
tracing only after a successful admission and before publishing the payload,
then commits delivery.
A completed module-load callback transfers its retained result request directly
into the existing stateless result builder before opcode replay. Allocation
retries retain that request and its issuing instruction, so neither the load
callback nor the library lifecycle transition executes again.
Rustler module-load callbacks enter the same executor through a separate,
call-bounded adapter over the real process that invoked `load_nif/2`, matching
OTP's `erts_pre_nif` setup. The adapter also projects only the atom, reference,
local-pid/liveness/name-lookup, and portable-ETF operations the initialization
`Env` needs. It exposes neither `ProcessBifCtx`, `EnvOps`, the process table,
nor an ambient VM, and it is not reused for destructor or resource-`down`
pseudo-process environments.
The cross-scheduler reservation does not hold the receiver's producer lock
while tracing, so the receiver can itself be the tracer without deadlock. This
route deliberately does not invoke the general BEAM-send sequence-trace path:
Rustler passes a null message environment, for which OTP uses an undefined
message token and emits no sequence SEND event.

`InitArgs` also carries values consumed through `-configfd`. The
`init:get_configfd/1` and `init:set_configfd/2` serve that VM-local cache to
OTP's application controller, while `init:script_name/0` supplies the concrete
boot path used for relative configuration includes. This mirrors the state the
C runtime keeps in its `init` process and avoids rereading a closed descriptor
on restart.

Launch values begin as ETF artifacts and enter one canonical, exact-VM
configuration map on first use. Compilation and plan construction retain their
sources across bounded slices without graph or depth caps. Current pid and
reference identities recover VM provenance; stale and foreign incarnations
remain external.

Both functions accept arbitrary exact map keys, matching `init.erl`.
`init:set_configfd/2` detaches its key and value together, preserving resource
identity and shared graphs. It uses the existing canonical map-update engine.
A getter copies the selected immutable value into the caller's selected heap,
or returns `none` when the key is absent.

The caller holder inventories all resident argument, map and detach roots.
Return construction occurs before cache publication. An allocation-free
version credit commits the terminal and cache together; a stale version
publishes neither and retries from the current map with the authored key and
value retained. Displaced owners retire after releasing the cache lock.
Resource refusals produce `system_limit`; qualification and invariant failures
remain runtime failures. The launch artifact collection is retired after its
one-way canonical publication and does not remain as a second cache.

`init:get_arguments/0` preserves user-selection order for stock `user_sup`.
The noninteractive synthetic `dreamvm_user_io` default is omitted when
`-master` is present, because `-master` itself selects the OTP user relay and a
later synthetic `-user` entry would silently override it.
With init registered, argument queries use the loaded OTP wrappers and their
original request/reply mailbox. The boot relay's private projections read the
same canonical `InitArgs`; only the original admitted boot PID can execute
those projections, including after its name is removed. Raw plain-argument
replies contain binaries, which the public wrapper converts to charlists.
The admitted result holder precedes registration rechecks and retains its
original answer through allocation retries.

Without a registered init owner, bare and metadata-absent embeddings retain
the direct canonical projection. This lets OTP modules such as `erl_features`
query flags without depending on an unstarted init request loop.

## Dispatch

`Dispatcher<P>` drives the instruction loop. The hot path keeps the instruction
offset and reduction counter local, while opcode helpers own the less common
state transitions. The run loop and the call, receive, send, exception and
tracing paths are `Dispatcher` methods in `src/lib.rs`, beside `ProcessImpl`,
its field inventories and the execution-root tripwires. The extracted groups
come in two shapes. Free functions taking `&mut ProcessImpl<P>`:

- `dispatch/binary.rs` handles bit syntax, match contexts, and binary builders;
- `dispatch/runtime_*.rs` contains the runtime calls that need interpreter
  context, such as code loading, module metadata, statistics, and native
  introspection.

And `impl Dispatcher` blocks that carry opcode-method families:

- `dispatch/guards.rs`, `data.rs`, `float.rs`, `records.rs`, `maps.rs` and
  `bit_syntax.rs` hold the guard tests, data movement and frame opcodes, float
  arithmetic, record and map opcodes, and the bit-syntax opcodes.

Outside `dispatch/`, the resident subsystems live in `src/resident/` (one file
per subsystem: its request and holder types, its `impl ProcessImpl` settlement
methods and its owner-transfer types), the intercepted OTP modules in
`src/intercept/`, owner-transfer `Custody` impls in
`src/resident_owner_transfer/custody.rs`, `InterpError` in `src/error.rs`, and
the unit tests in `src/tests.rs` and four sibling `*_tests.rs` files. A new
module that needs the crate's shared names starts with `use crate::*;`.

Zero-argument `Bif0` dispatch uses the lowered static BIF reference when
present. Otherwise, a lowered process-provider index is qualified with
`selected_index` before direct process-BIF dispatch. When no process index is
present, the existing module/function/arity lookup resolves the static BIF or
process provider. A stale process index is refused rather than replaced by a
fresh lookup.

The standalone `bs_get_binary2`, `bs_get_integer2`, `bs_get_float2`, and
`bs_skip_bits2` instructions share one match-side field-size classifier with
the admitted native `bs_get_binary2` helper. In accordance with OTP 29's
`BS_GET_FIELD_SIZE`, a non-small term, a negative small integer, or an unsigned
word overflow takes the instruction's fail label without mutating its match
context. Construction keeps its separate size resolver because its bad sizes
raise `badarg` or `system_limit` instead of failing a pattern.

Combined `bs_match` commands use a distinct lowered marker for a positive
constant bit count that cannot fit in `u64`, or a fixed integer/binary
`size * unit` product that cannot fit the match context's `usize` bit-position
domain. `NeverMatches` immediately takes the instruction's failure outcome,
restores the match cursor to its entry position, commits no destination
writes, and does not execute suffix commands. The command runner repeats the
product check for defensive hand-built IR and internal artifact input, so the
same impossible field cannot panic in debug or wrap in release. This does not
change the standalone dynamic field-size classifier above, multiply
`ensure_at_least`'s distinct residue unit, or turn bounded positional
overflows into ordinary match failures.

Module metadata answers construct export, function, and full-property lists
directly from reverse iterators. They do not collect temporary pair vectors
before building the BEAM lists.

Call, receive, exception, tracing, debugger, and scheduler-handoff paths remain
close to `ProcessImpl` because they coordinate several pieces of live execution
state. Split them only when there is a clearer ownership boundary, not merely to
make `lib.rs` shorter.

Return tracing passes borrowed module and function atom names to the trace
router. Tail-unwind stack walks and ordinary returns do not allocate temporary
name strings.

`MakeFun3` replay checks its original environment shape and arity, then uses
its existing holder validator for instruction, target, destination, module
owner and argument count. The original holder retains the FunT answer;
replay does not reconstruct module/function atoms or the creator anchor.
Initial construction and terminal/root withdrawal remain unchanged.

`MakeFun3` retains the current VM's reserved creator-domain anchor, not the
pid of the process executing the instruction. OTP uses `erts_init_process_id`
for every local fun in both `NEW_FUN_EXT` and `fun_info(Fun, pid)`. Those
observable projections read the same write-once boot init identity even for
closures formed before explicit boot. Name changes cannot replace it. The
stored anchor and descriptor validation remain unchanged; the ETF layer
validates then discards an inbound wire creator. It also carries the canonical
FunT projection through the boxed `MakeFun3` payload. The first duplicate row supplies `FunClosure.old_index`
and `old_uniq`; the final row supplies the function and label. A wire-decoded
fun is normalized through the same projection only when its index, callable
arity, and exact module digest match a raw loaded module.

Ordinary fun-call dispatch qualifies its original register once under the
lexical term lender. Callable arity is projected first; only a matching arity
permits rootless metadata projection through that same borrow. Badfun and
badarity retain their original exception request and argument roots before
any tail deallocation or callable admission. Selected apply passes its already
qualified metadata to the same dispatch body after its original argument-list
and arity checks. Fold callback preflight retains its standalone exception
projection. Environment copying and code-generation
qualification remain their original owner transactions.

`AllocateHeap` and `TestHeap` are GC handoff points. Their handlers record the
live X-register extent and ask `dreamvm-gc` whether the requested heap words fit
before advancing. On a shortfall in a scheduler slot, the handler yields at its
unchanged instruction pointer; `AllocateHeap` has not opened its Y frame. The
scheduler then collects with the full process root set and resizes for live
words plus the request. The retried instruction advances only after its
reservation fits. The handler does not collect directly because it does not own
the mailbox and other scheduler-resident roots.

The logical `y_top` watermark and the physical Y-stack allocation are distinct.
When source `call_last` or `call_ext_last` lowers into `Deallocate` followed by
a tail call, exact lowering provenance proves that the removed frame cannot be
restored between those instructions. Both interpreter dispatch paths replace
only that physical Y range with nil before lowering `y_top`. A standalone
`Deallocate` keeps any latent slots that an outer catch can restore at the
prior watermark. When the physical extent equals the current watermark, an
atomic tail clear already covers the entire abandoned range and skips the
second general cleanup. Other extents retain the general restore-ceiling check.

Each pushed return frame records the maximum Y extent restorable by that frame
and the frames below it, including debugger X spills. Pop and truncation expose
the prior maximum without rescanning surviving return frames. Deallocation and
return combine it with active Y depth and surviving catch depths, then retire
only the initialized tail above that ceiling. The Y vector retains its capacity
for later frames. Catch-restorable values remain in the complete root inventory;
already dead slots are not cleared repeatedly during a deep unwind.

Each exact module continuation paired with a live catch entry stores the
prefix-maximum Y ceiling through that entry. Push folds the new catch depth into
the prior maximum, so pop exposes the surviving prefix without scanning the
catch stack. Y-tail cleanup combines that saved catch ceiling with the active
Y watermark and return-frame ceiling. The continuation remains in the original
paired whole-owner vector. Its extra `usize` grows the existing backing
allocation per catch-vector capacity slot, with no separate vector or header;
cleanup no longer scans the catch depth. Nonmonotonic-depth and caught-unwind
tests cover pop, clear, and restoration behavior.

### BIF and runtime-call precedence

External calls consult registered BIF and process-BIF tables before executing a
loaded module's stub. OTP ships many BIF modules with `nif_error` placeholder
bodies; auto-loading one must not hide DREAM's native implementation.

Some runtime modules require more state than the ordinary BIF signature can
carry. Their calls are intercepted here and delegated to the owning subsystem.
Keep these intercepts narrow and route reusable behavior downward rather than
growing an alternative runtime inside the dispatcher.

The node atom table remains the single authority for atom admission. The
default interpreter reaches it through the runtime atom intercepts. All
selected list and binary atom conversions resolve through the process-BIF
table, where the lexical process capability reads or admits a canonical atom.
External, dynamic, and fixed BIF calls use that selected route. Fixed `Bif`
and `GcBif` forms qualify the original process table entry and arity after
the dedicated dictionary route, before stateless map consumers. GC-aware
forms record the compiler-supplied live bound before materializing arguments in the rooted
inline holder with the original destination and fail label. Synchronous
process providers use the existing inline completion authority; this does
not extend inline opcodes to trapping providers.
Registered canonical process providers own atom conversion; the retired
runtime atom intercept implementation is absent.

`file:copy/2,3` illustrates that boundary. The interpreter decides whether both
arguments are bare filenames; if they are, `dreamvm-bif-file` owns path
decoding and one dirty-I/O trap covering open, transfer, and close. Handle and
`{Filename, Modes}` forms continue through OTP's `file.beam`. No filesystem
operation runs in the dispatcher.

The stateless `file:*` compatibility intercept preserves the delegated
`NativeOutcome` rather than collapsing it to a synchronous term. Host-backed
metadata, link and cwd operations, file-info writes, and path mutations can
therefore park through the ordinary BIF trap handoff. The `erl_prim_loader`
bridge does the same for host metadata and cwd requests while archive-backed
metadata remains an in-memory result.

Selected `erl_prim_loader:get_file/1` enters its process-aware lexical BIF
with the caller's original filename root and a frozen code-path snapshot.
The worker evaluates host and archive candidates in the same ordered search,
preserves the winning full name and final POSIX reason, and parks the caller
until its destination-owned result and registered-logger event settle. The
interpreter no longer answers exact archive paths ahead of the search, which
would change first-match order when a host directory appears earlier.

For `file:read_file/1`, `read_file_info/1,2`, and `read_link_info/1,2`, an
atom filename continues into OTP `file.beam`, whose `file_name/1` expands it
before `prim_file` sees it. The corresponding private selected `prim_file`
entries reject a bare atom, as the pinned NIF does. The real-BEAM file
differential covers the read and metadata routes, including option-bearing
calls and their private atom rejection.

The native `file:consult/1` bridge follows the same contract. A host-backed
whole-file read keeps its dirty-I/O trap, then parses the returned bytes with a
cloned handle to the VM atom table when the trap resumes. Embedded consults
remain immediate. Treating a trap as a missing BIF would incorrectly turn an
existing configuration file into `{error, enoent}` during release boot.

On-demand distribution startup follows the loaded OTP `net_kernel` and
`erl_distribution` wrappers. Their actual supervisors own live configuration
validation and error construction. The interpreter binds only the concrete
native `gen_server:start_link/4` child. Dynamic stop follows the same real
supervisor terminate/delete path. Static and dormant stop classifications
remain synchronous: `{error, not_allowed}` and `{error, not_found}`.
The init snapshot retains the CLI-resolved long/short naming mode outside
the public flag table, allowing `net_kernel:longnames/0` to remain correct when
native distribution deliberately withholds `-name` or `-sname` from OTP boot.
Scalar net-kernel results admit their atom through the calling VM table before
register publication. Atom capacity refusal requests the existing catchable
`system_limit` materialization; a bare VM needs no result-atom preseed.

The supervised on-demand distribution cut replaces the public start
intercept with the actual OTP wrapper and supervisor path. Its concrete
native child binding must reuse the original `gen_server:start_link/4` call
admission. Resolve the internal BEAM bridge before consuming that admission,
then transfer its exact return mark and native caller into the ordinary
caller or tail continuation. Running a second preflight for the bridge MFA
would overwrite a yielded original admission; the bridge is not a second
observable call boundary. Other `gen_server` starts retain their normal route.

Every dispatch site that can invoke the same MFA must preserve the same
precedence. This includes direct external calls, tail calls, dynamic apply,
external funs, and higher-order BIF callbacks.

A module-local call into a function declared by `-nifs([...])` does not pass
through external-MFA resolution. Lowering replaces that function's `nif_start`
marker with a local intercept. The intercept preserves the registration pole:
ordinary handles dispatch through `BifTable`, while resolver sentinels decode
to their `ProcessBifTable` slot so Env-holding Rustler NIFs receive the live
process context instead of entering the stateless dispatcher.

A local call into an ordinary registered public provider retains its selected
call at the exact callee entry. On replay that entry marker validates the same
activated owner, function, arity and provider before consuming the completed
holder. A provider's NotHandled result may instead enter the retained BEAM
body only at that exact local replacement marker, before any terminal, pinned
result or retirement effect exists. The same request, dispatch owner, IP,
function, arity, tail role and immutable marker successor must still match.
Canonical holder retirement precedes advancing past the marker; the original
entry charge, caller frame, code lease and named-entry trace receipt remain.
Other dispatch sites preserve their existing failure behavior.

Resident transaction failure withdraws an abandoned Rustler call holder before
publishing its replacement exception. The existing contained-drop boundary
releases retained argument preparation, callback documents, terminal plans and
reply receipts without replaying the callback. A detached invocation keeps its
own resource capability; closing its caller receipt does not steal that packet
or stop an admitted dirty body. The constructed
`transaction_failure_retires_original_rustler_call` law pins caller-holder and
independent packet custody, separately from actual dirty-body lifecycle tests.

Linked Rustler process-BIF calls also receive the exact committed resource set
for their callable generation. Before constructing the mutable call `Env`, the
interpreter verifies that the process-BIF entry's native owner matches the
target module's module-keyed interception and that its authoring surface is
Rustler, clones the set while holding the code-server lock, clones the process
table's local-node identity, and releases the lock. The resulting owned route
is both the activation decision and the capability used by the body, avoiding
generation skew from separate validation and resource lookups. The shared MFA
funnel preserves native, intercept, and process-BIF precedence before ordinary
`CallExt` and `CallExtOnly` user-module dispatch admits the target's exact
CodeServer current generation. The process module table is only a compatibility
fallback when no CodeServer is present; an old snapshot cannot execute deleted
code, suppress autoload, or provide a target-module undefined-function hook.
That immutable fallback uses fixed module-hash buckets under one snapshot root.
Unchanged buckets are shared across publication, and a retained root keeps its
owners alive for that reader. Bucket collisions can increase publication copy
cost, while lookup performs one shard selection before the local map lookup.
The dynamic direct-MFA family follows the same authority: `Apply`, `ApplyLast`,
and the `erlang:apply/3` external entry classify the target as an exact current
export, an exact current owner missing the export, or an absent module. A
current export installs that owner, a current miss may enter only that owner's
`'$handle_undefined_function'/2`, and only absence may request autoload. The
non-tail form pushes one caller frame. The tail form resolves and stages any
handler before changing its physical Y/stack state, then deallocates only after
callee or handler entry commits; retry and terminal unwind retain the original
frame. The `erlang:apply/3` entry retains expanded target arguments through
handler selection. One shared selected replay classification restores its
outer `{Module, Function, Args}` registers for module load and activation,
module information, resident stateless settlement, callable-purge admission,
call-trace emission and semantic work, and runtime-debugger service. Module
activation rebases its register retry first. Callable admission likewise
rebases its direct X0 sidecar before the outer registers are restored, so a
nested `apply/3 -> apply/2 -> LocalFun` purge wait cannot replace the outer
module with the inner closure when the scheduler resumes it. These services
are source-free or retain the target inputs in a process-owned holder; a
committed exception does not replay.
This current-generation rule also covers a fully-qualified call from old
same-module code; the local `nif_start` intercept uses its exact module object.
A named external fun likewise resolves current code and never uses a top-frame
capability as code-selection authority. An
intervening process BIF or synchronous static external-fun dispatch installs a
mask only when an outer capability is active. The single frame stack is nested
and unwind-safe and never appears on public `EnvOps`.
`Scheduler::run_one` preserves the necessary identity by seeding a fresh
dispatcher with the task's exact `Arc<DreamModule>`; dispatcher park/resume
state carries that same `Arc` rather than reconstructing a module by name.

Marked dirty Rustler companions use the same generation selection without
widening ordinary `BifTable` dispatch. The local `nif_start` intercept resolves
its exact module generation; the shared static-MFA funnel and named external
funs select current target code. It hands the owned capability through a
dirty-only table entry, and the worker installs it around decode, body, return
conversion, and detachment. No `ProcessTable`, mutable process Env, or resource
registry query crosses to the worker.

The fast dirty-companion and authoring-surface rejection happens before
interception inventory or the code-server mutex. Ordinary BIFs therefore avoid
the resource-resolution lock, owned `Arc`/local-node clones, and TLS frame; a
matching Rustler call pays those costs. Benchmark that complete cost with the
public `ResourceArc` value/codec slice; a cache before that consumer exists
would add lifecycle invalidation complexity without representative evidence.
The same authoring-surface check keeps a DREAM-native BIF independent even when
it shares both BEAM module and Rust crate with a Rustler declaration.

### Code loading and invalidation

An unloaded external call returns `ModuleNotLoaded` with the exact retry site.
The scheduler resolves the module through the VM's code path, installs it in the
code server and dispatch table, and retries. The default owning-term build uses
the staged continuation protocol for native higher-order callbacks. Every
non-static external fun first becomes an unentered rooted MFA carrier. Slot
entry moves it through the shared `CallFunLast` dispatch funnel without
replaying the native BIF. Wrapper-load or activation refusal restores the exact
carrier. Only a stock-handler absent module converts it to the
external-autoload carrier; the scheduler parks that carrier on the shared
module flight and slot entry re-resolves the same callback on each wake,
consuming the exact flight terminal there when one is present. Bounded
serverless and test-only callers without scheduler context retain synchronous
fallback. The selected execution-word build has no separate lists or maps
higher-order BIF tables. It executes loaded OTP module bodies through ordinary
resident `CallFun`, while selected lexical BIF rows own the resident list and
map continuations they admit.
It compiles no inline-import host or interpreter re-entry override and has no
owning-exception containment bridge for that deleted re-entry. A future
generated native statepoint must provide its own execution boundary.

Each VM owns a `CodeLoadEpoch`. Export-call caches compare the epoch and table
snapshot before reuse. Writers publish the new table before bumping the epoch;
readers use the matching acquire ordering. Interpreted-module breakpoint
publication uses that same callable-policy authority. Install and clear update
the installed VM's registry and fast count, then advance its original epoch
while holding the registry write lock. Native entry checks for active
breakpoints after its epoch snapshot; later policy changes invalidate prepared
machine calls through their existing guards. Independent VMs retain independent
registries and epochs. Code deletion and purge also consult live frames across
processes before removing an old generation.

### Callable-generation execution leases

The production bytecode and interpreter-backed higher-order routes in this
boundary share the CodeServer admission seam: `call_fun` and `call_fun2`
including tail forms, `erlang:apply/2`, and higher-order setup and resume.
Local-fun admission
matches the closure's logical ErlFunEntry identity against current first. An
identical-byte reload therefore selects current. Old is consulted only when a
distinct current generation does not own that identity. An external
`fun M:F/A` always admits the exact current record.

Fun metadata reads use a separate borrowed observation of those installed
identities. The interpreter resolves digest, index, and callable arity in
current or callable old code and returns only the canonical function atom.
Purge preparation already makes the old name unavailable, matching OTP's
withdrawn active fun address, even while admitted execution leases remain.
The read never acquires a callable lease or treats a module snapshot as
execution authority.

Admission returns a move-only `CallableGenerationLease`, never a raw module
owner. The interpreter places it inside one private `ExecutionModuleOwner`
record shared only by typed active, return, higher-order, catch, and bottom
continuation handles. Non-tail calls move the caller owner to the return frame.
Tail calls replace or release the active owner. Higher-order callbacks move the
caller owner beside their continuation, and catch entries keep an exact owner
through same-name generation switches. Suspension preserves these holders;
return, unwind, `hibernate/3`, and process teardown release them at the
corresponding activation terminal. CPC scans the same holders by exact
code-server and generation identity. Direct/serverless execution retains a
separate module-pointer comparison fallback.

Preparing old purge changes admission to `PurgePending` before CPC fanout. A
matching direct or higher-order call roots its fun and arguments, parks on a
wakeable retry, and re-resolves at slot entry. Abort restores `Old`; completion
makes the old entry unavailable. Hard purge claims `PurgeKilling` before the
first kill. If its coordinator disappears after that claim, the generation is
`PurgeRetiring`: entry stays closed and CPC still sees admitted holders. After
every lease drains, observations treat old as absent and a later applicable
CodeServer mutation clears the physical slot.

The direct default-runtime `erts_internal:purge_module(Mod,
prepare_on_load)` intercept maps only the code server's typed `NoModule`
classification to `false`. A current, old, pending, or preloaded registration
without the exact failed candidate remains `badarg`. The on-load coordinator
also treats a disappearing module as its failed terminal rather than reusing
the direct BIF's absent-module answer, because it already owns a rejected
candidate transaction.

When neither current nor old owns a local fun identity, the result follows
OTP's `beam_unloaded_fun` split. A loaded current module yields `badfun`; no
current module tries autoload and then reaches `undefined_lambda/3` and `undef`.
The `undef` stack starts with the exact `{Fun, Args, []}` frame built by OTP's
undefined-lambda terminal. Tail `call_fun_last` and `call_fun2_last` forms omit
their discarded raise-site frame while retaining that prebuilt frame and the
outer continuation. DREAM does not yet route this local-fun terminal through a
custom `undefined_lambda/3` error-handler implementation.

An external fun entered by the direct `CallFun` family admits the code
server's current generation before deciding whether autoload is possible. The
process module table is a visibility cache, not execution authority, so a
snapshot that predates compilation or activation cannot hide the latest
current generation. Nor can a stale snapshot suppress autoload or supply a
target-module undefined-function hook after the CodeServer has no current
owner. Once the current export misses, the process's configured
`undefined_function/3` handler has the first decision. A callable custom
handler runs without loading the target. A configured custom module whose
callback is unavailable raises the exact target-MFA `undef`; it does not fall
through to stock policy. Only the stock `error_handler` may autoload an absent
target and, after a loaded export miss, consult the target module's
`'$handle_undefined_function'/2` before the exact MFA terminal. When an absent
target module is undergoing its first load with an active `on_load` hook,
concurrent callers under the stock `error_handler` park on the candidate's retry
control (`CallablePurgePending`) instead of immediately failing autoload with
`undef`. Once the hook commits, resumed callers dispatch into the newly published
generation; if the hook fails, the retried call resolves to `undef`. The hook
runner itself avoids self-call deadlock by raising `undef` immediately without
parking, while a process with a configured custom `error_handler` executes that
handler immediately without parking. Tail calls
enter either callable handler without pushing a return frame and deallocate
their Y frame only after the reroute is fully prepared. Dynamic
`erlang:apply(Fun, Args)` keeps local closures on the separate
`undefined_lambda/3` policy. In the default composition, a loaded external
export miss retains the exact admitted generation, MFA, and expanded arguments
until the caller accepts that carrier, then enters the same handler-disposition
tail as direct CallFun. Its external-fun preparation asks the CodeServer for
the exact current generation without first consulting the process module-table
snapshot. The CodeServer is the sole loaded/current authority, so an activation
later than that snapshot executes immediately, while a truly absent current
generation retains the original `Fun` and `Args` and enters autoload.
Preparation therefore cannot publish an `undef` before a custom handler or the
target module's stock hook gets its turn. The selected composition projects an
external fun's MFA and enters the same direct-MFA disposition as `apply/3`;
local closures stay on CallFun and `undefined_lambda/3`. The same source-free
or process-owned scheduler services restore the original `Fun` and `Args`
registers for same-IP replay. A pending callable purge first rebases its direct
X0 sidecar to the outer fun. A committed resident exception keeps the expanded
arguments rooted and proceeds directly to unwind instead of invoking `apply/2`
again. For direct process-BIF, persistent-term and ETS settlement, lexical
semantic workspace, root, and service stages, and the initial trace-pattern
source request, the
interpreter keeps each enclosing `apply/2,3` input frame in process-owned
`PendingApply` roots while the scheduler consumes expanded target registers.
That target prefix remains unchanged until settlement consumes it; direct
Rustler argument detachment follows this same handoff.
Collection rewrites those frames. A same-IP replay restores the outermost
frame once after settlement. Persistent-term and ETS ready terminals retain
their already published X0 result in a separate inventoried process root while
that replay reconstructs the target call, then publish the result before its
return path. An exception terminal or inline abort retires both the frames
and any ready result without replay.
The real persistent-term fixture exercises external-fun `apply/2`, dynamic MFA
`apply/3`, and nested apply around compound put/get settlements. Its unchanged
result is compared with pinned OTP, alongside the existing detach and major
collection boundary.

Both compositions configure the process handler through the caller's real
`process_flag(error_handler, Module)` call. In the selected composition that
MFA resolves to the lexical process table, settles its exact prior atom, and
commits the new handler before the next external-fun miss is classified.
Integration fixtures make that call in the same BEAM caller that later tests
custom-handler precedence, terminal missing callbacks, autoload suppression,
and tail-frame omission. No scheduler test projection supplies the selected
handler state. These rules follow OTP's external export stub and
`call_error_handler` paths in `erts/emulator/beam/emu/beam_emu.c` and
`beam_common.c`, and the stock handler policy in
`lib/kernel/src/error_handler.erl`.

Selected fixed `Bif2` instructions carrying the canonical
`erlang:process_flag/2` resolver sentinel do not enter the stateless table.
The interpreter captures their arbitrary X, Y, or literal operands, destination,
failure label, instruction position, and exact activated owner in the generic
resident holder. After literal materialization, the same instruction replays
into the direct process-BIF settlement path. A guard failure branches only when
the instruction has a real failure label; `NO_FAIL` raises the process-BIF
exception with its exact MFA frame. The holder remains in the complete running
root inventory until one return, branch, or exception consumes it. The
physical `scheduler` process flag is deliberately absent because binding a
process to a run queue is scheduler authority, not interpreter dispatch.

The same disposition governs external-fun callbacks entered by default native
higher-order BIFs. The native body first yields a rooted, unentered callback;
the next slot installs its arguments, in-flight state, and single sentinel,
then enters the shared `CallFunLast` funnel in an explicit existing-sentinel
mode. Like every external-fun entry, the staged callback admits the
CodeServer's exact current owner without relying on the process module-table
snapshot. That mode adds no frame, performs no Y-slot or stack-word
deallocation, and traces the callback as non-tail; the outer higher-order tail
was already settled before the carrier existed. A callable custom handler
becomes the callback body; a missing or private callback produces the
target-MFA terminal; and stock policy converts an absent module to the
unentered `PendingApplyFun` autoload carrier before joining the scheduler's
shared coordinator. A current target owner with a missing export remains
synchronous and does not create another module flight. Wrapper-load,
activation, ready, failed, and spurious-wake paths preserve the original
callback, caller owner, and tail-frame fact until one terminal is consumed.
Immediate user, handler, and `undef` frame omission derives from
`PendingApplyFun.omit_raise_site_frame`, not from the internal `CallFunLast`
dispatch label. An exact callback terminal keeps its own frame instead of
being relabeled as a fault in the surrounding higher-order BIF. Local funs
remain distinct: their load attempt and `{Fun, Args, []}` terminal continue
through the `undefined_lambda/3` contract described above, never through
`undefined_function/3`.

A dormant fun term owns no lease. A wire-decoded local fun is normalized
against the receiver's exact callable generation after logical identity
admission selects it. An unpurged old generation can own that identity when
current does not; purging the defining generation retains ordinary `badfun`
semantics. External funs use current-export resolution instead.

This is deliberately not a universal module-execution lease. Ordinary MFA
routes stay Direct, and spawn(Fun), `HostOp::ApplyFunNative`, native binding,
and generated callable-generation binding remain outside this C1 boundary.

## Dispatch obligations

`DispatchGates` owns the process fields the loop used to test before every
instruction: a pending code-mutation retirement, a completed or admitted call,
a paid call source, a stateless BIF holder, a saved-call refresh and a
debugger context. It keeps one summary word. A mutable accessor raises the
gate before a field can become `Some`; three conditions the gates do not own
(a native return trace, a trace-pattern compile holder and native call state)
raise theirs through `note_*` calls beside the sites that publish them. The
loop tests the word once. A nonzero word rebuilds itself from the live state
and runs the full checks, so a gate raised too long costs one slow iteration.
Debug builds assert at every fast instruction that a clear word means no
condition holds. Test-observability builds can force every instruction down
the full path with `dispatch_observation::force_all_slow` or
`DREAM_FORCE_ALL_SLOW_DISPATCH`.

A fitting `put_list` or `put_tuple` whose operands are registers, smalls, nil
or module atoms builds in place under the scope segment with no request
object; any other operand or a capacity miss takes the request path.

## Scheduling and reductions

`LatencyPolicy` supplies compile-time cost and yield behavior: a slot starts
with 4,000 reductions and yields at a call boundary once the budget is
exhausted. The original instruction-cost receipt
selects canonical light-BIF ingress before that boundary: direct calls pay one
entry, while external-fun, variable-apply and saved-call exports do not. The
same registered descriptor, or exact native send intercept, selects this policy;
custom providers retain their authored instruction and declaration costs.
Original direct `erlang:apply/2,3` intercepts select the underlying exported
BIF entry policy before the yield boundary. A bounded lexical peek reads only
valid argument-list shape and callable identity; the retained same-IP holder
wins on replay, and normal dispatch still owns validation and activation.
Unclassified targets retain their authored debit. Dynamic calls to apply
exports enter their actual loaded `erlang` wrappers, retaining the original
function ingress, generation and error frames. Nested MFA apply/3 retains
OTP's instruction-level flattening; external-fun apply/3 still enters the
loaded wrapper. No synthetic wrapper body charge substitutes for execution.
Canonical heavy BIFs use the same source-owned dispatch classification but
have no light-BIF entry debit, including static imports. Their declared body
and extra-work receipts remain independent. Process-dictionary declarations
add no fixed body debit; the original holder still owns preparation, exact
commit, refusal, replay and allocation or GC accounting.
Default native integer execution hands external calls back before paying
entry. The original instruction receipt selects their actual cost and yield
boundary. Successful synchronous native projections consult the same pure
entry policy and existing external-body receipt before committing; declined
projections retain the unpaid source and all prior native work.
Stateless canonical fixed-one declarations exclude their entry baseline at the
original once-only invocation. Higher and dynamic declarations retain their
current work receipts and require separate pinned body accounting; light-BIF
classification alone cannot normalize them. Arithmetic reached through `Bif` or `GcBif` suppresses its
registered fixed function-call baseline, matching OTP's inline arithmetic
and integer bitwise instructions. The original stateless operand admission
resolves qualified Small, atom and nil literals directly in its existing
argument holder, avoiding graph-import qualification for immediate values.
Image literals retain their original import, work accounting and retry path.
Dynamic registered models and the original body's extra-work
receipt still charge, and native or external-call arithmetic retains its
registered baseline. Normal registry BIFs enter through one process-owned
accounted dispatch operation, including external funs, opcode-specific paths,
and native intercepts that delegate to a registry body. It evaluates dynamic
costs from the live arguments, applies the active policy multiplier, and drains
the exact `NativeCall` scalar work receipt before inspecting the outcome.
Caught native panics, descriptor refusals, and exceptions all retain the
charge. The receipt drains to zero once; later terminal retries do not charge
that completed body again.

`erlang:system_info(context_reductions)` reads
`LatencyPolicy::SLOT_BUDGET` through the scheduled runtime intercept. The
public answer and the Store-owned task whose budget the run loop resets
therefore have one compile-time authority. `ProcessBifCtx` needs no policy
field, and its unconditional cross-crate layout remains unchanged across
interpreter and scheduler feature combinations.

Canonical dynamic apply and BIF body reduction accounting mirrors OTP:
`apply/2`, `apply/3`, `call_fun`, and `call_fun2` charge one reduction at the
call edge, and non-yielding BIF bodies audited across bitwise operations, type
guards, atomics/counters, and process lifecycle operations are ordinary canonical
light BIFs with no extra body `BUMP_REDS` in OTP. They configure the standard
`cost = 1` entry baseline. When reached via an authored direct `call_ext` or
`call_ext_only` instruction, external call body normalization
(`owns_call_entry_baseline` / `external_call_body_cost`) normalizes this baseline
to zero additional body reductions, avoiding double billing the call edge, while
variable `apply/3` and `call_fun` invocations charge their exact marginal work
differentially locked in `dream_reduction_model_diff`.

The send family has an explicit split cost matching OTP: the Send instruction
or direct external call costs one ordinary reduction; recording mode and
indirect export entry omit that debit. A successful `do_send` also
consumes four virtual reductions from the remaining scheduling budget. Those
virtual reductions do not enter public process or statistics readouts. One
signed slot adjustment excludes the exact virtual balance change, retaining
completed ordinary overshoot even when the virtual operation restores the
exhausted-budget floor. The budget stays normalized around zero with and
without saved-call recording. The adjustment travels with the same execution
owner and resets only when its original scheduler opens a new slot. Errors
and `noconnect` returns do not pay the success-only charge. A send
to a port also pays the port operation it performs: 40 reductions for a
command or close and 20 for connect or `badsig`. The specialised operator,
registered process BIFs, and port intercept share this contract.

Direct port intercepts follow the constants in OTP's `erl_port.h`. Successful
command, control, close, and info operations add 40 raw reductions; a
successful connect adds 20. `open_port/2`, `port_get_data/1`, and
`port_set_data/2` stay at the ordinary call baseline because their OTP bodies
do not add a matching charge. Failed lookups, invalid requests, and a busy
`nosuspend` command do not pay a successful operation's cost. The selected
interpreter feature also selects `dreamvm-port`'s matching protocol, so these
intercepts use its destination-built trap completion and never link the default
context-free registry into a selected term stack.

Old-code frame scans also carry their own work charge. A
`check_process_code` request pays for OTP's module lookup and each
instruction-pointer probe it reaches, then one reduction per 32 logical stack
words when it proceeds to the continuation stack. A self-query charges the
caller; a cross-process query or purge scan charges the target process that
walks its frames. Purge candidates come from the VM-wide live-pid set; local
and sibling-owned targets use the same canonical internal system-task CPC.
Each target retains a rootless prepared Boolean reply, and completion reaches
the purger through stable caller ingress. The purger traps once, waits for every
exact result, then resumes at the post-call IP without dispatching the BIF body
again. A missing target contributes `false`; a ready wait without its verdict
is an invariant failure rather than permission to delete code.
Hard purge keeps at most ten kills in flight and remains
trapped until their lifecycle records have been reaped. Like OTP's code purger,
this completion wait has no timeout; an untrappable kill must reach a terminal
process state before the operation returns. A trappable exit aimed at a soft or
hard purging caller stays queued until the barrier completes, then takes effect
before the caller's next BEAM instruction. A fatal caller exit may retire the
caller-owned scan through ordinary owner exit.

The selected `module_loaded/1`, `loaded/0`, and `check_old_code/1`
providers borrow one visibility callback from the exact interpreter context.
It observes canonical code-server current and logically visible old generations.
Pending-only code and reporting-only preload classifications do not imply
callability. Slot dispatch snapshots can retain deleted owners and therefore
do not decide these queries. Ordinary preload publication commits through the
same current-generation transaction; hidden direct activation explicitly grants
no ordinary code-query visibility. `loaded/0` includes logically visible
old-only generations. An absent code-server capability returns `system_limit`.
Its fallible canonical atom snapshot is built on the caller heap through the
existing native return builder; these queries create no registry or module
owner and perform no code mutation.

Direct code-index metadata BIFs remain baseline-only. OTP 29's
`erlang:module_loaded/1`, `loaded/0`, `get_module_info/{1,2}`, and
`check_old_code/1` neither bump reductions nor yield; the apparent size of a
returned list is not itself a reason to invent a cost. `finish_loading/1`
yields only while waiting for code-load permission or the code-index barrier,
not as a proportional list walker.

Under the selected term heap, `get_module_info/{1,2}` retains the exact
activated module generation and requests one scheduler-owned resident build.
Attr and CInf metadata remain portable image-qualified values until a single
transaction imports the required roots and constructs the complete answer.
The request restores the pre-call reduction budget, and the run loop retries
the same instruction immediately after publication, so the call pays one
ordinary reduction and introduces no fairness yield. `module_info/1` returns
the OTP 29 order `module`, `exports`, `attributes`, `compile`, `md5`.
`module_info/2` accepts `module`, `md5`, `exports`, `functions`, `nifs`,
`attributes`, `compile`, `native_addresses`, and `native`. Missing or stripped
Attr and CInf chunks produce `[]`. The `nifs` result preserves the exact
current generation's ordered `{Name, Arity}` descriptor snapshot.
`native_addresses` remains `[]`, matching OTP 29's non-native-code result.

High-level `code:*` calls have a different owner in OTP: most run in the
`code_server` process. `code:all_loaded/0` executes an `ets:select/2` over that
process's module database, so the scan is reduction-accounted and can trap on
the server while the caller waits. DREAM has no code-server process and scans
its Rust registry in the caller. It therefore charges one additional reduction
per code-server or preloaded record inspected, through the shared direct and
external-fun intercept. A pinned OTP probe over 1,000 calls added 438,990
code-server reductions after 500 more loaded modules, confirming that the
server-side work is proportional even though the caller's wrapper is not.

Filesystem-backed explicit loads and whole-path queries use the code-service
request seam. The interpreter validates BEAM arguments and submits normalized
requests; it does not read directories, parse BEAM files, lower modules, or
publish generations in a scheduled direct call. The scheduler service performs
blocking preparation off-thread, then owns staging, atomic publication,
sequential `on_load`, cancellation, and the caller's proportional reduction
charge. Invalid arguments remain on the synchronous compatibility dispatcher so
their exact OTP exception class is decided in one place.

Selected `code:atomic_load/1` retains its authored input while scanning and
copying binary windows within the caller's reduction budget. Its invalid-input
terminal carries the original arguments and a complete Erlang callee frame.
The frame location comes from the exact activated `code` generation's
`FuncInfo` or error-call instruction, including an empty location for stripped
line metadata. Source metadata scanning and filename construction are charged
before that work; no source file or line number is inferred from Rust code.

Only `dreamvm_boot_driver:load_modules/1` issues a script-position-qualified
boot load request. Other calls from that driver, including static socket
initialization, use ordinary `ensure_loaded` requests and do not consume the
boot script's exact `primLoad` plan. Boot load requests retain the issuing
activated generation for the scheduler's publication check.

Selected `code:get_path/0`, `compiler_dir/0`, and `objfile_extension/0`
construct their charlist results through the resident build and replay path.
The code path and code server remain the read authority; replay completes the
retained answer before another read can observe a changed path.

The ordinary reply channel and the retained `load_binary` purge handshake
carry the same one-shot `TrapCompletion`. The scheduler captures only
purpose-specific host data in its recipe. The interpreter stores that recipe
unchanged until the exact parked
resident builds the return or exception, including nested native-import and
module-list results. No `Term` or `OffHeapTerm` conversion crosses the selected
reply boundary. Completed purge work carries its scalar reduction charge in
the same recipe. The scheduler charges the resumed process after the guarded
recipe call, including failed installation or unwind, without thread-local
polling state.
For a valid `code:load_binary/3` call, the selected interpreter projects the
module and advisory filename from the caller's exact resident roots, copies
the binary into host-owned bytes, and submits that typed request to the
serialized code service. The private purge handshake remains process-owned;
no detached owning term survives the submission boundary. The filename list
projection preserves each Erlang integer, including negative and large
values, so code reflection can return the caller's original list.

A retained `load_binary` hard purge is also an exit-signal barrier. The process
keeps the exact purge trap and queued signals through its caller-owned scan and
the code service's final publication result. Selected slot entry suppresses its
ordinary high-priority signal drain only in those two states. It finishes the
scan and final result first, then drains the queued signals before processing a
pending exception or executing any post-load BEAM instruction. Other
load-binary waits do not gain this deferral.

The release-install ERTS guard uses the same service. It submits the release
root and target version, traps at the current call instruction, and retries
with the original argument after the worker reads `releases/RELEASES`.
Cross-ERTS targets return DREAM's explicit `no_erts_upgrade_path`; same-ERTS
and unknown targets continue into OTP's `release_handler.beam`.

Compatibility load paths likewise derive `LoadedModuleInfo` before dropping
the decoded `ModuleRepr`. Runtime reflection and source provenance continue to
read the lowered `DreamModule`; object-code operations reread the selected
source bytes rather than retaining a disassembly tree.

Higher-order BIF callbacks use the same suspension machinery as direct calls.
Bytecode callbacks carry their resolved entry IP into a pending apply-fun
continuation. A native external fun whose registry entry may suspend carries
its immutable BIF handle instead; at the next slot boundary the interpreter
dispatches it once through the ordinary MFA funnel. Wrapper loading, reduction
charging, traps, yielding CPU continuations, mailbox awaits, nested
higher-order calls, and exceptions therefore keep their normal behavior.

Every resolved static native callback uses the staged path, including a
callback that happens to return synchronously. Higher-order native callbacks
are uncommon, and paying one scheduler turn gives the runtime one complete
rule for every possible native outcome without a fragile suspension
inventory. Dirty CPU and dirty I/O declarations then perform their ordinary
worker handoff, including declarations lowered from Rustler. Normal Rustler
registrations are process-aware; as external-fun callbacks they enter through
their loaded BEAM wrapper and the ordinary bytecode apply-fun staging path.
The remaining synchronous fallback is limited to serverless calls, test
doubles, and other callers without scheduler context; it is not a second code
loader.

Runtime-state intercepts follow the implementation they replace, not the
apparent size of their result. OTP 29's C-backed atom-conversion bodies,
`system_info/1` direct arms neither bump reductions nor yield, so DREAM
intentionally leaves them at the ordinary call baseline. The selected
`match_spec_test/3` provider yields during bounded source detach, lint,
compilation, evaluation, and diagnostic rendering. Its original arguments
and result remain in one process-owned root cohort across retries.
Lint and compilation nominate a ready normalized source through this same
owner's source request. The numeric diagnostic translation retains original
variable labels; term-bearing diagnostics render the normalized source.
The complete match-spec transaction uses one lazy, fallibly admitted boxed
owner. Admission reserves its storage before advancing the generation clock
or publishing the call trace. Refusal leaves the original argument registers,
source and clock unchanged. The same owner retains every detach, compiler,
evaluator and terminal stage; root visitation and refresh project that owner
without a second authority. Idle processes retain only its absent pointer.
The loaded `binary_to_atom/1` and `binary_to_existing_atom/1` Erlang
wrappers retain their actual function ingress, nested `/2` call and return.
There is no native one-argument shortcut or aggregate wrapper declaration.
The `/2` process-aware emulator leaves add no fixed body debit, matching
`erl_unicode.c`; their original atom admission, validation, result and GC
owners remain unchanged. Wrapper use requires ordinary code admission.
There is no runtime atom intercept. The
synchronous `statistics/1` counter and run-queue arms remain baseline-only.

`memory/0,1` capture one VM-local snapshot per call. The snapshot visits each
resident process once for DREAM's heap estimate, derives every requested
category from those aggregates, and charges one additional reduction per entry
visited. This is DREAM implementation work, not a copied ERTS cost: OTP 29
requests allocator summaries from its fixed set of auxiliary threads and
receives their replies in Erlang (`erlang.erl::au_mem_data/1`,
`erl_alloc.c::erts_request_alloc_info`). A pinned oracle remains flat when the
live-process count grows, so DREAM does not add a process-count continuation
that OTP does not have. Atom- and list-shaped `memory/1` arguments capture
before category validation, like OTP; the scalar fallback does not.

Selected `statistics(garbage_collection)` and `statistics(io)` read the exact
calling VM's existing collection and port/classic-socket byte accounting
owners. The scheduler builds the rootless observation directly in the caller's
selected heap; no thread-local fallback or local process count contributes.
These observations do not reset counters, so a storage retry can safely reread
them. Destructive last-call counters and proportional scheduler snapshots still
need their complete selected observation and terminal joins.
Pinned OTP 29's modern terminal NIF bypasses port-driver accounting, so console
input and output do not contribute to `statistics(io)`. The selected host sink
and terminal reader retain no registry or separate console counter for this
purpose. OTP `io.c` and `erl_bif_info.c::statistics_1` own the counter contract.

The statistics gather audit follows the work DREAM actually performs.
`scheduler_wall_time` and `microstate_accounting` clone their per-scheduler
state and construct one record per total normal scheduler, including offline
schedulers; they charge one additional reduction per record. The disabled
wall-time fast path remains baseline-only. `garbage_collection` and `io` read
fixed VM-local atomic aggregates and remain baseline-only.

OTP implements these four keys as request fan-outs followed by Erlang receive
loops. Its BIF trap transfers control to the gather function but does not by
itself force a schedule-out; the caller parks only while a scheduler reply is
unavailable. DREAM has no remote replies to await: its GC and I/O aggregates
are constant-time, and its wall-time and microstate snapshots are immediately
available from the current VM. A synthetic continuation would therefore add a
state transition that does not correspond to DREAM work. The scheduler count
is configuration-bounded, and proportional construction is charged at the
runtime-intercept seam for both direct calls and external funs.

`dreamvm:native_info/0` and continuation-form `native_info/1` are additive
DREAM APIs with no OTP cost to copy. Their canonical process BIFs own query
admission and surface metadata. Scheduler settlement obtains ordered owner
observations and exact-VM CodeService metadata; interpreter helpers construct
the immutable pages and PID lenses. They charge one additional reduction per
resident entry the enumeration actually visits, under the active policy
multiplier. The point-lookup form also charges each dangling-import and
NIF-interception entry copied into its node-wide metadata fields; a lookup that
finds none keeps the call baseline. Pagination bounds the returned term but
retains immutable observations of one captured exact-VM PID inventory. The
ordered reads occur at each target owner ingress, rather than one simultaneous
instant. The first page charges the captured inventory size; continuations
charge the rows copied into that page. Completed page and PID lens observations
are retained through destination allocation retries without another read.

`erlang:apply/2,3` are specialised call instructions rather than ordinary
BIFs. Their call transition costs one reduction through the normal CallExt
baseline; the target BIF, when there is one, adds its own registered cost.

The interpreter's canonical intercept inventory includes `erlang:apply/2,3`,
`erlang:send/2,3`, and callable `erlang:'!'/2`. The scheduler uses those exact
rows alongside registered BIF entries to activate hidden native entry
trampolines. A spawned native MFA therefore enters the same selected call
transaction as an ordinary external call, including send publication, without
entering a preloaded module's native stub. Send retains its position in the
ordered intercept chain.

The selected persistent-term intercept restores the pre-instruction reduction
budget when it first requests scheduler settlement. Bounded detach, snapshot,
and measurement work carries its own explicit charge. Every nonterminal stage
retains the request and retries at the same instruction; only a ready value or
`badarg` replay consumes the holder and applies the ordinary call cost.

`DispatchStep` is the internal control channel between opcode handlers and the
loop. Its terminal variants become typed `InterpError` handoffs at the public
boundary. Do not smuggle scheduler state through sentinel terms or string
errors.

Long native higher-order BIFs use explicit continuations so callbacks can yield
and resume without losing the fold, map, or sort state. The remaining nested
`apply_fun` path is protected by a native-stack headroom probe; removing that
bound requires a full trampoline rather than loosening the probe.

Bulk native CPU work uses `NativeOutcome::Yielding`. The interpreter owns the
continuation in `ProcessImpl` and charges only the reductions that its resume
reports as completed. The first resume runs in the invoking scheduler slot
after the holder transfers its complete argument roots. Later resumes run at
slot entry. An unfinished slice returns the ordinary runnable `Yielded`
handoff. A final value resumes the original call;
a final exception enters normal catch and unwind handling. Retained terms are
part of the scheduler's GC root set. The scheduler temporarily pins a task while
this non-`Send` state is installed. Tail calls and top-level spawned BIFs use the
same continuation path rather than an asynchronous trap.

A `bif` or `gc_bif` opcode may park the same way. Those opcodes do not follow
the call return convention: each names its own destination register, which may
be an `X` or a `Y` slot, and may carry a failure label that an exception
branches to instead of raising. The park therefore records the destination and
the label alongside the continuation, as scalar state carrying no term, and the
resume trampoline reproduces the opcode's own completion arms rather than
writing the call-return register. A call-form park records the resting `X[0]`
and no-fail pair, so both call sites share one completion path.
`erlang:length/1` is the BIF this exists for: OTP slices it, so DREAM must
release the scheduler mid-walk and land the count wherever the opcode asked.

### Hibernate lifecycle

Both hibernate forms cross the scheduler boundary through one typed
continuation. `erlang:hibernate/0` records a caller resume point, makes `ok`
live in X0, and preserves the call stack and any pending higher-order-BIF
continuation. `erlang:hibernate/3` records the replacement MFA entry and
arity, installs its arguments in the live X prefix, and discards every part of
the old continuation, including the paired higher-order-BIF and caller-module
stacks.

Argument validation rejects through the existing BIF exception materializer
before that discard. Both `badarg` and argument-limit `system_limit` retain
the original `hibernate/3` frame and complete argument list.

A scalar parked lifecycle distinguishes the retained caller from the
replacement MFA until actual code resumes. Control-only signal service keeps
both forms parked without retaining another value or code owner. Only the MFA
form reports `erlang:hibernate/3` and an empty stack through introspection;
the caller form preserves its ordinary frame observations.

The continuation derives its own live X extent, so a hibernate kind and an
incompatible register count cannot travel independently. Interpreter
assertions require quiescent exception, trap, mailbox-await, and native-work
state at the handoff. They also enforce the preserved-caller versus
replacement-MFA stack contract before the scheduler can collect or park the
process.

The scheduler feeds both continuations and the ordinary running lifecycle into
one `RootInventory`. `ProcessImpl::gc_root_authorities` exhaustively
destructures the complete interpreter record, including optional JIT fields,
before minting sealed public-call, current-native, and parked-parent zero
authorities. `NativeRecursionContinuation` is the only current parked parent.
Its exhaustive detached-root assertion permits raw fixnums, code identity, and
reconstruction metadata, including module and site `Arc`s and a `Vec<usize>`
continuation stack, but no process-heap term word, Rust stack, future, TLS, raw
native frame, or opaque scanner. The separate transient `UnwoundFrame` path is
term-bearing: its `Vec<Term>` stays rooted until interpreter reconstruction
consumes it. A future term-bearing parent must publish an exact compact
process-owned `ExecutionWord` spill through the versioned scheduler statepoint
segment instead. The
running scope admits its selected X and Y extents, dictionary, caught trace,
exception, pending exception events, pending apply state, and yielding BIF.
The yielding holder owns a generational root slab. An intrusive vacancy index
selects reusable slots without scanning retained values. An occupancy index
bounds category-rank and mutation work by the machine index width while
preserving stable slot identities and collector order. Take/restore rollback
unlinks the exact vacancy without allocating, and exhausted generations never
reenter reuse. Selected term builds capture opaque source pins from this same
slab. Every requested ID validates before fallible storage reservation for the
actual cohort length; each pin still qualifies its word through the process
term scope. Only a moving fallback asks for the complete mutable root inventory.
Binary-length, bounded
binary-window, and small-integer requests validate the wrapper and slot
generations before joining the process term scope, while the complete root
inventory visits only occupied slots. A scoped binary-window request delegates
from the installed slab word through `RegionSetTermRef`; borrowed storage never
leaves the callback, and a released, stale, or foreign ID fails before the
callback runs. Unary-window normalization preserves allocation refusals as
allocation errors so the original continuation can retain its retry state.
The paired request validates both IDs first, joins both words in
one process term scope, and nests their bounded projections so an unavailable
side invokes no continuation callback. Return builds and late `length/1`
exceptions settle through the same resident transaction authority.
Selected ETF continuations retain their original arguments in this slab for
their entire encode or decode. Fun environments, native-record values, map
snapshot children, and decoded build roles enter it only through typed
semantic requests. A caught yielding exception keeps its original arguments
long enough to build the synthetic MFA frame, while unwind and deallocation
retire every abandoned physical Y slot before the complete inventory can move.
The lexical map snapshot uses the exact executing module capability and
requires the scheduler lease to belong to the same VM before it observes or
mutates continuation workspace. Flat and HAMT maps therefore survive bounded
steps and collection without retaining a raw child word or source pointer.
The Dispatcher delegates fitting map update and lookup settlement to the
original ProcessImpl owner methods under that same ProcessTermContext and
scheduler lease. The caller retains a clear lexical workspace without an
instruction barrier. Update eligibility still names actual assoc/exact
opcodes, excluding tail BIF completion. Escapes keep produced progress and
prepared point custody in the original request and holder; no advancement or
debit is replayed to transfer settlement.
Map opcode admission likewise belongs to the original ProcessImpl. Dispatcher
passes the same executing module borrow and canonical operands; that owner
supplies activated literal qualification and label resolution. Admission keeps
source and destination alias ordering, original IP and generation, and BIF
tail-completion coordinates. The caller owns the existing opcode debit.
An emitted representation-order scalar key keeps a prepared tail-role
retirement proof through the heap commit. The postcommit snapshot partition
forgets that semantic role and releases its holder root together with result
and checkpoint publication. Object keys keep their inventoried roots.
For a representation-order scalar overlay prefix, the wrapper preflights an
opaque batch before admitting any child role. Its one-shot postcommit partition
publishes the final accumulator and advances only the number of committed
associations. The existing single-entry path handles non-scalar keys and
entries that already carry semantic roles.

It also admits any unpublished or ready resident operand and module-info
result, plus the stable source and ordered case cohort for a retried
`select_val`. Hibernate asserts that all one-shot holders are absent.
Persistent-term settlement, trace-pattern source compilation, and rooted
lexical semantic work must likewise reach a terminal or abort before either
hibernate root scope can be minted.
Fresh native-record construction adds its supplied resident fields and final
result to the same running inventory. Defaults remain qualified through the
exact defining `ActivatedExecutionModule`, including a foreign active
generation, until the scheduler consumes the build request.
`hibernate/0` admits X0, the full retained Y stack, dictionary, caught trace,
and pending apply state. `hibernate/3` admits only its arity-sized replacement
X prefix, dictionary, and caught trace; executable assertions reject exception,
yielding, pending-apply, and old-stack state at that boundary.

Slice 5a sends these providers through one representation-neutral category
seal and supplies a migration-only owner-bound `ExecutionWord` admission.
Interleaved dictionary keys and values land in distinct exact ranges while
preserving order, and each mutable provider is enumerated once. The
public-call, current-native, and parked-parent zero authorities, together with
the scheduler task and native-owner absence proofs, remain in a typed bundle
until collection ends. Production interpreter storage remains `Term`, and the
dynamic native-statepoint arm remains explicitly rejected until a later
generated vertical supplies its compact spill contract.

`select_val` never projects a portable case into a legacy owning term. The
interpreter qualifies the optional literal source and every case through the
exact `ActivatedExecutionModule`, snapshots a register or unwritten-X source
into one private root cohort when compound comparison is required. Small,
atom, and nil sources with inline scalar cases instead use one scoped lexical
read, qualifying every case against the exact activation before branching in
bytecode order. This path does not bypass an installed cohort, and preserves
the first duplicate and failure label. Image or compound cases retain the
cohort protocol. The scheduler batch installs those activated roles under the
complete running root inventory and
compares owner-joined `RegionSetTermRef` values in bytecode order. A dense
integer index is consulted only after the lexical source projects to a small
`i64`; an ineligible source or absent index retains the ordered linear path and
therefore the first duplicate case. The scheduler publishes only the scalar
target and immediately retries the same instruction, which performs the sole
branch and reduction effect.

Selected `is_tagged_tuple` likewise remains within one lexical operand read.
It resolves the expected tag through the active execution owner and compares
the tuple arity and leading canonical atom without reconstructing a `Term` or
exporting an owner-relative child word. The instruction advances once on a
match and otherwise takes the original guard failure branch.

Fresh `put_record` construction likewise yields before writing its
destination. The interpreter resolves the complete definition and retains its
exact activated owner, then the scheduler imports supplied literals and
unsupplied defaults alongside supplied resident fields in one native-record
term build. The same request selects the actual private definition through
that exact defining generation, including external definitions; it does not
rebuild metadata from the executing module. The resulting record retains the
definition as a literal child after the temporary generation borrow retires.
Validation follows OTP's ordering: an invalid or inaccessible
definition is `badrecord`, an unknown supplied field overrides a delayed
`novalue`, and neither failure publishes a partial record. The committed
failure is a `ResidentException`; a committed record retries the same IP and
writes its destination once. Record update retains the source instance's
actual definition and maps public declaration ordinals to physical value slots.

The `native_record_admission` Harness benchmark is a fixed-work consumer for
native-record update and creation. It loads the committed `native_records`
BEAM fixture through the ordinary scheduled ETF harness and checks full row
results: register updates use a changing register value, literal updates use
a compound module literal, and repeated creation is the adjacent control. The
`native_records` integration test compares tiny and steady results against pinned
OTP 29.0.5 and pins the lowered update and creation opcode paths. This remains
a baseline workload and does not select a runtime implementation.

## Exceptions and stack traces

BEAM exceptions remain values until they cross the process boundary.
`ProcessImpl` tracks class, reason, catch state, and captured frames; the
dispatcher materializes stacktrace terms only when required. Return and catch
frames carry enough module and Y-stack context to unwind across tail calls and
module boundaries. The interpreter also maintains the logical Y + saved-CP
word count at those frame transitions so the collector can enforce OTP's
combined heap/stack capacity without coupling their Rust storage.

Under the selected term heap, `ResidentException` is the sole live exception
holder. A caught transfer first records only scalar handler, stack, trace, and
generation metadata. The scheduler then lends the complete Exception root
category to one term build that produces the reason, stacktrace, class, and
`catch_end` value together. Publication consumes the holder, restores the
selected frame, and writes X0 through X3 only after the whole build commits.
`raise/3` retains its supplied value and stacktrace through the same role
schema, and EEP-54 error information is built as the canonical singleton map.
The selected ordinary `erlang:raise/3` BIF validates class and the full proper
stacktrace with lexical term references before its registered body can run.
Invalid syntax returns the atom `badarg` as a value. A valid trace keeps the
supplied reason and either preserves a short modern trace exactly or builds
the OTP-capped prefix with legacy frames normalized to four-element tuples.
The supplied trace stays in the stateless BIF root holder until the replacement
build commits; the existing exception holder then owns the reason and trace.
Failed preparation or installation becomes an ordinary resident
`error:system_limit` exception rather than an interpreter panic or a partially
written handler register file.

Fresh opcode exceptions also enter that transaction before an exception holder
is visible. A request names either an exact X prefix, one logical X or Y
register, or one value qualified by the exact activated execution owner. The
request carries only that purpose coordinate and a sealed reason plan. It does
not copy an execution word into a scratch register or expose a module backing.
Tagged reasons such as `case_clause`, `badmatch`, `badrecord`, and `try_clause`
therefore preserve their exact source across resident and activated operands.
`func_info` builds its failing X-register argument list inside the same
resident exception transaction that installs `function_clause`; the live frame
walk remains the sole owner of the function identity and source location.
Compiler re-raise and `raw_raise` install their reason and supplied stacktrace
directly in that resident holder. The former retains the caught class; the
latter validates its lexical class without detaching it. An invalid
`raw_raise` class writes the canonical `badarg` atom and advances normally, as
OTP does. An invalid `wait_timeout` resets the receive save cursor, closes its
lexical operand view, and then requests the resident `error:timeout_value`
terminal. None of these selected paths rebuilds a legacy owning term.

Selected call-entry exception tracing is ordered ahead of both caught handlers
and uncaught process exit. Each return frame owns its pre-armed provider mark.
Unwind counts and reserves the exact mark sequence before moving it, then
detaches one immutable exception value under the same complete running root
inventory. A caught handler is installed but cannot execute until the
scheduler settles those marks. An uncaught terminal similarly retains its
marks until every event is published or becomes inapplicable, before error
reporting and owner close begin. No interpreter word, process owner, or replay
authority crosses that boundary.

Location data comes from the loaded module's line table. Re-raise operations
preserve the supplied trace where OTP does. BIF failures must attach the
observable MFA frame for the call site rather than exposing an internal helper.
The interpreter owns the pinned OTP module-to-EEP-54 formatter selector used
by both default exception injection and selected scheduler-side BIF exception
construction. Default exception injection retains its separate genuine-BIF
classification, so optimized Erlang helpers do not acquire BIF-only metadata.
Boot-rooted captured traces replace the current `handle_apply/3` and
`eval_script/2` boot-driver tail with OTP's `init` chain. Supplied traces
retain their original frames. The internal `dreamvm_boot_driver:eval/1`
helper is likewise omitted so a caught `-eval` stack runs directly from
`erl_eval:exprs` into `init:start_it`.

Panics from supported native boundaries are caught before they can unwind
through the scheduler. Interpreter invariant failures are still bugs and should
remain loud during development.

## Mailboxes, signals, and traps

Selective receive advances a mailbox cursor without copying or removing skipped
messages. `remove_message` commits the selected message and its sequence-trace
token together. A wait parks only after the current scan has found no match.

Under the selected heap, `loop_rec` reserves its destination before reading the
mailbox, copies the candidate word into that register for clause matching, and
retains only a scalar candidate barrier. The mailbox entry remains the canonical
`InboxMessage` root, so later clause instructions may overwrite the destination
without changing which message `remove_message` names. `loop_rec_end` advances
that exact generation without removing it. `remove_message` yields a typed
scheduler request at the same IP; the scheduler settles any receive trace before
consuming the candidate, then the interpreter clears the barrier and advances
past `remove_message` exactly once. Destination or detach capacity refusal leaves
the cursor, token, timer, current register state, and instruction pointer
unchanged.

Selective receive marker optimization instructions (`recv_marker_reserve`,
`recv_marker_bind`, `recv_marker_use`, `recv_marker_clear`) record the current
queue watermark before creating a reference (e.g. for `gen_server:call` or
`monitor`), bind that watermark to the reference, and restore the save pointer
to the watermark before receiving, skipping pre-existing messages in the mailbox.

For `receive ... after T`, the interpreter is the execution authority for
validating `T`: `infinity` and integer milliseconds through
`dreamvm_ir::MAX_RECEIVE_TIMEOUT_MS` are accepted, while negative,
non-integer, and larger values raise `error:timeout_value`. The scheduler only
receives an already validated relative delay. Timed receive remains outside
the JIT's admitted instruction set, so native execution returns here rather
than maintaining another validator.

Signals are drained at safe points and may change the next control action:
links and monitors can raise exits, introspection can snapshot the running
process, and code-purge scans can inspect its live frames. A process parked on
an asynchronous BIF uses a distinct trap-wait state so an unrelated mailbox
message does not wake it early.

The reduction boundary is one of those safe points, not only `receive`. A
process that surrenders its slot because the budget ran out drains its signal
queue first, and a lethal pending signal surfaces there instead of the yield.
This holds however the boundary is reached: a self-tail loop that spends its
whole burst inside JIT'd native code owes the same drain as an interpreted one,
so a compiled busy loop is as killable as an interpreted one, still delivers
the exit a linked `trap_exit` parent is owed, and still answers a
`garbage_collect/1` system task aimed at it.

The selected interpreter accepts a system-task signal by moving its opaque
request root into process pending state. It never projects the identifier to a
legacy `Term`. The scheduler later detaches the identifier under the complete
running or parked inventory and builds the reply in the requester heap.

Selected process-liveness requests are rootless but retain the same ordered
signal law. Draining the target request marks and publishes a prepared reply;
it does not complete the querying future directly. Draining that reply from
the caller's own ingress completes the future and publishes only the pending
trap nomination, so unrelated wakes cannot resume the call.

Canonical foreign process-info enters the loaded real
`erts_internal:await_result/1` after its request and required receive marker are
accepted. The original module, CP and tail wrapper Return remain on the exact
existing return frame. Successful helper Return authorizes the current BEAM
save cursor; it does not restore a prior selected seat. The existing receive
holder distinguishes this permission from an exact selected candidate.
`RemoveMessage` consumes the actual current lane and seat, and `LoopRecEnd`
advances it. Ordinary missing and stale selected holders still fail. A fresh
`LoopRec`, exception or cancellation retires the permission through the same
holder lifecycle. This matches OTP's save-first reset even when the outer
receive had skipped messages before the query.

LoopRec charges the pinned receive helper's four reductions when it begins an
outer-queue fetch, including an empty attempt. Already-inner messages add no
fetch debit; skipped candidates retain their ordinary LoopRecEnd charge. The
resident required-prefix owner captures the accepted Arrival count, completes
Service under that same claim, and retains a paid receipt across allocation,
collection and scheduling retries at the original opcode. Fetched middle work
uses local signal service before it becomes selectable; an existing inner
candidate remains eligible first. Service folds only the fetched prefix before
that opcode resumes. A new later fetch is
a new attempt and pays again. There is no process-info reply surcharge.

Compiler marker insertion and hibernate admission/wake fetch without that
receive-helper debit. A self process-info snapshot likewise completes its free
fetch before building its result, retaining the original query in its existing
process-BIF completion holder if Service is required.

Other selected introspection purposes retain native caller-ingress completion
with a move-only detached result. The target fold moves their request into
preadmitted pending state and services that request before later target code
or ordinary signals can overtake it.

`NativeOutcome::AwaitMailbox` follows the same rule. The watched references,
deadline, current module, and resume offset travel together until a matching
reply, timeout, or exit becomes observable.

## Binary and native-record helpers

The binary dispatcher shares its pure match core with the JIT. Match failures
restore the original cursor and branch to the instruction's fail label; they do
not leave a partially consumed context. Size overflow and malformed operands
must retain OTP's `badarg` versus `system_limit` distinction.

Selected `bs_init_writable` and `bs_create_bin` hand the scheduler move-only
settlement requests instead of adapting resident words back to `Term`.
`bs_create_bin` snapshots the instruction's exact `live` X prefix, the full
initialized Y frame, every distinct operand coordinate, and the entry
destination. Its reversible sizing pass validates every size before append
qualification and reserves the complete tail without reading later put
values. Phase one then installs the unpublished writer and charges append-copy
reductions. Successful owner replacement clears physical X slots beyond the
compiler's live prefix to nil, so a later full-bank root inventory cannot
retain unrelocated words from the replaced owner. Detached operand and result
roots remain in the construction holder. Ordered phase-two callbacks validate
and write each put directly
into that reserved tail without allocation; every successful binary put is
charged before the next segment.

A later put failure keeps the committed append effects but leaves the
destination and instruction pointer unchanged. A failure label restores the
rewritten destination snapshot and branches without constructing an
exception. The no-fail form retains the exact resident root, activated
literal, or resolved scalar offender for EEP-54 materialization. Allocation
retry rebuilds only that exception and never replays phase one or a successful
put. Checked zero append still walks all zero-sized validators and returns the
exact source; private zero follows the writable lifecycle. A construction with
no append finalizes as an ordinary exact-extent binary, not a continuing
writable accumulator.

Selected `bs_init_writable` carries no term roots. It freezes the running root
extents and publishes X0 plus the next instruction only after its writable
allocation commits. Host allocation retries at the same instruction. A hint
outside the nonnegative OTP-small range falls back to 1024 bytes, while a hint
above DREAM's binary limit enters the catchable `system_limit` exception path
without allocating a writer.

Native-record construction uses the selected resident recipes and exact
scheduler-owned term builder. Module visibility and definition lookup stay
with the interpreter because those checks need the active module context.
The displaced raw record assembly helpers and callback process interface are
deleted; higher-order calls use the selected dynamic-apply boundary.

## Selected native execution and offline artifacts

The owning-term process-JIT backend is retired. The selected execution-word
provider executes admitted scalar integer recursion, scalar leaves and
qualified external-caller regions. Canonical interpreter frames and resident
services retain roots, exception behavior, mailbox operations and send
publication. Exact binding and active callable leases qualify invocation;
offline compilation and object inspection alone grant no runtime entry.

Selected stateless BIF routes withdraw one exact resident request before
calling native code. The request preserves its generation, instruction
position, `BifRef`, active module owner, route, destination, failure label,
tail shape, and ordered X, Y, unwritten-X, and activated-literal operands. A
call-local `TermScopeBackend` lends those roots through `BifArgs`; cost and body
receive the same facade and each callback runs once. Synchronous results remain
private settlement recipes until the scheduler publishes them. Trap and yield
recipes reuse the existing interpreter continuations. Guard exceptions branch
without constructing an exception, while non-guard exceptions reenter the
resident unwind authority.

Within the slot's `ProcessTermContext`, cost calculation and the selected BIF
body share one callback-scoped term-read loan. The immutable source opens only
when a compound argument needs it; each access still decodes and qualifies its
word against the current owner. The loan ends as soon as the callback returns,
before settlement, root publication, collection, or handoff. A callback that
has staged an effect is never replayed after settlement refusal.

For a non-tail lexical `CallExt` with the slot's term context, the interpreter
pre-admits the owner, cleanup seat, destination, and argument storage before
invoking the selected BIF once over the original X-register roots. A plain
synchronous terminal with no retained pins or pending retirement can complete
directly from those roots or an immediate word, without publishing a resident
cohort or replaying the call. `ReturnArgument` may name a heap graph: its source
X register remains in the moving root inventory until the destination write.
Dynamic `apply/2,3` instead captures the expanded target prefix in the existing
resident holder before restoring its outer inputs. Its BIF callback and error
frame materializer consume that captured cohort, never the restored module,
function, fun, or argument-list registers.

Other callback outcomes promote the same pre-admitted owner by copying the
then-current X prefix into its reserved argument storage before any scheduler
or collection boundary. Builds, exceptions, traps, yields, pins, and outcomes
that need canonical settlement retain their existing materializer,
continuation, retry, and retirement paths; an invoked callback is never replayed.
Pre-effect refusal keeps the original CallExt position and debit phase for
ordinary dispatch. `CallExtOnly` keeps its existing tail-return and frame
retirement path.

This inline admission uses `BifTable::selected_once_only_resource_bif` and
`selected_nonreplayable_fixed_return_atom` as the retry boundary. Once-only
rows without a fixed result, including counters construction, reads and info,
atomics construction, reads, info, and prior-value updates, `prim_buffer:skip/2`,
`prim_socket:nif_setopt/5`, and `erts_internal:trace_session_destroy/1` stay on
the canonical scheduler path. Destroy retires its session after staging a
rootless boolean result, so the once-terminal owner preserves `true`, `false`,
or its value-free validation exception across destination refusal. Fixed-result
effects (`erlang:set_cookie/1,2`, counters `add/3`, `sub/3`, and `put/3`,
`prim_buffer:unlock/1`, and atomics `add/3`, `put/3`, and
the successful `atomics:compare_exchange/4` branch) prepare the atom and
execution word before the callback. Their successful effect therefore has no
later result-admission refusal.
The native counter reader borrows the immortal canonical result atom for its
final comparison. Only the existing staging backend receives an owning clone.
The fixed-atom classifier describes only the successful result: a failed
`atomics:compare_exchange/4` can return the observed integer. That build recipe
passes unchanged to the canonical once-only settlement, which retains its
rootless plan across destination refusal.
`map_size/1` and `raise/3` retain their dedicated settlement paths. Other
eligible callbacks must remain replay-safe: the original build or error
outcome reaches its first materializer attempt, but a later request-only retry
after destination refusal can invoke that provider again. Extending this path
to an effectful callback needs retained terminal ownership for that outcome.

The holder is part of the running complete-root inventory, including its
argument cohort, return slot, and any staged `ResidentException`. An actual
operation admits both its sole cold live seat and immutable retirement capacity
before destination reservation, generation advancement, or effects. Idle
interpreters retain no backing for this transaction. Take and restore move the
same live allocation across retries; root enumeration still visits the original
holder seats.

Replay consumes the holder at the same instruction position. Normal completion,
abort, transaction failure, and owner cancellation withdraw immutable sources,
unconsumed futures, and yielding seeds into the existing postlease cleanup
receipt. Configuration and atomic-load detach state uses immutable cancellation
projection, with no execution coordinate or resume operation in cleanup. Word
seats and staged resident exceptions remain in their original lexical owner
until publication or consumption. No cleanup allocation occurs after effects.
Retirement attempts each source after guard release, retaining the first
incident while containing later incidents. Both hibernate lifecycles reject an
in-flight holder.

Selected process-dictionary calls are a process-owned target within this same
holder. The interpreter recognizes the exact registered `BifRef` before
ordinary stateless dispatch for `Bif0`, `Bif1`, and `Bif2`, and external or
dynamic direct-MFA calls retain the same row with their exact call shape.
Matching uses resident exact equality. For `get/1`, `put/2`, and `erase/1`, an
exact pending-call projection pins the matched dictionary value under the current term scope;
an absent key supplies a rootless `undefined` plan. The scheduler attempts
qualified tail admission first and retains the prepared target through any
complete-inventory fallback. Enumeration keeps complete-inventory result
construction. The nonmoving result remains qualified while the prepared
mutation commits, with no allocation between mutation and result publication.
The scheduler charges the retained row once, then commits the allocation-free
dictionary update and generic terminal. Only a genuinely absent `put/2` key
reserves growth. Fresh holder requests restore the lexical opcode charge so
same-IP replay bears it once.

The shared stateless X-prefix producer takes vacant argument-vector backing
only when its capacity exactly matches the requested arity. It then runs the
same exact reserve, X-prefix copy, holder admission, root inventory, and
fallible refusal path. This reuses storage without adding roots or owners.

Nested values retained by a selected stateless body stay as private
transaction-local pins in that holder. The resident backend reports private
pin or build-plan storage exhaustion separately from protocol invariants, and
the scheduler installs a prepared return build against arguments followed by
pins under the holder's existing complete-root inventory. Publication remains
one destination transaction; no pin or execution word crosses back into the
BIF crate.

The exact six `counters` rows are once-only stateless calls. After their sole
cost and body invocation, the resident stateless holder may retain either a
portable rootless build plan or a value-free exception decision. That terminal
contributes zero execution roots and survives destination inventory retry; it
never retains a transaction-local pin. The holder also records whether literal
installation already completed, so replay resumes settlement without
reinstalling literals or invoking the callback. The fixed `ok` result for
`add/3`, `sub/3`, and `put/3` is prepared before invocation. The callback
installs its terminal proof before the validated atomic mutation, after which
the scheduler copies the prevalidated word without fallible construction.

The private `dreamvm_user_io:request_stop/2` and `request_reboot/0` receivers
qualify the current registered init owner before accepting real OTP controls.
Reboot uses the same retained action and installed-Return publication path
with the existing negative reboot sentinel and no Heart target, matching
`init:do_stop(reboot, _)` which does not call `stop_heart`. Stop's Status
and retained kernel Heart PID remain in the complete X-root inventory while
the selected decoder prepares one consumable root-free action and fixed EXIT
recipe. Allocation refusal preserves the arguments for same-IP retry. Only an
installed Return publishes that action, under the canonical registered-init
qualification; replay does not decode or publish it again. Application and
Heart completion remain with the existing runtime halt transaction.

Most other selected process BIFs do not enter that stateless holder or replay
path. `Bif0`, direct and tail external calls, and a process sentinel reached
through `nif_start` invoke the selected process table at the lexical
instruction over the existing X prefix and the slot's one
`ProcessTermContext`. The exact fixed-opcode routes for `node/1`,
`process_flag/2`, and `list_to_atom/1` first materialize their named operands
in the same rooted inline holder. That holder carries the exact `Bif` or
`GcBif` site, destination, failure label, argument cohort, and executable
owner into the direct process call. Cost and body run once. The interpreter
then hands the scheduler a purpose-neutral private terminal and an optional
validated effect package; it never re-enters the BIF body at the same
instruction pointer. Direct fixed-atom returns use an owner-local immediate
terminal rather than opening another root inventory.

When a direct ProcessBIF returns an asynchronous trap, the interpreter arms one
private move-only parked continuation before the future becomes visible. It
retains the exact ProcessBIF row, call IP, ordinary continuation or tail shape,
prepared X0 destination, argument extent, and issuing executable-generation
borrow. The X prefix remains in the suspended execution root inventory, so the
holder itself has a typed zero-root contract and cannot cross a thread. Only
`CallExt` and tail `CallExtOnly` or `nif_start` forms may arm it; fixed BIF and
GC-BIF forms cannot produce a selected asynchronous ProcessBIF.

Ready settlement first builds and publishes the result or exception against
that saved call, then consumes the matching Returned, Raised, Failed, or
Unattempted latch exactly once. An ordinary return advances to its saved IP. A
tail return arms the canonical `tail_return_step`; a signal-service retry keeps
both that latch and the exact dispatch owner until the step succeeds. Future
seat refusal and postpublication containment abort the Awaiting holder before
contained retirement of a possibly hostile future. Ready return, raise, recipe
failure, and trap-exit close consume their correlated latch after taking the
future. Fatal exit retires the future before process teardown drops the holder;
other teardown retires both authorities exactly once. No path adapts the
arguments back to `Term` or `[Term]`.

Native nomination consults the installed provider through the original
callable generation and BIF table. Its bounded cold observations cannot grant
execution authority. Retained native continuations resume under the original
active lender and publish exact scalar state before an actual yield or deopt.
The interpreter and native provider share the VM's original BIF registry.

Native entry declines active tracing and profiling obligations. The generated
body polls the original shared epoch; a changed epoch publishes the verified
before-instruction state and returns to bytecode. Yield retains only the
original typed continuation and generation binding, with canonical roots in
the interpreter. Native execution is an optimization, not a semantic boundary.
See the
[JIT scope page](dreamvm-jit-cranelift.md) and `docs/perf/` for current
performance work and measurements; this page does not duplicate experiment
logs.

Generated release tests exercise initial `save_calls`, call-count profiling,
and an attached line debugger with an installed breakpoint against pinned C
BEAM. Each case keeps a retained candidate in typed bytecode and proves zero
static native attempts and completions. Focused tests cover the complete
predicate and mid-flight takeover; the generated cases are representative
semantic proofs rather than an exhaustive authority cross-product.

The pinned breakpoint wrapper retains its local call to
`erts_internal:notify_breakpoint_hit/3`. That exact activated callee enters the
same selected debugger consumer as an external call, with ordinary call-frame
restoration and owner-qualified retained replay. Rootless refusal results admit
their canonical atoms fallibly before writing the return register.

The selected debugger capability follows the VM's exact `+D` boot flag.
Suspended inspection must use the saved execution context, not the allocated
X-bank capacity or a consumed collection hint. OTP's scheduler saves the
callee argument count at call preemption, zero at a receive wait, and an
explicit continuation argument count at a BIF trap. DREAM's internal heap
pressure and instruction-limit yields also need an exact context-save contract
before exposing those registers. Hibernate's visible `M,F,Args` context can be
reconstructed from its original target generation and retained argument roots;
it must not be replaced by the target's argument prefix alone.

The reduction-budget check does not interrupt zero-cost straight-line
instructions after their selected preparation work. They reach the original
next charged operation, call admission or restored Return continuation.
Charged send/custom-op checks and the independent pressure and instruction
limits retain their existing stop behavior.

The suspended-inspection prototype retains a BEAM call's unfinished entry
hooks only after its original trace, frame and target-IP transition commits.
The retained continuation owns the exact admitted generation and argument
count; inspection projects that count rather than attaching the callee's
arity to its caller's instruction. Resume uses the original signal and
terminal handling before consuming the remaining entry hooks, without another
opcode debit. Normal inline entry uses those same hooks. Return records X0
only after restoring the actual caller continuation and frame. Resident
custody moves both original continuations and rootless inspection metadata
with the interpreter.

The original process-BIF call continuation also has a prebody phase. Ready
terminals retain their completed-invocation policy; only a not-yet-invoked
call can park before its provider. A declined provider retains the same call
and original MFA/site fallback through source-preserving loading services,
without another invocation or call trace. Expanded dynamic-apply arguments
stay in the original bank and outer roots until that phase settles. This
phase supplies inspection only while the original external call is still
BeforeBody. The snapshot borrows the scheduler's actual process-BIF table,
validates the original call's owner, IP and generation, and projects that
selected descriptor and its original X arguments. Caller frames remain at
the saved callsite, without an extra BIF frame. Inline, declined, Rustler-ready,
and materialized trap contexts are inspectable through their validated prebody
arguments, while completed returns, post-body tail returns, and Returned trap
stages report X0 as their single live return register.

A stateless callback's prebody budget stop publishes its existing argument
admission into the same resident holder, then retains the original packet's
code and operand coordinates there. The published-packet type excludes an
inline admission structurally, avoiding recursive ownership of its own holder.
The holder retains the original paid opcode receipt through callback and
terminal retry; ready replay does not debit that source again. Slot entry
processes original signals before consuming the packet, and rejects a stale
owner or IP without consuming it. Inspection of an external or resident BIF
borrows that validated holder's admitted argument slice and target MFA
descriptor, covering stateless, init, code, and system BIF targets. Active
native local calls read their published frozen integer bank. Its X extent ends
after the highest live-mask bit; holes below it are canonical nil. An allocated
unfrozen bank does not replace the ordinary register authority. The stack keeps
the actual caller PC and Y slots without an invented BIF frame.

An exhausted external, fun or apply call retains its already paid source
through the original same-IP preparation services. The receipt owns only its
actual executing generation and instruction coordinate, not another target or
argument bank. A potential intercept yields before named tracing and body
hooks, with original dynamic-apply inputs retained for replay. A resolved BEAM
call instead stops after its actual frame, arranged arguments and callee IP
are installed. Its retained entry distinguishes original local hooks, native
entry hooks and routes with no further hook. The observable extent comes from
that admitted generation's actual function metadata; native hook argument
arity remains its original separate input. Actual target transitions,
completed process-call handoffs and validated exception terminals consume the
source receipt. Selected map-update BIFs complete through their original
scheduler-owned map holder. That terminal validates the paid source against
the same request owner and IP before publishing its result, then consumes the
receipt with the actual successor transition. Preparation, refusal and
nonterminal configuration-map work retain it; neither opcode nor body work is
refunded or repeated. Body and GC work keep their existing owners. File intercepts
stop through their actual selected process/stateless call holders. Embedded
file reads qualify original virtual-path ownership before preparing their
host-owned answer recipe. The original compatibility-build cohort retains that
recipe before its prebody stop and process-value construction. A declined file
export therefore reaches the original loaded BEAM admission instead of
stopping merely because other exports in that module have intercepts.
Other module-level intercept guards can still stop an ordinary loaded fallback without an admitted callee extent;
those library entries remain an explicit inspection gap.

A native external escape retains its original unadmitted call action.
Ordinary arrival service waits for one admission attempt, while terminal
controls retain their original priority. A committed BEAM target retains its
entry hooks before requesting service; a callback prebody or failed admission
retains its original packet or source receipt and ends that deferral. Pending
controls therefore run before any remaining callee hook or provider body,
without turning a before-instruction native publication into a fabricated
callee snapshot. Copied arguments and full physical roots remain unchanged.

Validated integer-native before-instruction publication still records its
bounded source policy after restoring the original bank, source, debit and
parents. The scalar-loop control proves actual native invocation, but cannot
establish mixed-function native call admission. Native transport width and
statepoint roots do not define the visible extent. Suspended execution
inspection covers external call prebody, dynamic `apply` dispatch, trapped
and awaiting process BIFs, yielding BIF origins, post-body settlement
(including stateless BIF terminals and process BIF completion), inline
allocation/GC-safe instructions, and mid-block or step-cap preemption with
`gc_live_hint` and backward-scan live register resolution. Frame reconstruction
distinguishes returning callsites to preserve exact callsite line attribution.

An unauthored debugger X context has a precise source-free refusal result.
The oldest original query completes with requester `system_limit`, retaining
the target's roots, execution and suspension. Descriptor, storage and owner
invariants keep their existing fatal handling. This containment does not
supply missing stop semantics or classify them as running.

Frame inspection retains the original catch Y operand beside its existing
handler continuation. Its absolute slot follows from that operand and the
saved Y watermark, including after logical trimming. Code coordinates name
actual immutable instruction storage or an actual runtime continuation under
the original generation owner. Inspection never accepts such an integer as an
input pointer.

`erl_debugger:supported/0` reports that value. Without `+D`, selected
breakpoint and enumeration intercepts fall
through to the preloaded `undef` body before argument validation, matching
OTP's disabled debugger mode. Late
`erts_debug:set_internal_state(debugger_support, true)` dynamically enables
debugger support, while `+Dibpl true|false` configures line breakpoint
instrumentation. Each module generation snapshots its load-time line breakpoint
instrumentation (`line_breakpoint_instrumented`). Arming a breakpoint in a module
loaded without instrumentation returns `{error, {unsupported, Module}}`, and
execution skips `op_debug_line`. `code:get_debug_info/1` materializes through
`ModuleInfoKey::DebugInfo`, returning the cooked `DbgB` list when instrumented,
`[]` when uninstrumented at load time, and `none` when no `DbgB` chunk is present.

The separate nondefault `test-observability` feature also exposes exact
interpreter-side native-boundary attribution. `CallExt` and `CallExtOnly`
derive a definition identity from the loaded module generation and containing
function entry, then hold an exact BEAM-offset and target-MFA scope through the
shared dispatch funnel. A qualified same-site resident BIF terminal replay
keeps that scope for mismatch masking but does not record another callsite hit.
A selected static BIF records dispatch, argument
materialization, reduction-cost evaluation and precharge, post-body extra-cost
drain, and successful X0 result installation. Mismatched nested callsites mask
an outer scope instead of inheriting its attribution.

All scope construction and recording calls are compiled out unless the
feature is enabled. The observer is maintainer-only route evidence, has one
process-wide owner, and is not a production telemetry or performance surface.
The real `subsys_counters` fixture pins the complete interpreter path and
proves that a selector mismatch remains empty.

The recording *calls* are gated; the struct *fields* that carry the handles
are not. `ProcessBifCtx` is filled in by a struct literal in `dreamvm-sched`,
and Cargo gives a dependent crate no way to `cfg` on this crate's features,
so a field whose presence depends on `dreamvm-interp/test-observability`
cannot be initialised correctly from `dreamvm-sched`. The two features look
interchangeable only because `dreamvm-sched/test-observability` forwards down,
and because `dreamvm-interp`'s dev-dependency on `dreamvm` forwards back up in
test builds; neither holds for an ordinary dependent. The jit-cranelift crate's
`test-observability` enables the interpreter's feature without the scheduler's,
and the generated AOT link probe depends on that valid feature composition. Any
field on a type another crate constructs by literal stays unconditional, holds
`Option`, and is left `None` when the observability feature is off.

The same feature exposes a separate caller-thread-local map-update observer.
It classifies interpreter and native assoc and exact attempts by flat, HAMT,
or non-map source, with exactly one terminal and one fixed size bucket per
attempt. Its fixed aggregate records source and update cardinalities, genuine
heap-backed scratch buffers, output-builder buffers, each class's
capacity-derived requested payload bytes, and logical source-entry transfers
into output builders. It retains no term, module, instruction address, process
identity, or VM identity. The daemon takes and resets this snapshot only after
the scheduler drive loop stops.

The feature also exposes the fixed, content-blind aggregate used to attribute
explicit code-service work. The interpreter classifies every normalized
`code:*` submission and each synchronous compatibility fallback without
retaining module, application, function, process, term, bytecode, or address
identity. Scheduler-owned workers complete the operation rows. All observer
handles and recording branches are absent from ordinary runtime operation. The
inert carrier types remain available so cross-crate context layouts do not vary
with dependency features. Interpreter tests that select this feature forward
the same cfg through their dev-only VM facade, so a standalone observer test
cannot construct a feature-mismatched scheduler context.

## Dependency boundaries

The interpreter consumes lowered IR, terms, BIF registries, process lifecycle
operations, mailboxes, resources, ETS, ports, code loading, tracing, and
configuration. It must not own those subsystems' identity or storage types.

In particular:

- scheduling and process lifecycle belong to `dreamvm-sched` and
  `dreamvm-process`;
- bytecode parsing and validation belong to `dreamvm-loader` and `dreamvm-ir`;
- module generations and code paths belong to `dreamvm-code-server`;
- term representation and GC belong to `dreamvm-term` and `dreamvm-gc`;
- BIF behavior belongs to the relevant `dreamvm-bif-*` crate;
- exact native-boundary identity and observation belongs to the optional
  lower-layer `dreamvm-native-code` dependency;
- JIT compilation belongs to `dreamvm-jit-cranelift`.

The interpreter may install `dreamvm-resources`' workspace-internal loaded-call
scope because it owns the exact dispatch and generation context. It must not
depend on the Rustler shim or infer native resource ownership from a
process-global or last-created VM.

Same-layer dependencies are allowed only when they remain acyclic and the
interpreter is adapting the owning subsystem to live process state.

## Current limitations

- The residual synchronous nested `apply_fun` path uses the native Rust stack.
  It raises a catchable `system_limit` when the remaining machine stack enters
  a 512 KiB red zone, or, on threads where the remaining stack cannot be
  measured, after 256 nested levels. Direct `BifProcess::apply_fun` consumers,
  non-interpreter test doubles, and serverless callers without scheduler
  context may reach it.
  Resolved bytecode and static native callbacks from interpreter higher-order
  BIFs use the continuation path and are bounded by memory, as on C BEAM. A
  full continuation trampoline is needed to remove the residual native-stack
  bound.
- The main implementation file is large because several control-flow families
  share live process state. Further extraction needs an ownership seam and
  regression coverage; moving match arms into arbitrary files would only hide
  the coupling.
- Standalone `call_function*` helpers are useful for focused tests and tools but
  do not install the full scheduler, code-path, trap, or distribution runtime.
  Application-facing embedding should use `Vm` and `Node`.
- A hard-purge coordinator that disappears after `PurgeKilling` leaves an
  irreversible `PurgeRetiring` generation until admitted leases drain. Entry
  remains closed and ordinary purge prepare does not re-arm it. A distinct
  recovery coordinator for that rare terminal is deferred.

Confirmed BEAM-visible differences belong in the
[backlog](../process/backlog.md) and differential suites. Historical buildout
notes and performance measurements remain available in git history and
`docs/perf/`; they do not belong in this maintainer scope page.

## Verification

The existing private-append allocation oracle measures a complete warmed
Harness lifetime, confirms canonical collection-accounting growth across an
explicit major collection, and retains its real detached binary after VM
destruction. Its whole-lifetime observation includes collector scratch as well
as the source and replacement owners.
After inspecting and dropping that output, allocation owners and requested
bytes must return exactly to the pre-Harness baseline. This replaces the
retired dispatch's whole-call allocation-count bound. Its doubled gross
requested-byte total conservatively covers scope-born reallocation overlap;
it is neither an exact simultaneous peak nor an RSS or shared-backing bound.

Run the crate suite and strict rustdoc:

```console
cargo test -p dreamvm-interp
cargo --config 'build.rustdocflags=["-D","warnings"]' \
  doc --no-deps -p dreamvm-interp
```

Use the real-BEAM matching tests when touching binary execution paths:

```console
cargo nextest run -p dreamvm-interp \
  --test bs_match_fail_restore --test bs_u64_fastpath
```

Exact native-boundary attribution additionally requires:

```console
cargo test -p dreamvm-interp --features test-observability
```

The most useful focused coverage includes:

- `oracle` and `string_differential_oracle` for BEAM-visible results;
- `fun_roundtrip_apply` for the pinned C BEAM differential over duplicate and
  unused FunT declarations, local-fun ETF recovery, and callability;
- `apply_intercept_dispatch`, `call_cross_module_closure`, and
  `parallel_pool_apply` for call precedence and module transitions;
- `bs_match_fail_restore`, `bs_u64_fastpath`, and `ssh_kexinit_decode` for
  binary matching;
- `native_records` and `native_records_cross_module` for OTP 29 records;
- `nested_receive_saveptr`, `ref_reply_match`, and
  `kill_uncatchable_in_receive` for mailbox and signal behavior;
- `raise_reraise`, `try_after_reraise_class`, and stacktrace suites for
  exception fidelity;
- `top_level_tail_ho_bif` and `ets_foldl_tail_call_resume` for higher-order BIF
  continuations.

Cross-crate scheduler and CLI suites are required for changes to parking,
autoload, purge, tracing, or runtime intercepts. Finish with `just gate`; use
`just preflight` at integration checkpoints.

The raw memory and allocator tuple intercepts and their owning-value helper
packet are absent. Canonical selected BIF producers report allocator capability
without synthetic carrier ratios. The existing diagnostic `system_info(info)`
text reader labels untracked allocator totals and allocated-area fields
`unavailable`, while retaining observed table counts. It does not substitute
estimates for the complete Erlang allocator memory query.

The system-information provider keeps pure host and ABI identity preparation
beside the warmed topology source. The unused generic owning-term dispatcher,
its default-context renderer, and its renderer-only tests are deleted.
Selected process observations still require their complete actual-owner joins;
deleting the unreachable renderer does not supply missing valid query forms.

File intercepts dispatch through the current selected process or stateless
provider. Their inverse owning-term delegate, list and filename projections,
and owning exception-frame injectors are deleted. Selected fun dispatch reads
canonical fun metadata and admits its logical identity through CodeServer;
the owning closure normalization and admission bridge are deleted. Unicode
encoding redirects use the VM atom table directly and preserve the existing
selected system-limit terminal on atom admission refusal.

Selected `ets:whereis/1` validates an atom name against the VM's resident
registry and freezes its table identity before result construction. It uses
the existing ETS metadata-result holder and root transaction, returning the
magic table identity for a live name or `undefined` for an absent name.

Selected ETS source detachment retains the existing bounded process cohort
session in its request holder. Heir data, match patterns, insertion keys, and
insertion objects use the complete running root inventory for each advance,
including resident map semantic roots and refresh after collection. Allocation
refusal preserves the transaction for retry; immutable publication consumes the
ready session before advancing the original ETS stage.

Direct port data and exit-reason sources use bounded process cohort detachment.
The interpreter retains the exact lexical request and purpose recipe between
steps, including every detach root in the complete running inventory. Resuming
continues that request before opcode dispatch. The scheduler consumes the
immutable source before preparing a port effect or arming its terminal credit;
capacity refusal retains the unpublished transaction for retry.

A completed BEAM process return retains its terminal word and bounded cohort
session in the interpreter until immutable publication succeeds. Each resumed
slot observes that completed return before opcode dispatch, preserving its
exact value through collection and capacity retry. Unpublished port sources
and completed results retire under the existing native-destructor containment.

Single-root lexical semantic child fulfillment lends the retained instruction's
exact source and pending nil tail slot from its canonical interpreter holder.
The existing RegionSet projection requalifies the scheduler owner, logical need
and source before assigning that slot last. It performs no heap mutation or
movement and therefore enumerates no complete root inventory. Map-update
semantic child fulfillment uses the same projection after validating its
settlement request, activated owner, generation, stage, logical need and
pending nil tail. Its source and destination remain in the canonical holder,
and refusal restores the same admission.

Yielding semantic pairs pass their canonical seed roots and append-only
semantic-root bank to term for one scoped loan. Term resolves descendant needs,
appends roots and commits bindings transactionally, then returns one cumulative
reduction receipt. The interpreter retains the root bank as canonical
inventory, and the scoped loan ends before Pending, Ready, or error can reach
the scheduler. Collection may then rewrite the roots and refresh the retained
workspace. Semantic transactions that can move storage retain their
complete-root inventory.

Direct selected resident-operand ordering keeps one scoped
RegionSet semantic-pair loan across bounded advances and synchronous
descendant-root fulfillment. Before each advance or fulfillment, the
interpreter rebuilds the current root view from the holder. Term requalifies the
lease, exact lexical module capability, root roles, pending need and VM wire
identity. Those views end before the holder reserves or binds another root.
The reader and its private projection cache drop before Service, Ready, error,
collection or scheduler yield. This retains the original cursor and work
receipts while avoiding repeated source opening within that bounded slice.

Selected ETS hashing can finish a resident tuple containing two canonical atoms
through an owner-qualified lexical projection before acquiring graph semantic
work. The term owner supplies the same exact hash stream and work charge; the
interpreter accepts it only when that charge fits the remaining reductions and
existing slice bound. Active lexical holders, pending workspace state, and
instruction barriers retain their original resume precedence. Shape and budget
misses keep the existing bounded hash continuation, and this projection neither
admits roots nor consumes or resets the shared graph-read lease flag.

A successful lexical ordering or hash terminal releases its completed
read allowance only after charging exact work and ending the scoped term loan.
The resident holder and workspace must be fully clear, with no instruction
barrier and positive remaining reductions. Pending work, capacity or child-root
requests, duplicate-root retirement, and errors retain the allowance. After
an exact child-root admission finishes, the scheduler can renew it for the
same instruction only when the ended scoped loan spent positive reductions
and leaves budget remaining. Zero-spend admission keeps its service boundary.
Map membership and map-element selection retain their instruction barriers
and therefore keep their original resume precedence.

A committed exception unwind retires the abandoned instruction's resident
semantic holder and task-owned workspace barrier before the caught execution
frontier runs. Failed unwind preparation retains that authority; deliberate
resident transaction failure retires it with the other private requests.

Rooted ordering comparisons publish their loop-local instruction position and
physical semantic work before either semantic Service or child-root admission
leaves the dispatcher. That work consumes scheduling budget through the
virtual reduction adjustment without increasing public process reductions.
Successful child-root admission therefore resumes the exact
instruction that owns the retained comparison, not an earlier canonical IP.

Selected external stateless mailbox awaits retain their exact argument holder
through both request send and result admission. Generation, instruction,
activated owner, and X0 return shape are revalidated at send prepublication,
which marks the holder for this mailbox purpose. Return prepublication checks
the same holder before publishing X0, consuming its roots, and arming the
existing native trap continuation.
They share process-BIF alias, monitor, timeout, and mailbox settlement; admission
retries retain the same call and protocol identities.

A ready snapshot lends only its selected semantic item roles and ordinary
accumulator as transaction-local pins. Association output retains key and
value; key or value output retains the single selected item. Snapshot generation,
map and accumulator identities, ready entry, direction, cursor and admission
state validate before projection. The existing result partition still commits
the accumulator and snapshot progress together after the heap result commits.

Ordinary GetMapElements drives one original bounded semantic slice inside its
Dispatcher term lender. A resident fitting selection publishes the current
pair through the existing destination partition; later pairs and missing keys
retain the original per-pair IP, opcode debit and failure schedule. A moving
selection stays in its original inventoried holder. Service, semantic child
admission and refusal hand off their already-produced source-free progress with
the original request, so scheduler settlement does not repeat work or debit.
Scheduler settlement consumes successful nonallocation service stages in the
same open slot, within the original private work budget and a finite transition
bound. Allocation refusal and exhausted work budgets preserve their service
boundary. Reaching the transition bound retains the opcode for re-entry in the
same slot. An absent lazy lexical workspace admits inline queries only when no
retained lexical identity exists; existing workspace barriers remain closed.
Other map-query BIFs retain their existing owning settlement.

GetMapElements validates every key and destination when the original batch is admitted. On each instruction re-entry it validates the current key and destination, then validates that prepared destination again immediately before publication. A stale current coordinate returns the existing typed refusal with the holder, cursor, instruction position, and already-published prefix intact. Future coordinates are checked when their pair becomes current. Other map-query BIFs continue to validate their full destination set at settlement.

GetMapElements semantic descendant admission lends its original retained role
and exact nil tail slot only after rechecking the current request owner,
generation, IP, pending need and holder admission. Projection failure restores
the same pending receipt; success marks it fulfilled before the existing bind.

Store snapshot immediate publication rechecks the retained request, map,
checkpoint, position, direction, role and pending admission before preparing
a scalar cons plan. Its nonmoving pins name the same map and accumulator;
capacity fallback retains the plan and publishes its selected checkpoint
through the existing result partition. Semantic and noninline selections
retain their existing root roles and import path.

Yielding map snapshot descendant admission retains the exact map root ID,
snapshot generation, pending semantic need and nil tail. Source role zero
names the map; later roles name the already inventoried snapshot semantic
prefix. Admission validates the source before reserving the tail, and the
lexical loan excludes that tail from source selection. Its synchronous
loan validates these roles and the extracted continuation before lexical
projection, marks fulfillment only on success, and keeps the existing
cancel or bind protocol. Inventory-only cross-snapshot ordinals are absent.

A ready map-update point lends its exact current result, key and value
roles to a nonmoving installer under the retained request and dispatch owner.
Selection, route, hash, category namespace and quiescent semantic state must
match before the callback runs. Only the current result slot may change; a
miss retains the original holder for complete inventory admission.

Map point removal lends its exact holder map and key to the existing nonmoving
point installer. Its receipt uses the key role for both key and unused value
qualification. A miss retains that same receipt under the stopped lease, then
rebinds both roles to the complete key ordinal before moving installation. No
local word cohort survives owner movement or becomes a separate root owner.

Yielding comparison descendants lend their exact original root identities or
previously admitted descendant and the pending nil tail to the existing
nonmoving resolver. Wrapper generation, purpose, root slot generations and
pending need are requalified before projection. Fulfillment assigns only that
tail and retains the existing bind, duplicate retirement and charged retry
protocol. Base-fragment materialization keeps its separate moving transaction.
Comparison advances and their root fulfillment share one scoped RegionSet
source loan for the current bounded scheduler slice. The interpreter rebuilds
the holder root view for each advance and fulfillment, and the loan retains no
root slice across a holder-vector mutation. It ends before the slice returns
Pending, Ready, or error. ExactHash continues through its separate rooted
producer, including its existing root-service outcomes.

Portable-hash descendants use the session's existing nonmoving fill-and-bind
operation under its exact yielding root and algorithm identity. The pending
frame and need qualify the existing source and nil tail; no complete process
inventory is built for this projection. Allocation refusal retains the pending
need and original charged retry, while collection keeps visiting and refreshing
the same session roots.

Selected `maps:find/2` and `maps:take/2` missing-key results share the same
qualified map-query holder and terminal `error` atom. Missing-result settlement
retains the original dispatch owner, instruction position, operand roots, and
unpublished result; ready replay consumes that result once. Atom installation
failure cancels the exact request through the existing fatal path. Only a successful
`maps:take/2` lookup enters the point-delete transaction. This matches pinned
OTP `lib/stdlib/src/maps.erl`'s `take/2` contract and the missing timer-reference
branch in `lib/kernel/src/logger_h_common.erl:cancel_repeated_filesync/1`.

Dynamic apply retains its original module, function, and argument roots
through same-instruction source services, including trace semantic work and
ETS source retirement. Expanded target registers remain intact until source
settlement; the next slot restores the original outer apply frame. A ready
match-spec, ETS or persistent-term result stays in the existing rooted result
slot while redispatch reconstructs the target arguments, then its exact
terminal consumes that result once. Return preparation does not redispatch
an already accepted ETS mutation.

The process-display introspection purpose parses as the existing backtrace
key, so its execution snapshot retains the same Task qualification and root
partition. The scheduler owns diagnostic output and the selected response.

Public `erlang:system_flag(scheduler_wall_time, Boolean)` external calls and
dynamic apply/fun calls enter the preloaded
`erts_internal:system_flag_scheduler_wall_time/1` body. The interpreter
qualifies its current module owner before replacing the argument prefix;
autoload keeps the original call arguments and instruction for retry.
Selected call-trace transactions occupy a fallibly admitted cold slot only
when a call or return actually needs tracing. Admission precedes generation
consumption, return-mark withdrawal, status probes and match-program effects.
Retries retain the same transaction and its existing execution root roles.
Clear and terminal cancellation withdraw accepted callback and route source
owners through the existing postlease retirement receipt before releasing the
slot. The same receipt also retains evaluator scratch, exact source requests,
source caches, detached arguments, expression results and primitive source
owners. Cancellation discards direct word-only source stages and clears the
primitive argument inventory while the original resident scope remains active.
For a suspended detach session, its authoritative root visitor replaces every
root and nested hybrid coordinate with canonical nil before transfer. The
private cancellation wrapper has no resume or projection API; its drop only
retires owned backing data after the lease, and nil carries no heap authority.
Refused slot admission likewise retires the exact route snapshot after the
lease; an ordinary untraced interpreter carries only the empty thin owner.

The existing normal or tail return boundary retains the public call trace,
while `kernel_refc` owns enable references and caller-death cleanup.

The pinned OTP loader accepts a `bif2` import of `system_flag/2`, but executing
its trapping wall-time branch aborts with `bad u bif`. The ordinary external
and dynamic call forms use the preloaded wrapper; a direct guard-opcode
misroute remains a typed framework refusal rather than acquiring a second
wall-time counter authority or inventing a destination continuation.

Selected `code:is_loaded/1` and `code:all_available/0` queries enter the same
serialized code-service owner as loading and filename publication. Invalid
`is_loaded/1` arguments remain in the authored OTP guard path. Loaded filenames
retain their owned graph through query result construction, including improper
advisory lists and local identities.

Selected trace flag traversal retains a current cursor in the existing trace
holder and root inventory. Each service turn debits bounded list-cell work
before projection; completion settles that debit before source detachment can
refund its speculative opcode cost. Concrete publication keys use the same
holder for charged preparation turns and preserve completed scratch on
allocation refusal. Canonical function capture runs only in retained publication preparation,
after source handoff has settled, so its actual extent charge cannot be
refunded as speculative instruction work. Capture remains synchronous under
the canonical module writer, and budget exhaustion preserves captured rows.
The final generation-qualified registry commit admits map storage before
mutation and never yields while holding its write lock.

Selected `ets:delete_object/2` checks write access before validating the authored
tuple and configured key position. The existing complete-root detach transaction
retains one independently owned object. Its exact survivor comparison shares
the version-qualified hash and ordered mutation protocol with select-delete.
Ordered keys use arithmetic routing while the entire object compares exactly;
all equal bag copies are removed. Missing or unequal objects return `true`
without changing the table. Result preparation precedes publication, and stale
versions requery without exposing a partial mutation.

Selected `ets:update_counter/3,4` retains its authored operations and exact
Set or OrderedSet route in the existing ETS call holder. Write access precedes
`/4` default tuple validation, which also applies to an existing key. Missing
row resolution precedes operation validation. Every operation validates before
publication; repeated positions apply in list order with arbitrary integers
and OTP threshold wrapping. An empty operation list still inserts an absent
qualified default with the supplied key.

Counter list decoding and tuple projection retain explicit execution-word
seats in the same complete root inventory. Numeric conversion, recipe copying
and shared BigInt arithmetic use retained precharged limb work; aggregate
construction and sealing use the canonical bounded term builder. The rooted
replacement and numeric answer precede the exact directory/version commit.
A stale version consumes its prepared mutation and restarts from the retained
table. Its completed scheduler action is released before selecting that
restored query, as for Delete and Take. Waiting for an earlier cleanup seat
retains the original action instead; this disposition is distinct from a
consumed stale mutation. A successful commit cannot replay. Original sources,
rejected point receipts and displaced versions retire through the existing ETS cleanup seat after the resident lease.

Selected process trace mutation retains one target-owner acknowledgement for
both the public wrapper's internal trace/3 call and session trace/4. Their
single yielding holder keeps preadmitted return alternatives in the existing
root slab and retains only qualified IDs with the request. A pending target
completion is nonterminal and cannot resubmit an accepted effect. Exception
retirement releases this caller holder through the existing contained cleanup
path.

Trace parsers retain their source-free admission cohort in the same yielding
wrapper as argument roots. A busy code permission parks that wrapper without
replacing its continuation. Owner-bound wake recipes resume the same parser;
terminal and cancellation cleanup transfer the cohort to post-lease retirement.

An unsubmitted trace request transfers into that existing cleanup receipt before
its caller holder retires. The receipt combines caller and displaced cohort
references with the exact source and first owned incident. Its source retains
mutation exclusion until guard-free retirement and final acknowledgement.
Accepted requests remain target-owned through caller cancellation.

Public `code:priv_dir/1` queries resolve atom and list application names from
that VM's canonical CodePath and build the path through the retained selected
compatibility result. Missing or invalid names return `{error, bad_name}`;
other argument classes execute the genuine OTP wrapper's clause error.
Local calls in the activated `code` module use the same query producer.

Selected ETS execution uses one fallibly admitted cold holder. Admission
precedes destination reservation and generation publication. Nested folds move
the same allocation into their parked owner and restore it without allocation;
current and parked holders expose the unchanged complete root roles.
Cancellation projects immutable sources into each operation's existing
retirement token and links crossed tokens without allocation. Execution seat
arrays are discarded in their original owner. Detach and insert transactions
project owned outputs and immutable versions through cancellation-only APIs,
so no execution coordinate or resumable holder enters postlease cleanup.

Selected ETS admission reserves its unique cold retirement slot before
advancing the request generation, admitting sources or publishing table effects.
Allocation refusal retains the original call and yields; request identities do
not wrap. The empty slot stays on the exact ETS holder until a source or
publication receipt moves it into the existing postlease retirement boundary.
Mid-operation cleanup returns that same emptied allocation to a holder only
when its PID, canonical registry identity, generation and resume IP still match.
No new allocation follows a table effect. Completion or terminal close consumes
the token outside the lease when no matching holder remains. The token payload
contains no live execution word; existing argument seats remain the sole
inventoried roots. Ordinary processes that never enter ETS allocate no ETS
retirement backing, including in their preadmitted terminal cleanup cohort.

Selected `ets:update_element/3,4` shares the exact point-update route and
postlease retirement seat with counter updates. Write access precedes default
validation; the default is validated even for an existing row. Missing rows
without a default return false before update syntax validation. Existing or
unpublished default rows retain all arbitrary replacement fields in the
complete root inventory. A proper list is fully validated before a bounded
tuple and true answer build, then one generation-qualified atomic publication.
Repeated positions apply in list order. Stale publication restarts against the
same table owner; successful publication cannot replay on result retry.

Selected `ets:select_count/2` resolves read access before table-dialect match
compilation and retains one frozen hash or ordered cursor across evaluator
yields. Only an exact true body result increments its checked scalar count.
Each completed row enters the existing postlease retirement barrier before
the next row. The exhausted cursor and compiled program remain owned through
count construction and retire through the same terminal cleanup receipt.
No table publication or select-delete mutation participates in counting.

Selected `ets:select_reverse/2` shares the selected table match-specification
compiler, immutable scan, arbitrary body-result import and postlease row
retirement of `select/2`. Ordered tables freeze a backward object cursor;
hash tables retain the normal traversal, as OTP's hash selector ignores its
reverse argument. The operation admits read access before source compilation
and retains the same issued owner, snapshot and result across retries.

The selected `ets:match/2` and `ets:match_object/2` holder keeps one candidate
compiler workspace alongside its matcher. Once the candidate is terminal and
its output roots are independently owned, it recovers the unique object's
index buffers for the next candidate. The next source cursor and all logical
indexes are fresh. A shared program takes the ordinary drop path, and pending,
refused, or cancelled candidates keep their existing owners.

Ordered paginated `select/3`, `select_reverse/3`, `match/3`, and
`match_object/3` share that compiler and evaluator. Pattern forms synthesize
one table-dialect clause through the existing bounded source builder. The
visible tuple continuation carries the canonical table identity, last key,
compiled-program magic reference, and ordinary accumulator fields. Each `/1`
resume rechecks current table access and seeks through a fresh canonical
ordered cursor; no continuation registry or retained table snapshot exists.
Signed continuation scalars and exact end/accumulator graph roles remain
retained across refusal. Buffered cells advance one at a time, and each prior
cursor retires in the existing postlease seat. Result construction preserves
OTP's equality stop and chunk-zero accumulator ordering. Hash pagination uses
the canonical physical head-slot cursor and completes each slot before
splitting surplus results into the visible tuple6. Resume qualifies a fresh
version at that same head slot; no dense object ordinal or saved version is
published. Each cursor outcome, including refusal, debits its reported work.
The initial ordered clause analysis advances one syntax child per charged
step and retains original clause-source roles for its least and most keys.
When possible clauses share one fully bound key, its page carries the
terminal marker, including when that page fills the limit. A partially
bound range retains its original most or least source key as the visible
end condition. Initial traversal
compares this endpoint through bounded tuple/cons navigation, stopping at the
first match variable and using the existing arithmetic-order service for
other leaves. Navigation retains only child ordinals; projected operands use
the holder's inventoried roots. Resumed endpoint checks run after 1000
evaluated rows, with chunk equality taking precedence; scheduler work slices
do not alter that boundary. Chunk-zero traversal uses the reversed endpoint
direction. After a resumed traversal boundary that does not finish the call,
the old cursor withdraws into the admitted postlease receipt. The same
anonymous table identity, exact table owner, and current read access qualify a
fresh version; the retained last key becomes the inventoried seek anchor.
Initial traversal uses the same refresh boundary and changes to internal
continuation behavior only after accepting the retained seek anchor. The
original public MFA, program, endpoint, and accumulated results stay owned.
Multi-clause extrema use OTP's directional improvement and completion rules:
identical original loci permit the next enclosing field, wildcard decisions
finish comparison, and a non-improving tuple-arity difference permits the
next enclosing field. Integer and float leaves with different numeric tags
finish the extrema comparison even when arithmetic ordering is equal.
Scalar leaves use the same arithmetic-order service.
Initial traversal inclusively seeks the opposite original bound before
matching rows. The start role retires through the same postlease receipt
before its inventoried key seat is repurposed for the end condition. Resumed
continuations continue to seek strictly beyond their retained last key.
Replaced extrema and exhausted clause roles retire through the admitted
postlease source receipt before analysis advances.

Selected `ets:select_replace/2` admits write access and rejects bag tables
before compiling its source. Set, ordered-set, and duplicate-bag tables use
the same qualified path; each duplicate-bag scan row replaces one occurrence. The bounded compiler follows OTP's syntactic
key-preservation proof, including the original object and key-element forms.
The same immutable scan and table evaluator retain original and replacement
rows together. Replacement qualifies the exact retained source root before
comparing the current row with its scanned original. Equal duplicate rows
therefore preserve their distinct binary carriers. Changed or deleted rows
advance without replacement.
A version refusal retries only that uncommitted row. The numeric answer is
built before each qualified point commit, and successful commits advance once.
Consumed routes, displaced versions, and final scan/program owners retire
through the existing postlease ETS cleanup seat, including cancellation.

Selected `ets:rename/2` resolves the original table with write access before
validating the new atom name. Its existing information-result build installs
the return value before the registry changes any name. The registry rechecks
current write access, exact table identity, and the original named locator at
commit. The word-free rename stage retains the table receipt through retries
and moves into the existing postlease ETS cleanup seat on success, refusal,
or cancellation. Anonymous references keep their identity; named return values
and table metadata use the newly committed atom.

Selected `ets:setopts/2` resolves write access before parsing options, then
checks owner access after the complete list. Each list cell and fixed tuple
projection uses the existing inventoried cursor and candidate roots. Arbitrary
heir gifts detach through the bounded source session. The information-result
build prepares `true` before the exact metadata commit; displaced and refused
gifts retire through the same postlease ETS cleanup seat. The existing table
creation heir projection also advances one list cell per service turn.

Fixation information observes the canonical table revision in bounded turns.
The detached process/count cohort stays frozen through per-PID result builds,
whose list tail remains in the existing inventoried ETS result root. Stale
observations reserve their successor before withdrawing the original to the
operation's preadmitted postlease receipt. Completion and cancellation retire
the same observation outside resident guards; no parallel fixation authority
or eager whole-process-list term construction is introduced.

A projected synchronous return classifies small integers and nil inside
the original qualified term borrow. These portable scalars use the existing
owner-scoped terminal and destination publication without creating a resident
pin or semantic build. Other projected values keep their original pinned
return, retry, inventory and source-retirement protocol. Fixed atom terminals
for irreversible effects still validate their exact preprepared destination.

A loaned writable phase-one payload permits one source pin only after its
original request, generation, IP, live extent, SizedReady stage and resident
source ordinal match. The existing holder keeps that word inventoried until
normal writer publication or source-preserving payload restoration.

Successful plain stateless replay can release its lexical holder against the
exact current move-only execution module owner. Pointer identity proves that
owner record remains strong through the local drop; every owned special,
terminal and exception field must be absent and the preadmitted cleanup empty.
Words disappear with their original lexical holder. Cancellation, mismatched
records, callbacks, traps, yielding and exceptional replay retain the existing
postlease source retirement. No reference-count observation substitutes for
the borrowed durable lender.

Activated stateless literal arguments first attempt borrowed original-origin
reuse under the exact module and destination term lease. Every selected root,
including duplicate ordered roles, retains the original public-root, backing
and Flat/HAMT lineage qualification. No import source or grouping owner is
constructed when all selected origins already survive in the destination.
Qualification and origin lookup work is charged before output admission;
publication revalidates the same destination owner. Missing origins preserve
the original request for the existing prepared import and inventory fallback.
The result remains the canonical opaque argument publication cohort.

The private external and apply dispatch funnel borrows canonical module and
function atoms from its original activated import or projected target owner.
Selected call preflight uses those same identities without rebuilding atom
strings. Retained trace receipts clone only their canonical atom handles.
Same-IP replay, owner, export, meta, profile and autoload checks are unchanged.

A fresh Move of Small, Atom or Nil qualifies the original activated module
against the run slice's VM and publishes the canonical immediate through its
lexical term lender. Atom lookup retains the exact module image locus. All
fallible destination reservation and IP checks precede the sole register write;
the ordinary instruction performs its original reduction and advance. Nil uses
the original process scope's canonical register-initialization word. An existing
materialization cohort always takes precedence, and images or unqualified
immediates retain the same original transaction and typed refusal behavior.

Move literal materialization lends its request's exact activated selection for
surviving-origin reuse before preparing an import owner. The current request,
module, generation, IP and destination are qualified by the same target
preparation; the original cohort remains the sole same-IP Move authority.
The scheduler's literal lookup and import preparation do not add observable
reductions to this zero-cost opcode. The real loaded `file:format_error/1`
literal-return loop retains ordinary call, return and recursion accounting in
both normal and saved-call modes.


Binary matching stages ordered results through the canonical graph transaction
without constructing a disposable aggregation tuple. The cohort plan seals the
complete output forest, including duplicate and standalone existing-root
outputs. Resolution admits the ordered output scratch before destination writes.
Fitting refusal retains its cardinality and source plan; moving installation
validates reachability from all outputs. The existing heap accounting and root
rewrite commit once. Only the opaque completed cohort fills the generation,
current IP and count-qualified unpublished holder suffix, followed by ordinary
same-IP replay. Single-result builders and consumers retain their existing law.
This selected cohort uses existing source pins; fused imported sources decline
before transit rather than dropping outputs. Match contexts remain immutable.

The selected port request retains its original canonical callee atoms together
with the original X-prefix extent, module lender, IP and destination. Rich
classic birth failures qualify this same request before pinning arguments and
installing the synthetic exception frame. Error publication consumes the call
once; its immutable plan and rollback sources remain in the original task
purpose until postlease retirement.

Canonical classic Port close calls execute the loaded OTP gen_tcp, gen_udp,
inet_tcp and inet_udp close bodies after the ordinary autoload and same-IP
trace gates. Their original argument stays in the executing inventory through
prim_inet close and its canonical self-signal service. OTP-29.0.5 inet:tcp_close
removes one tcp_closed after close; inet:udp_close skips close when its first
zero-time receive finds udp_closed. prim_inet:close_port removes one trapped
EXIT after close. Native Resource close remains the selected provider path.

Public port command, close, connect, control and info run their pinned
erlang.erl wrappers. Their private erts_internal calls retain the original
selected request and use the immutable Port home for table effects; wrapper
receives and sentinel-to-exception translation remain ordinary bytecode.

Classic TCP listen/connect and UDP open enter the canonical port request from
the shared MFA funnel, after genuine wrapper readiness, same-IP call tracing
and route-specific entry preparation. Direct inet_tcp and inet_udp aliases
use the same qualification. The loaded `local_tcp` wrapper enters the same
birth through a typed Unix family after its function-head guards; rejected
heads keep their loaded BEAM exception frames. Canonical Port accept and
receive use the loaded wrappers and current inet_db backend datum, including
wrapper admission before tracing and undefined-module behavior. Their raw
requests use the original Port operation bank; the superseded direct classic
accept admission is deleted. Native Resource accept and receive retain their
typed providers. UDP Port `recv/2,3` shares this wrapper qualification for
`gen_udp`, `inet_udp`, `inet6_udp` and `local_udp`. Direct, external-fun and
dynamic calls preserve substituted backend dispatch, absent-wrapper errors
and the original queued datagram.

Canonical Port UDP sends run the loaded OTP ancillary and caller-tag encoder before
the existing port command purpose. Dynamic apply and external fun calls use
this same funnel. No alternate classic birth registry is published.

The `port_info/1,2` producer qualifies the existing query Home before preparing
its original Info recipe. It retains target and item validation while allowing
a still-flushing Closing Port to reach scheduled metadata. Ordinary commands
and graph operations retain their Live-only Home checks.

Local `erlang:exit/2` and `exit_signal/2` Port targets use the canonical
Port Home only after qualification against the current VM identity domain.
External Port identities retain the selected exit producer: an old incarnation
of the local node returns `true`, while a foreign-node Port raises `badarg`,
as in OTP `bif.c::send_exit_signal_bif`. The same MFA funnel preserves this
classification for dynamic apply and external fun calls.

Canonical TCP send, shutdown and TCP/UDP controlling_process use the loaded
OTP wrappers after the same readiness and tracing gates. The wrappers retain
inet_db backend selection, caller-tagged command publication, receive flush,
and port_connect/unlink ordering on the original Port Home. Canonical
inet:setopts, inet/prim_inet:getopts and inet:getstat use the loaded codecs and
that same Home control callback. Raw driver words reach the pinned enum
decoder unchanged. Native Resource inputs retain their selected providers.

Private `erts_internal:port_control/3` rejects malformed targets and operation
codes with the original raw `badarg` terminal. Valid codes fit an unsigned
32-bit integer, matching OTP's `term_to_Uint` followed by `UINT_MAX` bound.
The loaded `erlang:port_control/3` wrapper owns the public exception frame,
arguments and formatter metadata. It receives the same sentinel from semantic
scheduler control refusals; preparation failures remain distinct.

Canonical Port inet:gethostname/1 follows the same loaded-wrapper readiness and
trace gates as socket queries. Native Resource hostname inputs retain their
selected provider; the original Port Home owns the raw hostname callback.

The selected ETS `give_away/3` request retains the original table and recipient
in its existing operation holder. Its gift enters the inventoried heir-data
role and uses the same complete-root detachment transaction. Ownership commit
retains the original transfer and captured recipient publisher in the admitted
ETS retirement token, so terminal cleanup and ordinary completion share the
same postlease notification source.

Selected ETS neighbor lookup keeps the raw version cursor in the original
operation holder while comparing its inventoried anchor and candidate roots.
After selecting a live key, its detached canonical key and object cursor come
from that same immutable bucket or ordered node. Reserved output storage
advances one object per charged step. The complete key-and-list result uses
the existing prepared import and postlease retirement; it never performs a
fresh lookup after navigation.

Kernel `standard_error:start_link/0` preserves an already registered stderr
process from the explicit BootExecutor IO prelude. The state-free name probe
uses the ordinary VM service; an absent name executes the loaded OTP child
before `user_drv` initializes stderr options. Any admitted ignore request keeps
its original compatibility receipt across destination retries, including
uncompleted result preparation. Registration is probed only before admission.

A restored selected ETS fold retains the original call-entry admission through
its generation-qualified callback holder. Changing the active callback owner
and IP can retire the generic completed-entry cache, but resuming that same
fold does not admit another call event or increment call count again. The
original MFA, caller owner, IP, and tail form remain qualified on re-entry.

Tuple construction resolves Small, Atom and Nil operands under the original
lexical term lender and same activated-module domain before installing the
existing stateless holder. Qualified immediate words occupy the same inventoried
argument slots; the tuple plan and root count remain unchanged. Retained holders
and unresolved or compound literals keep their original preparation and retry
path. Destination publication remains the canonical prepared-build commit.

Exact and equivalent equality resolve qualified operands before any
lexical semantic workspace request. Resident and activated literal operands
use the synchronous borrowed kernel, with no comparison barrier, child-root
admission, suspension, or per-pair reduction charge. Activated literals keep
their module-owned source while their descendants are compared. Numeric
values coerce under equivalent equality, while map keys retain exact mode
through their entire graph. Ordering retains its original rooted protocol.

Arithmetic ordering of two qualified Small operands uses their signed values
under the same clear-holder, clear-workspace and activated-VM checks. Both
original lexical owners qualify before the bounded scalar comparison. Like
OTP inline guards it carries no reduction charge. Floats, big integers and
compound values retain the
canonical semantic pair, including numeric coercion and retained retries.
Resident Small guards return through the owner scope's typed scalar projection;
activated literals keep their original term view.

The equality scalar probe observes the peer's qualified root class.
An Atom or Nil against a different class is a terminal mismatch. Congruent
classes and compound descendants proceed through the synchronous equality
kernel under their original source loans.

Successful canonical stateless light-BIF tail calls, whether immediate or
yielding, pay their original Return debit once at terminal completion. The
original instruction/site metadata distinguishes these calls from non-tail,
inline and synthetic continuations. Retained sentinel control restoration
does not debit the return again; process and synthetic origins without that
canonical metadata retain their separate completion authority.

Synchronous yielding-root exact hash and equality readers preserve local
semantic scratch allocation refusal as `Allocation`; malformed owner or
root projections remain `Projection`. Map iteration borrows these readers
without retaining the lexical semantic-pair workspace between slices.

Rooted semantic exact equality for map iteration may finish from two Small,
Atom or Nil projections after the original heap owner admits both roots.
Other graphs retain that consumer's prepared exact comparison. The scalar answer allocates no graph
workspace and changes neither the root holder nor the continuation's scan-work
charge; it does not enter or replace a retained semantic-pair operation.

When one semantic task exposes both resident children, the interpreter
reserves their adjacent semantic-root placeholders together before either
projection. If pair capacity is unavailable, the pending task downgrades to
its first child and uses the existing single-root path with the original work
receipt. The scheduler resolves a reserved pair in source order through the
original GC authority. If either resolution refuses, both placeholders return
to nil and the pair is canceled together; successful children bind to the
semantic task in one operation. The original charged work and
one-receipt-per-root fairness remain in the scheduler continuation.

Accepted `erl_debugger:breakpoint/3` calls retain the qualified module, line,
and install flag in the original stateless result holder. Once its result and
destination are admitted, a scoped loan reserves capacity in the canonical
line-breakpoint registry before withdrawing that holder. Refusal retains the
same ready terminal at its original IP. The mutation commits once without
allocation; the registry loan ends before independent source retirement.

The hot Label dispatcher routes an exact retained runtime debugger notification
back through the existing callee-marker replay. Its original IP, module owner,
entry label, arity and notify function still qualify before result consumption;
the loaded private fallback cannot advance past an admitted local request.

Instrumented `DebugLine` calls the loaded `erts_internal:breakpoint/4` body.
Before changing arguments or dispatch ownership it admits the continuation and
register storage, then saves the compiler's live X extent in the canonical Y
inventory. The original return frame retains only bank coordinates and its
caller owner, IP and stack watermark. Entry tracing settles through the same
selected call admission before the helper's first opcode. Normal helper return
restores live X before releasing the bank; exception unwinding discards the
abandoned bank without overwriting exception arguments. Ordinary source and
coverage markers do not enter this protocol.

Direct process BIF session queries admit their source storage in the existing
postlease retirement slot before upgrading a weak session or removing a row.
Inline BIF sites borrow their original cold cohort instead. Allocation refusal
precedes owner acquisition, and a body unwind leaves every acquired owner in
that original retirement carrier rather than a stack-local callback backend.

An admitted direct Port-open result may occupy the existing selected Port
source holder while its start callback parks. The same root category visits
and rewrites that result before the original armed continuation publishes it.
The callback carrier retains no resident result word; cancellation retires
the original source holder through its existing terminal path.

Ordinary local bytecode tail-call entry clears physical X slots above the exact
callee argument prefix. Trace preflight and local compatibility/native entry
selection complete first; any retained request keeps its original bank until
that boundary commits. Y frames, catch ceilings and independent holder roots
remain unchanged. Complete collection inventories still visit the physical X
bank, whose dead caller slots now contain nil. This follows OTP's call ABI:
`emu/ops.tab` lowers `call_only` to direct callee dispatch, and
`beam_common.c` saves only the current callee's arity-sized argument prefix on
context switch. It does not reinstate the discarded advisory GC-live model.

Dynamic `apply/2,3` restores its original invocation registers when a selected
map query suspends. The original map holder already owns and inventories its
expanded operands and result; its qualified same-IP replay publishes that
result once. The key and map cannot become the module and function on replay.

Canonical inline `+`, `-`, and `*` callbacks qualify both original operands
through the same-VM lexical loan before discharging a fitting Small result.
The opcode destination and GC-live declaration remain original. Overflow,
non-Small operands and retained operations use the original staged provider.
No graph holder or result-build owner is opened for that scalar terminal.

Local public-provider resolution preserves the canonical Port UDP send wrapper
exclusion used for external calls. The entered loaded function retains its
original frame and IP; Resource arguments still resolve the native provider.

Public TCP listen/connect calls execute the loaded OTP `gen_tcp` wrapper,
which selects the configured backend or consumes its first-option override.
Classic `inet_tcp` selection retains the original native Port birth transaction;
IPv6 and local wrappers retain their canonical `prim_inet` Port operations.
Subsequent `$inet` module-socket handles retain their backend wrapper dispatch,
including local and tail calls. Native Resource sockets retain their existing
selected consumers. The wrapper owns argument validation and backend selection;
this routing adds no socket owner or provider registry.

The scheduler can transfer displaced code-mutation retirement owners through
opaque forward, flight and inverse wrappers over the interpreter's existing
whole-holder custody implementation. Preparation and restore validation
qualify the original publication and lease; these wrappers create no root
inventory or retirement permission. Source inverse storage remains local,
and all resident holders must qualify before the original heap install
receipt is consumed.

Retained interpreter errors use complete opaque custody because scheduler
post-dispatch outcomes can retain any original error variant. Rootless request
coordinates keep their original generation and code owner; nested build plans,
pins and owned continuation holders reuse their canonical transfer seams.
Qualification joins the original publication and lease and grants no execution
permission or alternate root inventory.

The selected native local-call producer runs after ordinary accepted Call or
CallOnly tracing, frame setup, callee installation and local interception.
Nomination remains off until the scheduler supplies its actual bound consumer.
The opaque request retains the original callable dispatch record and a unique
accepted-call nonce. Activated and pending-on-load owners cannot mint it.
Cold misses continue at the installed callee without replaying call effects or
its already-paid instruction debit.

The scoped integer loan borrows the original interpreter and ProcessTermScope.
Its current X bank covers the bounded four-word reconstruction contract.
Its current Y bank has two words; recursive parents still save only Y0.
Fresh entry imports only the argument prefix, while resume imports the exact
sealed site's roots. Unused cells become nil without projecting stale values.
It projects Small, Nil and NonValue scalars, plus qualified inert resident
words for bounded native transport. These words carry no heap ownership and
are requalified by the original heap before publication. Before-instruction
publication joins exact packet source,
initialized roles, frame extent, parent return actions and instruction debit.
All validation and stack admission precede publication. Parent terms normalize
into original Y slots and ordinary call frames before suspension, so the
existing complete RootInventory remains canonical. Only source coordinates,
base extents, resume phase and paid debit stay in the original scalar control
holder, which the whole interpreter transfer preserves intact. Completed
native returns rejoin the ordinary return consumer once.

The fixed counter projection invokes the original selected counters:add/3
consumer under this same heap loan. One generative BIF capability can retain
its qualified allocation and scalar operands while the exact word cohort is
unchanged. Another cohort or BIF clears it. Each call admits the canonical
fixed return and checks the original provider, cost and budget before an update.
The same BIF-owned prepared consumer stages the result before applying the
canonical atomic update; rejection keeps ordinary exception publication.
The capability is not a GC root and retires before the heap loan ends. It
creates no counter kernel or alternative process heap. Focused spike evidence
does not qualify all trace, reload, collection or scheduler fairness cases.
The prepared result must resolve to the canonical registry's `ok` atom; the
loan clones that existing identity without allocating a new atom name.

Synchronous native projections share one invocation-scoped term reader. The
reader borrows the original process and the existing ProcessTermScope owner;
its lazy source opens once while generated computation and canonical rootless
BIF projections continue without heap mutation. Every projected argument still
passes the canonical reader. The higher-ranked callback ends before return or
before-instruction publication, collection, external parking or suspension.
No read view, owner or resource provider is retained across a yield.

The integer loan keeps its direct ProcessTermScope path. Term control also has
a context-backed carrier that accepts the slot's original ProcessBifCtx only
after checking its current process key, resident operations, and activated
module against the same VM identity domain. Scalar term sites and tuple spans
borrow its ProcessTermContext for one operation at a time; no dynamic heap
borrow spans service calls. A cold selected term entry is attempted against
the Dispatcher and ProcessBifCtx that accepted the call, whether the task's
lexical workspace is present or absent. The context keeps that workspace
optional; a term site that requires unavailable lexical state must decline
before effects. Binding and ordinary fallback share the original dispatcher,
while integer entries keep the post-slot direct loan.

In production, the scheduler lends the Environment's existing identity runtime
owner for the same context loan. Entry still validates the current process key
against the resident identity domain. While that owner and the exclusive
dispatcher loan remain borrowed, each operation rechecks current PID equality,
module and resident domains, and process contexts, while reusing the entry key
validation. Context-backed callers without that owner retain per-operation
key and lifecycle validation. This does not cache wire identity or target
liveness.

The loan borrows the VM's existing code epoch atomic. Code publication and the
existing trace-pattern barrier invalidate that epoch; ordinary signals retain
the interpreter's bounded slot and reduction boundaries. It introduces no
replacement purge lifecycle or independent interrupt owner.

ETS clear cancellation retirement exports opaque whole-holder custody using its
existing exhaustive owner, state and counter-source transfers. Nested prepared
build plans retain their original recipe payload; the original retirement
vector remains in source inverse storage. These exports grant neither ETS
execution nor cancellation permission.

New native entries read the existing code epoch before the canonical trace
session rows. Active call routes, meta patterns or call profiling decline the
native entry. A later pattern publication invalidates that observed epoch.
The original interpreter flag refresh also bumps the same epoch after a
TRACE_CALLS transition, before the target's next execution slot. Native
interrupt exits publish their exact unexecuted bytecode state and paid debit;
they do not refresh the epoch and continue under changed tracing policy.

Fresh scheduled entry into the exact published current module retains the
original code-server callable admission before process publication. The
interpreter seeds that move-only lease beside the same activated module owner;
a mismatched owner returns the original lease. Hidden and unpublished direct
entry owners retain their explicit activated route. Native nomination therefore
uses a real callable generation on ordinary published entry, rather than
requiring a synthetic external-call trampoline.

Native nomination first borrows the original executor's readiness probe with
its actual callable lease, matching callee and current BIF table. A negative
observation continues ordinary bytecode before trace scanning or minting a
native operation nonce or control holder. The probe grants neither binding nor
invocation authority; accepted handoffs retain their existing qualifications.

Current direct and runtime-selected MFA resolution through a live code server
retains its original callable admission as the dispatch owner. Export lookup
uses that same generation, including the retained missing-export outcome;
absence remains distinct. Registry-free execution keeps its explicit activated
module route. External calls and generic apply therefore retain the same
callable lifetime and purge accounting as other admitted execution.

The native integer loan recognizes only its scope's exact canonical NonValue
sentinel before term projection. Every other slot uses the original owner term
projection once, retaining malformed, foreign and stale-word refusal without
a preceding duplicate owner validation. The sentinel remains control state,
not a projectable BEAM term.

On-demand distribution duplicate-start classification qualifies the exact
registered supervisor in the original VM identity domain and shared observable
liveness authority. It requires no owner-local resident body. Both synchronous
and queued duplicates build the original PID-bearing already-started result
through the existing selected result holder.

Ordinary BsMatch reserves its original destinations before one lexical source
preparation and fitting publication. Commands advance a private cursor and
produce the same sealed cohort. Short destination lists stay inline in the
original match answer; larger lists reserve their spill storage fallibly.
Source refusal, mismatch and successful
publication retain their original error/debit and destination ordering. A
capacity miss enters the existing stateless moving path, which requalifies the
original request instead of retaining a source loan across collection or yield.

Canonical resident binary-match preparation accepts transient destination
coordinates in a fallible Vec, checks exact capacity before preparing the
retained holder, and converts that Vec into the holder's inline-capable answer
storage. Fitting ordinary BsMatch already uses that inline answer directly; a
capacity fallback reconstructs the transient Vec fallibly before canonical
preparation. The preparation path preserves destination order, aliases,
refusal precedence, and opcode debit. The focused admission test checks those
constructed holder invariants; it does not exercise matching, collection,
allocator refusal, or the runtime capacity-fallback path.

`dreamvm-test-fixtures/sources/binary_match_admission.erl` defines four fixed
real-BEAM rows: arithmetic control, grouped `bin_match:sum_words/1`, UTF-16
matching with a bit tail, and `bin_match:ws_header/1`. Each exported runner
makes 65,536 leaf calls in BEAM, checks every result there, and returns the
call count with its small result-derived digest. The explicit-mode escript and
the owning `binary_match_admission` Harness consumer invoke the selected runner
once after loading the same committed fixtures. The consumer feature is
independent of the production implementation and keeps these fixed rows
available for future baseline comparisons. The script takes its mode and
fixture directory explicitly so OTP and DREAM can use the same inputs. These
rows do not by themselves prove a particular lowered destination count or an
observed capacity-fallback event; inspect the compiled fixture and actual
consumer path before attributing work to either.

Ordinary inline Bif and GcBif sites can invoke their original stateless body
inside the current process term lender after exact request qualification.
Small and nil terminals use the same generation and immediate result sink;
same-IP replay retains the original opcode debit and polling boundary. Literal,
semantic-barrier and special-effect preparation remains on its existing path.
The same lender can select the original argument and pin roles and attempt
canonical ReturnBuild tail settlement. A fitting result publishes into the
original holder and replays under its sole dispatch owner. A miss carries the
exact prepared recipe, publication identity and transient roots in the original
invocation into complete-root kernel fallback. Bounded-cons and rootless-PID
builders retain their existing paths. Other callback outcomes move intact into
original scheduler settlement, including pins and asynchronous admission. The
scheduler does not invoke that fresh completion again; a subsequent canonical
build refusal preserves the existing stateless request retry policy.

Successful ordinary user-module external calls can nominate their committed
callee for the selected scalar consumer. The original callable owner and IP,
normal cross-module ReturnFrame or tail return repair precede nomination.
CallExtLast retains its existing Deallocate and CallExtOnly lowering. Original
interpreter ancestor roots and return effects remain canonical; only the
callee's internal selected frames enter its native parent bank. BIF, autoload,
undef and registry-free resolution preserve their existing paths.

## External generated caller attachment

The ordinary external user-call path and the ready integer scoped driver share
one resolved frame, owner and IP commit. A ready transfer prepares its exact
entry and all fallible storage before effects, then charges the original
unpaid `CallExt` source once. Final refusal preserves that original source for
ordinary dispatch. The existing pending attachment moves into the same real
return frame; the driver parks the caller in its original Task vector and
opens a fresh callee loan. Shared private qualification serves initial
preparation and the final borrowed-request recheck. Only preparation creates
the singular entry request; rechecking reads the existing positive target
cache without allocating another dispatch owner. It creates no alternate
resolution or frame owner.

The selected integer producer admits non-tail `CallExt` in acyclic heads
and admitted recursive members. Recursive selection reuses SCC and frame-depth
analysis while the existing integer lowerer and sealed statepoints prove
initialized terms, handler state, frame shape and the exact successor. The
historical compiler's recursive external-call refusal remains unchanged.
The bounded recursive member bank retains its one-word Y0 parent records;
a warmed external handoff can retain both current Y and a nonempty actual
native parent prefix instead of publishing and recollecting those parents.
Nested native callees own an independent active bank. External calls carry
zero through three arguments; zero arguments publish no canonical X inputs,
so opaque caller terms can remain solely in retained Y and parent roots.
Tail external calls, unsupported source shapes and failed qualification keep
their original publication and bytecode paths. The ready driver uses the
existing ABI; generated link cells, helper execution and a wider bank ABI
remain separate boundaries.

Cold external publication parks original native scalar control and its exact
source/debit. Warmed nonintercept non-tail user-module sites can instead move
the sealed bank into that same attachment, using the activated module's
existing BIF misses and positive current-epoch remote target. The Dispatcher
requalifies those original facts and observation gates before effects. A miss
materializes through the original bank and Task packet at its unchanged source.
The root visitor and count plan include active, pending and frame-attached
banks by their sealed masks and actual active parent prefix. Preadmitted inert canonical Y holes preserve callee physical-Y references
while retained banks alone own caller terms. Missing return-frame storage
remains reserved through ordinary stack growth. Initializing the holes remains
O(depth). Callback effects materialize before creating external depth receipts.
Loaded NIF entries request the same materialization before instruction debit
and provider effects, including local entry paths.
Normal return installs actual X0 in the original bank and resumes its original
control without collecting native parents from canonical frames. Canonical
frame observers fill the original Y holes once and splice return metadata,
repairing interleaved return depths before reading them.

Published cold callers retain scalar control and its exact source/debit.
Ordinary successful user-module dispatch
moves the pending attachment onto its actual normal ReturnFrame, or retires it
for a tail transition. Paid instruction consumption preserves pending control
while consuming its original debit once. Autoload can retain the same pending
source; a changed source/owner or exception materialization retires it.

The normal Return consumer restores its original owner/Y/stack state before
issuing reentry. No pre-call X bank is retained. X0 comes from the actual callee,
X1 is clobbered, and published ancestors remain in the ordinary root inventory.
Frame drop marks the backend control for retirement outside the heap lender.
These
attachments move with the existing complete stopped interpreter owner.

Fresh selected integer entry checks its actual X argument prefix through the
original current lexical lender before consulting the backend readiness probe.
Opaque values may pass through the artifact's sealed transport and root roles;
unsupported operations retain ordinary bytecode. Direct entry and resume use
the dispatcher's current loan. The process retains the X/Y bank, typed parent
Y0 records and original code lease across physical budget yields. Collection
rewrites sealed live roles, while dead current cells are normalized before
freezing. Whole-bank publication likewise qualifies only the sealed live roles
and replaces dead X and inactive Y without reading their former heap words.
Observers and ordinary interpreter boundaries materialize the same
bank before consuming canonical frames; no second frame authority is retained.

## Fitting OwnerLocal sends

A trace-free opcode send or non-tail `erlang:send/3` PID or alias send with its original
admitted holder may complete through
the slot's borrowed OwnerLocal consumer. Completion prevalidates the original
result and continuation before publication, charges the original send cost and
continues the same Dispatcher. A prepublication miss returns the unchanged
request. Containment stops dispatch after completion and cannot replay the send.
The original send/3 options parser validates and charges every option before
this consumer. It copies the original X1 payload, prepares the distinct `ok`
completion before publication, and preserves effective priority and SEND3 cost.
Only the original local OwnerLocal route qualifies; remote noconnect/nosuspend
semantics retain owning settlement. A distinct-peer same-owner alias publishes
through the original AliasMsg transaction and retains receiver signal ordering.
Dead, channel, external and self aliases, tail sends, sequential tokens and trace
routes retain their original owning continuation.

## Fitting synchronous monitor completion

A non-tail local PID monitor or ordinary local demonitor may use the original
slot's relationship callback after its provider has produced the synchronous
invocation. The callback preadmits the relationship before lending the current
heap to the original result installer. A fitting rootless reference or atom
result uses the same destination writer and continuation consumer as owning
settlement, qualified against the Dispatcher's current module owner.

Capacity refusal keeps the original plan or prepared inventory receipt with
that same invocation. It does not invoke the provider again. Result publication
precedes relationship commit; subsequent typed refusal or panic stops dispatch
and selects the original rootless terminal containment. Custom tags, flush,
tail calls and targets outside the local PID envelope retain owning settlement.

## Lexical tokenless receive completion

Ordinary untimed tokenless `remove_message` completes inside its original
Dispatcher loan. The original candidate generation and successor instruction are
checked before publication; canonical removal then clears the candidate and
advances IP without another opcode debit. Traced, timed and refused operations
retain their original request and owning settlement.

## Vacant stateless operation storage

Qualified plain lexical retirement retains the original empty live, cleanup and
argument buffers in ProcessImpl. The exhaustive source classification and exact
module lender remain required; exception, asynchronous, callback-bearing and
resource-bearing owners retain original postlease retirement. Reused arguments
have zero initialized length until canonical preparation snapshots the next
operation. No source word, code owner or root is retained by vacant capacity.

Whole-owner transfer carries only the empty buffers' capacities. Original empty
allocations stay in source-local rollback storage; destination preparation admits
empty equivalents before consuming the heap install receipt. Source rollback
restores the original allocations without allocation. Generic custody rollback
may retain zero capacity; canonical admission replenishes live and cleanup storage
before effects. Source preparation allocates no replacement vacant buffers.
Generic invocation still
uses its original admitted cohort while the lexical-first escape join is pending.

A prepared nonmoving map-point miss remains in the original map-update holder.
Its local root slots join the existing map-update inventory category and its
whole-owner flight moves that same boxed allocation and receipt unchanged.
The receipt's weak publication observation grants no installation authority.
Collection rewrites its inventoried roots; the consumer must freshly qualify
the original publication or recover the original promotion before retry.

Ordinary associative and exact map-update opcodes use the same original
bounded semantic driver and fitting point installation under the dispatcher
heap borrower. A committed point uses the original cursor finish, and only
complete updates publish the final destination and instruction pointer. The
dispatch loop reloads both instruction position and reductions. An escaping
produced action stays in the original holder, including its activated literal
batch; no action is recomputed to reach the scheduler. The original step bound
and reduction budget also escape as produced progress. Nonfitting point roots
stay inventoried with their original receipt. Other map BIF completion modes
retain their original settlement.

The private `map-update-effective-operands-consumer` feature enables the
`map_update_effective_operands` fixed-work bench. Each row enters the committed
`map_ops_test` fixture through the owning `Harness` and runs 8,192 checked
map-update calls in BEAM. The literal-values row inserts sixteen distinct
compound values into a two-entry base and checks the complete 18-entry result;
the runtime-smallint row checks its complete three-entry result. A literal
compound-update row provides the control. The pinned-OTP escript invokes the
same fixture runner, so both consumers share the same fixed inputs and checks.

Selected trace match-spec `and` and `or` evaluate every operand from the
frame's values vector and fold them into one boolean result. They leave the
generic gathered-result vector empty, so their frames do not reserve capacity
that no result consumes; other expression frames retain their exact reservation
and allocation-refusal boundary. The `selected_call_trace_and_or` fixed-work
bench exercises populated real-ETS calls through the owning `Harness`; each
row evaluates 4,096 entries in four scans and checks the full result count.
Run an owning-runtime row and its pinned-OTP control with:

```console
cargo bench -p dreamvm-interp --bench selected_call_trace_and_or \
  --features selected-call-trace-and-or-bench -- and
env -u ERL_AFLAGS -u ERL_FLAGS -u ERLC_EMULATOR mise exec -- escript \
  scripts/perf-rigs/f52_match_spec_and_or.escript and
```

The scoped term-control consumer lends the original ProcessImpl and current
ProcessTermScope through ProcessTermContext. Its typed site selects only the
original instruction's primitive family; operands come from the retained
executing owner. Map admission and fitting settlement, tuple projection and
fitting tuple construction reuse their original consumers. Workspace barriers
refuse before effects. A miss carries the original request and prepared
progress; a completed partial map point repeats only the original retained
opcode cursor. Heap-check misses retain the original live extent. Return
continues through original native terminal and caller custody rather than
popping a second frame. The scheduler consumes these sites only from the
original selected term invocation and its sealed source, poll and debit data.

Register moves and tuple projection borrow the dispatch loop's existing module
handle. A literal that suspends retains its own shared handle at the original
request boundary. Register validation, prepared destinations and literal replay
keep their existing contracts; register-only work creates no module owner.

The scoped term plan binds once to the retained admitted callable using the
original CompilerExecutionBinding. Each helper ordinal and debit/poll argument
must match the immutable sealed site, actual cost model and current original
holder source. This lexical binding carries no terms or independent reduction
state. It is not a publication permit: the original paid-phase, pending Task
seating and canonical Return continuation still govern activation.

Sealed term consumption charges the original opcode before its fresh budget
and epoch poll. The sole native holder records the exact source and paid
phase for interruption or pending escape. Successful completion clears that
phase and must select an original sealed successor. Partial map completion
retains the exact paid phase and its canonical cursor for the next bounded
step until the opcode completes or transfers to ordinary dispatch. Return retains its paid phase for the original return consumer;
compound results never pass through the integer result publisher.

The scoped term invocation borrows the original workspace, scheduler term
lease, VM identity and atom resolver beside the original sealed lender. Its
one-shot output retains only the original pending control or paid return
request until generated exit hands it to Task. Direct source normalization
follows sealed original marker and jump edges, polls before effects, and
deopts at debugger-bearing markers. The invocation counts actual direct,
operation and repeated-point attempts against an invocation-local step cap and
uses the original yield strategy and allocation-pressure observation. No
qualification is retained across an invocation boundary.

Before-instruction deopt retires its exact original unpaid active holder.
Direct metadata can already have advanced the bytecode IP beyond that source;
ordinary dispatch cannot consume a receipt at a source it will not revisit.
A paid source keeps its original debit until ordinary replay, and an unrelated
replacement holder remains untouched. The existing caller attachment retains
its independent return and root authority throughout this retirement.

The scoped term invocation starts its own attempt count at zero and enforces
the same numerical cap within that invocation. For cold, non-return term
handoffs, same-slot Dispatcher carry preserves interpreter-accounted prefix
progress across dispatcher recreation. Direct and returned-caller native
requests start their carried count at zero. Scoped term attempts are not
published into that carried count. The cap is therefore not cumulative across
ordinary and scoped-native execution. Treat that accounting as an
invocation-local bound; cumulative per-slot accounting across both paths
remains unqualified.

Dispatcher-backed resumption uses the slot's existing `ProcessBifCtx` and its
current dispatch owner. Term and lexical operations take short sequential
borrows from that context; the term view and `ResidentOps` lease end before
the invocation returns to dispatcher or scheduler service code. The dispatcher
restores its original module owner before publishing a native outcome, and the
scheduler performs deferred retirement only after those borrows end. This
shares the ordinary slot services without creating another process or heap
owner. A cold selected term entry is attempted before this dispatcher releases
its slot context for either shape of the optional task workspace. If binding or
an operation declines, ordinary dispatch continues with the same owner and
bytecode target; the scheduler does not construct a second dispatcher or
workspace for that attempt.

The scoped term plan can route a sealed non-tail `CallExt` through the same
dispatcher used by ordinary execution. The ordinary ordered preflight and
resolver remain authoritative. A pre-effect refusal retains the paid source
for ordinary replay; exact same-owner completion advances only to its sealed
successor, while a produced transfer or pending result leaves the generated
suffix and returns its original custody to scheduler settlement.

When synchronous `CallExt` completes at its original successor without a
signal handoff, its uncommitted rootless caller moves back into the original
active holder. Exact source, generation, owner and paid debit must still
match, and the attachment must carry no executable retirement hook. A real
external callee retains its committed caller frame and ordinary return path.

The selected runtime source also has a bounded same-function self-tail loop
path. Its plan admits source-resolved `Allocate`, `Deallocate`, `IsInteger`,
`IsGe`, `GcBif2`, and `CallOnly` operations through the same original
dispatcher and successful-instruction postlude. A backward edge is admitted
only for the plan-proven adjacent deallocation and tail call to the same
function entry with matching arity and frame state. Each `CallOnly` still runs
the canonical trace and local-intercept gates; a transfer or pending outcome
leaves the generated suffix with the original paid phase and custody. The
bounded real-fixture law enters `run/2` through `call_run/2`, executes three
append calls in one generated invocation, checks the exact accumulator and
the three `CallExt` source debits, and verifies a native guard failure reaches
`function_clause`. The longer fixed-size loop also checks an actual reduction
yield, sibling progress and original paid-source replay. It does not qualify
collection or receive suspension while Y0 is live, or whole-operation
performance.

The ordered resident tuple read span keeps one qualified immutable source
through the original tagged-tuple guard, a fitting heap check, and the
selected child projection. Each operation retains its original charge,
poll, source and publication order. Heap refusal or interruption ends the
view before original same-source dispatch resumes; no projection occurs
before the intervening check. The destination reserves at the projection
site, and its child backing qualifies before the write. Success reports
the sealed terminal successor, while guard failure keeps the original
branch. Intermediate sites remain individually resumable with a fresh
view. The span does not retain a source across generated helper returns
or extend the map lookup's backing loan into tuple mutation.

A native heap-check miss returns the existing pending helper receipt, keeping
the original source, paid opcode and recorded live registers for ordinary
collection and replay. It is not an intentional before-instruction escape.
Both single operations and fused tuple reads use that same pending receipt;
the generated status must agree with the retained heap-check result.

A native before-effect budget cut may already have charged its original
opcode. That paid receipt survives until the next slot's ordinary dispatcher
consumes the source; only metadata's zero receipt clears before reoffering an
unpaid source. No committed effect is repeated and no opcode is charged again
merely because the native quantum ended.

Fresh native term nomination observes only an exact ready sealed body for
the original callable generation, entry and arity. A cold observation can
submit that original source but cannot enter the optional term product until
readiness exists. The bounded recovery bridge admits public inert words for
the original direct loan; the generated body's scalar loads or operation
guards still decline unsupported values. The existing request, trace
exclusion, epoch and opcode debit still govern entry.

Direct nomination observes the original module's existing unsupported-head
skip bit before callable probing. Compound arguments supply only a tag-derived
boolean to the native consumer, which uses its emitter's instruction admission
check before setting that bit. Optional ready term/effect products retain
their separate route; no heap word or new selector is retained by the probe.

The private `scoped-term-control-jit` component is default-off. Without it,
bounded arity and public inert-word refusal stay before callable lookup and
readiness service work. The owning backend forwards the optional term consumer
only when that component is enabled; its distinct term execution route has no
default-product performance qualification. The recovery spike's bounded word
transport uses the existing direct loan and is a separate prototype.

The original invocation escape retains normal control and an optional exact
framework panic together. Catching a helper panic never replaces, retires
or allocates normal output. Generated terminal exit transfers both once;
the adapter must take this escrow on every exit before its lender ends.
The closed helper stops at its first caught panic. No arbitrary payload
destructor or unwind crosses its C ABI boundary.

Scoped term tail-call escapes normalize original zero-cost source markers
before seating the actual call coordinate. They leave the call unpaid for
ordinary dispatch, which retains trace, intercept and callee admission.
Register swaps reuse the canonical resident register writer. Exact guards share the ordinary semantic producer and settler, including
the mutable Task workspace, instruction barrier, resident roots and original
per-quantum read allowance. Pending compound comparisons retain their original
holder and work debit for ordinary same-slot service.

Process-domain trace controls retain their immutable parsed operation in the
original yielding trace purpose. The same reservation owns Gathering and
Exclusive progress. Terminal cleanup revokes that control before transferring
its strong input into the existing postlease trace-source retirement seat;
no module-state finalizer runs through a resident heap loan. Completed results
use the existing preadmitted return root and never replay a committed visit.

Port `link/2` interception uses the process layer's shared lexical link-options
parser before target projection. It carries only the validated priority choice
beside the original Port identity into the existing Home purpose; malformed
options retain the ordinary selected provider's error precedence. Caller options
remain process-owned and are not added to the Home graph or wire protocol.

Yielding native-record enumeration copies the requested definition ordinal
through the original ProcessTermScope into the current yielding root slab.
Capacity refusal preserves the source and ordinal for retry. Name-based
language field access retains its existing semantics.

## Saved-call events

The original external-call sites and send opcode record their actual MFA in
the process-owned bounded history. Pinned OTP's JIT lowers Send through the
`erlang:send/2` light-BIF call, so that opcode contributes the same MFA before
its accepted send event. The existing selected send holder owns replay; a
replayed holder does not append another MFA. Timeout execution appends only
when the original timeout opcode runs, and matched removal records through
the canonical resident removal commit. Scanning an unmatched message and a
canceled timeout append no corresponding event. History changes add no
reduction charge or alternate trace queue.

Saved external-call history uses the common actual-target dispatch funnel for
static imports, dynamic apply and external funs. The existing admitted named
entry qualifies replay by caller owner, instruction, target MFA, arity and tail
site even when tracing is idle. Trace-holder publication admits the same entry
before expression evaluation or emission; a capacity retry before publication
appends nothing. Static apply and yield instructions retain their loader
provenance; dynamically invoking their export remains an ordinary named call.

Self enable/disable retains the current recording cache through implementation
Service turns. The original light-BIF, send and receive-scan checkpoints yield
before their bodies; a selected BEAM call yields after its original entry and
frame are installed. The old export route therefore omits that first MFA.
Canonical heavy-BIF rows retain the old route until such a checkpoint. Budget,
allocation, explicit yield, wait and actual trap parking release the deferral
for ordinary execution entry. A same-owner, same-IP pre-body checkpoint retains
the original opcode budget and moved native debit; completed frame transfers
keep their original call charge. No paid source, caller attachment or resident
word root is copied into a parallel recording owner.

## Intercepted MFA and tail-call trace boundaries

Selected call-trace preflight runs once before the ordered intercept chain,
native tables, and user-module fallback. Intercepted MFAs participate symmetrically
with loaded BEAM bodies and canonical BIFs in call, return_to, and return_from
tracing: entry events emit before inner body actions (such as send events), and
tail calls push the synthetic return trace sentinel when terminal marks are active.
Synchronous native and intercepted tail returns resume via the canonical return
continuation without re-dispatching their already-completed body.

## Post-BIF and message removal garbage collection schedule

When `is_gc_desired` holds, `remove_message` bumps leave reductions to 5 mirroring
OTP's `ERTS_VBUMP_LEAVE_REDS_INTERNAL(c_p, 5, FCALLS)`. Non-guard BIF returns (both
non-tail external calls and frame-popped tail returns) yield for garbage collection
when `is_gc_desired` holds, while top-level tail calls halt cleanly without yielding.

