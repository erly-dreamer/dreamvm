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
ripe.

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

# v0.6-IN -- BEAM-compat parity (must fix)

Cross-cutting clusters. Per-crate detail in scope docs.

## Substrate / scheduler readiness

- **Multi-scheduler / threaded pool execution.** ThroughputPolicy
  + threaded scheduler pool. BEAM has had this since R12 (2007).
  Single-scheduler will lose any perf comparison on multi-core
  hardware. Headline v0.6 substrate item. See
  `docs/crates/dreamvm-sched.md`.
- **Mid-run preemption.** Today a CPU-bound process holds a
  scheduler slot to completion. BEAM yields at function boundaries
  via `fcalls` accounting; DREAM's JIT Tier 1 does not generate
  yield-safe suspension points. Without preemption, fairness
  divergence is observable.
- **`fcalls` carry-forward.** DREAM resets `fcalls` every slot
  instead of carrying forward to the watermark BEAM uses. K3
  cluster.
- **`Deallocate` / `call_*_last` zero-cost** vs BEAM's 1-reduction
  charge. K3 cluster; affects every function call with a stack
  frame.
- **Idle scheduler work-stealing.** Currently `thread::sleep`; v0.6
  needs parkable worker pool with work-stealing across schedulers.
- **Split `Scheduler` from VM environment.** God-object holds run
  loop + application controller + code server + module table + ets
  registry + atom table + BIF tables. Decompose into `Scheduler`
  (run loop) + `Environment` (code/atoms/modules/ets) +
  `ControllerSet` (OTP services). See `dreamvm-sched.md`.
- **Per-VM isolation of global state.** `persistent_term::STORE`
  and `socket_delivery::REGISTRY` are process-wide statics;
  `async_bif::CURRENT_PID` is `thread_local`. Multi-VM tests share
  these. Per-VM handles needed.
- **`PortTable` Send+Sync** for multi-scheduler safety.
- **Signal queue MPSC** instead of single-threaded `VecDeque` for
  multi-scheduler delivery.
- **`DistInboxRouter` pid-affinity sharding** instead of single
  shard (`shards[0]`).
- **`erlang:system_info(schedulers/smp_support/scheduler_id)`
  dynamic** -- currently hardcoded `1` / `false` / `1`.

## GC + reduction model (K3 cluster)

- **GC reduction-cost charging.** OTP charges reductions for GC
  work; DREAM does not. Scheduler-fairness divergence.
- **Allocation-pressure GC trigger** + `need` parameter for
  `allocate_heap`. Currently GC fires every slot regardless.
- **Live-tagged x_reg root subset.** GC root set includes all 1024
  x_regs; OTP narrows to `live` operand. Over-conserves binaries
  in dead registers.
- **Per-pool GC variation** (multi-scheduler concern).
- **Old-gen initial capacity.** Currently `2 * INITIAL_HEAP_SIZE`
  (466 slots); BEAM starts at 0. Subtle but observable.
- **GC reduction-count differential oracle.** Required guard for
  the K3 items above.

## Term representation

- **Map representation: HAMT for >32 entries** with OTP-faithful
  sorted-key comparison. `compare_maps` is currently provisional
  and not OTP-faithful; Phoenix exercises maps heavily.
- **Bit-level binary / sub-binary representation.** Non-byte-
  aligned bitstrings surface as `UnsupportedInstruction`. Affects
  `bs_match`, `bs_get_binary2`, `bs_create_bin`, `bs_get_tail`,
  `bs_get_utf{8,16,32}`, `bs_skip_utf{16,32}`, `bs_get_float2`.
  See `dreamvm-term.md` + `dreamvm-interp.md`.
- **`Repr::Map` sorted-key invariant** -- currently convention-not-
  type. Convert to a type constructor so the invariant cannot be
  silently violated.
- **`Term::atom(Atom)` index-0 collision** audit. v0.5 deferred
  the check; load-bearing for correctness, not just multi-tenant.
- **Refc-binary repr.** Binary cloning on send is a measured
  Phoenix HTML broadcast cost. Refc-binary semantics needed.

## Distribution

- **`rpc:call/4`** end-to-end. Requires `erly-rpc-tokio`
  integration + `user` process for I/O. ERLY-OWNED on the
  protocol side; DREAM wires it up. (`dreamvm-distribution.md` C3)
- **Distribution fragmentation** (`DOP_*_FRAG`, `DFLAG_FRAGMENTS`).
  Large Presence states currently dropped silently. Correctness
  gap.
- **Distribution exit-reason validation.** Malformed peer term
  silently delivered today; needs validation before raise.
- **Distribution group leader + I/O routing.** `user` process +
  remote group leader. Needed for `rpc:call` to capture output and
  for distributed `io:format`.
- **`DOP_GROUP_LEADER` propagation.** Silently dropped today.
- **`DOP_SPAWN_REQUEST` / `DOP_SPAWN_REPLY`.** Remote `spawn/4`
  and `erpc` spawn don't work.
- **`DOP_ALIAS_SEND`.** `monitor/3` alias cross-node doesn't work.
- **OTP-28 `DOP_ALTACT_SIG_SEND`** unified signal (`DFLAG_ALTACT_
  SIG`). Not implemented.
- **Cross-node `monitor({name, node}, process)`** registered-name
  target.
- **Auto-reconnect after `net_tick_timeout`.** Lost dist
  connections currently permanent until process restart.
- **Simultaneous-connect arbitration.** DREAM silently supersedes
  the old connection where OTP uses node-name arbitration.
- **Node-down EXIT/DOWN fan-out** to local linked / monitoring
  processes.
- **`strip_creation` real stale-pid detection.** Currently zeros
  creation; needed for correctness (not multi-tenant).

## Process model + signals

- **`Signal::Down` producer through signal queue.** Currently
  bypasses the queue; ordering relative to other signals on the
  same observer is wrong.
- **Signal priority ordering beyond FIFO.** OTP has `kill` priority
  over other signals; DREAM is FIFO.
- **Signal drain at non-LoopRec boundaries.** CPU-bound process
  ignores `exit/2` until next `receive`. BEAM divergence.
- **`unlink/1` async semantics with `Signal::Unlink` /
  `UnlinkAck`.** DREAM is sync; observable difference under
  exit races.
- **Exit-propagation iteration order stability.** Currently
  `HashSet` (hash-randomised); OTP uses AA-tree (deterministic).
- **Cross-node monitor `{alias, demonitor}` semantics.**
- **`monitor/3` alias delivery** (route message to alias owner).
- **`erlang:alias/1` + `unalias/1`** standalone BIFs (not
  registered today).
- **Priority-flag honored in scheduler order.**
  `process_flag(priority, P)` stored but ignored in run-queue
  selection.
- **`process_flag` real semantics**: `error_handler`,
  `async_dist`, `fullsweep_after`, `min_bin_vheap_size`,
  `max_heap_size`, `message_queue_data` -- accepted today, no
  effect. This is the "read-back works, behavior doesn't"
  pattern across multiple flags. Each is a real BEAM-observable
  contract: `error_handler` is on Elixir's hot path (see
  `process_info(self(), error_handler)` discovery in v0.5);
  `max_heap_size` is required to bound runaway processes
  (production OOM prevention); `message_queue_data` affects
  whether mailbox storage is on-heap or off-heap (affects GC
  pressure on large mailboxes). Tackle as a coherent batch
  rather than per-flag chunks.
- **Multi-ref-per-observer monitor tracking.**
- **Unbounded signal queue / unbounded mailbox.** Production OOM
  risk. `max_heap_size` is BEAM-standard.
- **`process_info(Pid, X)` for X in {current_function,
  current_location, current_stacktrace, dictionary, heap_size,
  stack_size, reductions, status, memory, total_heap_size,
  garbage_collection, initial_call, monitored_by}**. Currently
  stubs / zeros. Required for OTP introspection tooling and crash
  reports.
- **`erlang:suspend_process/1`** + `Suspended` process state.
  Missing; OTP debugger relies on it.

## BIF surface gap-fill (erlang module)

- `erlang:garbage_collect/{0,1}` no-op -> real GC trigger.
- `erlang:function_exported/3` for user modules (returns `false`
  today regardless of load state).
- `erlang:load_nif/2` honest result (real load or honest error).
- `erlang:nif_error/2` carry `Args` for stacktrace.
- `erlang:error/3` EEP-54 `error_info` map (OTP 24+).
- `erlang:get_stacktrace/0` real stacktrace (currently `[]`).
- `erlang:statistics/1` (missing from BIF table).
- `erlang:universaltime_to_localtime/1` real timezone (currently
  UTC).
- `erlang:set_cookie/{1,2}` + `get_cookie/{0,1}` BIFs.
- `erlang:node/0`, `erlang:nodes/{0,1}` BIFs.
- `erlang:backtrace_depth` flag.
- `erlang:get/1` + `put/2` BifFn dispatch safety (current stubs
  return wrong values silently if dispatched outside Bif1 override).
- `term_to_binary(self())` registered node name (not
  `nonode@nohost`).
- `term_to_binary/2 [compressed]` real zlib compression.
- `binary_to_term/2 [safe]` enforce restriction.
- ETF Port serialization (V4_PORT_EXT tag 120) encoding +
  decoding.
- `phash2` for Funs / Resources / Refs (currently placeholder).
- `erlang:trace/3` decomposed: (a) trace-flag field on `Process`
  PCB, (b) `trace/3` body (`all` / `new` / `existing` selectors),
  (c) `trace_pattern/3` body with per-MFA match-spec in code
  table, (d) `trace_info/2` read-back, (e) `trace_delivered/1`
  barrier, (f) event emission at dispatch points (call, return,
  send, receive, spawn, exit, gc), (g) IP-tracer port wiring.
- `erlang:trace_pattern/3 [call_count]` per-MFA counter
  (`:cprof` substrate).
- `erlang:trace_pattern/3 [call_time]` per-MFA call-time
  accumulator (`:eprof` substrate; ERTS-internal state).
- `erlang:system_profile/2`, `system_monitor/{1,2}`.
- `erlang:memory/{0,1}` BEAM memory categories (`total`,
  `processes`, `processes_used`, `system`, `atom`, `atom_used`,
  `binary`, `code`, `ets`).
- `erlang:ports/0` (return list of all open ports).
- `erlang:port_info/{1,2}` full keys (`connected`, `name`,
  `command`, `links`, `id`, `input`, `output`, `os_pid`,
  `registered_name`, `monitored_by`).
- `erlang:halt/{0,1,2}` BIF (currently absent; OTP code
  calling `halt/1` hits `undef`).
- `erlang:process_info/1` (arity 1, all-keys form; currently
  not registered).
- `process_info/2` keys: `initial_call` (persist `SpawnIntent::
  Mfa` on `Process`), `monitored_by` (expose `monitors_in`
  set), `total_heap_size` + `garbage_collection` map (GC
  substrate dependency), `backtrace` / `last_calls` (stacktrace
  materialisation).
- `erlang:system_info` missing keys: `atom_count`, `atom_limit`,
  `ets_count`, `ets_limit`, `port_count`, `port_limit`,
  `memory`, `allocated_areas`, `lock_counters`,
  `microstate_accounting`, `dirty_cpu_schedulers*`,
  `run_queues`, `fullsweep_after`, `min_heap_size`,
  `min_bin_vheap_size`.
- `erts_internal:atomics_*` family (`atomics_new`, `_get`,
  `_put`, `_add`, `_exchange`, `_compare_exchange`, `_info`)
  -- the BIF layer under `atomics.erl`.
- **`erts_internal:*` surface audit.** This module is "OTP
  internal" but real OTP `.beam` code calls many of its BIFs
  (`open_port/2`, `port_command/2`, `port_control/3`,
  `port_close/1`, `binary_to_integer/1,2`, `time_warp_mode/0`,
  `map_next/3` (wired), `garbage_collect/0`, `process_flag/2`
  variants, `is_process_alive/1` cross-node, the `dist_*`
  family). Currently DREAM stubs many and silently returns
  plausible defaults. Worth a sweep + classification pass: how
  many `erts_internal:*` BIFs does OTP 28.3 export, and which are
  reachable from auto-loaded modules DREAM runs. Likely surfaces
  many stubs that lie on read-back.
- `erts_debug:flat_size/1`, `erts_debug:size/1` -- term word-
  size calculators for memory analysis tools.
- `process_flag/2` `error_handler` flag stored + honored in
  dispatch fallback path (Elixir's `Kernel.ErrorHandler` reads).

## Stdlib BIFs

- `lists:sort/2`, `usort/2` fun-comparator forms.
- `lists:merge/3`, `umerge/3` (return `undef` today).
- `lists:filtermap/2`, `zipwith/3`, `zipwith3/4`.
- `maps:iterator/{1,2}`, `maps:next/1` ordered iteration.
- `maps:merge_with/3`, `intersect_with/3` fun-comparator forms.
- `maps:filter/2` iterator argument.
- `maps:update_with/{3,4}` external-fun trap path (currently
  synchronous fallback breaks preemption).
- **HO BIF differential oracle** for `lists` + `maps`
  `fold`/`map`/`filter`/`foreach` + 16 others. Currently
  documentation-only; no assertions run.
- **HO BIFs yieldable on long lists.** Today
  `lists:foreach`/`foldl` over huge lists stalls scheduler.
- `re:` PCRE2 engine (currently RE2; no lookahead /
  lookbehind / backreferences).
- `re:compile/2` options actually honored (`anchored`,
  `no_auto_capture`).
- `rand:seed_s/*` + `rand:uniform_s/*` state-passing API.
- `rand:` OTP-compat sequence (currently Xoshiro256++; OTP is
  `exsss`).
- `rand:` pdict `rand_seed` key written.
- `binary:replace/{3,4}` (missing entirely).
- `binary:compile_pattern/1` real Aho-Corasick (currently naive
  scan).
- `io:format` group-leader routing + `~p` + `~g`.
- Real `io_server` protocol replacing the `io:format` /
  `put_chars` / `setopts` / `getopts` intercepts that shadow OTP
  `io.beam`.
- `prim_tty:isatty/1` real check (currently hardcoded `true`).
- `zlib:*` native NIF surface (`open`, `close`, `deflateInit`,
  `deflate`, `inflate`, `compress`, `uncompress`, `zip`, `unzip`,
  `crc32`, `adler32`). Blocks `.ez` archive loading,
  `term_to_binary [compressed]`, HTTP gzip, `prim_zip.beam`.
- `atomics` module: `erts_internal:atomics_*` family (under the
  BIFs cluster above). The pure-Erlang `atomics.beam` wrapper
  works once the BIFs land.
- `prim_buffer` NIF surface. Blocks `file:read_line/1` and
  buffered file I/O (log-file tails, config-file parsers,
  line-by-line escripts).
- `erlang:statistics(wall_clock)` + `statistics(runtime)`
  explicit support. Blocks `eunit` test timing; eunit otherwise
  auto-loads cleanly.
- `tprof` (OTP 26+ profiler). Uses `erlang:trace_pattern/3`.
- `peer` module + `peer:start/1`. Blocks `mix test --distributed`
  + ct distributed suites + ANY test suite exercising
  distribution (spawning a child node is the standard test
  fixture). Gate: `open_port({spawn_executable, ...})`. The
  earlier deferral ("not on Phoenix critical path") understated
  this: every OTP test suite using distribution reaches for
  peer. Promote to early v0.6 chunk.
- `xmerl` auto-load verification (rebar3 hex.pm manifest
  parsing). Pure Erlang but uses binary pattern matching.
- `net_adm:ping/1` + `names/0,1` (gated on `rpc:call` from
  ERLY-OWNED cluster).
- `gb_trees`, `gb_sets`, `digraph`, `digraph_utils`, `queue`,
  `filename`, `base64`, `uri_string`, `xmerl`, `sets` (OTP 24+)
  auto-load verification sweep. Surface any `bs_match` or
  unaligned-binary cliffs.
- `meck`, `proper`, `triq` verification once `apply_fun`
  trap+resume + `code:load_binary/3` + `function_exported/3`
  land.

## Network / TLS

- `ssl:connect/{3,4}` client-side TLS.
- Mutual TLS (client certificate verification on the server side).
- `ssl:setopts/2`, `inet:setopts/2` real options applied to
  kernel socket (currently silent ignore on `nodelay`,
  `keepalive`, `recbuf`, `sndbuf`, etc.).
- `ssl:getopts/2`, `inet:getopts/2` real socket state read
  (currently hardcoded defaults).
- `ssl:getstat/{1,2}` real counters (currently zero).
- `ssl:controlling_process/2` mailbox flush + active-message
  re-delivery.
- `inet:controlling_process/2` BEAM-faithful semantics.
- `prim_inet:open/{3,4}` real implementation (currently returns
  `{error, eafnosupport}` stub).
- `gen_udp:*` (missing entirely). Real consumer list: DNS
  resolution (`inet:gethostbyname` falls back to gen_udp resolver),
  service discovery libraries, multicast cluster discovery,
  Sentry / OpenTelemetry UDP exporters, syslog forwarders. The
  "not on Phoenix critical path" deferral was too narrow; many
  production deployments rely on these indirectly.
- `resolve_port` via `getservbyname(3)` (currently static table).
- Active mode owner-check (currently silent on no-owner).
- TLS session resumption (correctness-acceptable today, perf
  CONTINGENT).

## Crypto

- `crypto:public_encrypt/4`, `crypto:private_decrypt/4`.
- `crypto:sign/4`, `crypto:verify/5` (RSA, ECDSA).
- `crypto:mod_pow/3`.
- `crypto:hash` blake2b / blake2s / md4.
- `crypto:mac` cmac / poly1305.
- `crypto:hash_init/update/final_xof` streaming XOF.
- AES-GCM, PBKDF2 surfaces.
- `crypto:supports/*` advertised = backed (currently lies about
  several algorithms).
- Proportional reduction cost (large hash inputs).
- **`:public_key` module surface** (currently mentioned only via
  crypto cluster but it's a much broader module): X.509 cert
  parsing, PKCS#7 / PKCS#8, OCSP, CRL handling, cert chain
  validation. Consumers: ANY HTTPS client doing peer-cert
  verification against a custom CA (Finch with custom CA, Mint
  peer verification, hex.pm package downloads with cert pinning),
  any code parsing JWT signatures, code signing verification. Not
  "no consumer"; every TLS client outside rustls.

## File I/O

- Write side of `prim_file`: `write_file`, `delete`, `rename`,
  `make_dir`, open-for-write modes. Erly has the primitives
  (`erly-file-host-core::fs_ops::write_file`); DREAM wires the
  BIF wrappers.
- `file_server_2` registered process.
- Streaming `file:open` / `read` / `write` / `close`.
- Async file I/O off scheduler thread (currently blocks).
- `file:native_name_encoding/0` real value (currently hardcoded
  `utf8`).
- `file:read_file_info` / `make_link` / `make_symlink` /
  `read_link` / `rename`.

## Code loading

- **`on_load` hook actual execution.** Currently `on_load`
  attribute is detected at load time, but the on_load function is
  not spawned + called per OTP semantics. Silently breaks any
  module whose `on_load` sets up state: `ets` (ETS table
  registry), `persistent_term`, `crypto` (algorithm registry
  init), `prim_tty` (terminal state), `Logger` (handler registry
  in some versions), `atomics` (counter pool). This is the
  single most-undersold correctness gap in the backlog: the
  symptom is not `undef` (which would be loud), it's "module
  loaded but its state was never initialized," which surfaces as
  cryptic downstream errors that look like real BIF bugs.
  Promote priority within Code loading cluster.
- `finish_after_on_load/2` real implementation (currently stub).
- `code:purge/1`, `code:soft_purge/1`, `code:is_loaded/1`,
  `code:load_binary/3`, `code:atomic_load/1` BIFs.
- Two-version code registry (curr/old generations) for hot reload.
- `.beam` archive (`.ez`) loading.
- `.boot` `$ROOT` / `$<Var>` placeholder resolution. ERLY-OWNED
  on the `erly-boot-script` side; DREAM consumes.
- Full `.boot` instruction set coverage (mnesia + others
  currently fail).
- Cover-compiled module support.
- Module-table cache + concurrent registry safety.
- `code:root_dir/0` BIF (widely called by rebar3, mix, dialyzer,
  `ct_run`; currently absent).
- `OTP_VERSION` file at install root for release tooling
  (`mix`, `kerl`, `mise`, `asdf` read it).
- `erlang:load_nif/2` honest result already covered above; add
  `erlang:make_fun/3`, `erlang:fun_info/2`, `erlang:fun_to_list/1`
  full coverage (Phase 8 sweep).

## ETS

- Match-spec `{is_function, E, N}` arity-2 form.
- Match-spec `is_map` / `is_map_key` / `map_size` guards.
- Match-spec `element/2` in guards, `orelse` / `andalso`.
- Match-spec arithmetic guards (`+/2`).
- `eval_expr` error model: fail-clause vs nil-substitute (current
  nil-substitute silently produces wrong query results).
- `eval_guard` returning real `Option<bool>` (currently always
  `Some`).
- `read_concurrency` / `write_concurrency` real sharding (flags
  accepted today, no structural effect).
- `ets:select_count/2`, `rename/2`, `setopts/2`, `safe_fixtable/2`,
  `take/2`, `match_spec_run/2`, `match_spec_compile/1`,
  `repair_continuation/2` (missing BIFs).
- `decentralized_counters`.

## Application / OTP

- **OTP `application_controller` proper boot.** Un-ignore
  phase3/4/5 probes; AC placeholder responds to `gen_server:call`.
  Tracking: 5 ignored integration tests.
- **`erlang:disconnect_node/1`** -- operator basics; used by
  `net_adm:disconnect_node/1` + production cluster scripts.
  Currently absent.
- **`erlang:set_node_flag/2`** + cluster-ops node flags
  (`{hidden, true}`, `{listen, false}`). Used by build tools that
  attach as hidden nodes (rebar3 ct, ExUnit distributed).
- **`global` module BIFs**: `global:register_name/{2,3}`,
  `unregister_name/1`, `re_register_name/{2,3}`, `whereis_name/1`,
  `send/2`, `sync/0`, `notify_all_name/3`. Erly has `erly-global*`
  scaffolding. Currently partial coverage; verify full surface.
- **`global_group` module BIFs**: cluster partitioning. Same
  status as `global`.
- **`release_handler` / `relup` / `appup` / rolling upgrade.**
  ERLY-OWNED scaffolding (`erly-release`).
- **Distributed applications** (failover / takeover).
- **`shutdown_func` / `shutdown_timeout`** kernel env hooks.
- **Live config reload** (`application:config_change/3`).
- **`sys.config` includes** (`{config, "other.config"}` chaining).
- **`code_change/3`** callback invocation in hot reload.
- **`sys` module surface**: `sys:get_state`, `replace_state`,
  `get_status`, `format_status`. OTP introspection tooling
  depends on this.
- **`init:stop/{0,1}` intercept** -- OTP supervision trees call
  `init:stop/1` on max_restarts; currently routes to
  `init.beam -> init_server:stop` which fails with `noproc`
  (DREAM does not run `init` as a real gen_server).
- **`init:reboot/0` intercept** -- restart-equivalent for
  hot-code-reload recovery patterns.
- **Non-zero exit code on `NodeTerminated`** -- daemon currently
  exits 0 even when reason is an application crash. Should
  propagate non-zero to systemd / Docker / heart.
- **`-shutdown_time N` flag** -- deadline for clean application
  shutdown before force-halt. Currently the daemon waits
  indefinitely on a stuck application.
- **`mix release` embedded mode** -- the `embedded` load mode
  flag conflicts with DREAM's lazy-load model; the boot script
  executor needs `embedded` support so `bin/<app> start`
  scripts work unmodified.
- **Multiple `-config` / `--sys-config` stacking** -- OTP allows
  repeated `-config path` flags; DREAM's `--sys-config` is a
  single `Option<PathBuf>`. Release scripts stack base + overlay.
- **`sys.config` `{config, "other.config"}` include chaining**
  -- documented as deferred; promote to v0.6-IN.
- **Release-directory auto-discovery** -- when running from a
  standard OTP release layout, auto-discover
  `releases/<vsn>/sys.config` + `vm.args` from the release root.
- **`RELEASE_DISTRIBUTION` env var** -- mix release sets this to
  `name` / `sname` / `none`; the `erl` shim must parse to decide
  `-name` vs `-sname` vs no-distribution.
- **`RELEASE_VSN`, `RELEASE_ROOT`, `RELEASE_TMP`, `RELEASE_PROG`,
  `RELEASE_COMMAND` env var forwarding** -- production release
  scripts export all of these; mix-release-guide currently only
  maps `RELEASE_NODE` + `RELEASE_COOKIE`.
- **`ERL_CRASH_DUMP` env var** -- read at startup to configure
  the crashdump path (currently `dream.toml [crashdump] path`
  is the only knob).
- **`ERL_EPMD_ADDRESS` / `ERL_EPMD_PORT` env var reading** --
  standard OTP env vars DREAM currently ignores.
- **`ERL_DIST_PORT` support** -- bypass EPMD entirely for
  container deployments (OTP 23+).
- **Panic hook installation** -- `std::panic::set_hook` in
  `main` to capture a crashdump snapshot on Rust-level panic
  before abort. Currently Rust panics kill the process without
  any dump.
- **SIGUSR1 handler** -- write a crashdump to
  `$ERL_CRASH_DUMP` without stopping the VM (standard OTP
  behaviour for live diagnosis).
- **SIGUSR2 / `heart` protocol** -- heart binary uses SIGUSR2
  for VM communication; DREAM ignores. Without it, `heart`-
  based production restarts do not work.

## Port

- **Port stdin `block_on` removal** -- scheduler-freezing decline
  rule violation; currently blocks entire scheduler thread.
- Port owner-exit auto-close.
- `{Port, eof}` exit-signal delivery.
- `port_info/1` `connected` key.
- `{packet, N}` framing.
- `{connect, Pid}` ownership transfer.
- `{fd, In, Out}` open_port mode.
- `open_port({spawn, Cmd})` shell-splitting.
- `open_port({spawn_executable, Path}, [{args, [Arg]}])` --
  required by `peer:start/1` and any code spawning a child
  Erlang node.

## pg (Phoenix.PubSub / Phoenix.Tracker substrate)

- `pg:monitor_scope/1` + `pg:monitor/2` caller-pid sentinel.
- pg `data_publisher` (OTP-29) vs legacy `sync` (OTP 23-28) wire
  compat decision.
- pg dist-acceptor-wire oracle (not in current Z3 set).

## Compat-binary tree (NEW)

The binaries a BEAM developer reaches for. Elixir and Gleam
compose on `erl`, so the work mostly collapses to faithful `erl`
+ an `erlc` decision + packaging.

- **`erl`** -- the load-bearing piece. Argument parsing, boot
  config (`-config`, `-args_file`, `vm.args`, `.erlang`), code
  path flags (`-pa`, `-pz`), `-eval` / `-s` / `-run`,
  distribution flags (`-name`, `-sname`, `-setcookie`), VM tuning
  flags (`+P`, `+Q`, `+S`, `+K`, `+M*`).
- **`erlc`** -- decision: shim system `erlc` (cheap, requires OTP
  installed alongside), embed the OTP compiler (heavy,
  self-contained), or document the limitation. Lean shim for
  v0.6, embed as follow-on.
- **`epmd`** -- erly has `erly-epmd-tokio` (client); decision on
  shipping our own daemon vs piggybacking on system epmd.
- **`heart`** -- heartbeat auto-restart binary.
- **`run_erl`** + **`to_erl`** -- detached console + attach.
- **`erl_call`** -- RPC CLI.
- **`iex`** / **`elixir`** / **`mix`** -- thin shims over `erl`;
  install Elixir release bundle, point its `bin/` scripts at
  DREAM `erl`, FHS layout.
- **`gleam`** -- Gleam build tool runs against any BEAM; ensure
  works.
- **`dialyzer`** + **`typer`** -- separate scoping pass; large.
- **`ct_run`** -- common_test framework runner; separate scoping.
- FHS layout decision (where DREAM installs so `which erl`
  resolves).
- asdf / mise / kerl plugin so version-managers work.
- **`~/.erlang.cookie` auto-read** -- when no cookie is
  configured via CLI/env/`dream.toml`, fall back to
  `erly-cookie::read_default()` + `ensure_default()`. Currently
  DREAM uses `""` as default, silently breaking distribution
  with any node that auto-generated its cookie.
- **`-mode` flag value live** -- store actual `interactive` /
  `embedded` / `minimal` from `vm.args` and return it from
  `init:get_argument`. Currently hardcoded to `embedded`.
- **`-eval <Expr>`, `-s M F`, `-run M F [A...]`, `-noshell`** as
  first-class `erl`-compat invocation modes.
- **`.erlang` startup file** read at node boot (after
  `-eval`/`-s`/`-run` mode lands).
- **Nested `-args_file` inside `vm.args`** -- OTP supports
  recursive args-file chaining; DREAM's parser does not.
- **VM flag wiring from `vm.args`**: `+P` (max processes),
  `+Q` (max ports), `+S` (scheduler count -- currently only
  `dream.toml` does this), `+t` (atom table size), `+Bd`/`+Bi`/
  `+Bc` (break mode), `+zdbbl` (dist buffer busy limit), `+A`
  (async pool size), `+W` (driver warning mode). Today all
  accepted-and-ignored.
- **Reject or warn on unrecognised `+` flags** -- operators
  currently get zero feedback on `vm.args` typos.
- **DREAM install directory layout** -- ERTS-equivalent paths
  so `mix release` startup scripts can resolve `$ROOTDIR`,
  `bin/erl`, `bin/erlc`, `bin/epmd` symlinks. Required for
  the `bin/<app> start` muscle-memory flow.
- **`cargo xtask install` recipe** -- produce the install
  layout + symlinks; ship as a single command.
- **`mise` plugin** (`bin/install` + `bin/list-all` shell
  scripts) so `mise install dream@0.6` works alongside
  `mise install erlang@28.3`.
- **`asdf-dream` plugin** for the asdf ecosystem (community
  plugin shape).
- **`epmd` shim binary** -- pass-through to system epmd so
  scripts that call `epmd` directly (e.g., `epmd -names`) do
  not fail.
- **`rex` gen_server auto-start** on distributed node boot
  (prerequisite for `erl_call` / `rpc:call` via the legacy
  `rex` path).
- **Gleam compose-chain smoke test** -- verify `gleam run`
  against DREAM `erl` shim surfaces no flag or BIF gaps.

## Observability / introspection (BEAM-shaped only)

- **`:dbg`** -- standard tracer; needed by OTP debugger and
  Observer. Pure Erlang, needs `erlang:trace/3` BIF support.
- **`:recon` / `:redbug`** -- community but ubiquitous; pure
  Erlang. Auto-load + the trace primitives.
- **`:fprof`** -- ERLY-OWNED (`erly-fprof` + `-tokio` exist);
  DREAM consumes.
- **`:eprof`** -- ERLY-OWNED (`erly-eprof` + `-tokio`).
- **`:lcnt`** -- no erly equivalent; pure Erlang ships with OTP;
  needs `erlang:system_info(lock_counters)` family.
- **`:msacc`** -- ERLY-OWNED (`erly-msacc` + `-blocking` +
  `-tokio`).
- **`observer_cli`** -- community curses; pure Erlang. Drives
  every introspection BIF; smoke test surfaces gaps.
- **`erlang:trace/3` + trace-spec primitives.**
- **`erlang:system_profile/2`**, **`erlang:system_monitor/{1,2}`**.
- **`erl_crash.dump`** format -- ERLY-OWNED (`erly-crashdump`).
- **SASL error reports** + legacy `error_logger` shape.
- **`logger_olp`** overload protection + async-mode.
- **Logger metadata propagation** through `proc_meta/0`
  (currently silently dropped; observable as no correlation ID in
  Phoenix logs). Wire `'$logger_metadata$'` from process
  dictionary into the BIF path.
- **`logger_std_h` + `logger_olp` substrate** -- allow OTP's
  default handler to run (currently suppressed in `ac_tab`
  seeding). Requires `logger_sup` + `logger_olp` as real
  supervised kernel processes.
- **DREAM crashdump section population** -- wire introspection
  snapshot accessors on `ProcessTable`, `dreamvm-sched`,
  `dreamvm-ets`, `dreamvm-node` for live capture at fault
  time. The CBOR dump writer exists; the inputs are stubs.
- **OTP-compatible text `erl_crash.dump`** (or explicit
  v0.6-OUT decision) -- `crashdump_viewer` + `:recon` dump
  tools expect the text format; DREAM emits CBOR only.
- **Headless `:int` / `:debugger`** -- gated on
  `erlang:suspend_process/1` + `erlang:load_binary/3`. wx GUI
  remains v0.6-OUT; headless breakpoint sessions are v0.6-IN.

## Test discipline / oracles

- HO BIF differential oracle (lists + maps; 16 others). Currently
  documentation-only.
- Atom-table differential oracle.
- Standalone `gen-exception-oracle` xtask.
- jiffy oracle (vs real jiffy NIF).
- TLS handshake differential oracle (currently excluded).
- Mailbox-ordering oracle.
- Signal-propagation oracle.
- Scheduling-fairness oracle.
- GC reduction-count oracle.
- `.provenance.toml` source-file hashes (silent stale fixtures
  today).
- `ProcessImpl<P>` generic leakage cleanup in tests.
- `InterpError::UnsupportedInstruction(String)` programmatic
  introspection (currently String, hard to enumerate).

## Reduction-cost model (cross-cuts substrate + BIFs)

- `BifOutcome::Yield` / `BifReturn::Yield` three-way return
  convention.
- Pre-charge vs post-charge base cost.
- Guard-BIF zero-cost semantics.
- `COST_MULTIPLIER_DENOMINATOR = 0` sentinel correctness (currently
  conflates two things).
- Proportional reduction costs (`size(argN)` / `depth(argN)`).
- Long HO BIFs yieldable mid-iteration.

## Misc latent

- **`Inspect.Reference` format divergence.** DREAM's `ref_to_list`
  emits literal node-name codepoints vs OTP's numeric channel.
  ASCII-only "happens to work"; non-ASCII node names hit
  ArgumentError via Elixir's `IO.iodata_to_binary`. See
  `docs/process/inspect-reference-investigation.md`.
- **Timer cross-node refs.** Currently `nonode@nohost`; cross-node
  cancellation broken.
- **Port idle-poll gap.** Idle node with port I/O never drains
  (silent delivery failure).
- **`dreamvm-cli` `AtomTable::default()` per-call** in helpers.
- **CLI panic on user-supplied input** -- UX failure.
- `dreamvm-cli` `cluster status` subcommand (control-plane RPC).

---

# Crate organization (new + split + branched)

The v0.6 scope surfaces several real workspace shape changes. Each
needs a scope doc first per ADR 0005, then the skeleton + code.

## New crates

- **`dreamvm-trace`** (layer 6/7). Owns trace flag types, trace-
  event emission helpers used at dispatch sites, IP-tracer port
  resource type, per-MFA match-spec entry storage, `call_time` +
  `call_count` accumulators. `dreamvm-bif-erlang` exposes the
  BIF surface that delegates. Substrate prerequisite for Chain B
  (`:dbg`, `:recon`, `:fprof`, `:eprof`, `:cprof`, `:redbug`,
  `observer_cli`). Land the scope doc + skeleton before
  `erlang:trace/3` work begins.
- **`dreamvm-bif-runtime-tools`** (layer 6). Wraps `erly-fprof`,
  `erly-eprof`, `erly-msacc`, `erly-cprof`, `erly-cover` exposing
  them as BIF surfaces matching the OTP `runtime_tools`
  application boundary. Isolates the erly profiling deps from
  the rest of the BIF tree.
- **`dreamvm-compat-bins`** (layer 8). Umbrella crate for the
  compat-binary tree: `erl`, `erlc`, `iex`, `elixir`, `mix`,
  `gleam`, `epmd`, `heart`, `run_erl`, `to_erl`, `erl_call`,
  `escript`. Each as a `[[bin]]` target. Shared code: vm.args
  parsing, `~/.erlang.cookie` lookup, `$ROOTDIR` resolution,
  env var forwarding. Can split into per-binary crates if any
  individual binary grows substantially.
- **`dreamvm-bif-zlib`** (layer 10). NIF surface for `zlib.beam`
  (open/close/deflate/inflate/compress/uncompress/zip/unzip/crc32/
  adler32). Mirrors `dreamvm-bif-crypto`/`-jiffy`/`-asn1`
  pattern. Unblocks `.ez` archive loading, `term_to_binary
  [compressed]`, HTTP gzip middleware.
- **`dreamvm-bif-prim-buffer`** (layer 10). NIF surface for the
  `prim_buffer` module. Unblocks `file:read_line` and buffered
  file I/O via `prim_file.erl`.

## Crate splits

- **`dreamvm-sched` god-object decomposition** (already v0.6-IN
  under Substrate / scheduler readiness; this entry names the
  shape). Split into:
  - `dreamvm-sched` -- run loop, scheduler pool, reductions,
    timers, BIF dispatch surface.
  - `dreamvm-env` (new, layer 7) -- code server, atom table,
    module table, ETS registry (everything the dispatcher reads
    but the scheduler doesn't drive).
  - `dreamvm-controllers` (new, layer 7) -- ApplicationController,
    AcDispatch, BootExecutor. Could collapse into `dreamvm-sched`
    if the boundary feels artificial; better to split first and
    merge later.
  - Land **before** multi-scheduler (Chain S) because multi-
    scheduler will lock more state than it should without the
    decomposition. Promotes this from "post-1.0 refactor" to
    "v0.6 substrate prerequisite."

## Crates to branch (mirror ADR 0012 pattern)

- **`dreamvm-types`** (84-line scope doc, v0.6-CONTINGENT). Built
  for JIT Tier 2 which only lands if the perf bar demands it.
  Same posture as `dreamvm-application` pre-ADR-0012: built for
  a path we're not currently walking. Recommendation: move to a
  `tier2-prep` branch, remove from `main`, re-pull if/when the
  perf measurement triggers Tier 2 work. Needs an ADR (mirror
  ADR 0012's shape; "Sunset `dreamvm-types` until Tier 2
  measurement").

## Crates to audit

- **`dreamvm-etf` vs `erly-etf` overlap.** DREAM ships
  `dreamvm-etf` alongside the `erly-etf` it consumes. Why both?
  Extensions may belong upstream in erly; or the DREAM-side
  extensions wrap DREAM's `Repr` types and stay here. Research
  thread: walk `dreamvm-etf` exports and decide per-symbol:
  upstream / DREAM-side / merge into `dreamvm-distribution`. Not
  blocking v0.6 but worth a clean-up pass when other distribution
  work touches it.

## Crates NOT to split (preempting future questions)

- **`dreamvm-bif-erlang` (765-line scope doc).** The inventory-
  based `#[bif]` dispatch (ADR 0003) makes implementation-crate
  location invisible to callers. Splitting `erlang:*` BIFs
  across `-process`/`-system`/`-term`/`-time` doesn't change
  behaviour; it just fragments discovery. Per `simplicity.md`
  ("single-user abstraction = costume"), this is a costume.
  Defer.
- **`dreamvm-interp` (935-line scope doc).** A crate split is
  larger than the `dispatch_loop` modularization already
  classified as OUT (simplicity work, not BEAM-compat). Defer.
- **`dreamvm-distribution` (632-line scope doc).** No accreted
  pain yet. Defer.

# Concrete v0.6-IN items with known fix locations

Surfaced by the Phase 8 audits + reframe session; small enough that
the diff location is named.

- **`~/.erlang.cookie` auto-read.** `crates/dreamvm-cli/src/
  daemon_cmd.rs:448` reads
  `config.cookie.clone().unwrap_or_default()`, falling back to
  `""` when no cookie is configured. This silently breaks dist
  with any node that auto-generated its cookie. Fix: when the
  config cookie is `None`, call `erly_cookie::ensure_default()`
  (which OTP's `erl` does) or `erly_cookie::read_default()` (read-
  only). Adds `erly-cookie` dep to `dreamvm-cli` Cargo.toml. Real
  design call: do we auto-create like OTP does, or read-only?
  Recommend `ensure_default` to match BEAM muscle memory.
- **Stale `counters` entry in compat-matrix.** `docs/beam-compat-
  matrix.md` lists `counters` as unimplemented; B4 implemented
  the full native surface (`counters:new`, `get`, `add`, `sub`,
  `put`, `info`). Sweep the matrix on each chunk so it stays
  current. Add a `cargo xtask check-compat-matrix` lint that
  cross-checks the matrix against the BIF table.
- **Commit SHA references in durable scope docs.** Per CLAUDE.md
  policy, SHAs in scope docs / ADRs / plan.md / stewardship docs
  rot on rebase. Sweep: `dreamvm-bif-erlang.md` (iter 47-52
  headers reference SHAs), `dreamvm-interp.md` (A1a/A1b/A1c
  chunk references). Replace with semantic references (chunk
  name + behaviour, not SHA).
- **`dreamvm-bif-pg` `block_on` (false positive).** The Phase 8
  audit flagged this as a substrate smell; on re-verification it
  is the K1-correct off-slot fallback (in-slot returns
  `BifReturn::Trap`; off-slot block_on for tests / HO-BIF re-
  entry). NO action needed; documented here so future audits do
  not re-raise.
- **Hardcoded `BifRef::new(<int>)` sweep.** The `#[bif]` inventory
  migration broke the JIT test that hardcoded `BifRef::new(0)` for
  `erlang:+/2`; the same pattern may exist in production code or
  other tests. Grep `BifRef::new\(` workspace-wide and reclassify
  each. Likely small but worth doing as a cohesive audit so a
  silent wrong-BIF dispatch in some other path is not waiting to
  fire.
- **`debug_assert!` masking release-build silent corruption.** The
  `gc_bif2` arity check at `dreamvm-interp::lib.rs:7606` is a
  `debug_assert!`. In release builds it compiles out and the
  mis-dispatched BIF runs with wrong arity, producing garbage
  silently. Whole class: any `debug_assert!` that is the only
  guard against a silent-corruption path should be promoted to
  hard `assert!` (acceptable runtime cost) or to a typed-system
  invariant. Audit pass: grep all `debug_assert!` in
  `dreamvm-interp`, `dreamvm-sched`, `dreamvm-bif-erlang`,
  `dreamvm-jit-cranelift`; classify each as guard-against-
  programmer-error (keep) or guard-against-silent-corruption
  (promote).

# Cross-cutting design observations

Surfaced during the v0.6 reframe; not work items per se but bias
future chunk selection.

- **The "stub returns wrong value silently" class of bug** is the
  recurring trap. Across the audits, ~12 instances surfaced:
  `~/.erlang.cookie` empty-string default, `-mode` hardcoded
  `embedded`, `prim_tty:isatty/1` hardcoded `true`, `ssl:setopts`
  silent-ignore, `inet:setopts` silent-ignore, `process_info(P,
  status)` always `running`, `process_info(P, dictionary)` always
  `[]`, `process_info(P, reductions)` always `0`,
  `process_info(P, heap_size)` always `0`, `process_flag(monitor_
  nodes)` returns `0` (not real count), `ssl:getstat` returns all
  zeros, `crypto:supports` advertises unbacked algorithms. Each
  is "accept and return plausible value" rather than "fail
  honestly." The pattern is invisible without testing because no
  exception fires. **Discipline:** when adding or auditing a BIF,
  the decision tree is (a) implement real semantics, (b) return
  honest error (`badarg`, `not_implemented`), or (c) document the
  stub and add a sweep entry -- never silently lie. Add a v0.6
  audit pass: grep every BIF body for hardcoded literal returns +
  silent-accept patterns; classify each as real / honest-error /
  documented-stub.
- **v0.6 backlog clusters are not dependency-sequenced.** Many
  v0.6-IN items are gated on other v0.6-IN items: multi-scheduler
  substrate is a prerequisite for K3 reduction model, GC root-set
  narrowing, signal queue MPSC, per-VM isolation; term repr
  (bit-level binaries) blocks several `bs_*` opcodes; `apply_fun`
  external-fun trap path unblocks telemetry intercept removal;
  trace BIF substrate unblocks `:dbg` / `:fprof` / `:eprof` /
  `:cprof` / `recon` / `redbug`. The flat-cluster shape of the
  backlog does not make these chains explicit. **Recommendation:**
  before the first serious v0.6 chunk, build a dependency DAG
  (could be a separate doc, `docs/process/v0.6-sequencing.md`,
  or annotations within `backlog.md`). The right first chunk is
  the one with the most downstream blocked items, not the one
  closest to ready.
- **Pre-1.0 worktree dirs accumulate.** From the prior session-
  context summary: 24+ locked worktrees at `.claude/worktrees/
  agent-*`. Housekeeping; should be cleaned periodically. Add a
  `cargo xtask clean-worktrees` recipe (or a `just` target) that
  prunes worktree directories whose underlying branches have
  merged.
- **Memory entries for v0.5 / closed phases accumulate.** Memory
  at `~/.claude/projects/-home-devuser-projects-dreamvm/memory/`
  has substantial v0.5-era project entries (`v0_5_phase6_3_*`,
  `v0_5_replan`, etc.) that are now archaeology under v0.6 framing.
  They are not actively wrong but they are noise. Consider a memory
  groomng pass: archive (or delete) v0.5 phase-3 / phase-4 / phase-
  6.3 entries; keep `v0_4_phase2_audit_triage` (durable methodology),
  `v0_4_post_ship_cleanup` (durable methodology), and `v0_6_reframe`
  (current state).

# Migration documentation (v0.6 pre-ship)

User-facing documentation gaps surfaced by the Phase 8 brainstorm.
These do not gate the v0.6 code work but block external evaluators
and BEAM-user migration.

- **"How to install DREAM" guide.** Nothing exists today. At
  minimum: `cargo install dreamvm-cli` developer path; the
  compat-binary tree install path once that ships; the
  `mise install dream@0.6` flow once the plugin ships.
- **"Known limitations for BEAM users" page.** Standalone single-
  page summary of what is not yet supported. The compat matrix is
  too granular; the backlog is internal. This is the page a
  developer lands on when evaluating DREAM.
- **"DREAM crashdump vs OTP crashdump" note** in the diagnostic
  runbook. CBOR vs text format; `crashdump_viewer` cannot read
  DREAM dumps; explain the divergence + the `jq` workflow.
- **"VM tuning guide" standalone doc.** Maps `vm.args` `+P` /
  `+Q` / `+S` / `+M*` / `+h*` flags to what DREAM honors. An
  operator coming from a `+P 1000000 +Q 65536` background has
  no roadmap today.
- **"Hot upgrade workaround"** section in `mix-release-guide.md`.
  Until `release_handler` / appup is implemented, document the
  rolling-restart procedure (drain connections, restart with new
  code, reconnect via `seed_nodes`) and the blue-green pattern.
- **`mix test` against DREAM** explicit empirical scenario entry
  (currently covered only by the broader Mix research thread).
  Distinct blockers: `apply_fun` for ExUnit, `telemetry` for
  instrumented tests, `code:load_binary/3` for `meck`.
- **`mix profile.fprof` / `eprof` / `cprof` / `tprof`** migration
  guide. Cross-link to backlog entries; document that these need
  the trace BIF substrate first.
- **`compat-matrix` stale entries refresh.** `counters` is in
  the matrix as unimplemented but landed at B4. Sweep the matrix
  on each chunk so it stays current.

# v0.6-CONTINGENT -- gated on perf bar

Lands only if `docs/stewardship/performance-bar.md` measurement
says it does. "We might need this someday" is not a trigger.

- **JIT Tier 2** (type-specialized dispatch) + `dreamvm-types`
  lattice consumer. Trigger: Tier 1 + LatencyPolicy +
  multi-scheduler does not meet the perf bar.
- **JIT y_stack model port** -- only if JIT grows cross-catch
  unwinding.
- **JIT reduction accounting (Tier 1)** -- correctness item
  (currently 0 reductions = JIT can spin infinitely). **IN, not
  CONTINGENT** despite living in JIT scope.
- **JIT `BifReturn::Trap` shim correctness** -- correctness;
  same. **IN.**
- **X-register file scale** (NaN-boxing / tagged pointer rep).
  Trigger: per-proc memory floor (32KB * 10k = 320MB) appears in
  perf bar.
- **CATree ETS backend.** Trigger: concurrent ETS contention
  appears under multi-scheduler.
- **Lock-free atom-table read path** (hazard-pointer). Trigger:
  atom intern throughput in profiles.
- **HAMT transition for maps > 32 entries.** Functionally
  correct today; performance diverges on large maps. Trigger:
  Phoenix.Presence with many users in perf bar.
- **`decentralized_counters` for ETS.** Trigger: counter
  contention.
- **TLS session resumption.** Correctness-acceptable; trigger:
  high-connection-rate deployment.
- **Acceptor pool single-mutex.** Phase 6.2 fix deadlock;
  scale-out remains. Trigger: load characterisation.
- **Per-pool GC variation.** Trigger: pool-policy diversity in
  scheduler design.
- **`unsafe-gc` arena, `unsafe-threaded-dispatch`, `unsafe-
  mailbox-linked-list`.** Per ADR 0009: feature-gated, default
  off, requires criterion evidence >=20% improvement on a
  realistic workload.
- **`compile_pattern/1` Aho-Corasick** (currently naive).
  Trigger: multi-pattern matching in perf bar.
- **Proportional reduction costs** for `crypto:hash` on large
  inputs.
- **Streaming / mmap `.beam` load path.** Trigger: load time in
  benchmarks.
- **`SelectVal` Box<[...]>** vs Vec. Trigger: criterion data.

---

# ERLY-OWNED -- route to erly

Primitives DREAM consumes via thin wrapper. When v0.6 surfaces
the gap, route to erly's backlog.

- `:erpc` / `rpc:call/4` -> `erly-rpc-tokio`.
- `.boot` `$ROOT` resolution -> `erly-boot-script`.
- `:fprof` -> `erly-fprof`, `erly-fprof-tokio`.
- `:eprof` -> `erly-eprof`, `erly-eprof-tokio`.
- `:msacc` -> `erly-msacc`, `erly-msacc-blocking`, `erly-msacc-
  tokio`.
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
`docs/process/plan.md` *Last completed* or erly `main`; do not
assume the prep is in place from this doc alone).

---

# v0.6-OUT -- explicitly out of scope

Named here so a cold pickup sees what we declined. Not deferred;
permanently out of v0.6.

- **Multi-tenant primitives.** Per-tenant atom partitioning,
  ETS quotas, reduction budgets, sandbox policies, audit log.
  Out entirely. Revisited from external sources if DREAM ever
  serves a multi-tenant deployment shape.
- **WASM, embedded microcontroller, unikernel.**
- **DREAM-specific OpenTelemetry stack.** Telemetry handlers
  fire correctly per BEAM contract; new DREAM-shaped surfaces
  are out.
- **C NIF ABI compatibility.** Curated Rust reimplementation
  remains the strategy; per-NIF surface ships as needed.
- **Reimplementing every OTP module from scratch.** DREAM
  consumes the OTP `.beam` files where possible; native fast
  paths only where measured.
- **`gen_sctp:*`** unless a consumer appears. SCTP is rare on
  Linux production; the real consumer is almost never present.
- **wxErlang GUI bindings.** Headless only.
- **`mFn:M:F/A`** for proprietary VM extension hooks.

Reclassified from OUT to CONTINGENT (the "no consumer" deferral
didn't hold up to scrutiny -- the consumers are real, just not
on the v0.5 acceptance path):

- **`:mnesia`** -- previously OUT. Reclassify CONTINGENT (trigger:
  any application using mnesia for state). Some OTP applications
  (`:ssh`, legacy `gen_server` patterns, distributed-Erlang
  examples) depend on it indirectly via `disk_log` -> `dets` ->
  mnesia. The deferral is fine but should not be hard OUT.
- **`:ssh` + `:ssh_sftp`** -- previously OUT. Reclassify
  CONTINGENT (trigger: any operator who wants SSH-based
  introspection or any application using SSH for ops access).
  Many production OTP deployments use `:ssh` for remote shell;
  RabbitMQ's management plugin uses it; build tools use it.
- **Atom GC** -- previously OUT under multi-tenant scope.
  Reclassify CONTINGENT (trigger: production node with
  long-running adversarial input). Any long-running BEAM node
  accumulates atoms via `binary_to_term`, dynamic compilation,
  distributed term reception. Default `+t 1048576` limit is real
  and breachable; the single-tenant-trust justification only
  holds if you reject untrusted ETF input. Real risk for v0.6
  production deployments.
- **Adversarial bytecode hardening (single-tenant resilience).**
  Previously OUT, framed as multi-tenant. Reclassify
  CONTINGENT (trigger: any production deployment loading
  bytecode from non-trusted sources -- a Phoenix dep, a hot
  upgrade, a downloaded plugin). Multi-tenant isolation is out;
  basic resilience against a misbehaving `.beam` (malformed
  opcodes, corrupted chunks, infinite-loop in load) is not.
  Per `resilience.md`: "DREAM is user-facing infrastructure; a
  crashing VM is worse than a typed error."

---

# Research threads (dispatch as backlog thins)

The anti-coast mechanism. When `plan.md` *Now* + *Up next* + the
regular backlog above are exhausted, the loop dispatches a
research thread BEFORE declaring done. Each thread is a named
lead that surfaces net-new backlog entries. Threads are refilled
by the work they uncover.

## 1. Stdlib coverage sweep
Enumerate every module + exported function in OTP 28.3 stdlib
(`erts/preloaded/`, `lib/stdlib/`, `lib/kernel/`). Cross-check
against DREAM's coverage (BIFs registered in `BifTable` + auto-
loaded `.beam` modules). Surface unmet entries.
Trigger: anytime; cumulative.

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
dbconnection, presence under heavy churn. Surface the next BIF
cliff. Previous round (`float_to_binary` family,
`binary_to_integer`) landed in v0.5.
Trigger: after each previous round lands.

## 5. OTP-version-bump dry run
Pin OTP 29 in a side branch; regenerate oracles; run all DREAM
tests against the bumped version. Surface every divergence.
Trigger: when OTP 28 -> 29 question becomes ripe (likely Phoenix-
dep forcing).

## 6. Perf bar measurement sweep
Run the v0.6 perf workloads (Phoenix LiveView under load, ring/
fib/sieve/gen_server/ets compute, dist throughput, cold start)
against current main. Record numbers. The gap to OTP defines
whether contingent items (JIT Tier 2, X-reg scale, CATree, etc.)
land.
Trigger: after substrate cleanups land; rerun on each substrate
chunk.

## 7. Cluster ops smoke
Drive `release_handler` rolling upgrade across 3 nodes; net
partition + heal; node drain; dynamic add / remove. Surface every
gap in BEAM-shaped cluster primitives.
Trigger: after `release_handler` scaffolding lands.

## 8. rebar3 / hex empirical loop
Erlang-native build flow: `rebar3 new`, `rebar3 compile`, `rebar3
shell`, `rebar3 eunit`, `rebar3 ct`, `rebar3 release`. Surface
every break for Erlang-native projects (distinct from the Mix
loop in thread 2).
Trigger: after compat-binary phase lands.

## 9. Dialyzer / typer empirical
Run dialyzer over a real Phoenix application using DREAM as the
runtime. Surface every break in the PLT build + analysis flow.
Trigger: after dialyzer scoping pass lands.

## 10. Common Test empirical
Run a real OTP application's `common_test` suite via `ct_run`
against DREAM. Surface every break.
Trigger: after ct_run scoping pass lands.

## 11. Stress / soak
Run a representative Phoenix app for N hours under sustained
mixed load. Watch for memory leaks, file-descriptor leaks,
process-table growth, atom-table growth, signal-queue growth.
Trigger: as v0.6 approaches readiness; gate for the readiness walk.

## 12. Migration documentation smoke
Walk the BEAM-user-to-DREAM migration path with the
`docs/dream-toml-schema.md`, `docs/mix-release-guide.md`,
`docs/operator-observability.md`, etc. Surface every doc gap.
Trigger: pre-1.0 sweep.

Each thread can be extended with more leads as the work uncovers
them. New threads added here as the project encounters new
question categories.

---

# Design smells -- worth a review pass

Patterns surfaced across the v0.6 reframe + audits. Each may
indicate something structural worth revisiting; not all need
immediate action but each warrants a deliberate look during the
next substrate touch.

## Stub-returns-wrong-value class (~12 instances)

Already named in the cross-cutting observations above. The deeper
fix is a discipline: when adding or auditing a BIF, the decision
tree is real-semantics / honest-error (`badarg` / `not_implemented`)
/ documented-stub-with-trigger -- never silently lie. Adding a
new audit pass to grep every BIF body for hardcoded literal
returns + silent-accept patterns; classify each.

## `debug_assert!` masking release-build silent corruption

Surfaced when the `gc_bif2` arity check (`debug_assert!`) compiled
out in release and would have silently dispatched a wrong-arity
BIF. **Rule:** a `debug_assert!` that is the only guard against a
silent-corruption path should be promoted to hard `assert!`
(acceptable runtime cost) or to a typed-system invariant. Audit
pass: grep all `debug_assert!` in interp / sched / bif-erlang /
jit; classify each as guard-against-programmer-error (keep) or
guard-against-silent-corruption (promote).

## Process flags stored-but-ignored

`process_flag/2` accepts ~6 flags that DREAM stores on the Process
struct but does not act on (`priority`, `error_handler`,
`async_dist`, `fullsweep_after`, `min_bin_vheap_size`,
`max_heap_size`, `message_queue_data`). Read-back via
`process_info/2` returns the stored value; behaviour does not
change. Each is a separate BEAM-observable contract that real OTP
code relies on. The pattern is a single design choice ("accept the
flag, defer the wiring") repeated in many places; the cumulative
effect is that several `process_flag/2` semantics are silently
wrong. Fix as a coherent batch under the Process model cluster.

## `on_load` execution is the single biggest undersold gap

Detected but not executed (see Code loading cluster). The symptom
is not `undef` (which would be loud) -- it's "module loaded but
state never initialized," surfacing as cryptic downstream errors
that look like BIF bugs. Many OTP modules use `on_load` to set up
state: `ets`, `persistent_term`, `crypto`, `prim_tty`, `atomics`,
some `Logger` variants. Every silent breakage here cascades into
hours of debugging downstream symptoms.

## `apply_fun` substrate complexity smell

The trap+resume substrate landed across a long arc (#4, #5, #54,
#84, #135) and there's residual complexity. The shape where
DREAM tries to fit BEAM's process-yield semantics into Rust async
is fundamentally lossy: trap futures wrapped in `tokio::spawn`,
noop wakers polled at slot entry, the `ApplyFunCall` continuation
sub-enum, the `pending_apply_fun: Vec<PendingApplyFun>` LIFO
stack for nested HO BIF reentrancy. Each piece was added for a
real reason; the aggregate is fragile (see the JIT shims.rs
ApplyFunCall fix needed during the post-reframe sweep). **Worth a
design review** when the next substantial substrate touch comes
through: is there a cleaner shape that doesn't try to mirror BEAM
semantics through Rust async? Or should the trap protocol grow a
clearer state machine? Not urgent but worth flagging.

## `BifReturn` / `Result` pattern-match fragility

The unsafe-jit shims missed wrapping `BifReturn::ApplyFunCall` in
`Ok(...)` because the scrutinee type was nested
(`Result<BifReturn, Exception>` not `BifReturn`). The compiler
caught it behind a feature flag but only at compile time; the
safe path was correct and the feature-gated path drifted. **Smell:**
the `BifReturn` enum has 3 variants (`Term`, `Trap`, `ApplyFunCall`)
all wrapped in `Result`, giving 4 effective shapes to match. Real
maintenance burden every time a new BIF dispatch site is added.
Consider: is `BifReturn` the right type, or should the trap +
apply-fun paths surface differently (e.g., via separate dispatch
methods on `BifTable`)?

## `erts_internal:*` undocumented surface

The audit hit a wall here. `erts_internal` is OTP-internal by name
but real OTP `.beam` code calls it heavily. DREAM stubs many of
its BIFs and silently returns plausible defaults. The truth-source
is `lib/kernel/src/erts_internal.erl` + the C BIF table in
`erts/emulator/beam/bif.tab`. Worth a one-time enumeration: every
exported function in `erts_internal`, classified as DREAM-
implemented / DREAM-stubbed / DREAM-not-implemented. Outcome
feeds the BIF gap-fill cluster.

## "Single-tenant correct" assumption masking real bugs

Phase 3 scrubbed multi-tenant timeline framing throughout the
docs. But several `// single-tenant is fine` comments in the code
mark spots where the assumption may not actually hold. Examples:
`persistent_term::STORE` is single-process-wide (breaks multi-VM
tests); `async_bif::CURRENT_PID` thread-local (breaks if two
schedulers run on the same thread); `socket_delivery::REGISTRY`
process-wide static (same hazard). Each was "single-tenant
acceptable" in isolation; together they're a class of multi-VM
test-isolation hazards that arrive long before any actual
multi-tenancy. Sweep + reclassify as per-VM isolation work
(already in the Substrate cluster).

## Daemon argv-parsing pipeline has too many entry points

`dreamvm-cli daemon` ingests state via at least four paths:
`erly-config::parse_vm_args` (vm.args file), explicit
`--name`/`--cookie`/`--log-level` CLI flags, the trailing `-- -X`
passthrough re-shaped through the same vm.args parser, `--sys-
config` + `--boot-app` for ETS seeding, `dream.toml [...]` keys,
env vars (`DREAM_COOKIE`, `ERL_COOKIE`, etc.). Each was added for
a real reason; the aggregate is many paths to the same state with
different precedence rules. Consider a documented unified config
pipeline (or at minimum a precedence table) before adding the
next set of v0.6 knobs (`+P`, `+Q`, `-shutdown_time`, etc.).

## ETF dual-crate (`dreamvm-etf` + `erly-etf`)

Already in the *Crate organization* cluster as an audit item.
Surface here because it's a structural concern -- why does DREAM
ship an ETF crate alongside an erly ETF crate it consumes?

# Methodology / cross-session observations

Not work items; design lessons that should bias future decisions.
These accumulated through v0.1-v0.5; they remain useful but are
not v0.6 backlog entries.

- **Bias substrate-decision-time toward smoke-test discipline.**
  `docs/process/smoke-test-discipline.md` is underused. "If I
  move trap state onto Process, what does a Phoenix-dev persona
  see differently?" pulls UX concerns earlier than the empirical
  loop.
- **Multi-scheduler-readiness audit on each substrate change.**
  Every substrate refactor asks: "would this be different if I
  knew multi-scheduler was coming v0.6?" Bias the simpler
  refactor that way.
- **Minimal-daemon test rigs.** A minimal-daemon harness that
  exercises the run-loop + a single trapping BIF + dist accept
  without booting LiveView catches substrate bugs in minutes
  instead of full sessions.
- **Re-examine the BIF intercept-vs-auto-load boundary.** Each
  intercept (ssl, gen_tcp, logger, io) is a future divergence
  risk. Intercept fewer things; lean on auto-load + trap
  substrate. Native intercepts for hot paths only when measured.
- **Intercept-shadows-real-code is recurring design debt.**
  Each new intercept declares its trigger-to-remove in the
  comment; each removal measures the boot stays green after.
- **Intercepts can mask MISSING FIXTURES.** Before deferring an
  intercept removal as "blocked on substrate," try removing
  against a test VM with the OTP modules the intercept would
  call preloaded. Cheaper than profiling, often dispositive.
- **Parallel worktree dispatch needs a shared base commit.**
  Rebase each worktree onto the current main HEAD before
  dispatching agents; otherwise cherry-picks hit conflicts.
- **"No internal consumer yet" is not a valid deferral reason
  for BEAM-compat behaviour.** The audience is `.beam` files
  compiled by real Erlang / Elixir / Gleam, not DREAM's own
  roadmap.
- **Sync `Handle::block_on` in a BIF body is a substrate smell.**
  Freezes every other BEAM process. For sync syscalls, use
  `std::net`; for genuine async, use `trap_io`.
- **Wholesale rewrites must port forward existing fixes.** Any
  non-trivial rewrite that touches the same surface as a recent
  load-bearing fix should grep for the fix's symbols before
  submitting; the fix's commit should land a unit test that
  pins it.
- **Bad-BIF-in-supervised-process cascade is a real diagnostic
  trap.** A symptom of "WS silent for 60s" can root-cause as a
  match-spec gap raising badarg 4 layers up in the supervision
  tree. When WS / response-path latency is the visible symptom
  and dist traces clean, search the daemon log for repeated
  `[error]` from gen_server termination before assuming substrate.
- **Test-fixture identity must be cluster-unique, not VM-unique.**
  Anything that crosses node boundaries must include `node()` or
  `System.system_time/1` to be globally unique;
  `System.unique_integer([:positive])` is per-VM.
- **LV `handle_info` for `Phoenix.Socket.Broadcast` suppresses
  the channel auto-forward to WS.** When a LV intercepts a
  broadcast event, the channel's fastlane is bypassed; cross-node
  LV test assertions should target rendered diff content, not
  the underlying `Phoenix.Socket.Broadcast` shape.
- **Match-spec gaps surface as restart-loop crashes, not loud
  BIF failures.** Crashes inside gen_server hot paths get
  rate-limited by logger; symptoms look like flakes.
- **CWD drift silent merge failure.** After worktree-agent runs,
  shell CWD drifts; `git merge --ff-only <branch>` from a
  worktree dir returns "Already up to date" silently. Prefer
  `git cherry-pick <sha>` and verify with `pwd && git log`
  before each merge batch.

---

# Standing background threads

Ongoing context; each awaits a forcing function.

- **Phase 3-5 empirical loop.** The probes at `crates/dreamvm/
  tests/phase{3,4,5}_*_boot.rs` are `#[ignore]`d pending the
  proper `kernelProcess(application_controller)` pre-boot.
  Un-ignoring is part of the OTP `application_controller` v0.6
  item.

- **Erly drift watch.** `../erly` changes under us; build breaks
  on upstream API drift are expected -- accommodate minimally
  on the dreamvm side, do not fix erly, route genuine erly
  concerns to the erly workspace.

- **North star (post-v0.6).** Pure-Rust single-binary DREAM =
  erly's OTP-service hosts (on `NodeSubstrate` seam) + DREAM's
  VM substrate. See ADR 0011, `docs/stewardship/erly-boundary.md`,
  `docs/crates/dreamvm-node-substrate.md`. v0.6 ships on the
  OTP-faithful path; convergence is a 1.x or 2.0 program.
