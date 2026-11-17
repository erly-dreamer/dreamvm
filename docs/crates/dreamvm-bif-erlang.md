# dreamvm-bif-erlang

`dreamvm-bif-erlang` implements BEAM built-in functions for `erlang` and the
closely related runtime modules that share its term, process, and resource
machinery. The surface includes arithmetic, comparisons, type tests, process
operations, tracing, code loading, binary and Unicode helpers, regular
expressions, terminal support, counters, checksums, and zlib streams.

The crate owns BIF behavior and registration. It does not own bytecode
dispatch, process scheduling, distribution driving, or the higher-level OTP
services that call these BIFs.

The process table qualifies canonical relationship and timer callbacks by exact
function identity and their source-declared constant call cost. This immutable fact
permits the interpreter to reuse an existing current heap loan without
replacing the BIF body. Callback substitution and cost overlays retain ordinary
dispatch, even when their declaration names match.

## Consumer contracts

Clock tuple construction, including `os:timestamp/0`, and the timer arm/access
providers declare no fixed
body debit, matching their pinned OTP bodies. Timer option parsing retains
validation order without inventing a length-based reduction charge. MD5,
CRC32 and Adler declarations also add no fixed surcharge: their existing
continuations report the exact byte quanta owned by the checksum algorithm.
Context initialization/finalization and checksum combination retain their
original validation and result construction. GC and return-build receipts
remain separate from these declarations.
Timer references and PID monitor/timer destinations use their exact identity
projection before broader type fallback. This avoids repeating the same
identity validation while retaining option/time/destination error order,
MagicRef no-timer results and canonical local/foreign routing.


The original VM cookie store distinguishes an unseeded default from an
explicitly empty cookie atom. Live `get_cookie/0,1` and `set_cookie/1,2`
preserve empty values; pre-distribution reads retain `nocookie`. Default and
per-node values flow to outgoing handshakes without empty-string sentinels.
Per-node overrides use the existing generic dynamic Store with original atom
roots. Cookie writes prepare the successor, prepare the BIF result, publish,
then unlock before retiring the previous Store and unused input roles. They
require no persistent-term literal publication capability.

Selected `erts_internal:process_flag/3` admits only the shared OTP
`save_calls` operation. The self path uses the existing current-process
settlement. Other local PIDs receive a typed ordered request, and the BIF
returns its canonical reference before the target posts `{Ref, Result}`.
Invalid remote flag or value inputs remain ordered target requests with a
`badarg` outcome. Nonlocal or non-PID inputs, and local targets absent at
request admission, return the internal `badtype` value. The loaded OTP wrapper
owns public error framing and selective reply receive. The issued signal retains the original flag and value graphs until
target service or retirement, including invalid operations and caller exit.
No generic RPC closure or caller heap word crosses that boundary.

Both equality relations and their inequalities finish synchronously under
the original immutable term loan for every admitted family. They retain no comparison
continuation and charge no traversal reductions. The canonical fixed
one-reduction declaration supplies only ordinary entry accounting: BIF and
GC-BIF bytecode sites strip that entry declaration, while an external or
applied call retains its ordinary call instruction charge. Fallible traversal
stack refusal raises `system_limit`; malformed storage remains a typed
framework failure. Result installation also distinguishes allocation or build-capacity
refusal (`system_limit`) from an invalid backend protocol (`RustPanic`).
OTP 29.0.5 `bif.tab` maps `=:=` to `seq_2` and `=/=` to
`sneq_2`, whose bodies call `eq()` without changing `FCALLS`.

`==` and `/=` use OTP's precise integer/float equivalence for values while
all map keys remain exact, including values inside a map used as a key.
OTP 29.0.5 `seqeq_2` and `sneqeq_2` call `CMP_EQ` and `CMP_NE`; their
`CMP_EQ_ONLY` path selects `erts_cmp(..., 0, 1)`.

`<`, `>`, `=<`, `>=`, `min`, `max`, and `erts_internal:cmp_term` also
complete under that immutable loan, with the same entry-only accounting.
Ordering has no comparison continuation or traversal debit. Maps compare all
exact keys before values; arithmetic comparisons restore numeric equivalence
for values. `min` and `max` return the first argument on arithmetic ties,
including ties inside compound values. Local ordering scratch refusal raises
`system_limit` before a result is published.

`term_to_binary/1` shares its resident encoding authority with its
option-taking form. Bounded semantic slices preserve reduction charging,
same-home progress, and collection while the original source remains rooted.
An immutable whole-graph loan does not provide those scheduling contracts.

List scanning stops Small byte-eligibility projections after the first
non-byte head. Every captured head still enters ordinary value encoding,
including class/domain validation and Resource refusal. Root capture and
release, per-cell logical work, yield bounds and wire events are unchanged.

Selected loader preparation allocates its copied BEAM image, parsed metadata,
and prepared-code registry metadata in the current VM's Code accounting
category. Canonical atom interning retains its nested Atom category. Imported
backing keeps its original origin, and caller result term publication remains
outside these code preparation scopes.

VM registry construction is fallible and owns one mandatory paired clock.
The original virtual test clock is bound to that same owner; it does not seed
from an independent process epoch. No optional active clock or startup
fallback remains in registry composition.

Selected session destruction retires each original pattern, tracer and
process or Port association independently after releasing the registry guard.
An explicit destroy preadmits original registry source storage before staging
its terminal or removing the row. It transfers that same registry to the cold
NativeCall retirement cohort, so graph owners and their first cleanup incident
retire after the resident lease. Final magic-owner
cleanup completes the same source cohort before propagating its first incident
to the existing outer owner containment.

Selected `erts_internal:processes_next/1` admits a Small cursor between zero
and the calling VM's canonical process limit. Zero snapshots the complete
all-home LiveSet; the returned terminal cursor ends traversal without a second
snapshot. Forged valid intermediate cursors address the suffix of existing
stable publication shards, with shard starts scaled into that same range. No
vector rank, continuation registry or copied live-set authority is introduced.
The loaded `erlang:processes_next/1` wrapper owns public per-PID traversal and
error framing. OTP `bif.c::erts_internal_processes_next_1` and
`erl_ptab.c::erts_ptab_processes_next` define Small/range checks; the public
iterator is opaque and guarantees continuously live processes, not identical
physical page boundaries across emulator implementations.

The selected local spawn-request parser retains the original argument and
option roles. It returns bare badarg for invalid MFA inputs and bare badopt
for improper options. Proper invalid options retain the last reply mode and
tag for the scheduler error reply, as in OTP bif.c and erl_process.c.
The selected `system_info/1` producer forwards port parallelism, thread and
kernel polling capabilities and multi-scheduling mode to the canonical
scheduler owner. `system_info(creation)` reads the calling VM's canonical
node creation, initialized to zero and seeded by distribution registration.
`system_info(thread_pool_size)` reads the worker count of the I/O runtime
entered by the serving scheduler, including a host-provided runtime in an
embedded VM. A runtime-free synchronous embed returns `notsup`. No BIF-level
copy of `+A` or the worker count is retained.
It does not synthesize an OTP platform configuration. The distribution
buffer busy limit is read in bytes from the calling VM's current Environment
atomic, including updates through the existing scheduler setter.

Layer: 6 (`crates/xtask/src/main.rs::layer_map`)

Local native-entry absence is observed through the table's existing public
static and process-resolver module indexes. The interpreter can decline an
absent module before resolving its function and activated atom names. Present
modules retain the exact MFA, wrapper and visibility checks; table extensions
are observed directly without an additional cache.

Counter mutations clone one immutable fixed `ok` identity after its first
construction, rather than allocating an atom name for every update. That
identity contains no VM, counter allocation or term ownership. Fixed-result
admission, canonical argument validation and the update remain unchanged.

The prepared counters effect borrows that immutable `ok` identity when asking
the original NativeCall backend to stage its prepared atom. The backend may
consume its existing exact owner instead of cloning a globally shared atom for
each effect. Ordinary counter bodies keep the owned return route; all mutations
still stage their result before updating a cell.

Selected trace-info readback admits session-pin storage before upgrading any
custom handle. Every successful upgrade remains in the original stateless
retirement cohort through the registry snapshot, then retires after its
resident lease. Item-family validation precedes that storage admission; closed
Port observations return undefined before allocating listing pins. Port flags,
tracers and session membership read the same canonical per-session Port rows,
and future-Port readback observes the same default consumed by birth. This
readback does not enable incomplete Port event masks.

Message trace routes and their provider generation are snapshotted under
one registry read lock. A selected send retains its owned route policy
through retry; unrelated call-pattern or module publication does not make
the send fail. Trace-pattern publication and call or receive validation
retain their separate generation contracts.

The VM trace registry can reuse a checked absence of all call-pattern tables.
The negative observation names the original selected pattern publication
generation and retains no route, process flags or match program. Pattern and
module publication advance that generation under the original write lock.
Call consumers qualify the observation against the current generation before
skipping the registry read lock. Any configured table keeps ordinary admission.

Selected call-memory profiling shares allocation-complete call admission with
call count and call time. The current session's call association gates memory
entry. The existing return mark retains its profile class and invocation nonce,
restoring the previous installed cursor on return or caught unwind without
incrementing it again. Paused installed classes retain allocation accounting
for existing frames; disabled or restarted cursors reject stale return marks.

The harness-free `selected_call_profile_admission` consumer drives the same
allocating `work/2` fixture through off, count-only, unassociated time/memory,
associated time, associated memory, and mixed-session rows. The threaded row
places one worker on each of four `SchedulerSet` homes with DREAM's selected `spawn_opt/4`
scheduler option and checks each worker's reported `system_info(scheduler_id)`.
Every call-count session observes all four workers, while each time/memory
session is associated with its own worker. The consumer checks exact call
totals, positive allocated words, session
destruction, and normal worker exit. Command costs include VM/module setup,
session setup/readback/destruction, worker shutdown, and scheduler drain; the
rows do not isolate allocator activity or claim application throughput.

On-demand distribution request queues join an already-admitted native child
to the CLI transport owner. Loaded OTP wrappers and supervisors own option and
live application environment validation. Start retains the original resident
effect generation and shared producer lifecycle; no public supervisor reply
is fabricated by the queue. Final VM teardown closes startup admission and
settles unstarted requests before joining producers. The same CLI owner
settles each withdrawn acquisition inline before it can enter final teardown.
The stop queue closes after final transport teardown, settling existing
replies and rejecting late admission. Unaccepted stop allocation refusal is
distinct from final closure; the original child retains its driver and retries
without publishing an effect until the same queue admits it or final teardown
closes it. Ordinary supervisor stop leaves it open for the next distribution
incarnation.

Canonical lexical providers and destination-owned native results are the
ordinary runtime authority. The inverse owning-term providers and their
selector are absent. Unrelated regular-expression FFI and observability
features retain their existing boundaries.

The selected module visibility providers live in `visibility`: `module_loaded/1`
and `check_old_code/1` validate atom arguments, while `loaded/0` returns the
published current and logically visible old module names. A borrowed exact
interpreter callback reads the canonical code server and supplies identities; the existing native call
builder constructs the result on the caller heap. Snapshot allocation failure
is `system_limit`, and neither query changes code-server state.

The selected `erlang:'++'/2` and named `erlang:append/2` providers share the
same body, retaining the actual invoked MFA for exception framing. They retain
their lexical input roots and
copy bounded cons chunks into the destination heap. Empty-right validation
returns the exact retained left root. A singleton proper left list uses a
synchronous original-argument terminal when the right side is nil; multi-cell,
improper, or declined probes use the existing continuation. Empty-left append
returns the exact right root, and other appends preserve the right tail.
Ordinary `call_ext` uses the canonical resident BIF request and settlement path.
The old owning-list helpers and direct interpreter append shortcut are absent.

The native recovery bridge identifies this exact selected provider by BIF
reference and callback identity. Its scoped argument-return probe shares the
ordinary append body's bounded proper-list test and cost. It yields an
argument ordinal under the original process heap loan, without retaining
argument roots or constructing a separate BIF result.
The identity test lends both original arguments together, retaining one
qualified left view through its nil and singleton-tail checks. The native
bridge leaves argument qualification to that same reader instead of first
opening a discarded resident view. Return publication still qualifies the
result against the original heap.

The selected `nodes/{0,1,2}` providers parse type lists through retained lexical
roots and read one scalar snapshot from the calling VM's canonical node-entry
directory. `known` includes retained idle and pending names; connected entries
carry their real connection ID and negotiated visibility. Self and idle entries
report `undefined` for a requested connection ID. The producer yields while
parsing and enumerating, and builds bounded chunks directly into its retained
result root. Tuple and flat-map chunks reuse the complete destination term
builder, with no owning-Term callback or second node inventory. OTP
`erts/emulator/beam/dist.c::nodes` owns the selection and option semantics.

The pinned `erlang.beam` and `erts_internal.beam` wrappers own
`check_process_code/{2,3}` option parsing and peer request/reply orchestration.
The selected `request_system_task` provider publishes the code-check request;
the scheduler scans the target's saved execution owners and retires reply roots.
There is no native `erts_internal:check_process_code/3` constant-result provider
shadowing the wrapper. OTP `erts/preloaded/src/erts_internal.erl` defines this
peer protocol; its native self-check `/1` remains a separate boundary.
That selected process-aware provider validates the module atom before staging
the same internal code-check task for its own caller. Publication follows
durable trap admission, so the original execution frames remain available to
the target scanner. The constant-result fallback is absent.

The selected `processes/0` producer reads a fallible identity-only snapshot from
its exact VM's canonical live set and builds the result directly in the caller
heap. The list includes sibling-owned processes and has unspecified order.
The owning-Term callback is absent. OTP `bif.c::processes_0` delegates to the
node-wide process table under the same contract.

The selected `system_info/1` producer admits the static build-capability keys
`build_type`, `emu_type`, `emu_flavor`, `debug_compiled`, `smp_support`,
`lock_checking`, and `lock_counting`. SMP support reports true even with one
online scheduler, matching OTP's compiled-capability query. Lock checking and counting report false because neither
instrumentation capability is compiled into this runtime.
A closed rootless query effect reaches the running interpreter owner, which
prepares and installs the exact atom result in the caller before advancing.
Build assertions are read from the interpreter crate, including custom Cargo
profiles. The replaced owning-Term match arms and direct tests are absent;
the existing canonical emulator CLI probe exercises all these keys through
real BEAM execution. OTP `erl_bif_info.c::system_info_1` defines their meaning.

Version and ABI keys use the same producer and a prepared caller-heap plan:
`otp_release`, `version`, `system_version`, `driver_version`, `nif_version`,
`machine`, `wordsize`, and exact `{wordsize, internal | external}` tuples.
The interpreter's pinned constants remain the single version authority.
Internal size describes the selected execution word; external size describes
the host word. Flattened underscore key aliases are rejected as `badarg`.
The existing embedded version-discovery differential also reads ABI metadata.

The same selected producer also admits `cpu_topology` and exact two-element
`{cpu_topology, used | detected | defined}` queries. Used topology selects the
canonical VM override when defined and otherwise the existing host detection
cache. Defined reads never fabricate a detected override; detected reads ignore
VM overrides. The topology setter validates OTP's external hierarchy grammar,
automatic IDs, unique logical and physical entities, and NUMA consistency
before publishing its prior-used result and replacing the retained owner.
Prior-result preparation and topology validation run outside the topology
owner lock. Publication rechecks its generation, retries preparation after
an intervening setter, and retires displaced owners after unlocking.
Readers normalize that validated owner through the same prepared-plan renderer
used by detection. Resetting to `undefined` restores detection. The existing
emulator CLI probe covers grammar refusal, normalization, read consistency,
prior-used return, and reset with real BEAM execution.

Host identity and representation capabilities use a closed host query and the
same caller plan builder: logical processor counts, OS family and version,
byte order, architecture, compiler, private heaps, and external dynamic trace
capabilities. Configured processors reuse the warmed detection owner, while
available and online processors observe the OS affinity mask. OS version uses
the shared host version authority. The replaced owning-term match arms are
deleted; no VM registry fallback is involved in these host observations.

VM counters and spawn defaults use a closed query under the running owner's
exact context. Process count reads the shared live identity set rather than
only the caller's home. Atom count and limit read its canonical atom table;
scheduler counts read its configured total and online cells. Garbage collection
defaults retain OTP's ordered list, named minimum-size and fullsweep tuples,
and maximum-heap policy map. The complete spawn-default snapshot comes from
the same owner updated by `system_flag/2`. Replaced owning-term arms are absent.

The complex introspection `system_info/1` readers are completed in the selected
composition across Tier A static and direct BIF returns (`max_integer`, `snifs`,
`allocator`, `compile_info`, `ethread_info`, `embedded_3pps`, `scheduling_statistics`,
`port_tasks`, `io_thread`, `thread_progress`, `update_cpu_info`, `ethread_used_tse`,
`emu_args`, `dist_ctrl`, and `{memory_checker, _}`), Tier B host and topology queries
(`decentralized_counter_groups_map`, `reader_groups_map`, `cpu_quota`, `check_io`,
and `{internal_cpu_topology, _}`), and Tier C VM and scheduler state queries
(`heap_sizes`, `schedulers_state`, `all_schedulers_state`, `sequential_tracer`,
`procs`, `loaded`, `dist`). `system_info(procs)` queries resident processes across
all scheduler homes via substrate queries, sorting deterministically by PID and
accounting for the executing caller's active heap words. Invalid keys and unimplemented optional profiles
(`instruction_counts`) fail explicitly with `badarg`. `erlang:system_info(max_integer)`
constructs the maximum bignum term directly into the caller's region set from
statically pre-allocated limbs (`BIG_ARITY_MAX = (1 << 16) - 1`, 65,535 limbs of
`u64::MAX`), avoiding 524 KB of dynamic heap allocation. Multi-argument blame and
error causes across local `erlang` BIFs (`binary_part/2,3`, `element/2`,
`setelement/3`, `insert_element/3`, `delete_element/2`, `make_tuple/2,3`,
`iolist_to_binary/1`, `iolist_to_iovec/1`, `iolist_size/1`, `list_to_binary/1`,
`list_to_bitstring/1`) match OTP EEP-54 diagnostics across direct `Bif`, `GcBif`,
`CallExt`, and `apply` call sites.

The lexical `dreamvm:native_info/{0,1}` producers stage one closed diagnostic
request: enumeration, PID lens, or a typed immutable resource continuation.
Malformed, closed, wrong-type, and foreign-VM continuations fail before effect
publication. Continuations retain scalar snapshot rows and no resident words;
pages use the caller's prepared result plan and preserve the immutable walk.
Enumeration captures one exact-VM live PID inventory and reads each target at
ordered owner ingress. PID lenses use the same scalar request and then read
node metadata through that VM's canonical CodeService. Immutable completed
observations survive caller destination retries without another owner read.
The replaced raw reader is deleted and the existing real-BEAM native spawn
fixture covers its diagnostic join. Runtime verification of that fixture
remains required before this family is accepted.

## Dispatch model

There are three execution shapes:

| Shape | Use | Registration |
| --- | --- | --- |
| Stateless BIF | The result depends only on detached arguments and explicit resource handles | `#[bif]` link-time inventory, resolved through `BifTable` |
| Process BIF | The operation needs the caller pid and call-scoped semantic resident effects | All builds use `ProcessBifRegistration` and lexical resident effects |
| Environment BIF | The operation needs the interpreter-owned `Env` abstraction | Default builds use `ENV_BIF_REGISTRY`; the selected provider does not admit this term-slice pole |

The `#[dreamvm_bif_macro::bif]` macro is the normal authoring surface. It
generates the registry shim and complete inventory descriptor for one
module/function/arity. Each descriptor carries an executable `BifCostModel`:
either a flat `Constant` or a `NativeCallback` for an argument-dependent cost.
`BifTable::new` collects linked registrations, sorts them by stable descriptor
identity, rejects duplicate MFAs, and assigns VM-local `BifRef` indices.
Canonical assignment lets separately linked executables with the same BIF
inventory share AOT artifacts without depending on linker inventory order.
Indices remain an internal dispatch detail and are resolved again for each VM.
`BifTable::abi_fingerprint` is the canonical producer for the final callable
ABI identity. It covers dense indices, MFA and implementation provenance,
capability admission, public BEAM lookup visibility, loader-only NIF lookup
visibility, lookup round trips, trap behavior, and wrapper policy.
Backend adapters may convert its typed digest into their artifact vocabulary,
but do not reproduce the hashing algorithm.

Stateless registrations declare `Public` or `PrivateNif` visibility. Public
rows enter both the ordinary MFA index and the loader's local-NIF index. A
private row keeps its dense dispatch slot but enters only the local-NIF index,
which the IR loader consults while rewriting a matching `nif_start` stub in
the containing module. The loader resolver also retains the existing
process-context sentinel index, which is how local Rustler `Env` and
process-aware NIF stubs reach their live caller capability. External
`call_ext`, dynamic apply, `function_exported/3`, and ordinary stateless
runtime intercepts still consult only the public stateless index. This
reproduces OTP modules that name a helper in `-nifs` without exporting it and
does not create a second runtime dispatch path.

Builtin enumeration also filters stateless rows to `Public`. This keeps a
private helper false for `function_exported/3` and prevents safe external-fun
decoding from treating loader reachability as an exported builtin. The safe
decoder retains its active export-entry fallback: a trusted decode may stage a
private helper's external-fun entry, and a later code-index commit makes that
entry safe-decodable without making the helper callable or exported.

Process BIF bodies cannot recover ProcessState or the resident Store. `ResidentOps`
offers only the semantic operation needed by each BIF and returns owned
snapshots for observation. The capability is exclusive to one call, is neither
`Send` nor `Sync`, exposes no resident or collection borrow, and retains the
current table as its only live implementation during the resident cutover.

`BifTable::lookup` is on the interpreter's hottest path: every `call_ext` to
ordinary Erlang code probes it and misses before the call reaches the callee
module. The MFA index is therefore nested module -> function -> arity over the
registrations' own `&'static str` names, so a probe from the caller's borrowed
name views allocates nothing. A registered BIF hit costs three hashes, a miss
inside a registered module costs two, and the common ordinary-module miss
stops after one. Current release Criterion anchors are approximately 9 ns,
6 ns, and 5 ns respectively; the dated
[frontier audit](../perf/runs/bif-ir-resolution-frontier-2026-08-11.md) owns
the measurements and retain decision. A flat `(String, String, u32)` key
cannot be probed from `&str`, which would restore two heap allocations on
every external call.

Executable composition may add complete `BifRegistration` descriptors through
`BifTable::extend_entries`. Inventory and extension rows expose the same body,
cost model, capability, visibility, scheduling and charge metadata, and
declaration provenance. Admitted inventory entries retain precedence; later
admitted duplicates are skipped in traversal order.
`BifTable::reduction_cost` evaluates the row's model and is the single
stateless cost lookup used before dispatch.
Inventory and extension models are resolved once against the table's embedded
overlay. `BifEntryView` exposes the resolution provenance. `ProcessBifTable`
uses the same overlay for both its process and environment poles and retains a
parallel cold inspection view, leaving the hot slot as model plus body.

The stateless table also derives compact immutable row facts once from each
resolved registration. Call-entry ownership, saved-call dispatch, selected
small-arithmetic providers and the canonical `erlang:++/2` forwarding callback
are read by dense BIF index instead of reclassifying the registration on each
call. The forwarding probe still inspects the current operands and evaluates
the row's argument-dependent reduction callback; row facts do not replace
dynamic cost or callback-panic handling.

The ordinary stateless table contains only canonical
`dreamvm-bif-traits::BifRegistration` rows. Both dispatch and dynamic cost
evaluation borrow the same lexical `BifArgs` cohort, with no `[Term]` overload
or shadow array. Dispatch validates synchronous terminal installation and
isolates a body panic by staging `ExceptionSpec::RustPanic`. Invalid handles,
process sentinels, panicking costs, post-terminal panics, and terminal-contract
violations return `StatelessDispatchFault`. Process-aware Rustler callbacks
use the retained `RustlerCall` purpose rather than stateless worker binding.
Arithmetic and comparisons use lexical providers and destination-owned results;
the owning-term dirty VM companion and integer direct-call table are absent.
The canonical binary addition, subtraction and multiplication bodies project
both small operands through that same lexical loan and use checked arithmetic
within the canonical fixnum bounds. Fitting results use the original immediate
return terminal. Overflow, mixed numbers and all other operands retain the
original left-to-right number projection and arbitrary-precision result build;
an immediate backend refusal retains its existing build fallback. No operand
BigInt or result plan is constructed for an accepted fitting immediate result.
Selected unary `is_port`, `is_function`, `is_bitstring`, and OTP 29
`is_record` inspect only the resident lexical class. The bitstring test
accepts both aligned and partial-byte binary classes; unary `is_record`
accepts native records only, while tuple record checks belong to its
separate arity forms.
The selected `records` accessors implement OTP 29's native record functions:
`get_module/1`, `get_name/1`, `get_field_names/1`, `is_exported/1`, `get/2`,
`create/4`, `update/4`, and `get_definition/2`. `records:get/2` lends the field
value through the same owner and installs it directly as the call result;
`records:create/4` stages a new native record with declared fields and options;
`records:update/4` uses a shallow source-record build, retaining the exact
original definition and unchanged fields while applying its field map; and `records:get_definition/2` resolves loaded module record definitions.
Exact OTP error taxonomy is preserved: non-record inputs in `get_field_names/1`,
`is_exported/1`, and `update/4` raise `{badrecord, Culprit}`; invalid module/name
arguments in `create/4` and `update/4` raise `{badrecord, Name}`; non-map options
raise `{badmap, Options}`; non-atom or unknown field names raise
`{badfield, {{Module, Name}, Field}}`; and invalid records in `get_module/1`,
`get_name/1`, and missing fields in `get/2` raise `badarg`.
Selected `erlang:fun_info_mfa/1` and `fun_info/2` project canonical fun
identity and scalar metadata without constructing an owning closure. Local
names resolve through a borrowed CodeServer observation of the exact digest,
index, and arity in current or callable old code; unloaded or purge-withdrawn
names are `[]`. Captured environments build through the existing resident
yielding root inventory, retaining each child across destination retry. The
local `pid` property reports this VM's init identity, preserving the fun's
stored creator for ETF. The pinned `erlang.beam` wrapper owns `fun_info/1`.
External fun arity observations use OTP's eight-bit fun-header arity, while
the full export arity remains in the canonical identity for other consumers.
Selected `erlang:+/1` returns the original numeric argument, and selected
`erlang:'/2` converts both numbers with OTP's word-at-a-time bignum rounding
before building a finite float. A non-number, conversion overflow, zero
divisor, or non-finite quotient raises `badarith`.

Registered `div`, `rem`, unary negation, negative `abs`, `bor`, `bxor`, and
`bnot` project immediate integers directly and return fitting results through
the existing small terminal. Original class and divisor validation remains
ahead of scalar selection; immediate backend refusal retains the existing
build fallback. Negation and `abs` of the canonical fixnum minimum and the
positive overflowing quotient retain arbitrary-precision promotion. Boxed,
mixed, float, and invalid operands retain their arbitrary-precision or error
paths; shift rules are unchanged.

The selected `dreamvm:build_info/0` leaf reads the immutable executable
provenance registry and builds its nested maps and ordered application and
native lists directly in the destination transaction. A plain executable
still returns `generated => false`, undefined provenance fields, and empty
lists; an assembled executable keeps manifest order in both lists.

The `math` NIF family projects Small integer arguments directly to `f64` while
the caller owns them. On the supported 64-bit host, a Small fits in one native
limb, so this uses the same single-rounding conversion without constructing a
BigInt. Boxed integers and floats retain their existing projection paths, as
do error precedence, result admission, and reductions. `erlang:float/1` also
projects Small arguments directly and keeps float identity returns separate
from integer result builds. Floating division projects both operands
left-to-right before conversion and terminal selection. Mixed arithmetic is
unchanged.

The maintained fixed-work consumer at
`scripts/perf-rigs/small_integer_float_providers.escript` dynamically
applies `math:sqrt/1`, `erlang:float/1`, and `erlang:'/'/2` once per
cycle in `small`, `float`, and `boxed` modes. It checks every result
against independent IEEE-754 bits; the Float and boxed modes retain
the full non-Small fallback paths. This is private measurement
tooling, not a public API or behavior change.

The selected `unicode:characters_to_binary/2` and
`unicode:characters_to_list/2` continuations share a borrowed, at-most-4096-byte
binary window. They reserve output before visiting the window and decode
straight from borrowed bytes, avoiding the staging vector, zero-fill, and copy.
The existing rooted continuation, cursor updates, carry handling, output
publication, and local allocation-to-projection failure mapping remain in
force. The window path adds no retained state or runtime feature switch.

Synchronous inline fast paths (Part C of bounded data operations) handle flat
binaries within the 4,000-byte budget (`UNICODE_SLICE_BYTE_BUDGET = 4000`).
When `unicode:characters_to_binary/2` receives a valid UTF-8 binary up to 4,000 bytes,
it returns argument 0 directly with zero copy and zero allocation. When
`unicode:characters_to_list/2` receives a Latin-1 or valid UTF-8 flat binary within
that budget, it constructs the Erlang cons list directly in the caller's destination
in reverse without allocating intermediate continuation state or char buffers.
Inputs that fail validation or exceed the budget fall through to the streaming
trap path, preserving exact OTP `{error, ...}` and `{incomplete, ...}` tuple semantics.

The private owning-crate bench at
`crates/dreamvm-bif-erlang/benches/unicode_borrowed_window_consumer.rs`
uses the committed `unicode_conv_wrapper:ctb2_loop/4` fixture. One Harness entry performs
1,024 real `unicode:characters_to_binary/2` CallExt conversions in a BEAM loop,
comparing each full binary result with its supplied golden; Rust checks the
completed count and full final result bytes and digest. Its fixed-work rows are
small ASCII, large list-wrapped ASCII, large Latin-1 high bytes, and UTF-8 carry
across binary leaves. The ASCII input is list-wrapped with a following
codepoint to bypass whole-binary identity; Latin-1 high bytes expand on output.
Inputs use ordinary aligned fixture binaries. The bench target is gated by the
private `unicode-borrowed-window-consumer` feature, which does not select
runtime behavior.

The semantic controls in
`crates/dreamvm-bif-erlang/tests/unicode_borrowed_window_semantics.rs` use the
same real wrapper and owning Harness to cover UTF-8 error and incomplete
results at the 4095-byte prefix boundary, continuation across three binary
leaves, wrong-type `badarg`, and 65-codepoint list publication. Unaligned
backing and actual destination-admission refusal remain unqualified.

The selected `math` NIF family projects numeric arguments from execution
words, performs the operation on detached `f64` values, and builds the float
result in the destination transaction. Big integers outside the finite double
range and nonfinite results raise `badarith`; other nonnumeric arguments raise
`badarg`, following OTP's `erl_math.c`. On Unix, selected `erf` and `erfc` call
the same host libm functions as C BEAM through one audited necessary-FFI
module. This closes the observed deep-tail `erfc` ULP gap on the pinned host.

The selected `dreamvm:blocking_pool_info/0` process row reads the same
VM-local blocking-pool accounting as the ordinary row and constructs its
two-field map in the caller's destination transaction.

The seven process-dictionary MFAs retain public stateless registrations for
lowering and builtin-query compatibility, but their bodies are deliberate
misroute terminals. Default registers the legacy `Term` signatures and raises
the catchable `dream_pdict_misroute` invariant if one is reached. Selected
registers lexical `NativeCall`/`BifArgs` signatures and installs its
`RustPanic` invariant terminal on a misroute. Selected `dreamvm-interp`
classifies their exact inventory `BifRef` before ordinary stateless dispatch
and settles fixed opcodes, external calls, and dynamic direct-MFA calls through
the process-owned resident holder. Structured table extensions do not acquire
that private classification. The same canonical row supplies the sole BIF
reduction cost. The dictionary declarations add no fixed body debit:
OTP's `erts/emulator/beam/erl_process_dict.c` owns no such reduction bump.
The resident commit still charges that exact declaration once, independently
of instruction entry and allocation or GC work. `put/2` and `erase/1` use
OTP's heavy-BIF export entry; other dictionary calls retain their original
light-BIF or inline entry behavior. The canonical apply and BIF body reduction
audit qualifies non-yielding BIF bodies across bitwise operations (`band/2`,
`bor/2`, `bxor/2`, `bnot/1`, `bsl/2`, `bsr/2`), type guards (`is_integer/3`),
atomics/counters (`erts_internal:atomics_new/2`, `counters:new/2`), and process
operations (`is_process_alive/1`, `whereis/1`, `group_leader/0,2`, `link/1`,
`unlink/1`, `monitor/2,3`, `demonitor/1,2`). These are ordinary canonical light
BIFs with no extra body `BUMP_REDS` in OTP: their `cost = 1` entry baseline is
normalized to `0` additional body reductions via `owns_call_entry_baseline` and
`external_call_body_cost`, differentially locked against OTP 29.0.5 under
`dream_reduction_model_diff`.

The no-probe dynamic-tracing propagation pair is also lexical in the selected
composition. `erlang:dt_spread_tag/1` accepts `true` or `false` and returns the
canonical `true` token. `erlang:dt_restore_tag/1` accepts only that `true`
token; every other value raises `badarg`. These are scalar terminals with no
owned term roles. The default bodies apply the same validation, matching the
pinned OTP emulator when VM probes are disabled.

Selected `erlang:make_ref/0` mints from the process-owned canonical reference
counter and installs the reference in the caller's destination.

The selected `erts_internal:time_unit/0` and `perf_counter_unit/0`
providers return the nanosecond frequency of DREAM's native clock through
lexical scalar terminals. They replace the owning-term callbacks while
preserving the values used by OTP's `erlang.erl` time conversions.
Selected zero-argument `erlang` and `os` clock getters install exact signed
clock values in the caller's destination. `erlang:system_time` observes the
original paired VM clock, including the same virtual override used by timer
deadlines. `time_offset` borrows its published offset without a host sample;
frozen paired observations use that offset directly. The process-global initial offset is removed.
`os:system_time` continues to sample the host wall clock in production. Unit-converting `/1` getters retain
one native tick sample and the unit root through a bounded yielding
conversion. They admit positive arbitrary-size frequencies, floor signed
results exactly, and install the result before retiring the source.
Selected `erlang:unique_integer/{0,1}` mints from a per-VM counter. The `/1`
form validates the complete proper modifier list in bounded slices before
minting once, then retains that value across destination refusal. The counter
stops before signed machine overflow rather than reusing a value.
Selected `io:printable_range/0` reads the VM's `+pc` setting and installs
`latin1` or `unicode` as a scalar atom in the caller's destination.
The pinned preloaded `erts_internal:dynamic_node_name/{0,1}` BEAM bodies own
the `{erts_internal, dynamic_node_name}` persistent-term key. Their native
overrides and the duplicate per-VM dynamic flag are removed. Host dynamic
startup and teardown publish or erase the same key through the scheduler's
resident term lease and persistent-term table.

Selected `erlang:pre_loaded/0` installs the pinned OTP image's exact list
order, including the reverse preload-table construction order observed by
the loaded `erlang.beam` wrapper.

The selected `math:pi/0` and `tau/0` providers build OTP's literal floating
constants in the destination heap. Their old owning-term callbacks are gone;
the native `math` NIF family now has lexical providers in the selected
composition.
Selected `erts_internal:no_aux_work_threads/0`, `get_dflags/0`, and
`get_creation/0` similarly return the runtime's fixed worker count,
distribution flags, and current node creation through lexical terminals.
The old owning-term callbacks for these queries are removed.
The selected `erts_internal:erase_persistent_terms/0` registration preserves
builtin lookup; the interpreter's process-owned intercept clears the table
before ordinary BIF dispatch. Its off-slot lexical fallback returns `ok`.

The selected `erts_internal:atomics_new/2` allocates the shared atomic array
from lexical size and option arguments and publishes a VM-minted magic
reference through the destination build. Every atomics operation qualifies
that exact reference and borrows its retained array payload, validates
one-based indices and signed or unsigned
64-bit ranges, and use sequentially ordered atomic updates. OTP's preloaded
`atomics.beam` owns `new/2`, `sub/3`, and `sub_get/3`; its NIF stubs reach the
selected get, put, add, add_get, exchange, compare_exchange, and info leaves.
The C allocator accepts extra nonnegative option bits and reads only bit zero,
which the selected entry preserves. The former native bypasses and their
owning-term callbacks are absent from the selected registration inventory.
The selected dispatcher classifies these atomic BIFs as once-only. It also
names `ok` as the prepared fixed atom for put, add, and successful compare
exchange, so a destination retry cannot repeat an atomic mutation.
The dispatcher also classifies `prim_socket:nif_setopt/5` as once-only.
Descriptor-local setters stage their rootless result before mutation; host
setters use the inet crate's admitted continuation to retain the exact
syscall outcome through destination retry. There is no fixed success atom
for this fallible operation.
Text and ETF encoding save only a weak same-VM recovery association. Final
payload retirement removes it; decoding thereafter yields an ordinary
reference that atomics operations reject. No resource-pointer fallback
authorizes an atomics operation. The allocation captures OTP's magic-binary
size at birth and uses it for both `atomics:info/1` and recovered payloads.

The selected `erlang:raise/3` inventory row is a deliberate interpreter
terminal: its lexical validator checks the class and every stacktrace frame
without detaching the reason or trace. The interpreter must return the atom
`badarg` for malformed arguments, or install the existing two-root re-raise
exception product for a valid call. The decision reports the validated frame
count and whether old-style fun or MFA frames need OTP's normalization before
the interpreter stores the provided trace. The interpreter applies the VM's
backtrace-depth cap after validating the entire list. Reaching the registered
body is an invariant fault until that intercept is connected.

The selected process table admits only explicit lexical process rows from
`ProcessBifRegistration`. Legacy process and environment registrations
remain available in default builds, but neither the selected table builder nor
its resolver reads those inventories. A linked crate therefore cannot restore
the old callback ABI by contributing an inventory row. Process MFAs without a
complete lexical producer and consumer boundary stay absent and fail closed.

Selected `erlang:link/1,2` and `unlink/1` project exact PID identities and
validate complete option lists lexically. Their purpose effects retain the
parsed result, including bad-option and badarg outcomes, so the scheduler
publishes the authored process trace event before exposing either a return or
an exception. The displaced raw callbacks and their direct tests are deleted.
Plain relinking removes a previous priority overlay; pending unlinks retain
an exact acknowledgement identity until the ordered owner fold completes.

`link/1,2` additionally recognizes a Port through the selected original Home
call. It retains the caller's authored trace before validating the Port,
including repeated links and failure. The same canonical Live-row link cohort
serves process and Port readback and terminal fanout. A missing local Port
returns a trappable `noproc` exit or a catchable `noproc` error according to
the caller's flag; a foreign-node Port raises `badarg`. Port `link/2` uses the same canonical options parser as PID linking; its
priority reception option belongs to the caller, independently of the Port
relationship cohort.


Selected `erlang:spawn/3` and `spawn_link/3` use the same child-admission
transaction with default options and an ordinary link for `spawn_link`.
The pinned `spawn/1` and `spawn_link/1` bodies lower closures to
`erlang:apply/2`, preserving the authored MFA, initial call, and child error
semantics. Their displaced direct native callbacks are deleted.

Selected `erts_internal:spawn_system_process/3` uses that same transaction
with default spawn options. Its system classification is written into the
private child before publication, so the first scheduler slot observes the
final classification. The raw system-spawn callback is retired.

The local spawn recipe retains the original validated option-list coordinate
for the scheduler's sequential request graph; scalar options alone do not
reconstruct the authored list.

Selected `erlang:spawn_opt/4` validates the module and function atoms, proper
argument list, and OTP's local spawn-option grammar through lexical term
projections. Its pure option parse does not require an already valid MFA;
invalid options retain the `badopt` cause when an MFA argument is also invalid.
No child effect is selected until both validations succeed. The row retains
only canonical atom identities, scalar process options, and the path to any
custom monitor tag. Its `LocalSpawn` effect names
the still-rooted argument list. Scheduler settlement detaches the arguments
under the caller's complete root inventory, prepares the child seat and
link/monitor relationships, replaces the private result with `Pid` or
`{Pid, Ref}`, then publishes the child. The BIF never constructs an owning
`Term` or exposes a PID before that transaction. Pinned OTP authority is
`erts/emulator/beam/bif.c::spawn_opt_4` and
`erts/emulator/beam/erl_process.c::erts_parse_spawn_opts`.
The pinned `erlang.beam` body for `spawn_monitor/3` validates the MFA and
delegates to this row with `[monitor]`; it has no separate native callback.
Its `spawn_opt/2` and `spawn_monitor/1` bodies also delegate through
`erlang:apply/2`, keeping closure invocation and badarity in the child.

Selected `erlang:register/2` and `unregister/1` retain canonical name and
target identities in a rootless scheduler effect. The sole registry write
lock adjudicates the operation and keeps its maps unchanged until the caller
atom terminal, ordered process-event deliveries, complete scalar port frames,
cumulative port queue admission, and owner containment are prevalidated.
The commit tail changes the canonical maps once, publishes the frozen trace
sequence, and advances the caller. Name events use the retained call-trace
carrier with no source roots; its destination builds the name atom directly.
Repeated port sessions share one admitted fanout batch, and the existing
built-in tracer endpoint policy remains unchanged. Allocation refusal selects
`system_limit` without a registry mutation or visible trace prefix. The inverse
raw callbacks and their direct owning-term tests are deleted. OTP authority is
`erts/emulator/beam/register.c::{erts_register_name,erts_unregister_name}`.

Selected `erlang:registered/0` snapshots canonical atoms from the sole
name registry and builds the proper list in the caller's destination heap.
The inverse raw callback and its owning-term list builder are deleted.
Snapshot allocation failure selects `system_limit` before a return becomes
visible; list order remains unspecified.

The selected process `monitor/2` row resolves each local registered name
once and retains both its creation-time PID and the stable `{Name, Node}`
object. Live local targets use the process-owned monitor maps or the exact
sibling monitor signal. A prevalidated `noproc` receipt covers target exit
between preparation and attachment. Dead and stale local PIDs, missing names,
and names bound to ports produce ordered `noproc` DOWN signals with their
original object. Monitoring the caller itself returns a fresh reference
without creating a relationship, as in OTP's local-process done arm.

Remote process monitors reserve the exact VM's distributed-monitor carrier
and, where needed, its connect intent before publication. Connection state
comes from the VM identity directory. Arbitrary atom node names are accepted;
a nonconnectable name resolves with `noconnection`, rather than becoming a
`NodeName` validation error. On an unnamed node, the remote named tuple raises
`badarg`, while `{Name, nonode@nohost}` remains local and an external PID may
resolve with `noconnection`. The lexical reference terminal and every required
origin, target, DOWN, distribution, and connect seat precede visible setup.
The inverse raw `monitor/2` callback and its direct unit tests are deleted.
The selected `monitor/3` producer shares this process target authority and the
lexical spawn-monitor option parser. A proper list accepts `priority`,
`{alias, demonitor | reply_demonitor | explicit_unalias}`, and `{tag, Term}`.
Priority is additive; the final alias mode and final tag win. Only that tag
is detached under the caller's full root inventory into the existing retained
monitor tag map. Alias, priority, and tag storage are admitted before the
reference terminal and relationship publication, so immediate DOWN signals
observe the same options as later target exit. Alias withdrawal and first
reply semantics use the existing canonical alias registry and receiver fold.
Self targets return a reference without a monitor relationship or retained
tag. The replaced raw monitor setup, immediate builders, and direct callback
tests are deleted. The real process-edge fixture covers rich tags, immediate
objects, alias modes, priority ordering, and option refusal.

This cut covers process targets. Port and time-offset monitors are not
implemented by this selected process authority; a time-offset request fails
explicitly rather than returning an untracked reference. OTP authority is
`erts/emulator/beam/bif.c::monitor` and `erts_monitor_opts`.

Selected `suspend_process/1`, `resume_process/1`, and the internal two-argument
suspend wrapper stage dedicated ordered process controls. The caller owns a
checked nested count, while the target owns the mirrored hold. Options are a
proper list containing `unless_suspending`, `asynchronous`, or
`{asynchronous, Tag}`; the last tagged tuple supplies the unrestricted tag.
`resume_process/1` rejects a missing caller count through its lexical BIF
terminal before staging a target request, preserving its frame and argument.
The count includes admitted asynchronous holds before target acknowledgement.
The owner completion barrier precedes synchronous return. Asynchronous dead
targets retain OTP's Boolean result and tagged failure delivery. Target and
origin death retire both relationship roles. Allocation and count overflow
select `system_limit` before publishing a new hold. Replaced callback and
introspection reply-slot plumbing is deleted. Authority is OTP
`erl_process.c::erts_internal_suspend_process_2` and the `erlang.erl` wrappers.
Plain receive coverage does not cover receive-timer suspension: the existing
absolute timer deadline continues while held. The real `waiting_suspend`
fixture covers nested holds, retained mailbox order and heap roots, final
resume, and fatal exit under a hold with one and two production schedulers.

Selected `alias/{0,1}` and `unalias/1` use the existing VM alias registry.
Creation reserves an invisible seat and all priority/reply metadata before
building the caller's reference. Cancellation removes those seats. The last
`reply` or `explicit_unalias` option determines the mode, while `priority`
remains additive, as in OTP `bif.c::alias_1`. The first admitted alias message
consumes a reply alias after destination build succeeds; refused builds leave
it active. Caller-owned withdrawal installs its exact Boolean result before
removing the entry under the same registry lock. Foreign and inactive
references return false; nonreferences raise `badarg`. The inverse owning-term
creation and withdrawal shims and their direct tests are deleted.

Selected `demonitor/{1,2}` validates ordinary reference provenance and accepts
magic and resource references as inactive, matching OTP `bif.c::demonitor`.
Genuinely remote references raise `badarg`; stale references from this node are
valid but inactive. After preparing the boolean terminal, scheduler settlement
reserves same-home, sibling, or distributed teardown for the exact stored PID
or registered-name origin before removing the observer half. Explicit-unalias
aliases survive; demonitor-class aliases retire with their active monitor.
For an inactive reference, `[flush]` enters the pinned preloaded
`erts_internal:flush_monitor_messages/3` body with the original reference and
prepared result in the ordinary register inventory. Its normal zero-time
receive consumes pending arrivals and removes the first matching five-tuple,
including user messages and magic references. The owning-Term callbacks and
raw demonitor helper are removed.

Selected `erlang:monitor_node/{2,3}` validates options, node shape,
distribution liveness, and boolean in OTP's order. The proper option list
accepts repeated `allow_passive_connect`; malformed options carry the `badopt`
cause. A local watch is a no-op. Remote watches remain solely in the caller's
`rare.node_monitors`, with one entry per subscription. Queue and deduplication
capacity are private until the boolean terminal and watch commit; cancellation
releases that admission. The process terminal/effect validator accepts the
synchronous `true` result paired with the selected node-watch effect, including
its preadmitted connection or OTP fallback. A valid watch must reach the
existing settlement rather than become a generic dispatch failure before
publication (`dist.c::monitor_node`). A failed dial enters the selected
node-watch fanout,
which retains its exact destinations through retry and sends no global
node-down notification for a peer that never connected.
The passive option preserves the original arguments and enters the activated
OTP `erlang:dmonitor_node/3` body. Its `net_kernel:passive_cnct/1` request waits
through the existing native connection owner, then OTP reinvokes the BIF after
success or sends the ordinary `nodedown` message after failure. The current
distribution runtime has no `dist_auto_connect=once` or barred-connection
policy; its inbound-only passive wait is outside that existing policy surface.
The displaced owning-Term callbacks and raw monitor-node helper are removed.

`erlang:node/0` reads no `Term` argument slice and returns the exact node atom
through the owner-local immediate atom terminal. `erlang:self/0` validates the
scheduler's exact current process identity against its caller and returns that
canonical PID through the ordinary destination-scoped build transaction.
`erlang:group_leader/0` reads that caller's I/O leader from the same resident
owner and builds its canonical PID through this transaction. Child admission
preserves inherited leader identity, while an unset root field denotes self.
The displaced owning zero-arity group-leader callback is removed. Cost,
body, synchronous terminal, and panic contracts match the selected stateless
table without merging the process capability pole into the stateless registry.
These lexical rows are the only linked implementations of their MFAs; the
former owning-Term callbacks and their raw-only unit test are removed.

The real OTP `erlang:group_leader/2` wrapper uses selected
`erts_internal:group_leader/2` for the current caller or an available peer owner
with no preceding signals. A busy or sibling owner returns `false`; the wrapper
calls the selected `/3` request and waits for its ordinary reference-correlated
reply. The target owner applies the change before replying, including while
user execution is suspended. An absent target in the `/3` path retains the
prepared `badarg` reply. The public wrapper returns `true` only after the
target mutation.

Selected `erlang:whereis/1` observes the VM-local name registry through the
heapless process capability and returns the exact registered PID or port
identity, or `undefined` when the name is absent. A non-atom raises `badarg`.
Its lexical row is the only native provider; the old owning-Term callback is
removed. Register and unregister unit tests inspect the shared registry
directly, while real BEAM differentials exercise the `whereis/1` result.
Selected `erlang:function_exported/3` combines the public builtin inventory
with the current module export projection and never loads an absent module.
Module and function must be atoms, while every small arity follows the pinned
OTP C BIF's effective signed 32-bit integer narrowing and wrapping. A
non-small arity raises `badarg`; an absent, private, deleted, or non-current
export returns `false`. The lexical row is the only provider; the former
owning-Term callback and its raw-only unit tests are removed.

Selected `erlang:list_to_atom/1` validates the resident character list before
using the process capability to publish its name in the VM atom table. The
lexical walk accepts at most OTP's 255 Unicode scalar values and allocates no
owning term. Improper lists and invalid scalars raise `badarg`; a 256th cons,
visitor storage exhaustion, or atom-table admission failure raises
`system_limit`. The provider interns only after validation completes and then
immediately installs the canonical atom terminal. Its process-BIF row is the
only selected provider for this MFA; it is absent from the stateless table.
Selected `erlang:list_to_existing_atom/1` uses the same bounded lexical
validation, then performs a read-only lookup through the process atom-table
capability. OTP maps an overlong name to `badarg` on this existing-only path,
while `list_to_atom/1` raises `system_limit`. An absent name also raises
`badarg` without admitting an atom. The former raw misroute stub is removed.
The existing real BEAM atom differential
covers present, absent, and before/after admission cases.
Selected `erlang:binary_to_atom/2` and
`erlang:binary_to_existing_atom/2` use the process atom-table capability
without a fixed body debit. Their one-argument forms execute the actual
loaded Erlang wrappers, retaining the nested call and return accounting.
They copy at most the 255-character UTF-8 byte bound from a resident binary
and decode `utf8`/`unicode` or `latin1`. An invalid encoding or absent name on
the existing path raises `badarg`. An overlong name raises `system_limit` on
the create path and `badarg` on the existing path, as in OTP's C BIF. The
one-argument rows charge the ordinary call baseline plus two fixed
reductions for the allocation and nested call in OTP's Erlang wrappers. This
admission cost is charged once before validation, including failing
conversions; source retries do not repeat it. The raw misroute stubs are
removed. The real BEAM atom differentials cover creation,
both encodings, and the canonical name shared by their byte representations.

Selected `erlang:is_number/1` classifies one borrowed lexical term without
copying its value. Integer and float classes return `true`; every other class
returns `false`. The value-producing `Bif1` in OTP's `erl_eval` uses this
stateless row, while guard lowering retains the interpreter's separate
`IsNumber` test opcode.

The same canonical C-BIF query qualifies the interpreter's traced native
BIF tail continuation. Native extensions and Erlang-implemented wrappers do
not acquire OTP's BIF-specific return semantics from mere registration.

Selected `erlang:is_builtin/3` borrows canonical atoms and a small integer,
then consults the pinned OTP C-BIF inventory. OTP's `bif.c::is_builtin_3`
accepts negative small arities and returns `false`; a bignum or a non-atom
module/function raises `badarg`. The lexical provider keeps that distinction
without converting the operands to owning terms. The owning-term callback and
its callback-only tests are retired; the selected provider is the only
production route. Existing real BEAM differentials exercise builtin queries
through loaded code.

Selected `erlang:date/0`, `time/0`, `localtime/0`, and `universaltime/0`
sample the host wall clock once per call and build their calendar tuples in
the result destination. The local variants use the host timezone; the UTC
variant uses UTC. The tuple transaction keeps these clock values independent
of an owning-term compatibility conversion. The old `date/0`, `time/0`,
`localtime/0`, and `universaltime/0` callbacks and their direct tests are
retired; the real BEAM calendar differential checks local and UTC tuple
shapes and field ranges.
Selected `erlang:now/0` and `timestamp/0` sample the original paired VM system
clock and build their tuples in the destination. The same clock owns the
strictly increasing `now/0` sequence, independently for each VM, and rejects
counter exhaustion rather than wrapping. `os:timestamp/0` remains an OS wall
observation in production, matching the separate pinned-OTP clock law.
Selected `erlang:universaltime_to_posixtime/1` reads the nested calendar
tuple through lexical child views, validates its fields, and installs only
the resulting seconds in the destination region. Its old owning-term callback
and direct tests are retired. The real BEAM calendar differential covers the
epoch, a known UTC second, and invalid-month `badarg`.
Selected `erlang:posixtime_to_universaltime/1` accepts an integer exactly in
the signed 64-bit range, including bignums that fit, then builds the UTC
calendar in the destination region. It uses the shared civil-date helper for
nonnegative seconds and OTP's signed-division calendar arithmetic for
negative seconds, including its extreme BCE result. Other inputs raise
`badarg`.
Selected `erlang:localtime_to_universaltime/1,2` reads the same lexical
calendar fields and builds the UTC calendar directly in the selected result
destination. On Unix, the selected conversion uses a
narrow host `mktime` and `gmtime_r` wrapper, matching OTP's forced DST hint,
spring-gap normalization, and large-year handling. The wrapper initializes
every C field, checks both return values, and is the crate's necessary-FFI
exception for this host calendar contract.
The raw callbacks and direct tests are retired. The fixed-timezone real BEAM
differential also covers invalid hints, invalid dates, and the 1902 year floor.
Selected `erlang:universaltime_to_localtime/1` uses the same lexical calendar
validation and destination tuple builder. On Unix, a narrow `localtime_r`
wrapper converts the validated UTC instant using the host timezone, including
years beyond chrono's range; a failed host conversion raises `badarg` as in
OTP's `univ_to_local`.
The selected calendar module keeps only source-free clock and civil-date
helpers. Its old tuple constructors, owning-term argument parser, and direct
callback tests belong to the inverse profile; every live calendar BIF has a
lexical provider and builds its result in the destination region.

Selected `erlang:is_tuple/1` classifies one borrowed lexical term without
projecting or copying its fields. Empty and nonempty tuple classes return
`true`; every other class, including OTP native records, returns `false`. The
value-producing `Bif1` in OTP's `qlc_pt:is_bindable/1` uses this stateless row,
while guard lowering retains the interpreter's separate `IsTuple` test opcode.
Selected `erlang:size/1` returns a tuple's arity or the whole-byte count of a
bitstring. It floors partial bytes, following OTP's `BYTE_SIZE` operation;
`byte_size/1` retains its separate ceiling rule. The result is constructed as
an exact destination integer, and other term classes raise `badarg`.

Selected `erlang:xor/2` projects both operands as canonical atoms before
computing strict Boolean XOR. Its four accepted pairs match OTP's
`erl_bif_op.c::xor_2`; every other pair raises `badarg`. The result is installed
through the lexical destination, while the owning-term callback is confined
to the inverse profile.

Selected `erlang:is_reference/1` uses the same borrowed lexical classification.
Ordinary and magic references and DREAM's BEAM-visible resource references
return `true`; other families return `false`. OTP boot module `qlc_pt` reaches
the value-producing stateless row, while the guard opcode retains its own
interpreter path.

Selected `erlang:is_map/1` returns `true` for empty, small, and HAMT maps by
borrowing their lexical map class without projecting any pairs. Every other
class returns `false`. OTP's value-producing BIF and the interpreter's map
guard therefore use the same shallow map classification; both leave the
argument rooted without an owning-term conversion.

Selected `erlang:float/1` returns a float argument through the original
resident value, preserving its exact IEEE-754 bits. Integer arguments use
OTP's native-word limb conversion order and build one finite float in the
destination; an overflowing integer or nonnumber raises `badarg`. The shipped
`eval_bits` value call and `qlc_pt` guard call share the ordinary rooted
stateless `GcBif1` holder and its retry-safe terminal settlement.

Selected `erlang:list_to_tuple/1` walks the lexical resident list once. It
retains each element as a transaction-local pin in list order, then installs
one destination tuple build under the existing stateless root inventory.
Improper and non-list inputs raise `badarg`; a list beyond OTP's 24-bit tuple
arity cap is rejected before construction. Call-local pin or build-plan storage
exhaustion raises `system_limit`, while impossible owner or backend protocol
failures use the isolated Rust-panic terminal. Final destination settlement
retains the scheduler's existing transaction-failure contract. The committed
real-BEAM oracle covers empty, ordered mixed and nested values, and both invalid
input families against OTP 29.0.5.

Selected `erlang:make_tuple/2` accepts only a small nonnegative arity within
OTP's 24-bit tuple limit. It repeats the borrowed initial-value root in one
destination tuple build, so a nested value stays under the caller's term
owner and allocation refusal leaves no partial return.
Selected `erlang:make_tuple/3` validates a proper list of indexed overrides
and applies the last value named for each position. Its two lexical passes
retain at most one value per result field before the destination build, even
when the input repeats a position many times.
Selected `erlang:tuple_to_list/1` pins each tuple field and builds the proper
list tail first in one caller destination. `erlang:list_to_tuple/1` walks only
a proper list and builds the corresponding tuple under the same root owner.
Tuple transformations that read several source fields use one branded tuple
view for the complete field pass. `delete_element/2`, `insert_element/3`,
`append_element/2`, `setelement/3`, and `tuple_to_list/1` therefore reuse one
exact tuple coordinate under the same immutable argument source while keeping
each child lexical until its existing destination transaction.
Selected `erlang:append_element/2` pins each existing tuple field in order,
then appends the second argument under one destination build. A non-tuple or
result beyond OTP's tuple arity limit raises `badarg`; pin or build storage
refusal raises `system_limit` before installation.
Selected `erlang:delete_element/2` checks the tuple and small one-based index,
then pins all surviving fields for one destination tuple build. Deleting the
only field yields `{}`; invalid bounds raise `badarg` before any source field
is retained.
Selected `erlang:setelement/3` keeps the unchanged tuple fields as lexical
pins and inserts the replacement argument at the validated small index in one
destination build. A non-tuple or out-of-range index raises `badarg`.
Selected `erlang:insert_element/3` retains the source fields as lexical pins
and inserts the third argument at a validated one-based position in one
destination build. A result beyond OTP's tuple arity limit raises `badarg`.

The complete selected local `counters` BIF surface uses that lexical boundary
for `new/2`, `get/2`, `add/3`, `sub/3`, `put/3`, and `info/1`. Each returned
tuple carries a canonical VM-minted MagicRef whose private payload retains the
`CountersAllocation`; arguments borrow that payload without cloning its owner.
Mutators validate every argument and install the prebuilt `ok` terminal before
one infallible atomic update. Multi-home `write_concurrency` keeps one separated
cell per home and logical counter beside its original base. The existing
VM-qualified home phase selects each write cell; a prepared capability retains
that scalar selection only within its thread-bound invocation. Reads sum the
cells with signed wrap, and put adjusts the base against that sum, following
OTP's counter implementation. Atomics and single-home objects retain the base
alone. Physical Rust stripes do not determine OTP accounting. The allocation
captures OTP's magic-binary size using the configured normal scheduler count
and pinned cache-line geometry at birth. Both `info/1` and recovered payloads
use that original size, even for the single-home implementation.
Term-building and exception rows retain one
callback-complete, zero-execution-root plan or exception decision across
inventory retry, so cost, allocation construction, snapshots, and validation
run once. The pinned-OTP Elixir differential exercises both backends, all six
operations, signed wrap, and stable `info/1` fields; the error-info differential
exercises invalid calls. The selected mutation-admission probe checks that a
refused result cannot update a cell. Raw callbacks and their specialized JIT
helper are retired. Direct ETF encode and VM-bound decode recover equal identity
and shared state only while the original allocation remains live; expired or
foreign shells remain ordinary references. The selected ETF MFAs are
ordinary lexical stateless BIF entries that return a process-owned
`YieldingBifStart`; they never enter the selected process-BIF registry.
The shared builtin-inventory query also serves VM-side ETF admission. A
public builtin can be decoded with `safe` before its code-index entry exists;
that admission uses the same capability-filtered BIF inventory as ordinary
function introspection and native fun validation.
The selected `erlang:term_to_binary/{1,2}` callbacks are the sole BEAM
encoder route; the old owning-term callbacks are retired.
Fitting binary results drain the same semantic walker, sizing pass and
finalizer under one lexical read, using the actual caller allowance capped at
65,536 raw units. Small output retains OTP's fixed completion debit; larger
output retains its traversal floor and separate local-hash/compression receipt.
A refused allowance, source admission or recovery association leaves the
original yielding encoder responsible for the result. Byte custody moves into
the ordinary native result plan after the read closes. Iovec output retains
its existing continuation and segmented ownership.
List traversal rejoins the original fenced source once per cons to capture both
children and, when needed, byte eligibility. The original string-prefix debit
and trap boundaries remain with the encoder continuation.
Ordinary map encoding follows flat key-array order or reverse physical HAMT
traversal. Disjoint resident and retained HAMT providers merge by their
original routes. A Fragment whose retained storage is a pair array emits
that original array order, without reconstructing a retired HAMT. The
`deterministic` option alone sorts map keys, including
flat maps, and retains the pinned OTP sort work across real yields.
Ordinary encoding and size traversal retain one active map pair and the
original physical cursor per nesting level. Each map cursor is fallibly
admitted before its header is written and remains with that map frame across
traps and yields. Refusal leaves its source and stream unchanged before the
existing allocation-failure terminal. Literal-area Flat and HAMT maps
rejoin their exact public root, including a nonzero area offset, and bind the
cursor to that root and publication before selecting another pair. They do
not collect the complete pair bank required by deterministic sorting.
Ordinary HAMT bytes follow the current runtime's physical key routes and are
not a cross-runtime representation guarantee. Use `deterministic` when the
encoded map representation must be independent of those routes.
Ordinary nonlocal, uncompressed encoding consumes the lower stage's completed
version-prefixed buffer directly. The continuation retains that allocation and
its deferred MagicRef cursor while accounting the same two logical segment
measurements and bounded consumer byte slices. Result allocation and MagicRef
publication still begin only after those slices complete. Local/compressed
output keeps the existing chunk admission and flattening path. Completed
contiguous output admits a shared owner before withdrawing its byte vector.
Result-plan retries borrow that owner rather than copying the payload again;
completed MagicRef effects do not replay. Traversal borrows admit up to 4096
host steps while preserving the original remaining reduction receipt.
Selected `erlang:external_size/{1,2}` uses that rooted encoder stream to
measure the complete uncompressed ETF output without building a result
binary or saving MagicRef state. Its two-argument form validates the same
options as `term_to_binary/2`, including compression levels, but compression
does not change the returned size. The pinned OTP differential covers the
minor-version, local, and bad-option cases.
Selected `erlang:binary_to_term/{1,2}` are the sole BEAM decode routes.
Their inverse owning-term callbacks are retired. Common aligned input and
bounded `safe`/`used` options can complete after the lexical argument read ends,
under the same interpreter slot. Both that settlement and the yielding
destination invoke one measured cursor builder, retaining identical Young
admission, atom effects, physical refusal and logical work receipts.
The continuation for `/2` parses `safe`, `used`,
and capability-gated DREAM limits through its selected lexical continuation.
Arguments are rooted once, and each bounded continuation retains its encode or
decode cursor across scheduler yields, allocation retry, and moving
collection. Completed atom, export, MagicRef, result, and exception effects
publish through the typed yielding destination without replaying the BIF.
Aligned decode input can retain its original immutable byte owner without a
payload copy. Borrowed measurement admits direct cursor construction only when
its logical work and separate byte-traversal bound fit the caller's actual
allowance after base and completion admission. The physical byte bound adds
no semantic fee. Larger work retains the bounded selected continuation. Other input sources reserve their final buffer
once, then append bounded borrowed windows before advancing the cursor. Recoverable source, build, or root
refusals retain the byte prefix and cursor for retry; a missing source remains
`badarg`. Qualified source alignment determines whether copying adds OTP's
whole-input-word fee; aligned sources that need another copying fallback add
none. Successful windows accumulate that fee once across retry. Structural
decode and produced inflation bytes retain the lower codec's receipt across
physical slices. Exact boundary controls cover successful uncompressed
structures, unaligned copies and compressed framing independently of call
entry and GC work. One original scalar receipt carries actual caller units
through alignment copying, inflation, sizing and decode charges. Physical
handoffs cap that allowance without refilling it. Sizing fees remain unsettled
until successful sizing or a logical trap, so a sizing error discards only the
current invocation's fees. The ordinary fallback completion debit occurs at
result installation rather than source setup. LOCAL hash verification follows
the lower decoder's actual logical budget, including pinned OTP's unfinished
final-hash behavior.
The selected decoder derives its term-count envelope from the first term's
byte limit. This admits compact graphs beyond 65,536 terms while keeping
checked allocation and the scalar-byte limit.
The pinned-OTP real-BEAM oracle covers both ordinary and tail calls, every
supported option and normalized error family, both counters backends,
cross-owner live aliases, expired fallback, large interleaved work, and forced
major collection.

Selected `erts_internal:garbage_collect/1` accepts only the OTP `major` and
`minor` atoms and installs the canonical `true` result. A successful return
selects one rootless self-GC effect carrying only that mode. Invalid user input
raises `badarg`; call-local storage exhaustion raises `system_limit`; malformed
resident or backend state raises the isolated `rust_panic` terminal. The
scheduler commits the result before the collection becomes visible and ends
the slot immediately, preserving the caller's frame through the synchronous
collection required by OTP's preloaded `erlang:garbage_collect/{0,2}` wrappers.
The BEAM `/0` wrapper and selected lexical `erts_internal` row are the only
live self-GC path; the former owning-Term `/0` and `/1` callbacks are removed.

Selected `erlang:yield/0` likewise uses a rootless process-owned effect instead
of the stateless BIF table. It publishes `true`, advances the exact ordinary
continuation or arms deferred tail return, charges the call and BIF once, and
then returns through the ordinary yielded-slot scheduler boundary. The caller
is requeued at the tail of its priority class before its following instruction
can run. Dynamic `Apply` and `ApplyLast` targets resolve through the same typed
ProcessBIF row.

`dreamvm_native:get_state/1,2` use lexical process-BIF rows and one move-only
mailbox resume recipe. Both arities validate a PID; `/2` also accepts a
non-negative millisecond timeout or `infinity`, while `/1` uses five seconds.
The scheduler owns monitor, reply alias, timer, system-message publication,
and exact cleanup. A successful `{ok, State}` returns `State`, a target error
remains a value, timeout returns `'$busy'`, and a dead target returns
`undefined`. The recipe retains the matched message until destination
settlement, so retry and moving collection preserve it without an owning
callback or result event. Caller exit drops the recipe and late replies.

Selected `dreamvm:resource_info/0,1` use ordinary lexical stateless rows.
`/0` reads the host-process resource registry's name-sorted snapshot and
builds one atom-keyed map under the destination scope. `/1` borrows its atom
argument, returning the exact combined live count or `undefined` for an
unregistered name; a non-atom raises `badarg`. Both use the registry's
host-process-wide counts, including zero-count registered types and duplicate
label aggregation. No owning `Term` value, resource handle, or second heap
authority crosses the selected BIF boundary. The existing real-BEAM resource
fixture covers dispatch, map shape, known and unknown names, bad arguments,
and counts shared across VMs; this additive DREAM surface has no OTP BIF peer.
The displaced owning-term callbacks are removed.

Selected `erlang:process_flag/2` is also a lexical process-table row. It
supports `async_dist`, `error_handler`, `priority`, `trap_exit`,
`fullsweep_after`, `min_heap_size`, `min_bin_vheap_size`, `max_heap_size`,
`message_queue_data`, `sensitive`, `monitor_nodes` in its bare and option-tuple
forms, `save_calls`, and `scheduler`. The body validates the complete flag and value before
selecting one rootless semantic effect. The scheduler constructs and publishes
the exact prior value before committing that effect, so a bad option, bad
value, allocation failure, destination rejection, or retry cannot expose a
partial mutation. Changing `sensitive` always ends the slot immediately.
A `save_calls` disabled/enabled transition requests the next original execution
checkpoint rather than treating implementation Service as schedule-in. Its
cached recording route stays unchanged through heavy callbacks, then light
BIF, send, receive or selected BEAM entry hands execution back to the scheduler,
matching OTP's `process_flag_aux` and `bif.tab` dispatch distinction.

`max_heap_size` maps require `size`, accept the OTP boolean options, and ignore
unknown keys. `monitor_nodes` option maps instead reject unknown keys and
normalize equivalent empty forms to one refcounted subscription identity.
`save_calls` replaces its ring even when the old and new depths are both
nonzero. The fixed `Bif2` route recognizes only the canonical process-table
sentinel, materializes arbitrary X, Y, and literal operands in the resident
holder, and retains the opcode destination and failure label through
settlement. External, tail-external, dynamic-apply, and fixed-opcode calls
therefore share one selected process authority.

The `scheduler` flag carries a nonnegative small integer to the actual
scheduler owner, which validates the configured total and handles physical
handoff before user execution resumes. Its canonical binding remains on
Process, and zero clears it without requesting placement. The lexical row
is the sole `process_flag/2` BIF authority;
the displaced owning-Term callback, private monitor-nodes parser, and direct
raw callback tests are removed. Existing real BEAM differentials exercise
`trap_exit`, `priority`, `sensitive`, `error_handler`, `fullsweep_after`, and
heap policy through their process consumers.

Selected `erts_internal:request_system_task/{3,4}` parses its request through
lexical `BifArgs`, installs `ok`, and records only a purpose-bound post-call
effect. The scheduler then projects and detaches the request ID under the
caller's complete running inventory before publishing the resident request.
A genuinely foreign target raises `badarg`; a stale local target returns `ok`
and receives the ordinary `false` fallback. OTP accepts a foreign requester
but performs no distributed reply, so that destination is intentionally
reply-silent. These lexical rows are the only native BIF authority; the
displaced owning-Term callbacks, their private reply helpers, and their direct
raw unit tests are removed. The remote GC and process-code real BEAM
differentials exercise their OTP wrapper paths.

Selected `erlang:is_process_alive/1` returns `true` synchronously only for the
exact current process. Every other local PID selects a post-call effect and
parks the caller. The scheduler publishes an ordered request to the target,
then the target publishes a rootless reply through the caller's stable ingress.
Only the caller-side reply fold completes the trap. A stale or exiting target
uses that same route with the default `false` result, while a genuinely remote
PID raises `badarg`. This lexical row is the only native provider; the former
owning-Term callback and its direct raw unit tests are removed.

Selected `erlang:process_info/{1,2}` enters through the lexical process table
and records one post-call effect after validating the complete proper key
list. Keys are validated before target lookup. A genuinely remote PID raises
`badarg`; a stale PID from this VM's node and a dead local PID return
`undefined`. The scalar locality query forwards to the sole resident identity
helper, keeping node identity separate from current PID creation.

Both `process_info` arities compare the borrowed target with the exact current
PID before cloning. Self requests carry a `Current` marker to scheduler
settlement, which selects the running snapshot directly; distinct targets keep
their canonical PID and existing locality and stale-target rules.

The canonical synchronous effect retains argument ordinals until caller
settlement. Self-inspection builds its result from the shared snapshot and plan
under the running owner, without a request/reply round trip or fresh reduction
grant. Required self-signal service retains its exact obligation across
reentry and preserves the original selected receive message.

Foreign requests detach arbitrary dictionary keys or key lists under the
original running inventory. The caller reserves the real
`erts_internal:await_result/1` continuation and a required receive marker
before publishing its ordered target request. A successful target replies with
an ordinary `{Ref, Value}` message. The real helper owns selective receive,
fetch and Return work; no fused process-info future or fixed receipt emulates
that receive. An absent target returns `undefined` directly. Keys with OTP's
forced-signal flag reset the caller's save pointer on rejected admission;
other missing-target lookups retain their prior cursor.

List requests preserve order and duplicates
and always wrap absent registered names. The default `/1` key list omits an
absent registered name. The owning-Term callback, interpreter self/cross
intercepts, per-key reexport, scheduler owner-side fallback, and their covered
callback tests are removed. The process-edge real BEAM differential checks
ordered dictionary requests, invalid keys and improper tails, local and
remote PID distinctions, GC metadata, accumulated reductions, monitor owner
metadata, live sequential tokens, and hibernated current-function metadata.
Named-monitor origin evidence remains until its selected producer supports
name targets; it is not replaced by the PID-monitor shape test.

Canonical self queries apply their item receipt after snapshot capture. The `/1`
descriptor adds no fixed precharge; its canonical default-key list also names
its item receipt. `/2` bills each distinct atom key once and each dictionary
tuple occurrence independently. Shared target preparation also records
collection work from its actual snapshot: one reduction per four messages,
links, monitors, monitored-by owners, suspending owners or dictionary entries.
Sensitive messages and dictionary entries contribute no collection work.
`memory` charges the physical queue length divided by four; `total_heap_size`
adds that fee only for an on-heap queue. `magic_ref` adds its fixed body cost.
Each atom's work is counted once even when its result appears repeatedly.

The direct self consumer clamps the combined item and collection receipt to
its current allowance. OTP-29.0.5 `erl_bif_info.c::process_info_bif` applies
`BUMP_REDS` after `erts_process_info`; the self `reductions` item therefore
excludes the query's own item charge. Snapshot, plan and result installation
reuse the existing root inventory and direct process-BIF return/retirement
conventions.

Foreign transport retains a value-only ordinary reply with no caller item
debit. Its real helper accounts for the caller's implicit receive.
OTP's forced-signal path bypasses the caller's `BUMP_REDS`. Instead
`erl_proc_sig_queue.c::handle_process_info` bills the target's signal service
from the observed work and sends only the value. Its fast-lock path can
instead bill the caller. DREAM always serves foreign requests through target
ingress, including completion before the target opens a turn, so importing
the self receipt into its caller or clamping against a parked task's expired
allowance would invent accounting. The real forced-signal control requires
caller receipt invariance as populated cardinalities cross their fee floors.
Target-service accounting is not qualified as exact; closing that boundary
requires its existing service owner.

Selected process exit resolves its trace destination from the explicit
`VmRegistries` owned by the scheduler. Route priority remains custom module,
then process tracer, and an exact self process tracer is suppressed. This
first selected transport cut supports only process tracer mailboxes. Enabling
a module or IP tracer under the selected feature returns `notsup` before trace
state changes, and a pre-existing unsupported module route is a loud terminal
invariant instead of falling through to a lower-priority process tracer.

Selected native-host receive tracing also resolves the system sequential
tracer from the scheduler's explicit `VmRegistries`. The provider consumes the
already detached message and arbitrary token label, applies the token's
receive flag, and snapshots its serial, sender, receiver, and timestamp data
into one process-owned recipe. The scheduler installs both owned term roles
under the tracer's complete root inventory before publishing the event. A
retry retains that exact recipe, and a fatal host exit cannot overtake the
pending trace event. The event also publishes before the native callback runs.
If an external terminal is already selected at this artificial retry boundary,
its reason remains under the receiver's root inventory until publication. The
terminal then takes precedence, and contained host teardown retires the
retained callback message. This matches the receive ordering in OTP's
`msg_instrs.tab` and `beam_jit_common.cpp`. This path performs no ambient VM
lookup and reconstructs no legacy `Term` or `OffHeapTerm` value.

Selected async routes whose worker already returns one complete `OwnedTerm`
use `dreamvm-error`'s consuming owned-return adapter. The shared
`owned_trap_reply` seam is the first consumer. Sibling acknowledgement and
process-pole argument recipes remain explicit
until their complete producer and consumer boundaries migrate.
The pinned OTP `io.beam` body owns `io:rows/{0,1}` and
`io:columns/{0,1}`. Their native geometry overrides are removed; the BEAM
body sends its `get_geometry` request through the ordinary I/O protocol.

The feature selects the same term boundary in every normal dependency that
owns one: file BIFs, BIF traits, errors, GC, processes, resources, and terms.
The file family forwards it into inet as well. This makes a selected
`dreamvm-bif-erlang` build one real provider composition rather than a
feature-unified top crate linked to default lower crates.

`BifTable` also implements the inverse `BifSymbolizer` seam. Static and
extension handles use the authoritative entry table. Process-context sentinel
handles use a vector populated by the same ordered registry traversal that
assigns their offsets; the inverse never depends on hash-map iteration order.
Tests require resolve/symbolize round trips and unique canonical process MFAs.
Internal artifacts can therefore replace every live handle with an MFA and
require that MFA to resolve before admitting artifact atoms in another VM.

Process-aware entries use a separate table because the ordinary `BifFn`
signature cannot carry mutable scheduler state. Resolver sentinels let IR
lowering recognize those MFAs without making them callable through the
stateless table. `BifTable::process_bif_index` is the narrow inverse for an
instruction that stores the generic handle shape: it accepts only a canonical
resolver sentinel and returns its `ProcessBifTable` slot. Attempting to dispatch
such a sentinel through `BifTable` remains an invariant violation.

Rustler registrations carry the closed normal or dirty callback purpose.
The interpreter retains detached argument sources and exact loaded-resource
capability. The scheduler executes the callback once, retaining its outcome
through destination retries. Dirty workers receive source-free documents and
an exact-VM query/send proxy; they never borrow resident execution words or a
process table. Resource decoding recovers only from retained same-domain,
same-generation argument sources.

The canonical table builder also marks module-keyed Rustler registrations as
wrapper-required by exact BEAM module and native crate owner. This includes
static normal and dirty companions; process-aware registrations apply the same
owner predicate at dispatch. A different DREAM-native crate may deliberately
share the BEAM module without inheriting the Rustler wrapper gate. The
interpreter combines this immutable ownership mark with the code server's
exact VM/generation readiness before entering a body.

Every path returns `NativeOutcome`: a value, an exception, a trap, or a
mailbox wait. User-supplied bad arguments become BEAM exceptions. Panics are
contained at the dispatch boundary and become a process-level `rust_panic`
exception; they must not unwind through the scheduler. Each contained panic
also logs its payload as the `panic` field of an `ERROR` event. That log is the
only place the message survives: `rust_panic` is a bare reason atom, and the
daemon's panic hook stays silent for a panic the dispatch boundary is about to
contain.

Selected `erlang:error/1,2,3`, `throw/1`, and `exit/1` stage the original resident
reason as a caller-frame terminal. The scheduler publishes the exception roles
under one destination plan; the interpreter unwinds from the live caller
without adding a synthetic BIF frame. `error/2` retains Args as the top-frame
arity replacement only when it is a cons or nil, matching OTP's stacktrace
builder; every other value preserves the caller's arity. `error/3` traverses
the entire options list under the lexical source owner, accepts only a proper
list of `{error_info, Map}` rows, and pins the final valid map for the EEP-54
top-frame location. Any invalid row or improper tail drops that role while
preserving the original reason and Args behavior of `error/2`.

Selected `erlang:nif_error/1,2` retains the original reason too, but it is a
genuine BIF failure: OTP keeps `{erlang, nif_error, [OriginalArguments], Loc}`
as the top frame and attaches `#{module => erl_erts_errors}` in its location.
The selected scheduler builds that frame from the exact resident argument
cohort; `/2` retains OTP's arglist flag without replacing the BIF frame's
argument list.

Selected `band/2` retains pair qualification and integer classification before
projecting immediate operands. Two small integers use signed AND and the
existing small-result publication path without allocating arbitrary-precision
operands. All other integers retain complete signed bignum projection and
normalization, with the same exception and result-installation boundaries.

## Surface organization

The source modules are grouped by the state they need rather than mirroring
OTP's file layout exactly:

- `arith`, `numeric`, `bitwise`, `cmp`, and `type_tests` implement numeric and
  guard operations. `int_fast` classifies the small-integer direct path used by
  the interpreter. Type-test BIFs delegate to the corresponding `Term`
  predicates; resource handles therefore follow OTP's reference classification
  on both direct-BIF and interpreter-guard paths.
- `stdlib`, `binary_mod`, `unicode`, `term_to_binary`, `checksum`, `phash2`,
  `math_mod`, and `time_calendar` implement term and standard runtime helpers.
  The hash BIF module owns range validation, `badarg`, and reduction charging;
  `dreamvm-term` supplies the borrowed representation adapter and
  `erly-term-hash` owns the single OTP algorithm and oracle corpus.
  Text-to-integer conversion accepts the complete BEAM integer domain but
  retains OTP's architecture-sized bignum ceiling: oversized list and binary
  representations raise `system_limit` after sign and leading-zero handling.
  Selected `atom_to_list/1` decodes the canonical atom name into Unicode
  codepoints in the caller's destination. Selected `atom_to_binary/2` emits
  UTF-8 for `utf8` and `unicode`, or one byte per character for `latin1`,
  rejecting an atom containing a codepoint above 255 in the latter case.
  OTP's `atom_to_binary/1` BEAM wrapper continues to supply its default
  encoding and error reraising.
  `unicode:characters_to_binary/2` and `characters_to_list/2` are the two
  selected native conversion leaves. They walk UTF-8 or Latin-1 chardata in
  bounded slices and build output in the caller's destination. Invalid
  codepoints and byte sequences return `{error, Converted, Rest}` with the
  original source tail; a valid truncated UTF-8 prefix returns
  `{incomplete, Converted, Rest}`. Wrong-typed chardata raises `badarg`.
  A valid binary passed directly or as `[Binary]` retains its original
  backing when binary output needs no conversion. The singleton-binary check
  inspects a temporary retained list cursor and releases its probe/head roles
  before continuing, preserving every original suffix element across success
  and allocation refusal. This keeps mixed binary/codepoint chardata, including
  the newline appended by Elixir `IO.puts`, byte-exact. Pinned `unicode.beam` owns
  the `/1` and `/3` wrappers, and its `*_int/2` bodies handle UTF-16 and
  UTF-32 after the interpreter's NIF-trap redirect. The old owning-term
  conversion callbacks and tests are removed.
  `binary:copy/2` reads its count with OTP's `term_to_Uint` bound (up to
  `2^64 - 1`; wider is `badarg`) and raises `system_limit` when the result's
  bit length would reach `ERTS_UINT_MAX`, never a wrapped length or an
  allocator abort. Every `crc32*` / `adler32*` integer argument, including the
  `Len2` of the `*_combine/3` pair, must fit 32 unsigned bits.
  `adler32_combine/3` short-circuits `Len2 = 0` to `Adler1`, because zlib's
  `adler32_combine_` folds `(adler2 & 0xffff) - 1` in unconditionally and OTP
  carries an explicit C workaround for it; `crc32_combine/3` needs no such
  shortcut. The selected combine leaves validate every argument as an
  unsigned 32-bit integer and reuse the source-free checksum cores, including
  zlib's zero-length XOR result for CRC32 and OTP's Adler-32 shortcut.
  `erlang:decode_packet/3` requires a whole-byte binary subject:
  OTP guards `is_bitstring/1` and then byte alignment, so both `[]` and a
  partial-byte bitstring are `badarg`. Its SSL/TLS packet type follows
  `packet_parser.c` for TLS records and rewritten SSLv2 client hellos. HTTP
  header casing and bracketed IPv6 absolute URI hosts follow the same parser.
  The selected provider projects packet bytes and options under the caller's
  lexical owner, retains parsed results as source-free packet roles, and
  builds one destination terminal. Binary fields originating in the input
  retain source ranges through the selected binary-part builder, including
  byte-length bitstrings at unaligned backing offsets.
  Pinned OTP `rand.beam` owns random seeding, state transitions, and output.
  Its `rand_seed` state lives in the ordinary process dictionary; selected
  `bs_get_float2` supports the BEAM body, and no native rand state mirrors it.
  Handler maps and their funs stay in that ordinary BEAM execution path.
  `next` receives the raw generator state; optional `uniform`, `uniform_n`,
  `jump`, and `bytes` callbacks receive the complete handler/state tuple.
  The committed rand differential qualifies overrides, next-based fallbacks,
  original caller identity, dictionary and unread mail through callback GC,
  and seed preservation after a caught callback error. It also compares list
  seeds, wide integer draws and exported state, erased implicit state, and
  explicit and implicit ring-algorithm jumps against pinned OTP.
  `is_integer/1` is true for bignums, so
  an argument guarded that way is *entered* rather than rejected, and what the
  boxed case then meets is the argument's own bound: a `rand:bytes/1` count no
  host can allocate is `system_limit`, an `io:get_chars/2,3` count reaches the
  io server and stops at end of input, and a `unicode:characters_to_*`
  codepoint is an out-of-range value reported through `{error, _, Rest}` rather
  than a type error. A term that fails such a guard raises whatever the wrapper
  raises: `function_clause` for the `rand` and `io` heads, which carry no
  fall-through clause, never a synthesised `badarg`.
  Standard-stream writes retain OTP's two distinct failure contracts.
  Selected `erlang:display/1` shares the rooted ERTS byte renderer with
  `erts_internal:term_to_string/2`, appends one newline, and submits one lazy
  request to the existing host worker. Host failures and unavailable workers
  preserve its `true` result. Only the completed rootless terminal recipe
  retries after an output effect, so result publication cannot repeat the
  write. The raw owning-Term formatter callback is removed.
  `erlang:display_string/2` validates the device before the string, accepts
  proper flat Unicode scalar lists and exact whole-byte bitstrings, including
  unaligned slices, and preserves arbitrary binary bytes. Its stdout/stderr
  writes retry interrupted or temporarily blocked syscalls and otherwise raise
  `badarg` with the POSIX cause in EEP-54 `error_info`. On hosts exposing
  TIOCSTI, stdin opens `/dev/tty` before string validation and injects one byte
  per ioctl, preserving OTP's open and injection diagnostics. Selected bounded
  validation precedes a prepared `true`, a reserved register destination, and
  one blocking-worker request. The same yielding holder keeps the original BIF
  arguments in the canonical root inventory through worker completion and
  terminal retries. A failed write builds its exception directly from those
  resident roots, without copying an arbitrary source graph. Only committed
  return or exception publication retires the holder; caller exit retires it
  through the ordinary execution owner. An unpolled worker future writes
  nothing, while a started blocking syscall may finish under the existing host
  worker's cancellation contract. Standalone dispatch without a host runtime
  reports `no_runtime` after argument validation and before output. The raw stringifier,
  callback, and callback-only exception test are removed; the existing real
  escript differential covers flat strings, binary byte identity, invalid
  inputs, original exception arguments, stdin ordering, and broken pipes.
- `process` owns process operations such as spawn, send, links, monitors,
  timers, registration, process flags, and process introspection. Every local
  BEAM spawn form constructs its detached execution intent before calling the
  scheduler owner's typed BEAM admission path; no published child is retrofitted
  with an intent. Its
  textual identity conversions use the selected lexical native call and its
  destination build transaction. `ref_to_list/1` shares the diagnostic
  printer's canonical reversed-word spelling and saves an existing weak magic
  association before publishing text. The inverse paths accept bounded proper
  byte lists, preserve OTP's C-string NUL termination and wrapping decimal
  accumulation, and resolve non-local channels only through this VM's admitted
  atoms and live distribution creation. An interned atom alone grants no
  authority. Remote references preserve one through five words; local
  references follow OTP's exact three-or-five shape, 18-bit first-word limit,
  fixed ordinary-scheduler bound, and pid-before-magic precedence. Missing
  magic payloads become ordinary references without retaining an allocation.
  `erts_internal:is_system_process/1` reads its own immutable classification
  through the exact current-resident capability. Other local targets use the
  same scalar reply fence and ordered target-owner signal route as liveness,
  with a closed system-classification query purpose. Exit retirement preserves
  the prebuilt false reply. Stale local PIDs return false; foreign PIDs and
  non-PIDs raise `badarg`, matching OTP's internal query.
  The selected interpreter owns `erlang:send/2,3`, callable `erlang:'!'/2`,
  and the send opcode through the same rooted send transaction. Callable bang
  shares the two-argument send continuation. OTP `bif.c::ebif_bang_2`
  delegates to `erl_send`, while runtime apply retains its authored bang
  error-frame identity. The send opcode keeps its canonical send frame.
  Synthetic errors retain the complete original argument list, including the authored
  options of `send/3`, in the same root inventory. The displaced owning-Term
  callbacks, their callback-only tests, and the old port-only interpreter
  intercept are deleted.
  Timer access keeps OTP's asymmetric option surface: `cancel_timer/2` accepts
  `{async, Bool}` and `{info, Bool}`, while `read_timer/2` accepts only
  `{async, Bool}` and rejects `{info, Bool}` with `badarg`.
  Selected `start_timer/{3,4}` and `send_after/{3,4}` follow
  `erl_hl_timer.c`: options precede time and destination validation, only
  `{abs, Bool}` is accepted, and the last duplicate wins. Relative delays are
  nonnegative signed 64-bit milliseconds whose deadline fits the advertised
  monotonic interval. Absolute deadlines use the signed bounds exposed by
  `system_info(start_time/end_time)`. These selected queries return that same
  admissible interval in native nanoseconds through the canonical integer
  result builder, including the large positive endpoint. They report supported
  timer bounds, not the VM's startup wall time. A valid past deadline fires
  immediately
  on the same canonical monotonic clock, including negative values. Invalid
  options and time retain EEP 54 `badopt` and `time` causes with original call
  arguments. The dynamic `/4` descriptor charges its bounded options prefix;
  the parser records actual work beyond that cap through the existing extra
  reduction receipt, including validation failure.
  The lexical message remains rooted until the scheduler detaches it, builds
  the returned reference, and commits wrapped or bare delivery to the sole
  selected wheel. The displaced owning-Term arming callbacks and helpers are
  removed. Real process-edge and receive-timeout differentials cover arming,
  delivery, cancellation, signed bounds, and the wider delay domain.
  The selected synchronous `read_timer/1` and `cancel_timer/1` rows accept
  reference arguments, return `false` for missing or external references, and
  return remaining milliseconds for live local timers. A sibling-home timer
  access traps until its arming scheduler completes the wheel operation. This
  covers the timer calls in pinned `inet.erl::timeout/1` and `stop_timer/1`.
  Selected `/2` rows parse the entire proper option list before validating
  the reference, with the last duplicate option winning. For a valid local
  reference, synchronous `cancel_timer/2` with `{info, false}` returns `ok`
  even when the wheel has no entry; a non-local or invalid reference returns
  `false` under the same option. Async forms return `ok` immediately and
  enqueue `{cancel_timer | read_timer, OriginalRef, Result}` when `info` is
  true. `read_timer/2` rejects every `{info, Bool}` option. The replaced
  owning-Term timer BIF rows and sibling-ack helper are deleted; the selected
  lexical rows are the timer BIF authority.
  A source-erased external pid whose node atom equals the current wire node,
  but whose creation differs, is a stale local incarnation. `monitor/2`
  returns its reference and immediately delivers a `noproc` DOWN; `monitor/3`
  does the same with its custom tag. Neither form publishes a pending connect,
  distribution monitor, or outgoing-monitor relationship. This includes an
  external `nonode@nohost` pid while the VM is unnamed. Once a named node is
  live, `nonode@nohost` is instead a distinct remote entry. A genuinely remote
  external pid on an unnamed node returns its reference and immediately
  delivers `{'DOWN', Ref, process, ExternalPid, noconnection}`. That case is
  intentionally distinct from
  `monitor(process, {Name, RemoteNode})`, which raises `badarg` until
  distribution is started, matching the separate guards in OTP's `bif.c`.
- A remote spawn to a node that is not connected requests the connection and
  queues the request, rather than resolving `{error, noconnection}` on the
  spot. The driver dials before it flushes spawn requests, so a reachable peer
  is connected by the time the request goes out, and an unreachable one still
  gets the same local error reply, delivered by the driver once the dial has
  been tried.
  A VM with no distribution identity keeps the immediate answer, because
  nothing would ever drain a queued request there and the requester would block
  in its `receive` forever.
  The selected lexical `erts_internal:dist_spawn_request/4` continuation owns
  sender option parsing, detached arguments, reply state, and publication to
  that driver. Its displaced owning-Term callback and callback-only tests are
  removed. The two-node spawn option and monitor differentials exercise the
  selected path against pinned OTP.
  `spawn_request_abandon/1` consumes the caller's pending distributed spawn
  reply state through the selected process resident. It cancels an unsent
  request and retains late link or monitor cleanup for a sent request. An
  unknown local reference returns `false`; a non-reference raises `badarg`.
- `lifecycle`, `dist_ctrl`, and `dreamvm_mod` expose the BIF-facing node and VM
  lifecycle seams. They queue distribution work for the owning runtime driver;
  this crate does not run EPMD or distribution sockets.
  Connected-peer routing and text-identity creation lookups read the VM's
  canonical node-entry directory. Peer controllers publish their visibility,
  creation, and connection identifier directly; there is no daemon-refreshed
  connected-peer mirror. Native node lists and distribution diagnostics borrow
  the same directory using their existing infallible Vec allocation contract.
  The native-child BIF
  detaches its initialization term before handing it to host-runtime and turns
  the returned owned reason directly into `{error, Reason}`.
  The pinned `erlang:is_alive/0` BEAM body reads `node/0` and the preloaded
  dynamic-name body. The separate host liveness flag gates actual distribution
  ingress and does not mirror the BEAM-visible dynamic-name key.
  Selected `erlang:get_cookie/{0,1}` and `erlang:set_cookie/{1,2}` use the
  actual registered auth process through the original caller's apply engine.
  Its loaded callbacks own the managed state and protected peer table, retain
  accepted mutation after caller death, and preserve original exceptions.
  Registration during initialization retains the normal mailbox barrier.
  Absent managed auth reads `nocookie`; genuinely unmanaged native hosts keep
  the original per-VM cookie capability and argument/error behavior.
  Before distribution starts, valid setters select the existing
  `CookieDistributionNotStarted` terminal. Both stateless and process-aware
  exception installers retain its prebuilt auth source frame and bare reason,
  without a synthetic BIF argument frame or cookie-store mutation.
  DREAM's selected `erlang:get_node_flag/1` reads the per-VM hidden/listen
  mirror. Its `set_node_flag/2` extension returns the previous boolean only
  after the destination accepts it, then publishes the mirror and reserved
  driver-queue changes together. Disabling listen also enables hidden mode,
  following OTP's `net_kernel` option rule. The selected BIF keeps no raw
  owning term across the parked completion.
  OTP's BEAM `erlang:halt/0,1` wrappers reach the selected `/2` interpreter
  intercept. The lexical lifecycle parser validates options before status,
  including the installed OTP 29 `term_to_Uint32` timeout cast. A flushing
  integer status arms the scheduler's existing `HaltCalled` cleanup and
  VM-wide immediate halt; nonflushing, abort, and slogan forms use a validated
  source-free immediate exit. Invalid options retain the `badopt` error_info
  cause, while an invalid status raises plain `badarg`.
  The selected custom distribution-controller entries preserve OTP's absent
  handle errors: controller operations raise `notsup`, while `put_data/2` and
  `dist_get_stat/1` raise `badarg`. This runtime creates no valid controller
  handle.
- The selected interpreter owns `erts_internal` port lifecycle, info, command,
  and control calls through its scheduler port service. Selected
  `erts_internal:port_info/{1,2}` returns OTP's raw sentinel atoms off slot;
  the interpreter resolves live ports and returns `undefined` for missing
  targets before validating an info item. Selected
  `erts_internal:port_connect/2` returns OTP's raw `badarg` sentinel off slot
  and for invalid targets or owners. A live local transfer remains owned by
  the scheduler port transaction. Selected `erts_internal:port_close/1`
  returns raw `badarg` off slot and for invalid or closed targets; a live close
  settles through the scheduler's prepared terminal and effect. Selected
  `erts_internal:port_command/3` validates options before classifying its
  target, checking `force`, or reading iodata, and returns the private raw
  `badopt`, `badarg`, or `notsup` atom through its prepared terminal. The
  preloaded `erlang.beam` wrappers map these sentinels to public results. The
  remaining off-slot raw port stubs are inverse-only. The selected lexical
  `erts_internal:port_control/3` fallback returns the raw `badarg` atom for
  ports without a control callback. Its interpreter and scheduler owners also
  return that sentinel for invalid targets, noninteger or out-of-range
  operation codes and invalid iodata; the loaded public wrapper retains the
  original arguments and
  OTP formatter metadata. Capacity and root-inventory failures retain their
  existing preparation failure classification. `erts_internal:port_call/3` has no
  supported driver callback in DREAM and returns the same sentinel. The pinned
  `erlang` wrappers interpret it as an exception.
  `erts_internal:crasher/6` is owned by the pinned preloaded BEAM body: both
  option clauses report the remote spawn failure before exiting with the
  supplied reason. It has no native callback or built-in registration.
  The preloaded BEAM module also owns `gather_io_bytes/2`,
  `await_sched_wall_time_modifications/2`, and
  `gather_sched_wall_time_result/1`. Their receive loops consume the exact
  per-scheduler replies and retain the caller's result; native immediate
  counter, `false`, or empty-list overrides would suppress those messages.
  The selected interpreter's direct statistics queries remain the owner of
  their own runtime accounting and do not call these collectors.
  `erts_internal:request_dirty_io_dispatcher/0` has no export or caller in
  pinned OTP 29.0.5 and no DREAM runtime caller; the former raw `ok` callback
  is removed so a direct call retains OTP's `undef` behavior.
- The selected `dreamvm_test` clock verbs mutate this VM's virtual clock only
  after their `ok` return is installed. `advance/1` accepts the same
  nonnegative small-integer milliseconds as the inverse veneer.
- `trace`, `seq_trace`, `system_profile`, `scheduler_wall_time`, `msacc`,
  `erts_internal`, `erts_debug`, and debugger modules provide the runtime
  observability surface over `dreamvm-trace` and scheduler-owned state.
  Selected `erts_debug:same/2` compares the two resident tagged words while
  both arguments are joined to one process owner. This preserves OTP's
  physical sharing test; structural equality would give a different answer
  for equal but separately allocated compound values.
  Selected `erts_debug:flat_size/1` borrows the original graph and counts
  copied logical BEAM words through the term owner's observer. Repeated edges
  and literals remain included; binary shells preserve provenance and map
  containers follow their canonical routes. Selected `erts_debug:size_shared/1`
  counts unique logical BEAM words through `RegionSetTermRef::shared_copy_words`,
  deduplicating shared DAG nodes (tuples, cons cells, flat-map key tuples, HAMT
  nodes, and refc binary BinRefs) and excluding module literals. Other raw
  `erts_debug` BIF bodies remain inverse-only pending lexical replacements.
  Selected `erl_debugger:supported/0` reads the VM's exact `+D` boot mode and
  installs its boolean through the lexical destination. With debugger support
  disabled, selected breakpoint and enumeration intercepts leave the call to
  OTP's preloaded `undef` body before argument validation. Selected register,
  unregister and whereis calls qualify the original local PID and small
  session, then use the existing process-BIF effect holder. The scheduler
  holds the sole VM debugger registry lock through canonical-directory
  liveness observation and result admission; registry mutation follows the
  exact terminal publication. Disabled mode raises `undef` before argument
  validation, as pinned `erl_debugger.c` does. Instrumentation and
  stack-inspection BIFs still need selected providers. Late debugger
  enablement and per-module instrumentation snapshots remain compatibility
  gaps.
  Pinned `erts_internal.beam` owns `breakpoint/4`; the selected
  `notify_breakpoint_hit/3` intercept serves enabled debugger calls. With
  debugger support disabled, the same selected consumer raises `undef` at the
  original notify call before argument validation, matching `erl_debugger.c`.
  The private BEAM NIF stub is not a runtime provider; there is no native `ok`
  fallback.
  The scheduler wall-time counters and enable state remain source-free in the
  selected build. Their former owning-Term statistics renderer is inverse-only;
  selected statistics publication must build the BEAM result at its destination.
  Microstate counters and enable state are likewise shared with the selected
  runtime, while the old owning-Term statistics renderer is inverse-only.
  Sequential-trace serial setters update the token snapshot and the owning
  process's clock/last-count together. Component setters materialize a token
  without resetting those counters, while VM-wide reset clears counters and
  tokens already queued on messages.
  The built-in process tracer follows OTP's `erl_tracer:enabled/3` identity
  rule: installing a process as its own tracer succeeds and contributes to the
  `erlang:trace/3` count, but events whose tracer and tracee are that same exact
  process are discarded. Custom module and port tracers retain their own
  callback and routing semantics.
  Every event class routes through one delivery seam, which is where the
  module-tracer queue, the port-tracer queue, and the process mailbox fork. That
  single seam is also where a debug build asserts the interpreter's intercept
  ordering: an intercepted MFA whose `call` event is still owed must not have
  anything else reach a tracer first, because OTP's export-entry breakpoint
  fires before the body.
  `trace_delivered/1` has one process-aware BIF authority. It
  validates `all` or an exact current or former VM-local pid, mints the returned
  reference through the caller's process services, and stages a rootless
  scheduler effect only after the return term is complete. The displaced
  immediate owning-Term callback is removed. Real BEAM trace differentials
  exercise the marker after trace production.
  The pinned `erlang:system_monitor/{0,1,2}` BEAM bodies delegate to the
  selected `erts_internal:system_monitor/{1,3}` BIFs. Their displaced raw
  callbacks are removed. The two clearing paths are easy to miss:
  `undefined` is a legal *receiver*, and so is an empty
  option list whatever the receiver. Because clearing rewrites both
  arguments before the validation loop runs, neither the receiver nor the
  options are checked once clearing is selected. `erlang:system_monitor/1`'s
  tuple clause does not require a pid either, so `{undefined, Options}` clears.
  The one guard that runs first is `Options` being a list or `[]`.
  The selected `erts_internal:system_monitor/1,3` resolves the default
  session or an exact live custom handle before reading or updating its
  monitor snapshot. A custom PID tracer applies only named option changes
  and returns `ok`; an undefined tracer replaces the settings and returns
  the prior snapshot. Each terminal installs its result before publishing
  the new per-session settings. Port and module tracers reject this monitor
  form, as the pinned OTP BIF does.
  Selected `erlang:system_profile/{0,2}` holds only a local PID or port
  identity, activity flags, and timestamp mode in the VM registry. The setter
  walks options through retained roots, installs the previous setting before
  committing the new one, and rejects a dead target. The selected Port table
  binds liveness to the sole local Port slot; scheduler, process, and Port
  callbacks emit the runnable and exclusive events through that VM setting.
  `erts_debug:{get,set}_internal_state` model DREAM as a VM whose internal
  state is permanently available, which is what the
  `available_internal_state` key itself reports. OTP raises `undef` only while
  that gate is shut and `badarg` for an unrecognised key once it is open, so
  DREAM answers `badarg`. The distinction is load-bearing: OTP's own suites
  read `undef` as "open the gate and call again", and a VM that answers
  `undef` to a key it will never know turns that idiom into an infinite retry.
  `ets_force_trap` answers `notsup`, the answer of a C BEAM built without
  `ETS_DBG_FORCE_TRAP`, because DREAM has no force-trap mode either; `wait`
  answers `badarg` because DREAM has no thread-progress or deferred-
  deallocation barrier to wait on.
- `re`, `zlib_mod`, `prim_buffer`, and `prim_tty` implement stateful or
  host-facing runtime modules using explicit resources. `io_format` supplies
  VM-backed I/O leaves and the private no-TTY host sink.
  The sink uses the VM's bounded blocking workers, including the standard-worker
  fallback when no Tokio runtime is entered.
  The canonical byte state lives in `dreamvm-resources`; this crate owns its
  lexical BIF admissions and result publication.
  Selected `prim_buffer:new/0` installs a typed buffer resource directly in
  the caller destination, and `size/1` reads its byte count from that resource.
  Selected `skip/2` prepares its fixed `ok` result before removing bytes.
  Selected `write/2` consumes OTP's flat iovec chunks and retains partial
  writes when a later chunk has a bad element.
  Selected `copying_read/2` copies a generation-stable prefix in bounded
  slices, installs the binary result, then removes those bytes under the
  buffer lock. OTP's exported `read/2` reaches this private NIF for small
  reads. The selected queue retains iovec segments and OTP's small-write
  accumulator. `peek_head/1` returns a shared window over the first segment,
  so larger `read/2` calls preserve `binary:referenced_byte_size/1` for
  off-heap heads as OTP does.
  Selected `find_byte_index/2` scans those segments in bounded slices and
  flushes the small-write accumulator only after its result or `badarg`
  terminal is installed, matching OTP's observable segment boundaries.
  Selected `try_lock/1` installs `acquired` or `busy` while holding the
  resource mutex, then marks an acquired advisory lock; a refused return
  leaves the lock available for retry.
  Selected `unlock/1` installs `ok` before releasing that bit and raises
  `lock_order_violation` when no advisory lock is held.
  Selected `io:format`, `io:fwrite`, `io:put_chars`, input, and option calls
  run the pinned OTP `io.beam` request and error bodies. `io_format` provides
  only the VM-backed `io:printable_range/0` and `prim_tty:isatty/1` NIFs and
  a private `dreamvm_user_io:host_write/2` sink. The no-TTY server encodes
  character data and preserves its distinct stdout and stderr error replies
  before invoking that sink. The sink copies one rooted binary in bounded
  slices and writes its bytes off the scheduler thread.
  Invalid character data returns a protocol error without removing the output
  service. Missing devices do not fall through to the default sink; dead or
  mid-request device termination resolves the original caller. The real
  `dream_io_device_error_info_matches_otp` differential compares the complete
  upstream-derived verdict transcript and subsequent device usability.
  Under the selected heap, passthrough I/O replies and cross-scheduler sibling
  acknowledgements resume through owned terms. Geometry replies carry the
  source-resident positive-integer classification and build `{ok, N}` only at
  the destination.
- `prepared_code` and `export_registry` hold the typed seams used by code
  loading and native import validation.
  Selected preparation returns a typed magic reference to the VM-owned image.
  Its final payload releases an abandoned image. The on-load query rejects
  ordinary and foreign references. Finishing clears the on-load marker; a
  second finish rejects the consumed image. A claim retains the exact payload
  through retry and consumes its image once. Waiting finish requests retain
  their capabilities until the existing serialized code service can validate
  them after the preceding transaction restores or consumes its images.
  Cancellation also retires a claimed batch before releasing that lane.
  Claims keep unique images and caller-order indices without copying byte
  payloads. Scratch allocation rejects with `system_limit` before removal;
  concurrent preparations reserve the outstanding rollback seats, so restoring
  a rejected batch allocates no directory storage. Pinned `erlang.beam` owns
  the public preparation and decompression wrapper.

Prepared code, compiled regular expressions and binary patterns, and trace
session magic payloads do not yet carry authenticated OTP backing sizes. Their
producer allocation contracts and recovery paths require separate source and
differential qualification. Arbitrary opaque Rust payloads are additive and
cannot establish an OTP allocation size merely from their Rust representation.

Most exports from this crate are scheduler integration seams rather than an
application SDK. Portable hash BIFs use bounded lexical continuations.
Portable hashing accepts ordinary BEAM terms, including Rustler resources
represented by magic references. DREAM's legacy pointer-identity
`ResourceRef` extension is deliberately rejected with `badarg`; it has no
stable cross-runtime value to call portable.

### Native coverage queries

Selected `code:coverage_support/0`, `get_coverage_mode/{0,1}`,
`get_coverage/2`, `reset_coverage/1`, and `set_coverage_mode/1` use lexical
providers for every call path. The module query observes the existing current
code registry through a call-scoped borrowed capability, without loading code
or approximating loadedness from exports. Missing registry access raises
`system_limit`; an absent current module or non-atom raises `badarg`.

Native code coverage is fully supported: `code:coverage_support/0` returns
`true`, VM-wide and per-module coverage modes (`none`, `function`,
`function_counters`, `line`, `line_counters`) are tracked and configured via
`code:set_coverage_mode/1`, `code:get_coverage_mode/{0,1}`, and the `+JPcover`
flag. Coverage data is collected at function entries and executable line instructions,
and inspected via `code:get_coverage/2` or cleared via `code:reset_coverage/1`.
Pinned `erl_bif_coverage.c` supplies the current-header loadedness, mode atom
admission, and uninstrumented-module rejection contracts.

### Loaded debugger metadata

`code:get_debug_info/1` reads the loaded module's debug metadata, matching pinned
OTP's `beam_bif_load.c::code_get_debug_info_1`. A non-atom or absent current module
raises `badarg`; a module without debugger metadata returns `none`. When line
breakpoints are disabled for the loaded generation, it returns `[]`. Otherwise it
returns line-indexed `frame_size`, `vars` and `calls` entries from the loaded `DbgB`
table, not the abstract-code `Dbgi` chunk.

The loader decodes version-1 `DbgB` chunks into `RawDebugInfo`, and IR lowering links
item indices to source lines from `debug_line` instructions to cook the portable
ETF term list into the module's literal image. The interpreter's module-info
materializer builds the answer under `ModuleInfoKey::DebugInfo`.

### Rustler NIF external-term decoding

Selected `erlang:term_to_iovec/{1,2}` shares the bounded ETF encoder and
builds the returned list from copied runs and scattered binary payload spans.
Scattered elements retain the source binary lease. Copied elements share one
retained result binary, including small windows, and install through bounded
destination transactions. OTP's
`external.c::term_to_iovec_2` passes a null `iovecp` to `parse_t2b_opts`, so
`[iovec]` raises `badarg` despite that parser accepting the atom for another
caller.

On pinned OTP, flattening `term_to_iovec(T, [local])` for a composite term
with nested PID/Port/Ref values and a large aligned reference-counted binary
differs from `term_to_binary(T, [local])` only in the four `LOCAL_EXT` hash
bytes; decoding the flattened iovec raises `badarg`. OTP hashes scattered
vectors through `external.c::erts_iov_block_hash` and
`erl_term_hashing.c`. The selected encoder now carries the source-qualified
binary layout, records the final scattered segment boundary, and applies
OTP's segmented hash rule. An unaligned retained window uses the flat hash.
The real differential covers both cases and the exact referenced backing
sizes; it runs through DREAM after the remaining selected BIF callbacks
compile.

The doc-hidden `decode_nif_external_term` helper adapts `dreamvm-etf` to
Rustler 0.37.4's two `Env` decoders. It accepts one version-prefixed portable
ETF term, returns the exact consumed prefix, and ignores trailing bytes. Its
bounded format parse retains the tree through selected admission and reuses it
for document construction, avoiding a second generic parse. A plain
`BINARY_EXT` root needs no atom/export/identity admission and uses the bounded
format validation directly; other wire tags keep the selected admission pass. Unlike
`erlang:binary_to_term`, the NIF path rejects `COMPRESSED_EXT` wherever it is
nested. Safe mode performs existing-atom checks and structurally requires every
`EXPORT_EXT` to name a builtin or an entry in the VM's active export table.
That monotonic table includes imports and inactive stubs independently of
callable exports. Trusted mode first validates the complete structural prefix,
then admits atoms and stages valid export MFAs together in wire order. Earlier
side effects survive a later semantic decode failure; atom-cap failure stops
before the corresponding export stub, while structurally truncated input has
no side effect.

The post-decode safe-export check uses an explicit borrowed continuation
worklist. It checks an external fun before its captured environment and visits
tuple, list, map, and record children in the same short-circuit order as the
recursive definition, without consuming native stack per nesting level. Direct
BIF and NIF decoding has no default size or depth policy ceiling. The ordinary
BIF's semantic term envelope follows its selected byte bound. The decoder's
encoded or declared-inflated byte limit is the sole selected size policy;
canonical atom text can expand or be shared through a compact atom reference.
Lower ETF callers can still choose independent semantic scalar limits.
Checked arithmetic, bounded work and fallible storage remain unchanged. Real plain
and compressed inputs beyond the former size cap preserve exact binary bytes
and safe/used behavior. `erlang:binary_to_term/2` can select an explicit
`{max_term_depth, N}` or `{max_term_size, M}` bound *only* on a VM constructed
with the `dream_extensions` capability (ADR 0037). OTP's option list is exactly
`safe | used` and rejects anything else, so a default VM rejects these two the
same way; without the gate, code written against DREAM would pass an option
that crashes on production OTP.

The helper accepts uncompressed `LOCAL_EXT` only when its block hash matches
the exact VM identity domain supplied by the calling environment. It preserves
the same exact-prefix and safe/trusted admission rules as portable ETF;
compressed input remains rejected. Export-entry promotion is owned by
code-loading seams: imports are active before `on_load`, successful
callbacks and delete flip the staging table, failed callbacks leave their stubs
for the next unrelated flip, and purge does not flip or erase entries.

### Bitstring extraction ownership

`erlang:binary_part/{2,3}` and its `binary:part/{2,3}` wrapper accept only
whole-byte binaries. The default providers return a checked window through
`Term::binary_subrange`. The selected providers validate scalar ranges through
borrowed term views, then pass one opaque call-branded range recipe to the
destination builder. A live match context is addressed relative to its
remaining window without exposing its cursor or backing owner. Results through
64 bytes own independent storage; larger results retain the source allocation.
This matches OTP's `erts_build_sub_bitstring` boundary and is observable
through `binary:referenced_byte_size/1`.

All four selected providers share the same range and ownership contract while
preserving their public MFAs. `erlang:binary_part/{2,3}` errors carry
`erl_erts_errors` metadata, and `binary:part/{2,3}` errors carry
`erl_stdlib_errors` metadata. Bounds, negative-length handling, and
partial-byte input rejection remain the ordinary OTP `badarg` contract.

`erlang:split_binary/2` follows OTP's broader C BIF contract: its subject may
be any bitstring, its byte position is bounded by `bit_size div 8`, and the
second result keeps any partial final byte. Each half independently copies
through 512 bits and retains the original root above that threshold.
`binary:referenced_byte_size/1` accepts the same bitstring superset: a small
partial value reports its complete-byte count (floor), while a large value
reports the retained allocation. Its selected lexical provider is the only
callback; the real BEAM binary differential covers the small and retained
allocation threshold. Other `binary` module operations remain
whole-byte-only.

### Iolist walks

Selected `erlang:iolist_to_binary/1` shares the bounded list-to-binary
traversal for iolists. A whole-byte top-level bitstring returns its exact
root; a partial-bit value raises `badarg` as in OTP.

The selected binary conversion and selected `erlang:iolist_size/1` walk with
the same explicit frames, mirroring the `ESTACK` in OTP's `erts_iolist_to_buf`
and `erts_iolist_size`. The size path counts bytes without making an output
binary and can publish a bignum. OTP imposes no nesting limit there, so neither
can DREAM:
carrying the input's nesting on the scheduler thread's stack would reject
input OTP accepts, and would do it by aborting the OS process rather than
raising something a BEAM program can catch.

The selected size continuation debits cons cells and final list tails,
matching OTP's eight yield visits per reduction with a one-reduction floor.
Head bytes, head binaries, and empty list heads do not add visits. Physical
projection work retains its separate bounded slice limit. Unsettled visit
debits and final-tail markers survive refused publication and are cleared
only when a charged progress or terminal step succeeds. A `len(argN)`
descriptor sees only the top-level spine of a nested iolist and cannot supply
that count. The real `fairness_length` Size entry retains its original yielding
continuation across a scheduler slot boundary and returns the exact byte
count. Direct owner controls cover deep nesting, visit charges and a late
invalid element; the compression CLI differential compares the byte count
against pinned OTP.

Selected `erlang:iolist_to_binary/1`, `iolist_to_iovec/1`,
`list_to_binary/1`, `list_to_bitstring/1`, and `binary:list_to_bin/1` share a
bounded two-pass walk over retained roots. The first pass validates and sizes
nested iolists, including improper binary tails for byte results and bitstring
tails for the bit result. The second copies bytes or bits into a destination
build. A singleton binary or bitstring list returns its exact head, retaining
its backing. Publication refusal leaves the traversal and roots available for
retry, and a result beyond the resident binary extent raises `system_limit`.
The iovec variant installs an empty list for empty input or one binary segment
for nonempty input, including a bare binary, as OTP accepts.
The bitstring variant counts exact bits, accepts partial-bit heads and tails,
and concatenates them MSB-first into a binary or partial bitstring. Its input
must be a list, and a singleton bitstring head returns that head unchanged.

Selected `erlang:bump_reductions/1` accepts only a nonnegative small integer,
caps OTP's extra charge at `CONTEXT_REDS`, and applies that charge once after
its `true` result installs. A refused destination keeps the charge pending.

### Read-only binary payloads

A BIF that only reads its binary argument reads it where it already is.
The qualified binary source lends its payload, so copying it into an owned
vector first buys nothing and costs the whole payload. `binary:split/2,3`,
`match/2,3`, `matches/2,3`, `decode_unsigned/1,2`,
`copy/2`, `bin_to_list/2,3`, `erlang:binary_to_list/3`,
`erlang:decode_packet/3`, and the streaming MD5 context readers all take the
borrow. Where an owned value is genuinely the result (`binary:copy/1`), the
copy stays on that arm alone.

Selected `binary:encode_unsigned/1,2` retains the integer root, validates the
optional `big` or `little` atom, and reads bounded limb windows to emit minimal
bytes in the requested order. A prepared destination terminal keeps the root
and completed output for retry on transient refusal. Zero produces `<<0>>`;
negative integers and other terms raise `badarg`. The pinned binary
differential covers byte order, zero, bignums, and invalid arguments.

Selected `binary:decode_unsigned/1,2` retains the source binary and optional
byte-order atom. It reads bounded byte windows, including byte-sized views at
unaligned backing bit offsets, then builds the nonnegative integer in the
caller's destination. Empty and all-zero binaries produce zero; partial-byte
bitstrings and invalid byte-order atoms raise `badarg`. The pinned binary
differential covers long zero prefixes and unaligned views.

Selected `binary:copy/1,2` retains only its source binary as a resident root.
The unsigned `/2` count and result bit extent are checked before allocating.
Its continuation borrows bounded source windows, appends into a host-owned
result buffer, and publishes one fresh resident binary at completion. A
rejected projection restores the output length before the caller retries;
canceling the continuation releases both source and unpublished bytes.

OTP `binary.erl` implements `encode_hex/1,2`, `decode_hex/1`, and
`replace/3,4` completely in BEAM code. The selected runtime loads those
bodies, so the native inventory has no hex or replace callbacks. OTP's
`replace/4` calls replacement funs in BEAM code, then delegates pattern search
to `binary:match` or `binary:matches`; selected providers for those primitives
are still needed for this route to complete. The existing real-BEAM binary
differential covers literal replacement and hex cases and now includes the
replacement fun case.

Argument validation runs before the payload is touched, so an out-of-range
`erlang:binary_to_list/3` reports `badarg` without reading the subject at all.
Selected `binary:first/1`, `last/1`, and `at/2` read exactly one borrowed byte
from a whole-byte, nonempty bitstring window and return a destination small
integer. `at/2` accepts OTP's nonnegative `term_to_Uint` index domain, then
enforces `index < ERTS_UINT_MAX / 8` and the subject length. Partial-byte
subjects, empty subjects, and invalid positions raise `badarg`. These selected
lexical providers are the only native callbacks for the operations.

Selected `binary:referenced_byte_size/1` reads the resident owner's validated
bitstring metadata. An inline partial bitstring reports its complete-byte
count; a leased subbinary reports its original retained allocation size. The
provider builds the integer in the destination without copying the binary or
retaining a second backing owner. A non-bitstring raises `badarg`.

Selected `binary:match/2,3` searches the borrowed subject through the same
leftmost-longest pattern core as the existing binary operations. A lexical
pattern may be a nonempty binary, a proper nonempty binary list, or a tagged
compiled-pattern magic reference with the matching tag. Scope options use
OTP's unsigned start and signed length bounds and retain its last-scope-wins
rule. A process-owned continuation retains the subject root and NFA state,
scans at most 40,000 borrowed bytes per resume, and charges one reduction per
ten bytes examined. It retains a candidate across windows so a longer
overlapping pattern still wins. The result is built in the destination as
`{Start, Length}` or the canonical `nomatch` atom. Selected
`binary:matches/2,3` uses the same lexical validation and NFA, then resumes
after each nonoverlapping match from its end. It retains the subject and a
growing list as resident roots, scans bounded byte windows, and builds the
ordered result in bounded, retry-safe list chunks. Compiled-pattern creation
uses a lexical `binary:compile_pattern/1` provider. It accepts the same raw
nonempty binary or proper nonempty binary list as OTP and installs `{bm, Ref}`
or `{ac, Ref}` with a VM-local magic reference retaining the compiled program.
The selected match and matches providers verify both the tag and payload type
before using that program.

Repeated nonoverlapping searches reuse the same boxed NFA scanner. Only the
continuing matches and global-split callers request a restart after retaining
a result. That request stays pending through reserve or source-window refusal
and resets scalar NFA state inside the next actually lent window. One-shot
terminal polling keeps its original candidate. The per-window bound, lookahead
rewind, per-match yields, reduction debit and resident root inventory remain
unchanged; no source borrow survives a resume.

Selected `binary:split/2,3` uses the same compiled-pattern validation and
bounded, root-relative search. It parses `global`, `trim`, `trim_all`, and each
`{scope, {Start, Length}}` in OTP's order, validating a scope before later
options and searching only within that scope. The result ranges still cover
the full subject. A process-owned continuation retains the subject and its
private list root, then prepends parts from right to left in bounded slices.
Each part is built through the selected binary-range owner: results through
512 bits copy, while larger aligned results retain the source binary backing.
The no-match result conses the original subject, preserving its exact backing
identity. The final list is published only after all parts are installed.

### Longest common binaries

`binary:longest_common_prefix/1` and
`binary:longest_common_suffix/1` validate a proper non-empty list and retain
the binary terms themselves. They compare borrowed bytes without copying each
payload into a temporary vector. The process-owned continuation exposes every
retained binary as a GC root and follows OTP 29.0.5
`COMMON_LOOP_FACTOR`: comparisons use 64-byte cache-line strides, charge ten
matched bit-work units per reduction, and trap after a stride crosses the
40,000-unit scheduler budget. Resumption retains the exact binary index,
position, and direction. Under the selected heap, each stride compares two
destination-scoped windows in place. Prefix order, reverse suffix order, and
mismatch charging remain identical without continuation scratch buffers.

`binary:join/2` keeps the input list cursor, separator, and partially copied
binary as GC roots. It borrows each payload and copies directly into the final
output buffer, without materializing per-element byte vectors. Under the
selected heap, each bounded destination window is lent only after the output
buffer reserves its capacity. The infallible callback appends the window, and
only a successful callback advances the cursor. A completed part root is
released before the continuation forgets it, so the occupied resident slab is
bounded to the list, separator, current part, and pending part. This does not
make a general allocation-free claim: growing the host-owned output can still
fail before a window is lent. One reduction covers 256 copied bytes or 16
traversed list cells, and each activation is bounded to 4,000 reductions.
Charging list cells separately prevents a proper list of empty binaries from
bypassing the scheduler boundary. The empty-list and singleton clauses retain
OTP's direct fast paths.

## VM-scoped state

`VmRegistries` owns mutable state shared by scheduler threads in one VM. It
includes prepared code, runtime metrics, spawn defaults, cookies, live-node
identity, tracing sessions, environment, system flags, signal subscriptions,
distribution request queues, debugger state, and supporting resource
registries. The net-ticktime registry holds a live query snapshot and a
request queue shared with the distribution owner; the internal query BIF is
immediate, while mutation traps until that owner returns OTP's `unchanged`,
`change_initiated`, or `ongoing_change_to` result.
The selected internal getter snapshots the same per-VM state and builds its
integer or `{ongoing_change_to, Milliseconds}` result in the caller's heap;
the loaded `net_kernel` wrapper converts that internal value to seconds.
The selected setter validates both millisecond arguments before trapping,
queues the request when the accepted future first polls, and retains the
owner's reply across caller heap allocation retries.
The selected `connect_node` request also begins on the trap's first poll;
its boolean reply remains in a source-free recipe until caller publication.
The selected `setnode/2` callback raises `badarg` because DREAM's daemon,
rather than application bytecode, owns the node activation handoff.
For a live peer, selected `disconnect_node/1` queues the request on the
accepted trap's first poll and retains its `true` reply across heap retries.
Certificate trust-store state follows OTP's `pubkey_os_cacerts.beam` through
`persistent_term`, outside `VmRegistries`.
Under the selected heap, the mutation future carries only `NetTicktimeReply`
and the outbound-connect future carries only a boolean. Destination recipes
construct the exact atoms or tuple after the caller is resident again. A
closed ticktime producer raises `system_limit`; a closed connect producer
returns `false`.

The distribution request state distinguishes restartable on-demand ownership
from node naming. `net_kernel:stop/0` therefore reports `not_allowed` for a
live static node and `not_found` for a dormant node without guessing from a
node-name shape. A completed on-demand stop clears the live name, creation,
peer view, pending control requests, and connect incarnation through the same
VM-owned registry.

The scheduler installs the owning `Arc<VmRegistries>` in a slot-scoped or
drive-scoped thread-local while it dispatches synchronous BIFs, and maintains
atomic active-session counters on `VmRegistries` so untraced message and spawn
fast paths skip global session locks. Off-slot and asynchronous
work must capture an explicit `Arc`; it must not rely on scheduler-thread
context. Independent `Vm` instances therefore receive independent mutable
BIF state even when they share one OS process.

The interpreted-module breakpoint registry belongs to that same VM.
Its install and clear functions require the original callable epoch shared
by the VM's code server and native guards. A changed registry and its fast
count publish with a release-ordered epoch advance under the existing
registry write lock. Idempotent updates leave the epoch unchanged.

Dirty-CPU scheduler counts use that same ownership. Stable logical execution
seats are initialized from the finalized normal-scheduler total, with the
configured normal online count as their initial admission limit. The existing
blocking backend runs their callbacks; no distinct physical worker pool is
created. `system_flag(dirty_cpu_schedulers_online, N)` accepts
`1..=min(dirty_cpu_schedulers, schedulers_online)`, returns the prior count,
and gates future seat admission without interrupting executing callbacks.
Normal-scheduler online changes apply OTP's proportional adjustment. IO has
its own stable seats using the pinned OTP default of ten.

Selected `exit/2,3` and `exit_signal/2,3` producers validate priority options
before the lexical target, then stage one direct-exit settlement. PID and
alias delivery, distribution queue admission, and borrowed port close use
the existing owner and signal services. The reason detaches under the full
running root inventory. Direct BEAM exits carry no sequential token, matching
`bif.c::send_exit_signal_bif`. An alias remains authored until the ordered
receiver fold rechecks its lifetime and priority gate. Alias kills stay in
that ordered lane so they cannot bypass withdrawal through the direct-kill
shortcut. Caller self-drain preserves the `exit/2` suicide behavior; missing
local ports and dead destinations still return `true`. Both option-taking
Port forms use this same settlement. Their options are validated before target
classification, but `priority` does not promote the Port's linked exit.
The real Port differential retains exact compound reasons, linked EXIT and
monitor DOWN identities, Port closure and reuse after rejected options.

The selected `seq_trace/2` and `seq_trace_info/1` providers read and replace the
current process's canonical token through a purpose-specific owner settlement.
Arbitrary labels stay in the existing heap owner. Prior-value and replacement
label publication share one term build; the prior terminal installs before the
token changes. Invalid input does not materialize a token. Serial setters use
OTP's signed sixty-bit small range, and independently enabled timestamp flags
remain independent in token reads and the unchanged wire tuple. Clearing the
whole token preserves its stamped full unsigned process counters.
Selected `seq_trace_print/{1,2}` advances that same prepared token authority
whenever an active token satisfies the optional exact arbitrary-label match.
Its true return and counter advance do not depend on the print flag or tracer
presence. A disabled print flag suppresses output only. Message and label
detach through one existing ordered cohort under the complete running root
inventory. The existing sequential event recipe carries a closed receive or
print target, uses nil for print, and retains its exact reset stamp through
retry and final publication. No alternate token or renderer is introduced.
Primitive source, projection, and cohort rejections remain typed until owner
settlement. Only storage, allocation, and checked resource exhaustion produce
`system_limit`; stale owner, malformed graph, and cardinality failures retain
the runtime invariant failure path. Both outcomes precede counter mutation.

The selected `system_flag/2` provider validates lexical values and sends one
rootless `SelectedSystemFlag` request to the active scheduler. The canonical
VM state supplies the exact prior value, and the scheduler installs that
return before publishing any flag mutation. Heap defaults, scheduler counts,
accounting, sequential tracer identity, binding policy, and trace control
retain their existing owners. The minimum heap and binary-vheap defaults use
OTP's heap-table ceiling, including the prior value returned by a later setter. CPU topology retains one canonical `OwnedTerm`
in `SystemFlagState`; the unrestricted value argument detaches through the
running root inventory, and replacing the holder first imports and installs
the exact previous value. Allocation or result admission refusal leaves the
retained topology unchanged.

The topology value preserves the existing logical read-back policy. Physical
CPU binding, the OTP `erlang:set_cpu_topology/1` wrapper and
`internal_cpu_topology` validation, and typed defined/used/detected topology
reads remain separate boundaries shared with boot `+sct`.

Trace-session fast-path counters are VM-owned derived state. Pattern updates
maintain them on empty/non-empty transitions, and destroying a custom session
retires every counter that session contributed while holding the trace-map
write lock. This keeps short-lived profiler sessions from leaving tracing gates
enabled and keeps counter updates ordered with session removal.

A stored trace pattern covers the code that was loaded when it ran, and no
more. OTP resolves a pattern once, against the active code index, and leaves a
breakpoint word inside each matched function; DREAM stores the pattern and
matches it per call, so the module-registration seam prunes every breakpoint
class covering a module whose code has just become current, dropping the
module's accumulators with them and shadowing any still-installed broader
wildcard with a module-scope tombstone. Loading a new module and reloading an
existing one are the same event here, and both leave the module uncovered until
a NEW pattern operation names it.

An admitted module with an on-load hook clears the previous generation's
breakpoints before that hook starts, even if the hook later refuses. Staging
uses the same prepared trace transaction with empty callable snapshots, so it
does not replay deferred on-load patterns. A new pattern armed against the
still-callable previous code during a refusing hook survives that refusal.

Covering future loads is a separate subject, `trace_pattern(on_load, How,
FlagList)`. It names no function, so it matches none and always answers `0`;
what it does instead is record the request on the session, and the same
module-registration seam replays it as a module-scope `{M,'_','_'}` pattern
after the prune. Prune-then-replay is the order OTP produces from the other
side: its loader installs on-load breakpoints once the staging code index is
committed, so the generation that becomes current starts with no breakpoints and
an on-load pattern is the one thing entitled to arm it again. Successive
requests MERGE into the stored one rather than replacing it. Adding
`[call_count]` or `[call_time]` to a `[local]` pattern keeps the local scope and its match spec,
`pause` neither arms nor clears a class, and a later global request replaces
every breakpoint class at once, so `trace_info(on_load, Item)` reads back state
a single request cannot describe. The subject is not exotic: `eprof` and
`fprof` each install one beside their `{'_','_','_'}` wildcard, so a module
loaded inside a profiling window is in the profile because of it. Call-time
publication resets covered accumulators for enable, restart, and clear, while
pause retains readable counts. Successful module publication replaces the old
generation's time rows and cursors before installing deferred active rows.
Slot entry resets open cursor timestamps and slot exit charges elapsed execution,
so time spent parked or running another process is excluded. The same fast
gate counts installed paused patterns because their already-open return
cursors still receive these scheduling adjustments. Successful common call
admission advances count independently of process call tracing and time only
for the session's actual call association. The
existing return mark carries the previous instrumented MFA per session;
normal and tail returns restore it without adding another call count. The
process's existing selected-call nonce qualifies both the current cursor and
its previous invocation, preventing an older same-MFA frame from restoring a
reset or replaced cursor. A committed exception unwind consumes discarded marks in reverse before
truncating the actual frames. Profile scratch refusal leaves the completed
event preflight retained, so neither events nor profile entry replay. Meta
option admission and independent event execution remain unfinished.

That prune retracts a pattern, so it must run exactly once per generation that
becomes current, and never again for the same one. It is reached from the export
registry, which two seams could in principle both drive for a single load: the
interpreter's in-slot splice and the scheduler's registry publication. They do
not, because a scheduler-built process context always carries a code service, so
every `code:*` load traps to it and publishes through the registry alone; the
splice arms belong to the context that has no code service, which is also the
context with no slot-end reconciliation. One publication, one prune, on every
route. `a_pattern_armed_after_a_load_survives_the_slot_boundary` holds that
open: it arms a pattern after the load and keeps counting across a slot
boundary, over each `code:*` entry point plus a plain module-miss autoload. A
change that gave one load two publications would fail there rather than silently
disarming a live profiler.

`trace_info/2` on an `{M,F,A}` target answers with three states, not two.
`undefined` means there is no such function, `false` means it exists and carries
no breakpoint, and a value means it is armed. Existence spans two tables: some
loaded module defines the function (exported or private), or a native BIF
provides it. The second half is required because DREAM serves whole modules
natively without ever loading their `.beam`: `io:printable_range/0` is a NIF
stub, so it exists through the selected native registration. The item name is
validated before the function is looked up, so an unknown item raises `badarg`
whether or not the target exists.

Selected `trace_info/{2,3}` reads the same canonical session registries as
selected trace setters. PID requests use the existing ordered owner receipt
and return an immutable snapshot of flags, tracer identity, and weak session
identities. Dead local PIDs return `undefined`; foreign PIDs raise `badarg`.
The caller builds its result through the existing destination term transaction.
On-load and event match sources retain their existing semantic owners; an
`all` result can import sources from distinct owners in one transaction.
Rejected destination builds retry the retained snapshot without querying again.
Loaded private functions and native BIF registrations both establish MFA
existence. Live Port and `new_ports` queries read the original canonical
association or future default, with the untraced state when no row exists.
Port queries require exact VM port liveness. Port setter activation remains
held until all lifecycle producers and original Home removal fences compose.

Session-scoped tracing BIFs resolve only live custom sessions. Invalid terms
and destroyed handles raise `badarg` before they can touch legacy trace state;
`trace_session_destroy/1` separately recognizes an already-destroyed strong
handle and returns `false`. Destroy stages its boolean result before retiring
the session, so its selected dispatch row retains either that result or a
value-free validation exception across a caller destination retry.
Custom-session writes also refuse to lazily insert missing registry entries,
closing the teardown race at the write boundary.
The `trace/4` producer qualifies immutable session metadata and admits original
handle custody before upgrading. Its native cleanup source protects the handle
through early target or How projection errors, then the yielding seed retains
the same session through parsing and publication.
Trace-pattern option lists are validated in full before a registry write:
unknown entries, improper tails, malformed meta-tracer tuples, and conflicting
global and breakpoint scopes raise `badarg` on both legacy and custom sessions.

Some host facts are intentionally process-wide, including native code,
terminal ownership, host CPU topology, and monotonic identity sources. Moving
state behind `VmRegistries` is not a substitute for classifying its real
ownership.

A `prim_tty` handle names the descriptor it was built on as a value, not as a
raw descriptor number. `tty_create/1` accepts stdout or stderr as output and
uses stdin as input,
which is what lets the exit-path cooked-termios snapshot outlive the handle
that recorded it. The accessors are total: nothing substitutes a standard
stream for a descriptor it cannot otherwise name, so every `tcgetattr`,
`tcsetattr`, `poll`, and `tcgetwinsize` addresses the descriptor the handle
actually holds. `prim_tty:isatty/1` reports the syscall's three outcomes
(`true`, `false` for `ENOTTY` or `EINVAL`, and `ebadf` for any other errno)
and raises `badarg` for an argument that names no stream at all.
The selected `isatty/1` leaf keeps that three-way result. Selected
`tty_create/1` constructs the opaque handle in the caller destination for
`stdout` or `stderr`; pinned Unix OTP raises `badarg` for `stdin` or another
value. Selected `tty_is_open/2` validates that handle, then polls the named
standard descriptor for hangup, independent of the handle's output choice.
Selected `tty_window_size/1` queries input then output and discards zero
dimensions as the NIF does. On Unix, `tty_encoding/1` returns `utf8` without
inspecting its argument. Selected `tty_init/2` retains the termios captured at
resource creation. It checks that options are a map, validates the TTY
resource, then reads the `input` option in bounded slices. Other keys are
ignored, and any present value other than `raw` selects cooked mode. The scan
spends scheduling work without adding a body reduction. It
applies the pinned raw-mode mask or restores that original mode on a blocking
worker, then retries only destination installation of the saved reply. A
nonterminal raw init returns `{error,enotsup}`; a cooked init succeeds. The
selected `setlocale/1` refreshes libc LC_CTYPE on the existing VM-accounted
bounded blocking worker path. A successful UTF-8 codeset lookup returns
`true`; failed locale selection or another codeset returns `false`, matching
OTP's Unix locale-query branch. The width and printability NIFs serialize their libc
reads with that refresh, so a later locale change cannot race them.
Selected `write_nif/2` projects the flat binary iovec in bounded slices,
then writes from source-free bytes on one blocking worker. It validates the
resource first and retains OTP's `enif_inspect_iovec` group order: a malformed
later group raises `badarg` after earlier complete groups reach the fd.
The selected projection is limited to 32 MiB and 65,536 binary elements;
larger writes raise `system_limit` after any complete earlier groups. Its
saved worker reply is installed without replaying a host write on retry.
Selected `tty_select/2` retains the exact reader token as an owned role and
arms a one-shot readiness watcher after `ok` is installed. The wake message
imports that role with the TTY resource at the reader destination; OTP passes
the select token unchanged even when it is not a reference. Selected
`read_nif/3` validates the resource and unsigned 64-bit count in OTP order,
reads at most 1024 bytes on a dirty I/O worker, then installs the saved reply
before rearming readiness. Data and EAGAIN/EINTR rearm; EOF and hard errors do
not. A hard Unix read error returns `{error,{read,Errno}}`, matching the NIF.
Destination refusal retries the saved result without consuming input twice.
Selected `prim_tty:sizeof_wchar/0` installs the host C `wchar_t` width as a
scalar.
Selected `prim_tty:isprint/1` reads the host libc byte classification in the
same locale that the terminal NIF uses for width calculations.
Selected `prim_tty:wcwidth/1` reads the host libc column width and installs
either the scalar width or `{error, not_printable}` in the caller destination.
Selected `prim_tty:wcswidth/1` traverses the OTP byte iolist grammar in bounded
steps, groups complete native-endian `wchar_t` words, and calls host libc
`wcswidth`. It ignores a final one-to-three-byte fragment as the pinned NIF
does, but still validates every input byte after a NUL wide character.

Under the selected heap, the readiness watcher carries only the exact TTY
resource and reader token. It publishes a preserve-token
`OwnedMessageEnvelope`; the scheduler constructs
`{select, TTY, Token, ready_input}` inside the destination mailbox transaction
and applies the ordinary FIFO and wake rules.

Selected `setupterm_nif/0` replaces the process-wide ncurses `cur_term` on a
blocking worker. The selected numeric, flag, and string capability NIFs flatten
their nested byte iolist input in bounded slices before entering ncurses;
`tigetstr_nif/1` distinguishes an absent capability from an invalid name.
Selected `tinfo_nif/0` copies the host ncurses capability-name tables and builds
the metadata lists in the same reverse array order as the pinned C NIF.
Selected `tputs_nif/2` validates the nine-long argument list, then uses host
`tparm` and `tputs` under the same ncurses lock, including padding output.
Each host operation runs once; destination refusal retries its saved result.
The direct iolist input and expansion output have explicit 32 MiB and 64 MiB
limits, respectively, and raise `system_limit` at those bounds.
The numeric-only `tparm` entry rejects string-pointer directives with
`badarg` before host FFI, so a private caller cannot make ncurses dereference
an integer as a C string.

The selected process-pole exit path remains pending at its argument boundary
and is not admitted by the selected process table. Its future lexical row must
retain the exact `exit/2` reason and detach it under the caller's complete roots
before installing an opaque `ResidentSignalRoot`. It does not use a raw inbox,
`Term`, `OffHeapTerm`, or an inactive owned-signal precursor.

### BEAM environment

Each VM owns an `EnvStore`. `os:getenv`, `os:putenv`, and `os:unsetenv` read and
mutate that store without changing Rust's process environment. A VM created
from the host snapshots native `OsString` keys and values once; an embedder may
instead supply an empty or explicit environment.

Selected `os:getenv/1` reads that store through a lexical stateless BIF. It
accepts nested proper character lists as names, including `[]`, and raises
`badarg` for a binary, improper list, invalid Unicode scalar, NUL, or `=`.
A missing key returns `false`; a present value returns a charlist. On Unix,
native values that are not UTF-8 become a list of their bytes, matching the
existing OTP conversion contract. The selected callback builds the result in
the destination and retains no resident argument or result owner.
`os:getenv/2` uses the pinned OTP `os.erl` wrapper around that BIF, including
its default return and `badarg_with_info` error mapping.

Selected `os:putenv/2` and `os:unsetenv/1` parse nested proper character
lists through the same lexical walker. Names reject NUL and `=`; values
reject NUL but accept `=` and the empty list. Both validate before changing
the VM environment, and install the `true` result before the mutation. A
failed call leaves the store unchanged. The real BEAM differential covers
overwrite, removal, absent removal, invalid arguments, and readback.

Selected `os:env/0` snapshots the same VM store and builds its sorted list of
`{Key, Value}` charlist pairs in the caller's destination. On Unix, invalid
UTF-8 native keys or values become byte charlists. The pinned `os.erl`
`getenv/0` body consumes this NIF result to construct `"Key=Value"` strings.

Selected `os:type/0` and `os:version/0` return the host classification and
kernel version through lexical BIFs, building their tuples in the caller's
destination. OTP's `os.erl` bodies delegate to `erlang:system_info(os_type)`
and `erlang:system_info(os_version)`; the selected general system-info route
does not yet own these host keys, so these existing `os` BIF rows remain the
production provider. The version tuple uses the same `uname` parser as the
previous callback.
Selected `os:timestamp/0` builds the VM clock in the caller-owned tuple;
`os:getpid/0` builds the host process identifier as a decimal charlist.

Selected `os:set_signal/2` validates the handler before the signal and
installs its destination terminal before changing VM-owned delivery. Invalid
handlers retain OTP's `badopt` error-info cause. Unix signal availability
follows the platform, including BSD-only `siginfo`; Windows raises `badarg`
after handler validation. `handle` forwards the signal to `erl_signal_server`.
`ignore` keeps a VM-owned watcher armed with server delivery off, so the signal
is consumed rather than applying its default action. `default` stops forwarding
and disarms the watcher unless a native subscriber remains, restoring the
signal's OS default action via a coordinated `signal-hook` conditional default
handler once all VMs have disarmed it. The raw owning-term callbacks are deleted. The
existing real BEAM error-info and interactive job-control differentials cover
validation and the live watcher-to-scheduler delivery path.

Port-spawned children begin with the VM snapshot and then apply per-port
overrides. This keeps child behavior consistent with BEAM environment changes
without using process-global `set_var` in a multi-VM host.

The pinned `os.erl` BEAM bodies own `os:cmd/1,2`. They validate command
chardata and use the selected port open, command, monitor, and receive path
to run the shell and frame its output. The `os:cmd/2` wrapper accepts
`max_size` and `exception_on_failure` and ignores unknown option keys as OTP
does. Real BEAM differentials cover deep commands, validation order, output
framing, and caller and child lifecycle. Port-open errors retain their
private OTP result atoms before the public wrapper raises them.

## Stateful zlib streams

The selected private `zlib:open_nif/0` and `close_nif/1` leaves admit the
preloaded `zlib.erl` resource lifetime through its NIF loader. The resource
records the caller as controller; close checks that controller and commits the
closed state only after its `ok` result is installed. Selected
`set_controller_nif/2` accepts a VM-local PID without requiring a live process
and changes the owner only after `ok` installs, including for a closed stream.
`deflateInit_nif/6`
validates the wrapper's numeric options and prepares the live zlib stream
before its state commit. Selected `enqueue_nif/2` consumes the wrapper's
iovec in bounded slices and queues source-free bytes only after its `ok`
result installs. Selected `deflate_nif/4` consumes that queue in bounded
libz steps and retains its completed reply across destination refusal.
Selected stash, inflate, and end leaves hold their resource state and exact
terminal across refusal. Together these private leaves run the preloaded
`zlib.erl` one-shot `compress`, `uncompress`, `zip`, `unzip`, `gzip`, and
`gunzip` wrappers. The same private leaves own the public streaming wrappers
through the pinned preloaded BEAM code. The compression differential compares
whole deflate result terms, preserving the public iolist shape, and checks
`data_error` for corrupt uncompress/unzip input, `already_initialized` on
repeated inflate initialization, and all members of concatenated gzip input. The raw public callbacks, flate2
decoder state, and direct-only callback tests are deleted.
Selected `deflateReset_nif/1` and `inflateReset_nif/1` reset the live codecs,
clear queued input and progress stash, and retain each libz result for retry.
The preloaded reset wrappers replace their raw public callbacks.
Selected `deflateParams_nif/3` changes the live stream after the wrapper's
sync flush and retains the libz status across refusal. The wrapper saves the
flush progress for the next deflate call, and its raw callback is deleted.
Selected `inflateGetDictionary_nif/1` reads the live libz decoder window,
including bytes produced after a partial decode, and replaces the raw public
callback. The pinned `zlib.erl` wrapper handles unsupported host versions.
Selected `deflateSetDictionary_nif/2` and `inflateSetDictionary_nif/2` copy
arbitrary nested iodata in bounded slices, then call libz once and retain
the exact checksum, `ok`, or error across destination refusal. The public
preloaded wrappers replace the raw dictionary callbacks.

Zlib resources retain their encoder or decoder across BIF calls. Consumption
must be calculated from each call's `total_in` delta; cumulative counters
cannot be compared directly with the current chunk. Unconsumed bytes remain in
the resource for empty drain calls and dictionary recovery.

`inflate/3` reads its `Options` after the stream work, matching the wrapper's
evaluation order, so a stream failure is reported ahead of a malformed option
list. `Options` must be a proper list; unrecognised entries are skipped, and
`{exception_on_need_dict, false}` returns `{need_dictionary, Adler32, []}` as a
value instead of raising it. A non-boolean value for that option reaches the
wrapper's `case` and raises `{case_clause, Value}`.

Inflate modes distinguish raw, zlib, gzip, and wrapper auto-detection.
Auto-detection waits for two header bytes, selects gzip for `1f 8b`, and lets
the zlib decoder validate other headers. `inflateReset/1` and reset-on-EOS
return an auto stream to the undecided state. OTP's `safeInflate/2` `finished`
tag means the current input queue was drained; it does not necessarily mean the
compressed stream reached EOS.

The native tests exercise fragmented headers, resets, dictionaries, reused
streams, and incomplete endings. `dream_compression_pkg_diff` compares the
one-shot BEAM wrappers with pinned OTP, including byte-exact zlib, raw deflate,
and gzip output. `dream_file_compressed_diff` compares streaming state machines,
including gzip and zlib reuse on one auto-detect resource.

Argument rejection follows `zlib.erl`'s `arg_*/1` family, not `badarg`. Each of
`arg_level`, `arg_method`, `arg_bitsz`, `arg_mem`, `arg_strategy`, `arg_flush`,
and `arg_eos_behavior` is total: its catch-all clause raises a descriptor atom
(`bad_compression_level`, `bad_compression_method`, `bad_windowbits`,
`bad_memlevel`, `bad_compression_strategy`, `bad_flush_mode`,
`bad_eos_behavior`) naming the offending option, and a non-atom is not a
special case: it reaches the same clause an unrecognised atom does.
`deflateInit/6` validates in the wrapper's argument order, so the first invalid
option is the one that names itself.

`MemLevel` is forwarded to `deflateInit2`, not just validated. It selects
zlib's internal hash-table size and therefore changes the compressed bytes;
`tests/oracles/zlib_memlevel.txt` pins OTP's output at each of the nine legal
levels.

## Regular expressions

Each VM binds a weak compiled-regex recovery service to its canonical identity
domain. A typed payload owns the program and its exact reference identity;
serialized bytes retain neither. Recovery validates the complete canonical
reference, and consumers must also validate payload type, shell identity, and
the owning VM registry. Final retirement removes the weak association before
destroying the program outside the registry lock. Selected `compile`, `import`, `run`, `internal_run`, and
`inspect` providers use this single authority. The actual pinned OTP BEAM
`replace` and `split` wrappers reach those providers through ordinary call and
apply resolution; there are no native replacement wrappers or reference-word
lookup tables.

Global `run` transfers the native invocation to the loaded `re:grun/3` export
after option and pattern admission. Compiled inputs preserve the original MP
and `{Options, false}`. Source inputs compile once through the existing worker,
publish the same VM-local MP, and preserve `{Options, NeedClean, OriginalRE}`.
The real helper owns global recursion, zero-length progress, capture rewriting
and the public `re:run` error frame. Each `internal_run` performs one primitive
match. Production engines do not retain a second global walker; their raw
adapter oracle keeps its reference walker only under test configuration.
Single-match scan receipts begin at the actual requested offset, so a later
global step does not charge the already-scanned subject prefix again. Binary
subjects with large aligned windows retain their qualified immutable backing
through the worker and capture builder. Short binaries, unaligned binary
views, and iodata use the existing bounded conversion buffer. Repeated helper
calls do not recopy a large aligned binary subject. Run and
internal-run entries use the ordinary one-call baseline from OTP's light-BIF
dispatch. Private projection, input conversion and result-build slices retain
their existing physical bounds and cooperative yields, with no added body
reduction receipt. A full private quantum surrenders the remaining physical
slot through `BudgetExhausted`, including when its logical receipt is zero.
OTP `erl_bif_re.c::re_run` bills only consumed matcher loops
before `build_exec_return`; the existing backend scan estimate remains its
separate engine receipt. The loaded helper bills its own BEAM instructions.

Compiled patterns retain match-time `anchored`, offset, `notbol`, and `noteol`
behavior. Compiled anchoring applies at each requested search offset rather
than adding an absolute subject-start assertion; a user-written `\A` keeps
its absolute meaning. Native `\G` checks the original candidate position,
before `\K` can reset the reported capture start. The PCRE2 guard skips this
assertion inside recursive calls and preserves leading start directives.
Runtime newline and BSR settings must agree with the
compiled pattern; a conflicting convention or compile-only option raises
`badarg`.
Nonempty retries use the engines' native match rejection, so an empty first
alternative does not hide a nonempty alternative at the same position.
`notempty_atstart` permits later empty matches while `notempty` rejects all
empty matches. The Rust backend caches its native nonempty builder variant;
the optional PCRE2 backend uses the native `(*NOTEMPTY)` start directive.
The CLI regex differential compares these accepted and refused paths against
pinned OTP, including anchored global continuations.

Regex worker admission uses the VM-accounted native trap blocking authority,
including its bounded worker fallback on plain scheduler threads. Saturation
returns the exact prepared job to the original yielding continuation before
any engine execution. Accepted jobs execute once and retain the original
resume result and cancellation protocol; no entered Tokio runtime is required.

Input projections advance bounded retained cursors in the existing yielding
holder. Nested iodata grows the holder's root slab fallibly rather than imposing
a depth cap. Byte mode maps each original byte to a Latin-1 scalar even when
the bytes form UTF-8; Unicode mode accepts Unicode scalars and valid UTF-8
binary segments. Captured indexes remain offsets into the original bytes. Subject conversion follows the
MP Unicode metadata independently of the compiled program's actual mode.
Unicode list captures preserve OTP's valid-prefix and unconverted-suffix
`error` or `incomplete` tuples when an edited MP captures partial scalars.
The optional PCRE2 adapter restores original pattern bytes from the selected
Latin-1 projection, and accepted leading UTF/newline directives retain their
compiled metadata. Directives unsupported by the default backend continue to
produce its explicit compile error or `badarg`.

Edited capture-count metadata follows `erl_bif_re.c`'s scalar `int`/u32
conversion and `pcre2_match_data.c`'s ovector clamp. A match whose highest
participating capture exceeds that vector returns `nomatch` on both engines.
The internal wrapper entry validates its boolean before pattern projection
and shares public run option admission. Named-capture atom copies charge their
UTF-8 bytes before advancing the option cursor.
The host worker retains the whole typed payload and returns plain capture
spans, names, or compile errors. The same parked holder resumes bounded list
and fixed-shape result construction. Resource retries preserve its cursor,
DTO, and payload without resubmitting the engine; cancellation drops the
retained result through the existing parked destination. Public selected
providers require the host runtime for worker execution.

Portable exports use the pinned `re-PCRE2` header with an unsupported
encoding version, retaining the original source and compile options. OTP
ignores the encoded field for that version and recompiles the source. The
crossed real-BEAM literal control qualifies both engine directions.

Import checks the tag, binary header length and title before source or option
conversion. Unknown versions ignore the encoded field and require a bitstring
source. Version 1 requires an encoded binary and a matching CRC before
compilation. The checksum cursor advances over bounded windows rooted in the
same yielding holder, preserving its offset across scheduler slices. Extra
header bytes are accepted. These checks retain the original result builder
and do not introduce a serialized-program decoder.

Version-1 exported patterns still recover their program by compiling the
original-source and original-options fields after header and CRC admission.
OTP instead executes the serialized program when decoding succeeds, ignoring
edits to those fallback fields. A control using the same OTP-exported bytes
for a caseless pattern demonstrates this difference for both edited source and
edited options. Portable unknown-version export headers do not close that
import obligation. The optional `c-pcre2` backend owns a safe
`pcre2::bytes::Regex`. Its current wrapper exposes neither deserialization nor
adoption of decoded code; the internal code owner and its constructor are
private. Raw `pcre2-sys` decoding returns a code pointer without a byte-length
argument and cannot populate that safe owner. Exact imported-program execution
therefore needs a safe owned-code API and its format, metadata and destruction
contract, rather than treating checksum validation as program recovery. The
optional backend alone does not remove this limitation.

The default backend uses safe Rust. The `c-pcre2` feature selects PCRE2 for
constructs the default backend cannot represent faithfully, including
recursive patterns, subroutine calls, duplicate names, grapheme clusters, and
several newline modes. The high-level `pcre2` crate contains the FFI.

Run both regex differential suites when changing this surface. Do not silently
translate an unsupported option into a nearby behavior; results and exception
shapes must remain comparable with the pinned OTP build.

## FFI and safety

Safe Rust is the default. The zlib and terminal paths use narrowly scoped
necessary FFI under ADR 0021:

- `zlib_deflate_ffi` holds a live `libz-sys::z_stream` so
  `zlib:deflateParams/3` can change a stream without breaking continuity. The
  safe flate2 API cannot provide that operation with OTP-compatible bytes.
- `zlib_inflate_ffi` holds a live `libz-sys::z_stream` for OTP's exact
  `inflateInit2` window and framing modes, including the minimum window and
  automatic gzip/zlib detection. Its bounded step clears borrowed input and
  output pointers after every call.
- `wcwidth_ffi` calls the host libc `wcwidth(3)` and locale setup used by OTP's
  terminal code. Pure Unicode width tables do not match the host libc contract.
- `display_string_ffi` lends one initialized byte to the host TIOCSTI ioctl.
  std, socket2, rustix 1.1, and the existing nix dependency expose no safe
  wrapper for this exact operation. The safe `File` owner opens and closes the
  terminal; the isolated FFI loan lasts only until the syscall returns. This
  reproduces OTP `bif.c::display_string_2`, not a swappable algorithm or speed
  optimization.

The crate uses `unsafe_code = "deny"`; only those audited modules may open a
local `allow(unsafe_code)`.

## Focused native-boundary observation

The nondefault `test-observability` feature lets a maintainer join one exact
external BEAM callsite to successful phases inside `counters:add/3`. The body
records tuple shape, backend tag, reference-shell validation, counters-payload
downcast, MagicRef identity validation, index, increment, atomic update, and
cached `ok` construction only after each phase succeeds. Attribution is still
owned by the exact callsite scope entered by the interpreter, so other counters
operations and direct Rust dispatches cannot contribute to a selected site.

The feature forwards the process-wide observer from `dreamvm-native-code`, a
lower-layer diagnostic owner. Default builds omit the optional dependency and
all recording calls. These counters establish route and phase evidence for
focused probes; they are not a production telemetry API or a benchmark timing
subject.

## Dependency boundaries

This crate depends on term, error, process, resource, timer, GC, ETF,
trace, loader, and BIF-trait crates below it. `dreamvm-interp` depends on this
crate and owns bytecode-level interception and scheduler composition; the edge
must not point back upward.

Subsystem behavior should remain in its lower owner when one exists:

- portable identities come from `erly-symbols`;
- external-term encoding comes from `dreamvm-etf` and `erly-etf`;
- process and signal semantics come from `dreamvm-process`;
- files and ports are owned by `dreamvm-bif-file` and `dreamvm-port`;
- exact native-boundary selector and event vocabulary comes from the optional
  lower-layer `dreamvm-native-code` observer;
- trace registry data comes from `dreamvm-trace`, while match-spec compilation
  and evaluation come from `dreamvm-ets`;
- host async and accounting services come from `dreamvm-resources`.

`dreamvm-bif-erlang` adapts those services to BEAM-visible BIF contracts. It
should not fork their identity or lifecycle types.

The scalar `{silent, Bool}` match action uses one original session-row
operation for call and send consumers. It validates the captured session and
provider generation, reserves publication before effects, and qualifies the
same immutable tracer association under the original write guard. The caller
publishes its admitted result and canonical PCB aggregate before that guard
publishes the session row. Nonboolean arguments remain the original true
no-op. Storage refusal leaves the action uninvoked; publication never replays
an accepted action. Event consumers reread that session's silent flag after
the program before deciding whether to publish the current event.

Every public and internal `trace_pattern` entry point obtains the installed
trace-dialect validator through `ResidentOps`. As in OTP, it validates options
first and selects Call, Send, or Receive from the raw subject before validating
that subject's MFA shape. Invalid options retain the `badopt` cause; invalid
match-spec sources retain `match_spec`. Only the exact atoms `send` and
`receive` select the event dialects. Their `pause` and `restart` sources raise `badarg` before
publication, as in OTP `erl_bif_trace.c`; those operations remain valid for
function profiling. Tuples containing module atoms named `$event$` or `$on_load$`
remain ordinary MFA subjects. A typed subject then controls publication, so
those legal module names cannot collide with an event or on-load slot. MFA
wildcards must form a suffix: `{M,F,'_'}`, `{M,'_','_'}`, and
`{'_','_','_'}` are valid, while a concrete slot after `_` is `badarg`. The
arity slot accepts any small integer; values outside loaded-function arities
match nothing and leave trace state unchanged.
Nonempty source is compiled before subject validation and before any MFA,
event, or on-load pattern can mutate the trace registry. Malformed or
target-forbidden source raises `badarg`; DREAM's native-stack compilation bound
raises `system_limit` and leaves the prior pattern unchanged. After successful
compilation, a nonempty source paired only with `call_count`, `call_time`, or
`call_memory` raises `badarg` with the OTP `call_count` cause before subject
validation. The `true` and `[]` short forms remain legal for profile-only
flags. Adding `local` or `meta` selects the corresponding ordinary-call or
distinct meta match-pattern surface alongside the requested profile
breakpoint; set, pause, restart, and clear operations publish both selected
records atomically. A meta record never activates the ordinary call surface.
Global and local ordinary patterns are also independent surfaces. Global
`false` preserves a local pattern, while local, meta, and profile `false`
operations preserve a global pattern. Activating any breakpoint surface
clears the selected functions' global pattern, including `pause` and
`restart` when the requested profile class is absent. A global `pause` or
`restart` without breakpoint flags installs global tracing just like `true`.
Activating a global pattern clears local, meta, and profile breakpoints.
Wildcard publication replaces each matched function's earlier exact ordinary
row as well as the wildcard row, preserving unrelated functions.
Profile state follows OTP's per-function wildcard coverage. Clearing or
pausing one concrete MFA under a broader active profile wildcard affects only
that MFA; sibling functions remain active. This applies independently to
`call_count`, `call_time`, and `call_memory`.
`pause` and `restart` follow OTP's shared per-function breakpoint. On a
function with no local, meta, or profile breakpoint in the session, they
install nothing and only report the match count. On a function that already
carries any of those classes, a `pause` or `restart` of an absent profile
class materializes it as an ACTIVE zeroed breakpoint, exactly as
`set_function_break` falls through to fresh initialization with the class's
always-active install flags. Within one call the ordinary surfaces publish
before the profile classes, so `pause` with `[local, call_count]` on a fresh
function installs the local pattern and then an active counter. Wildcard
`pause` and `restart` apply this rule per covered function.
A successful `trace_pattern` publication also runs the runtime-installed code
barrier so native code compiled before the mutation re-validates at its next
guarded external call, mirroring OTP's scheduled breakpoint code barrier.
Meta breakpoints execute independently of ordinary process call flags. Their
status and call-enabled probes precede match evaluation; the accepted callback
cohort remains pinned through match actions and final emission. Armed meta
return and exception frames retain their explicit tracer and fixed timestamp
flags independently of ordinary silent flags and later breakpoint mutation.
Publication qualifies the retained code permission, and on-load replay carries the same
separate meta source and tracer. Callback removal clears tracer authority while
preserving the breakpoint and match source: `trace_info(MFA, meta)` returns
`{meta, []}` until an explicit pattern removal. Detached State, callback cohorts,
and displaced programs retire through the existing postlease cleanup owner.
Custom meta callbacks use the mandatory `enabled/3` and `trace/5` surface. This
contract does not claim the optional meta callback ABI exercised differently by
OTP's call probe.

Return and exception marks retain the original route, provider generation,
callee identity and timestamp mode, not the call-entry clock value. Every
terminal constructor samples its actual return or exception event using that
captured mode. The scheduler's unpublished process-tracer preparation chooses
the final event time without replaying entry or terminal work.

The selected call-trace surface uses explicit `VmRegistries` and the scoped
native-call parser. Exact process changes publish session membership and the
aggregate PCB event gate together under the target owner's transaction, then
acknowledge through its original typed signal. Exact Port changes retain their
original Home FIFO. An exact Port disable accepts recognized masks including
all, even when they contain event classes whose enable is still held. Complete
option parsing, How and cpu_timestamp validation still precede publication;
this clear does not enable a new event producer or a bulk Port domain.
Per-session membership and typed destinations reside in
`SessionMap`; module state and code admission retire after the original owner
loan. Relaxed counters on `VmRegistries` (`sessions_with_patterns`,
`sessions_with_meta_patterns`, and profiling counters) gate interpreter
dispatch, allowing untraced calls to bypass trace registry reads without lock
contention.

Session `erts_internal:trace/4` and legacy `erts_internal:trace/3` accept the
`processes`, `existing_processes`, `ports`, `existing_ports`, `all`,
`existing`, `new`, `new_processes`, and `new_ports` domains reached by
`erlang:trace/3`, `trace:process/4`, and `trace:port/4`. Complete option and
tracer-module validation precedes the original lifecycle reservation; port
targets validate that only port-tracee flags are passed. Installed home grants
visit canonical physical seats and open ports with bounded target probes; a live
unequal old tracer is a skipped conflict rather than a bulk error or count.
Equal compound module state and old trace_status callbacks retain the ordinary
exact-target preparation. Future defaults publish atomically upon completion of
the domain walk (`processes`, `ports`, `all`, and `new`), while existing-only
targets (`existing_processes`, `existing_ports`, `existing`) leave them intact.
Exact and future-only controls keep their existing selected owners. Selected `trace_pattern` compiles
nonempty source through one process-owned cohort detach and the owned ETS
compiler, then publishes it only when the program is the live rootless
local-call subset. Public `erlang:trace_pattern/3` runs the pinned BEAM
wrapper before entering the selected internal source owner. The
two-argument public entry retains its direct selected route. Both share the
same compiler and publication protocol; their old owning-term callbacks are
retired. The source remains in the complete
scheduler root inventory through allocation retry and collection. Generation
conflicts return the unpublished program intact for a same-instruction
retry. The resulting
breakpoint applies uniformly to labelled BEAM entry, local and external fun,
higher-order callback, dynamic apply, native BIF, process BIF, and interpreter
intercept routes. Exact export lookup rejects a missing target before holder or
registry mutation; a matched route publishes through the scheduler before any
callee body, stack, or instruction-pointer effect becomes visible.

`erts_internal:ets_info_binary/1` is owned by the pinned OTP BEAM module.
Its native override is removed so the table walk can execute. That body
calls `ets_super_user/1`, `ets_lookup_binary_info/2`, and
`ets:safe_fixtable/2`. The selected `ets_super_user/1` leaf retains a
caller-local access flag through the interpreter's ETS settlement. The keyed
binary-info lookup now observes only the exact key's version-bound objects
through the selected resident cursor. The obsolete raw super-user no-op and
empty-list binary-info callbacks are removed; their direct tests no longer
claim those responses. Table fixation still needs a selected leaf.

## Current limitations

- Distribution BIFs can queue connect, disconnect, node-flag,
  `net_kernel:start`, and restartable `net_kernel:stop` requests, but a higher
  runtime driver must service them.
  Embedded `VmConfig` does not install that driver yet.
- Terminal behavior depends on Unix file descriptors, termios, terminfo, and
  the host libc width tables. Non-interactive streams follow the corresponding
  OTP error or no-op behavior.
- Several observability values describe DREAM's runtime rather than copying
  C BEAM's internal byte counts. Their public shapes and state transitions must
  match even when implementation-specific numeric values differ.
- Nonempty send and receive event match specs are validated, stored, and
  returned by `trace_info`, but event emission currently consults only the
  slot's on/off state. Applying the retained match spec to each message remains
  an execution gap.
- The default regex backend cannot execute the PCRE2-only constructs named
  above; builds that need those constructs enable `c-pcre2`.
- Pinned OTP 29.0.5 returns `{match,[{2,1}]}` for a pattern `b` compiled
  with `firstline` and run against `<<"a\nb">>` with `{offset,2}`. The DREAM
  probe for that unanchored call has not run. Source inspection finds an
  absolute newline lookbehind in the Rust backend, while pinned
  `pcre2_match.c` limits candidate starts through the first newline following
  the requested offset, including a start at that newline. Moving this
  restriction into a shared adapter must preserve the original candidate
  position even when `\K` changes the reported capture start. Anchored calls
  suppress FIRSTLINE through the existing compiled-variant cache.
- The Rust engine's native nonempty option checks consumed bytes against the
  original attempt start. Pinned PCRE2 instead checks emptiness after `\K`
  resets the reported start. Source inspection therefore identifies a possible
  empty-after-`\K` discrepancy in nonempty modes; the corresponding DREAM
  differential has not run. Candidate anchoring does not qualify that separate
  engine behavior.

Confirmed parity defects are fixed immediately. Cross-cutting unfinished work
belongs in the [backlog](../process/backlog.md), not in a per-release diary in
this scope page.

## Scheduler continuation boundary

At the selected pole, each continuation below is admitted by a canonical
`NativeCall` and `BifArgs` stateless registration. The entry returns a
`YieldingBifStart`; the interpreter then mints the declared argument roots and
the scheduler alone resumes the continuation through `YieldingResumeContext`.
The entry never projects a raw `Term`. `crc32/2` is the sole scalar preflight:
it projects the previous unsigned checksum from argument zero before the
iodata root is admitted, preserving the up-front `badarg` contract.

The selected `erts_internal:cmp_term/2` row uses the borrowed synchronous
order kernel and returns a signed scalar. It requests exact total order. For maps, that relation follows the comparison-operator
order rather than pinned OTP's atom-index-dependent exact FlatMap shortcut;
the term scope and upstream footgun record the deliberate exception.

The selected `binary:longest_common_prefix/1`,
`binary:longest_common_suffix/1`, and `binary:join/2` continuations retain only
opaque resident root IDs and host-owned lengths, offsets, or output bytes.
Longest-common comparison lends paired windows through the destination scope;
join reserves its host output and then lends each bounded source window into
the append callback. Binary-to-list retains its bounded copy API. Completed
join parts release their resident roots immediately, which bounds occupied
slab roots independently of the input list length.
The one-element `binary:join/2` path returns its original resident binary root
instead of rebuilding an equal value.

`erlang:binary_to_list/1` follows OTP's explicit C continuation. It retains the
source binary and partial list as its two GC roots, builds from the end, and
processes at most `(reds_left + 1) * 256` bytes per activation. A full
4,000-reduction context therefore processes 1,024,256 bytes and charges 4,001
reductions before yielding. Direct tests pin that exact boundary, root count,
per-slice charge, and byte order; the real `.beam` fixture pins sibling
interleaving, tail-position completion, and the up-front `badarg` shape.
Binary contents have no content-dependent late-error path: OTP rejects a
non-bitstring or non-byte-aligned bitstring before continuation state exists.
Under the selected heap, those roots are opaque resident IDs. Each slice lends
its bounded source window to one HRTB build callback, consumes the bytes in
reverse into cons nodes rooted at the retained accumulator, ends the loan, and
atomically installs that prepared plan back into the same root. The remaining
byte cursor changes only after installation succeeds. An unavailable window,
projection failure, plan rejection, or destination rejection therefore leaves
both the accumulator and cursor ready for an exact retry, without a temporary
byte vector.

Selected `erlang:binary_to_list/3` uses that same continuation with a checked
one-based inclusive range. It validates both unsigned indices and byte
alignment before retaining the source, then stops the reverse cursor at the
first included byte. OTP's `binary:bin_to_list/2,3` BEAM bodies call it, so
their old native callbacks are inverse-only.

`erlang:crc32/1,2` likewise follows OTP's checksum budget: ten bytes consume
one reduction and an activation processes at most 40,000 bytes. Its
checksum-specific continuation retains the unvisited iodata terms and any
partially consumed binary as GC roots without copying the binary. Runs of byte
list elements are staged in a small fixed buffer and flushed before binary
segments or scheduler boundaries, preserving iodata order without a hasher
call per byte. Under the selected heap, each binary cursor lends its next
bounded window directly to `crc32fast` through the destination scope. The
continuation retains only an opaque root ID and scalar cursor state, with no
temporary byte vector. A malformed tail is reported only when traversal reaches it,
including after an earlier slice has yielded. The source keeps the existing
explicit descriptor baseline of 10 while the continuation owns byte-work
charges; whether that baseline should change is a separate policy review.
Direct selected tests pin the binary slice boundary and retained cursor. The
real fixture compares flat, nested, seeded, late-error, and one-scheduler
sibling-progress observations against pinned C BEAM.
The selected continuation keeps its traversal stack as opaque root IDs, stages
only host bytes, and classifies an improper byte tail through the resident
small-integer projection.
Selected `erlang:adler32/1,2` uses this same rooted iodata traversal and
10-byte reduction budget, as OTP's `do_chksum` does for both algorithms. Its
state is the scalar Adler accumulator; the continuation validates a `/2`
seed as an unsigned 32-bit integer before retaining the data root. The old
owning-term callbacks are removed.
Selected `erlang:md5/1`, `md5_update/2`, and `md5_final/1` share the rooted
iodata traversal and return destination-owned binaries. The MD5 walker admits
four bytes per remaining reduction, up to a 64-byte-aligned slice, and charges
the processed byte count as OTP's `erl_bif_chksum.c` does. `md5_init/0` and
`md5_update/2` expose OTP's native-endian `erts_md5_state` field layout through
a safe byte codec. The typed parser validates the public context binary before
hashing or finalization. Nested list boundaries flush byte runs before entering
and after leaving the nested list, matching OTP's separate MD5 update calls;
this matters because the unused bytes of the returned state binary are
observable. The checksum module imports no owning `Term` or raw
exception type. Its old iodata flattener, CRC continuation, and direct callback
tests are removed.

`erlang:length/1` follows OTP's `erts_trapping_length_1` and the `i_length`
opcode pair. It retains the same three values OTP keeps live across a slice
(the unvisited remainder, the count, and the original argument) and walks at
most 16 cells per reduction. The original argument is kept for one reason, the
same reason OTP keeps `reg[live+2]`: a non-`[]` final tail raises `badarg`
naming the whole original list, and a walk that has already yielded no longer
has it any other way, so the continuation stamps the
`{erlang, length, [List]}` top frame and its EEP-54 `error_info` itself. A list
of exactly one slice's length completes in that slice, matching OTP's
classify-after-the-loop shape.
The selected continuation retains the original and cursor roots while keeping
the running count as a host scalar. It probes an exact slice boundary through a
temporary retained root, so classifying the next cons neither advances the
cursor nor charges an extra cell.
Dynamic and native calls retain OTP's private `erlang:length/3` trap identity
after a yielded slice. The original public `length/1` identity and argument
remain authoritative for exceptions. Inline opcode admissions retain their
caller in running traces, and a call that completes before trapping does not
publish a private trap identity.

Compiled `length/1` is a `gc_bif`, not a call, so this depends on the
interpreter carrying an opcode's destination register and failure label through
the park; see the `dreamvm-interp` scope document. The declared descriptor cost
is zero and the continuation charges `count / 16` cumulatively, so a list of
length N is still charged exactly `N / 16` however many slices it took, and the
spine is walked once rather than once to price the call and once to answer it.

Selected `erlang:'++'/2` retains the original left root, a left cursor, the
right root, and a private reversed accumulator. It validates the left spine
in bounded slices and builds bounded chunks through the resident destination.
When the right side is nil, the entry synchronously checks whether the left
argument is a singleton proper list and returns its original root if so. This
one-cell probe stays below the continuation's 32-cells-per-reduction nil-RHS
debit. Multi-cell, improper, or declined projections select the existing
continuation before terminal installation.
An empty left side returns the right root even when the right side is not a
list; an empty right side returns the original left root after full proper-list
validation. A nonempty proper left side copies only its cells and may return
an improper list when the right side is not a list. An improper left side
raises `badarg`, including when the malformed tail is found in a later slice.
OTP's `erl_bif_lists.c` charges 32 cells per reduction for the empty-right
validation path. The copying path charges 60 cells per reduction while using
free young-heap words and 40 cells per reduction on its allocation path. The
selected continuation currently charges the former copying rate; its yielding
destination has no heap free-word query, so the allocation-path charge remains
a correctness gap before this provider can be accepted as BEAM-compatible.

Selected `erlang:'--'/2` and its `erlang:subtract/2` alias validate proper
list spines and remove first exact occurrences while preserving left order.
The thresholds and body bills follow OTP 29.0.5 `erl_bif_lists.c`: separate
length phases charge 32 cells per reduction; a nonempty LHS of at most 16
streams the RHS without a length pass, charging 16 surviving-element checks
per reduction and validating the tail even after every removal succeeds.
Larger LHS with RHS of at most 16 uses backward candidate search and
swap-removal, charging the remaining RHS count per processed LHS cell at the
same divisor. Larger operands use privately bounded merge sort, grouped
multiplicities and binary search. Every raw RHS insertion, including a
duplicate, counts toward the divisor of 16; the sweep charges eight processed
cells per reduction. The last removal returns before adding a sweep check and
reuses the validated original LHS suffix, building only the kept prefix.

Exact comparison uses the synchronous retained-root authority; sorting,
comparison depth and result construction add no traversal bill. One logical
OTP invocation retains its actual initial allowance and phase count through
private 128-work slices, collection refresh and allocation retries. Phase
completion settles its floor and discards its fraction; a genuine budget
exhaustion alone admits a fresh actual allowance. A malformed length tail
discards that invocation's unsettled length work before raising `badarg`.
The authored light-BIF call owns entry accounting. The existing allocation,
build and root-inventory retry path yields without fabricating a public debit;
the scheduler's private floor remains separate from OTP accounting. Popped
heads remain rooted before fallible comparisons; result chunks publish before
source roots retire. The separately registered `lists:subtract/2` provider is
owned by `dreamvm-bif-lists` and does not use this continuation.
The real subtraction oracle includes independently inserted nested maps above
the small-map boundary under equal compound keys. Its large-operand case pins
duplicate multiplicity, first-occurrence order and exact integer/float keys
while the original receiver probes separately establish suffix identity.

The selected `erts_internal:list_to_integer/2` provider retains only its
resident list cursor and base root. It implements OTP's private reply protocol:
`{Small, Rest}`, `big`, `no_integer`, `not_a_list`, or `badarg`. The real
`erlang:list_to_integer/{1,2}` BEAM wrappers consume those replies, so their
`error_info` and large-integer fallback remain authoritative. Their older
direct Term callbacks have been deleted. The resident continuation scans
leading zeroes to a terminal in one invocation and retains
one list root before advancing past a candidate digit, preserving the exact
unconsumed tail in `{Small, Rest}` without rebuilding it. It uses OTP's 64-bit
`digits_per_small` table from `erts/emulator/beam/big.c`.
The BIF descriptor charges the same one baseline reduction as OTP's
`call_bif` path, and the continuation adds none. OTP's C zero-skip loop does
not trap, so this provider does not introduce a sibling interleaving point on
a long valid leading-zero input.

Selected `erts_internal:binary_to_integer/2` returns OTP's private
`integer | big | badarg` value protocol. The real `erlang:binary_to_integer/1,2`
BEAM wrappers own the large-integer fallback and public exception; their old
direct Term callbacks and byte parser have been deleted. A retained
binary root is read in bounded byte windows, including byte-length binary
views with an unaligned backing bit offset. The parser skips leading zeroes
and checks the significant length before validating a later digit, as in
`erts/emulator/beam/big.c::chars_to_integer`. Once parsing reaches a result,
the continuation retains that scalar reply while preparing and publishing the
destination term, so allocation and root-inventory refusals retry publication
without scanning the binary again.

Selected `erlang:binary_to_float/1` borrows only whole-byte bitstrings. Its
parser accepts OTP's dot and comma radix spellings and the C-string prefix
before an embedded NUL, then installs a finite float in the destination.
Malformed input, empty binaries, partial bitstrings, and non-binaries raise
`badarg`; the raw owning-Term callback has been deleted.

Selected `erlang:list_to_float/1` validates the entire proper byte list before
parsing its C-string prefix. It accepts OTP's dot and comma radix spellings,
including signed zero and exponent forms. Malformed lists and nonlists raise
`badarg`; the raw owning-Term callback has been deleted.

Selected `string:list_to_float/1` retains its advancing list cursor and the
original exponent-marker cons for rollback. The parser stores only numeric
prefix bytes and scalar state; successful replies join the exact unconsumed
suffix root into `{Float, Rest}`, including improper tails and noncharacter
heads. It accepts comma and dot radix spellings and returns error tuples for
invalid prefixes or nonlist arguments. Allocation and root-inventory refusals
retain the pending head, original cons, or completed reply for publication
retry. The normal scan does not introduce an interleaving point or add a
reduction charge, matching `bif.c::string_list_to_float_1`. Its owning-Term
callback and callback-only tests are deleted.

Selected `erlang:float_to_binary/{1,2}` and `float_to_list/{1,2}` read lexical
floats, parse proper option lists, and build OTP binary or charlist results in
the destination. Their raw owning-Term callbacks are deleted.

Selected `erlang:bitstring_to_list/1` reads a retained source through a
bounded partial-list continuation, including the final sub-byte tail. Its raw
owning-Term callback is deleted. Selected `list_to_bitstring/1` reuses the
rooted iolist walk with a bit-granular output and no owning-Term callback.

Selected `erlang:bitstring_to_list/1` attempts the safe bounded byte-window
builder for each whole-byte slice, up to 4096 bytes. If the source class or
window cannot provide bytes, the continuation projects the retained source in
chunks of at most 56 bits (seven bytes) through its existing bitstring-chunk
API. The existing 4096-byte scratch reservation and byte order are preserved.
Tail-first construction, source and accumulator roots, cursor commit after
successful root replacement, and byte-based reduction receipts are unchanged.
Its real `.beam` fixture matrix covers seven-byte and 4096-byte boundaries,
all partial-tail widths, and byte order. Existing selected Scheduler retry
coverage exercises a real unaligned retained source and root retirement, but
does not demonstrate a live MatchContext entering this BIF continuation.
Separate term-level MatchContext laws cover typed projection and cursor
contracts; they do not prove that BIF/MatchContext composition. The ordinary
OTP differential covers reachable Erlang values.

Selected `erts_internal:map_to_tuple_keys/1` returns the original key tuple
of a checked Flat map. Following `erl_map.c::map_to_tuple_keys_1`, a HAMT
raises `badarg` and a nonmap raises `{badmap, Value}`. A real BEAM differential
covers mixed keys, tuple identity, the empty map, and both error cases.
Selected `erts_internal:beamfile_module_md5/1` borrows one binary view into
checked host storage and uses the loader's executable structural-query entry.
It validates selected index tables, Code headers and optional structural/debug
records without decoding Code instructions or compile metadata ETF. Raw gzip
bytes return `undefined`; the real `code:module_md5/1` wrapper owns decompression.
Malformed structure returns `undefined`. Its raw callback is retired. Selected `erts_internal:beamfile_chunk/2` reads the four-byte
chunk name as an Erlang string, following OTP's `read_iff_list`, and
returns a checked binary slice of a nonempty chunk or `undefined` when it is
absent, empty, or the BEAM bytes are malformed. Its raw callback is
retired too.

Selected `erts_internal:term_to_string/2` reads resident values through a
retained control stack and builds its result byte charlist in bounded
chunks. OTP's preloaded `/1` wrapper supplies the unlimited precision. The
printer follows `erl_printf_term.c`: one signed counter covers term entries,
atom UTF-8 byte lengths, printable-list characters, and binary octets, while
punctuation does not consume precision. Exhaustion appends `"... "` and can
leave delimiters open. Native DREAM resources use the additive stable
`#Resource<type>` spelling; NIF resources remain MagicRefs. The raw callbacks,
Unicode-codepoint helper, and approximate character-cap tests are removed.
Pinned OTP's printer BIF bodies do not bump reductions for formatting. The
ordinary call entry is their only public charge, including invalid precision;
rooted map snapshot, outer sort steps, result chunks, and the display host
effect retain their private progress without billing that work. Each exact-key
comparison completes synchronously under the same immutable canonical term
loan as comparison BIFs; it has no inner comparison yield or traversal debit.
Map associations are VM-local physical diagnostics. Representation snapshots
feed the small-map sort, which keeps atom keys in raw runtime-index order and
uses the canonical exact comparator for other keys. Large maps retain their
current representation's physical association order.
The reverse snapshot accumulates a forward physical walk, and the small
sort keeps bounded pair and key roots rather than another map owner. OTP's
`erl_printf_term.c` traverses its flat keys or HAMT nodes directly;
`erl_term_hashing.c` documents that its internal hashes are nonportable
between VM instances and incorporates live node and permanent Export
allocation addresses. The `erts_internal.erl` specification promises a
string without an association-order guarantee. Equal maps can therefore
have different diagnostic byte strings after different atom admission or
runtime histories. Exact lexical tokens, precision, byte output, and parsed
map values remain compatibility obligations; a C BEAM pointer-hash mirror
or a replacement Store routing policy is not required for this diagnostic
observation. Physical engine and layout policy remain separate from this
producer and consumer cut.

## Verification

Run the crate suite and strict rustdoc:

```console
cargo test -p dreamvm-bif-erlang
cargo --config 'build.rustdocflags=["-D","warnings"]' \
  doc --no-deps -p dreamvm-bif-erlang
```

When changing optional regex behavior, also run:

```console
cargo test -p dreamvm-bif-erlang --features c-pcre2
```

Exact counters-boundary instrumentation additionally requires:

```console
cargo test -p dreamvm-bif-erlang --features test-observability
```

The most useful focused suites are:

- `dispatch_table`, `process_bifs`, and `per_vm_isolation` for registration,
  process context, and VM ownership;
- `binary_to_list_continuation` for the exact OTP chunk, retained-root, charge,
  and result-order contract; `dreamvm/tests/bif_reduction_cost.rs` exercises
  the same continuation through real bytecode and scheduler resumption;
- `binary_mod::tests` for binary join copy and empty-list traversal bounds,
  retained roots, direct results, and argument validation; the real-bytecode
  reduction-cost suite covers sibling progress, tail return, and late
  `badarg`;
- `checksum::selected_checksum_tests` for CRC32 and Adler slice boundaries,
  retained binary cursors, MD5 state layout, and resumed MD5 updates;
  `dreamvm/tests/bif_reduction_cost.rs`
  runs the CRC32 observable projection unchanged on pinned C BEAM and DREAM;
- `arith_bifs`, `cmp_bifs`, `type_test_bifs`, `data_bifs`, and the integer,
  binary, iolist, math, and string differential sweeps for term behavior;
- `dream_compression_pkg_diff` and the other real BEAM zlib differentials for
  selected stream compatibility, dictionary recovery, MemLevel, and byte-identical
  compressed output against pinned OTP;
- `re::selected::oracle_tests` preserves the committed regex engine oracle;
  `re::re_pcre2::tests` exercises optional engine modes with plain capture DTOs.
  CLI `dream_re_capture_none_diff`, `dream_logger_formatter_regex_split_diff`,
  and `dream_elixir_stdlib_diff` exercise selected capabilities, retained output,
  and actual OTP wrappers through real bytecode;
- `process_introspection_differential`, `erts_internal_bifs`,
  `trace_session_smoke_oracle`, the other tracing fixtures, and CLI
  differential suites for scheduler-observable behavior;
- `prim_tty_nif_shapes` and PTY-backed CLI tests for terminal contracts.

Follow the [working loop](../process/loop.md) for integrated validation and
final acceptance.

The selected `erts_internal:scheduler_wall_time/1` producer uses the same
exact-VM system flag effect as `erlang:system_flag/2`. It returns the previous
boolean and uses the existing accounting epoch reset on enable. As in the
pinned internal ERTS primitive, only `true` enables accounting; other values
disable it. Lexical projection and terminal preparation finish before the
effect is admitted, with resource refusal classified as `system_limit`.

The selected `erts_internal:purge_module/2` leaf raises `error:notsup` for every
ordinary call before argument validation, matching OTP's privileged code-purger
role check. Public purge operations retain their canonical code-service path.
No process name or token confers the internal C execution role.

The ordinary CLI `erlang:memory/{0,1}` producers consume one closed nine-value
snapshot from the exact current VM's original accounting owner. The query
requires actual global-provider observation and complete allocating-context
certification. An uncertified embedding adapter retains `error:notsup`;
`memory/1` checks its top-level atom or cons/nil guard first, so other shapes
raise `badarg` even when allocator coverage is unavailable. No count-based
estimate or partial category result publishes. The native memory diagnostic
service remains a separate aggregate of VM-tracked process state.

Live process blocks have no separate fixed allocator pool; atom table and
exact name blocks have no separately reserved text arena. Their requested
extents count equally in allocated and used fields, without estimates. The
continuation keeps one snapshot across destination retries; a bounded two-pass
list build keeps input order and duplicates, while a retained improper tail
uses the qualified private `memory_1/2` exception terminal. Ordinary CLI and
Observer differentials preserve pinned OTP's result and error shapes.

Accounting must follow the lifetime of the allocating owner, including
unpublished transaction candidates, shared backing, resize, and final release.
The B5 heap exposes its exact published requested layout extent, but that
observation excludes external manifests and unpublished candidates. Binary
payload length is not backing capacity, and standard `Arc` and `HashMap`
interfaces do not expose their complete allocation extents. Neither those
private layouts nor missing categories may be filled with estimates.
Host-global allocator statistics also include unrelated Rust allocations and
other embedded VMs, so they cannot supply a per-VM total.

Pinned OTP's `erlang.erl` memory contract excludes the emulator executable,
native stacks, and allocator carrier slack. It includes dynamically loaded
BEAM code and Erlang process heap and stack blocks. Its documented incomplete
system accounting does not establish that DREAM's published heap backing alone
implements the process, atom, binary, code, and ETS categories. Requested Rust
layout bytes are exact observations of those allocations, not proof of numeric
identity with OTP's allocator block accounting.

The selected `system_info({allocator|allocator_sizes, NameOrNames})` capability
reader validates the pinned allocator catalogue, rejects duplicates, empty
lists, improper tails, and unknown names, and preserves valid request order.
Its fixed scratch array is bounded by OTP's unique catalogue semantics. ERTS
allocation utilities and mmap/mseg mechanisms are absent and report `false`.
DREAM's enabled Rust global allocator reports `sys_alloc` options with `e=true`
and `m=rust_global`; sizes contain the empty instance information, without
synthetic carrier counters or libc tuning fields. `alloc_util` itself reports
DREAM's absent mechanism as `false`, differing from OTP's present global
allocation-utility options. The atom query `alloc_util_allocators` retains the
pinned ERTS allocation-utility catalogue. The three-element `allocator`,
`allocator_sizes`, and `memory_internal` forms require an exact VM-internal
reference and a nonempty proper list of distinct known names. They admit all
canonical reply sources, destination routes, and observation seats before
sending requests to the actual normal scheduler homes. Each home publishes one
`{Ref, SchedulerId, Rows}` message through the existing selected arrival path;
the requesting home includes global capability rows, while the other homes
have no thread-specific allocator rows. The caller traps until all publication
receipts arrive. Scheduler shutdown fails closed rather than returning a
partial success. `no_aux_work_threads/0` reads the same normal scheduler count
plus the reserved auxiliary slot, excluding dirty schedulers.

The selected live `system_info/1` readers expose the production scheduler slot
budget and actual current normal scheduler identity. ETS count and limit come
from a same-VM lexical borrow of the canonical selected directory; the effect
retains only validated scalars. `ets_always_compress` is false because the VM
has no global force-compression setting, independently of table-local hints.
Port count reads the committed identity set shared by all sibling port tables,
excluding unpublished reservations. Port limit reads the actual configured
table ceiling inherited when normal scheduler siblings are created. These
queries have no TLS fallback or default-context substitute.

The selected `system_info(system_logger)` and
`system_info(outstanding_system_requests_limit)` readers observe the same
exact VM system-flags owner as their selected setters. The logger result is
`logger`, `undefined`, or its canonical local PID; the request limit reflects
its current configured value. The running owner retains the prepared result
through destination allocation retries, so retry does not repeat the read.
Pinned OTP `erl_bif_info.c` reads the corresponding current logger and request
limit rather than reporting initial defaults.

The selected `statistics(wall_clock)` and `statistics(reductions)` results
use the exact VM epoch and completed schedule-out accounting owner. Their
independent since-last-call baselines commit only after the caller's result
has been installed. A rejected destination preserves the previous baseline.
The fixed scalar build runs outside the metrics lock and repeats if another
observation changes its baseline. Only final word publication and baseline
commit hold the lock. No trap or extra schedule-out
is introduced to obtain these observations. Pinned OTP `statistics_1` uses
elapsed milliseconds and folded reductions for the corresponding queries;
`exact_reductions` includes the caller's current slot through its independent
baseline. `context_switches` counts opened process slots and returns zero in
the tuple's second element, as in OTP. CPU runtime samples actual thread user
CPU on supported hosts across each complete scheduler step. A runtime query folds its caller's sampled prefix
into the sole total before observing the baseline, and normal or panic
settlement folds only the suffix. Completed VM-attributed blocking callbacks
charge that same VM independently of caller survival through the common
Tokio and standard-worker accounting path. Queued cancellation does not open
a CPU span, while an executing callback charges even when it unwinds. Ongoing sibling and worker prefixes
and other off-slot work remain uncovered; this partial producer is not
accepted as complete OTP accounting.
Unsupported hosts raise `notsup` rather than substituting wall or system time.

Selected queue statistics combine the actual normal-home queue observer with
kind-tagged dirty CPU and IO native admissions. Normal entries precede the
CPU queue; all-family queries also include IO. Active-task queries include
currently executing work. Lists and totals follow
`erl_bif_info.c::statistics_1` and `erl_process.c::erts_run_queues_len`.
Scheduler wall-time statistics return `undefined` while disabled. Enabled
queries gather configured normal-home and stable dirty-CPU seat records;
the all-family query also includes dirty-IO seats. Normal homes and dirty seats
settle at one effective transition and snapshot instant. Normal active time
includes scheduler work, excluding sleep and paused outer invocations; dirty
active time covers actual callback execution. Reserved or idle dirty seats
contribute elapsed total time without fabricated active time. Enabling resets
wall counters independently of microstate counters; disabling settles and
freezes them. The preloaded public wrapper and `kernel_refc` own per-caller
enable counts and monitor cleanup; only the low-level mode writer is native.
Seat storage is fallibly prepared before callback admission or an enabled
snapshot, using the finalized VM composition.

The selected microstate reader settles live normal-home phase prefixes under
its per-VM counter lock and emits canonical state maps, including pristine
offline records. Each gathered record charges interpreter work. Actual phase
boundaries publish aux, emulator, gc, sleep, and other spans in the same owner,
even while disabled. Enable, disable, and reset settle sibling spans at their
transition before changing accumulation; reset preserves the active phase and
restarts its span. Enable retains counters and repeated transitions are no-ops.
A thread-bound scope pauses an outer home during synchronous nested VM entry
and restores its phase on normal return or unwind. Deferred slot aggregates
are deleted. Dirty, auxiliary, and poll thread records remain outside this
normal-home producer contract and are not fabricated.

Selected scheduler binding readers use the calling VM's sole binding owner.
The setter probes OS support before policy validation, normalizes
`default_bind`, and admits all home notifications before publishing the policy.
Absent support raises `notsup`, except an already unbound VM can remain unbound.
Supported malformed policies or missing topology raise `badarg`. Realized
bindings remain distinct from requested policy until actual scheduler-thread
syscalls complete; no process-global binding cells or TLS fallback participate.

The trace control word is owned by the calling VM. Match-spec access and
`system_flag` share its prior-result transaction; `system_info` reads the
same scalar. Result preparation runs outside the word's lock and rechecks
the observed prior value before callback-free publication and replacement.
The replaced process-global cell and its setters are deleted.

Scalar system flags retain one revision in the existing VM setter guard.
Prior values and validation inputs are observed together, while caller heap
construction and resource retirement run outside the guard. Publication
rechecks that revision and live sequential-tracer validity before installing
the terminal and updating the existing scalar owners. Refusal preserves the
prior state. The native low-level wall-time writer returns the prior boolean
through this effect. The public internal wrapper remains BEAM code and
reaches that writer through `kernel_refc` after reference-count transitions.

`VmRegistries` retains only the current selected system-profile settings,
canonical trace sessions, scalar system-flag owners, and canonical owned
CPU topology. The inverse raw topology/logger setters, off-heap profiler and
module-tracer holders, and pid-to-port tracer side map are removed. Synchronous
installed-context access requires the scheduler's exact VM; the old
process-wide fallback registry no longer exists. Off-slot observers and
asynchronous work retain an explicit handle to that same VM owner.

The canonical `maps:find/2` registration makes its existing resident map-query
route reachable from ordinary BIF resolution. Map inputs retain bounded exact
lookup and destination-owned `{ok, Value}` construction; missing keys return
`error`. The lexical registration supplies only the non-map `badmap` terminal,
using the same call metadata and error formatting as other selected map BIFs.

Process callback slots follow the complete canonical inventory order. Public
lookup and export discovery exclude private-NIF rows; local NIF lowering uses
a visibility index over those same slots. The interpreter's existing
process-sentinel branch at `nif_start` enters the ordinary resident process
BIF holder. Private callbacks have no public export or second dispatch body.

The selected `erts_internal:process_display/2` leaf validates the display type
before the PID, matching `erl_bif_info.c::erts_internal_process_display_2`.
It requests the existing ordered introspection lane and returns the owner
response without borrowing or printing another process from the caller.

Public scheduler-wall-time flag calls enter the interpreter's preloaded
`erts_internal:system_flag_scheduler_wall_time/1` trap target. The selected
native `system_flag/2` registration refuses a reached wall-time body with its
typed framework exception; only the internal low-level writer selects the
wall-time effect. Public enable references and caller death remain owned by
`kernel_refc`.

The selected `statistics(run_queues)` observer returns the queued normal-home
depths followed by dirty CPU and IO depths as a tuple. It uses the same owner
snapshot as the queue-length list observers, without counting executing work.
The separate string-key branch in pinned OTP `erl_bif_info.c::statistics_1`
selects this tuple. `system_info(dirty_io_schedulers)` reports the canonical
configured IO seat count even before lazy worker admission.

The selected call-count producer publishes concrete matched MFA states under
its exact trace generation. Counter reset, pause, disable tombstones, ordinary
local/global exclusion, active-session accounting, and generation advance share
one write lock. Required key and map storage is admitted before mutation. A
publication refusal returns its original source, and a compiler retry refreshes
the callable snapshot rather than carrying stale matches into a new generation.
The existing call-entry accumulator and trace-info readers consume these same
registry fields.

Canonical code publication retires concrete call-count states and values for
the replaced module and advances the trace publication generation even when
only profiling breakpoints are enabled. Retained trace plans therefore rederive
matched functions after a code snapshot changes.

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

Trace session readback distinguishes the legacy `default` marker from every
numeric custom weak index, including zero. The ordered process snapshot and
selected result builder preserve that distinction explicitly; the canonical
session registry and its monotonic identity allocation remain unchanged.

### Legacy module tracer admission

The public `erlang:trace/3` module-tracer form runs the pinned Erlang wrapper
before the selected `erts_internal:trace/3` producer. The wrapper attempts
module loading and normalizes inherited error information. The internal
producer shares the session trace parser and rooted continuation, using the
permanent default session and the original flag-list argument. Explicit
`erl_tracer` state is detached as its exact immutable owned graph before the
target-owner request is submitted. Trace-info projects that builtin State
through its retained root directly, matching OTP's builtin tracer readback;
custom module readback keeps its tuple form. Unregistered module options select
the ordinary option error before How and target validation. Registered custom
modules qualify their mandatory NIFs from the current activated generation
under the same transaction permission. Every displaced cohort retires after
the lease before the parser advances to another module option. Switching back
to the built-in adapter retains that permission with a source-free cohort.

The canonical ProcessBifTable retains optional source-free Rustler callback
metadata from each declaration and exposes it by the same slot index. This
accessor does not itself perform module lookup or activate a NIF. The scheduler
qualifier checks its rows against the exact module descriptors and loaded
resource generation before granting callback authority.

Selected `erts_internal:term_type/1` distinguishes heap binaries from sub
binaries using the canonical qualified window mode. Short leased writable
windows remain sub binaries; inline imported literals remain heap binaries.
Match contexts use the checked source projection and OTP's SUB_BITS meaning.
OTP `erl_map.c::erts_internal_term_type_1` owns the classification precedent;
map classification remains the existing selected map contract.

Qualified debugger line changes borrow the canonical VM breakpoint set with a
scoped capacity admission. The existing stateless result is ready before the
loan begins; insert or removal updates that same set and its actual hot-path
count without allocation. No reservation registry or second breakpoint owner
survives the call.

Public process-BIF resolution uses the same borrowed-name nested MFA index as
stateless resolution. Qualified local calls consult this original resolver
without allocating temporary module or function strings on ordinary BEAM
misses. Private NIF visibility and sentinel slot identity remain unchanged.

The source-free selected TTY locale refresh, terminal-database setup, and
capability metadata calls admit their blocking producer at the attributed
call boundary. They use the same bounded native-trap owner with or without
an entered Tokio runtime. A completed host result rejoins through its
original resume recipe; saturation or worker closure raises `system_limit`.

Selected TTY initialization, write, read, and terminal-capability lookup
admit host work through the same bounded native-trap worker authority, with
or without an entered Tokio runtime. Refusal preserves each continuation's
original host input for saturation retry. Permanent worker closure completes
the original host-failure recipe instead of spinning. Read retains its
already-detached select token in the same cold continuation, so retries neither detach it nor consume input
again. Completed host work retains the existing destination resume recipes.

The arithmetic opcode consumer qualifies the original `+`, `-`, and `*`
callback identity in its existing BIF table. A replacement registration with
the same MFA cannot inherit the scalar discharge; external calls retain the
registered provider path. Operand and result qualification belong to the
interpreter and its original process term scope.

The selected system_info(time_warp_mode) producer forwards the typed key
to the existing VM reply transaction. It reads the same canonical clock-
mode configuration seeded by the launcher, matching erl_bif_info.c time-
warp atom selection.

The selected `system_info(info)` request uses the existing VM query transaction.
Its text diagnostic exposes the Rust global allocator capability and omits
unavailable memory totals rather than inventing ERTS carrier accounting.

The selected OS clock-source queries expose the original timer provider
metadata and raw host samples through the existing selected result builder.
They do not report corrected VM time or virtual test time.

The original on-demand distribution start queue carries a typed duplicate
refusal with the existing supervisor PID. Ordinary startup errors retain their
reason text. The reply grants no process, route or distribution authority; the
selected consumer qualifies the PID against its original VM domain.

ETF encoding enumerates native-record values in definition order. Diagnostic
printing retains each original ordinal through its existing atom-index sort.
Repeated field names keep distinct values; the yielding stack retains each
index and root across capacity refusal. Name-based language record access
remains separate from enumeration.

Selected Rustler ETF decoding builds its bounded callback document from the
original selected decode recipe after structural validation and ordered
admission. Postfix compound assembly preserves source map pair order,
list tails, local-fun metadata and native-record definition ordinals. Trusted
export decoding retains the runtime arity width, including arities beyond
callable BEAM function limits; safe decoding still requires an active export.

Saved-call activation qualifies the exact registered workspace provider row
against the existing canonical builtin table before inspecting OTP's heavy-BIF
property from `bif.tab`. Canonical providers in sibling BIF crates share the
same light-BIF boundary; native shortcuts for BEAM wrappers do not acquire it.
The static yield alias is qualified separately by its
original direct callsite, matching `ops.tab`; dynamic export invocation keeps
its MFA. Package provenance and row identity prevent ordinary Rust callbacks
or shared code addresses from inheriting a builtin's classification. This is
private interpreter dispatch metadata, not an authoring option.
