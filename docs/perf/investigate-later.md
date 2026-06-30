# Investigate deeper later -- unmeasured structural wins

A queue of performance levers surfaced by the 2026-06-30 data-model
investigations (term/heap/GC, process/mailbox/scheduler, interp/IR/BIF/ETS).
**These are structural suspicion, not benchmarked** -- the 2026-06-30
application-latency run measured a process/dispatch-bound Phoenix path and did not
isolate any of these. The discipline before committing to any of them: build the
bench that stresses the workload it claims to help, A/B on a quiet host. Most of
these need a bench the Phoenix run did NOT exercise (binary decode, record/map
allocation, ETS keyed-select).

Promote a candidate to `experiments/<lever>.md` + a `perf/<lever>` branch when we
decide to scope it. Nothing here is off the table, including the large arcs.

> **Several entries below have since LANDED on a `perf/*` branch (not yet merged
> to `main`).** Each such entry is tagged inline `[LANDED on perf/<branch>]`; the
> `main`-side index of what is done-but-unmerged is [`branches.md`](branches.md).
> An untagged entry is still genuinely open.

## The biggest arcs (highest ceiling, multiple lanes converged)

### A. Intra-process boxed-term cost -- atomic refcount + per-term malloc + double-alloc tuples
The single highest-leverage data-model cluster; flagged independently by two
lanes. Invisible to fib/sieve (they stay in immediate `i61`s) -- it only shows on
tuple/map/record/atom-heavy code, i.e. almost all real Erlang.
- **Atomic `Arc` refcount on every boxed clone/drop** (`tagged.rs:544-561`,
  `:509-524`; hit via `eval_operand` `dreamvm-interp/src/lib.rs:21722`). A BEAM
  process is single-threaded over its own heap -- C BEAM terms are bare pointers
  with ZERO per-access refcount. DREAM pays an atomic RMW pair per read/move of
  any tuple/map/float/pid/ref/fun/binary. The mailbox boundary already
  deep-copies (`tagged.rs:859-895`), so only genuinely-shared off-heap
  binaries/HAMT interiors need `Arc`. **Fix direction**: split ownership
  (non-atomic `Rc`-style within a process; `Arc` only for shared off-heap), or a
  tagged shared-vs-owned bit. **L / high risk, arguably the highest-leverage
  data-model change.**
- **Only cons cells are arena-allocated** (`tagged.rs:308-322` boxed_alloc vs the
  cons arena `:366-392`). Tuples/maps/binaries/atoms/floats/bignums each get a
  separate global-allocator `Arc<Boxed>` and are reclaimed one-by-one -- never
  bulk-discarded with from-space. So "GC is cheap now" holds ONLY for
  list-spine code (sieve/ring), NOT record/map code. Consistent with the
  app-latency run reclaiming far less than C BEAM. **Fix**: extend the arena to
  boxed payloads (flat header + inline payload, OTP-style). **L, the largest arc.**
- **Tuples double-allocated** (`tagged.rs:162` `Tuple(Vec<Term>)`): a 2-tuple =
  two allocations (the `Arc<Boxed>` box + the inner `Vec`) + two pointer-chases.
  C BEAM lays a tuple flat (arity word + inline elements, one bump). **Fix**:
  inline small-tuple storage or a flat arena tuple. **M-L.** (Cache consequence:
  list-of-tuples thrashes between the dense cons spine and scattered boxed heads.)
- **`size_of::<Boxed>()` is the max over all variants** `[LANDED on
  perf/term-alloc-meter -- see branches.md]` (`tagged.rs:134-173`;
  `Fun`/`MatchContext`/`BigInt` are the giants ~80B). Boxing an atom/float (8-16B
  payload) allocates the full ~88B. **Fix (S, mechanical)**: box the cold giant
  variants (`Box<FunClosure>`) to shrink `Boxed` toward the common case; add a
  `const _ = assert!(size_of::<Boxed>() <= N)` guard. DONE: `Fun`+`MagicRef`
  boxed, 136 -> 56 B, with the guard.

### B. Refcounted / sub-binary binaries -- every slice copies
DREAM has one whole-byte binary repr, a uniquely-owned `Vec<u8>` (`tagged.rs:168`,
`term.rs:1115`) -- no OTP-style refc ProcBin. Flagged by two lanes.
- Every byte-aligned sub-binary (`binary:part`, `split_binary`,
  `<<_,Rest/binary>>` result) COPIES bytes where BEAM returns a zero-copy view
  (`term.rs:1150` `data[start..end].to_vec()`). Sub-byte sharing exists
  (`bit_binary.rs`, `Arc<[u8]>`); the plain binary is the odd one out.
- `bs_start_match` double-copy COLLAPSED to one (2026-06-30):
  `Arc::from(bytes.to_vec())` copied the subject twice (`to_vec` into a `Vec`,
  then `Arc::from(Vec)` again into the Arc buffer); now `Arc::<[u8]>::from(bytes)`
  copies once. A 1 MB binary parsed field-by-field no longer pays a wasted 1 MB
  copy per match start. Behavior-identical (same bytes). The **L** full
  refc-binary arc REMAINS: give `Boxed::Binary` an `Arc<[u8]>` backing so the
  FIRST copy also goes away (zero-copy sub-binaries / shared sends), threaded
  through sub-binary / match-context / ETF / NIF / ETS-key / send. Mirrors OTP's
  `ONHEAP_BINARY_LIMIT=64` (DREAM already names it `tagged.rs:852`).
- Large-message send deep-copies the payload (`process.rs:2362-2391`,
  OTP-faithful) -- refc binaries let >64B binaries move by refcount, not copy.

### C. ErlPid local-identity keying -- stop hashing the node string
`erly_symbols::Pid` hashes content-based and its first field is the node `Atom`
(`Arc<str>`, content-hashed) -- so EVERY `processes.get`, `in_queue.insert`,
`pool.wake`, run-queue op SipHashes the full node name (13+ bytes) on top of the
12 cheap id/serial/creation bytes (`table.rs:1010`, `pool.rs:50,54`,
`queue.rs:144-152`, `cross_sched.rs:691`). The per-slot prologue alone does ~5
such lookups (`run_loop/mod.rs:591,637,642,685,691`). Local processes have an
INVARIANT node -- key the per-scheduler-local tables by the local `(id,serial)`
packed into a `u64` (matching OTP internal-pid identity); cross-node/dist maps
stay full-pid. **L / medium -- the most-executed hash key in the VM.** A
`HashMap<u64,_>` vs `HashMap<ErlPid,_>` microbench with a real node name would
quantify it first.

### D. ETS keyed-select cliff + match-spec recompilation `[LANDED on perf/ets-keyed-select -- see branches.md]`
The Phoenix.Registry / PubSub / mnesia keyed-select path. **Both entries below
LANDED** (full `/2`+`/3` surface); this section is kept for the analysis.
- `ets:select`/`match` copied the WHOLE table out with NO bound-key fast path.
  **DONE:** bound-key + ordered_set key-range fast path across the whole select
  family (`db_select_hash`/`db_select_tree`-shaped single-bucket / range scan).
- The "compiled" match-spec stored the SOURCE term, so `select`/`match` re-parsed
  every call. **DONE:** a per-scheduler compile memo (~1.38x on a keyed select,
  `OffHeapTerm` key). `match_spec_run` is left uncached (low-traffic).

### E. Lock-free atom-table read path
Each of 16 shards is an `RwLock<ShardState>`; even the "already present" fast path
takes `shard.read()` (`dreamvm-atom-table/src/lib.rs:162-179`) -- an atomic RMW +
fence per resolve, on the dist `REG_SEND` decode + every atom-touching BIF +
every `'DOWN'`/`process` build. **M-L** under multi-scheduler atom/dist load.
arc-swap / seqlock / hazard-pointer read path so steady-state resolves are
wait-free. (The roadmap already names this as the hazard-pointer rewrite trigger.)
Measure AFTER steal/spawn-placement come back on, or it reads as flat.

## Medium, self-contained

- **`call_ext` BIF resolution allocates two `String`s per call** to key a
  `HashMap<(String,String,u32),_>` (`bif-erlang/src/dispatch.rs:493-496`,
  `process.rs:10743`). The `gc_bif`/`bif` path is already clean (pre-resolved u32
  -> bare `fn`). **M** -- intern the MFA to a cached index on the `ExtFunc`
  operand. Plus the `call_ext` arg list heap-allocs a `Vec<Term>` per call
  (`lib.rs:15562`) -- **S**, SmallVec/stack arrays.
- **~26-deep `try_intercept_*` string-compare chain ahead of the BIF table**
  (`lib.rs:15402-15546`) walked on every external call. **M-L** -- gate on the
  module atom first / perfect hash.
- **Instruction enum is 96B wide** (`dreamvm-ir/src/lib.rs:239`, 592 variants, no
  `size_of` bound; measured 2026-06-30 -- worse than the earlier ~72-80B
  estimate). `Operand` is 16B, so a 6-operand or Vec+operands variant sets the
  width; >1.5 cache lines per instruction even for a trivial `Move`. **M-L** --
  box the rare wide variants + intern `Operand` literals to u32; matters because
  the 18x reduction density makes per-instruction footprint load-bearing.
  CODEGEN-SENSITIVE (the C12-C16 lesson: perturbing the dispatch match layout
  regresses LLVM): land it as a measured experiment with a dispatch-bench A/B,
  not blind. Approach: a per-variant size diag to find the giant(s) (the `Boxed`
  136->56 shrink is the template), box them, add a `size_of::<Instruction>()`
  guard, A/B `dreamvm-interp/benches/dispatch.rs`.
- **Per-instruction `CostModel::cost()` is a second full 592-variant match** on
  the hot path (`lib.rs:9177`) -- fold the reduction charge into each dispatch
  arm. **M** (careful A/B -- the C12-C16 lesson: perturbing the match layout
  regresses LLVM codegen).
- **`select_val` is a linear scan** (`lib.rs:17895`) where OTP binary-searches /
  jump-tables large switches. **M** on switch-heavy protocol/state-machine code.
- **`Process` struct bloat** (~40 fields, ~10 empty-but-inline HashMaps,
  `process.rs:1476-2004`) straddles cache lines on the hot status/flags access +
  inflates per-spawn zeroing. **M-L** -- hoist the cold cluster into a lazily
  allocated `Box<ProcessRareState>` (OTP keeps rare state off the PCB hot path).
- **Inbox signal ops are O(n) scans** over the whole deque (`inbox.rs:446-552`);
  `signal_len`/`is_empty` run every slot. **S-M** -- cache a `signal_count`
  (mirror the existing message counter).
- **Cross-scheduler inbox is a single `Arc<Mutex<Vec>>` per destination**
  (`cross_sched.rs:787-797`) -- all-producers-to-one-lock funnel once +S scales.
  **M-L** -- lock-free MPSC. (Distinct from the migration-FIFO decoupled-delivery
  work; measure after steal is back on.)
- **ETF codec round-trips through a full intermediate `erly_etf::Term` tree**
  (`dreamvm-etf/src/codec.rs:677,766`) -- a second copy of the term tree per
  `term_to_binary`/`binary_to_term`. **L** -- a `Term`-native codec; trades
  against the deliberate single-conversion-home layering, measure first.
- **`u64` fast path for binary bit-field extract/construct** -- `<<X:32>>` uses a
  per-bit `BigInt` accumulator (`match_context.rs:321-338`,
  `binary_builder.rs:267`); fields <=64 bits (the common case) want a `u64`
  register accumulator. **M / low risk -- good first target.**

## Cheap papercuts (bundle as one low-risk pass, gen_server-throughput A/B)

- `PriorityQueue::remove_by_pid` drains+rebuilds all three lanes on EVERY exit
  (`queue.rs:292-299`) even when the pid isn't queued (the common case) -- gate on
  the existing O(1) `in_queue.contains` (`pool.rs:156`). **S.**
- `send_with_token` does an atom string-compare (`as_str()=="io_reply"`) on every
  3-tuple message (`table.rs:3295`) -- pre-intern the index, or gate on non-empty
  `io_reply_waiters`. **S.**
- `localize_pid_for_lookup(...).into_owned()` clones the pid on every local send
  (`table.rs:3258`) though the lookup returns `Cow::Borrowed`. **S.**
- Redundant ~5x `table.get(&erl_pid)` in slot setup (`run_loop/mod.rs:591-691`) ->
  one `get_mut`. **S.**
- `get_map_elements` allocs a `resolved` Vec per call (`dispatch/maps.rs:23`).
  **Single-key fast path (the `#{K:=V}` shape) DONE `[LANDED on
  perf/ets-keyed-select -- see branches.md]`;** the multi-key path + the scrutinee
  clone remain (`peek_operand` no-clone lever). **S.**
- Binary construction grows the `Vec` per-segment, ignoring the opcode's exact
  `alloc` size (`dispatch/binary.rs:504`; `with_capacity` exists, unused). **S.**
- Double-clone of BIF args (interp -> slice, then `#[bif]` shim -> inner params,
  `bif-macro/src/lib.rs:763`). **M** -- inner fns take `&Term`.
- ETS cursor `next`/`prev` is O(n) -> O(n^2) walk (`table.rs:1077`). **S-M** --
  an ordered cursor. (`info(size)` landed 2026-06-30: set/ordered_set read O(1)
  off `map.len()` -- one object per key, empty keys pruned on delete -- only
  bag/duplicate_bag still sum; no maintained counter, so no drift risk.)
- Reusable per-scheduler GC scratch: `reclaim_dead` scans every dead young cell +
  materializes 2 Terms/cell (`collector.rs:477`); a fresh `HashSet` is allocated
  per collection (`collector.rs:188,396`); the rootset Vec is rebuilt per GC
  (`run_loop/mod.rs:1891`). **S** -- thread-local clear-don't-free scratch.
- Stale comment cleanup: `dreamvm-persistent-term/tests/oracle.rs:613` still says
  `size_of::<Term>() >= 32` -- it is a hard 8 now (`term.rs:455`). Harmless.

## Where to bench first

The two clusters worth a measured campaign before the headline v0.7 levers
saturate attention:
1. **Arc-refcount + per-term malloc + flat tuples (arc A)** -- a record/map/
   tuple-allocation bench (NOT fib/sieve, which stay immediate). Plausibly the
   largest win outside the dispatch loop.
2. **ETS keyed-select (arc D)** -- a Phoenix.Registry / mnesia keyed-select bench
   over a large table.
