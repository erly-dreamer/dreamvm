# dreamvm-ets

Layer: 7

## Purpose

`dreamvm-ets` owns DREAM's VM-wide Erlang Term Storage (ETS) directory, table
lifecycle, access policies, match-specification runtime, and OTP `ets:*` BIF
surface.

[`CoreEtsRegistry`] and [`CoreEtsTable`] store table rows, heir payloads, and
compiled match specifications in `SPACE_DETACHED` slabs backed by
[`dreamvm-core-heap`](dreamvm-core-heap.md) (`ets_full::EtsTable`,
`DetachedRow`, and `CompiledMatchSpec`) and
[`dreamvm-core-word`](dreamvm-core-word.md). Table memory is accounted per
table under `OriginAlloc<Ets>` and remains independent of individual process
heaps. Hash tables (`set`, `bag`, and `duplicate_bag`) use `128 B` cache-aligned
lock-striped open-addressed shards (`64` stripes by default under
`write_concurrency`, `128` under `auto` + `read_concurrency`, `64..=32_768` under
`{debug_hash_fixed_number_of_locks, N}`, and `1` lock when `private` or
`write_concurrency == false`) with inline scalar key headers (`IMM_ATOM`,
`TAG_SMALL`, `IMM_PID`, `IMM_PORT`) so immediate probes chase zero pointers
before hitting a matching bucket. Uncontended `ordered_set` tables use a
safe-Rust order-statistic B-tree in `OriginAlloc<Ets>`, while public/protected
`ordered_set` tables with `write_concurrency` (`true` or `auto`) use a
contention-adapting `DbTableCATree` combining lock-free `AtomicU32` route nodes
(storing self-contained key-only pivots with zero `ColdRef` or off-heap
`RefcBin` retention) with `128 B` cache-aligned B-tree base nodes that split
under lock contention, join when uncontended, and reset back to a fresh
single-base-node topology on `delete_all_objects/1`. Tables with `decentralized_counters` or
`DbTableCATree` track item and word deltas across `64` `128 B`-aligned
per-scheduler atomic stripes. Flat tuples whose elements are all immediates use
a zero-`HashMap`, zero-worklist fast path on `DetachedRow` construction,
in-place key overwrite, single-slice heap copy-out, in-place `i61`
`update_counter`, and immediate `update_element`.

Chunked `select/3`, `select_reverse/3`, `match/3`, and `match_object/3` return
OTP-compatible continuation terms: `{Tid, LastKey, EndCondition, ChunkSize,
MatchSpec, Accum, Reverse, Got}` for an `ordered_set` and
`{Tid, Slot, ChunkSize, MatchSpec, Rest, RestCount}` for a hash table, so a
continuation survives `term_to_binary/1`, works with `ets:repair_continuation/2`,
and resumes cleanly over bounded B-tree ranges or hash buckets without simulated
trap rounds. The heads' key bounds choose the range or slots walked, and
`ets:slot/2` indexes `ordered_set` entries by B-tree rank and hash tables by
bucket. The `MatchSpec` element, like the result of `ets:match_spec_compile/1`,
is a magic reference: a cold handle in the VM's `SharedColdResourceTable` whose
payload is the compiled spec. Term custody keeps it alive exactly as long as
some heap, message, row, or `persistent_term` value names it, so an old
continuation resumes and `is_compiled_ms/1` stays true until the last such term
is gone (see [cold handle lifetime](../design/term/cold-handle-lifetime.md)).

## Ownership and Table Lifecycle

- **Addressing**: Named tables are indexed by their canonical atom in the VM's
  `AtomTable`, and `ets:whereis/1` returns the underlying `#Ref` table handle.
  Anonymous tables are addressed by local `ETS_TID_REF_FLAG` references.
  Internal `TableId` values never escape as BEAM handles.
- **Access modes**: `Public`, `Protected` (default), and `Private` enforce OTP
  caller-pid read and write rules across every lookup, mutation, navigation,
  and metadata operation. A process that called
  `erts_internal:ets_super_user(true)` (`F_ETS_SUPER_USER`) passes every access
  mode until it calls it with `false` or exits; owner-only operations such as
  `give_away/3` and `setopts/2` still require the owner.
- **Owner exit and `give_away/3`**: When an owning process exits, unheired
  tables are removed and dropped immediately, returning their `OriginAlloc<Ets>`
  slabs to zero live bytes. Tables configured with `{heir, Pid, Data}` transfer
  ownership and emit `'ETS-TRANSFER'` via `CoreEtsHostHooks` without holding
  registry locks across liveness or delivery callbacks. Tables configured with
  `{heir, none}` are deleted on owner exit. The scheduler settles an exiting
  owner's tables once it is dead and before its links and monitors fire, as
  OTP's `erts_continue_exit_process` does, so an observer of its `'EXIT'` or
  `'DOWN'` finds the heir owning the table and the heir's `'ETS-TRANSFER'`
  arrives first.
- **Safe fixation (`safe_fixtable/2`)**: Per-process nested fixation counts and
  first-fixer monotonic/offset timestamps are tracked in table metadata. Hash
  deletions while fixed preserve bucket traversal anchors until the final
  fixer unfixes or exits.
- **Write concurrency metadata**: `WriteConcurrency` (`Off`, `On`, `Auto`, and
  `ExplicitLocks`) and `effective_write_concurrency` preserve OTP creation-time
  `ets:info(T, write_concurrency)` semantics across subsequent `setopts/2`
  protection updates.
- **Boot snapshots and isolate quotas**: `CoreEtsRegistry::export_boot_snapshot`
  and `restore_boot_snapshot` serialize and rehydrate resident boot tables and
  rows (`DetachedRow`), while `IsolateQuotaAccount::try_acquire_ets_table` and
  `IsolateQuotaAccount::enforce_ets_bytes` enforce per-isolate ETS table-count
  and row/binary byte ceilings alongside `OriginAlloc<Ets>` byte accounting.

## Operations and Match Specifications

`CORE_ETS_BIF_TABLE` exposes the `CoreEtsBifFn` entrypoints (`ets_bif_*`) over
[`dreamvm-core-bif`](dreamvm-core-bif.md) (`BifCtx`, `CoreBifEnv`, and
`CoreBifEntry`), paired with `#[bif]`-registered wrappers in
`CORE_ETS_COMPAT_BIF_TABLE` bound via `bind_core_ets_registry` or
`with_active_core_ets_registry`. Worker threads lazily populate a generation-tagged thread-local
`Weak<CoreEtsRegistry>` and 4-slot `Weak<CoreEtsTable>` cache on ETS calls
(invalidating cleanly on binding, rename, or deletion without retaining dropped
tables or VMs), cache compiled literal match specifications on `CoreEtsTable`,
check table access and ownership via lock-free atomics, and read
`CoreEtsHostHooks` only on lifecycle operations (`new`, `give_away`, `setopts`,
and `internal_request_all`):

- **Creation and directory management**: `new/2`, `all/0`, `whereis/1`,
  `delete/1`, `rename/2`, `give_away/3`, `setopts/2`, `info/1,2`, and
  `internal_request_all/0`.
- **Point and batch mutations**: `insert/2`, `insert_new/2`, `delete/2`,
  `delete_object/2`, `take/2`, `update_element/3,4`, `update_counter/3,4`, and
  `internal_delete_all/2`. Multi-object list insertions validate the entire
  proper list and tuple key positions up front and acquire deduplicated target
  stripe locks in strictly ascending index order before committing atomically.
- **Navigation and slot cursors**: `first/1`, `last/1`, `next/2`, `prev/2`,
  `first_lookup/1`, `last_lookup/1`, `next_lookup/2`, `prev_lookup/2`,
  `member/2`, `lookup/2`, `lookup_element/3,4`, and `slot/2`. `ordered_set`
  navigation uses BEAM arithmetic term ordering and accepts absent anchor keys.
- **Pattern matching and match specifications**: `match/1,2,3`,
  `match_object/1,2,3`, `match_delete/2`, `select/1,2,3`, `select_count/2`,
  `select_replace/2`, `select_reverse/1,2,3`, `internal_select_delete/2`,
  `match_spec_compile/1` (eagerly invoking `ensure_jit_compiled` when the
  `dreamvm-core-jit` `MatchSpec` hook is installed), `is_compiled_ms/1`, and
  `match_spec_run_r/3` (evaluating input terms directly as `DetachedRow`s
  without intermediate `OrderedSet` allocation).
- **`erts_internal` helpers**: `ets_raw_first/1`, `ets_raw_next/2`,
  `ets_super_user/1`, and `ets_lookup_binary_info/2`, which reports the
  `{Id, Size, Refc}` descriptors of the off-heap reference-counted binaries
  held by objects under one key, as `info(Tab, binary)` reports them for the
  whole table.
  Numbered variable compaction above OTP's 25-slot threshold follows
  `erl_db_util.c::match_compact`; map-key variable rewrites that would collapse
  constant keys return a typed compiler refusal rather than producing duplicate
  keys (see
  [Intentional deviations](../reference/otp-parity-gaps.md#intentional-deviations)).

## Dependencies and Verification

`dreamvm-ets` depends on `dreamvm-core-word`, `dreamvm-core-heap`,
`dreamvm-core-bif`, `dreamvm-bif-macro`, and `inventory`. It has no upward
dependency on the bytecode interpreter, JIT, or actor scheduler.

`tests/core_rehost_ets_otp29.rs` exercises `set`, `ordered_set`, `bag`, and
`duplicate_bag` tables, match specifications, continuations, `update_counter`,
`safe_fixtable`, heir transfers, `OriginAlloc<Ets>` byte accounting, and live
differential checks against the `mise.toml`-pinned OTP release, complemented by
`tests/oracles/ets_oracle.toml`.
