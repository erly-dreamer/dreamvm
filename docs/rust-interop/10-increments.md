# 10 -- Increments: the ordered buildout

Sized (S < M < L), dependency-ordered, grouped into phases that can
overlap where dependencies allow. The critical path to the acceptance
test is marked CP. Substrate deltas (R1-R6, AwaitMailbox) are specified
in `docs/design/native-boundary-substrate.md` Part 3; this doc
sequences them.

## Phase A -- substrate closes (small, unblock everything)

- **A0 Namespace rename.** The shipped `dream:*` BIF module
  (`dream_mod.rs`) renames to `dreamvm:*` (hex `dream` package
  collision; README "Naming"). Pre-1.0, no backcompat, zero perf
  cost; every new `dreamvm:*` surface in this design lands under the
  new name from the start. [XS]
- **A1 (CP) P2 exit-to-peers.** Widen the host-op terminate to carry an
  exit reason; the supervising watcher translates a host-task panic
  into a real `{rust_panic, Msg}` exit (links + monitors fire). Fix the
  pg two-phase spawn (mint pid first). Acceptance: a killed host's
  linked peer receives `{'EXIT', .., rust_panic}`. [S]
- **A2 Dirty-cancel narrowing.** The exit-interrupt path polls the trap
  future once before dropping: an already-completed dirty op delivers
  its REAL result (homed); still-pending keeps `{error, closed}`.
  Extract the shared resume helper. Also: verify against OTP source how
  trapping I/O BIFs behave under exit-interrupt and correct the
  deviation note's breadth if it over-claims. Update the deviation
  catalog + ADR note. [S]
- **A3 R1 alias widening** (`AliasTarget::{Pid, Channel}`) -- the reply
  route for off-VM callers. [S]
- **A4 R2 bounded external ingress** (bounded channel for external
  handles into the host-op drain). [S-M]
- **A5 (CP) AwaitMailbox implementation.** The one new VM seam:
  `take_matching` scan (save_ptr-undisturbed) + watermark + removals
  counter; `AwaitTimeout` wheel kind; inhabit the reserved variant
  (internal `MailboxAwait{refs, deadline}`); audit remaining bare
  `== Waiting` wake flips onto `wake_eligible()` (at least the
  `deliver_send` fast-path preflip, `table.rs:2290`; sweep for others
  -- most sites already migrated). Gate: the four-arrival kill-storm
  test (DOWN / link EXIT / own timeout / plain send all resume it). [M]
- **A6 (CP) Timer access.** Env timer verbs + the two substrate timer
  ops (no new event variant -- fired timers are ordinary messages);
  align with the erly genserver-core `{noreply, State, Timeout}`
  consumer before freezing. [S]
- **A7 R3 drive instrumentation** (timing + reduction attribution on
  the native drive pass; feeds the watchdog + `08`). Implementation
  risk note: the watchdog naming a native TYPE (not just a pid)
  requires real attribution plumbing through the drive path -- a small
  work item the capability language elsewhere assumes; do not
  under-scope. [S]

## Phase B -- codec + Env surface (the public crate is born)

- **B1 (CP) `TermRef` + `Decode`/`DecodeRef`.** The view type, the two
  traits (renamed from the shipped pair), derives emitting both, the
  borrow law enforced (slot borrows block suspends). This is the
  load-bearing type-system increment; get it reviewed hard. The
  type-skeleton spike (`spikes/type-skeleton`, tribunal-guarded)
  seeds its ui-test suite: promote the P1-P6/F1-F5 trybuild cases
  verbatim. The MACRO spike (`spikes/macro-grammar`, working
  derives + 9-case error-quality matrix) seeds the derive
  implementation: its six frozen grammar rules (`02`/`06`), the
  Foreign adjudication (enforcement = `Delivery` + exhaustiveness; the
  derive only makes untagged decode fallible), and the
  `#[diagnostic::on_unimplemented]`-on-traits technique come with it.
  STATUS 2026-07-11: the TRAIT CORE is landed (TermRef, the
  Decode/DecodeRef/Encode split, ConvError, TermBuilder, visible-copy
  encode rule, syntactic #[bif] decode dispatch, F5 promoted); the
  derive rework (DecodeRef derive, Option-tolerance, untagged, the
  error matrix) is in flight on its lane. [M]
- **B2 (CP) Codec coverage:** containers (`Vec<T>`, tuples, `Option`,
  maps) -- the demo-blocking build -- plus bignum targets
  (`i128`/`u128`/`BigInt`), the `IoData` decode target, and encode-side
  copy legibility (`&[u8]` encode stops silently copying). B6 hand-off
  riding along: the improper-list reject rule (`[a|b]` -> a specific
  typed decode error, never silent tail truncation) + its derive-level
  test land HERE with `Vec<T>` (no list decode existed for B6 to
  harden). Derive-lane guard: when this increment adds
  `Option<T>: Encode`, do NOT rewire the derive's struct-field path to
  delegate to it -- the derive detects `Option` syntactically and
  OMITS the key on None by design (the symmetric partner of
  absent->None); a bare Option VALUE may still encode as nil via the
  container impl. Option-tolerance is map-only (tuple slots cannot be
  omitted). STATUS 2026-07-11 LANDED: containers (`Vec<T>` list, tuples
  1..8, `Option` nil-atom, `HashMap`/`BTreeMap`), bignums
  (`i128`/`u128`/`BigInt`), `IoData` (decode-only, iterative flatten),
  the improper-list reject (`ConvError::ImproperList`) + its derive-level
  test, and the encode-legibility owned handoff (`Encode::encode_owned`
  / `EncodeExt::into_term`). FORCED ADJUDICATION: the `Vec<u8>`-as-binary
  carve-out is retired -- a blanket `Vec<T>` list impl and a `Vec<u8>`
  binary impl are coherence-incompatible in stable Rust, so `Vec<T>` is
  the list container and owned binary is the `Bytes` newtype (which also
  carries the owned handoff); `dreamvm-bif-zstd`'s dict decode migrated
  `Vec<u8>` -> `Bytes`. [S-M]
- **B3 Typestate `Env`.** Marker param, sealed bound + diagnostic,
  `BifTrap` author surface, `NativeOutcome` reclassified internal.
  Includes the audit for direct `NativeOutcome::` construction in bif
  crates (expected ~nil). ENCODING REQUIREMENTS (spike-verified,
  `03`): suspend verbs carry per-METHOD `where S: IsSuspendable`
  bounds on the generic impl (the impl-block encoding silently loses
  the on_unimplemented diagnostic -- E0599 vs E0277); the pole carrier
  is the sealed `Pole` GAT (`Carrier<'y>` = `()` / `Yielder<'y>`),
  green under either lifetime encoding; `Fiber` OWNS its `Env` and
  derefs to it; and the OWNED-DELIVERY INVARIANT is guarded by the
  promoted ui-tests with the carrier present. LANDED 2026-07-11: the
  typestate skeleton on the real Env (S: Pole 4th param, BifEnv +
  new_bif, sealed Pole GAT + IsSuspendable diagnostic, doc-hidden
  __suspend_probe pinning the encoding, F1 trybuild-promoted,
  NativeOutcome doc-hidden with construction audit clean); the
  C-phase suspend verbs land into it. [M]
- **B4 The perf regression net.** PG-FAST fast-entry preservation,
  PG-DECODE/PG-ENCODE codec parity + zero-alloc assertions, PG-FULL
  full-entry cost (the perf program's B1-B4, renamed here so gate ids
  never collide with increment ids) -- all writable against shipped
  code now; they become standing gates before the public crate grows
  consumers. [S]
- **B5 `dreamvm-test` facade.** Headless VM, `call`/`call_typed`/
  `decode`, protocol assertions, virtual clock, oracle replay; the
  `Peer` multi-node API (test-process-bound peer nodes, `07`) lands
  with the first cross-node consumer (F1/C6-distribution tests). EARLY,
  so every subsequent increment dogfoods it. [M]
- **B6 Term services.** `OwnedTerm: Ord` (universal EXACT order,
  byte-anchored to `erts_cmp_compound`, differential-tested vs
  `ordered_set` iteration + `lists:sort`) + `term_cmp_arith()`;
  `phash2`; encode-options struct (deterministic / compressed /
  minor_version / local). LANDED 2026-07-11 with two adjudicated
  carve-outs: iovec-shaped encode deferred to the refc-binary
  tracking trigger (`02` "Term services"); the improper-list reject
  rule + derive test moved to B2 (where `Vec<T>` decode is born).
  [S-M]

## Phase C -- messaging + service tier + imports

- **C1 (CP) erly-core wiring.** `erly-genserver-core` +
  `erly-supervisor-host-core` running on `DreamSubstrateTx` as the
  default service home; the two-home rule ratified in docs; the
  first-party host fleet migrates opportunistically, not in bulk.
  Verified premise: cores exist + conformance passes; this is wiring +
  tests, not design. PLUS the sweep's core extensions/verify-debts:
  add `Continue(C)` + `handle_continue` to the genserver core (the
  init-returns-fast contract, load-bearing for faithful ports); VERIFY
  the supervisor core carries OTP-24 `significant`/`auto_shutdown`
  (3 modes) + dynamic children (simple_one_for_one/DynamicSupervisor
  shape) -- close any gap found (erly is ours). A6 wiring note: the
  shipped `arm_native_timer`/`access_native_timer` ops use the
  EXECUTING process as owner implicitly; erly's `NodeSubstrate`
  passes `owner` explicitly, and the core always arms as self, so
  owner == self maps cleanly -- if a consumer ever needs
  owner != executing-process, the op grows an explicit owner param
  then, not before. STATUS 2026-07-11: the GEN_SERVER half LANDED
  (erly handle_continue/init-returns-fast additive on erly main; the
  push-only DreamSubstrateTx timer override A6 deliberately left for
  its consumer -- arm-with-ref; spawn_gen_server: atomic pid+name
  mint, init_it-faithful teardown, tokio drive loop over the erly
  core, P2-supervised; roundtrip proof at the shipped wire-term seam
  standard, the real-.beam gen_server:call differential rides E5).
  SUPERVISOR EVIDENCE ADJUDICATED: NO GAP (significant/auto_shutdown
  3 modes + both bad_combination guards + simple_one_for_one
  rejections + dynamic children all present; citations spot-verified
  vs supervisor.erl). **C1 CLOSED (2026-07-11 night):** the
  supervisor half landed -- erly with_pid constructor (additive, erly
  main); the SpawnChildRequest runtime child-spawn seam
  (with_query-sibling round-trip; factories run under catch_unwind
  BOTH at the drain and around G::init -- the P-family rule extended
  to the seam, gate test proves start-failure-not-scheduler-death);
  AND the load-bearing drain_rust_host_signals fix (native
  RustProcesses run no bytecode, so nothing drained their signal
  queues -- DOWNs/trapped EXITs sat forever; every native host
  benefits). Crash -> MonitorDown -> restart proven, nothing mocked.
  Bounded follow-ups: simple_one_for_one dynamic-add;
  callback-triggered {continue, C} from call/cast/info replies; exact
  exit-reason forwarding into G::terminate; typed StartError (String
  today, internal seam). [M]
- **C1b Supervision-tree authoring sugar.** The owner's ask
  (2026-07-11): first-class Rust-side tree DEFINITION over C1's
  supervisor core -- today supervision works but is authored on the
  BEAM side (05) or via the raw core API. The sugar: a
  `SupervisorSpec` builder (or `children![..]`-style macro if the
  builder reads worse) carrying OTP-faithful child specs (id,
  restart: permanent/transient/temporary, shutdown: ms/brutal_kill/
  infinity, type: worker/supervisor, significant), strategies
  (one_for_one / one_for_all / rest_for_one + intensity/period),
  and MIXED children in one tree: native `ProcessSpec`s beside BEAM
  `{M,F,A}` children beside nested Rust-defined supervisors. Values
  and semantics are OTP's exactly (cite supervisor.erl per knob; no
  invented policies); the embedded tier (14, E7 rung 1) is the
  forcing consumer -- an embedder has no Elixir side to author on.
  Lands after C1 proves the core wiring; surfaces through the C3b
  SDK prelude. LANDED 2026-07-11: builder (typed Child constructors
  over a macro -- heterogeneous payloads justified it), OTP-cited
  defaults/knobs, build-time bad_combination rejection, mixed
  native+nested trees restart-proven; BEAM {M,F,A} children +
  simple_one_for_one reject typed NotYetSupported (riding C3 / the
  C1 dynamic-add follow-up); auto_shutdown wired through
  spawn_supervisor (was hardcoded Never -- a validated significant
  over a silent Never would have been silent divergence). [S-M]
- **C2 (CP) `Delivery` + `ReplyTo` + `Request`/`ServiceClient` +
  `recv_refs`.** The messaging surface. The `Delivery`/`Request`/
  channel-alias half is usable from the async tier immediately; the
  native-await half (over A5) is exercised by its v0.8-gating
  consumer, the in-scheduler specialist (the async/thread tiers never
  touch the await seam -- `03` "Who may suspend"); `recv_refs` itself
  surfaces on the `Fiber` handle with D3. Walk-adopted surface rides
  along: POLE-GENERIC `ReplyTo::reply` (a NoSuspend callback must
  reply -- walk-caught fix), `recv_for`/`Flow::NoReplyTimeout` idle
  timeouts, `#[derive(Request)]` + `#[reply(T)]`, `const NAME` on
  service types, and the C1/C2 design task of threading a
  `ServiceClient` into callback contexts (the callback tier's
  outbound-call spelling -- `01`). Includes the receive idioms (stash,
  priority-prefix, drain-at-shutdown) as documented patterns +
  examples. STATUS 2026-07-11: the CORE VOCABULARY LANDED (the
  `dreamvm-messaging` crate: `Delivery` + `classify` accepting both
  gen_call From shapes, POLE-GENERIC `ReplyTo::reply`, `Request` +
  `#[derive(Request)]`, `Dest`/`IntoDest` + local resolver,
  `gen_call_send`; 16 unit tests + tribunal F3-positive). The GATE MET:
  the in-scheduler specialist call-over-A5-await proof is green on a
  real scheduler (`dreamvm-sched/tests/gen_call_specialist.rs`) -- A5's
  v0.8-gating consumer. Landed-shape adjudications in `04-messaging.md`
  "C2 landed shape": (1) `Delivery::borrow` is `Option` not `Result`;
  (2) the Foreign-inner-decode call times out caller-side; (3) the
  in-scheduler `gen_call_send` emits OTP's local-infinity PLAIN-ref
  From (A5's scan matches a bare ref at element 0) -- the alias form is
  the OFF-VM/C3 path (needs an alias-mint `Env` verb + an `[alias|Ref]`
  scan probe, both additive). REMAINDER (rides its tier): the
  `ServiceClient` / channel-alias async half + threading a
  `ServiceClient` into callbacks (C3's `Node`); `recv_refs` /
  `recv_for` / `Flow::NoReplyTimeout` on the `Fiber` handle (D3);
  `Dest` `{name,node}`/`{global,_}`/`{via,_,_}` resolution (C3
  resolver); `const NAME` service-type work; the gen_server-home
  typed-service adoption example (host-runtime, additive); the receive
  idioms as runnable examples. [M]
- **C3 (CP) `eval` + the `Node` handle.** The eval helper (alias reply,
  monitor, teardown -- R4), `Node::{send, call, eval, spawn}` + blocking
  twins, bounded ingress as its consumer. Ships WITH the eval bench;
  its number replaces the estimate in `06-imports.md`. PLUS (B5
  adjudication): the PERSISTENT headless-boot seam -- a `Node` handle
  is meaningless without a running scheduler, so C3 builds the
  persistent `Vm::headless()` mechanics (E7 later promotes them to
  `Dream::start`), and the dreamvm-test facade's deferred cluster
  (`assert_received` / `assert_no_message` / `drain` / `vm.kill`)
  lands here as its first test consumers. Notes from the
  A3/A4 substrate landings: (1) channel aliases have NO owner-exit
  sweep -- the eval helper's timeout path MUST explicitly unregister
  its channel alias or a timed-out caller leaks a registry entry;
  (2) the bounded ingress lane has no idle-wake `Notify` yet
  (worst-case external-op latency is the <=10ms idle-park backstop)
  -- C3 wires one mirroring `socket_delivery_notify` if it wants
  sub-backstop latency. [M]
  - **STATUS 2026-07-11: the EVAL HALF LANDED (fully tested).** Three
    commits: (1) `HostOp::{Eval, CancelEval}` + the eval-runner alias
    route in `dreamvm-sched`/`dreamvm-node-substrate` -- the runner is a
    real transient BEAM process, the scheduler exit arm is the monitor
    (fires on any exit, value or `{'EXIT', Reason}`), the reply routes
    through a channel alias (A3/R1), the caller owns the timeout
    (`CancelEval` unregisters the alias + kills the runner). The channel
    alias IS explicitly unregistered on the timeout path (note 1 above,
    honored). (2) `dreamvm-host-runtime::Node` -- `eval` (async, codec
    args + timeout + cancel) and `eval_blocking` (thread tier). (3) the
    persistent headless boot: `Vm::build_persistent_scheduler` (L7) +
    `HeadlessVm::spawn` (L8, where `Node` lives). Tests: sched-level
    eval round-trip / crash / timeout-kill / cancel-race-drop; Node-level
    value / crash / async value / async timeout over `HeadlessVm`; the
    full boot over the committed `arith` fixture.
  - **Two spec-vs-tree resolutions (reported, not improvised).** (a) The
    `CompletionSender` reply cannot ride the `Clone + Eq` `HostOp` wire
    (a boxed `FnOnce`), exactly as `ApplyMfaNative`'s one-shot sender
    cannot -- so `HostOp::Eval` carries the caller-minted alias ref and
    the sender is handed off in a side registry keyed by it (the blessed
    token-indirection the R4-precedent `ApplyMfa` itself uses). (b) The
    persistent boot cannot live in the `dreamvm` crate "handing back a
    `Node`": `Node` is in `dreamvm-host-runtime` (L8), above the dreamvm
    crate (L7). Split: L7 returns a bare `Scheduler`, L8 pairs it with a
    `Node` + drive thread.
  - **STATUS UPDATE: the reply fix + `call` + `send` ALSO LANDED
    (adjudicated path a).** Two more commits: (4) `fix(node-substrate,
    sched)`: `reply_gen_call` routed a LOCAL caller's `[alias|Ref]` reply
    straight to the caller pid -- a fidelity divergence (OTP `gen:reply`
    does `Alias ! {Tag, Reply}` REGARDLESS; the shortcut delivered a
    post-timeout late reply as mailbox garbage where OTP drops it, and
    left the channel-alias route unreachable locally). Fixed to key on
    the tag shape: `[alias|Ref]` -> the alias ref (local
    `SendDest::LocalAliasRef` through the alias registry; remote dist
    alias-send), bare-Mref -> pid delivery unchanged (the C2-pinned
    in-scheduler shape). Re-validated: C1 roundtrip + C2 specialist + two
    new tests (off-VM channel caller receives; post-timeout late reply
    drops). (5) `Node::call<R:Request>` / `call_blocking` + `Node::send`:
    the direct-wire alias gen_call (`HostOp::Call` registers the reply
    channel alias then sends the envelope), tested end-to-end against
    supervised gen_servers over `HeadlessVm`.
  - **STATUS UPDATE 2: the runtime enabler + spawn + resolver + Notify +
    bench ALSO LANDED.** The `HeadlessVm` runtime enabler (its scheduler
    thread now enters a multi-thread tokio runtime, `shutdown_background`
    teardown) unblocked the rest, all landed and tested: (6)
    `Node::spawn_gen_server<G>` over the C1 `SpawnChildRequest` seam (the
    drive task rides the VM's runtime via `Handle::current()`); (7) the
    `{global,_}`/`{via,_,_}` resolver -- async `call`/`send` resolve to a
    pid via `Mod:whereis_name` eval (tested against a real `whereis_name`
    module); (8) the idle-wake `Notify` (`EvalHandle` pokes
    `external_ingress_notify` after each push; `do_park_for_io` wakes on
    it) + the criterion eval bench (`crates/dreamvm/benches/
    eval_roundtrip.rs`) -- the full off-VM round-trip measures **~3 us
    wall** on the landed path (vs the ~1ms backstop the Notify
    eliminates). The `06-imports` 0.8-0.9x re-pin stays instructions:u vs
    the gen_call hop (counters-not-wall) -- a `perf stat` follow-on.
  - **STATUS UPDATE 3: C3 COMPLETE.** The final items landed: (9) the
    `HeadlessVm` two-mode runtime per the ratified `14-embedding.md`
    contract (`spawn` owns a runtime; `spawn_with_handle` takes a lent
    one -- the shape E7's `Dream::start` inherits); (10) the dreamvm-test
    facade cluster (`dreamvm-test::LiveVm` -- `assert_received` /
    `try_received` / `assert_no_message` / `drain` / `kill` over a
    persistent boot + a native message-sink `RustProcess`). The whole C3
    surface -- eval, call, send, spawn, resolver, the reply fix, the
    persistent boot, the two runtime modes, the Notify+bench, the facade
    -- is landed and tested. The only follow-on is the `06-imports`
    instructions:u re-pin (a `perf stat` A/B, not a code change).
- **C4 (CP) Typed imports.** `#[beam_module]`/`#[import]`,
  `ImportError`, boot validation, reload re-check + stale-imports
  table, STRICT mode flag. Rider from the B1 derive lane: 5 of the
  macro-spike's 9 error-matrix cases target #[beam_module]/#[import]
  (import_async, import_receiver, import_unknown_option,
  import_inline_eval_conflict, beam_module_bad_string) -- transcribe
  them as this increment's trybuild matrix; the other 4 landed with
  the codec derive. [M]
  STATUS 2026-07-12: LANDED. dreamvm-nif imports module (NoError /
  ImportError<E> / ImportInfraError / BeamImportRegistration +
  inventory / the doc-hidden ImportHost seam) + the derive macros +
  the 5-case trybuild matrix; boot/reload validation over an abstract
  exports oracle (validate_registered_imports, revalidate_module, the
  dangling-imports table, DREAM_STRICT_IMPORTS); Node implements
  ImportHost (eval rung, real-.beam round trip green). ADJUDICATED at
  the wrapper seam: 06's uniform `rules::f(env, ..)` call site is not
  realizable on landed seams (no in-scheduler Env::eval verb; no
  Env-holding inline author home until Phase D), so the wrapper is
  generic over ImportHost -- Node serves the eval rung today, a
  future Env host drops in unchanged. Undef is classified
  STRUCTURALLY at the boundary ({undef, [{M,F,_,_}|_]} naming the
  import's own target; a reason merely containing "undefined" or a
  deeper undef inside the callee stays Crashed), and the eval-apply
  trampoline now mints the OTP undef shape (build_undef_reason)
  instead of a bare atom. NAMED RESIDUALS (mechanism landed + tested;
  invocation is the follow-up): (a) the daemon-boot call to
  validate_registered_imports + the reload driver's revalidate_module
  / STRICT-refuse wiring land with the first daemon-side #[import]
  consumer -- E1 assembly makes the inventory real, and proving the
  boot-phase ordering (validation must run after code loading can
  answer export queries) needs that consumer; wiring it blind risks a
  wrong-phase no-op that LOOKS wired. (b) The business-error wire
  protocol for ImportError::Business is deliberately unpinned (06
  names no {ok,_}/{error,_} convention; inventing one here would
  fork the design doc). (c) A live-reload end-to-end test needs a
  HeadlessVm reload API. (d) The inline-rung's in-process execution
  end-to-end rides an ENV-HOLDING author home -- RETARGETED (D3 inc 6
  adjudication) to the in-scheduler specialist (the fiber tier turned
  out non-Env-holding and gets no synchronous apply; 03's carve-out).
- **C5 R6 + `#[import(inline)]`.** The catchable
  `{inline_apply_suspended, MFA}` fault landing WITH the first inline
  consumer; both-profiles test. [S]
  STATUS 2026-07-12: LANDED (the R6 half). The dormant
  apply_fun_interp_fault_fallback (debug_assert + release
  system_limit) is replaced by the catchable
  error:{inline_apply_suspended, {M,F,A}} naming the offending
  callee, identical in both profiles; both apply_fun_inner fault
  sites carry the closure MFA. #[import(inline)] is macro-wired and
  R6-guarded; its end-to-end execution proof rides residual (d)
  above.
- **C6 Coverage wraps** (each independent): persistent_term read [XS];
  fun-handle apply exposure [XS]; `register`/`whereis` verbs [S];
  runtime process flags (trap_exit toggle, priority) [S]; Logger
  bridge (log/tracing -> logger events, routed per the receiving
  process's group leader) [S]; ETS facade [S-M] (typed table handle
  over the bare-Term registry: open/insert/lookup/select over the
  codec, ownership + heir semantics surfaced honestly); distribution
  wraps [S-M] (remote send/monitor + nodeup/nodedown subscription +
  pg join/members over the existing machinery; the genuine builds are
  the outbound remote-spawn verb, remote-name monitor, and remote
  NATIVE spawn -- `Node::spawn_on(peer, spec)` against the remote
  inventory, build_info-gated, `05-lifecycle.md`); seq_trace token
  carry+stamp on the Env send/call/eval/reply paths [S]
  (`04-messaging.md`); typed `#[app_env]` accessor (boot-validated
  like imports -- config reads are boot-hot in every native init) [S].
  STATUS 2026-07-11: the independent bundle LANDED (persistent_term
  read, register/whereis/unregister with typed causes, trap_exit +
  priority flags with prior-value returns, apply-contract docs).
  MOVED: `IntoDest` `{global, Name}` + via-tuples belong to C2's
  IntoDest trait (correct lane finding: OTP's `!` does not resolve
  them -- that is `gen`'s job -- so a send-path extension would be a
  BEAM divergence, and via-resolution needs `M:whereis_name/1` apply
  infra). Typed `apply<T: Decode>` rides the public-Env consolidation
  (bif-traits -> nif would be a new cross-crate seam, not a wrap).
  Native register/unregister procs-trace events ride E3.
  [sizes inline]
  STATUS 2026-07-12: the C6 REMAINDER LANDED (5 items).
  (1) seq_trace token carry+stamp: the native `env.send` seam
  (`ProcessImpl::send`) now emits the seq_trace SEND event with the
  caller's ambient token, mirroring `op_send` + the `erlang:send/2,3`
  BIF (`route_send`) -- so a native send (and the `reply` /
  `gen_call_send` that ride it) is indistinguishable from a BEAM send
  to a system seq tracer (the token already propagated via
  `deliver_send`; only the event emission was missing). RESIDUAL:
  RECEIVE-side token application for a Rust-tier process (so causality
  carries THROUGH a native process's receive->send) -- the token is
  delivered into the inbox entry today, but the drive loop drops it on
  `try_receive`; applying it needs a token-returning inbox receive, and
  emitting the native RECEIVE event needs bif-erlang (above the
  rust-process layer). Named, not the brief's send/call/eval/reply
  scope.
  (2) typed `#[app_env]` accessors: `dreamvm-nif::app_env` +
  `#[app_env]`/`#[env]` derive -- the config twin of C4 imports
  (inventory + `AppEnvHost` read seam + `validate_registered_app_env`
  over the abstract oracle). READ-THROUGH decided (OTP `get_env` reads
  `ac_tab` live; no snapshot cache). RESIDUAL (mirrors C4's import
  residual): a real `AppEnvHost` impl + the daemon-boot validation call
  land with the first daemon-side consumer at E1.
  (3) Logger bridge: `dreamvm-logging::log_bridge` -- a `log::Log` that
  forwards Rust `log` records into the OTP logger event path
  (`backend::emit`) with `module`/source metadata + a caller-supplied
  `ContextFn` for pid/gl identity (keeps the low crate free of an
  upward dep). RESIDUAL: the installer's `ContextFn` wiring (reads the
  current-process slot + resolves gl) lands with the native-process
  runtime assembly; `tracing`->logger is the noted follow-up.
  (4) ETS facade: `dreamvm-host-runtime::TypedTable<K,V>` over the
  bare-Term registry (codec-typed open/insert/lookup/delete +
  `select_where` decode-then-filter). Ownership surfaced honestly
  (table dies with owner); the owner-down sweep is proven to cover
  native (ErlPid-keyed) pids. `select` typed match-spec pushdown is the
  named future increment. host-runtime(8)->ets(7) is a legal downward
  edge.
  (5) dist wraps NARROWED: remote send proven (native `env.send`
  already dist-routes `{Name,Node}` + remote pid); remote-name monitor
  BUILT (`Env::monitor_name` over the extracted shared
  `setup_remote_name_monitor`; DOWN fold was already tier-shared).
  NAMED RESIDUAL: the outbound remote-spawn verb (the `spawn_request`
  wire + BIF queueing exist; a native `env.spawn_request` factors the
  intricate BIF like the monitor arm and awaits the reply via
  `recv_refs`). Remote NATIVE spawn stays deferred post-E1 (build_info
  gate).
- **C3b The SDK crate (`dreamvm-native`).** The owner's framing
  (2026-07-11): everything this design builds IS an Erlang/OTP
  interop SDK -- so it ships as one. A thin assembly crate,
  `dreamvm-native` (the naming law's Rust-side home): ONE dependency
  giving authors the whole surface -- a curated prelude re-exporting
  the codec (TermRef/Decode/DecodeRef/Encode/Bytes/derives), the
  Env/pole types, the C2 messaging surface and C3 Node handle as
  they land, the E3 introspection twin later, `dreamvm-test` pointed
  at from dev-dependencies. Its rustdoc front page is the onboarding
  story (the 11/12 coming-from guides' shape); every re-export
  carries its stability tier; E3b's inventory becomes its API
  reference. Lands WITH C2/C3 (the first author-visible messaging
  surfaces -- the one-dependency story matters from the first real
  consumer), grows with each phase. Pure assembly: no logic lives in
  it, so it can never fork behavior. LANDED 2026-07-11: layer-10 top
  crate, five tiered prelude modules, the one-dependency smoke gate
  green, plus a compile-only author_surface guard (the prelude cannot
  silently drop a symbol). Its route-don't-fix find is the named
  increment below. [S]
- **C2b The typed callback boundary (the SDK's two-term-worlds
  close).** Found at C3b: the C1 GenServer callbacks speak
  erly_etf::Term + GenCallEnvelope while codec/messaging speak
  TermRef/Decode/Encode -- 04's "the same Request types arrive
  through the erly GenServer callbacks" requires unifying them: a
  typed callback adapter (decode the envelope's Msg via Request,
  encode the reply) over the C1 home, so ONE protocol definition
  serves Elixir callers, native callers, AND the service
  implementation. Server-side twin of C2's caller half; the SDK's
  process module re-exports both worlds honestly until this lands.
  STATUS 2026-07-11 LANDED: `dreamvm-host-runtime::typed_gen_server` --
  `TypedGenServer` (`calls![...]` + per-request `HandleCall<R>` ->
  `TypedCallReply<R::Reply>`, decoded `handle_cast` / `handle_info`, the
  REQUIRED `handle_foreign`
  open-world arm) + `spawn_typed_gen_server` as a thin `TypedAdapter<T>:
  GenServer` adapter over C1's `spawn_gen_server` (ADDITIVE; raw layer
  intact). Foreign call left un-replied via `CallReply::Defer`
  (BEAM-faithful timeout); exit reasons stay `EtfTerm`; typed defer +
  the DREAM->ETF->DREAM decode-conversion elision are bounded follow-ups
  (`04-messaging.md` "C2b landed shape"). Re-exported through the C3b
  SDK prelude with the author-surface guard extended; the two-worlds
  note collapsed in the SDK scope doc + module docs. Proof:
  `typed_gen_server_roundtrip.rs` (native `Node::call` + raw-wire
  `$gen_call` + garbage-to-`handle_foreign`, including request-specific reply
  types).
  The service object now owns its state; callbacks use `&mut self` and
  return `TypedCallReply<R::Reply>` or `TypedAction` without threading
  state through every reply.
  [S-M]
- **C7 Kernel events as Delivery.** The sweep's keystone: opt-in
  `env.trap_signal(Sig)` / `env.monitor_nodes()` /
  `env.pg_monitor(group)` feeding `Delivery::{Signal, NodeUp,
  NodeDown, PgJoin, PgLeave}` -- OS signals, node topology, and pg
  membership in the same receive loop as calls and casts
  (`04-messaging.md` "The kernel is message-shaped"). Rides plumbing
  the runtime owns (signal server, nodes monitor, pg monitor
  protocol); each source opt-in; the multi_call scatter/gather helper
  rides along.

  A1 hand-off (now a D3-era rider, see STATUS): the pg host is the ONE
  supervised host without the P2 exit-to-peers route -- its BEAM pid is
  minted caller-side AFTER its drive task starts (two-phase by
  construction) and it has NO production install site in EITHER world.
  So the A1 trigger ("when pg gets its production install path, split
  `PgHostHandle::spawn` mint-pid-first + hand the watcher a
  `HostExitRoute`") has never fired and does not fire in C7. It moves to
  the deferred D3-era pg unit below; until then pg panics stay log-only
  (loud, not silent). [M]

  STATUS 2026-07-12 PARTIAL (P1-P4 + P7 LANDED; the pg leg + the
  in-scheduler fiber shapes DEFERRED as one D3-tier unit).

  LANDED: the `Delivery::{Signal, NodeUp, NodeDown, PgJoin, PgLeave}`
  vocabulary + `KernelMask` + `classify_with_kernel` (mask-gated: a kernel
  shape classifies as its arm ONLY when the process armed that source; `Sig` /
  `KernelMask` live in `dreamvm-bif-traits` so `ProcessFlags` and the Env verbs
  can name them); `kernel_mask` on `ProcessFlags`; `Env::monitor_nodes()`
  (arms NODES + full-info subscription + connected-node snapshot via a pub
  `dreamvm_bif_erlang::lifecycle::connected_node_names`, no ctx slot);
  `Env::trap_signal(Sig)` + the scheduler signal fan-out (subscriber registry +
  pending-arm list on `ProcessTable`, `arm_signal_watcher` reusing the
  `os:set_signal` producer, the drain delivering `{notify, Sig}` to native subs
  alongside the unchanged `erl_signal_server` path); and `Node::multi_call` +
  `Node::multi_call_blocking` (async and thread-tier scatter/gather over
  `Node::call`, single shared deadline, `(replies, failed)` in the
  `gen_server:multi_call` shape).

  DEFERRED as ONE unit riding the D3 fiber-await tier (the in-scheduler
  gen_call AWAIT primitive -- one `AwaitMailbox` gather over N refs -- does not
  exist until D3; only the C2 specialist test hand-rolls it):
  - `pg_monitor` verb + the scheduler-owned `PgHostEvents` drain. Returning the
    group snapshot synchronously needs that in-scheduler await; the classify
    PG-delta path is ALREADY LANDED, so a native process armed with the PG bit
    already classifies an incoming `{Ref, join|leave, Group, Pids}` -- only the
    verb that issues the `{subscribe, {group, Group}} (VERIFIED OTP-29: pg is a data_publisher gen_server -- pg.erl:214/331/556, data_publisher.erl:153; the pre-refactor {subscribe, {group, Group}} term was wrong)` gen_call and awaits its snapshot
    waits on the tier.
  - the P6 mint-first + `HostExitRoute` restructure of `PgHostHandle::spawn`,
    AND the native pg host's boot-install at the persistent-headless seam.
  - the in-scheduler `multi_call` shape (plain-Mref scatter via `gen_call_send`
    + one `AwaitMailbox` gather); the off-VM async/thread twins shipped instead
    (the alias-form + tokio physics `03` pins for every caller tier that exists
    today).

  TWO VERIFIED FACTS behind the deferral (so the next reader has the live
  trigger): (1) a booted daemon serves `pg:join`/`monitor` via loaded
  `pg.beam` BYTECODE -- `dreamvm-bif-pg` is not a dep of `cli`/`interp`/`sched`
  and the pg host is never attached in production -- so in the daemon world a
  native subscriber's `pg_monitor` rides the ORDINARY gen_call protocol to the
  registered scope and its deltas arrive as ordinary sends `classify_with_kernel`
  already recognises (NO native host in the daemon -- installing one would
  collide with the bytecode scope). (2) The native pg host has ZERO production
  installs in either world, so the A1 exit-route trigger never fired; the
  headless world is where the native host boot-installs (sync setup path -->
  mint-first + `HostExitRoute` is legal there, closing A1) and its
  `PgHostEvents` drain emits the SAME `{Ref, join|leave, Group, Pids}` wire, so
  the verb + classify stay world-agnostic. This whole unit is more cohesive
  landed together on the D3 tier than churning the ~7 pg-host test call sites
  twice.

## Phase D -- tiers

Every D-phase spec carries the init handshake (`05` "The init
handshake"): a supervised spawn blocks on init ack/typed-failure --
no tier ships fire-and-forget spawn.

- **D1 (CP) Async tier.** `ProcessSpec::async_task`, task-is-pid,
  `reply_via`, spawn/exit plumbing. The capability-parity workhorse.
  [M]
  STATUS 2026-07-12: LANDED. `ProcessSpec::async_task` (host-runtime
  `process_tier`) spawns a tokio task that IS a pid over the C1
  gen_server bridge shape (a `TaskBridge` RustProcess forwarding mailbox
  terms; `AsyncCtx::recv` classifies into `Delivery`). Replies go off-Env
  via `ReplyTo::reply_via` + a new `ReplyHost` trait (messaging names it,
  `Node` implements it -- the C4 `ImportHost` inversion, so messaging
  gains no runtime edge; the `Node` route matches `reply_gen_call`'s
  alias-vs-pid split). Init handshake (P3): the SpawnChildRequest factory
  returns the pid immediately and a caller-side `AckLatch` carries init
  success back to `Node::spawn_process`, which blocks under the init
  timeout (default infinity); ack fires at first recv / `ctx.ready()` /
  completion; Err/panic-before-ack is a typed `InitFailed`, a finite
  timeout is `InitTimeout` (pid killed). Exit contract (P1/P5): the
  closure's `Result` IS the exit reason via `HostOp::TerminateLocal`
  (Ok -> normal, Err -> that reason, panic -> `{rust_panic, Msg}` caught
  at the drive boundary); a trapping peer reads `Delivery::Exit`. Name is
  registered for addressability. `ExitReasonExt` adds `shutdown`/`stop`
  onto the existing `ExitReason`. Tests: reply_via round trip, the full
  init matrix, a trapping-peer linked-exit observation.
- **D2 Thread tier.** `ProcessSpec::thread` on a bounded pool with a
  hard ceiling + spawn backpressure (correctness bound); the blocking
  twins get their canonical consumer. [S-M]
  STATUS 2026-07-12: LANDED. `ProcessSpec::thread` spawns a named OS
  thread on D1's handshake + exit plumbing; `ThreadCtx` blocks on
  `recv()` / `recv_timeout()` (the thread-tier receive-timeout idiom --
  no `recv_for` verb). The bounded `ThreadTierPool` (P6): semaphore
  permits, one per process, hard ceiling (programmatic, default 128;
  `HeadlessVm::spawn_with_thread_ceiling` overrides -- the `dream.toml`
  key stays a named residual for the config-validation increment); a
  permit is taken before the OS thread is created and returned on exit,
  and a spawn past the ceiling is a loud, immediate `PoolSaturated`. The
  `Node::*_blocking` call twins are the tier's canonical consumer. Tests:
  the blocking-recv reply_via round trip, the recv_timeout idiom, and
  pool saturation (ceiling 1 -> spawn ok / spawn `PoolSaturated` / exit
  frees the permit / spawn ok). RESIDUAL (P3, named): supervisor-tree
  integration of D-tier children (`Child::async_fn` in `SupervisorSpec`)
  is blocked on the `ChildFactory` signature not carrying the init-ack
  receiver -- a signature change, not improvised here. WATCH-POINT
  (exit-sweep find): `Node`'s only scheduler-mutating door is the
  child-spawn seam (no host_op sender), so the init-timeout kill rides
  a throwaway kill-factory; when the NEXT Node-driven lifecycle verb
  lands (a public exit/2, demonitor, ...), decide host_op-door-on-Node
  vs kill-factories deliberately instead of accreting.
- **D3 Fiber tier (experimental).** corosensei-as-trap-future, the
  `&mut Fiber` handle, pinning + the non-stealable flag (R5), generous
  default stacks + per-spec `stack_size` + debug red-zone probe, the
  suspend verbs binding to A5/A6/C3. COMPOSITION-PROVEN against the
  real scheduler (spikes/fiber-integration: five proofs green incl.
  under the arena flip, zero new seams) with four named work items:
  (1) THE decision -- the `!Send` coroutine vs the `Send`-typed trap
  slot (audited pinning-justified `unsafe impl Send` on a dedicated
  fiber-future newtype per the ADR-0021 carve-out, vs a second
  non-Send pinned slot on `Process`); (2) the fiber-future poll adds
  its own catch_unwind (`resume_completed_traps` has none -- shipped
  traps panic on tokio workers, fibers panic IN the poll); (3) timing
  note: the body first runs at the first poll, one+ slots after
  install (R3 charges pre-first-suspend compute there); (4) tests keep
  a co-runner sibling alive. Fiber spawn passes the SHIPPED
  `SpawnOpts.message_queue_data_off_heap` (the `03` tier contract
  needs no new mechanism). Ships at experimental stability; the spike
  artifacts (`spikes/fiber-corosensei`, `spikes/fiber-integration`)
  are its regression seeds. NOT on the acceptance critical path
  (element 8 is non-gating). [L]
  STATUS 2026-07-12 (incs 1-5 LANDED): the crate core (channel/
  FiberFuture/registry, THE audited `unsafe impl Send`), the scheduler
  poll integration (`poll_fiber_trap` + the ambient channel + the R5
  pin at both migration exits + ADR 0033's mailbox-await arms), and the
  PUBLIC SURFACE (inc 5) all ship. Inc 5: the `&mut Fiber` handle with
  the receive verbs (`recv`/`try_recv`/`recv_for`/`recv_refs`/`sleep`)
  as per-verb channel shims; `FiberFuture::from_body` (confines
  corosensei, wraps a body + the init-ack/pre-ack-fault hooks);
  `ProcessSpec::fiber` + `stack_size`/`link_to_parent`/`trap_exit`; the
  fiber tier BAKED INTO every `Scheduler` at construction (bootstrap BIF
  + synthetic module) so `Node::spawn_process` works against any booted VM;
  the D1 `AckLatch` init handshake (ack at first recv / completion,
  Err/panic-before-ack -> InitFailed, finite timeout -> InitTimeout +
  kill) mirrored exactly; SDK re-exports (`Fiber`/`Deadline`/
  `FiberRecvTimeout`) + the ln guard extended. e2e proofs (7) incl. a
  fiber gen-loop serving `Delivery::Call` via `reply_via`, the init
  matrix, and the GC-roots invariant (an owned `Delivery` survives a
  suspend). ADJUDICATION (03's OWN sanctioned fallback, taken): the
  landed resume seam gives the coroutine body no process access, so an
  owned `Env<CanSuspend>` is inexpressible -- the receive verbs are
  per-verb shims and the VM-EFFECT surface (`send`/`call`/`eval`/
  monitor/timers/`self_pid`) is DEFERRED to a follow-up (a fiber
  SENDS/REPLIES today through a captured `Node`, the async/thread-tier
  idiom). Filed in `known-issues.md`. Residuals still owed on the tier:
  the `stack_size` red-zone debug probe, the pg D3 unit + the
  scatter-gather `call`/`call_nb` verbs the C7 riders gate on, and the
  event-driven fiber wake (known-issues busy-poll entry).

## Phase E -- assembly, observability, acceptance

- **E1 (CP) Assembly.** `dream.build.toml` + `dreamvm build` (thin
  generator, panic-abort refusal, lockfile, `build_info` stamp),
  runtime `verified_against` block + validation row, prebuilt-flavor
  posture doc. [M]
  STATUS 2026-07-12: LANDED. The `dream.build.toml` manifest parser +
  the `dreamvm build` thin generator (emits the bin crate's Cargo.toml
  pinning `dreamvm-cli ="=X.Y.Z"` + entries verbatim + the `main.rs`
  link lines + `register_build_info` stamp, resolves + commits the
  lockfile, hashes both, shells out to `cargo build --release`), the
  `panic = "abort"` refusal (generated profile pins unwind + a RUSTFLAGS
  scan), the process-wide build-info registry (`dreamvm-resources`) +
  `dreamvm:build_info/0` BIF, the runtime `dream.toml [native]
  verified_against` strict block + validation row, and ADR 0032. The
  CLI is now a `dreamvm_cli` library exposing `run()` behind a
  three-line binary shim (the generator's delegation seam; all 648 CLI
  tests pass unchanged). NAMED RESIDUALS: (a) a live end-to-end
  `dreamvm build` (a real cargo build of the generated crate) is gated
  on the pre-1.0 publish + registry access -- unsandboxable here; the
  generator-output golden tests (Cargo.toml + main.rs parsed back
  through toml/syn) stand in. (b) The C4 residual (a) daemon-boot
  `validate_registered_imports` call is NOT wired: `registered_imports()`
  is a LINK-TIME inventory, empty in the first-party daemon (which links
  no `#[import]` consumer), so a boot call would iterate an empty set --
  the exact wrong-phase no-op that LOOKS wired the C4 STATUS warns
  against. It becomes real (and the phase provable) only in a build that
  links an `#[import]` consumer; the seam is `validate_registered_imports`
  + the daemon boot's post-code-load point, owed to the first such
  consumer. Reported, not wired blind. (c) The generated-Cargo.toml
  shape + `build_info` wire format were pinned by cargo/Elixir-facing
  precedent (spec left them open) -- flagged for review in ADR 0032.
- **E2 Tier-0 registry formalization.** LANDED 2026-07-11:
  interception as registry data (dreamvm-code-server
  `nif_interception.rs`) + collision-at-boot announce/record +
  `verified_against` drift warning (ADR 0025 decision 4 completed).
  Landed-shape notes: only an EXPLICIT `-vsn("x.y.z")` is
  range-checkable (an implicit vsn is an MD5 fingerprint -- no
  verdict, warn-not-fail, no false alarms); the registry covers the
  LOAD-TIME fake-ok set only (the MFA dispatch gates and jiffy's
  BIF-level interception are different mechanisms, deliberately not
  folded). E3 breadcrumb: `native_info` must be reachable from a
  layer that can read dreamvm-code-server (L5+) -- an L6-BIF-only
  home cannot; plan the surface's home accordingly. [S]
- **E3 Observability surfaces.** `process_info` native contract
  (`undefined` current_function), `dreamvm:native_info/0,1`,
  `#[derive(Inspect)]` + sentinels, `dreamvm:blocking_pool_info/0`,
  crashdump enrichment (backtrace + state + build_info); the
  proc_lib-shaped logger crash report for native abnormal exits;
  VERIFY + claim `erlang:trace/3` send/receive on native pids + the
  `:sys.trace`-style Delivery log hook (`08`). PLUS (owner question,
  2026-07-11): the RUST-FACING introspection twin -- typed, DIRECT
  reads of the BEAM side from Rust (`process_info`-shaped queries,
  system/memory stats, `registered()`, `nodes()`, ets info) with NO
  eval hop: `Env` contexts read on-scheduler; off-VM callers ride the
  ADR-0015 `SubstrateQuery` authoritative-read channel (existing
  seam, typed surface only). Honesty rule: cross-process
  `process_info` is scheduler-owned state (OTP itself traps for it),
  so the off-VM form is a stated query round-trip, never a racy raw
  read. A7 implementation
  note: production throttles the feature-drain block (dist/hostops/
  rust-hosts/substrate) to every 64th slot, so the R3 DriveLedger's
  per-type wall is SAMPLED, not continuous -- fine for a watchdog;
  `native_info` presentation must not imply continuous timing. C4
  breadcrumb: `dreamvm:native_info` must AGGREGATE two read seams --
  the code server's `observed_nif_interceptions()` (registry.rs) AND
  `dreamvm_nif::imports::dangling_imports()` (the stale-imports
  table); the latter is not discoverable from the code-server side.
  [M]
  STATUS 2026-07-12: PARTIAL (4 surfaces landed, 4 residual).
  LANDED: (1) `process_info` native contract -- native homes now carry
  `initial_call = {dreamvm_native, TypeName, 0}` stamped at
  `install_rust_host` (the single scheduler-side funnel; TypeName =
  gen_server / supervisor / async / thread / fiber + the system-host
  roles). Every other field already answered without error for a native
  pid (`current_function => undefined`, `dictionary => []` are the
  documented sentinels), so the no-field-errors RULE holds by
  construction. (2) `build_info` in the crash dump -- `CrashDump` carries
  a `BuildInfoSection`, populated at the daemon capture tier (layer 9,
  where the layer-5 registry is reachable), flowing into the CBOR dump +
  `dream crashdump` JSON view (not the fixed OTP viewer text schema, which
  has no `=` slot for a DREAM-native section). (3) `erlang:trace/3` SEND
  on native pids -- VERIFIED + CLAIMED (target-agnostic; the send hook is
  on the sender's `send` op before the shared `deliver_send`). (4)
  `dreamvm:blocking_pool_info/0` -- the acceptance-demo cancellation
  surface: `in_flight` is a REAL derived scan
  (`ProcessTable::pending_trap_count`); `pool_size => unknown` honestly
  (no configured/tracked blocking-pool cap yet).
  RESIDUAL (named, not stubbed): (a) `dreamvm:native_info/0,1` -- the full
  shape (per-pid enumeration via the scheduler's `rust_hosts` registry;
  the `home => scheduler | host_runtime` + per-process `crate`/`resources`
  fields; the two-source aggregation of `observed_nif_interceptions()` +
  `dangling_imports()`) needs the L7 interp home (see the layering-home
  note below) and a richer per-process native descriptor than the
  `initial_call` stamp. (b) The RUST-FACING introspection twin -- the
  seams exist (`Env::whereis`/`monitor_nodes` on-scheduler in
  `dreamvm-bif-traits`; the `SubstrateQuery` channel off-VM in
  `dreamvm-node-substrate`); owed work is the SDK re-export surface +
  prelude + guard + the typed process_info/ets/nodes `SubstrateQuery`
  variants (only `IsProcessAlive`/`Whereis`/rendered `BreakInfo` exist).
  (c) `erlang:trace/3` RECEIVE on native pids + the `:sys.trace` Delivery
  log hook -- filed in `known-issues.md` (the recv event fires only from
  the interp's `op_remove_message`; native receivers need an
  `emit_recv_event` marshalled from the scheduler-thread drive path, since
  the async/thread tiers recv off-thread). (d) the stitched cross-language
  crash trace (tier 1) stays greenfield (no boundary-marker term yet).
  E3-COMPLETION LANDED the rest of (a)+(b)+the Inspect half of (d):
  `dreamvm:native_info/0,1` on the interp-L7 home (the full 08 shape +
  bounded enumeration + the two-source dangling-imports aggregation); the
  Rust-facing introspection twin (Env on-scheduler verbs + typed
  SubstrateQuery variants + the SDK `introspection` module); and
  `#[derive(Inspect)]` + the render path (`TypedGenServer::inspect_state` +
  `TypedAdapter::handle_sys(GetState)` -> `{ok, Inspect-map}`, so
  `sys:get_state` returns the rendered state). NAMED RESIDUALS (in
  `known-issues.md`): the `dreamvm_native:get_state/1` DREAM-native verb (the
  `'$busy'`-softening client trap BIF -- transport landed, wrapper is a
  bounded follow-up); the FIBER render arm (STOP-reported: not expressible on
  the landed D3 no-process-access resume seam per ADR-0033 Decision 2);
  `inspect_state`'s one-line manual opt-in (stable Rust cannot auto-detect
  `Inspect` at the generic render site).
  LAYERING-HOME PROPOSAL (the flagged E2 review item): `dreamvm-bif-erlang`
  is L6 and can reach `dreamvm-nif` (L5, `dangling_imports`) +
  `dreamvm-resources` (L5, `build_info`/`resource_info`) downward, but NOT
  `dreamvm-code-server` (L7, `observed_nif_interceptions`) nor
  `dreamvm-sched` (L7, `rust_hosts` enumeration) upward. So the parts of
  `native_info/*` that need L7 data must be homed as interpreter-level
  runtime-BIF interceptions in `dreamvm-interp` (L7), exactly where
  `dispatch/runtime_system_info.rs` already implements `erlang:system_info/1`
  over code-server + scheduler snapshots. `resource_info`/`build_info`/
  `blocking_pool_info` stay in `dreamvm-bif-erlang` (L6) -- they need only
  L5/L6 data. This split mirrors the existing system_info precedent; no new
  crate, no layer violation.
- **E4 `mix dream.build` sugar** -- after the wrapper pattern is proven
  twice. [S]
- **E6 The lint pack** (`13-lints.md`): the Tier-A syn-based scanner
  in `dreamvm build`/`dreamvm lint` + the initial DVM-L0xx catalog +
  `--explain` pages; warn-by-default, `--deny-lints` for CI. The
  Tier-B Dylint pack follows on false-positive pressure. [S-M]
- **E7 Embedded mode** (`14-embedding.md`): promote the headless-VM
  mechanics to `Dream::start`/`DreamConfig`/`stop` (boot profiles,
  the two runtime-ownership modes, panic=unwind boot check,
  one-instance rule), feature-gate documentation, a gateway-shaped
  example under test. Mostly API commitment + docs over existing
  machinery. [M]
  STATUS 2026-07-12: LANDED (rung 1). Dream/DreamConfig/BootError in
  dreamvm-host-runtime (crate home layering-derived: Dream needs
  HeadlessVm+Node (L8), and dreamvm-cli's lib sets a global allocator
  14-embedding forbids imposing -- the scope doc records the
  derivation); the 14-embedding `dreamvm::Dream` spelling resolves
  via the SDK (dreamvm_native::embed + prelude). DreamConfig::
  headless() + tokio_handle + thread_ceiling; both runtime-ownership
  modes proven end-to-end; panic=abort refused via cfg!(panic) (the
  embedder-compiled-binary mechanism; E1's RUSTFLAGS scan is the
  generator's); start/stop leak-proof (bounded wait-for-count);
  second concurrent start refused then permitted after stop. NAMED
  RESIDUALS (no-fake rule): DreamConfig::node() (cluster citizen)
  rides dist-in-headless -- the promoted seam is headless-only;
  .schedulers(n) rides the R6 multi-scheduler serving path; the
  spec's DUAL idle-cost measurement (headless vs full-stdlib) rides
  the node() profile (the contract itself -- no allocator takeover,
  park-when-idle -- is honored structurally).

- **E3b Surface inventory + tier enforcement.** The delivery mechanism
  for acceptance gate 4: ONE reference page listing every `dreamvm:*`
  export + `dreamvm-native` public item with its stability tier
  (experimental/candidate/stable) and owning subsystem -- the compat
  matrix pointed inward -- plus the Rust-side enforcement convention
  (sealed traits / `#[non_exhaustive]` markers carrying `stability:`
  doc tags for the internal tier). Without this, the tier gate has no
  artifact. [S]
  STATUS 2026-07-12: LANDED. `16-surface-inventory.md` -- 8 BEAM verbs, 83
  SDK items across 9 modules, every one tiered and every one in the prelude.
  (The gate earned its keep on contact: the C6 lane's `config` module reached
  the SDK because the inventory refused to render a surface `lib.rs` did not
  export -- E3b's first catch, landed by that lane.)
  GENERATED, not hand-written: `cargo xtask surface-inventory` renders it
  from the `#[bif]` attributes + their new `stability:` doc tags, the
  interp's new `INTERCEPTS` const (now the single source of truth that
  `runtime_bif_may_intercept` itself answers from), and the SDK's re-export
  tree; without `--write` it verifies the committed page instead. Wired into
  `just gate` + preflight beside check-compat-matrix. It bites three ways
  (all probed): an untagged first-party verb / SDK module fails the check, a
  drifted page fails it, and a prelude that is not the union fails it. A
  registry oracle cross-checks the scan against the BIF registries xtask
  links, so a verb cannot evade the tier gate by evading the parse.
  THE PRELUDE LAW IS ENFORCED, not recorded: the prelude must be exactly the
  union of the tiered modules, checked both directions (an exported item the
  prelude omits = unreachable surface; a prelude name no module exports = a
  name with no tier and no owner). A generator can only render what `lib.rs`
  exports, so unexported surface is invisible to it -- which is precisely the
  gap the inventory must catch, and a per-item "in prelude?" column would
  merely have noted it. It immediately found 8 real gaps (below), which is
  the argument for the law.
  THE 8 PRELUDE GAPS IT FOUND, each verified against the tree, not trusted:
  KEPT 7 as genuinely author-facing -- `Node` (the C3 typed door; the SDK's
  own author_surface test said "the prelude's `Node`" while `Node` was not in
  it), `CallError`/`EvalError`/`SendError`/`SpawnError` (returned by Node's
  public methods, so an author must name them to handle a Result),
  `OffHeapTerm` (`classify` -- already in the prelude -- TAKES one, and
  `Delivery`'s Exit/Down variants carry one as a public field),
  `ImportInfraError` (the payload of `ImportError::Eval`). DROPPED 1:
  `ImportTargetStatus` is what an import-validation ORACLE returns, and
  `validate_registered_imports`'s doc says the caller supplying that oracle
  owns the code server -- the boot layer, never an author. The SDK never
  re-exported that function, so the type had no author-facing consumer: dead
  surface, deleted rather than blessed.
  BUILD_INFO RETIERED candidate -> experimental: ADR 0032 records its wire
  format as pinned by E1 as cargo/Elixir-facing precedent where the design
  chapter left it open, and "pre-1.0 and revisable". A format under review is
  not a settled shape.
  TIER VOCABULARY: gate 4's `experimental` / `candidate` / `stable` PLUS
  `internal` -- `dreamvm_dist:connect_node/1` and
  `dream_internal:emit_log_event/1` are VM plumbing behind OTP-shaped
  surrogates, and an honest fourth tier beats forcing them into an
  author-facing one they do not hold. Nothing holds `stable` (pre-1.0,
  unshipped), and the page says so.
  ADR 0007 COLLISION -- RESOLVED, NOT SWEPT. **This increment DELIBERATELY
  DEVIATES from its own text above: `#[non_exhaustive]` is NOT added. Do not
  "fix" this.** ADR 0007 puts API hardening in the 1.0 sweep, pre-1.0 DREAM
  has no backcompat obligation to harden against, and `Delivery` already
  records the same choice -- so it would buy nothing and cost every author a
  wildcard arm. The enforcement convention is therefore SEALED TRAITS +
  `#[doc(hidden)]` + `stability:` TAGS (the tags now machine-checked), with
  sealing applied only where a downstream impl is genuinely nonsense.
  Sealing audit: `Pole` /
  `IsSuspendable` were ALREADY sealed (the closed pole set); `ExitReasonExt`
  is newly sealed (sugar over one concrete type, never consumed
  generically). Every other author-facing trait -- Encode, Decode, DecodeRef,
  Inspect, Request, TypedGenServer, GenServer, Resource, ChildFactory,
  IntoDest -- is one you are MEANT to implement, and stays open.
  NOT LISTED (no-fake rule): `dreamvm_native:get_state/1` is specified in
  `08-observability.md` and named by the SDK's Inspect docs but is NOT
  shipped (a named residual in `known-issues.md`: the transport landed, the
  `'$busy'`-softening client verb is owed). Listing it would be a
  fabrication.
  GENERATE-DON'T-HAND-MAINTAIN, a reason discovered the hard way: when
  the slot was reset mid-increment and the work recovered by
  cherry-pick, the ONLY merge conflict was in the generated page --
  and it resolved by REGENERATION, not by hand-merging. A generated
  artifact cannot conflict in a way that requires judgment; it is
  re-derived from the tree. That is an argument for generation beyond
  drift-prevention.

- **E5 (CP) Tokenboard + the port guide + the acceptance run.**
  Staged: seams on one node first, then 3-node + survival beats. The
  port guide is validated by porting the demo's own crate. [M-L]

## Phase F -- stretch (post-acceptance; v0.8/v0.9 boundary)

**Status: BUILT, with two named carve-outs.** The semantics turned out to
need pinning against the tree before the code could be right, and the
pinning changed the shape of both increments. The pins live in
`05-lifecycle.md` ("What F1 actually established" + "Native memory");
this is the scoreboard.

- **F1 Hibernation + handoff.** SHIPPED: rung 2 (RAM reclaim) for the
  service tier -- `Hibernate` + `HibernateAfter` +
  `spawn_hibernating_gen_server`. Three findings reshaped the rest:
  (a) the BEAM half of a native hibernate is a measured NO-OP (a native
  pid's messages are off-heap, so its heap holds zero cells) -- a native
  hibernate is entirely about the RUST state; (b) rung 1 (same-VM
  rebalance) is a FIBER-only problem, since a service-tier process is a
  tokio task that work-stealing already rebalances; (c) hibernate is
  UNREPRESENTABLE for the fiber tier as fibers are shaped today -- a live
  coroutine stack cannot be reduced to a continuation, so `sync_mobile`
  (state-in/state-out) is the honest shape, and it is a fiber-crate
  change. CARVE-OUTS: the callback-returned `hibernate` ACTION needs a
  `Timeout::Hibernate` variant in `erly-genserver-core` (erly's call, one
  additive variant); rung 3 (cross-node handoff) is unbuilt and unchanged.
- **F2 Native memory budgets.** The real memory bug was not the budget:
  every native process LEAKED its BEAM-side heap without bound (no GC
  point on the native drive path + `on_heap` message copies). Fixed by
  forcing OTP's `off_heap` message residency at `spawn_rust_process`.
  `pool_size` became REAL (the daemon decides the offload ceiling and
  stamps it). `rust_memory` + `resources` are pinned as one question the
  VM CANNOT answer from outside -- the three attribution designs are
  costed in `05-lifecycle.md`, and the self-report from where the state
  lives is the one that fits. The `{memory_exceeded, Bytes}` budget kill
  is downstream of the tagging-allocator design, which needs its own ADR
  (global-allocator change; interacts with ADR 0028's jemalloc default)
  and a perf lane -- NOT shipped, and named as a dependency rather than a
  deferral.

## ADRs to cut

1. **v0.8 interop architecture** -- the tier model + two-home rule +
   typestate Env + author-facing surfaces (NativeOutcome internal).
   (Phase B/C entry.)
2. **Native selective receive** -- ref-only `recv_refs`, the naming
   reservation, the widen-later posture. (With A5.)
3. **Exit-interrupt narrowing** -- amends the documented dirty-cancel
   deviation with the poll-once rule. (With A2.)
4. **Native assembly + trust** -- manifest split, compiled-in-only,
   supply-chain v1 posture. (With E1.)
5. **Fiber tier** -- corosensei dependency, pinning, stack posture,
   experimental stability, the overflow-hardening ladder. (With D3.)

## Backlog + roadmap mapping

The backlog's v0.8 section replaces its placeholder with pointers to
these increments; the test-suite work already there stays (it is v0.8
scope but not this directory's). The horizon chapters keep their
existing homes: WASM guest tier (CONTINGENT cross-ref -> v0.9 ADR),
boot snapshot/serverless (CONTINGENT), AOT sidecars (v0.9), determinism
invariant note (one-pager, cheap).
