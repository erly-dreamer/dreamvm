# DREAM plan

The rolling-resolution plan. Forward-looking. Detail decreases with
distance from *Now*.

See `loop.md` for how to update this file. Per ADR 0005, per-crate
detail lives in `docs/crates/<name>.md`; this doc names work units
and points at the canonical detail rather than duplicating it.

## Update protocol

- *Now* holds the in-progress chunk plus its DoD. One chunk at a
  time per loop.md's single-stream rule.
- *Last completed* is capped at one item and overwritten on each
  chunk completion. Git log is the canonical history.
- A chunk is the DoD-reaching unit (the cohesive buildout commit
  per loop.md), not the commit count.
- *Recent discoveries* gets distilled and emptied at each loop
  step.
- *Eventually* points at the roadmap; do not duplicate the
  roadmap here.

## Now

**v0.3 D2: GC trigger wireup**. Wire the `Scheduler` to call
`Heap::gc_minor` / `gc_major` between slots; install the
`ResourceDropHook` from `dreamvm-resources` into `ProcessHeap`;
add a GC-stress differential oracle. Cross-crate
(sched + gc + resources). DoD: a GC-stress fixture (a workload
that allocates aggressively in a loop) runs end-to-end on the
release binary with observable minor + major GC activity and
matches the C BEAM oracle on the final term values. See
`~/projects/dreamvm-docs/gc-strategy/` for trigger-placement
patterns.

## Last completed

**D1: ring.beam end-to-end -- fix CallExt + Send IP advancement**
(2026-05-26). Three opcode-dispatch sites in `dreamvm-interp`
(both `CallExt` BIF arms + `Send`) were popping the call stack
after a synchronous BIF dispatch / send; for entry processes with
an empty `call_stack` this terminated execution on the first
`CallExt erlang:spawn/3` and returned the worker's Pid as the
process exit value. Fix replaces the pop with `process.ip += 1`
at each site; `CallExtOnly` (tail) intentionally keeps its pop
(matches OTP's `i_call_ext Bif | deallocate D | return` lowering).
Three integration tests pin the corrected behaviour; ring(3, 300)
now returns 100. v0.1 factorial regression continues to ship
(GcBif* path never touched the buggy arms).

**W0: v0.3 workspace coordination** (2026-05-26; ran in parallel
with D1). Registered the 10 v0.3 new crates (`dreamvm-bif-lists`,
`-bif-maps`, `-persistent-term`, `-ets`, `-code-server`, `-port`,
`-bif-crypto`, `-bif-jiffy`, `-distribution`, `-node`) as stub
crates (Cargo.toml + empty `src/lib.rs` + skeleton scope doc per
ADR 0005). Added workspace-deps for `ring`, `num-bigint`,
`serde_json`, and the erly Wave 2 path deps
(`erly-erldist-tokio`, `-epmd-tokio`, `-rpc-tokio`, `-node-tokio`).
Updated `xtask::layer_map` with the new entries (layer 6 BIFs,
layer 7 subsystems, layer 8 distribution / node alongside CLI).
Mirrors v0.2's `df6da89` pattern; unblocks A/B-chunk fan-out.

## Up next

The v0.3 milestone ships in four tiers: pre-foundation D-chunks
(carry-forward fixes that solidify the v0.2 substrate; D1 done,
D2 now), foundation E/F chunks (substrate extensions for the v0.3
BIF surface), A/B/C chunks (new crates -- unblocked by W0's stubs),
and Z chunks (cross-cutting + release). The W0 coordination chunk
inserted between v0.2 tag and the A-chunks so concurrent
implementation agents can each touch only their own crate.

**Pre-foundation (carry-forward from v0.2):**
- **D1** (done): ring.beam debug -- see *Last completed*.
- **D2** (this *Now*): GC trigger wireup -- see above.

**Foundation extensions:**
- **E1**: `#[bif(wants_process = true)]` macro extension in
  `dreamvm-bif-macro` -- generates wrappers that pass
  `&mut Process<P>` to the inner fn alongside normal args.
  Unblocks F1.
- **E2**: signal queue separation in `dreamvm-mailbox` +
  `dreamvm-process` -- distinct signal queue (Exit / Down /
  Monitor / Link variants) checked preemptively at dispatch
  boundaries, separate from FIFO message mailbox. Unblocks
  gen_server / supervisor correctness. See
  `~/projects/dreamvm-docs/mailbox-shape/wakeup-interface.md` Q4.
- **F1**: process BIF expansion in `dreamvm-bif-erlang` --
  `process_flag/2`, `monitor/2-3` (incl. `{alias, demonitor}`),
  `demonitor/1-2`, `exit/2`, `link/1`, `unlink/1`,
  `spawn_link/3`, `send/3` with `[noconnect]`, `cancel_timer/2`
  with options, `process_info/2` (selected keys),
  `function_exported/3`. Migrate the 3 v0.2 hand-written process
  BIFs (`spawn/3`, `send/2`, `self/0`) onto
  `#[bif(wants_process = true)]`. Closes the v0.2 partial-ADR-0003
  exception.

**New crates (foundation BIFs; parallelizable after E1):**
- **A1**: `dreamvm-bif-lists` -- ~80 `lists:*` BIFs on
  `#[bif]`. Scope per `~/projects/dreamvm-docs/bif-integration/`
  + the OTP-stdlib BIF survey in `phoenix-readiness-survey/`.
- **A2**: `dreamvm-bif-maps` -- ~30 `maps:*` BIFs on `#[bif]`.
- **A3**: `dreamvm-persistent-term` -- global key-value with
  heap-scan-on-write; BIFs `persistent_term:get/1-2`,
  `put/2`, `erase/1`. Surfaced as load-bearing by the BIF survey
  (`code_server` depends on it at runtime).

**Mid-stack subsystems + NIF demos (parallelizable after A-chunks):**
- **B1**: `dreamvm-ets` -- four logical table types (set, bag,
  duplicate_bag, ordered_set) over Hash + AVL backends with
  table-level rwlock; match-spec compiler + interpreter;
  heir / give_away protocol; owner-exit signaling via
  `dreamvm-process`. CATree backend deferred to v0.4. See
  `~/projects/dreamvm-docs/ets-internals/`.
- **B2**: `dreamvm-code-server` -- two-version module model
  (curr + old); soft / hard purge with process-stack scanning;
  on_load hook; boot-script interpreter (`.boot` / `.app` /
  `sys.config` / `vm.args`); `erts_code_purger` equivalent as
  sub-module. Depends on `dreamvm-persistent-term`. See
  `~/projects/dreamvm-docs/code-server/` +
  `application-controller-bootstrap/`.
- **B3**: `dreamvm-port` -- Erlang Port driver mechanism;
  OS-process + pipe wrapper with tokio async I/O. No linked-in
  drivers (deprecated upstream).
- **B4**: `dreamvm-bif-crypto` -- binary I/O + bignum + Resource
  handle. `crypto:hash/2` (one-shot); `crypto:hash_init/1` /
  `hash_update/2` / `hash_final/1` (streaming via
  `Resource<HashState>` from `dreamvm-resources`). Depends on
  `ring` + `num-bigint`. Demonstrates the Resource integration
  shape from `~/projects/dreamvm-docs/c-nif-compat/`.
- **B5**: `dreamvm-bif-jiffy` -- nested term conversion via
  `serde_json`; `jiffy:encode/1`, `jiffy:decode/1`. Demonstrates
  nested term construction.

**Distribution (depends on erly Wave 2; already present):**
- **C1**: `dreamvm-distribution` -- initiator-only client mode.
  Consumes `erly-erldist-tokio` (codec + handshake + atom cache),
  `erly-epmd-tokio` (registration lookup), `erly-rpc-tokio`
  (RPC client). Bridges incoming dist control messages to
  in-VM process model. Visible-node mode deferred to v0.5. See
  `~/projects/dreamvm-docs/distribution/`.
- **C2**: `dreamvm-node` -- per-node coordinator. Wraps
  `erly-node-tokio`; owns per-peer dist connection pool; routes
  incoming dist signals to `dreamvm-mailbox` (incl. EXIT / DOWN
  signals which take the signal-queue path from E2).
  Distinct from `erly-node-tokio` (peer-connection layer) and
  `dreamvm-distribution` (cluster client). Multi-peer pooling
  deferred to v0.5.

**OTP behaviour acceptance:**
- **G1**: gen_server / supervisor / gen_statem / application
  acceptance via the standard OTP modules running on the v0.3
  substrate. Adds `.beam` fixtures + differential oracle entries
  for each. Discovers and expands `dreamvm-interp` opcode coverage
  as needed. The v0.3 success criteria from
  `docs/design/02-roadmap.md` ("gen_server starts / handles
  calls / terminates", "supervisor restarts crashing child",
  "application boots supervisor tree") are met here.

**Cross-cutting + release (Z-chunks):**
- **Z1**: differential oracle coverage pass per ADR 0008 --
  consolidated oracles for the v0.3 BEAM-observable crates
  (`dreamvm-bif-lists`, `-bif-maps`, `-persistent-term`, `-ets`,
  `-code-server`, `-distribution`, `-node`, `-bif-crypto`,
  `-bif-jiffy`) + F1's process BIF expansion. Per-crate oracle
  work in A/B/C chunks defers to here; ahead-of-shared-
  infrastructure per-crate oracles are throwaway (v0.1/v0.2
  pattern).
- **Z2**: smoke-test discipline pass -- 2 personas:
  day-1 v0.4 implementor (JIT + ssl + pg) and Phoenix-readiness
  evaluator (gen_server through to a minimal Phoenix app boot
  attempt on DREAM). Verdicts route per
  `docs/process/smoke-test-discipline.md`.
- **Z3**: release-readiness walks per ADR 0005 -- per-crate
  7-item checklist for all v0.3-shipping + v0.3-grown crates;
  flip `Status: ready`; update the at-a-glance table in
  `docs/design/02-roadmap.md`.
- **Z4**: tag `v0.3.0` -- workspace version bump, CHANGELOG
  entry, README refresh, reflection + memory capture, tag.

## Soon

After v0.3 ships, v0.4 begins: Cranelift JIT (Tier 1),
`dreamvm-rust-process`, `dreamvm-types`, `dreamvm-bif-ssl`,
`dreamvm-bif-asn1`, `dreamvm-bif-public-key`, pg integration,
ETS production-robustness, hot-reload polish. Depends on
erly-concurrency Wave 4 (capability `-tokio` clients) + Wave 5/7
(host-tier 1 blocking + tokio crates).

## Eventually

See `docs/design/02-roadmap.md` for the v0.4-v0.5 milestone arc.
v0.5 ships the Phoenix LiveView clustered acceptance test (the
headline goal). 1.0 sweep triggers post-v0.5 per ADR 0007.

## Recent discoveries

(empty -- v0.2 reflection items routed to scope-doc Open
Questions / v0.3 chunks at C7 tag time)

## Open questions

- **G1 opcode discovery shape**: running standard OTP gen_server
  / supervisor / gen_statem / application modules will surface
  opcodes `dreamvm-interp` doesn't yet handle. Decide at G1:
  expand interp inline as opcodes appear, or batch the
  expansion as a separate sub-chunk if the surface is large.
  Bias toward inline expansion to keep the acceptance chunk
  cohesive.

- **C2 multi-peer pooling scope at v0.3 vs v0.5**: roadmap
  defers multi-peer pooling to v0.5 (the Phoenix-LiveView
  cluster acceptance). v0.3 ships single-peer connection per
  acceptance criterion ("DREAM connects to a C BEAM node, sends
  a message, receives a reply"). Confirm during C2 buildout
  that single-peer is the correct scope; the test of "connects
  to a node" is satisfied without pooling.
