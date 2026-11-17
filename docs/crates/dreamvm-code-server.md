# dreamvm-code-server

Layer: 7 (see `crates/xtask/src/main.rs::layer_map`)

## Purpose

`dreamvm-code-server` owns the code available to one DREAM VM. It keeps the
current and old generations of every loaded module, resolves modules and
resources from the VM's code path, validates embedded runtime and application
payloads, and projects OTP boot and release artifacts into types the scheduler
can execute.

The crate covers the stateful core of OTP's `code_server` and
`erts_code_purger`, but it is not a second application controller. DREAM boots
the real OTP application controller from BEAM code; ADR 0012 retired the former
Rust application-controller path.

The canonical activated module and literal authority is unconditional. There is
no migration selector or alternate owning-term registry path.

An activated operand can project a signed small integer directly through its
original selection. Exact equality can likewise project an immediate or its
semantic family. These expose only scalar values and canonical atom identity;
inline range checks and sealed-graph fallback remain with the term authority.
Interpreter scalar reads need not construct a general semantic view for an
inline literal.

## Ownership and concurrency

Each scheduler environment owns one `CodeServer` and one `CodePath`. They are
per-VM values, not process globals, so separate `Vm` instances may choose
different modules, paths, runtime profiles, and embedded applications.

The scheduler shares the registry as `Arc<Mutex<CodeServer>>` and serializes
loads, purges, and `on_load` finalization. It shares the path as
`Arc<RwLock<CodePath>>`, since path reads are common and mutations are rare.
When an embedded resource needs OTP's device-based `file:open/2` protocol, the
code path lazily materializes it beneath a private temporary root. Cloned
code-path handles share that root; independently constructed code paths do not.
The root and its files are removed when the final handle is dropped. Dropping
one independent resolver therefore does not disturb or retain another's files.
The store also registers a weak, idempotent cleanup callback for DREAM's hard
exit path, where Rust destructors do not run; the registry never extends the
store's lifetime.
The registry lock is held only for a code-management operation, not for an
entire scheduler slot. Ordinary dispatch uses immutable module-table snapshots;
it does not look up every call through the code-server mutex.

## Boot-loaded metadata

The registry retains successful filesystem loads issued by the activated boot
driver for `init:fetch_loaded/0`. The actual immutable boot script qualifies
requests by prim-load group and member position, including requests that find
an already-loaded module. Arbitrary later `code:ensure_loaded/1` requests do
not enter this cohort. Notices use the pending candidate's exact source path
and commit with that candidate's current generation under the publication lock.

A fetch claims a nondestructive prefix. Its result uses newest group first and
preserves member source order within each initial group. Successful on-load
members also retain the later singleton notices emitted by OTP's `load_rest`.
DREAM's boot driver completes loads serially; OTP's parallel filesystem loader
can produce a different member completion order. No generic current-module
inventory is substituted for these boot notifications.

The claim remains retained through canonical result construction and allocation
retry. Cancellation preserves all notices. Successful process-result publication
consumes only the claimed arrival prefix, leaving notices appended during the
claim for the next fetch. Filesystem paths retain their native representation;
BEAM charlist projection uses the same filename conversion as code queries.

## Module generations

`CodeServer` maintains a current generation, an old generation awaiting purge,
and at most one non-callable pending candidate per module. Hook-aware loaders
use an explicit transaction:

- `reserve_module_activation` claims the module mutation lane before portable
  atom and literal activation. `stage_activated` accepts only the resulting
  prepared candidate and installs it as pending without changing `curr` or
  `old`.
- A loaded sticky module, a pending candidate, or two occupied callable slots
  rejects a stage without mutation. A deleted module has only `old`, so its
  empty current slot remains available for reload. As in OTP, a sticky flag
  alone does not block the first load of a module that is not yet loaded.
- `pending_module` lets the hook runner inspect the candidate without making it
  current.
- `commit_staged_module` moves the complete current generation to `old`, when
  present, then publishes the complete candidate as `curr`.
- `prepare_staged_modules_for_publication` prevalidates a complete single or
  batch transaction, reserves its native generation records and container
  capacity, allocates metadata for the complete batch, then opens NIF resource
  rows before the first interpreter mutation. Its move-only result retains the
  sole mutable CodeServer borrow. Dropping it rolls back every opened resource
  row and terminal-aborts each exact offered candidate. Its commit only moves
  preallocated values. `commit_staged_modules_for_publication` is the
  convenience preparation plus commit boundary for ordinary code loading.
  Joined scheduler seed publication retains the prepared borrow while it
  prepares the dispatch-registry successor, then commits callable current and
  its native seals without a fallible second leg. A foreign or stale token
  cannot abort a newer candidate.
- `abort_staged_module` drops only the candidate. A first-load abort leaves no
  registered or callable module; an upgrade abort leaves the previous current
  untouched.

Staging returns an opaque, non-cloneable `StagedModuleToken`. The token is bound
to both the `CodeServer` instance and a monotonically increasing candidate
generation. Commit and abort consume and verify it, which prevents a delayed
result for candidate A from finalizing candidate B after A was aborted.
The candidate-generation clock is nonwrapping. It issues the final generation
once and then latches exhaustion, so commit and abort both burn that identity.
An otherwise admissible later stage returns the typed
`StageModuleError::GenerationExhausted` without changing current, old, or
pending state. Scheduler code operations classify this finite DREAM resource
limit as BEAM `system_limit`. Atomic staging owns every prefix token and aborts
that prefix on the first typed failure, so exhaustion cannot strand a pending
candidate or publish part of a batch.
The activated module binds the complete portable atom image and literal cohort
to the code-server identity and candidate generation outside the registry
lock. `PendingModule`, current, old, callable records, native generation
records, on-load leases, and direct dispatch retain the same exact
`Arc<ActivatedExecutionModule>`.

Record definitions and their order tuples are actual private roots in that
same literal cohort. The portable literal-image roles remain the unchanged
prefix; private definitions are selected only through their exact activated
module and record-table index. Atom resolution, full portable definition hash,
key ordering and graph publication finish before the candidate enters the
registry. Values retain literal ownership after import, rather than a callable
code lease that would make soft purge treat them as executing code.

The raw `Arc<DreamModule>` is preactivation input and remains private source
storage inside the activated wrapper. `ActivatedExecutionModule::module`
lends portable IR for execution and reflection, but no API recovers its owning
`Arc<DreamModule>` or turns that borrow into generation authority. After a
candidate is staged, a raw module, module name, digest, or equal source image
cannot authorize dispatch, NIF lookup, native publication, rollback, or purge.

Selected VM activation reserves the complete module name before atom or
literal work begins. `reserve_module_activation` burns a nonwrapping
generation and returns one move-only `ModuleActivationClaim`. The claim admits
the portable atom image and activates the complete term image outside the
registry lock under an exact scheduler term lease. Preparation binds the
activated atom image and literal cohort to the claim's VM, code-server
identity, and reserved generation, then becomes an allocation-complete
prepared candidate. `stage_activated` validates that exact reservation and
consumes the already built `Arc<ActivatedExecutionModule>` without ordinary
user-data failure. Batch reservation, preparation, stage, and abort remain
all-or-none. Batch workers prepare only atom and literal images.
Bounded activation workers opt into allocation-origin thread caches before
entering their captured accounting context. Thread exit destroys those caches;
no worker lifetime is retained by the activated module. After joining them,
the calling runtime thread binds executable candidates and permanent
call links in input order. This keeps ArcSwap's process-global reader debt
nodes off short-lived activation workers without excluding any runtime
allocation from its original VM account. A failed image or binding retains the
successful prefix under the same abort owner; no partial batch is published.

`complete_activated_direct` supports internal
execution owners that must not enter registry publication. They still return
an exact `Arc<ActivatedExecutionModule>` and consume a candidate generation;
they do not make the module pending, current, old, callable, native-capable,
NIF-associated, or visible to ordinary code queries.

While a reservation is live, mutations of that module return the exact
`ModuleActivationRetry`; read-only queries continue to observe committed
generations. Claim drop, explicit abort, close, preparation failure, and
rejected stage publish `Aborted` and wake waiters. Successful stage publishes
`Completed` only after the complete activated owner enters pending storage.

The candidate generation is staging authority, not the durable committed
generation selected by ADR 0042. Raw BEAM identity is source provenance and
cannot become either identity. When this VM was constructed with an exact
native-code service, the code server owns one opaque half of that construction
pair. It reserves a distinct nonzero generation record for each exact staged
module before commit. The scheduler carries the resulting non-cloneable
`GenerationCommitReceipt` through code-server and NIF commit, dispatch
registration, the VM module-generation increment, and the code-cache epoch
bump. Only then can `finish_generation_publication` consume the exact receipt
and retain one unissued `CommittedGenerationSeal` inside the corresponding
`ModuleEntry`. A dropped receipt leaves the interpreter generation valid but
native-incapable. A VM built without a native-code owner produces the typed
`NativeServiceDisabled` terminal and retains no seal.

The exact prepared record is code-server-owned from interpreter commit onward.
Its receipt holds only a weak, one-shot reference, so retaining a receipt cannot
pin a torn-down code server, module owner, or VM pairing. Receipt abandonment
and every route change terminalize a still-unissued record. Finishing compares
the exact record allocation and its still-prepared state as well as the module
owner and VM pairing. Replacing and rolling back the same
`Arc<ActivatedExecutionModule>` therefore cannot resurrect stale publication
authority.

The receipt cannot be reconstructed from a module name, current lookup, source
digest, or numeric epoch. Raw `commit_staged_module`,
abort, failed `on_load`, registry mirror, and direct scheduler registration do
not mint it. Batch finishing validates every exact record before installing
any seal and moves only state reserved before the first commit. Foreign,
stale, duplicate, abandoned, and exhausted receipts therefore create no
partial seal set. The code server does not mint `BindingOpen`; that service
directory protocol remains blocked on a selected C5 product and an exact
literal/material-owner schema.

### Compact activated instructions

Activation compiles a compact runtime fetch stream without changing portable
IR, source coordinates or compiler input. Each supported interior operation
has an eight-byte word. Explicit labels and lines keep exact resume and
coverage positions; unsupported operations retain canonical IR dispatch.
Small integers, activated atoms, nil and the empty tuple share a deduplicated
VM-bound immediate pool. Public `ResidentLiteralArea` roots use flat activated
coordinates that runtime consumers resolve only after the executing process has
bound that literal area's cold slot; unshared or process-prepared literals
remain under ordinary runtime preparation. Immediate selectors and tuple arity
selectors use flat sorted case storage with resolved targets; duplicate or
unsupported authored cases retain canonical dispatch. Image-valued case tables
keep the original selector transaction, even for an image of the empty tuple.
Y-register clear lists and tuple-tag guard coordinates
likewise use flat activated side storage. Tuple-tag guards carry pre-minted VM
atom words alongside their module atom loci and require qualified runtime
projection. Compact side tables also describe selected BIF invocations,
comparison branches, record updates, immediate-keyed flat-map lookups, local
closure headers, and import indices without changing portable IR or callable
authority. Compact interior opcodes also cover local `Send`, `LoopRec`,
`LoopRecEnd`, and `RemoveMessage` while delegating traced, token-bearing, or
timed cases to canonical dispatch. Construction operands name current registers, qualified
immediate-pool entries, or bound public literal roots.
Fitting map words select the original IR operand payload rather than
replicating its variable pair storage. Their compact execution changes the
loop ceremony while keeping map preparation and publication with the existing
scoped writer.
The same generation owns per-function, per-product negative nomination facts.
Only an exact-head settled source rejection can publish one. Successful native
ownership, pending builds, missing text and transient errors cannot. These
facts neither grant invocation nor suppress ready-entry or machine-child
admission; the built-in producer and nomination consumer own their policy.
`ActivatedExecutionModule` also owns lock-free per-function, per-product
`AtomicU8` cold warmup counters and terminal-refusal sentinels, plus a
per-product source-wide refusal mask. The native service observes these before
acquiring its store mutex, preserving the eight-call warmup threshold.
Reloaded generations start with independent observations; transient failures
remain retryable.

### Callable authority

Every committed generation also carries the authority that admits a fun
invocation into it. Unlike the native seal above, this exists in every VM,
including one with no native-code service, because interpreter execution is what
it admits.

Staging creates one private `CallableGenerationRecord` per generation,
keyed by this code server's identity and the nonwrapping candidate generation.
Two loads of identical bytes therefore remain distinct lifecycle records, and
the same portable module activated in two code servers does not share
authority. Pending, current, old, callable, on-load, NIF, and purge state retain
the exact `Arc<ActivatedExecutionModule>` for that VM and generation. Raw
module ownership, a name, and a digest are hints, never admission authority.

Each activated owner also retains the generation's ordered NIF descriptor
snapshot. Entries carry the VM-qualified function atom and arity selected from
that generation's `nif_start` function heads. Reflection therefore follows the
retained current or old generation rather than a mutable global registry.

Local-fun admission receives the selected resident descriptor's module atom
and optional 16-byte identity digest. It compares that logical ErlFunEntry
identity with current first. An identical-byte reload is therefore current
even when old has the same logical identity. Old is consulted only when a
distinct current does not own the fun. No owning `FunClosure` crosses into the
registry. External fun admission always selects current. A successful
admission moves one non-cloneable `CallableGenerationLease` into the
interpreter's private structural execution owner. The lease exposes only a
borrowed module projection and no record or registry owner.

| transition | callable state |
| --- | --- |
| publish | `Current`, admits matching local and external fun calls |
| replace or delete current | prior current becomes `Old` |
| prepare purge | `Old` becomes `PurgePending`; matching local calls wait |
| abort false scan | `PurgePending` returns to `Old`; waiters retry |
| claim hard purge | `PurgePending` becomes `PurgeKilling` before any kill |
| complete | old record and physical generation close; waiters retry and fail old admission |
| abandon pending token | aborts to `Old` |
| abandon claimed token | becomes `PurgeRetiring`; entry stays closed until live leases drain |

The code server keeps both a VM-wide callable epoch and a permanent per-module
callable epoch. `set_callable` and `take_callable` advance both with release
ordering after changing the current callable record. Activated modules and
export links expose their module counter without taking the code-server lock.
Native caller and callee guards observe the modules they depend on, so an
unrelated publication leaves them valid. VM-wide observers retain the shared
code-load epoch. `CodeTraceBarrier` advances that epoch and every allocated
module epoch so trace-pattern changes invalidate active native regions.

Interpreter call imports use permanent VM-local export and module links.
Each module cell publishes a preallocated weak observer on the same
current-record writes and clears on removal. A per-MFA export link lazily
resolves only its current generation; admission rechecks current publication
after acquiring the lease. A nested publication scope suspends link admission
while a batch moves current and while the scheduler joins dispatch and trace
registration. Suspended readers use the canonical registry lock. The final
suspension check follows the synchronized current observation, so no reader
can enter an early batch member while a later member remains old. Unrelated
module loads do not invalidate that link.
Activated imports qualify the exact portable MFA and explicit provider hint.
Their interpreter-owned facts assume the VM's frozen provider tables and never
cache wrapper-loaded state. Neither idle links nor their cached targets retain
callable generations.
Entry retirement clears publication even when active code keeps the directory
alive. Local funs that do not match current still use the canonical old/purge
admission transaction. Each activated import records the target module epoch
of its own positive ordinary user resolution. Native retention requires that
receipt and an already resolved current export; another
caller's shared export warmth does not qualify this import. Filling a new
receipt checks the original code-server clock under its writer lock. Steady
warm calls skip that check, and ordinary links stay valid across epoch changes.
Native machine-child preparation can reuse this warm import cell to acquire
the exact current `CallableGenerationLease` and entry without a registry lock
or export scan. A stale receipt or target retains canonical resolution.
The scheduler hands the server the VM's code-load epoch so generated-code
policy guards retain their original invalidation authority.

The exact prepare token is the sole abort, hard-claim, validation, and complete
authority. Rollback may abort and re-promote a `PurgePending` old generation,
but refuses `PurgeKilling`.
Abnormal hard-purger teardown never reopens entry after kills may have begun.
While leases survive, `PurgeRetiring` remains visible to process-code scans and
blocks replacement. After the leases drain, observations treat old as absent
and the next applicable mutation clears its physical slot. A dormant fun term
holds no lease, so it neither keeps code resident nor delays reconciliation.
`callable_generation_snapshot` exposes only detached identity, lifecycle, and
live-lease counts for maintainer evidence.

The executable module, `LoadedModuleInfo`, and loaded filename move between
generations together. A linked module-keyed Rustler registration is generation
state too: it starts empty on a pending candidate, moves to current on commit,
then follows that exact module to old on replacement or delete and disappears
on abort or purge. The process-wide interception inventory only declares what
the executable contains; each `CodeServer` records its own loaded state, so two
VMs in one process load independently. The full decoded `ModuleRepr` is a transient parse and
lowering input; installed generations retain only the durable module name, OTP
MD5, and optional `on_load` MFA. Reflection and exact raw-source identity remain
on `DreamModule`. `LoadedFilename` preserves OTP's term distinction between a
filesystem path and atoms such as `preloaded` or `cover_compiled`.
For `code:load_binary/3`, it also retains the exact proper integer list passed
as the advisory filename. OTP accepts negative and arbitrary-precision list
elements and reports the original list through `code:which/1` and
`code:is_loaded/1`.
`rollback_to_old` reverses a committed upgrade while the prior generation is
still available. `can_load` is the side-effect-free callable-slot and pending
candidate check used by higher-level reload coordination.
Atomic loading retains arbitrary advisory filename lists as canonical immutable
`OwnedTerm` metadata. This preserves nested graphs and native identities across
publication; integer-list filename parsing is not an acceptance restriction for
`code:atomic_load/1`. Code queries import those exact owned roles through their
ordinary result builder.

Under the selected native execution contract, current and old generations
receive separate VM-local `CodeBinding` objects even when their raw source
bytes and compatible `TextArtifact` are identical. The code server owns each
generation's lifecycle, exact module and literal owner, and post-commit
capability. Its implemented seal record retains the exact
`Arc<ActivatedExecutionModule>`, including that generation's private portable
IR and activated literal state, and follows distinct `Current`, `Old`,
`Replaced`, `Purging`, and `Retired` transitions under a checked, nonwrapping
revision. Identical reload bytes still receive distinct records.
There is deliberately no name-based or current-lookup API that takes the
unissued seal. The VM-local `NativeCodeService` consumes the one-shot grant
for a generation owner, then publishes exact artifact views in its binding
directory. Each later view revalidates the retained admission against the
exact callable, paired service, and current or open-old route through this
code server. That check does not issue another grant or grant entry or purge
permission. Every activation and continuation owns its outstanding exact
`CodeBindingLease`.

A registry entry exists only while the module has a current, old, or pending
generation. Aborting a first load, rejecting an immediately committed first
load after `on_load`, or purging the old generation of a deleted module removes
the entry instead of retaining an uncallable module name.

Code-path resolution and generation publication are deliberately separate.
`CodePath::resolve_module` returns the exact source location, and the owning
scheduler reads, parses, lowers, activates, and publishes that module through
its code-service transaction. The registry does not accept a caller-provided
atom lowerer and exposes no eager `ensure_loaded` method. OTP-facing
`code:ensure_loaded/1` remains BEAM behavior implemented by the scheduler code
service, which normalizes typed resolution and source failures to OTP's public
result shapes. Scheduler-sensitive file reads use
`async_loader::load_beam_file`.

ERTS preloaded modules are current before OTP starts the code server. DREAM
reads the installed or embedded ERTS ebin during runtime setup and gives the
complete decoded cohort to the scheduler. The scheduler lowers every member
with its frozen BIF table before classifying any name, registers every name as
preloaded and sticky, then publishes the complete executable cohort through
one joined callable-current and dispatch transaction. BEAM execution therefore
cannot observe a reporting-only preloaded name or enter a configured error
handler merely because an Erlang wrapper has not run before. Native BIF and
intercept precedence is unchanged. Replacing
preloaded code through the ordinary loading surface requires explicitly
unsticking the module. An installed wrapper without a more specific loaded
filename retains the module's `preloaded` identity for `code:is_loaded/1` and
`code:which/1`; an explicitly recorded path or atom still takes precedence.

## Purge and `on_load`

This crate owns exact generation transitions, while `dreamvm-interp` owns the
process-aware decision:

- `prepare_old_callable_purge` closes old-fun entry before CPC fanout and
  returns the one exact attempt token.
- `abort_old_callable_purge` restores `Old` after a false soft scan.
- `claim_hard_callable_purge` serializes `PurgeKilling` before the first kill;
  validation keeps every later batch tied to that exact attempt.
- `complete_old_callable_purge` consumes the token and retires the exact old
  slot. No raw old-removal API remains.
- The owning scheduler publishes each hard-purge kill through the resident
  signal transaction after identifying the old-code holders. The code server
  never owns a process-table signal delivery path.
- `dreamvm-interp` scans active, dispatch, return, higher-order, and catch
  owners by an opaque old-code identity. Soft purge refuses when any holder
  matches. Hard purge signals holders in bounded batches and completes only
  after the victim barrier.

This separation is important: registry membership is not evidence that a
process is executing old code.

The loader projects the compiler-emitted `on_load` instruction into the
candidate's typed MFA. The pending candidate owns one exact callable-generation
record. Every `PendingOnLoadExecutionLease`, successful publication, and failed
purge transition retains or moves that same record. The previous generation
stays current for the entire hook; a failed first load remains unavailable.
While a first load with an `on_load` hook is awaiting its result, concurrent
callers can acquire a wakeable retry handle via `first_load_on_load_retry`.
Staging attaches a `CallablePurgeControl` to `PendingModule`; committing the
staged candidate or recording its failure completes this control, unparking
callers that suspended on the pending first load.
The scheduler-owned coordinator runs the hook through the public module-keyed
protocol. Its true arm commits through the receipt-backed publication
transaction. Its false arm marks `FailedAwaitingPurge`, then the interpreter's
rooted CPC barrier drives `prepare_failed_on_load_purge` and the exact hard
purge token to completion. Code-server close rejects execution, publication,
and new failed-candidate purge preparation with typed terminal errors.
Preparation distinguishes a name with no logical current, old, pending, or
preloaded registration from a registered name whose failed candidate is
missing. This preserves OTP's direct `erts_internal:purge_module/2`
`prepare_on_load` false result for an absent module without turning a stale or
invalid registered-module protocol state into "nothing to purge."

## Code path and content sources

`CodePath` is an ordered resolver. The first source containing a requested
module or file wins. `CodePath::from_sources` assembles this order:

- `-pa` directories;
- application `ebin` directories expanded from configured library roots and
  `ERL_LIBS`;
- `dream.toml` code paths;
- paths from the boot script;
- `-pz` directories.

Registered embedded roots own their virtual namespaces, including missing
members. Module and file resolution continue to later code-path entries after
an owned miss, without probing a same-spelled host path. Virtual metadata
resolves directory targets as well as files. Absolute host filenames retain
their host ownership even when the search path contains embedded directories.

A directly supplied directory that does not exist is dropped during assembly,
matching OTP's startup: `code_server:strip_path/2` filters the boot path
through `check_path/1` in interactive mode, and `-pa` / `-pz` reach the path
through `code_server:add_path/6`, which leaves the path untouched when
`check_path/1` rejects the directory.

Each library root and `ERL_LIBS` entry contributes at most one `ebin` per
application, chosen by `code_server:choose_bundles/1`: highest numeric version
wins, and a plain directory beats an `.ez` archive of the same version. When an
application has no plain `ebin` directory, the `.ez` fallbacks
`<lib>/<base>.ez/<app>/ebin` and `<lib>/<base>.ez/<base>/ebin` are tried, as
`code_server:make_path/3` does.

Callers can inspect or mutate the path with `get_path`, `add_patha`,
`add_pathz`, `add_paths`, `set_path`, `replace_path`, and `del_path`.
`del_path` tries both of OTP's `del_path1/5` tests against every entry in path
order (application name, then exact directory) and removes the first entry
satisfying either, so a name and a directory are not disjoint argument forms.
`is_valid_path_entry` is the `code_server:check_path/1` predicate the BIF layer
gates `code:add_path/1`, `code:add_paths/1`, and `code:set_path/1` on; it
accepts every source the code path can serve, including `.ez` interiors and
registered embedded and primary archives, because `erl_prim_loader` reports
those as directories. The mutators deliberately do not apply it: a host
installs an embedded runtime by pushing its virtual `ebin` entries and only
then registering the archive that backs them.

Resolution
supports ordinary filesystem directories, direct `.ez` entries, virtual paths
inside `.ez` archives, an escript primary archive, and registered embedded
archives. `resolve_module` returns the selected virtual or real filename and
its bytes from one traversal. Clean misses are `Ok(None)`; operational source
failures are retained while later entries are tried, so a later success wins
and otherwise the first failure is reported. Like OTP's primitive loader,
virtual `.ez` paths split syntactically at their first archive-extension
*component*; the subsequent archive read determines whether the container and
entry exist instead of a separate metadata probe. Splitting on components
rather than on the rendered string means a trailing separator names the same
entry, which is what OTP's `filename:join([Dir])` normalization guarantees
before any entry reaches the loader. `which`, `resolve_module`,
and `where_is_file` use the same precedence, and all three fall back to the
primary archive's root once the code-path entries are exhausted, because
`escript:create/2` writes a flat archive with no `<app>/ebin` layer to prefix.
For an ordinary filesystem entry, `where_is_file` accepts any target whose
metadata can be read, including a directory, as OTP's primitive loader does.

A `.ez` container is read and parsed once per on-disk revision and held open
for later lookups, shared by clones of the code path. A ZIP's central directory
lives at its end, so serving one member needs the whole container; reading and
reparsing it per module made resolving an application's own modules quadratic
in the archive. A cached container is reused only while its length and
modification time are unchanged, so replacing an archive is picked up on the
next lookup: OTP's `erl_prim_loader` keeps the same handle but requires the
user to reset the code path after replacing an archive on disk, and DREAM does
not. The escript primary archive is likewise parsed once per `where_is_file`
call rather than once per candidate `ebin` directory.

The embedded facade also exposes file reads, directory listings,
metadata, ownership checks, and VM-owned host-path materialization for
`erl_prim_loader` and the BEAM file APIs. A directory stored in the archive as
its own entry lists as empty rather than absent, matching the "the listed
directory" clause in `erl_prim_loader:prim_list_dir/2`. Materialization is lazy, concurrent
opens of unchanged content reuse one file, and replacement content gets a new
file so existing open handles keep their original bytes. Generated ASCII leaf
names avoid virtual-path character and length restrictions on Windows.

The selected loader candidate transaction clones the code path at admission
and reads virtual files from that fixed state on its worker. Primary escript
bytes are shared across clones, as embedded and `.ez` archives already are.
`read_loader_virtual_file` covers all three virtual sources without probing
the host filesystem in the interpreter.
The selected loader directory intercept likewise distinguishes a host path
from an embedded, primary escript, or `.ez` archive path. For ZIP archives it
folds immediate entries in OTP's primitive-loader order and requires an
explicit interior directory entry before returning a successful listing.
Missing archive directories return the loader's bare `error` without trying
the host filesystem.

Every entry inflated from an embedded runtime, primary escript, or `.ez`
archive is bounded by `MAX_ARCHIVE_ENTRY_BYTES` (128 MiB). DREAM checks both
the size declared in ZIP metadata and the bytes actually produced by the
decoder, and uses fallible allocation. Oversized or allocation-failing module
reads become typed source errors; optional resource reads report a miss. ZIP
metadata cannot request an unbounded heap allocation.

ADR 0010 is the governing boundary: third-party BEAM code is normally loaded
from the runtime code path. Repository fixtures remain committed when a test
needs stable, versioned bytecode.

## Embedded runtimes and applications

`EmbeddedArchive` presents immutable ZIP bytes under a virtual root and lazily
decodes requested files, whether their standard ZIP method is Deflated or
Stored. It provides normalized file metadata, directory
enumeration, application `ebin` discovery, and a SHA-256 digest of the exact
compressed bytes for provenance reporting. Its ZIP central directory is parsed
once on the first ZIP lookup or traversal and shared by every clone.
Runtime-bundle validation deliberately initializes that same cache, so later
code-path installation and module resolution do not parse the runtime ZIP
again. Parse failures are cached too. A poisoned shared reader remains a typed
unavailable source for module lookup, while runtime validation falls back to
independently parsing the immutable source bytes to preserve its validation
contract.

`RuntimeBundle` binds one VM to a `minimal`, `otp`, or `elixir` profile plus an
`ApplicationBundle`. Profile construction rejects missing, unexpected, or
mis-rooted runtime archives. Runtime archives must be readable ZIP files made
only of unique, normalized regular-file paths and must contain at least one
`lib/<application>/ebin/<file>` entry. Installation appends bundled application,
OTP, and Elixir paths behind paths the user already supplied, then registers
the archive handles.

`RuntimeBundle::provenance` is the canonical code-affecting bundle view. It
returns the stable profile and an ordered SHA-256 inventory of the exact
compressed OTP and Elixir archive bytes. Application payloads and the optional
boot image are excluded because they do not define the runtime provider ABI.

An `EmbeddedApplication` has a manifest name and version, an
`ebin/<name>.app` resource, and a canonical `.dreamvm/index`. Construction
eagerly verifies that all three identities agree and that the index exactly
describes every payload path, size, mode, and SHA-256. Validation also rejects
unsafe or duplicate paths, links and other non-regular entries, non-canonical
indexes, files outside `ebin` and `priv`, a second application resource,
payload tampering, duplicate application names, and payloads beyond these
bounds:

- 16,384 archive entries;
- 128 MiB per regular file;
- 512 MiB total uncompressed payload;
- 1 MiB for the `.app` resource.

After validation, module and resource reads remain lazy. `dreamvm-build` can
call `validate_application_archive` before embedding the generated bytes, and
the runtime repeats the same validation when constructing the application
handle. See `docs/design/distribution/release-handling-and-dist-applications.md` for the
assembly and release lifecycle around these primitives.

## Pre-lowered boot-image admission

ADR 0039 assigns this crate the admission boundary for a BootImage
paired with an exact embedded archive. Ordinary code-path resolution must
select the archive entry first; the image participates only as an optimization
candidate for that exact source, not as another path entry or a
module-name-precedence table. Normal runtime construction leaves the optional
image detached, and no startup-acceleration claim is attached to explicit
admission. Filesystem, `.ez`, escript, explicit byte-loading, and path mutation
behavior remain unchanged.

Before VM activation, the code server validates the envelope, exact archive and
raw BEAM identities, module metadata, complete portable atom image, symbolic
payload, and required BIF bindings. A missing, stale, corrupt, inapplicable, or
unavailable image produces an inspectable typed diagnostic and prepares the
same selected raw entry; it will not continue to a later path. Neither image
preparation nor raw lowering mutates a live atom table. A prepared candidate
still uses the existing stage, `on_load`, commit, abort, reload, delete, and
purge transactions.

`CodePath::attach_boot_image` decodes one optional image transactionally and
stores schema/OTP requirements beside it. `resolve_module` records an
image origin only when the ordinary winner is the exact embedded OTP or Elixir
runtime archive; application archives, filesystem entries, `.ez`, and escript
sources are raw-only. `prepare_resolved_module` owns the shared validation,
symbolic destination-BIF resolution, and typed raw-fallback boundary used by
code-server ensure,
scheduler autoload, explicit path-based code operations, and transient
preloaded-module loading. Reflection continues to read and parse raw BEAM.
The `dreamvm_code_server::load` TRACE target reports successful source
resolution, embedded-entry read, raw parse/lower, unified preparation, and
code-generation publication. Embedded-entry read time deliberately includes
output allocation and copying and, for Deflated entries, decompression; it is
not presented as a pure inflate timer. Resolution surrounds source access, so
its time includes embedded-entry read time; those two totals are nested and
must not be added together. Preparation records `accepted`,
`raw_fallback`, or `not_considered`. Publication counts committed code-server
generations, not scheduler directives or transient preparation. These
conditional maintainer events let cold-start reports attribute the load path
without adding default-on timing to ordinary execution. The accepted-image
path is an exact-source correctness optimization and must not be described as
a startup accelerator.

`RuntimeBundle` can carry the optional OTP image independently from its required
raw archive and attach it after registering archive handles, without changing
path order. Normal stock and generated bundle construction leaves that image
detached. When explicitly attached, a malformed image is retained as a typed
format rejection so the exact selected raw entry remains usable; the public
programmatic `CodePath::attach_boot_image` seam stays transactional.
`RuntimeBundle::without_otp_boot_image` consumes a bundle and removes only the
optional attachment for same-executable maintainer diagnostics; its profile,
raw archives, and application payloads remain unchanged. The CLI producer and
generated-project assembly verify and copy the exact archive/image pair for OTP
and Elixir profiles, while the minimal profile carries neither. This remains a
correctness-tested artifact workflow, not an image-only runtime, a user-facing
control, or a startup-performance claim.

## Boot and release artifacts

`boot` consumes `erly-boot-script` rather than maintaining another ETF parser.
It projects the seven instructions accepted by OTP's `init:eval_script/2`:
`preLoaded`, `progress`, `path`, `primLoad`, `kernelProcess`, `apply`, and
`kernel_load_completed`. `BootScript::resolved_path_dirs` expands `$ROOT` and
other boot variables using erly's resolver.

The side-effecting executor is `dreamvm-sched::BootExecutor`: it owns the
scheduler, loads modules, spawns kernel processes, runs apply directives, and
boots the interpreted OTP application controller. This crate must not grow a
parallel controller or scheduler.

The `artifacts` module similarly consumes and re-exports erly's typed parsers:

- `.app` and `.app.src` use `erly-app-resource`;
- `sys.config` and `vm.args` use `erly-config`;
- `vm_args_code_dirs` projects startup paths for `CodePathSources`. Later
  `-pa` groups precede earlier groups, preserving each group's directory
  order; `-pz` groups retain source order, as in OTP `init.erl::path_flags`.

## Native interception metadata

Linked native crates and DREAM's built-ins register NIF interception metadata
through one inventory. Entries associate a package, wrapper modules, shared
library basename, native implementation, fake `load_nif/2` result, verified
version, and the generated `*_BIF` descriptors for the wrapper's native
functions. Duplicate package, module, or basename registrations fail during
`CodeServer` construction. Linked application entries must list exactly the
`#[bif]` functions their crate supplies for those wrapper modules; ownership,
module, missing-function, and extra-function mismatches fail at the same point
with the offending MFA. Committing a matching wrapper records and logs the
interception; staging or aborting one does not. A comparable version differing
from the verified version warns but does not reject the module.

A wrapper's version comes from its `vsn` attribute in either shape the compiler
produces: a charlist stored verbatim (`-vsn("1.2.3")`) or a one-element list
wrapping a binary, which is what `-vsn(<<"1.2.3">>)` and every Elixir
`@vsn "1.2.3"` compile to. Shapes that are not version text (the MD5 integer
a module without a `-vsn` directive carries, a non-UTF-8 binary) yield no
version and no drift verdict, rather than a fabricated one.

Version observation resolves the exact Attr locus in the portable module-term
image and reads the ETF graph directly. A missing, foreign-image, local-fun, or
malformed locus yields no version. This path constructs no VM term and borrows
no process heap.

This registry is metadata and diagnostics. The interpreter owns the actual
`load_nif/2` interception and native dispatch.

The built-in `zlib` interception answers the preloaded module's `on_load/0`
with `ok`. Its private `open_nif/0` and `close_nif/1` rows own resource
creation and teardown. The remaining private queue and codec NIFs still need
selected providers before the public streaming wrappers can run.

Module-keyed Rustler declarations use a second, narrower path because no shared
library basename exists. The exact executing `ActivatedExecutionModule`
identifies pending, current, or old code. While an `on_load` candidate exists,
OTP targets that
candidate even if current code made the direct call; old or foreign code is
still rejected before mutation. Initial load attaches the declaration only
when the same native crate owns at least one linked BIF, automatic resource
declaration, or load callback for that module. Resource-only and callback-only
declarations are therefore valid, while a bare empty declaration remains
unsupported.

Beginning a load marks that exact generation `Loading` and returns a unique,
non-cloneable attempt token. The interpreter releases the code-server lock,
stages automatic resource registrations, and invokes the optional callback.
The callback receives one bounded process/VM capability over the real process
that called `load_nif/2`, matching OTP's `erts_pre_nif` load path. It supplies
only the caller/local-pid, atom, reference, liveness/name-lookup/send, and
portable-ETF operations Rustler's initialization `Env` needs; it exposes no
`EnvOps`, process table, or ambient VM. Trusted ETF atom admission, atom
creation, messages, and other external side effects are not transactional and
therefore survive callback `false` or panic. Resource registrations remain in
the load transaction and are unpublished on either veto.
Finalization accepts only the original code-server identity, generation, and
attempt token: a stale attempt cannot commit after abort, rollback, or another
attempt. Success installs one immutable resource-registration set with the
loaded generation; failure removes only the attempt state. Each `CodeServer`
owns an opaque native-resource domain, so finalization binds the staged set to
that VM before publishing its one canonical `Arc`. An exact-module lookup
returns the set only when the supplied `ActivatedExecutionModule` object is the
owned pending, current, or old generation; a same-named foreign object cannot
borrow the binding. Future resource allocations retain a type lease into that
`Arc`.
The binding follows its generation through pending/current/old transitions;
delete moves it to old and purge removes the registry's reference, while an
already-issued lease keeps the bounded type metadata and VM-domain identity
alive. Independent code servers never share a domain even when they load the
same linked module. A generation cannot be committed or deleted while its
native load is in flight, which is the minimum serialization needed to keep
callback execution outside the registry lock.

Normal linked-native calls consume that exact lookup as a short code-server
read transaction. The interpreter validates the process-BIF native owner,
selects the exact executing generation only for a true module-local
interception, and clones the immutable set under the registry lock. Fully
qualified MFA calls and named external funs always select the target's current
generation, including calls originating in old same-module code. The lock is
released before the call environment is built or user native code runs. That
one owned snapshot is both activation admission and the resource capability
installed around the body; dispatch never validates one generation and then
reopens the registry to obtain authority from another. A thread-local resource
frame is never dispatch authority for qualified forms, so synchronous entry
into another VM selects that VM's committed current generation or rejects
before the body. There is no process-global or last-VM cache.

Two callable generations of one Rustler module cannot both acquire committed
resource sets today. When a predecessor already has a NIF binding, the
replacement's `load_nif` reports unsupported `upgrade`, so it cannot finalize a
second set. Exact-old routing is still required and is proven with a retained
old binding plus an unbound replacement. After delete and purge, a later
generation may CREATE a distinct set while allocations retain private old
leases; exercising that value-level transition belongs to the `ResourceArc`
lifecycle slice rather than fabricating simultaneous callable bindings here.

Registration tracks the active name for each Rust `TypeId` in callback order;
that map belongs to the committed generation, not the host process. An
env-taking custom destructor marker is a typed registration veto until a
scheduler-owned resource-finalizer environment exists; compatibility facades
are responsible for propagating that marker from their resource trait. Plain
Rust `Drop` does not require that callback environment and remains eligible for
the subsequent allocation slice.

The domain also owns OTP's searchable resource-type distinction. A pending NIF
finalization preflights CREATE but remains unpublished; committing that BEAM
generation atomically enters weak `(BEAM module, registered name)` owners. A
NIF loaded directly into an already-current generation publishes at successful
finalization. Staging, failed finalization, and abort publish nothing, while
rollback unlinks a discarded published set. CREATE remains blocked while the
owning generation is current or deleted-but-unpurged old code. Independent code
servers have independent tables.

Purge unlinks the old set before dropping the code-server binding. A retained
allocation may keep its exact old lease alive privately, but it does not keep
the type searchable or block a later CREATE; the later generation receives a
distinct lease and cannot decode old values. This matches pinned OTP
`erl_nif.c::find_resource_type`, `prepare_opened_rt`, `erts_unload_nif`, and
`run_resource_dtor`. The earlier opposite premise confused refcount lifetime
with membership in `resource_type_list`. Rustler 0.37.4 always requests CREATE.
TAKEOVER remains loudly unsupported because DREAM does not implement callback
and existing-instance inheritance. Normal and admitted dirty `ResourceArc`
construction and codecs consume these exact leases. Allocation during a load
callback remains rejected. Custom destructors, monitoring/down callbacks, and
safe resource-backed binaries run through scheduler-owned exact-generation
callback work.

Repeating the call in one generation reports `reload`; a candidate whose
predecessor is loaded reports unsupported `upgrade`; old code reports
`old_code`. Dynamic `apply/3` never carries direct code identity and is rejected
before registry mutation, matching OTP's `load_nif/2` stub. No callback runs
while the code-server lock is held.

Scheduled explicit `code:*` operations reach the registry through
`dreamvm-sched`'s per-VM code service. The service serializes generation-changing
requests, prepares filesystem candidates off-thread, and takes the documented
`code_server -> modules` locks only for scheduler-owned finalization. A dropped
or killed caller cancels its queued interest; a staged candidate and its
`on_load` runner are aborted before the lane advances. The registry remains a
transactional store, not an executor or worker pool.

## Failure contracts

- Staging with a pending candidate or two occupied callable slots is rejected
  without mutation; a deleted old generation can be reloaded;
  an existing generation is never discarded implicitly.
- A stale staged-module token cannot commit or abort another candidate, even
  for the same module name.
- Module absence, source-read failure, BEAM parsing, and IR lowering remain
  distinct `CodeServerError` cases. OTP-facing operations normalize the first
  two only where OTP's public contract requires `nofile` or `error`.
- A failed `on_load` never leaves the candidate generation callable.
- Module-keyed NIF load state cannot cross a VM or code generation, and a BIF
  owned by another native crate cannot validate an interception declaration.
- Native load finalization requires the exact attempt token; resource
  registration conflict, cap exhaustion, unsupported env-taking destructor,
  callback `false`, or callback panic rolls back the attempt without publishing
  a partial resource set.
- Bundle constructors validate required archives before exposing installable
  handles. Malformed or contradictory required content fails closed. An
  optional image that cannot complete isolated relocatable preparation,
  including a preparation storage shortage for an otherwise valid payload,
  remains an inspectable raw-fallback reason.
- Unknown boot instructions and malformed release artifacts are typed parse
  errors from the erly readers; DREAM does not guess at an interpretation.
- NIF registration collisions are startup errors. Wrapper-version drift is a
  visible warning because its compatibility meaning is package-specific.

## Boundaries and current limitations

- Parsing BEAM bytecode belongs to `dreamvm-loader`; lowering and executable
  IR belong to `dreamvm-ir` and `dreamvm-interp`.
- The BootImage envelope belongs to `dreamvm-boot-image`; this crate
  owns only exact selected-source admission, raw fallback, and generation
  transactions.
- Scheduler dispatch tables, live-frame scans, hook execution, and boot side
  effects belong to `dreamvm-sched` and `dreamvm-interp`.
- Closed native products, artifact selection, binding opens, text lifetime,
  and binding leases follow the
  [native execution contract](../design/native/native-execution-contract.md).
  This crate owns current, old, pending, and sealed generation state but does
  not infer native generation identity from a source digest, expose its
  retained seal, or publish native bindings.
- OTP application lifecycle and release orchestration run as interpreted BEAM
  code. This crate supplies the load, generation, path, and artifact primitives
  those modules call.
- Cross-node atomic reload is not a property of this registry. The experimental
  coordinator lives in `dreamvm-code-server-cluster`; its live transport driver
  remains tracked in `docs/process/backlog.md`.
- Code-path resolution itself performs no generation mutation. The owning
  scheduler must complete activation and registry publication before exposing
  the generation. Use the async loader seam for scheduler-sensitive reads.
- Typed module resolution is intentionally narrower than arbitrary resource
  reads. The embedded and primary-archive `.app`, header, and `priv` facades
  still use their existing optional read contracts; generalizing those APIs is
  separate from the module-load correctness boundary.
- The registry is not a hostile-code isolation boundary. Separate-process and
  OS sandboxing require a higher-level design, as described by the trust model.
- Synthetic and loaded module metadata may contain MagicRef terms. The term
  layer contains a hostile final opaque-program destructor when an unadmitted
  module, an aborted candidate, or an old generation retires. This changes no
  staging, publication, purge, or callable-generation authority.
- Crashdump module sizes are estimates derived from IR instruction counts; the
  raw loaded code size is not retained here.

## Dependencies

The crate depends directly on:

- DREAM's term, error, loader, IR, native-code, process, and persistent-term
  crates;
- `dreamvm-alloc` for bounded activation-worker thread caches;
- `dreamvm-resources` for weak cleanup immediately before a hard process exit;
- erly's ETF, symbols, boot-script, config, and application-resource crates;
- `tokio` for the async file-loader seam;
- `zip` and `sha2` for embedded content;
- `tempfile` for lazy, VM-owned backing files required by OTP file devices;
- `inventory` and `tracing` for native interception registration and
  diagnostics;
- `thiserror` for typed errors.

Do not move VM ownership, scheduling, distribution, or application-controller
logic into this crate to avoid a dependency cycle or a second source of runtime
truth.

## Verification

Focused coverage lives in the crate's unit tests and these integration tests:

- registry unit tests cover staged commit, abort, rejection, generation-token
  safety, complete code/info/source transitions, exact generation sealing,
  receipt abandonment, precommit resource-row rollback, batch atomicity,
  lifecycle exhaustion, identical reload, same-owner replacement and rollback,
  teardown without receipt pinning, and two-VM isolation;
- `tests/module_replace.rs` covers the immediate two-generation load contract;
- `tests/purge_module_two_version.rs` covers prepare, complete, and abort;
- `tests/on_disk_loading.rs` covers filesystem and path-precedence loading;
- `tests/nif_interception_collision.rs` covers commit-only interception
  observation and version drift;
- `tests/oracle.rs` runs the code-server differential cases.

Scheduler integration tests cover live-frame purge, lazy dispatch loading,
`on_load`, atomic load, boot execution, and release handling. For a focused
change, run:

```bash
cargo nextest run -p dreamvm-code-server
cargo nextest run -p dreamvm-sched -E 'test(code_loading_pipeline) | test(boot_executor) | test(purge_live_frame_oracle) | test(cross_sched_purge_live_frame)'
```

Follow the [working loop](../process/loop.md) for checkpoint and integration
validation.

### Out-of-lock code permission precursor

The inactive code-owned permission gate returns a move-only exclusive token
or a wakeable observation of its exact current holder. Busy admission transfers
no staged token or callback source. Explicit token release withdraws exclusion
before notification and owning retirement, returning cleanup panic ownership
for the caller's contained protocol. Abandoned tokens release and retire wake
incidents without a second unwind. The gate has no module cache or callback
registry. Canonical publication, deletion, purge and NIF-load writers still
need to join it before tracer callbacks can use it as replacement exclusion.

Closed code servers reject new permission admission without taking source
state, and retained permissions no longer qualify publication after closure.
The remaining writer and tracer consumer joins must preserve that same closed
state before activating this exclusion protocol.

Publication-aware staged preparation borrows the exact mutation permission
through its prepared commit owner. Closed, foreign and wrong-purpose refusal
occurs before token withdrawal, preserving the caller's staged vector for its
existing retry or retirement protocol. Once admitted, ordinary validation and
abort behavior remain unchanged. Other canonical writer joins and the tracer
consumer remain required before the exclusion gate is active.

Current-generation deletion also requires the same exact mutation permission.
Its permission check precedes activation reconciliation or generation movement,
so rejection preserves the complete current, old and pending state. Caller
admission remains nonblocking and separate from authored deletion outcomes.

Module NIF loading transfers a caller-owned mutation permission only into a
started exact-generation attempt. Finalization returns its outcome together
with that attempt's cleanup owner, retaining unconsumed resources and temporary
resource registrations on failure. Explicit retirement runs after the registry
guard is released and preserves the first cleanup incident; abandoned owners
use contained retirement. Caller Busy admission and callback execution remain
separate, and callbacks are not replayed by permission retries.

Single staged commit follows the same source-preserving mutation admission:
permission refusal leaves the optional token intact, while admitted validation
consumes and terminalizes it under the existing commit contract. Cluster
rollback checks the same permission before reconciliation or generation swaps.

Purge preparation, failed-on-load preparation, hard-kill claim and terminal
abort or completion each require exact mutation permission before changing
callable availability. The permission is acquired for each registry transition,
not retained across the process-code scan. Abort and completion preserve the
optional exact purge token on permission refusal; admitted validation retains
the original consuming terminal protocol. Busy callers retain scan and token
state in their existing continuation until permission admission succeeds.

Activation reservation and load-binary probes project resolved purge state
without retiring physical old owners. Completed, lease-free old code is
logically absent; an abandoned failed-on-load attempt projects its restored
pending candidate and saved old lane. Physical reconciliation occurs only under
mutation permission before publication validation or another guarded registry
transition. This preserves readiness without allowing ungated NIF unlink or
code-owner retirement. Pending hook acquisition can use the original staged
token directly, retaining exact generation identity across the on-load hook.

Admitted NIF-load begin also reconciles resolved purge owners before selecting
its predecessor binding. Pending on-load callbacks therefore do not observe a
logically removed old NIF or collide with its searchable resource types while
physical retirement was deferred by a nongated preparation probe.

### Exact native generation admission

`prepare_native_generation_binding` accepts an existing exact callable lease
and the actual backend's move-only service provenance request. It checks the
paired service, exact retained callable and native records, exact activated
module allocation and live current or open-old lifecycle. Each retained seal
issues its sole generation binding claim once. The seal remains the code
server's lifecycle owner after issuance; abandoning a claim cannot reissue its
grant or accidentally retire the callable generation.

`finish_native_generation_binding` consumes that claim and repeats service,
record, module, callable route and nonwrapping native revision checks. Moving
current to old changes the route revision and refuses an earlier claim.
The actual old callable cutoff also advances the existing native lifecycle
revision without changing its displayed Old state. A later abort reopens entry
but cannot resurrect an earlier claim; exhaustion retires native admission.
Pending or killing callable purge blocks both new claims and late completion;
an aborted purge permits entry through the existing callable protocol. Closed,
foreign, unsealed, replaced or retired generations refuse. Refusal returns the
original service request; a consumed generation claim is not restored.

`revalidate_native_generation_admission` checks an already-issued admission
before the service attaches another exact artifact view. It requires a fresh
request from the paired service, the same callable allocation and native
record, and a currently callable current or open-old route under the original
code-server lock. It permits a valid current-to-old transition because the
same committed generation remains callable, and rejects pending or killing
purge. The matcher alone checks identity only; it is not route validation and
grants no publication, invocation, or purge permission. Revalidation consumes
no second generation grant and retains no callable lease.

The pending claim retains a weak callable record; the resulting move-only
`NativeGenerationAdmissionLease` retains the native record and a weak reference
to its exact callable allocation, and borrows its activated module. Its matcher
joins an existing activation by callable allocation, rather than source bytes
or a module-name lookup. Matching grants no entry or purge permission and mints
no activation. Neither an idle claim nor an idle service binding contributes
to the callable activation Arc count. Active native invocation separately owns
an ordinary `CallableGenerationLease`. It creates no
artifact owner, provider, service BindingOpen, binding directory, native entry
or invocation API. The service must retain this admission beside its own
artifact and owned statepoint packet, complete the selected product and literal
joins, and publish its own binding atomically. Existing admission leases keep
their module owner alive through code-server retirement. New execution still
requires the service's route admission and production scheduler RunLease.

An original callable lease can mint a passive generation observer containing
only a weak reference to its exact callable record. It compares an existing
lease by allocation identity and observes record liveness without upgrading
ownership. Retained observers add no activation, module, heap or execution
permission and do not delay soft purge. Consumers own and account their
observation metadata; compilation policy remains outside the code server.
