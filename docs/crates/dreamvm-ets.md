# dreamvm-ets
The complete `ets:info/1` query freezes OTP's ordinary metadata fields in
construction order through the same table snapshots as `info/2`. It retains
one owner metadata view and one object count for the aggregate; the interpreter
builds the ordered property list in the existing selected info holder.


`dreamvm-ets` owns the selected VM-wide ETS directory and immutable table
versions. The interpreter validates an ETS call; the scheduler settles it with
complete process roots. This crate holds independently owned table terms and
never accepts a live process word.

The ordinary registry has no migration selector.

The selected directory captures the original VM's Ets allocation context at
construction. Directory growth, table creation, synthetic boot-table rows,
rename-index growth, fixation preparation, and clear-version preparation enter
that same context even when the caller runs off the constructing scheduler.
Table object graphs imported from another owner retain their original
allocation origin; cloning or publishing a root does not charge the source
again. Hash and ordered tables retain that Ets context in each snapshot,
mutation route, and refusal receipt. A later off-slot preparation or retry
charges only newly allocated persistent table nodes and owned metadata to the
original table account. This cut does not certify complete ETS coverage or
enable `erlang:memory/{0,1}`.

## Ownership

`ResidentEtsRegistry` maps named-table atoms and anonymous payload-bearing
magic references to `ResidentEtsTable`. `TableId` is internal and is never a
BEAM table handle. A table retains its owner, access policy, optional heir,
creation options, and independently owned object roots. The registry checks
publication generations and removes all directory indexes together. Same-VM ETF
recovery clones an anonymous table's original marker only while its exact
reference and table remain in those canonical indexes. The environment binds
this weak recovery service at construction, independently of compiled match
specifications. Serialized bytes retain no table or program owner; removed
and foreign table references cannot recover a live marker.

Anonymous table markers and compiled match-spec magic payloads do not yet carry
authenticated OTP backing sizes. Their shell admission does not establish
backing-credit parity. Complete the producer allocation and recovery contracts
before adding their original size to process policy.

Hash tables use the selected term-owned persistent hash store. Ordered sets use
immutable ordered versions. These are the directory's only storage owners;
set and bag tables share the hash publication path. Mutations prepare an
unpublished version; the scheduler imports a result into the caller's process
heap before committing
that version. Publication swaps the prepared version under the table lock,
then releases that lock before retiring the previous version or unused source
owners, so resource destructors can reenter table observations. The registry's
retaining point-commit API validates the exact indexed table and returns
displaced storage for cleanup after the resident lease ends. Its caller must
retain that cleanup owner; refusal returns the complete unpublished mutation. A refusal
preserves the source and route for retry. Owner exit
removes unheired tables and returns typed heir transfers for scheduler
publication. The isolated boot `ac_tab` seed is prepared and published through
this same resident registry. The isolated logger seed likewise publishes its
complete `$primary_config$` row before the table name becomes visible and
removes only the helper-owned synthetic table when OTP's logger starts.

Hash insertion compares every same-hash candidate before proving absence,
matching OTP's bucket equality search. A total-order comparison may record the
first insertion seat, but cannot terminate the equality scan: an internal
identity's node ordering can change while the retained bucket stays in place.
An equal candidate anywhere wins and uses the original replacement route.
Candidate imports, yielded comparisons and publication refusal retain the same
root, ordinal and immutable bucket; no re-sort or second index is introduced.

## Numeric match-spec expressions

Compiled match specs invoke the selected canonical `erlang` arithmetic
primitives rather than a separate float-to-integer conversion. `round/1`,
`ceil/1`, `floor/1`, and `trunc/1` preserve exact integer results at positive
`2^63` and adjacent representable floats, including bignum promotion. The real
`ets_magic_ref_test:float_conversions/0` fixture compares complete compiled-spec
results with pinned OTP, retaining negative-boundary, halfway and integer
inputs as adjacent controls.

## Selected operations

`slot/2` freezes one call-local backend version. Hash slots name the existing
sixteen physical head slots; ordered slots name zero-based ordered node ranks.
The terminal coordinate returns `$end_of_table`, and larger or non-small
coordinates raise `badarg`. Deleted fixed anchors consume traversal work but
never become returned objects. The complete object list uses the ordinary
recoverable import and postlease source retirement, without a newer lookup.

The private direct `ordered-slot-rank` experiment uses existing immutable AVL
subtree key counts to choose singleton ordered slots. One charged advancement
examines a node and follows at most one physical edge; zero budget performs
no seek work. The original traversal allocation, path-seat borrowing and
postlease source retention remain unchanged. Both insertion and replacement
reject empty per-key object arrays, so equal object and key totals prove the
singleton case. Lower multiobject versions retain the original linear slot
cursor. The feature is default off and establishes no performance result;
ordinary library and real interpreter-consumer qualification remain required.

`first_lookup/1`, `last_lookup/1`, `next_lookup/2` and `prev_lookup/2`
retain one immutable navigation version through endpoint selection or key
comparison and object traversal. Their canonical stored key and
complete object list come from the same bucket or ordered node. Hash tables
share next/previous backend order; ordered tables use strict numeric term
ordering and accept absent anchors. Destination refusal retries only the
prepared import, and the cursor retires through the original postlease cohort. Ordered next/previous
searches follow the retained AVL root with current semantic comparisons, then
choose the physical subtree neighbor as OTP's `find_next` and `find_prev` do.
They do not filter a sorted scan after internal identity ordering changes.
Endpoint lookups skip deleted fixed anchors and return `$end_of_table` for
an empty version. Their key and complete object list remain from that same
version even if the current table is cleared between selection and import.
Ordinary read access applies, including nonowner protected/public reads and
private-table refusal. Loaded OTP folds use these primitives and retain their
BEAM callbacks across yield, collection, return and exception unwind.
The cursor retains the entire original root through postlease retirement.
Two-child deletion replaces the node with its left-subtree maximum, matching
OTP's `delsub` topology and existing safe AVL rotation decisions.

The original ordered publication also owns its retained physical traversal
path, matching OTP's static `get_any_stack` seat. First/last, next/previous,
slot and select/fold traversals borrow that seat only at the exact generation
and root; concurrent calls use uncached paths. Ordinary reads first compare
its retained top key and otherwise search the root without replacing the
path. Insert/delete search invalidates the original seat, including an
in-flight borrower, before changing topology. Update search follows OTP's
uncached `find_node2` route without clearing the path before validation;
successful resizing publication invalidates the replaced root. An existing-row
update qualified as OTP's in-place immediate or equal-sized self-contained
numeric copy rebinds the original physical path to the replacement root. A
borrower keeps its old immutable row until retirement, then rebinds only if no
intervening insertion, removal or resize invalidated the seat. The original
holder restores only a still valid path; stale coordinates and their retained
whole-tree source retire after the resident lease. No second table or comparator-sorted index exists.

`rename/2` changes the one current name in table metadata. The registry
publishes a named-table index change under its existing directory locks,
revalidating the exact table, original named locator, and caller write access.
Name capacity and the caller's result are admitted before mutation. A named
table returns its new atom; an anonymous table keeps its reference while
changing `info(name)`. A collision leaves the old name and indexes unchanged.
The retained receipt retires after the resident lease, including cancellation
or table removal during result preparation.

`setopts/2` validates a tuple or complete proper option list before changing
protection or heir metadata. Duplicate option classes are rejected atomically.
The commit revalidates the exact table and current owner, and observes heir
liveness through the scheduler's canonical process view. Old gifts and an
unused gift for a dead heir remain in the existing postlease retirement cohort.

The selected literal cursor and its pure event-to-plan builder share this
crate's immutable source authority. The interpreter delegates its existing
call-trace literal construction to that same builder. Runtime leases, atom
admission, destination effects and result settlement remain with the caller;
the builder retains only its qualified cursor, plan session and bounded
construction scratch.

`match_spec_compile/1` detaches its qualified source through the complete-root
ETS transaction and uses the table-dialect compiler without resolving a table.
The table and trace compilers keep numbered variable labels in one sorted
compact slot map shared by head binding, guard and body references, and
execution. The trace binding bound counts bound labels, not literal-only
labels in the source. The `$$` result enumerates compact slots in label order;
references resolve an execution label rather than treating it as a slot.
Per-clause binding generations prevent a previous clause from satisfying an
unbound reference in the next one.

When a recognized head variable reaches the initial OTP slot threshold of 25,
the compiler follows `erl_db_util.c::match_compact`: one sorted mapping rewrites
numbered atoms throughout every clause, including guards, bodies, constant
payloads and map keys. Signed wrapping and leading-zero recognition use the
same variable parser. Without that trigger the original source is reused.
The bounded syntax index and shared literal-plan builder prepare one canonical
execution source through the original process materializer. Build refusal
returns the same plan to its validated request. Inert builder and plan custody
preserves transfer between service turns without retaining a runtime lease.

Trace readback retains the original source. Lint renders term-bearing errors
from the execution source and translates numeric variable diagnostics back to
the original labels. Rewriting that collapses constant map keys returns a typed
compiler refusal instead of publishing a silently shortened canonical map or
producing a malformed map with duplicate keys (see
[Intentional deviations](../reference/otp-parity-gaps.md#intentional-deviations)).
Runtime variable map keys are dynamically evaluated and deduplicated at runtime.

The completed program is retained in the canonical magic-reference payload;
result import builds the reference before the source holder retires.
`is_compiled_ms/1` checks the local reference and concrete program payload in
the original VM domain. Ordinary references and other magic payloads return
`false`. The payload owns its immutable syntax source directly and publishes
no strong directory owner. The existing VM-qualified ETS registry retains a
weak recovery observer, so serialized references recover the live payload only
in the original VM. Payload retirement removes that observer outside program
retirement; serialized bytes do not extend program lifetime.
`match_spec_run_r/3` retains the exact compiled program, input cursor, and
arbitrary accumulator through the same ETS holder. Each projected head is
detached through the complete-root source transaction and evaluated with the
table result dialect. The detached original head retires after the running
lease ends. Matched values enter the complete-root result import in forward order.
Bounded fixed cons builds then prepend each imported head onto the original
resident accumulator through its exact inventory seat, preserving compound
tail identity. Empty input returns the
original accumulator after validating the compiled program. The ordinary
`match_spec_run/2` OTP wrapper reverses this primitive's result.

`select/2` shares the table match-specification compiler and bounded semantic
evaluator with `internal_select_delete/2`. It uses the same frozen read-access
cursor as object matching. Each successful clause retains its final body value,
including `false`, before advancing the candidate; the existing complete-root
result import builds the output list. Predicate deletion alone interprets the
exact atom `true` as a request to remove an object. Both consumers retain the
original table snapshot, program, and candidate across capacity retries.

`match/2` shares the standalone pattern compiler, bounded matcher, read-access
checks, and frozen table cursor with `match_object/2`. It returns successful
bindings in numeric variable order, omits unused variable slots, and emits an
empty binding list for each matching pattern without variables. Repeated
variables use the same exact comparison as object matching. Standalone ETS
patterns retain compact slots sorted by actual numeric labels, including sparse
labels above the trace matcher's separate slot bound. Each insertion shifts at
most one label per charged compiler step; storage refusal preserves its exact
continuation. Labels follow pinned OTP's wrapping C-int parser, with a negative
final value treated as literal syntax. The object compiler
retains canonical node sources, including opaque nested Store edges; a current
scheduler lease publishes a Store node through the existing constant-size
Fragment wrapper. Binding extraction preserves MagicRef payloads, binary
backing, and closure environments. Nested result lists use the bounded postfix
builder and the existing complete result import transaction.

The candidate object compiler reuses its node, edge, event, owner, and frame
storage only after the matcher is terminal and the result candidate or every
returned binding has an independent `OwnedTerm` owner. The original match
holder retains that scratch workspace across candidates; each candidate gets a
new source cursor and fresh logical indexes. A shared object program is dropped
normally, and pending, refused, or cancelled candidates do not recycle storage.

The selected `ResidentEtsOperation` path handles table creation, lookup,
mutation, information, key navigation, folds, `match/2`, `match_object`,
`select/2`, and `internal_select_delete`. Live readable hash and ordered-set
tables also expose borrowed point-read views—resolving anonymous magic-reference
handles directly from the directory guard snapshot—so bounded `member/2`, `lookup/2`,
and `lookup_element/3,4` calls that fit vacant young capacity complete in-slot
without detaching the key, while undecided, error, or oversized cases enter the
ordinary holder unchanged.
Public `first/1`, `last/1`, `next/2`, and `prev/2` share the retained raw-key
cursor and destination-owned key import. Ordered navigation uses arithmetic
term order, accepts absent anchors, and reverses the immutable cursor for
last/previous. Hash last/previous retain first/next backend order and reject
absent anchors. The cursor retains a refused object for retry; candidate keys
remain inventoried while semantic comparison yields.
It keeps table objects in owned storage and routes exact comparison and arithmetic ordering through the
resident term owner. `SelectedTraceMatchCompileWorkspace` and
`SelectedTraceMatchEvaluationWorkspace` compile and evaluate the pinned OTP
trace-pattern dialect with bounded requests. The compiler retains a detached
pattern source until the program is complete; the evaluator uses rootless
input paths and typed semantic requests. Call patterns retain the VM's
backtrace-depth option at compilation and lower current-stacktrace expressions
into depth-qualified recipes, matching OTP's compile-time clamp. Runtime
metadata providers and canonical term builders execute these recipes.

The `match_spec_test/3` lint stage indexes the same retained
owned source with the selected compiler's bounded source-index builder. Its
diagnostic records carry OTP templates, severity, and rootless node ordinals
for term-bearing messages. The report retains source-free parent links so the
interpreter resolves one link per charged step; no process word or second term
owner enters ETS. The same selected compiler and evaluator run the diagnostic
request as one source-owned transaction. OTP 29 defines warning severity but
has no active warning producer in `erl_db_util.c`. The interpreter renders
term-bearing templates through its canonical term printer and installs the
ordered result through the destination-owned terminal. Diagnostic severity,
text, and multiplicity follow OTP, as does chronology for ordered source
sequences. Map expression traversal follows the runtime's own physical map
representation. Pinned OTP `erlang:match_spec_test/3` documents an error list
without promising its order, and `maps:iterator/1` documents undefined map
iteration order. In `erts/emulator/beam/erl_db_util.c`, `dmc_map` visits a
hashmap through `hashmap_iterator_prev`; `vadd_dmc_err` and
`db_format_dmc_err_info` preserve that traversal's diagnostic chronology.
Exact cross-runtime ordering of diagnostics reached through unordered map
traversal is not established.
Match-variable labels are held as compact identities. Trace lint uses the
selected trace-variable bound; table lint follows the compiler's sparse
numeric-label grammar and source-node bound. Clause changes advance a
generation rather than scanning the previous label set. A large numeric
label cannot cause allocation proportional to its value.

Expression validation permits at most 4096 recursive descents per guard or
body expression and reports `system_limit` beyond that resource bound.
Sibling expressions and literal graphs inside `const` do not consume this
nesting budget. The syntax-node bound remains independent. OTP's
`erl_db_util.c` guards recursive expression compilation with the scheduler
stack limit; this numeric limit is DREAM's selected compiler resource bound,
not a universal OTP threshold. OTP's scheduler stack configuration and native
frame sizes can change its boundary. The pinned default scheduler accepts a
4096-level nested OR and rejects a 5000-level expression with `system_limit`,
while accepting the same deep graph inside `const`.

Ordered pagination requests also ask this compiler for key-bound metadata.
After syntax validation, one charged step per source node propagates variable
and map presence to its parent. The qualified node accessor supplies those
immutable facts without exposing a source coordinate or traversing the graph
again. Endpoint selection and partly-bound comparison remain the pagination
consumer's responsibility; this metadata alone does not choose an endpoint.

The same compiler can qualify the table match-specification dialect. It
retains general object heads, shared guard primitives, constructors and
literal roles, excludes trace-only operations, and rejects an empty table
body. The existing semantic expression consumer returns an exact-true
predicate from the final table body expression. Earlier body exceptions
produce `EXIT` values while later expressions still execute, as in OTP's
match-program body sequence. `internal_select_delete/2` checks write access
before compiling the specification, evaluates each frozen snapshot object
through this same engine, and retains exact matching objects. Bounded canonical
comparisons filter current buckets into survivors before preparing the existing
point mutation receipt. The removed-copy count changes only after publication;
a stale receipt requeries the same object without recounting committed work.
The process retains source, semantic, import and result roots through allocation
retry and retires its exact semantic continuation on cancellation.

Selected `insert/2` and `insert_new/2` accept one object or a proper list of
objects. The process holder validates every tuple and configured key position
before preparing a mutation, and retains each object and key in its complete
root inventory. List insertion advances the existing hash or ordered point
routes against an unpublished immutable successor. Only the final receipt
publishes, so an invalid member or tail cannot expose a prefix. `insert_new`
first checks the original snapshot for every source key, then inserts in source
order; duplicate keys within the input do not make that check fail. A stale
final receipt restarts against a fresh snapshot without exposing intermediate
rows. Source and prepared versions remain owned across resource refusal and
retire together on cancellation.

`ResidentEtsTable::begin_binary_info` freezes one immutable table version and
walks table-owned binary roots with a bounded cursor. `snapshot_all` freezes
public handles for `ets:all/0`; its creation-order result is a deterministic
refinement of OTP's unspecified order. `snapshot_host_table_infos` copies plain
owner, name, type, and object-count records for break output. The crashdump
variant attempts directory, metadata, and immutable store locks
without waiting; a busy or poisoned lock omits the entire ETS section before
the caller's deadline instead of risking a panic-hook deadlock.
`begin_raw_keys` exposes one owned key
per immutable snapshot step. Bag keys can repeat. The caller still needs
resident exact comparison to implement `erts_internal:ets_raw_next/2`, and
ordered sets need arithmetic ordering for absent keys. The selected hash
store's HAMT traversal order differs from OTP's linear-hash bucket traversal;
therefore this cursor alone does not establish raw hash-navigation parity.

The registry also exposes bounded host observations of `ac_tab` for application
environment and application-master startup queries. These queries retain an
immutable table version and advance through table-owned terms without a
process heap borrow. Each query advance admits one physical hash snapshot step
before any selected row work. Deleted fixation anchors return the existing
pending result. Host helpers that synchronously drain queries remain
synchronous; a bounded query step does not establish their preemption.

Binary-info reports physical snapshot work separately from unchanged semantic
term-visitor charges, including source exhaustion and attempted scan refusal.
The interpreter consumes both receipts without turning an empty fixed table
into an uncharged complete scan.

## Errors and limits

Stale or foreign table handles, denied access, and invalid key positions
produce typed failures for the scheduler to map to OTP `badarg`. Allocation
and generation conflicts remain recoverable; no half-published table becomes
visible. `max_tables` reads the effective `+e` table limit after the OTP
default floor.

Raw `Term`/`OffHeapTerm` registry, callback tables, match-spec compiler,
owner-exit hook, snapshot-file writer, and their retired tests and benchmarks
have been removed from this crate. Selected higher-level consumers must use
resident operations; no legacy registry is a fallback. Existing real-BEAM ETS
differentials remain the compatibility authority.

Binary-info traversal validates opaque Resource leaves through the retained
manifest and ignores them as non-binary allocations. It neither clones nor
closes their handles. The real `resource_table_diagnostics` fixture checks
raw-file descriptor use after the diagnostic and after table deletion against
pinned OTP.

## Dependencies and verification

The crate depends on canonical identities in `erly-symbols` and selected term
storage in `dreamvm-term`. It does not depend on the interpreter, scheduler, or
process heap. Unit tests embedded in the source modules cover directory publication and
owner exit, immutable store versions, heir transfer, binary-info cursors, and
match-spec compilation. The
real `.beam` ETS differentials exercise observable OTP behavior after the
scheduler and interpreter are linked.

Selected `ets:delete_object/2` checks write access before validating the authored
tuple and configured key position. The existing complete-root detach transaction
retains one independently owned object. Its exact survivor comparison shares
the version-qualified hash and ordered mutation protocol with select-delete.
Ordered keys use arithmetic routing while the entire object compares exactly;
all equal bag copies are removed. Missing or unequal objects return `true`
without changing the table. Result preparation precedes publication, and stale
versions requery without exposing a partial mutation.

Atomic delete-all preparation retains the exact indexed table and immutable
object generation while constructing an empty replacement. Publication checks
the same directory owner and object generation, swaps the version once, and
returns the displaced storage to the caller. That storage and its source
snapshot must retire after the resident lease ends. A refused generation keeps
the original receipt; a successful publication must retain its count through
result-import retries rather than clear the table again. The private
`internal_delete_all/2` interpreter consumer prepares its numeric count before
publication and keeps that result in the existing complete root inventory.
Successful publication transfers both the original snapshot and displaced
version to postlease cleanup. Terminal close withdraws the same owners before
Task destruction and retires them after resident and directory close. OTP
returns a non-`undefined` continuation argument unchanged after table and write
access checks; that branch performs no additional clear.

## Fixation ownership

Canonical table metadata contains the per-process nested fixation counts and
first-fixer clock values. A root-free prepared fixation receipt retains the
exact table and caller until publication or postlease retirement. This
transaction joins the same-generation hash-version mode, deleted-key anchors,
final-unfix purge, and non-owner process-exit release. Hash anchors
occupy the existing key seat with an empty object bucket; they do not
become visible rows or a second snapshot owner.

The hash prerequisite propagates the derived anchor mode through immutable
versions, exact collision routes, prepared mutations and source-preserving
refusals. A fixed point deletion publishes an empty bucket in the original key
seat. Object snapshots skip that bucket and logical counts exclude it.
The bounded clear/purge transform retains both the original version and its
unpublished successor. A refused selected mutation resumes the same route;
cursor advancement follows successful private mutation in a separate phase.
Live-key counts remain scalar even while deleted seats are retained.

Fixation preparation copies per-process counts in bounded slices under one
checked metadata revision. First/final transitions prepare a generation-bound
hash replacement; commit takes directory, metadata, then storage guards and
publishes without allocation. The actual first successful commit supplies the
clock sample. The receipt retains its source snapshots and displaced PID
vector for postlease retirement. Fixed-table clear receipts advance the same bounded transform before their
replacement becomes committable; ordinary clears retain constant preparation.
Canonical hash key cursors return the retained key and a live-bucket flag, so
navigation can validate a deleted anchor without exposing it as a live row.
The interpreter advances fixed clear preparation before its result build and
raw navigation skips empty anchors while accepting a deleted fixed key as a
navigation origin. Bounded fixation-info builders encode the canonical
snapshot through the existing inventoried result tail. Ordinary unfixed
mutations retain their existing behavior.

Exit fixation preparation admits the sorted existing live directory identity cohort
before irreversible cleanup. Subsequent steps resolve nonreused internal
identities, so rename or atom reuse cannot redirect the release. Each retained
receipt removes the exiting caller's whole nested count through the same
revision and hash-generation gates; this cleanup purpose does not require the
caller's current private-table read access. A stale request can be prepared
again while its old sources remain explicitly owned for postlease retirement.
The terminal consumer must settle and retire each receipt and displaced
version before advancing the next identity, then run owner deletion or heir
transfer. Ordinary local scheduler teardown uses the same release receipt
before resident close, while committed whole-VM immediate halt deletes owned
tables without heir publication.

The private default-off `fixation-exit-presence` experiment first probes an
exit-only release receipt for its caller under the captured metadata revision,
at most the supplied number of fixer entries per advance. An absent caller
retains an empty no-change preparation and still passes the original commit
requalification. A present caller admits the original complete replacement
buffer outside metadata guards before the ordinary bounded copy and hash-mode
transition. Refused copy capacity resets the unpublished scalar probe for fresh
capture; stale and postlease retirement use the original receipt protocol.
Ordinary fixation calls retain their copy route. The probe adds member-path
work and private phase state, so selection requires matched runtime and memory
evidence, not an inferred allocation or application gain. Owning laws exercise
bounded steps, revision and identity refusals, nested counts and final anchor
purge; they do not inject allocator failure.

Fixation info preparation captures revision, list length, total and first-fix
clock roles under the metadata guard, then admits its detached list storage
outside that guard. Observation advancement copies only the supplied budget
of PID/count entries and rejects a changed revision without discarding copied
sources. Result builders borrow the completed observation while its exact
table remains retained until postlease retirement. The scalar `fixed` query
reads the canonical total directly. The old eager PID-list snapshot is removed;
safe-fixed result encoding uses the interpreter's bounded info consumer.

Hash pagination uses the canonical HAMT head's sixteen low-hash-nibble slots.
These physical bucket identities survive insertion, fixed deleted anchors,
and bitmap-to-array head representation changes. This is DREAM's existing
backend geometry, not a claim that its bucket count equals OTP's linear hash
storage. A resumed call qualifies the current table and opens a fresh version
at a checked slot coordinate. Bounded advancement reports seek/key/object work
and whole-slot boundaries; deleted anchors consume work without returning rows.
Only the next scalar slot and ordinary result/program roles enter the public
continuation. The call-local cursor retains its entire original source until
postlease retirement, including after logical exhaustion.

`info(stats)` reports the current hash version's sixteen physical head slots,
including empty slots. Occupancy includes live bag copies and retained empty
fixation seats; the kept-item field counts those seats. The mean and deviation
come from that same slot histogram. No C BEAM linear-hash capacity or growth
policy is synthesized. Ordered sets return `false`, as in OTP's internal
statistics format (`lib/stdlib/src/ets.erl`, `info/2`, and
`erts/emulator/beam/erl_db_hash.c`).

Trace clause heads follow OTP's array-matching dialect for call, send and
receive patterns: tuple or argument-list heads, or a sole variable or
underscore. Argument lists end in nil or an underscore prefix tail. The
compiler validates that spine in bounded steps; nested message patterns keep
their general graph semantics. ETS object and table match-spec heads retain
their separate dialect. OTP `erl_db_util.c` selects DCOMP_TRACE for all trace
subjects and rejects other non-special root heads before publication.

`give_away/3` validates the original table before recipient arguments, then
moves its owner under the same canonical directory claim used by owner exit.
The original handle, recipient and arbitrary gift remain in the admitted
receipt until commit. The captured recipient ingress and transfer move into
the caller's existing retirement token; ordinary completion and terminal
cleanup publish `ETS-TRANSFER` after resident and registry loans end. Rows,
heir metadata and table identity are preserved.

## Core-Heap Re-Hosted Registry and BIF Surface

Alongside the resident legacy registry kept for existing callers,
`dreamvm_ets::core_rehost` (`#![forbid(unsafe_code)]`) provides `CoreEtsRegistry`
and `CoreEtsTable` directly over `dreamvm-core-heap::ets_full` (`EtsTable`,
`DetachedRow`, `CompiledMatchSpec`, `SelectContinuation`) and `dreamvm-core-bif`
(`BifCtx`, `CoreBifEnv`, `CoreBifEntry`):

- **Zero-staging storage**: table objects, heir/gift payloads, compiled match
  specifications, and key-bound `ordered_set` continuation anchors live directly
  in `SPACE_DETACHED` slabs accounted per table under `OriginAlloc<Ets>`,
  returning to zero live bytes when destroyed.
- **VM-wide table directory**: named atom-keyed tables (`ets:whereis/1` returns
  a `#Ref` handle; `ets:all/0`, `ets:rename/2`, `ets:setopts/2`), `Public` /
  `Protected` / `Private` access checks, `{heir, Pid}` silent transfer and
  `{heir, Pid, Data}` `'ETS-TRANSFER'` owner-exit handoff without holding
  internal locks across liveness callbacks, `give_away/3` transfer production,
  nested per-process `safe_fixtable/2`, and 15-field `ets:info/1,2` metadata.
- **Complete OTP 29 BIF surface**: `CORE_ETS_BIF_TABLE` exposes 43 `CoreEtsBifFn`
  entrypoints (`ets_bif_*`), including `internal_delete_all/2`,
  `internal_select_delete/2`, `internal_request_all/0`, `match_spec_compile/1`,
  `is_compiled_ms/1`, and `match_spec_run_r/3` used by `stdlib`'s `ets` module,
  while `CORE_ETS_COMPAT_BIF_TABLE` provides matching `#[bif]`-backed
  `CoreBifEntry` wrappers via `with_active_core_ets_registry` or
  `bind_core_ets_registry`.


