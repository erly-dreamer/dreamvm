# Boundary-operation fast paths: compound map queries and remote calls

Design for leads 1 and 3 of the
[compile throughput record](compile-throughput-operation-costs-2026-10-18.md).
Lead 2 (allocation) is out of scope. This is a design record, not a
measurement record; the new numbers below are spot measurements taken to
check the leads' premises before designing against them.

## Method and corrections to the input record

The input record measured the cargo `test` profile. The workspace
`Cargo.toml` sets `[profile.test] opt-level = 1, debug-assertions = true,
overflow-checks = true`, so its absolute counts are not release counts. The
numbers here come from `~/dream-dream-integ-disk/release/dreamvm`, built at
08:20 on 2026-10-18 from this branch, one commit before `c9e626c2a` (the
debit-retirement copy fix). Default features, so the bounded native-code
candidate from `dreamvm-jit-cranelift` is active. Counts are `instructions:u`
deltas between N=10 and a large N, as in `op-cost-instructions.py`. The probes
are throwaway modules in the session scratchpad; the lane should promote the
useful ones into `scripts/perf-rigs/`.

Three premises in the input record do not hold:

1. **Lookup cost is not linear in map size.** It is a step function of
   representation and key depth. Cost tracks the number of times the
   operation leaves the scheduler slot, not the number of keys.
2. **The "remote call" probe makes a local call.** `op_cost_probe.erl` runs
   `rm(N,_) -> rm(N-1, id(N))`, a non-tail *local* call. Its 12k is the cost
   of a local non-tail call from a native-candidate integer loop.
3. **Trace preflight is not the cost.** It is already gated on
   `selected_call_trace_is_idle`; in release it is under 0.2% of a call.

### Per-operation measurements (release)

`cs/op` is the `statistics(context_switches)` delta per operation, which
DREAM counts as opened process slots. OTP 29.0.5 on the same probes reports 0
for every row except `erlang:yield/0`.

| Probe | Instructions/op | cs/op | Reductions/op (OTP) |
|---|---:|---:|---:|
| `maps:get(K, M)`, atom key, 3 keys (inline path) | 6,891 | 0 | |
| `maps:is_key`, integer key, 4 keys | 77,043 | 2 | 4.4 (1.0) |
| `maps:is_key`, integer key, 64 keys (`from_list`) | 77,087 | 2 | 3.4 (1.0) |
| `maps:is_key`, `{v, I}` key, 4 / 64 / 256 keys (`from_list`) | 81,621 / 85,160 / 103,082 | 2 | 14.5 (1.0) |
| same key, 32-key map built by `M#{K => V}` | 83,763 | 2 | 15.0 |
| same key, 64 / 256-key map built by `M#{K => V}` | 293,899 / 310,100 | 6 | 20.1 (1.0) |
| `{v, {I, a}}` key, 4 / 32 / 64 keys | 318,853 / 319,512 / 320,475 | 6 | 33.1 (1.0) |
| `sets:is_element`, `#v{}` element, 64 (`sets:from_list`) | 94,825 | 2 | 16.5 (3.0) |
| `sets:is_element`, 64 (`sets:add_element` fold) | 306,825 | 6 | 22.1 |
| `X =:= Y`, both `{v, 2}` built at run time | 120,943 | 3 | 35 (1.0) |
| `erlang:yield/0` (one slot round trip) | 34,743 | 1 | |

Compiling `orddict.erl` (614 lines) with `[to_kernel, binary]`: DREAM opens
321,843 slots, OTP 1,636. DREAM executes about 49.7G user instructions after
startup. At roughly 35k to 45k per round trip, slot exits are on the order of
11G to 14G, a quarter of the compile. This is the ceiling for the
slot-exit part of lead 1 and for compound `=:=`, not a measured gain.

### Call measurements (release)

Interpreter path: a 1000-element list traversed repeatedly, so list building
is outside the loop.

| Probe | Instructions/element |
|---|---:|
| traversal only (`l0([_|T], A) -> l0(T, A)`) | 3,618 |
| plus a local non-tail call `id(x)` | 9,449 |
| plus a remote call `?MODULE:id(x)` | 11,286 |

So a local non-tail call costs about 5.8k, and a remote call about 1.84k more
than that. From a native-candidate integer loop (`rm(N-1, ?MODULE:id(N))`) a
remote call costs 42,961 against 10,244 for the same loop with a local call.
That 33k difference is the native-to-interpreter external call boundary, not
export resolution (see 3c).

## Common root cause: leaving the slot

Every row with a nonzero `cs/op` above pays a full scheduler round trip per
exit. The release self-profile of the integer-key `maps:is_key` loop is
dominated by slot machinery rather than map work:
`ProcessPublication::resolve_route_key` (5.2%), `msacc::transition_home_phase`
(4.2%), `VmClock::observe` (2.7%), `ProcessPublication::generation_key`
(2.4%), `run_one_slot` (3.7% together), `drop_in_place<ResolvedPidRoute>`
(1.2%), `service_offline_owner_transfers`, `deliver_async_io_messages`. The
map engine itself (`start_or_resume_lexical_semantic_sources_inner`,
`compare_flat_lookup_immediate_word`) is a few percent.

The reseat validation runs a pid-directory lookup twice per re-entry:
`ResidentStore::prevalidate_extracted_with_runtime`
(`crates/dreamvm-sched/src/resident_store.rs:7916`) calls
`directory_generation_with_runtime` and `resolve_route_with_runtime`, each an
`RwLock` read, a SipHash `HashMap` lookup and, for the route, an `Arc` clone
and drop (`crates/dreamvm-process/src/live_set.rs:829`, `:896`).

Two levers follow. Lead 1 removes exits by deciding bounded queries inside one
immutable read loan. Cheapening the round trip itself is a separate lead
(3c below); it would help every remaining exit, including the engine fallback
and ordinary yields.

## Lead 1: compound-key map queries and exact equality

### Root cause

1. **Only one narrow case is inline.** `try_dispatch_selected_map_query_bif`
   (`crates/dreamvm-interp/src/dispatch/maps.rs:280`) decides inline only for
   `maps:get/2`, `erlang:map_get/2` and `maps:get/3`, only for an immediate key,
   only on a Flat map in canonical build order, and only when the key is found
   (`:302-346`, through `RegionSetTermRef::project_immediate_flat_map_field_into`,
   `crates/dreamvm-term/src/execution_word/region_set/storage/term_ref.rs:1132`).
   `maps:is_key/2` and `erlang:is_map_key/2` never take it. The
   `get_map_elements` opcode has the same found-only immediate block
   (`dispatch/maps.rs:740-760`). `sets:is_element/2` in OTP 29 compiles to
   `{bif,is_map_key,{f,0},...}`, so the compiler's hottest query has no inline
   path at all.
2. **Everything else builds a resumable holder and leaves the slot.**
   `prepare_selected_map_query_bif` installs a `ResidentGetMapElementsHolder`
   and returns a settlement request. The dispatch loop offers it to
   `try_settle_lexical_get_map_elements`
   (`crates/dreamvm-interp/src/resident/lexical.rs:643`), which returns the
   request unchanged unless the holder kind is the `GetMapElements` opcode
   (`:649-654`). The request escapes `run_slot` to
   `install_running_get_map_elements_settlement`
   (`crates/dreamvm-sched/src/process_kernel.rs:33783`).
3. **The engine yields at every capacity, root and phase boundary.**
   `start_or_resume_get_map_elements_settlement`
   (`crates/dreamvm-interp/src/resident/map.rs:1496`, slice budget 64 at
   `:1502`) returns `Service` for each `Need*Capacity`, a
   `NeedResidentSemanticRoot` for every boxed descendant that has to be
   rooted before it is read, and `Pending` at the HAMT hash-to-collision
   handoff (`start_or_resume_routed_map_lookup`,
   `crates/dreamvm-term/src/execution_word/region_set/storage/owner_map_semantic.rs:1891`,
   `ReadyHash` becomes `Pending` at `:2086-2101`). The kernel answers each with
   `Retry` or `Installed`, which ends the slot. The scope doc states the
   contract directly: "Each distinct resident or Hybrid child returns to the
   existing owner and capacity admission loop" (`docs/crates/dreamvm-term.md`,
   rooted semantic comparisons).
4. **Put-built HAMT maps add exits.** Keys stored in the immutable Store base
   or overlay (built by successive puts) need candidate root admission before
   comparison, which is why the same key costs 2 exits against a
   `from_list` map and 6 against a put-built one. The compiler builds its sets
   with `sets:add_element/2`, so it sees the 6-exit case. That matches the
   input record's 326k for `sets:is_element/2`.
5. **Compound `=:=` takes the same route and is capped at one read per slot.**
   `shared_selected_equality` (`resident/lexical.rs:1407`) decides only
   immediate pairs inline (`:1420-1458`); everything else enters
   `shared_selected_semantic_pair`, which refuses a second engine read in the
   same lease (`read_used_this_lease`, `:781`) by returning
   `LexicalSemanticService`, a slot exit.

Large maps do hash compound keys: the HAMT route hashes with the rooted
engine and then walks overlay-first collision candidates. Lookup is not a
linear scan of a large map. Flat maps are scanned, as in OTP.

### What OTP does

- `erts_maps_get` (`erts/emulator/beam/erl_map.c:185-223`): a Flat map is a
  linear scan, word comparison for an immediate key and `EQ` otherwise. A
  hashmap computes `erts_map_hash(key)` and walks `erts_hashmap_get`
  (`erl_map.c:2423`), comparing the leaf or each collision entry with `EQ`.
- `maps_is_key_2` (`erl_map.c:1185`) and `is_map_key_2` are the same call
  returning a boolean.
- `eq` (`erts/emulator/beam/utils.c:1125`) is iterative over an explicit
  stack, starts every visit with the `is_same` identity shortcut (`:1133`),
  and compares floats by bit pattern (`:1422-1434`), so `0.0 =/= -0.0`.
- None of this yields or charges reductions. On the probes above OTP reports
  0 context switches and 1.0 reductions per loop iteration (the tail call),
  so the query itself costs 0 reductions.

There is no OTP work bound to copy. Any finite inline bound in DREAM is at
least as preemptive as OTP.

### Design

Decide every map query and exact equality inline, under one immutable term
read loan, when it completes within a fixed work bound. Otherwise fall back to
the existing engine with no state changed.

**Term crate (`dreamvm-term`, `storage/term_ref.rs`).** Two read-only
operations on `RegionSetTermRef`, each taking the other operand as either a
resident `RegionSetTermRef` or an `ActivatedModuleLiteralTermRef`, and a
`&mut InlineWork` counter:

- `exact_equal_bounded(...) -> Result<Option<bool>, RegionSetTermProjectionRejection>`.
  `None` means undecided. It generalizes the existing `borrowed_word_equal`
  (`term_ref.rs:3535`), with three changes: a fixed-capacity task stack
  instead of `Vec` plus `HashMap` (no allocation; overflow is undecided); the
  `is_same` shortcut on identical words (OTP `utils.c:1133`); and coverage of
  every representation the non-yielding `semantic_equal_with_limit`
  comparator already reads (Direct, External descriptors, Fragment and Store
  sources through `LiveRegionSemanticSource`). Scalars go through the one
  existing comparator, `persistent_map_store::scalar_equal_with(.., Exact)`.
  Cycle detection is dropped: valid terms are acyclic, and a malformed cyclic
  graph exhausts the bound and reaches the engine, which still reports it.
- `exact_map_query_bounded(...) -> Result<InlineMapQuery, ...>` with
  `InlineMapQuery::{Present(Option<ExecutionWord>), Absent, Undecided}`.
  - Flat: scan every stored key, as `erts_maps_get` does. Immediate query keys
    compare through the qualified same-VM word comparison that
    `compare_flat_lookup_immediate_word` already implements; compound keys
    use `exact_equal_bounded`. Absence is certified only by a complete scan,
    so physical order (`FlatMapPhysicalOrder`) plays no part. This also lifts
    the restriction that made the current fast path found-only.
  - HAMT: compute the key hash with the same producer the rooted engine uses
    for `ReadyHash`, driven to completion under the bound, then reuse
    `store.prepare_map_update_query_route(hash)` and the overlay
    `prepare_query_route(hash)` exactly as `map_update_candidate_count`
    (`owner_map_point.rs:257`) does, overlay first, comparing candidates with
    `exact_equal_bounded`.
  - `Present(Some(word))` only when the stored value is already an
    owner-qualified resident word, checked with
    `validate_decoded_owner_term_in_source` as the current fast path does.
    A Store-base value that would need importing is `Present(None)`.

**Interpreter (`dreamvm-interp`).** One helper, called before any holder,
barrier or debit exists:

- `maps:is_key/2`, `erlang:is_map_key/2`, and the `has_map_fields` opcode:
  `Present(_)` and `Absent` both settle inline with the `true`/`false` atom.
- `maps:get/2`, `erlang:map_get/2`: `Present(Some(word))` settles inline.
  `Absent` (a `{badkey, K}` exception) and `Present(None)` fall back.
- `maps:get/3`: as above; `Absent` settles inline when the default operand is
  an immediate or resident word.
- `get_map_elements`: all keys are decided before any destination is
  written. All present with resident values settles; any absent branches to
  the fail label; anything undecided falls back for the whole instruction.
- `maps:find/2`, `maps:take/2`: unchanged in this lane. Their results
  allocate, which is lead 2's territory.
- `is_eq_exact`, `is_ne_exact` and the `=:=`/`=/=` BIF bodies
  (`dispatch/guards.rs:33`, `:57`, through `shared_selected_equality`): after
  the immediate probe, try `exact_equal_bounded` before
  `shared_selected_semantic_pair`.

The inline loan is `terms.with_term_read_loan`, the same lender the current
fast paths use repeatedly within one slot. It does not set
`read_used_this_lease`.

**Work bound.** `INLINE_EXACT_WORK = 4096` visited words, shared by hashing
and comparison within one instruction. The value is a latency policy:
results are identical with or without the bound, and only preemption
granularity changes. Under ADR 0051 it is a reversible integration threshold
and goes to the continuation plan rather than a tournament. Compiler keys are
records of a few words, far below it.

**Reductions.** The inline path charges nothing beyond the instruction's
ordinary cost, which matches OTP. The fallback keeps its current work debits.
Those debits are an existing reduction divergence (14 to 35 reductions
against OTP's 0 on these probes), and `docs/stewardship/performance.md` counts
reduction behaviour as observable. This lane fixes the inline cases. The
fallback divergence goes on the upstream-footgun/backlog list as its own item.

### Invariants and enforcement

- **I1, nothing survives the loan.** No allocation, collection, or yield can
  happen inside it, so no rooting is needed. The only word that leaves is a
  found value, owner-validated and written to its destination before the loan
  ends. This is the contract of the existing immediate fast paths. Enforced
  by the signatures: both term operations take `&self` on an immutable view
  and return values.
- **I2, an undecided attempt is pure.** It creates no holder, barrier, root,
  or debit, so the fallback starts from exactly the pre-instruction state.
  Enforced by calling the helper before `prepare_selected_map_query_bif`, and
  by a `debug_assert` that the holder, the lexical workspace and `fcalls` are
  unchanged on `Undecided`.
- **I3, one exactness law.** Scalar comparison goes only through
  `scalar_equal_with(.., Exact)`. No new numeric or float comparison code.
- **I4, hash parity.** The inline hash equals the rooted engine's hash for
  every term. A property test asserts it.
- **I5, qualification.** The same same-VM checks as today
  (`module.belongs_to_vm`, owner/publication identity). Anything foreign or
  unsupported is undecided.
- **GC and rooting** are unchanged for every case that falls back. The engine
  stays the only resumable authority. It still protects holders across
  collection, and its tests stay as they are.

### Failure modes

- Bound exceeded or stack overflow: fallback, so correct and as slow as
  today. Covered by tests with keys larger than the bound and deep sharing
  (`{X, X}` nested 20 deep).
- Malformed storage: undecided, and the engine reports it as today. There is
  still one error path.
- A comparator or hash bug would give a **silent wrong answer**. This is the
  real risk. It is mitigated by inline-against-engine property tests on
  generated terms and maps, and by the OTP differential corpus.
- Overlay-first shadowing (a later put or remove over a Store base entry):
  reusing the existing route objects keeps the semantics. The differential
  corpus covers update and remove sequences.

### Test plan

Failing-first, as real `.beam` fixtures with an OTP oracle in
`dreamvm-cli/tests`:

1. **Slot-exit parity.** A fixture runs 1000 iterations each of
   `maps:is_key`, `is_map_key`, `sets:is_element`, `#{K := _}` matches, and
   `=:=` on compound keys, against Flat, `from_list` HAMT, and put-built HAMT
   maps. It asserts that the `statistics(context_switches)` delta is 0, as in
   OTP. It is red today (2 to 6 per operation).
2. **Reduction parity.** The same loops assert that the
   `process_info(self(), reductions)` delta per iteration equals OTP's. It is
   red today (3.4 to 35 against 1.0).

Green before and after, to lock semantics (the scratchpad `sem.erl` corpus
already matches OTP byte for byte on the current binary):

3. Keys `1`, `1.0`, `0`, `0.0`, `-0.0`, `1 bsl 70`, `-(1 bsl 70)`, `float(1 bsl 70)`,
   heap and refc binaries, sub-binaries and bitstrings (`<<1:3>>`), strings,
   improper lists, nested tuples mixing integers and floats, maps as keys
   (Flat and HAMT, with `1` versus `1.0` values), pids, refs, local and
   export funs, ports, an external pid from `binary_to_term`, `[]`, `{}`.
   Queried against maps built by `from_list`, by successive puts, by
   `M#{K := V}` updates, by `maps:remove`, as module literals, received in a
   message, read from ETS, and from `persistent_term`. Sizes 0, 1, 32, 33, 64,
   1000. Keys both resident and literal. Every query kind listed in the
   design.
4. A key over the bound and a deep `{X, X}` DAG: same answer as OTP.
5. Lookups interleaved with forced collections (small `min_heap_size`, with
   allocation between lookups).

Unit and property tests in `dreamvm-term`:

6. `exact_equal_bounded` against `exact_equal` and the resumable pair engine
   on generated term pairs, including near-misses (same shape, one leaf
   `1` versus `1.0`).
7. `exact_map_query_bounded` against the routed engine on generated maps,
   including forced-collision HAMT routes.
8. Inline hash equals rooted hash.

### Commit sequence

1. `test(dreamvm-cli): pin compound map query and equality semantics against OTP`
   (tests 3 to 5, green).
2. `test(dreamvm-cli): require zero slot exits and OTP reductions for bounded map queries`
   (tests 1 and 2; a known-red checkpoint naming the next step).
3. `feat(dreamvm-term): decide exact equality inside one read loan`
   (tests 6; scope doc).
4. `feat(dreamvm-term): decide exact map queries inside one read loan`
   (tests 7 and 8; scope doc).
5. `perf(dreamvm-interp): settle compound is_eq_exact and =:= inline`.
6. `perf(dreamvm-interp): settle bounded map queries inline` (turns 1 and 2
   green for every case except `find` and `take`). Delete both found-only
   immediate blocks in `dispatch/maps.rs` and
   `project_immediate_flat_map_field_into` once nothing else calls it.
7. `docs(perf): record the inline map query run` with release counts for
   every probe, the compile slot count, and the compile instruction delta.

`just gate` after 6, workspace nextest after 6, one preflight after 7.

### Expected gain and risk

Per operation: a compound-key `is_key`, `is_map_key` or `sets:is_element`
should fall from 80k to 320k to the cost of the existing inline
`maps:get` row (about 7k for the whole iteration), and compound `=:=` from
121k to a similar figure. That is 10 to 45 times on these operations,
consistent with the input record's estimate. On the compile, the bound is the
slot-exit share (about a quarter of instructions on `orddict`). The share
attributable to these operations is not yet known. Step 7 measures it as
slot count before and after, so the gain is reported as a measured number,
not this estimate.

Risk: medium. It is semantic, not structural: a wrong answer is silent. The
property and differential tests are the gate. Structurally the change is
additive in front of an unchanged engine.

## Lead 3: non-local call cost

### Root cause

For an interpreter remote call (about 7.7k), the call and return themselves
(about 5.8k) are shared with local calls. The remote-specific 1.84k is:

- **A global lock per call.** `resolve_direct_mfa_target`
  (`crates/dreamvm-interp/src/lib.rs:8166`) locks the VM-wide
  `Mutex<CodeServer>` on every call and runs `admit_current_module`
  (`crates/dreamvm-code-server/src/registry.rs:693`): a SipHash `HashMap` get
  by `Atom` and an `Arc` clone of the callable record. Then it runs
  `resolve_exported_function`. A per-callsite cache already exists
  (`resolve_export_call_cached`, `lib.rs:8066`, slots in
  `crates/dreamvm-ir/src/module.rs:883-924`), but only the registry-free
  compatibility path uses it. The live code-server path never does. Beyond
  the instructions, this serializes every remote call on every scheduler
  through one mutex and one shared refcount line. That contention is not
  measured yet.
- **The intercept chain runs per call.**
  `dispatch_resolved_mfa_after_preflight` (`lib.rs:16197`) does string
  comparisons on module and function names (`inet`, `gen_udp`, socket
  wrappers, `native_entry_intercept_kind`) and runs `bif_table.lookup` and
  `process_bif_table.lookup` (`mfa_index_get`, `ProcessBifTable::lookup`) for
  a call whose loader hints already say "no BIF". `native_target_needs_autoload`
  repeats the lookups. For a plain user call, all of this is a fixed miss.
- **Trace preflight does a lookup before its gate.**
  `selected_call_trace_preflight_surface` (`lib.rs:12781`) runs
  `function_at_ip` (a binary search) before `selected_call_trace_is_idle`
  (`:12788-12792`). That is about 2% of a call. Otherwise the idle gate already
  exists, so a "no trace patterns" gate would gain little.

In release profiles the named suspects each take 0.4 to 1.4% of a call
iteration: `function_at_ip`, `module_name`, `take_instruction_action`, hash
lookups. None dominates.

### What OTP does

The loader resolves each import to an `Export*` once
(`erts_export_get_or_make_stub`, `erts/emulator/beam/export.c:228`).
`call_ext` is `DISPATCH_EXPORT`, which jumps to
`ep->dispatch.addresses[erts_active_code_ix()]`
(`erts/emulator/beam/emu/macros.tab:175-183`), with no lookup and no lock.
Loading writes the staging index and `erts_commit_staging_code_ix`
(`erts/emulator/beam/code_ix.c:124`) flips the active index. Undefined
functions, `on_load` deferral and global call tracing are export
*trampolines* (`export.h`, `trampoline.not_loaded` and `.breakpoint`).
`delete_code` points a deleted module's exports at `op_call_error_handler`
(`erts/emulator/beam/beam_bif_load.c:2410-2441`). Local call tracing is a
breakpoint in the callee's code info, independent of the export.

### Design

**3a. Callsite target cache on the code-server path.**

- `CodeServer` owns `callable_epoch: Arc<AtomicU64>`. Every write to a
  module entry's `callable` field goes through one `ModuleEntry` setter, which
  bumps the epoch with `Release` after the write, under the server mutex
  already held. Today there are 13 writers across `registry.rs`,
  `registry/entry.rs` (`demote_current`, `:329`) and
  `registry/native_generation.rs:621`, covering first load, upgrade,
  `delete_module`, `on_load` commit and abort, rollback restore, and native
  generation commit. Making the field private to `entry.rs` turns a missed
  bump into a compile error rather than a stale cache.
- `dreamvm-interp` keeps one slot per call-site instruction in each
  activated module: an `ArcSwapOption` of `{epoch, observer, entry_ip}`.
  `observer` is the existing weak `CallableGenerationObserver`
  (`registry/callable.rs:89`). The slots live in the interpreter, not in
  `dreamvm-ir`, because the observer is a code-server type and `ir` sits
  below it.
- Hit: load the epoch with `Acquire`, compare it with the slot, and upgrade
  the observer to a lease. That is one atomic load, one compare, and one
  refcount increment, the same increment the current path already pays. Any
  mismatch or failed upgrade takes the current mutex path and refills the
  slot.
- Only `CurrentExport` results are cached. `CurrentMissingExport` and
  `Absent` always take the slow path, so autoload, `process_flag(error_handler)`,
  `'$handle_undefined_function'/2` and `undef` keep their single
  implementation.
- Once the cache serves both paths, delete `resolve_export_call_cached` and
  the `dreamvm-ir` `ExportCallCacheSlot`, and fold the registry-free path into
  the same epoch. That leaves one cache mechanism (ADR 0048: no second
  authority).

**3b. Callsite classification.** On the first call through a site, record
`PlainUser` when the `ExtFunc` has no static or process BIF hint, both BIF
tables miss, and the MFA is outside the fixed string-intercept set. A
`PlainUser` site skips the static intercept chain. The dynamic per-call
checks (`saved_call_refresh_pending`, `save_calls_depth`,
`any_breakpoint_active`, and the named trace and ETS-fold replay preflight)
stay per call because they are flags. The lane must first prove that both BIF
tables are immutable for the VM's lifetime. If one can grow (NIF or runtime
BIF registration), the classification also keys on that table's generation.
Also move the idle-trace gate before `function_at_ip` in
`selected_call_trace_preflight_surface`, keeping a `debug_assert` for the
label-validity check that the move skips.

**3c. Native-candidate external calls (flagged, not designed).** The 33k
extra for a remote call from a native-candidate loop comes from the external
caller park and reseat (`PreparedNativeExternalCaller::park`,
`NativeLocalCallLoan::park_external_caller`, `ResidentStore` prevalidate,
unlink and restore). The pid-route validation that dominates every slot
round trip is 37% of that loop's profile (`resolve_route_key` 23%,
`generation_key` 8%, `ResolvedPidRoute` drop 5.6%). The fix belongs to
selected native execution (ADR 0050) and the resident store. It is probably a
seat-local generation check in place of two directory lookups per reseat. It
would also cheapen every fallback exit from lead 1. Recommend it as its own
lead, sized next.

### Semantics on each axis

- **Code upgrade.** The commit installs the new current before it bumps the
  epoch, so a caller that observes the new epoch misses and reads the new
  current. OTP guarantees that once a load returns (after thread progress),
  causally later calls see the new code. In DREAM, causality between the
  loader and any caller runs through a mailbox or the loader's own program
  order. Both carry the `Release` and `Acquire` edge, so the same guarantee
  holds. A concurrent, causally unrelated call may still use the old
  generation, which OTP also allows. Local calls keep running the old
  generation; nothing changes for them.
- **Purge.** The slot holds only a weak observer, so it never pins old code,
  and `check_process_code` and soft purge see exactly what they see today.
  Purging an old generation does not change the current one. Deleting the
  current one bumps the epoch.
- **`on_load`.** A pending candidate is not callable (`pending_module` is
  separate from `admit_current_module`), so nothing is cached for it. Commit
  or abort writes `callable` and bumps.
- **Call trace and `trace_pattern`.** The cache resolves only the target. The
  trace preflight still runs on every call with the resolved owner and entry,
  so enabling or disabling global or local patterns, `call_count`,
  `call_time`, and `return_trace` behave as today. No trace invalidation is
  needed.
- **Breakpoints (`int`, `error_handler:breakpoint/3`).** These are gated by
  `any_breakpoint_active` ahead of the cached step, so they are unchanged.
- **Fun calls.** Local funs dispatch through their own callable generation,
  which this cache does not touch. Export funs and `apply/2,3` keep
  `resolve_dynamic_mfa_target`, still under the mutex. Moving them to an
  OTP-shaped VM export table is the follow-on that removes the lock entirely.
  It is noted here and not designed, because it reshapes code-server
  publication alongside the C1 callable-generation work.

### Test plan

Failing-first:

1. A `dreamvm-code-server` unit test for each `callable` writer, asserting
   that the epoch advanced. It is red until the setter exists, and it fails
   again if a future writer bypasses it.

Differential against OTP, green before and after, as real fixtures:

2. Upgrade while running: a process loops on `?MODULE:f()` while another
   process loads v2 and messages it; after the message, the loop returns v2's
   value. A local-call loop keeps returning v1.
3. `code:delete/1` then `code:purge/1` mid-loop: `undef` with OTP's
   stacktrace; `process_flag(error_handler, M)` and
   `'$handle_undefined_function'/2` reached as in OTP.
4. `on_load`: a second process calls into the module while `on_load` runs,
   then after it succeeds and after it fails.
5. `erlang:trace_pattern` with `[global]` and `[local]`, and `call_count`,
   switched on and off mid-loop at a call site that is already cached.
   Expect the identical trace message sequence and counts.
6. Export funs and `apply/3` across a reload.

Performance:

7. Per-call release counts for local, remote and export-fun calls.
8. A scaling probe: eight processes in remote-call loops at `+S 1` against
   `+S 8`. Compare `instructions:u` and `cycles:u` per call before and after
   to expose the mutex.

### Commit sequence

1. `test(dreamvm-cli): pin remote-call upgrade, purge, on_load and trace behavior against OTP`
   (tests 2 to 6).
2. `refactor(dreamvm-code-server): route callable writes through one epoch-bumping setter`
   (test 1; scope doc).
3. `perf(dreamvm-interp): resolve remote calls through a callsite target cache`.
   Delete `resolve_export_call_cached` and the `dreamvm-ir` slots.
4. `perf(dreamvm-interp): skip the static intercept chain at plain user call sites`,
   with the trace-gate reorder.
5. `docs(perf): record the remote call run` (tests 7 and 8).

### Expected gain and risk

Per remote call: removes most of the 1.84k remote-specific cost, about 15 to
20% of an interpreter remote call. The call and return cost (5.8k) is
untouched; it is not export resolution. On the compile, the gain is small,
roughly 1 to 3%, if a third of the 5.9M calls are remote. The larger
unmeasured gain is removing a global mutex from every remote call under
multiple schedulers. Test 8 decides whether that is real.

Risk: low to medium. The semantic surface is the epoch discipline, and step 2
makes it a compile-time property. The memory-ordering argument is the one the
existing `publish_code` comment already relies on
(`crates/dreamvm-sched/src/module_registry.rs:303-316`).

## Where the 5.8k call cost goes (for the next lead)

The release self-profile of the local non-tail call loop puts libc `memmove`
first (about 23% of the run). This binary predates `c9e626c2a`, which removed
the largest per-instruction copy, so re-measure on the tip first. Next is the
native-entry probe that runs on every call (`should_nominate`,
`selected_native_local_call_entry` and `probe_integer_entry`, about 4%).
`function_at_ip` and `function_instruction_range` follow. List
deconstruction costs 3.6k per element on its own. None of these are leads 1
or 3. They are recorded so the next measurement starts from them.

## Conflicts and coordination

- **ADR 0048.** Neither change adds a selector, shadow or second authority.
  The inline map and equality path is a pure, bounded pre-decision in front
  of the unchanged engine, which remains the only resumable authority. The
  call cache replaces the registry-free cache instead of adding one beside
  it. Neither ships behind a feature flag.
- **ADR 0051.** `INLINE_EXACT_WORK`, the global (rather than per-module)
  callable epoch, and the slot layout are reversible policy and go to the
  continuation plan. Neither lane is a tournament.
- **ADRs 0013 and 0049.** No new `unsafe`. The term operations reuse the
  existing audited descriptor accessors (`map_update_hamt_descriptor_with_open_source`,
  `LiveB5Source`) and add none.
- **C1 cutover.** Lead 1 edits `dispatch/maps.rs`, `dispatch/guards.rs`,
  `resident/lexical.rs` and `storage/term_ref.rs`. Those are the same BIF,
  literal and lexical dispatch files the selected C1 arm reworks (per-word
  validation, Err-unwind per BIF and literal, and the compound BIF argument
  copy at `interp/lib.rs:15724` on that branch). Sequence the lanes or fix a
  file boundary before both start. Lead 3 touches callable-generation leases.
  The cache deliberately holds only the weak observer, so it cannot change
  the lease lifetime the C1 work depends on.
- **Compat flags raised by this research.** (1) Engine-path map queries and
  compound `=:=` overcharge reductions against OTP (above). (2)
  `statistics(context_switches)` diverges by orders of magnitude, because
  every engine service exit counts as a slot (`orddict` compile: 321,843
  against 1,636). Lead 1 shrinks both. Neither disappears while the fallback
  exists.
- **Measurement method.** Future perf records should name the build profile.
  The `test` profile is `opt-level = 1` with debug assertions, and it
  produced both disproved premises above.
