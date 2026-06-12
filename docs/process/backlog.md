# DREAM backlog

The durable v0.6 queue. The rolling plan -- *Now* plus the
immediately-next item -- lives in `plan.md`; this doc holds
everything queued behind it.

v0.6 is the production-grade BEAM replacement milestone: full OTP
parity, no known incompatibilities, comparable-or-better perf vs
C BEAM, no DREAM-shaped extensions in scope. 1.0 follows v0.6 per
ADR 0007. See `docs/design/02-roadmap.md`.

Division of labour:

- **Per-crate engineering detail** lives in each crate's
  `docs/crates/<name>.md` *Deferred* / *Out of scope* section.
  This doc carries a one-line pointer per such item.
- **Cross-cutting work** lives here in full.
- **Genuine open questions** stay in `plan.md` *Open questions*;
  this doc is decided-not-done only.
- **Out of scope** items are named explicitly so a cold reader
  sees what we declined.

**Grooming** rides chunk boundaries: close done (delete entries;
the git log is the canonical history), reclassify stale, promote
ripe. This doc is forward-looking; tombstones belong in git.

## Classification

Per `docs/stewardship/scope-and-completeness.md`:

- **v0.6-IN (BEAM-compat parity)** -- DREAM's observable behaviour
  diverges from C BEAM on a real `.beam` input. Must fix for v0.6.
- **v0.6-CONTINGENT** -- DREAM's *result* is BEAM-faithful; the
  *cost* differs. Lands only if the perf bar in
  `docs/stewardship/performance-bar.md` measures the gap.
- **ERLY-OWNED** -- primitive belongs in `~/projects/erly/`;
  DREAM consumes via thin wrapper.
- **v0.6-OUT** -- out of v0.6 scope per the reframe; named here
  so a cold pickup sees the decline.

---

# v0.6-IN -- BEAM-compat parity

## Substrate / scheduler readiness

> **Governing direction: `docs/design/multi-scheduler-runtime.md`
> (Status: COMPLETE) + ADR 0014 (accepted).** The N-thread runtime is
> DECIDED and LANDED: N dedicated OS threads (option a), one
> scheduler/thread over a shared `Arc<Environment>`, tokio separate for
> trap futures; Chase-Lev work-stealing (`crossbeam-deque`);
> per-scheduler MPSC inbox for cross-scheduler send. Decomposition
> chunks 1-8 (`Arc<Environment>` + `SchedulerId`) + runtime chunks
> R1-R6 all landed (the substrate-buildout session): R1 (pid-home
> routing + `CrossSchedSignal`), R2 (inbox + slot-boundary drain), R3
> (work-stealing deque backing), R4 (`fcalls` carry-forward), R5
> (shared halt cell + runtime scheduler count), R6 (N-thread spawn +
> work-stealing). The entries below are the RESIDUALS the completed
> runtime did not close.

- **Cross-table process migration mid-flight.** R6 spawns N threads and
  steals work, but a *running* process is not migrated between
  scheduler tables once it materializes; the `Stealer` seam
  (`PriorityQueue::stealers()` / `Pool::stealers()`) is in place but
  the steal-on-idle migration policy + the migration-FIFO-flush loom
  harness are owed. Per ADR 0014 this is the H6 port-migration
  follow-on (ports also pin to their owner scheduler until it lands).
  See `multi-scheduler-runtime.md` "After R6".
- **Per-seam loom harnesses (ADR 0014 DoD).** The runtime landed with
  loom coverage on the inbox FIFO/no-loss and the R6 concurrent-drain
  path; the remaining harnesses named in the design's "loom
  concurrency-test DoD" (work-stealing deque integration,
  `DistInboxRouter` sharding, `PortTable` notify race,
  `AsyncBifVmState` isolation, migration-FIFO flush) are still being
  filled in. The `SocketDeliveryRegistry` harness is the template.
  (Also tracked under Test infrastructure.)
- **Mid-run preemption (JIT only).** The *interpreter* preempts at
  function boundaries (`LatencyPolicy::should_yield(fcalls <= 0)` ->
  `InterpError::Yielded`); the gap is **JIT Tier 1**, which does not
  generate yield-safe suspension points. Per ADR 0014 this does NOT
  block multi-scheduler (landed); it slots into the same `Yielded`
  machinery when the JIT becomes a headline execution path.
- **Closure-spawn child not scheduled.** After landing
  `erlang:spawn/1`, `unlink_ack_protocol_passes` still fails --
  parent's `receive {b_exiting, B}` times the scheduler-drain test
  out. SpawnIntent::Mfa is set with the closure's defining function
  + args=env; scheduler enqueues but child does not run. Suspect:
  env-only args pushed to x_regs but the closure entry expects them
  at offset != 0, OR child enqueued but the Unlink + 'go'
  signal/message race somewhere. Reproduce:
  `cargo test -p dreamvm-sched --test process_model_flags unlink_ack
  -- --include-ignored --nocapture` + trace child status across slots.

## GC + reduction model (K3 cluster)

- **GC reduction-cost charging.** OTP charges reductions for GC
  work; DREAM does not. Scheduler-fairness divergence.
- **Allocation-pressure GC trigger -- `need` parameter + inline
  allocate-path trigger.** (The slot-boundary `young_full()` trigger
  landed as K3; this is the remaining piece.) Best landed with GC
  reduction charging; not required for correctness because the young
  generation is a grow-on-demand `Vec`.
- **Live-tagged x_reg root subset.** The GC root set still includes
  all 1024 x_regs; OTP narrows to the `live` operand only.
  Over-conserves binaries in dead registers.
- **Per-pool GC variation** (multi-scheduler concern).
- **Old-gen initial capacity.** Currently `2 * INITIAL_HEAP_SIZE`
  (466 slots); BEAM starts at 0. Subtle but observable.
- **`max_heap_size` kill path structural gap.** The enforcement
  (`kill=true`) and `error_logger` warning (`kill=false`) are wired.
  What remains: GC has no process-table reference to deliver the
  kill signal from a *post-GC* heap overflow check without going
  through the scheduler. The enforcement today is pre-GC; post-GC
  overflow requires a structural inter-layer signal.

## Term representation

- **Narrow (tagged-word) `Term` -- GOVERNED BY ADR 0013 (Accepted).
  N0-N3 step 3 LANDED; N3 step 4 is the headline remaining perf lever.**
  The 56-byte boxed-enum `Term` is the root cause of fib 125x, sieve
  1513x, and 248 kB/proc (three converging analyses). ADR 0013 decides
  the full design: a tagged `u64` (low-bit primary tag, OTP
  `Eterm`-modelled), immediate small int / atom / nil / **local pid /
  port** (via N2's dense node-index table that reuses the node atom's
  `AtomIndex`, OTP's `atom_val(sysname)` channel-number model), boxed
  bignum/float/tuple/map/binary/bitstring/fun/resource/**ref**/
  match-context, `001`-tagged cons pointer. A canonical audited
  `unsafe` kernel in `dreamvm-term` (amends ADR 0009).
  - **LANDED:** N0 (shrink-the-enum: box rare large `Repr` variants),
    N1 (constructor-wrapping pre-pass isolating the rep to `term.rs`),
    N2 (dense node-index table + immediate pid/port packing -- closes
    the dense-channel-number item below), N3 steps 1-3 (golden-vector
    oracle + `ReprView`/`ReprViewMut`/`ReprOwned` projection API +
    migration of every `Repr`-match site onto the projection).
  - **REMAINING:** **N3 step 4** -- the tagged-word flip (the unsafe
    kernel that takes `Term` 56 -> 8 bytes). One commit on
    `dreamvm-term` only, oracle-gated per
    `docs/design/narrow-term-n3-playbook.md`; **no other `Term`-touching
    chunk may run concurrent with it.** Then **N4** (bignum/float
    boxing perf guard) + **N5** (magic refs -- the ETS-compiled-MS /
    `re:compile` / `binary:compile_pattern` `is_reference/1`-true fix,
    see the magic-ref item below). **Read ADR 0013 + the N3 playbook
    before touching any Term-representation / magic-ref / X-reg-scale
    item below.**

- **Native-record "always false" site inventory.** DREAM has no
  native-record (OTP 29) representation; the stance is encoded in
  FOUR places that must all flip together when the repr lands:
  `erlang:is_record/1,2,3` (dreamvm-bif-erlang `type_tests.rs`) and
  the `is_any_native_record` / `is_native_record` /
  `get_record_elements` / `is_record_accessible` opcode arms
  (dreamvm-interp). Each site cites this stance; this entry is the
  single list so the native-record chunk misses none.

- **Bit-level binary / sub-binary representation -- chunks 1-5 LANDED.**
  `Repr::BitBinary` + match + construct + the
  `bit_size`/`byte_size`/`is_bitstring` BIFs + ETF `BIT_BINARY_EXT`
  (tag-77) round-trip + sub-byte consumer audit all landed (chunks 1-5
  of `docs/design/bit-level-binary-representation.md`; 9 `bs_*` opcodes
  unblocked). This closed the `encode_hex`/`decode_hex` CONTINGENT
  items. Residual: a json-non-ASCII bit-syntax correctness sweep
  (probed clean in isolation; see the `json` module entry) and the
  zero-copy-send perf follow-on below.
- **Refc-binary repr / zero-copy send.** The `BitBinary` `Arc<[u8]>`
  backing now also serves this; binary cloning on send is a measured
  Phoenix HTML broadcast cost. Zero-copy-send is bit-binary chunk 6
  (perf follow-on, behind a criterion benchmark).

## Distribution

- **Distributed-spawn residuals.** The `SPAWN_REQUEST` link + monitor
  arms (single-peer `route_events` + live-daemon paths), the reverse
  `DOP_EXIT`/`DOP_MONITOR_P_EXIT`, and the peer-initiates-into-DREAM
  differentials all landed. Open:
  - **DREAM-as-INITIATOR + true two-DREAM-daemon.** DREAM driving
    `spawn_request/4` as the initiator end to end from inside a running
    daemon (not just the unit paths), and a full two-DREAM-daemon pair.
    Needs the acceptance suite to gain a second live DREAM daemon with a
    control-plane (pairs with the alias/monitor + timer-ref two-node
    residuals below). Candidate when the acceptance harness grows.
  - **`erts_link_dist_insert` failure window** (degenerate race): OTP
    sends `link_exit_noconnection` if the dist-link insert fails on a
    mid-spawn disconnect; DREAM's `dist_links.insert` cannot fail. Out
    of scope for single-tenant resilience; note only.
- **`rpc:call/4`** end-to-end. Requires `erly-rpc-tokio`
  integration + `user` process for I/O. ERLY-OWNED on the
  protocol side; DREAM wires it up. (`dreamvm-distribution.md` C3)
- **Distribution group leader + I/O routing.** The `user` process +
  remote IO group leader for distributed `io:format` and `rpc:call`
  output capture. The `DOP_GROUP_LEADER` opcode is wired; the full
  IO device routing defers until the `user` process is built.
- **Cross-node creation tracking across reconnects.** A remote node
  restarting *while* a peer holds its pids (and the dist connection
  never fully drops) requires per-peer-node creation history across
  reconnects. Promote when a real consumer hits it.
- **Cross-node `{alias, demonitor}` 2-node daemon differential**
  (residual). The lookup-boundary creation-stamp normalization landed
  (`normalize_inbound_ref` for `DemonitorP`/`DemonitorPName`/`AliasSend`/
  `AliasExit`); a true two-node daemon test that mints a real
  alias/monitor, bounces the ref through a live peer, and asserts
  cross-node demonitor + alias-send against C BEAM is the still-open
  heavier form (pairs with the timer-ref two-node residual below).
- **Timer surface residuals** (2026-06-12 fix follow-ons): no
  two-node acceptance test bounces a timer ref through a peer and
  cancels (candidate when the acceptance harness next grows);
  `TimerWheel::set_node` has no production caller (dead-ish pre-1.0
  API; only matters if dynamic dist-up via `net_kernel:start/1` ever
  lands, at which point DREAM's pre-dist sentinel-keyed timers would
  epoch-split where OTP's internal refs survive `setnode`).

## Process model + signals

- **Unbounded signal queue / unbounded mailbox.** Production OOM
  risk. `max_heap_size` is BEAM-standard; the signal queue cap is
  not yet wired.
- **Cross-process `process_info` keys -- O4a-O4c LANDED.** The layer-6/7
  split (the value lives on layer-7 `ProcessImpl`, unreachable from the
  layer-6 BIF surface) is resolved by the observability O4
  introspection-signal substrate (O4a): the requester parks, the target
  snapshots its live dispatch context at its next reduction slot,
  replies, the requester resumes. The keys that rode it LANDED:
  `backtrace`, `stack_size`, `dictionary`, `catchlevel`, `label` (O4b),
  and `current_function`, `current_location`, `garbage_collection_info`
  (O4c). REMAINING: O4d (`soft_purge`/`check_process_code` frame scan,
  the audit false-negative) + O4e (any residual cross-process key, e.g.
  `garbage_collecting` status mid-GC-sweep) on the same mechanism. See
  `docs/design/observability-o4-introspection.md`.
- **`sequential_trace_token` live 5-tuple not reconstructable cross-process.**
  `{sequential_trace_token, [] | {Flags, Label, Serial, Sender, LastCnt}}`.
  DREAM now returns `[]` (correct OTP absent-token sentinel). The live
  5-tuple requires the sender Pid from `SeqTraceToken` (layer 7 state).
  Full implementation deferred until cross-process execution state is
  reachable at layer 6. OTP source: `erl_bif_info.c:2161`.
- **`process_limit` and `port_limit` mismatch with OTP 29.0.1 defaults.**
  OTP 29.0.1 probe: `process_limit = 1048576`, `port_limit = 524288`.
  DREAM reports 262144 and 65536 respectively (reflecting DREAM's actual
  implementation limits). If these values gate external code (e.g. tools
  that scale pools to `process_limit / 2`), align DREAM's constants to
  OTP's defaults. Low risk at v0.6 single-node; note for v0.6 close-out.
- **`process_flag(error_handler)` already wired**, but module-loaded
  dispatch fallback still needs more empirical coverage of Elixir's
  `Kernel.ErrorHandler` path.
- **Process flags stored-but-ignored audit.** `process_flag/2`
  accepts flags that DREAM stores but does not fully act on
  (`priority`, `async_dist`, `message_queue_data`). Re-audit
  periodically.

## BIF surface gap-fill (erlang module)

- **`BifTable::dispatch`'s registry shim has no `catch_unwind`.**
  Only the pool wrapper (`bif_X_bif`) contains panics; a panicking
  BIF body reached via the registry shim kills the VM -- the exact
  class of the pdict REPL crash (2026-06-12). Needs a deliberate
  decision: catch at dispatch vs ban panicking bodies (the pdict fix
  chose typed errors; the next "unreachable" stub is a latent
  crash). resilience.md says degrade gracefully on the BIF path.
- **Three stale interp comments lie about pdict dispatch**
  (post-registration): `dreamvm-interp/src/lib.rs:7002-7007` ("/0
  forms have no BIF-table entries"), `:8637-8642` (+ ~9441 mirror),
  `:10674-10680` ("stubs return `undefined`" -- they panicked, now
  they raise misroute). Comment-only resync; fold into the
  dynamic-apply pdict wiring chunk (same files).
- **gc_bif pdict guards are hard `assert!` in release** while their
  comments and `docs/crates/dreamvm-interp.md` (~:1040) claim
  `debug_assert!`. A hand-crafted `.beam` mapping gc_bif onto a
  now-resolvable pdict BifRef would panic at runtime. Tolerable
  under the single-tenant trust model but contradicts resilience.md;
  reconcile assert-vs-typed-error and fix the doc claim.


- **Fabricated-shape sweep for NIF-surface BIFs (`prim_*`,
  `erts_internal`, anything implemented from a C NIF reading).** Two
  shipped `prim_tty` BIFs had invented contracts that their own unit
  tests then pinned: `wcwidth/1` returned `{ok, Cols}` where the C
  NIF returns a BARE int (badarith in `npwcwidth`'s arithmetic the
  first time a key was echoed), and the terminfo cap-name path only
  accepted flat iolists where the Erlang wrappers pass nested
  `[Char, 0]`. Both passed tests because the tests drove inner
  helpers with pre-flattened, self-invented shapes instead of the
  registered BIF with the OTP wrapper's exact call shape. Sweep the
  other NIF surfaces (`prim_buffer`, `prim_file` paths, `prim_inet`
  shims, `erts_internal`) for the same class: for each BIF, locate
  the C `nif_funcs[]` implementation + the Erlang wrapper call
  shape, and pin BOTH the argument acceptance and the return shape
  in a test that calls the registered BIF. See the test-discipline
  stewardship note added 2026-06-11.
- `erlang:get/1` + `put/2` BifFn dispatch safety (current stubs
  return wrong values silently if dispatched outside Bif1 override).
- `phash2` for Resources (DREAM-additive extension; stable zero
  hash preserved for now; promote when a consumer observes a
  collision gap).
- **Tracer side, still open**: IP-tracer port wiring; `call_time`
  per-MFA accumulator (`:eprof` substrate). DEFERRED.
- **OTP 28+ `kernel:erl_debugger` full attach** (live breakpoint
  suspension + resume) on top of the existing
  `erts_internal:breakpoint/4` / `notify_breakpoint_hit/3` stubs.
  Promote when a consumer drives it.
- Cross-node seq_trace token propagation -- PARTIAL (the substrate
  session wired the token onto `DOP_REG_SEND_TT`, `DOP_EXIT_TT`, and
  `DOP_MONITOR_P_EXIT`). REMAINING (observability O6): full
  `DOP_SEND_TT` / plain-send-with-token coverage + a 2-node
  differential. Required for full `:dbg` distributed causality tracing.
  Local-node propagation works.
- `erlang:system_flag/2` remaining surface: `schedulers_online`
  (currently only `system_logger`, `fullsweep_after`, `min_heap_size`,
  `min_bin_vheap_size`, `backtrace_depth`, `microstate_accounting`,
  `cpu_topology` handled). `observer` writes `schedulers_online`
  interactively; substrate gap is single-scheduler.

## Stdlib BIFs

- `maps:filter/2` iterator argument -- intercepts for `map/2`,
  `filter/2`, `fold/3`, `foreach/2`, `filtermap/2` were dropped;
  auto-load path through `maps.beam` works, but no native fast path.
  Promote when perf bar measures it.
- `maps:update_with/{3,4}` external-fun trap path (currently
  synchronous fallback breaks preemption).
- **HO BIF differential oracle** for `lists` + `maps` -- expand
  beyond the initial 22 entries on the next stdlib sweep.
- **Native HO BIFs yieldable on long inputs.** The non-yielding
  path is the native HO BIFs registered in `HoBifTable`
  (`lists:sort/2`, `usort/2`, `merge/3`, `umerge/3`, `filtermap/2`,
  `zipwith/3`, `zipwith3/4`; `maps:merge_with/3`, `intersect_with/3`,
  `iterator/2` fun-order) which use sync `apply_fun` throughout.
  Converting to trap+resume requires: (a) changing `HoBifTable::dispatch`
  return type from `Result<Term, Exception>` to `Result<BifReturn, Exception>`;
  (b) adding multi-item `ApplyFunContinuation` variants (list-tail +
  acc); (c) adding resume handlers in
  `handle_sentinel_with_pending_apply_fun`. This IS the "multi-item
  apply_fun trap+resume" substrate piece named in the plan.md
  landmines. The `EtsFold` continuation is the template.
- `re:` PCRE2 engine (currently RE2; no lookahead / lookbehind /
  backreferences). PCRE2-only options are discarded with a warning.
- **Retire the `put_chars`/`setopts`/`getopts` intercepts** that
  shadow OTP `io.beam`. The io_server protocol substrate (phases
  A-D) is in place; confirm it has proven solid before retiring.
- `prim_tty:isatty/1`: intercept in place; real check deferred.
- `zlib:*` -- verify full OTP `zlib.beam` coverage on the next
  consumer touch (the common surface is implemented via flate2).
- **`peer` module substrate.** Remaining:
  - `prim_inet:async_accept/2` -- LANDED. Returns `{ok, Integer}` (u16
    counter) matching OTP; the shape bug (`{ok, Ref}`) was fixed in the
    v0.6 NIF-surface sweep.  Known gap: DREAM's counter is a global
    `AtomicU16` shared across all listeners; OTP keeps a per-socket
    counter (`async_ref` field in the driver struct).  In a
    multi-listener deployment two listeners could share counter values,
    so `{inet_async, L1, N, _}` and `{inet_async, L2, N, _}` are not
    globally unique.  `peer.erl` uses `_Ref` (wildcard) so this does not
    break the peer path; a per-listener counter is a correctness
    follow-up when a consumer that correlates refs across listeners
    emerges.
  - The `peer:start_link/1` end-to-end test (child node spawns,
    connects back, `Node.list()` includes it) requires a full DREAM
    daemon boot with `-sname` -- blocked on `erl_distribution` /
    `net_kernel` boot path in DREAM's OTP-AC runner.
- `xmerl` auto-load verification (rebar3 hex.pm manifest parsing).
  Pure Erlang but uses binary pattern matching; `xmerl_scan` calls
  `file:get_cwd/0` which requires `file_server_2` (Chain F +
  Chain A). Re-test once Chain A AC lands.
- `net_adm:ping/1` + `names/0,1` (gated on `rpc:call` from
  ERLY-OWNED cluster).
- **`escript` BIF surface verification.** rebar3 is an OTP escript;
  `escript:script_name/0` auto-loads but the full BIF surface
  (`escript:foldl/3`, `escript:run/2`, `escript:create/2`) is untested.
  Verify against the compat matrix before unblocking rebar3's startup
  path. See `docs/process/rebar3-empirical-investigation.md`.
- `meck`, `proper`, `triq` verification once `apply_fun` trap+resume
  + `code:load_binary/3` + `function_exported/3` land.
- `stdlib:zstd` (OTP 28+ NIF-backed compression). No Rust impl in
  DREAM; would undef on any call.
- `kernel:erl_debugger` (OTP 28+ process debugger). Gated on
  `erts_internal:breakpoint/4` BIFs above.
- `os_mon` application (`cpu_sup`, `memsup`, `disksup`).
  `:telemetry_poller`'s default `vm_measurements()` calls
  `memsup:get_system_memory_data/0` + `cpu_sup:avg1/0`. Without
  `:os_mon`, Prometheus VM metrics are missing/crash. Dependency:
  `open_port({spawn_executable, ...})` + `erlang:memory`.
- `ets:tab2file/2` + `ets:file2tab/1` -- standard ETS persistence
  (`:cover`, dialyzer PLT, operator warm-cache scripts). **DECIDED
  (2026-06-12): switch to OTP's exact `disk_log` on-disk format** so files
  round-trip with C BEAM (BEAM-compat is non-negotiable; the DREAM-native
  format has zero users, so nothing to preserve). Read side is already in
  erly (`erly-ets-snapshot` over `erly-disk-log` parses the real `.ets`
  format) and is sans-io `std::fs` -- consumable **now**, no Chain A
  dependency; land it first and retire the native reader. Write side needs
  an **erly-owned** `disk_log` halt-log writer (both erly crates are
  read-only today; the framing is fully specified by the read parser, so a
  bounded small crate) -- also whole-file `std::fs`, **not** Chain-A-blocked.
  Until the writer lands, `tab2file/2` may keep the native format behind a
  loud divergence note; the decided direction is OTP-faithful both ways, no
  dual-format pre-1.0. Full rationale + OTP source cites in
  `docs/crates/dreamvm-ets.md` (*tab2file/file2tab on-disk format -- DECIDED*).
- OTP 27+ native coverage BIFs: `code:coverage_support/0`,
  `code:get_coverage_mode/{0,1}`, `code:get_coverage/2`,
  `code:reset_coverage/1`, `code:set_coverage_mode/1` -- stubs
  landed; `coverage_support/0` returns `false` so `cover.erl` falls
  back to form-patch path without crashing.
- `beam_lib:chunks/2` streaming-file-I/O dep -- cover form-patch
  needs `beam_lib:chunks` which needs streaming file reads.
- `OTP_VERSION` file at install root for release tooling (`mix`,
  `kerl`, `mise`, `asdf` read it).
- `json` module (OTP 27+, `stdlib/src/json.erl`) -- pure Erlang,
  auto-loads. No BIF gaps: `json:encode/1` and `json:decode/1` are
  pure Erlang using binary pattern matching. Probed against OTP 29:
  non-ASCII UTF-8 inputs (multibyte, emoji, `\uXXXX` escapes) all
  decode correctly in isolation. Correctness on DREAM depends on
  DREAM's bit-syntax (binary pattern matching) interpreter, not on
  `dreamvm-bif-jiffy`. The sweep hypothesis ("json:decode non-ASCII
  may block on bit-level repr") was probed: the `json` module itself
  is correct; any failure would manifest as a bit-syntax interpreter
  gap, not a jiffy BIF gap. Add a json-module `.beam` fixture
  exercising non-ASCII decode when a bit-syntax correctness sweep
  is scoped. Classification: **CONTINGENT** on bit-level binary repr
  completing.

### Stdlib coverage gaps (2026-06-12)

First-pass sweep: OTP 29.0.1 exports cross-checked against DREAM's
BIF_REGISTRY + PROCESS_BIF_REGISTRY + ETS_BIF_REGISTRY for all
high-value modules. Only BIF-backed (nif_error stub in OTP source)
functions missing from DREAM are classified v0.6-IN; pure-Erlang
functions auto-load from the OTP code path and are only blocked when
their BIF dependencies are absent. Methodology: live `erl` probe for
export lists; OTP source (`~/github/erlang/otp/`) for BIF-backend
verification; OTP source map `nif_error` lines -> function names.

Two sweeps ran (first-pass high-value modules; second-pass filename/
file/unicode/re/zlib/lower-priority). Most surfaced gaps were fixed in
the v0.6 stdlib batches (git log has the per-function detail). REMAINING
OPEN gaps:

- **`os:putenv/2` + `os:unsetenv/1`** -- DEFERRED. `std::env::set_var`/
  `remove_var` are `unsafe fn` (edition 2024); the workspace
  `forbid(unsafe_code)` blocks them. Needs a feature-gate / lint
  decision (see plan.md open question + ADR 0009 context). Callers
  (`release_handler`) get `undef` until then.
- **`ets:is_compiled_ms/1`** -- returns true for a compiled match spec;
  tied to the magic-ref repr (see the ETS compiled-MS magic-ref item).
- **`erts_internal:spawn_request/4`** -- deferred; promote when a real
  consumer (`peer`/`erpc`/proc_lib) fails an acceptance test.
- **`binary:decode_hex/1` + `encode_hex/1,2`** -- CONTINGENT on bit-level
  binary repr (closes with bit-binary chunk 4).
- **`zlib:set_controlling_process/2`** -- needs scheduler pid context
  (BIFs do not receive pid); low priority, deferred until a consumer.
- **`zlib:deflateParams/3` mid-stream continuity** -- true in-stream
  level change needs live Sync/Full flush in the base streaming impl.
- **`re` `{offset, N}` option** (latent) -- `run_inner` does not advance
  the scan to N (re-scans from 0); only matters if the `re.beam` `grun2`
  dispatch path is ever activated (DREAM handles `global` natively).
- **`net_kernel:dflag_unicode_io/1`** -- ERLY-OWNED (route to
  `erly-net-kernel-tokio` if a distribution consumer surfaces it).

Modules confirmed gap-free / pure-Erlang-auto-load: `math`, `lists`,
`maps` (HO paths deferred separately), `calendar`, `proplists`, `dict`,
`sets`, `ordsets`, `gb_trees`, `gb_sets`, `queue`, `io_lib`, `filename`,
`string` (unicode API). NOT-YET-SWEPT at per-BIF resolution (research
thread; mostly Chain-A-blocked pure Erlang): `sasl`/`release_handler`,
`observer`, `runtime_tools`, `inet_db`, `mnesia`, `dets`, `logger`,
`dialyzer`/`typer`.

## Network / TLS

- **Ranch echo round-trip probe** -- static investigation complete;
  B1 (prim_tty kernel supervisor) and B2 (file_server_2) are the
  ordered blockers. Once both land, un-ignore the ranch probe and
  confirm no additional BIF gaps. See
  `docs/process/ranch-verify-investigation.md`.
- Mutual TLS: full server-side client certificate verification
  (connect-side client certs and CN/SAN-to-node-name pinning in
  mTLS dist already work).
- `inet:controlling_process/2` caller-pid check (`{error, not_owner}`)
  + mailbox flush. Requires caller-pid threading into the BIF
  dispatch surface (cross-cutting change touching every BIF crate's
  `BifFn` type).
- TLS session resumption (correctness-acceptable today; perf
  CONTINGENT).
- SNI server-side `{sni_fun, F}` callback -- rejected at `ssl:listen`
  time with honest error; full crossing of the tokio/rustls boundary
  into an Erlang fun deferred.
- OCSP stapling -- knob landed (warns + proceeds); rustls
  integration deferred. See Security primitives section.

## Crypto

- **Password hashing -- DECIDED (2026-06-12): ship native + intercept the
  community NIFs.** OTP ships no argon2/bcrypt/scrypt; the dominant Elixir
  auth path (`mix phx.gen.auth`) depends on `:bcrypt_elixir` (default),
  `:argon2_elixir`, or `:pbkdf2_elixir`, and DREAM has no C-NIF ABI. The
  decision: (1) a native-Rust **`dreamvm-bif-password`** crate (Argon2id via
  `argon2`, bcrypt via `bcrypt`, scrypt via `scrypt`; PBKDF2 stays in
  `dreamvm-bif-crypto` over `:crypto:mac`), all RustCrypto password-hash
  crates emitting standard PHC / `$2b$` encodings so hashes round-trip with
  C BEAM; (2) **intercept the community libs' NIF-stub MFAs** at the
  dispatch level (the `code:*`/`prim_file:*` intercept pattern) so the pure-
  Elixir wrappers (`Bcrypt.Base`, `Argon2.Base`) run unchanged and only the
  C kernel is replaced; (3) unrecognised password NIFs surface a clear
  load-failure error naming the supported set. `:pbkdf2_elixir` is pure
  Elixir over `:crypto` and should already work (verify, no code expected).
  Pin the exact NIF MFAs/arities empirically against the hex packages at the
  implementation chunk (no fabricated shapes -- test-discipline.md).
  Full design + erly-boundary note (password hashing is pure BIF compute, an
  erly-migration candidate long-term) in `docs/crates/dreamvm-bif-crypto.md`
  *Password hashing -- DECIDED*. The `dreamvm-bif-password` scope doc lands
  with the crate (ADR 0005).

## File I/O

- **`dreamvm-node-substrate` `NodeSubstrate`-over-`ProcessTable` seam --
  the Chain-A keystone. C1-C8 LANDED.** The generic seam (a DREAM
  `NodeSubstrate` impl over `ProcessTable` whose host replies cross as
  queued `HostOp`s drained at the scheduler slot boundary -- the tokio
  host task cannot hold `&mut ProcessTable` per ADR 0014) is built and
  proven. It unblocks ALL in-process erly hosts (file/code/io/global/
  erpc/supervisor) and is DREAM's north-star convergence seam (ADR
  0011 / ADR 0015). Design + per-host seam delta:
  `docs/design/node-substrate-over-process-table.md` (Status: C1-C8
  LANDED) + `docs/crates/dreamvm-node-substrate.md` +
  `docs/crates/dreamvm-host-runtime.md`.
  - **LANDED:** C1 (`DreamSubstrateTx` + `HostOp` wire enum), C2
    (scheduler `HostOp` slot-boundary drain), C3 (`SupervisedFileHost`
    drive task), C4 (real-`.beam` file differential
    `crates/dreamvm/tests/file_diff_oracle.rs` -- **the file surface is
    CLOSED**, OTP-29.0.1-faithful `file:*`; the boot path uses OTP's own
    `file_server` intercepting to `prim_file`, the native
    `SupervisedFileHost` is the un-booted north-star swap), C5
    (`erly-node-substrate-conformance` hook -- `DreamSubstrateTx` runs
    the erly conformance battery), **C6 (shared `Arc<PidGenerator>` --
    the C5 pidgen-collision gap closed: `ProcessTable` holds
    `Arc<PidGenerator>`, hosts mint self-pids from the same counter, no
    more colliding pids for self-pid-using hosts)**, C7 (code host over
    the OTP `code_server` protocol: `load_binary`, basic load), C8 (io /
    `group_leader` host + the `HostOp::Send { from }` widening). With
    the file surface closed, the Chain-A pickups it unblocks (rebar3,
    dialyzer, dets/mnesia file tables, `file:path_consult/2`) each have
    an OTP-faithful file substrate to build on.
  - **REMAINING (C9-C12, the cluster hosts).** **C9 erpc -- see the
    distinct erly-merge-coordination item below; it must land atomically
    with the paired erly trait change.** Then C10 global (forces the
    `SubstrateQuery` request/reply escape hatch for authoritative
    `is_process_alive` mid-turn), C11 net_kernel (forces nodeup/nodedown
    `SubstrateEvent` forwarding; lowest urgency), C12 supervisor +
    gen_server (the convergence payoff, no new seam). **pg stays at the
    BIF layer -- NOT on this seam** (it never crosses the mailbox-reply
    boundary).
  - **`soft_purge` / `check_process_code` is O4d, not a C7 deliverable.**
    The C7 code host's purge path needs the per-process live-frame scan,
    which is the observability O4d introspection-signal chunk (see the
    Critical audit item + the observability roadmap). C7 landed the load
    path; purge wires to O4d when it lands.

- **C9 erpc host -- ATOMIC erly+DREAM landing required (FLAGGED:
  dual-repo erly-in-place build hazard).** C9 forces ADR 0015's
  Decision-2b trait change: `NodeSubstrate::reply_spawn_request` must
  gain a `requester: &Pid` argument (OTP's `{DOP_SPAWN_REPLY, Ref, To,
  Flags, From}` is unrecoverable from the ref alone; a sentinel hangs
  the requester). That signature change lives in **erly** (the
  `feat/spawn-reply-requester-pid` work: the trait + conformance battery
  + both erpc host call sites), driven via the erly agent-pool, NOT in
  this repo. **The hazard: erly is a path-dep on DREAM, so the moment
  erly `main`'s `reply_spawn_request` signature changes, every DREAM
  full-workspace build breaks until C9's DREAM-side `HostOp::SpawnReply
  { requester }` impl + `PendingDistSpawnReply` wiring lands to match.**
  The two MUST land atomically (coordinate the erly merge + the DREAM
  C9 commit as one integration step; do not merge the erly trait change
  ahead of the DREAM impl). C9 is also a cluster-path host: it needs a
  functioning 2-node dist test, not just the local seam. See the design
  doc's C9 entry + ADR 0015's seam-hardening amendment.
- Async file I/O off scheduler thread (currently blocks). Trigger:
  profiler shows file I/O blocking a scheduler thread. (Long-running I/O
  *inside* the host task offloads to the tokio blocking pool via
  `BifReturn::Trap`, as the current streaming `prim_file` ops already do.)
- `{time, T}` badarg parity in `prim_file:read_{file,link}_info/2`:
  unknown time value coerced to `local` instead of OTP's stat-first
  `{error, badarg}`; fix delegates time rendering to erly's
  `fs_ops` and retires the duplicate chrono conversion. See
  `docs/crates/dreamvm-bif-file.md` Deferred.

## Code loading

- `.boot` `$ROOT` / `$<Var>` placeholder resolution. ERLY-OWNED on
  the `erly-boot-script` side; DREAM consumes.
- Full `.boot` instruction set coverage (mnesia + others currently
  fail).
- Cover-compiled module support.
- Module-table cache + concurrent registry safety.

## Application / OTP

- **Chain A remainder (#36) -- OTP `application_controller` proper
  boot.** Remaining for true AC boot parity:
  - The env-seed-after-AC probe (`test/daemon/probe_env_seed_after_ac`)
    is `#[ignore]`d; un-ignore once `file_server_2` runs in test
    harnesses (the probe exercises the seed-after-boot ordering
    which requires a running AC environment).
  - `file_server_2` full boot via AC (Chain A prerequisite for
    many downstream items). Host-seam design DECIDED:
    `docs/design/node-substrate-over-process-table.md` + ADR 0015
    (the `NodeSubstrate`-over-`ProcessTable` keystone the host registers on).
- **`global` module** auto-loads and runs through interp unchanged.
  Remaining blockers for full single-node smoke: Chain A AC proper
  boot needed for auto-start through kernel supervisor. Multi-node
  gaps: `erlang:system_info(creation)` system_info key (backlogged
  separately under BIF surface gap-fill).
- **`global_group` module**: cluster partitioning. Same status as
  `global`.
- **`release_handler` / `relup` / `appup` / rolling upgrade.**
  ERLY-OWNED scaffolding (`erly-release`).
- **Distributed applications** (failover / takeover).
- **`code_change/3`** callback invocation in hot reload.
- **`sys` module surface** -- verified loadable; pure-Erlang routes
  through gen_server system-message dispatch. Watch for
  `format_status/2` callback edge cases.
- **`init:stop/1` non-integer fall-through** -- verify the
  `init.beam` stop pathway against Chain A AC boot.
- **`mix release` embedded mode** -- `VmConfig::boot.boot_mode`
  stored + `Scheduler::run_one` autoload gate wired per integration
  tests. Verify with a real `mix release --mode embedded` flow once
  Chain A AC lands.
- **`ERL_DIST_PORT` inbound EPMD bypass** (skip EPMD registration
  entirely per OTP 23+ `-start_epmd false`; the outbound bypass
  works). Promote when a consumer needs zero-EPMD operation.
- **`Config.Provider` runtime injection** -- `application:set_env/3`
  called after boot. Requires AC proper boot (Chain A file_server_2
  phase).
- **`RELEASES` file end-to-end smoke** (via `release_handler`) --
  gated on Chain A; the `$ROOT/releases/RELEASES` reader/writer
  exists.

## Port

- **Port bang-op residuals** (the `{Port, connected}` ack on the
  connect control message + `{Port, eof}` exit-signal landed). Open:
  - **`erlang:send/2` BIF not wired for port targets** -- only the `!`
    opcode (`op_send`) path delivers to ports; `erlang:send(Port, Msg)`
    via the BIF still hits `deliver_send`'s `BadTarget` -> `badarg`.
    Needs a port branch in send/2 (reuse `dispatch_bang_op`).
  - **`BangOpResult::Badsig` silently dropped** -- OTP sends a badsig
    exit signal to the port owner on a malformed control message; DREAM
    drops it. Wire the badsig exit-signal delivery.

## pg (Phoenix.PubSub / Phoenix.Tracker substrate)

- pg interpreter wiring: `Signal::Down` -> caller-pid sentinel
  cleanup pending scheduler context slot.
- pg dist-acceptor-wire oracle.
- **`Phoenix.Tracker.Shard` noproc race in 3-daemon cluster**
  (#tr-1 / #tr-2). Revised diagnosis: a Tracker.Shard
  crash-and-restart cycle triggered by cross-node pg/Tracker
  heartbeat traffic arriving right after dist connections establish.
  Existing retry loop in `cluster.rs` is a workaround. Next step:
  `DREAMVM_TRACE_EXIT_TO=Elixir.Phoenix.Tracker.Shard` in a 3-daemon
  run to confirm and identify the crash reason. Investigation notes
  in `docs/process/tracker-noproc-investigation.md`.

## Compat-binary tree

- **`erl` remaining gaps** -- `-boot`, `+K`, `+M*` flags;
  `.erlang` startup file; `-eval` full dispatch (Chain C second half).
  (Inline `-args_file` expansion + nested chaining + `-eval/-s/-run/-noshell`
  all LANDED in the 2026-06-12 compat-binary sweep.)
- **erlexec value-consuming flags vs the shim shell scan** -- the
  shim's `erl_shim_wants_shell` groups values by the "non-flag tokens
  follow their flag" rule, but erlexec knows per-flag arity: real OTP
  treats `-env FOO -noshell` as `-env` with two values (shell stays
  ON); the shim reads `-noshell` as a fresh flag and suppresses.
  Faithful fix needs an erlexec-arity table. Known divergence,
  documented here per beam-compatibility loudness; revisit if a real
  tool trips it.
- **Direct bare `iex`/`mix` symlink invocation semantics** -- all
  four shim basenames share the shell-unless-suppressed default, so
  a *direct* bare `iex` (not via Elixir's launcher script, which
  always injects `-noshell`) now opens an Erlang REPL rather than
  idling headless. Right behaviour is an IEx shell -- that rides the
  "Elixir release bundle" item below; basename-aware dispatch is the
  seam when it lands.
- **`epmd`** -- erly has `erly-epmd-tokio` (client); decision on
  shipping our own daemon vs piggybacking on system epmd.
- **`heart`** -- heartbeat auto-restart binary.
- **`run_erl`** + **`to_erl`** -- detached console + attach.
- **`erl_call`** -- RPC CLI.
- **Elixir release bundle + FHS install** -- the `bin/iex` symlink
  is wired; full Elixir boot still needs `-s elixir start_iex`
  dispatch and the `elixir.beam` / `eex.beam` / `mix.beam` modules
  loadable on the code path.
- **`gleam`** -- Gleam build tool runs against any BEAM; verify
  `gleam run` smoke after `-eval` full dispatch + `-boot` script
  executor for `start_clean` / `no_dot_erlang`.
- **`dialyzer`** + **`typer`** -- separate scoping pass; large.
- **`ct_run`** -- common_test framework runner; separate scoping.
- FHS layout decision (where DREAM installs so `which erl` resolves).
- asdf / mise / kerl plugin so version-managers work.
- **`.erlang` startup file** (#101) -- the `.boot` script path
  works; the lazy-load path (no `--boot`) is blocked on Chain C:
  stdlib is not preloaded, so dispatching `c:erlangrc/0` there
  would immediately fail with `{error, nofile}` from
  `code:ensure_loaded(c)`. OTP source: `lib/stdlib/src/c.erl::erlangrc/0,1`.
- **VM flag wiring from `vm.args`**: `+Bd`/`+Bi`/`+Bc` (break mode),
  `+W`. These are accepted, logged, and explicitly not wired:
  break mode (Ctrl-C handler shape is fixed at v0.5; wiring requires
  SIGINT handler installation at daemon startup) and driver warning
  mode (`+W`; port layer not wired to a warning-level knob yet).
  (`+t` LANDED: wired pre-boot via `extract_atom_table_size`; `+zdbbl`
  LANDED; `-args_file` chaining LANDED; unrecognised-`+`-flag warning LANDED.)
- **`asdf-dream` plugin** for the asdf ecosystem.
- **`rex` gen_server auto-start** on distributed node boot
  (prerequisite for `erl_call` / `rpc:call` via the legacy `rex`
  path).

## Observability / introspection (BEAM-shaped only)

> **The BEAM observability surface is DECIDED -- see ADR 0016 +
> `docs/design/beam-observability-surface.md`.** That design consolidates
> the scattered `erlang:trace/3`, `trace_pattern`, `system_monitor`,
> `seq_trace`, `system_profile`, cross-process `process_info`,
> `statistics`/`scheduler_wall_time`, `:dbg`/`:recon`/`observer_cli`/
> `etop`/`:tprof`, and tool-attach entries into one IN/CONTINGENT/OUT
> boundary + the O1-O8 roadmap + the trace differential-oracle strategy.
> **O1-O4c LANDED (the substrate-buildout session):** O1 (trace
> match-spec evaluation via the shared ETS evaluator), O2 (trace
> timestamps + scheduler/proc events), O3 (`system_monitor`
> `busy_port`/`busy_dist_port`/`long_message_queue`), O4a-O4c (the
> cross-process `process_info` introspection-signal substrate + the
> snapshot keys: dictionary, stack_size, catchlevel, label, backtrace,
> current_function/location, garbage_collection_info). **REMAINING on
> the roadmap:** O4d (`soft_purge`/`check_process_code` via the same
> introspection-signal frame scan -- the audit false-negative fix +
> the C7 code-host purge dependency), O4e (residual cross-process
> snapshot keys), O5 (IP-tracer port + `:dbg` smoke), O6 (`seq_trace`
> cross-node), O7 (trace differential oracle `xtask gen-trace-oracle`),
> O8 (`dreamvm-trace` crate extraction + `dreamvm-bif-runtime-tools`).
> The entries that remain below are *adjacent* surfaces the design
> deliberately does NOT own (Rust-side logging, DREAM-internal dispatch
> tracing, crash stacktraces, the io_server / SASL / logger kernel-boot
> stack).

- **Statistics key-parity context (subsumed by ADR 0016).** Per-key
  detail + OTP 29.0.1 citations in
  `docs/process/key-parity-sweep-2026-06-12.md`. The fix-now keys
  (`statistics(garbage_collection|io)`) and the DEFER-to-multi-scheduler
  keys (`run_queue_lengths`/`active_tasks_all`/`microstate_accounting`)
  are classified in the observability design section 4. Architectural
  non-fixes documented there too: `time_warp_mode`/`time_offset` (no
  multi_time_warp), `kernel_poll` (false vs true).
- **NIF-surface sweep residuals (still open).** From the prim_*/
  erts_internal fabricated-shape sweep (peek_head/try_lock/unlock landed):
  - **`prim_tty:wcswidth/1` arg-shape** -- OTP C NIF takes a binary of
    4-byte-LE wchar_t; DREAM takes a codepoint-integer list. Not on any
    boot path (internal uses go through wcwidth); fixing would break
    DREAM's own callers -- coordinate if ever wired.
  - **`erts_internal:get_creation/0`** -- DREAM returns `1` for a
    non-distributed node; OTP returns `undefined`. Deferred.
- **`DREAM_LOG_FILE` residuals** (2026-06-12 landing follow-ons): no
  `dream.toml [logging] file` rung (env-only, consistent with
  `DREAM_LOG`; config-file parity would belong in `dreamvm-config`'s
  precedence chain); no rotation / size cap on the file target (fine
  for trace sessions, matters for long-lived daemon logging);
  `dream run` never installs a tracing subscriber at all -- only the
  daemon path calls `dreamvm_logging::init`, so run-path Rust-side
  tracing goes nowhere regardless of target.
- **Fixture-shape audit sweep for case-identity folding.** OTP 29
  erlc folds `case Call of V -> V end` into a tail call and
  known-fun invocations into direct calls; the d1c suite was proving
  precedence on one opcode site while claiming five. Sweep other
  fixture-based tests that use the case-identity trick to claim
  non-tail position (erlang_runtime_bifs.rs already uses arithmetic
  pins; the rest of the tree is unaudited).

- **Dispatch-trace residuals** (the process-BIF + send streams landed
  2026-06-12; boot now shows 469 process_bif + 74 send events where
  it showed zero): `trace_send_bif` is sprinkled at six dispatch
  sites because no shared interp-side wrapper exists around
  `ctx.process_bif_table.dispatch` (different borrow/arg shapes per
  site) -- a future dispatch path can forget both traces; a
  consolidating helper is the follow-up. Minor: `Bif1`/`Bif2`/`GcBif`
  inline-BIF arms still emit no dispatch events (BIF-table only,
  lower diagnostic value), and the pid-id extraction idiom is
  inconsistent (`u64::from(..id())` vs `as u64`).
- **Crash-report stacktraces are shallow.** The user_drv badarg
  crash report carried `error_info` with only
  `[{gen_statem,terminate,7,[]},{proc_lib,init_p_do_apply,3,[]}]` --
  no frames from the actual raising site, and `[]` where OTP carries
  file/line annotations. Each raw-mode shell layer this session
  needed a full dispatch trace to localise what OTP's crash report
  states directly. Audit DREAM's stacktrace capture depth +
  annotation pass-through on the exception path.
- **Trace-tool attach (`:dbg`, `:recon`/`:redbug`, `:tprof`, `:fprof`/
  `:eprof`/`:msacc`/`:cprof`, `:lcnt`, `observer_cli`/`etop`) -- all
  classified in ADR 0016 / the observability design** (roadmap O1-O8):
  `:dbg`/`:recon`/`observer_cli`/`etop` are IN (gated on match-spec
  evaluation + the IP-tracer port + cross-process `process_info`); the
  profiling collectors are ERLY-OWNED wrapped by a future
  `dreamvm-bif-runtime-tools`; `:lcnt` is OUT (DREAM's per-scheduler
  lock-free topology has no OTP-shaped locks to count). Verification
  probes already exist (`dbg_tracer_probe`, `recon_probe`,
  `tprof_probe`, `observer_cli_bif_surface`).
- **SASL error reports + legacy `error_logger` shape.** Routes
  through OTP's gen_event mechanism; full path needs Chain A
  kernel boot (event manager). Not a BIF surface gap.
- **`logger_olp` full smoke** -- BIF primitives verified; the
  full end-to-end smoke needs OTP `timer` server + live `logger_sup`
  -- blocked on Chain A.
- **`logger_std_h` + `logger_olp` substrate** -- allow OTP's
  default handler to run. Requires `logger_sup` + `logger_olp` as
  real supervised kernel processes (Chain A).
- **`user_drv` + `group` full stack.** The io_server protocol
  phases (user registration, sync io_request round-trip,
  `io:get_line`/`get_chars`, `-remsh` passthrough) are in; the full
  user_drv/group stack rides the interactive-shell arc in plan.md.
  Largest daily-ops pain.

## Cluster ops + discovery

- **`net_adm:host_file/0`** -- pure Erlang using
  `file:path_consult/2`, which goes through `file_server_2`.
  Probe added (`#[ignore]`d with exact cause). Chain A remainder
  (file_server_2) is the remaining blocker.

## Daemon lifecycle + systemd

- **`logger_disk_log_h` file handler** -- OTP's rotating file log
  backend (`max_no_bytes` + `max_no_files`). Required for file-
  based logging (vs stderr-only). Dependency: `disk_log:*` + file
  write.

## Cgroup + NUMA + resource awareness

- **`+stbt` scheduler bind type** -- NUMA-aware CPU affinity.
  Multi-socket production hardware suffers L3 cache misses without
  this. Deferred to v0.7: approach is `core_affinity` crate +
  tokio's `on_thread_start` hook. Requires multi-scheduler substrate.

## Security primitives

### TLS hardening (single-tenant)

- **OCSP stapling** -- knob landed; full implementation deferred.

  The `[tls] stapling = true` knob and `{stapling, ...}` SSL option
  both parse correctly. When `stapling = true` is requested, DREAM
  emits a `tracing::warn!` once per call and proceeds without stapling.

  Implementation path (rustls integration):
  1. Custom `rustls::server::ResolvesServerCert` wrapping
     `ResolvesServerCertUsingSni`, attaching cached `OcspResponse`
     DER blob to each `CertifiedKey` from `resolve()`.
  2. Background task fetches OCSP responder URL from leaf cert's AIA
     extension, updates cached response before `nextUpdate` expires.
  3. Pass to `ServerConfig::with_cert_resolver`.
  4. Client-side stapling via custom `ServerCertVerifier`.
  5. Wire `TlsConfig::stapling` from `dreamvm-config` into
     `dreamvm-bif-ssl`.

### Crypto API surface

- **Password hashing strategy** (see Crypto cluster).

### `:public_key` surface

- **`public_key:pkix_path_validation/3` leaf -- residual non-standard
  cert algorithms.** The `crypto:verify/{5,6}` leaf is now correct for
  RSA + ECDSA cert signatures (any digest x any wired curve; the
  digest-curve hard-coupling that silently raised `notsup` on common
  pairings like P-256/SHA-384 is fixed and KAT-verified against OTP
  29.0.1). The call chain is documented explicitly in
  `docs/crates/dreamvm-bif-crypto.md` ("The `crypto:verify/5` ->
  `pkix_path_validation/3` chain"). Residual leaf gaps that still break
  a non-standard chain, each raising loud `notsup` (not a silent wrong
  answer): (a) DSS / ed448 / Ed25519ph / ML-DSA leaf signature
  algorithms -- `crypto:verify` supports `rsa`/`ecdsa`/Ed25519 (the
  **Ed25519 EdDSA leaf is resolved**: `crypto:verify(eddsa, none, ...)`
  via `ed25519-dalek`, KAT-verified against OTP 29.0.1 + RFC 8032 --
  see "EdDSA (Ed25519) sign/verify" in the crate scope doc); (b)
  RSASSA-PSS certs that demand a distinct MGF1 md (the `rsa` crate ties
  MGF1 to the signing digest -- see "Bounded PSS residual"). Promote
  per consumer: ed448 / Ed25519ph cert chains need a maintained ed448 /
  prehash-Ed25519 verify backend; ML-DSA needs a PQC backend. Out of
  immediate v0.6 web-PKI scope.
- **`crypto:verify(ecdsa, ...)` narrow error-parity residuals (pre-existing,
  loud, never silent-wrong).** Probed against OTP 29.0.1: (a) an unknown/bogus
  curve atom -> OTP raises `error:badarg` ("Could not get ECDSA public key"),
  DREAM raises `error:notsup`; (b) an `md5` digest -> OTP hashes and returns
  `false` (md5 is a built digest), DREAM raises `error:notsup` (md5 absent from
  `ecdsa_digest`); (c) error *ordering* when both curve and digest are bad --
  OTP resolves the key first (badarg dominates), DREAM checks the digest first.
  All three are loud errors, not a silent wrong `true`/`false`, and exercise no
  real web-PKI cert (md5/bogus-curve ECDSA certs do not occur). Promote only if
  a differential-oracle parity sweep flags them. Curve coverage beyond
  secp256r1/secp384r1 (secp521r1 is actually built in OTP-29) tracks under the
  existing "ECDSA with curves beyond secp256r1/secp384r1" deferred item.
- **PKCS#8 der_decode residuals** (unencrypted + encrypted/PBES2 decode
  landed). Open:
  - **Intermediate cipher-info shape divergence (documented, niche).**
    DREAM's `pem_decode/1` returns an encrypted entry's cipher-info as
    `{<<CipherName>>, <<FullEncPkiDer>>}` (re-parsed at decrypt time) vs
    OTP's `{CipherName, #'PBES2-params'{...}}` record. The common
    `pem_entry_decode(Entry, Password)` path is OTP-correct; only code
    that manually destructures the PBES2-params record observes it.
  - AES-128-CBC path lacks a dedicated test; `pem_entry_decode/2` on an
    already-decoded tuple `badarg`s where OTP returns it unchanged
    (minor edge); legacy PBES1/DES-EDE3/AES-192 honest-`notsup` until a
    consumer needs them.
- **PKCS#12 parsing** (#75) -- `.p12` / `.pfx` cert bundle loading.
  v0.6-CONTINGENT (trigger: operator with PKCS#12 provisioning).

### Binary_to_term safety (single-tenant)

- **`binary_to_term/2 [safe]` full atom-creation restriction.**
  Requires a tag-scanning pass before decode (fun-term rejection
  and `max_depth`/`max_size` caps are already enforced). Promote
  when a consumer relies on atom-creation restriction.

## Process-level resource caps

- **`fullsweep_after` process flag wire to `ProcessHeap::set_max_minor_gcs`.**
  Mechanism exists in GC; wire from flag storage is absent.
- **`max_heap_size` post-GC kill path.** The post-GC structural
  signal (cross-layer) remains; pre-GC enforcement and the
  error_logger warning work.

## Production monitor hooks

> Classified in ADR 0016 / the observability design (section 2 +
> roadmap O3 for the monitor surface; `system_profile` is a STUB today,
> v0.6-IN for `runnable_procs`/`scheduler`/`exclusive` emission). Fix
> locations below.

- **`{busy_port, true}` + `{busy_dist_port, true}` live trigger.**
  O3 LANDED the `system_monitor` OPTION + message SHAPE for both;
  what remains is the actual back-pressure instrumentation on the
  port + dist send paths (DREAM has no port back-pressure today, so
  the signal never fires). The live trigger pairs with ADR-0014 dist
  work. (`long_message_queue` is fully LANDED in O3.)
- **`system_profile` event hook points.** `runnable_procs`,
  `scheduler` activity, `exclusive` mode. `ProcessStatus`
  transitions exist; profiling channel hooks don't.

## Rust-substrate OOM safety

- **`std::alloc::set_alloc_error_hook`** -- infrastructure landed
  (feature-gated `oom-hook`). Stabilise once Rust
  `alloc_error_hook` (#51245) ships stable.

## Other resilience

- **`cancel_timer` thread safety** under multi-scheduler.
  `dreamvm_timer` wheel has no documented thread-safety contract;
  latent bug for multi-scheduler chunk. CONTINGENT on multi-
  scheduler landing.

# Hot upgrade lifecycle

The existing `release_handler` / `relup` / `appup` entry is
ERLY-OWNED but the BIFs + behaviour callbacks it needs are spread
across other clusters. This section names them as a coherent set.

## Release handler dependencies

- **AC proper boot (Chain A) is a hard prerequisite.**
  `release_handler` calls `application_controller:get_master/1`,
  `application:which_applications/0`,
  `application_controller:prep_config_change/0` + `config_change/1`
  + `change_application_data/2` on every install.
- **Add `file:rename/2` + `file:make_link/2` to the release-handler
  smoke list explicitly** (both implemented under Chain F).
- **`application_master:get_child/1` live on DREAM's AC.**
  `release_handler_1:get_supervised_procs` calls
  `application_controller:get_master(App)` then
  `application_master:get_child(MasterPid)`. If the AC placeholder
  doesn't start real masters, `get_supervised_procs` returns `[]`
  and all `{suspend/resume/code_change}` instructions silently
  no-op.
- **`erl_prim_loader:read_file/1`** on DREAM's code path. Used by
  `release_handler_1:load_object_code`. Auto-loaded
  `erl_prim_loader.beam` calls down into `prim_file` (already
  present read side); smoke test needed before relup work.

## Behaviour callback dispatch verification

- **`sys:get_status` shape verification.** `release_handler_1:get_proc_state`
  pattern-matches `{status, _, {module, _}, [_, State, _, _, _]}`
  where `State` is `running | suspended`. DREAM's gen_server
  `system_get_status` reply shape must match exactly.
- **`gen_statem:system_code_change/4` dispatch.** gen_statem uses
  `code_change/4` (arity 4), not `/3`. Verify DREAM's sys-chain
  dispatches `/4` for gen_statem processes vs `/3` for
  gen_server/gen_event.
- **`supervisor:code_change/3` upgrade path.** `{update, Mod,
  supervisor}` low-level instruction calls `supervisor:code_change/3`
  which calls `Module:init/1` to get new child spec + diffs against
  current. Live upgrade test needed.

## Cluster semantics doc

- **`code:atomic_load/1` cluster meaning** -- "atomic" is single-
  node; cross-node atomicity requires `sync_nodes` in relup OR the
  DREAM 2PC path. Document when `atomic_load` lands.
- **DREAM 2PC vs OTP `release_handler` division of labour** --
  `release_handler` is per-node; DREAM's 2PC is a parallel DREAM-native
  fast path. They don't bridge today. Document the division.
  Investigation notes in `docs/design/atomic_load-cluster-semantics.md`.
- **`restart_emulator` in relup = clean shutdown in DREAM.** No in-
  process restart loop (heart-driven path is OUT); rely on
  systemd/Docker restart policies. Fail loudly on
  `restart_new_emulator` with `{error, no_erts_upgrade_path}`.

# Test infrastructure

- **`loom` concurrency harnesses.** The full list and per-chunk
  mapping is governed by ADR 0014 / `multi-scheduler-runtime.md`
  ("loom concurrency-test DoD"): cross-scheduler MPSC inbox (FIFO +
  no-loss), work-stealing deque integration, `DistInboxRouter`
  sharding, `PortTable` notify race, `AsyncBifVmState` isolation,
  migration-FIFO flush. The `SocketDeliveryRegistry` harness is the
  template. DoD on every multi-scheduler substrate chunk.
- **Property differential oracle xtask** -- given a proper property
  module, run against pinned OTP + DREAM, compare outcomes. Extends
  differential discipline to composition-level correctness.
- **Rust proptest expansion** to `dreamvm-interp` (load+call
  soundness), `dreamvm-ets` (match-spec purity), `dreamvm-gc`
  (reachability preservation), `dreamvm-distribution` (ETF round-
  trip identity). Proptest already a workspace dep.
- **`proper_statem` / `proper_fsm` stateful unlock** requires
  `erlang:trace/3` (landed) + `apply_fun` trap+resume.
- **`two_sessions_with_different_patterns_each_receive_own_events`
  is flaky** under parallel test execution; trace registry global
  state contention. Passes in isolation. Root fix is the test
  harness sharing VmRegistries across tests. Workaround:
  `cargo test ... -- --test-threads=1` for trace tests, or serialize
  via `serial_test` per-binary mutex.

# Erly consumption

Net-new erly crates DREAM should consume for v0.6. Each names a
specific v0.6 use case + wire-up location.

- **`erly-rpc-tokio`** -- `rpc:call/4` substrate. Wire in
  `dreamvm-distribution`.
- **`erly-io-host-core`** -- substrate-generic `io_protocol` group-
  leader host. Required for distributed `io:format`, `rpc:call`
  output capture, eunit io capture. Wire into a new `dreamvm-bif-io`
  or fold into `dreamvm-host-runtime`.
- **`erly-erpc-host-tokio`** -- erpc `SPAWN_REQUEST` handler.
  Required for `erpc:call/4` (Elixir's default RPC). Wire into
  `dreamvm-host-runtime`.
- **`erly-dist-pool-tokio`** -- async multi-peer connection pool +
  reconnect + fan-out. Wire into `dreamvm-node`. Solves the
  auto-reconnect + `DistInboxRouter` items.
- **`erly-trace-events`** + **`erly-tracer-client`** -- OTP binary
  trace file reader + IP-tracer client. Wire into new `dreamvm-trace`
  crate.
- **`erly-fprof-tokio`** + **`erly-eprof-tokio`** +
  **`erly-msacc-tokio`** + **`erly-cprof-blocking`** +
  **`erly-cover-blocking`** -- profiling/coverage async clients.
  Wire into new `dreamvm-bif-runtime-tools`.
- **`erly-crashdump`** -- OTP `erl_crash.dump` reader. Wire into
  future `dreamvm-crashdump` for OTP-text crashdump emit alongside
  CBOR.
- **`erly-process-info-tokio`** + **`erly-system-info-tokio`** --
  async cross-node introspection clients. Wire into
  `dreamvm-host-runtime` for cluster-ops queries.
- **`erly-persistent-term-tokio`** -- async cross-node
  `persistent_term` queries. Wire into `dreamvm-host-runtime`.
- **`erly-global-tokio`** -- async `global` registered-name
  queries. Wire into `dreamvm-host-runtime`.
- **`erly-anchor-tokio`** -- peer-side cleanup-on-disconnect.
  Required for tracing teardown on observer disconnect.
- **`erly-net-kernel-tokio`** -- async client for
  `net_kernel:get_state`, `connect_node`. Wire into `dreamvm-node`.
- **`erly-code-host-core`** -- substrate-generic `code_server` host.
  Required when peers query DREAM's code server via
  `{code_call, Pid, Req}`. Wire into `dreamvm-host-runtime` or new
  `dreamvm-bif-code-host`.

## Erly-side roadmap items DREAM should track

- **`erly-etf` is the leading 1.0 candidate per erly's plan.**
  `dreamvm-etf` + `dreamvm-distribution` + `dreamvm-bif-erlang` +
  `dreamvm-loader` all depend. Ensure DREAM's thin wrappers are
  clean before erly-etf hits 1.0 (Hyrum's Law kicks in).
- **`erly-sys` oracle is the last unfinished ADR-0008 oracle** per
  erly's plan. DREAM's `sys:get_state`/`replace_state`/`get_status`
  items depend.
- **Phase 9.5 capability triplets active in erly** (`erly-code` +
  `erly-code-blocking`, `erly-port-info` + `erly-port-info-blocking`).
  When erly ships `erly-code-blocking`, DREAM's
  `dreamvm-host-runtime` should pick it up rather than reinventing
  the wire codec.

## Erly crates NOT to consume (preempting future questions)

- `erly-node-blocking`, `erly-erldist-blocking`,
  `erly-dist-pool-blocking`, `erly-rpc-blocking` -- blocking-runtime
  variants; DREAM is tokio.
- `erly-genserver-*`, `erly-supervisor-host-*` -- DREAM runs OTP
  `.beam` files through interp; consuming Rust-native gen_server
  hosting would bypass interp + break BEAM-compat.
- `erly-erl-ast`, `erly-erl-rewrite`, `erly-core-erlang`,
  `erly-spec*`, `erly-types*` (direct) -- static-analysis tools;
  only earn place if Tier 2 JIT triggers.
- `erly-cluster*` (full surface) -- operator control-plane tools,
  not node-participant. DREAM is a participant.
- `erly-mnesia`, `erly-dets`, `erly-disk-log`, `erly-ets-snapshot`
  -- offline file readers, not runtime modules.

# Crate organization

## New crates

- **`dreamvm-trace`** (layer 6/7). Owns trace flag types, trace-
  event emission helpers used at dispatch sites, IP-tracer port
  resource type, per-MFA match-spec entry storage, `call_time` +
  `call_count` accumulators. `dreamvm-bif-erlang` exposes the BIF
  surface that delegates.
- **`dreamvm-bif-runtime-tools`** (layer 6). Wraps `erly-fprof`,
  `erly-eprof`, `erly-msacc`, `erly-cprof`, `erly-cover` exposing
  them as BIF surfaces matching the OTP `runtime_tools` application
  boundary.
- **`dreamvm-compat-bins`** (layer 8). Umbrella crate for the
  compat-binary tree: `erl`, `erlc`, `iex`, `elixir`, `mix`, `gleam`,
  `epmd`, `heart`, `run_erl`, `to_erl`, `erl_call`, `escript`. Each
  as a `[[bin]]` target.

## Crate splits

- **`dreamvm-sched` god-object decomposition** (also under
  Substrate). Split into `dreamvm-sched` (run loop), `dreamvm-env`
  (code/atoms/modules/ets), `dreamvm-controllers` (AC / boot).
  Land before multi-scheduler.

## Crates to branch (mirror ADR 0012 pattern)

- **`dreamvm-types`** (84-line scope doc, v0.6-CONTINGENT). Built
  for JIT Tier 2 which only lands if the perf bar demands it.
  Recommendation: move to a `tier2-prep` branch, remove from `main`,
  re-pull when the perf measurement triggers Tier 2 work. Needs an
  ADR.

## Crates to audit

- **`dreamvm-etf` vs `erly-etf` overlap.** DREAM ships `dreamvm-etf`
  alongside the `erly-etf` it consumes. Why both? Research thread:
  walk `dreamvm-etf` exports and decide per-symbol: upstream /
  DREAM-side / merge into `dreamvm-distribution`. Not blocking v0.6
  but worth a clean-up pass when other distribution work touches it.

# Concrete v0.6-IN items with known fix locations

- **`put_record/6` (opcode 189) -- OTP 29+ native-record creation.**
  Stub landed: modules with opcode 189 load cleanly and a stale call
  raises `error:{badrecord, Id}`. Full impl rated XL: requires
  `Repr::NativeRecord` in `dreamvm-term`, GC integration, per-VM
  `ErtsRecordEntry` table staged across code loads, module-load-time
  registration. Trigger: a real OTP 29 consumer compiles with native
  records (`is_native_record` always branches away in current OTP
  stdlib). See `docs/process/opcode-coverage-audit-2026-06-06.md`.

## Audit round 2 (2026-06-11): cross-crate items with fix locations + decisions

An independent two-round audit landed dozens of in-crate fixes plus a
build wave. These are the remaining items whose
fix spans crates a single-crate agent could not touch; each carries its
OTP citation, fix location, and decision inline. `DECISION:` marks a
direction already settled.

### Critical (corrupts running processes / production paths)

- **Per-process live-frame tracking for `soft_purge` / `check_process_code`.**
  `CodeServer::{soft,hard}_purge` (`dreamvm-code-server`) scan
  `Process.spawn_intent`, but `sched::drain::drain_spawn_intents`
  `take()`s `spawn_intent` once a process materializes -- so a process
  running OLD code past its spawn frame is invisible, and `soft_purge`
  returns `true` (purges live code) under it. `interp::check_process_code/2,3`
  is hard-coded `false` for the same root cause. **This breaks the
  headline Phoenix rolling-reload workload** (purge can drop code a live
  session still runs). OTP `erts_code_purger.erl::check_proc_code/4`
  (:186-245). FIX: a per-process "holds live frames in module M?" query
  in `dreamvm-process`/`dreamvm-interp` (the call stack lives layer-7;
  same layer-6/7 split as `process_info(backtrace)`), consumed by the
  code-server scan. A real failing test needs a running old-code process,
  not the synthetic `spawn_intent` re-insert. XL, architectural.
  **Now scoped as observability O4d** -- the layer-6/7 mechanism it needs
  (the introspection signal: park requester, target self-serves a live
  frame scan at its next reduction slot) LANDED as O4a-O4c; O4d reuses it
  for the per-process "holds live frames in module M?" verdict. See
  `docs/design/observability-o4-introspection.md` section on O4d + the
  C7 code-host purge dependency.

- **`sched::boot_executor::drive_until_exit` async-delivery race.**
  (`crates/dreamvm-sched/src/controllers/boot_executor.rs` ~521-531, the
  `RunResult::Drained` -> `next_timer_deadline` sleep.) When no process is
  `TrapWaiting` but a socket delivery is in flight, the loop sleeps all the
  way to the nearest `receive ... after` deadline without re-draining the
  socket-delivery registry -- so a `{tcp,...}`/`{ssl,...}` payload pushed by
  a reader task during the sleep is not delivered until a far-off timer
  fires. Affects the **production boot path** and leaves the six `tcp_*`
  probes latently flaky (one was stabilized in-test this session). FIX: cap
  the sleep to a small poll interval when
  `scheduler.socket_delivery_registry().registration_count() > 0`.

### BEAM-compat divergences (v0.6-IN)

- **`fun erlang:halt/0` via a native HO BIF skips the flush-drain.**
  The normal `halt` flush-drain landed (the three dynamic-apply sites);
  the gap is a `fun erlang:halt/0` dispatched by a *native* HO BIF (e.g.
  `lists:foreach(fun erlang:halt/0, [x])`) reaching `apply_fun_inner`'s
  static-BIF arm, which has no `ProcessBifCtx` and takes the immediate
  `process::exit` body. Unusual; wire when `apply_fun_inner`'s
  external-fun arm gains `ProcessBifCtx` access (same fix as the
  runtime-intercept HO-BIF gap below).
- **Daemon banner residual:** `NodeTerminated` in `daemon_cmd.rs` drive
  thread uses raw `eprintln!` (not `daemon_enote!`) -- a crash path that
  should be gated on shell mode. (The banner-floor fix landed.)
- **Workspace Cargo version is stale (0.4.0).** Leaks into
  `system_version`, the CLI boot/daemon banners, and the CBOR crashdump
  header. Bump `Cargo.toml workspace.package.version` when v0.6
  versioning is decided; the strings self-heal.
- **Dynamic-apply intercept gaps (the runtime + pdict families are
  reachable; these remain).** (a) `apply_fun_inner`'s external-fun arm
  has no `ProcessBifCtx`, so a `fun erlang:system_info/1` (or
  `fun erlang:erase/1`) dispatched by a *native* HO BIF
  (`lists:foreach`/`map`, `maps:map`) routes into the `.beam` nif_error
  stub -- the ignored test `pdict_via_higher_order_bif_apply_fun`
  reproduces it (OTP: `[1, undefined]`). (b) The non-runtime intercept
  families (code / init / file / port / persistent_term CallExt
  intercepts) are still unreachable via dynamic apply -- e.g.
  `apply(persistent_term, get, [K])` from erl_eval. Sweep the same way.
- **Match-spec `IsFunctionArity` requires a literal N at compile time.**
  OTP compiles guard-BIF args as general expressions, so
  `{is_function, '$1', '$2'}` is plausibly legal but a DREAM compile
  error. Unverified -- probe first.
- **Match-spec `ets:match_spec_run/2` caller-pid residual.** The
  do_catch body model + guard_tab + arithmetic comparators landed; the
  registry path (`EtsRegistry::match_spec_run`, no caller pid)
  guard-fails `self/0`/`node/0`. Thread a caller pid into it if a real
  consumer needs them there (OTP runs `match_spec_run` in the calling
  process).
- **`xtask gen-ets-oracle` spot-checks are hardcoded 1-13.** An
  is_record spot-check (entry 14) would extend coverage; xtask was
  outside the is_record chunk's crate constraint.
- **Hoist a `Term`-level tuple-record predicate.** The is_record
  guard arm added a layer-legal but heavy `dreamvm-ets` ->
  `dreamvm-bif-erlang` dep edge (pulls loader/flate2/chrono into
  ets's build closure). The established sharing pattern for type
  tests is a `Term::is_*` helper in `dreamvm-term`; moving the
  tuple-record predicate there and pointing both consumers at it
  drops the edge. Three-crate refactor; deliberately deferred.
- **Kernel boot logs `Supervisor received unexpected message {'DOWN',
  Ref, process, Pid, normal}`.** Every `--start kernel` boot emits one
  such error report (observed on all `dream erl` runs). Some DREAM
  substrate delivers a monitor DOWN that OTP never sees (a monitor not
  demonitored on the success path, or a DOWN routed to the wrong
  process). Cosmetic in output but a real divergence; locate the
  monitor's origin and fix the leak.
- **ETS compiled match-spec must be a magic ref -- GOVERNED BY ADR 0013
  (chunk N5).** `ets:match_spec_compile/1` returns `{'$dream_ms', Spec}`
  (a tuple); OTP returns a MAGIC REF (`erts_db_make_match_prog_ref`), and
  `ets:is_compiled_ms/1` checks it. Observable via `is_reference/1`. Same
  representation class as `re:compile`, `binary:compile_pattern`, and zlib
  stream handles (all `Repr::Resource` where OTP uses `reference()`) -- ONE
  cross-cutting work item. ADR 0013 folds it into the narrow-Term redesign:
  the boxed-ref payload gains a magic-payload slot + a `Ref -> program`
  side table, so these return real `is_reference/1`-true refs. Sequenced as
  N5, after the boxed-ref variant lands. See ADR 0013 §3.
- **Distributed-spawn `monitor`-on-spawn arity-vs-arglist badarg**
  (residual; the live-path name/alias exit resolution + the monitor arm
  landed). An arity-vs-arglist mismatch in `spawn_request` should reply
  `{error, badarg}` rather than spawning (OTP `dist.c` arg-list arity
  check). Plus a **2-node daemon differential** for the name/alias exit
  variants (currently drain/collect-level unit tests only) -- a live
  `erl -name` peer doing `exit({global,Name},R)`/`exit(Alias,R)`/
  `demonitor` into a DREAM daemon; needs the `TEST_ERL_SNAME`-gated
  harness shape.
- **Dense channel-number index space -- N2 LANDED the node-index table;
  VERIFY the conversion BIFs read it.** OTP's remote-node channel number
  is the dense `atom_val(sysname)` (0..MAX_ATOM_INDEX, 0=local); DREAM
  packed `(shard_id<<20)|local`, so `ref_to_list/1`/`pid_to_list/1`/
  `port_to_list/1` output and `list_to_ref/1`/`list_to_port/1` parsing
  diverged. ADR 0013 chunk N2 (LANDED: "dense node-index table + pid/port
  packing") gives `dreamvm-term` the OTP-faithful node-index table (the
  in-VM node index *is* the node atom's `AtomIndex` index). REMAINING:
  confirm the `*_to_list`/`list_to_*` conversion BIFs now read the dense
  index off the table rather than re-deriving the old packed form -- the
  table landed, the BIF-side wiring should be spot-checked against a
  2-node `ref_to_list` differential. See ADR 0013 section 2.
- **interp HO-BIF trap-resume substrate.** A `.beam` fun passed to a
  native HO BIF (`lists:sort/2`, `filtermap/2`) parking on `receive`
  trips the `apply_fun` fault instead of trap-resuming. The substrate
  half (`setup_closure_entry`/`ApplyFunCall`, interp lib.rs ~4604-4660)
  is still deferred. (Related: the `apply_fun` substrate smell in the
  cross-cutting observations.)
- **`controlling_process/2` mailbox flush + non-erlang `PROCESS_BIF_REGISTRY`
  wiring.** Owner-gate done in inet+ssl; the FLUSH (re-deliver queued
  `{tcp,..}`/`{ssl,..}` from old owner to new) needs cross-process mailbox
  access in `dreamvm-sched`. AND the interp only loads
  `dreamvm_bif_erlang::PROCESS_BIF_REGISTRY`; ssl/inet export their own that
  is never wired (`extend_process_bif_resolver` in `dreamvm` / interp).
  DECISION: wire all crates' PROCESS_BIF_REGISTRY into the aggregation (bounded);
  the mailbox-flush is part of the shared "scheduler mailbox-manipulation from a
  BIF" capability below.
- **Scheduler mailbox-manipulation capability** (unblocks several): pg
  `demonitor/2` flush, `controlling_process/2` flush. All need a way for a BIF
  to drain/rewrite another process's mailbox via the scheduler. Design it once.
  (Dist `DemonitorPName` does NOT need this -- it only removes a `monitors_in`
  entry on the named process; done in the live-path name/alias resolution
  chunk above.)
- **pg per-scope host isolation + `demonitor/2` flush.** `PgHostHandle`
  (`dreamvm-host-runtime`) has no scope parameter, so pg scopes collapse onto
  one host (OTP `pg:start_link(s1)`+`s2` are independent). DECISION: add a scope
  param to the host API. The demonitor flush is the mailbox-manipulation item.
- **Per-suspender suspend-count semantics.** DREAM models suspension as a single
  `Suspended` bit; OTP keeps a per-suspender nested count
  (`erl_process.c:9064-9210`). Consequences: one `resume_process/1` wakes a
  target suspended N times; any process can resume one it never suspended;
  async `erts_internal:suspend_process/2` returns `not_supported`. Paired change:
  data model in `dreamvm-process` + BIF wiring in `dreamvm-bif-erlang`
  (suspend_process/1 :5662, resume_process/1 :5712, erts_internal:suspend_process/2 :6625).
- **DREAM-wide stacktrace fidelity.** DREAM rebuilds stacktraces from the live
  stack (so `raise/3` does not preserve a caller-supplied trace verbatim) and
  emits `[]` location slots + a DREAM-only `[{ip,N}]` (no per-IP `{file,line}`).
  FIX: thread source-line metadata from the loader through `dreamvm-error`'s
  `StackTrace` + carry the supplied trace on `raise/3`. Broad; user-visible.
- **Top-level bare tail-call into a trapping BIF -> `UnsupportedInstruction`.**
  OTP rewrites heavy tail-BIF sites into a resumable `i_call_ext + deallocate_return`
  frame; DREAM's `Deallocate + CallExtOnly` with an empty stack has no frame to
  resume into. FIX: synthesize a top-level resume frame (interp substrate).
- **Export dual-source-of-truth** (investigate first). `function_exported/3`
  answers from the ExpT-derived registry while external dispatch scans
  `module.functions`. A mutated `.beam` (ExpT `fact/99` vs body `fact/1`) yields a
  registry export naming no dispatchable function. The loader is OTP-faithful
  (`parse_export_table` validates ranges, not arity-vs-body). REPRODUCE the
  auditor's OTP-29 result (`function_exported(factorial,fact,99) -> false`) before
  acting -- it suggests OTP WOULD register the corrupted arity. Spans ir/sched/
  bif-erlang/interp.
- **inet option strictness + `native_name_encoding`.** DECISION: (a) closed-socket
  `setopts/getopts -> {error,einval}` -- do it (low Phoenix risk). (b) `setopts`
  unknown-option strictness: the leniency masks UNIMPLEMENTED options, not
  truly-unknown ones, so the chunk is "audit which options Phoenix/Cowboy pass
  that DREAM ignores -> IMPLEMENT those -> then make truly-unknown strict (einval)",
  gated on a `just acceptance` run. (c) `+fnl`/`+fnu` filename encoding: parse in
  `dreamvm-cli`'s erl-flag parser, store as a VM-global in config/host-runtime,
  thread into `dreamvm-bif-file`'s `path` module (`native_name_encoding/0`
  currently always UTF-8 = OTP's `+fnu` Linux default, so no divergence on the
  supported config).
- **`binary_to_term` compressed-payload atom interning** (narrow residual): the
  new `etf::intern_atoms` (shipped this session) skips `COMPRESSED_EXT`, so a
  compressed non-safe payload's novel atoms still don't reach the node table.
  Needs the erly-etf decompress-then-walk helper (see ERLY-OWNED).

### Resilience / infra

- **`AtomLowerer::lower_atom` fallible (pervasive).** Returns `AtomIndex`
  (not `Result`) at ~40 sites across ir/interp/sched/cli/jit; the same
  `expect("atom table cap")` panics on atom-cap exhaustion. The top-level
  `dreamvm` facade entry points now return typed `VmError`, but deep interning
  sites still panic. DECISION: low priority (atom exhaustion is pathological,
  single-tenant); if closed end-to-end, prefer making only the loader / user-
  bytecode path fallible and leaving truly-internal interning as a framework-
  invariant panic (resilience.md).
- **Restore OTP default `logger_std_h` handler.** Currently suppressed, so
  `logger:get_handler_ids/0` omits `default`. Needs logger_olp/logger_sup
  overload-protection supervision in the scheduler/boot substrate.
- **`error_logger:get_format_depth/0` should read kernel env** (LOW -- deprecated
  since OTP 21). Hardcodes `unlimited`; OTP reads `application:get_env(kernel,
  error_logger_format_depth)` and returns `max(10, Depth)`. Needs ETS access
  from the native BIF surface.

### Test-infra + oracle discipline (ADR 0008)

- **Oracle regenerator project.** Make `gen-bif-oracle` /
  `gen-interp-oracle` / `gen-exception-oracle` FULL regenerators driving
  OTP over the entire committed input set (matching `gen-asn1-oracle`),
  tag genuinely-non-reproducible entries (e.g. distribution handshake
  nonces) with the `curated = true` + `curated_reason` carve-out
  formalized in ADR 0008's Amendments, and retro-tag the existing jiffy /
  distribution curated entries. Also folds in `xtask gen-jiffy-oracle`
  (reads a hardcoded list, not the committed TOML; clones unpinned
  upstream jiffy) and the lists/maps HO oracle drivers (inert `args=[]`
  rows; need an interp-driven harness to run an HO BIF end-to-end).
- **test-harness bindings-aware oracle assertion.** `assert_matches_oracle` calls
  `parse_term_notation` with EMPTY bindings, so oracle entries with `Pid(N)`/`Ref(N)`
  placeholders are SKIPPED. The harness already has `parse_term_with_bindings` +
  `TermBindings`; wire a bindings-aware entry point end-to-end through the
  bif-erlang/process oracle drivers (populate bindings, stop skipping).
- **Centralize `dreamvm-test-fixtures` dev-dep** in `[workspace.dependencies]`
  (spans 13 crates + root). Mechanical; partial conversion is worse than none.

### Cleanups / low

- **`float_to_list_scientific20` duplication.** `dreamvm-bif-lists::construction.rs`
  duplicates the exponent fix-up in `dreamvm-bif-erlang::stdlib::format_scientific_otp`;
  hoist one copy into `dreamvm-term` (shared dep).
- **`erlang:raise/2` is vestigial** (`bif-erlang/stdlib.rs:664`) -- OTP has no
  `raise/2`; the BEAM `raise` instruction only ever supplies error/exit/throw.
  Grep for interp callers; delete pre-1.0 if dead.
- **Remaining RSA-PSS gaps** (`dreamvm-bif-crypto`): distinct `{rsa_mgf1_md, X}`
  where X != signing digest -> `notsup` (the `rsa` crate ties MGF1 to the signing
  digest); a true RFC-8017 MAX-salt (`-2`) verifier. Documented in the crypto
  scope doc; promote when a strict consumer appears.
- **Infra:** the SessionStart worktree hook points cargo `target-dir` at the 63G
  `/tmp` tmpfs; many parallel agent worktrees fill it (ENOSPC). Point worktree
  targets at the on-disk home fs instead (`scripts/init-worktree-cargo.sh`).

### ERLY-OWNED (route to erly agent-pool)

- **Loader accepts the OTP-20 legacy `Atom` chunk that C BEAM rejects.**
  `erly-beam-format::iff.rs::select_atom_chunk` falls back to the latin-1 `Atom`
  chunk; C BEAM rejects with `BEAMFILE_READ_OBSOLETE_ATOM_TABLE`.
- **`[safe]` must decompress `COMPRESSED_EXT` before the safe atom check.**
  OTP decompresses first (`external.c:1744/1758`) then applies the safe check on
  the inflated stream. erly owns the zlib framing; needs an erly-etf decompress
  helper the dreamvm-etf prescan/intern can call (unblocks the compressed
  `binary_to_term` residual above).

# Cross-cutting design observations

- **Opcode coverage at 91.7% (132 active; 11 unsupported).** The
  coverage audit (`docs/process/opcode-coverage-audit-2026-06-06.md`)
  surfaced 11 gaps: `set_tuple_element/3` (pre-OTP-29 `.beam` only;
  zero impact on OTP 29 compiled code), `executable_line/2` and
  `debug_line/4` (coverage-instrumentation-only), native-record opcodes
  187/188/190/191 (stubbed as always-branch; no widespread OTP stdlib
  use yet), and `put_record/6` (opcode 189, Large). The Concrete items
  section above has the actionable entry for opcode 189.
- **`persistent_term:info/0` memory estimate is ~10x-100x low.**
  Fresh-eyes v3 F8: DREAM returns `count * size_of::<Term>() * 2`
  rather than walking stored terms. Observable if an operator reads
  `persistent_term:info()` and compares with OTP. Not blocking; fix
  when a v0.6 perf-instrumentation chunk touches it. Walk with a
  `Term::flat_size`-style estimator and sum.
- **The "stub returns wrong value silently" class of bug** is the
  recurring trap. Each is "accept and return plausible value" rather
  than "fail honestly." **Discipline:** when adding or auditing a
  BIF, the decision tree is (a) implement real semantics, (b) return
  honest error (`badarg`, `not_implemented`), or (c) document the
  stub and add a sweep entry -- never silently lie.
- **v0.6 backlog clusters are not dependency-sequenced.** Multi-
  scheduler substrate is a prerequisite for K3 reduction model, GC
  root-set narrowing, signal queue MPSC, per-VM isolation; term
  repr (bit-level binaries) blocks several `bs_*` opcodes;
  `apply_fun` external-fun trap path unblocks telemetry intercept
  removal. The flat-cluster shape does not make these chains
  explicit. Build a dependency DAG before the next big substrate
  chunk if sequencing becomes the bottleneck.
- **Memory entries for v0.5 / closed phases accumulate.** Memory
  at `~/.claude/projects/-home-devuser-projects-dreamvm/memory/` has
  substantial v0.5-era project entries. Periodic grooming: archive
  v0.5 phase entries; keep durable methodology entries.
- **`apply_fun` substrate complexity smell.** The trap+resume
  substrate landed across a long arc. The shape where DREAM tries to
  fit BEAM's process-yield semantics into Rust async is fundamentally
  lossy. **Worth a design review** when the next substantial
  substrate touch comes through.
- **`BifReturn` / `Result` pattern-match fragility.** The unsafe-jit
  shims missed wrapping `BifReturn::ApplyFunCall` in `Ok(...)`.
  `BifReturn` enum has 3 variants (`Term`, `Trap`, `ApplyFunCall`)
  all wrapped in `Result`, giving 4 effective shapes to match.
  Consider: is `BifReturn` the right type, or should the trap +
  apply-fun paths surface differently?
- **"Single-tenant correct" assumption masking real bugs.** Several
  `// single-tenant is fine` comments mark spots where the assumption
  may not hold under multi-VM tests. Sweep + reclassify under
  per-VM isolation (now Phase 2 landed).
- **Daemon argv-parsing pipeline has too many entry points.**
  vm.args + CLI flags + trailing `--` passthrough + `--sys-config` +
  `dream.toml` + env vars all converge on the same config. Document
  a precedence table before adding the next set of v0.6 knobs.
- **Per-surface key parity (process_info / statistics / port_info /
  system_info) re-verifies on every OTP bump** -- the checklist
  lives in `docs/process/otp-bump-procedure.md`; `bif-gap-sweep`
  catches new MFAs but not new keys on existing BIFs.
- **BIF-layer stubs left in place after interp intercept overrides.**
  `#[interp_override_ok]` acknowledges intentional dual paths. Audit
  any new interp intercept for corresponding BIF-layer stub.
- **Two distinct `Pid` types confuse caller-signature mechanics.**
  `dreamvm_term::Pid` (in-VM packed) vs `erly_symbols::Pid` (raw
  identity). Conversions are `pid.inner().clone()` one way and
  `dreamvm_term::Pid::new(erly_pid)` the other. Document the
  convention at the `wants_process` macro doc + add a compile-time
  check that the parameter type is the expected one.

# Migration documentation (v0.6 pre-ship)

User-facing documentation gaps. These do not gate the v0.6 code
work but block external evaluators and BEAM-user migration.

- **`mix test` against DREAM** explicit empirical scenario entry.
  Distinct blockers: `apply_fun` for ExUnit, `telemetry` for
  instrumented tests, `code:load_binary/3` for `meck`.
- **`tprof` end-to-end** -- gaps documented in the tprof probe;
  fold into `docs/profilers-guide.md` when closed.

---

# v0.6-CONTINGENT -- gated on perf bar

Lands only if `docs/stewardship/performance-bar.md` measurement
says it does. "We might need this someday" is not a trigger.

- **JIT Tier 2** (type-specialized dispatch) + `dreamvm-types`
  lattice consumer. **DECIDED: DEFER, substrate-first (ADR 0017).**
  The bar is MEASURED (4/5 workloads FAIL) and the root cause is the
  56-byte boxed `Term` (ADR 0013), which the substrate program
  (narrow-`Term`, multi-scheduler ADR 0014, dispatch-loop) attacks
  directly -- a layer below the JIT. Decisive evidence (ADR 0017): C
  BEAM's own JIT (BeamAsm) is a template/copy-patch JIT that buys ~2x
  over the OTP interpreter; DREAM's gap is 17x-1500x, so it is a
  representation cost, not a missing JIT, and a template JIT cannot
  close it. Tier 2 is NOT pursued until the substrate wins land and the
  bar is RE-MEASURED under the multi-scheduler daemon; it triggers only
  if a workload still misses 1.5x *and* the residual is
  dispatch-attributable (not GC/alloc/message-passing/scheduling, which
  Tier 2 does not fix). Full reasoning + trigger + Tier 2 definition in
  ADR 0017; `docs/crates/dreamvm-jit-cranelift.md` + `dreamvm-types.md`.
- **JIT y_stack model port** -- only if JIT grows cross-catch
  unwinding.
- **JIT reduction accounting (Tier 1)** -- correctness item
  (currently 0 reductions = JIT can spin infinitely). **IN, not
  CONTINGENT** despite living in JIT scope.
- **JIT `BifReturn::Trap` shim correctness** -- correctness; same.
  **IN.**
- **X-register file scale** (narrow `Term` -- **ADR 0013 decided the rep:
  low-bit tagged `u64`, NOT NaN-boxing**). Trigger: per-proc memory floor
  in perf bar. **TRIGGERED + MEASURED (2026-06-12).** `scripts/perf-spawn-rss.sh` measured the actual
  per-idle-process footprint: **DREAM 248 kB/proc vs C BEAM 2.4 kB/proc
  (~103x)** at 10k idle procs (linear; baseline-subtracted). The prior
  32 kB estimate was ~8x too low. BUT the measurement also REDIRECTS
  the work: the register file is only ~32 kB of the 248 kB. See the
  companion `dreamvm-process` per-proc-floor item below -- X-reg-scale
  ALONE leaves DREAM at ~216 kB/proc vs 2.4 kB, so the two must land
  together to move the number. Detail:
  `docs/process/perf-spawn-rss-2026-06-12.md`.
- **`dreamvm-process` per-process memory floor (NEW 2026-06-12, IN, not
  CONTINGENT).** The RSS measurement above isolated ~216 kB/idle-proc
  of footprint BEYOND the ~32 kB register file -- PCB struct sizing,
  initial heap floor, and/or scheduler-queue node allocation in
  `dreamvm-process`. C BEAM's whole idle-proc floor is 2.4 kB. This is
  the dominant component of DREAM's 103x per-proc memory gap and is an
  independent substrate item from X-reg-scale (which only addresses the
  register-file slice). Investigate `dreamvm-process`'s per-process
  allocation: PCB field sizing, `INITIAL_HEAP_SIZE`, and whether idle
  procs over-allocate. Pairs with the multi-scheduler + X-reg-scale
  substrate work. Detail:
  `docs/process/perf-spawn-rss-2026-06-12.md`.
- **CATree ETS backend.** Trigger: concurrent ETS contention
  appears under multi-scheduler.
- **Lock-free atom-table read path** (hazard-pointer). Trigger:
  atom intern throughput in profiles.
- **HAMT transition for maps > 32 entries.** Functionally correct
  today; performance diverges on large maps. Trigger:
  Phoenix.Presence with many users in perf bar.
- **`decentralized_counters` for ETS.** Trigger: counter contention.
- **TLS session resumption.** Correctness-acceptable; trigger:
  high-connection-rate deployment.
- **Acceptor pool single-mutex.** Phase 6.2 fix deadlock; scale-out
  remains. Trigger: load characterisation.
- **Per-pool GC variation.** Trigger: pool-policy diversity in
  scheduler design.
- **`unsafe-gc` arena, `unsafe-threaded-dispatch`, `unsafe-mailbox-
  linked-list`.** Per ADR 0009: feature-gated, default off, requires
  criterion evidence >=20% improvement on a realistic workload.
- **`compile_pattern/1` perf-bar measurement** -- the Aho-Corasick
  implementation is in; measure against the bar when the perf
  sweep runs.
- **Proportional reduction costs** for `crypto:hash` on large
  inputs.
- **Streaming / mmap `.beam` load path.** Trigger: load time in
  benchmarks.
- **`SelectVal` Box<[...]>** vs Vec. Trigger: criterion data.

## Perf-bar measurement status (2026-06-12 sweep)

See `docs/process/perf-bar-measurement-2026-06-12.md`. Second
criterion sweep against `main`. Outcome for the CONTINGENT gates:

- **UPDATE 2026-06-12: two C-BEAM-relative harnesses now exist**
  (`scripts/perf-throughput.sh` time oracle + `scripts/perf-spawn-rss.sh`
  memory oracle), so the time + memory gates are now adjudicable.
  Throughput verdict: 3/4 compute workloads FAIL the 1.5x bar (ring
  ~34-53x, sieve ~165x, fib 90x; factorial 0.69x PASS, bignum-specific).
- **X-register file scale -- TRIGGERED (prerequisite measurement DONE).**
  `scripts/perf-spawn-rss.sh` measured DREAM 248 kB/idle-proc vs C BEAM
  2.4 kB (~103x at 10k); the 32 kB estimate was ~8x low. The X-reg-scale
  CONTINGENT item is promoted (see the entry above), AND the measurement
  surfaced a NEW IN substrate item: ~216 kB of the 248 kB is
  `dreamvm-process` per-proc floor (PCB/heap), not register file -- the
  two must land together. The old "add a peak-RSS measurement" prereq is
  CLOSED.
- **JIT Tier 2 -- adjudicated: DEFER, substrate-first (ADR 0017).** The
  C-BEAM throughput oracle now exists (`scripts/perf-throughput.sh`) and
  says 4/5 workloads FAIL, so the Tier-1-misses-the-bar trigger condition
  is met in principle. ADR 0017 settles the go/no-go: DEFER. The gap is a
  boxed-`Term` representation cost (17x-1500x), not dispatch-template
  overhead -- and BeamAsm, C BEAM's own template JIT, buys only ~2x, so a
  JIT cannot close DREAM's gap. Land the substrate wins (narrow-`Term`,
  multi-scheduler, dispatch-loop), RE-MEASURE, and trigger Tier 2 only if
  a workload still misses 1.5x *and* the residual is dispatch-attributable.
  Tier 2 stays held, deliberately, behind the substrate program -- not
  blocked on a missing harness.
- **Blocked-on-harness (cannot trigger or clear yet):**
  CATree ETS, decentralized_counters, lock-free atom-table, HAMT
  large-map -- all need harnesses that still do not exist (an ETS criterion
  bench, multi-scheduler contention, Phoenix-under-load load rig).
- **Cleared / deferred-correctly:** `unsafe-gc` arena stays
  unevidenced (safe GC clears budget by wide margin); `unsafe-mailbox`
  stays unevidenced (back_match/1000 = 2.8us, far under the 1ms
  trigger).

**Highest-leverage next perf task (UPDATED 2026-06-12):** the
throughput oracle + RSS oracle + fib fixture/bench + the `gen_server`
workload + the in-VM erl-side timer all LANDED (the `[C-floor]` lower
bounds are retired; the 5 workloads now carry EXACT C-BEAM-relative
ratios). The harness side of the perf bar is DONE. The adjudicated
verdict (dispatch loop the dominant compute cost; per-proc memory
floor ~103x) made the substrate program the work -- now largely landed
(narrow-`Term` N0-N3 step 3, multi-scheduler R1-R6). The remaining
lever is **N3 step 4 (the tagged-word `Term` flip)**, after which the
bar is RE-MEASURED under the multi-scheduler daemon.

**Missing benches still blocking gates:** ETS criterion bench (blocks
CATree / decentralized_counters triggers); multi-scheduler contention
rig; Phoenix-under-load load rig. (fibonacci fixture+bench and spawn
peak-RSS measurement -- DONE.)

**Doc drift:** `performance-bar.md` + `perf-bar-baseline-2026-06-06.md`
say "OTP 28.3"; `mise.toml` pins **29.0.1**. Sync in next grooming.

---

# ERLY-OWNED -- route to erly

Primitives DREAM consumes via thin wrapper. When v0.6 surfaces the
gap, route to erly's backlog.

- `:erpc` / `rpc:call/4` -> `erly-rpc-tokio`.
- `.boot` `$ROOT` resolution -> `erly-boot-script`.
- `:fprof` -> `erly-fprof`, `erly-fprof-tokio`.
- `:eprof` -> `erly-eprof`, `erly-eprof-tokio`.
- `:msacc` -> `erly-msacc`, `erly-msacc-blocking`, `erly-msacc-tokio`.
- `erl_crash.dump` generation -> `erly-crashdump`.
- `release_handler` scaffolding -> `erly-release`.
- Cluster ops primitives -> `erly-cluster*`.
- `erly_symbols::Pid` atomicity -> `erly-symbols`.
- `system_info` / `process_info` cross-node primitives ->
  `erly-system-info*`, `erly-process-info*`.
- `port_info` cross-node -> `erly-port-info*`.
- `sys` module host -> `erly-sys*`.
- `net_kernel` host -> `erly-net-kernel*`.
- `global` / `global_group` host -> `erly-global*`.
- `persistent_term` primitives -> `erly-persistent-term*`.
- Pure-Rust OTP-service convergence (`NodeSubstrate` seam) ->
  `erly-node-substrate`, `erly-node-substrate-conformance`,
  `erly-supervisor*`, `erly-genserver*`, `erly-app-runtime*`.

Verify erly-prep before consuming new erly surface (check erly's
`docs/process/plan.md` *Last completed* or erly `main`).

---

# v0.6-OUT -- explicitly out of scope

Named here so a cold pickup sees what we declined. Not deferred;
permanently out of v0.6.

- **Multi-tenant primitives.** Per-tenant atom partitioning, ETS
  quotas, reduction budgets, sandbox policies, audit log.
- **WASM, embedded microcontroller, unikernel.**
- **DREAM-specific OpenTelemetry stack.** Telemetry handlers fire
  correctly per BEAM contract; new DREAM-shaped surfaces are out.
- **C NIF ABI compatibility.** Curated Rust reimplementation
  remains the strategy; per-NIF surface ships as needed.
- **Reimplementing every OTP module from scratch.** DREAM consumes
  the OTP `.beam` files where possible; native fast paths only
  where measured.
- **`gen_sctp:*`** unless a consumer appears.
- **wxErlang GUI bindings.** Headless only.
- **`mFn:M:F/A`** for proprietary VM extension hooks.

Reclassified from OUT to CONTINGENT (the "no consumer" deferral
didn't hold up to scrutiny):

- **`:mnesia`** -- CONTINGENT (trigger: any application using
  mnesia for state).
- **`:ssh` + `:ssh_sftp`** -- CONTINGENT (trigger: any operator
  who wants SSH-based introspection or any application using SSH).
- **Atom GC** -- CONTINGENT (trigger: production node with long-
  running adversarial input). Default `+t 1048576` limit is real
  and breachable.
- **Adversarial bytecode hardening (single-tenant resilience).**
  CONTINGENT (trigger: any production deployment loading bytecode
  from non-trusted sources). Multi-tenant isolation is out; basic
  resilience against a misbehaving `.beam` is not. Per
  `resilience.md`: "DREAM is user-facing infrastructure; a crashing
  VM is worse than a typed error."

---

# Research threads (dispatch as backlog thins)

When `plan.md` *Now* + *Up next* + the regular backlog above are
exhausted, dispatch a research thread BEFORE declaring done.
Each is a named lead that surfaces net-new backlog entries.

## 1. Stdlib coverage sweep
Enumerate every module + exported function in OTP 29.0.1 stdlib
(`erts/preloaded/`, `lib/stdlib/`, `lib/kernel/`). Cross-check
against DREAM's coverage. Surface unmet entries.
Trigger: anytime; cumulative.
First sweep landed 2026-06-12: findings in `## Stdlib BIFs / Stdlib
coverage gaps (2026-06-12)` above. Modules not yet swept at per-BIF
resolution: `file`, `filename`, `unicode` (sub-fn level), `re`,
`zlib`, `sasl`, `observer`, `runtime_tools`, `inet_db`, `net_kernel`,
`mnesia`, `dets`, `logger`.

## 2. Tooling persona empirical loop
Install DREAM via mise. Run a BEAM developer's first-day flow:
`mix new myapp`, `mix deps.get`, `iex -S mix`, `mix test`,
`mix release`. Surface every break.
Trigger: after compat-binary phase lands; rerun on each iteration.

## 3. Observability smoke test
Attach `observer_cli` to a running DREAM node. Surface every
introspection BIF that errors or returns wrong shape. Repeat for
`:dbg`, `:recon`, `:fprof`.
Trigger: after the observability surface lands; rerun on regressions.

## 4. Phoenix-feature empirical loop
Drive the next Phoenix feature trace: channels, sessions, ecto /
dbconnection, presence under heavy churn. Surface the next BIF cliff.
First investigation round landed (`docs/process/phoenix-feature-investigation.md`).
Trigger: after each previous round lands.

## 5. OTP-version-bump dry run
Run all DREAM tests against the next OTP minor; surface every
divergence.
Trigger: when the OTP bump becomes ripe (Phoenix-dep forcing).

## 6. Perf bar measurement sweep
Run the v0.6 perf workloads (Phoenix LiveView under load, ring/fib/
sieve/gen_server/ets compute, dist throughput, cold start) against
current main. Record numbers. First v0.6 criterion baseline landed
(`docs/process/perf-bar-baseline-2026-06-06.md`); ring, sieve, and
gen_server ping-pong criterion benches added.
Trigger: after substrate cleanups land; rerun on each substrate chunk.

## 7. Cluster ops smoke
Drive `release_handler` rolling upgrade across 3 nodes; net
partition + heal; node drain; dynamic add / remove. Plan doc at
`docs/process/cluster-ops-smoke-plan.md`. Remaining piece: full
release_handler end-to-end, gated on Chain A.
Trigger: after `release_handler` scaffolding + Chain A land.

## 8. rebar3 / hex empirical loop
Erlang-native build flow: `rebar3 new`, `rebar3 compile`, `rebar3
shell`, `rebar3 eunit`, `rebar3 ct`, `rebar3 release`. Static BIF
cliff map landed (`docs/process/rebar3-empirical-investigation.md`).
Hard blocker on all commands: `file:consult/1` for `rebar.config`
(needs Chain A `file_server_2`). Use `REBAR_OFFLINE=1` for initial
testing post-Chain A.
Trigger: after Chain A `file_server_2` lands.

## 9. Dialyzer / typer empirical
Run dialyzer over a real Phoenix application using DREAM as the
runtime. Static dependency analysis landed at
`docs/process/dialyzer-empirical-investigation.md`.
Trigger: after dialyzer scoping pass lands.

## 10. Common Test empirical
Run a real OTP application's `common_test` suite via `ct_run`
against DREAM. Empirical investigation landed
(`docs/process/ct-run-empirical-investigation.md`); the remaining
blocker is Chain A `file_server_2` for the full ct_log path.
Trigger: after Chain A `file_server_2` lands.

## 11. Stress / soak
Run a representative Phoenix app for N hours under sustained mixed
load. Watch for memory leaks, FD leaks, process-table growth,
atom-table growth, signal-queue growth. Three gate durations (S1 1h,
S2 8h, S3 24h) and measurement metrics defined in
`docs/process/stress-soak-plan.md`.
Trigger: as v0.6 approaches readiness (S1 before each readiness-walk).

## 12. Migration documentation smoke
Walk the BEAM-user-to-DREAM migration path with the
`docs/dream-toml-schema.md`, `docs/mix-release-guide.md`,
`docs/operator-observability.md`. Surface every doc gap.
Trigger: pre-1.0 sweep.

---

# Methodology / cross-session observations

Design lessons that should bias future decisions. Reference material,
not work items. (Dispatch / worktree / integration lessons live in
`orchestration.md`, not here.)

- **Bias substrate-decision-time toward smoke-test discipline.**
  `docs/process/smoke-test-discipline.md` is underused. "If I move
  trap state onto Process, what does a Phoenix-dev persona see
  differently?" pulls UX concerns earlier than the empirical loop.
- **Multi-scheduler-readiness audit on each substrate change.**
  Every substrate refactor asks: "would this be different if I knew
  multi-scheduler was coming v0.6?" Bias the simpler refactor that
  way.
- **Minimal-daemon test rigs.** A minimal-daemon harness that
  exercises the run-loop + a single trapping BIF + dist accept
  without booting LiveView catches substrate bugs in minutes.
- **Re-examine the BIF intercept-vs-auto-load boundary.** Each
  intercept (ssl, gen_tcp, logger, io) is a future divergence risk.
  Intercept fewer things; lean on auto-load + trap substrate.
- **Intercept-shadows-real-code is recurring design debt.** Each
  new intercept declares its trigger-to-remove in the comment; each
  removal measures the boot stays green after.
- **Intercepts can mask MISSING FIXTURES.** Before deferring an
  intercept removal as "blocked on substrate," try removing against
  a test VM with the OTP modules the intercept would call preloaded.
- **"No internal consumer yet" is not a valid deferral reason for
  BEAM-compat behaviour.** The audience is `.beam` files compiled
  by real Erlang / Elixir / Gleam, not DREAM's own roadmap.
- **Sync `Handle::block_on` in a BIF body is a substrate smell.**
  Freezes every other BEAM process. For sync syscalls, use
  `std::net`; for genuine async, use `trap_io`.
- **Wholesale rewrites must port forward existing fixes.** Any
  non-trivial rewrite that touches the same surface as a recent
  load-bearing fix should grep for the fix's symbols before
  submitting; the fix's commit should land a unit test that pins it.
- **Bad-BIF-in-supervised-process cascade is a real diagnostic
  trap.** A symptom of "WS silent for 60s" can root-cause as a
  match-spec gap raising badarg 4 layers up in the supervision tree.
- **Test-fixture identity must be cluster-unique, not VM-unique.**
  Anything that crosses node boundaries must include `node()` or
  `System.system_time/1`; `System.unique_integer([:positive])` is
  per-VM.
- **LV `handle_info` for `Phoenix.Socket.Broadcast` suppresses the
  channel auto-forward to WS.** Cross-node LV test assertions should
  target rendered diff content, not the underlying
  `Phoenix.Socket.Broadcast` shape.
- **Match-spec gaps surface as restart-loop crashes, not loud BIF
  failures.** Crashes inside gen_server hot paths get rate-limited
  by logger; symptoms look like flakes.
- **Backlog observations that name a divergence must be verified
  against OTP before action.** Several "X diverges from OTP"
  entries during prior sweeps turned out misdiagnosed; always
  cite the OTP source line before opening a fix chunk.

---

# Standing background threads

Ongoing context; each awaits a forcing function.

- **Phase 3-5 empirical loop.** The probes at
  `crates/dreamvm/tests/phase{3,4,5}_*_boot.rs` are on the regular
  gate (un-ignored by Chain A infrastructure). They serve as
  regression guards for the OTP boot path.
- **Erly drift watch.** `../erly` changes under us; build breaks on
  upstream API drift are expected -- accommodate minimally on the
  dreamvm side, do not fix erly, route genuine erly concerns to
  the erly workspace.
- **North star (post-v0.6).** Pure-Rust single-binary DREAM =
  erly's OTP-service hosts (on `NodeSubstrate` seam) + DREAM's VM
  substrate. See ADR 0011, `docs/stewardship/erly-boundary.md`,
  `docs/crates/dreamvm-node-substrate.md`.
