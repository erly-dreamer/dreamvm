# Open questions -- deliberately unresolved, each with its trigger

Not a wish list: every entry names the evidence that would activate it.
Items with no plausible trigger were rejected outright and live in the
design docs' "non-goals" instead.

Posture (owner directive, 2026-07-11): this runtime is built to the
best-possible design, not consumer-gated -- "no consumer yet" is not by
itself a reason to defer. Triggers below are therefore DESIGN-MERIT
triggers (evidence the design would be better with it, or that the
current answer is insufficient), not wait-for-a-user gates. Perf
remains sacrosanct; costume abstractions remain banned.

## Receive / messaging

- **Structural pattern matching in native receive.** `recv_refs` is
  ref-only by design; the widen path (a compiled term-shape matcher,
  still no user code in the inbox path) is verified additive, and the
  names `recv_matching`/`recv_pattern` are reserved for it.
  Trigger: a real consumer the stash + EEP-76 idioms cannot express
  without contortion. (Historical grounding, mined: BEAM's own
  mailbox-starvation lesson -- long predicate scans on busy mailboxes
  defeat the yield contract -- is exactly why the scan admits no
  user-authored predicates.)
- **Session-typed conversation layer.** The strongest external lesson
  (a BEAM-inspired Rust runtime lost 18 months to typed-channel
  deadlocks before landing typestate protocols). DREAM's gen_server-
  shaped idiom (server-side state machine; single call/reply via
  `Request`) reduces the exposure, so v0.8 does not build it.
  Trigger: multi-step native<->native protocols appearing in practice
  (the typestate-protocol shape is the known answer; design sketch
  preserved in this directory's history).
- **`#[term(untagged)]` overlap lint.** First-match ambiguity between
  structurally overlapping variants is documented; a derive-time lint
  is the fix. Trigger: the first real ambiguous-union bug report.

## Call flow

- **Pooled eval helpers (Rung 3).** Collapses eval's spawn surcharge
  for hot + suspending + not-a-server callees. Trigger: the eval bench
  number PLUS a consumer measured in that band. (Note: the process-row
  alias-pooling rejection does not forbid this -- fresh alias per call.)
- **Context-polymorphic import wrappers.** Whether `#[import]` also
  emits `Node`-context async + blocking wrappers so one declaration
  serves every tier. Sugar; decide when the first out-of-fiber import
  consumer appears.
- **STRICT reload-validation as default in releases.** Default is WARN
  (BEAM-faithful); strict mode exists. Trigger: field evidence that
  warn-mode stale imports bite in practice more than broken rolling
  deploys would.

## Fiber tier hardening

- **Per-fiber overflow kill (trap_handler).** Converts guard-page
  SIGSEGV into a controlled fiber-only exit -- the true fix for the one
  VM-fatal class the tier adds. Needs owned signal-handler wiring;
  unsafe; evidence-gated. Trigger: any real-workload overflow abort, or
  the tier's promotion from experimental. (Mechanism menu pre-derived
  in the archaeology for the adjacent watchdog problem: layered
  JIT/backedge cooperative checks + a signal-based escape valve --
  start from that trade-off analysis, not from scratch.)
- **Contract-drift telemetry for typed imports.** Aggregate decode
  failures per import site ("this reply shape mismatched N times since
  the last deploy") as the runtime early-warning face of `06`'s
  boot/reload validation. Cheap counter on an existing failure path.
  Trigger: the first field report of a silently-drifting import.
- **Process-exit observer seam.** A runtime hook on ANY process exit
  (distinct from per-pid monitors and the tracer): fleet-wide native
  exit telemetry without monitoring every pid. Trigger: an operator
  consumer; the crash-report path (E3) covers the abnormal-exit slice
  today.
- **Batch-aware Home-1 callback.** Pull N queued messages in one
  callback for high-throughput services (amortize the callback
  round-trip). Minor ergonomic; trigger: a measured Home-1 throughput
  consumer.
- **Fiber-tier promotion (experimental -> candidate).** Trigger: the
  overflow ladder holding under real workloads + the double-panic
  documentation proving sufficient + no soundness findings against the
  borrow law for one full increment cycle.
- **Default stack reservation number.** Generous-by-default is decided
  (idle RSS tracks touched depth, spike-verified); the exact default
  (512K? 1M? arch-dependent?) gets pinned by the D3 bench on real
  service workloads.

## Surfaces

- **The injected time source (virtual clock / deterministic sim).**
  B5 wanted `advance_ms` for the test facade and STOPPED correctly:
  the shipped time source is an ambient `dreamvm_timer::now_ms()`
  (process-global epoch, 15+ read sites across sched/process/interp),
  and a piecemeal `Scheduler::now()` field would under-deliver
  determinism (idle-park bounds, tokio time inside trap futures, and
  inet deadlines still read the OS clock) while committing the
  load-bearing seam. The seam is designed ONCE, with the
  deterministic-simulation time model (00-vision horizon): wheel +
  scheduler parks + tokio time + the Env time verbs, together.
  TRIGGER: the sim chapter opening, or a second consumer beyond the
  test facade needing injected time. Until then facade tests drive
  real short timers.
- **Counting-allocator `rust_memory`.** Upgrades `native_info`'s
  `unknown` to real per-process native bytes; costs an opt-in allocator
  build. Trigger: an operator need the crash-dump manifest + type-level
  resource counts cannot serve.
- **Freeze / inspect / REPLACE live native state** (`:sys.suspend` +
  `replace_state` over the suspend seam) -- the behaviours sweep's
  top-ranked new superpower: Rust has NO way to pause a running
  computation and swap its stack-local state from outside; DREAM's
  suspend-point machinery can. The READ half already ships
  (`Inspect`/get_state renders at a suspend point); suspend +
  replace_state are the write half of the same machinery, and
  `handle_sys` via the erly cores answers the common `:sys` set today.
  Adjudicated a REAL direction on design merit; sequenced after the
  fiber tier exists (it is the main beneficiary). Trigger: D3 landing.
- **Distributed demand-driven backpressure (typed gen_stage-over-dist).**
  Neither BEAM (gen_stage is untyped, library-level) nor Rust (bounded
  channels are node-local) offers a TYPED demand-driven stream across
  nodes; DREAM has the dist fabric + typed `Request`/`Delivery` +
  bounded ingress -- all the parts. A genuinely differentiated v0.9
  candidate; not v0.8 (the local story -- Rust bounded channels -- is
  already strong, and the design should ship before it grows a
  streams framework). Trigger: the v0.9 planning pass.
- **Active-mode sockets as Delivery** (`{active, N}` credit-delivery of
  framed socket data into the receive loop). The kernel sweep's
  strongest comparative row: BETTER fit for the mailbox-process model
  (one receive for data + control mail, framing + backpressure free),
  honestly EQUAL-to-WORSE on raw throughput vs the async tier's tokio
  idiom -- which is why it is not in the v0.8 core. Trigger: the first
  fiber-tier network consumer whose shape wants it (protocol servers
  reading framed messages), then design as `env.socket_active(sock, N)`
  feeding `Delivery`.
- **A thin `statem!` helper** (typed timer verbs with gen_statem's
  exact cancellation semantics + an on-enter hook -- NOT an engine).
  `12-coming-from-erlang.md` TENSION 2 carries the translation table;
  the helper packages its three hazard-prone rows. Trigger: real
  gen_statem ports hitting the timeout taxonomy in practice.
- **Sub-binary / bit-level decode targets.** Niche; the binary/iodata
  set covers idiomatic traffic. Trigger: a real bitstring-protocol
  consumer.
- **Rust process as supervisor of BEAM children.** Reachable through
  the erly supervisor core with no new seam capability. Trigger: a real
  consumer (until then, supervision of mixed trees roots on the BEAM
  side).
- **`#[migrate]`-style state upcasting.** Its real consumer turned out
  to be HANDOFF, not in-place reload: a cross-node handoff during a
  rolling deploy carries a state term across crate versions
  (`05-lifecycle.md`). The map-shaped tolerance convention is the v1
  answer; the typed upcast hook is designed WITH increment F1's
  cross-node rung. Trigger: the first handoff consumer whose state
  change field-tolerance cannot absorb.
- **Handoff forwarding tail.** v1 loses in-flight messages to the old
  pid exactly as OTP takeover does (BEAM-faithful). A bounded
  forwarding window is buildable if field evidence shows real apps
  bitten beyond what drain-before-yield covers. Trigger: that
  evidence.
- **Hibernate-for-RAM parity surface.** Whether the native
  `Hibernate` rung 2 should also be reachable via the BEAM-visible
  `erlang:hibernate`-adjacent tooling (so operators see one concept).
  Trigger: the first large idle native fleet.

## Horizon interlocks (owned elsewhere, tracked here)

- **WASM guest tier.** The sandboxed + epoch-preempted + in-place-
  swappable 4th mode; also the untrusted-plugin story and the honest
  answer to in-place native reload. v0.9-class, fresh ADR; that ADR
  must also reconcile the prototype-era "WASM dead" notes with the
  workspace's parked-not-declined posture (the workspace wins).
  Component-model async is still moving upstream -- another reason not
  to build early. The one obligation v0.8 carries: keep registration/
  dispatch tables runtime-insertable-shaped (they already are -- the
  Tier-0 registry and inventory land as data, not code). PRE-DERIVED
  for that ADR (mined, do not re-research): epoch interruption is
  default-TERMINAL (trap/unwind) -- a resumable per-slot yield needs
  the async-fiber + epoch-deadline combination with the trap outcome
  carrying the suspended execution; the plugin threat model is already
  cataloged (infinite loop -> epoch trap; memory bomb -> store cap;
  capability probe -> typed error + mandatory audit log; store
  flooding -> byte quota; OUTPUT BOMB -- marshaling crosses before any
  cap, invoke needs its own max-output budget; COMPILE-TIME attack --
  install needs its own budget; crash-loop plugin -> auto-disable
  after N traps); and its kill triggers are named (WIT-world churn
  twice within an LTS window; a default-config wasmtime sandbox
  escape; marshaling cost above the jiffy-class estimate).
- **Dev-mode native reload (dlopen, inner-loop only).** Named a
  non-goal for production; the MECHANICS are pre-derived so the
  eventual tool does not rediscover them as UB: NEVER unload old
  generations (old fn/drop/vtable pointers stay valid for in-flight
  values -- BEAM's two-version model in a dlopen coat);
  GENERATION-TAGGED resource downcasts (`TypeId` does NOT version with
  layout -- a gen-N resource downcast by gen-N+1 code is silent memory
  corruption; the fix is one integer compare yielding a
  `stale_resource` error); fingerprint (rustc + dreamvm + flag hash)
  mismatch REFUSES, never warns (the failure is UB later, not an error
  now); statics reset per generation (documented surprise). Shares the
  runtime-insertable-tables obligation -- a third consumer of that one
  requirement. Trigger: a real inner-loop demand after D3.
- **Capability profiles in the manifest.** Deliberately absent until
  something enforces them (the WASM tier is the natural enforcer).
  The code-side invariant that keeps this buildable -- no ambient
  authority outside `Env` -- is a standing review rule NOW.
- **Deterministic-sim awareness.** The tiers must not grow ambient
  wall-clock/randomness outside `Env`/substrate seams. Cheap standing
  rule; the sim harness itself is v0.9-era.

## Verification debts (small, named, not optional)

- Confirm from OTP source how trapping I/O BIFs behave under
  exit-interrupt, and correct the dirty-cancel deviation note's breadth
  if it over-claims (A2 carries this).
- The eval-cost bench number replaces the 1.5-2.5x estimate in
  `06-imports.md` (C3 carries this).
- observer_cli / recon smoke against a node full of native pids after
  E3 lands (the `undefined` current_function contract makes this
  boring; run it anyway).
- The 3-class error model round trip: verify `Exception`/`EvalError`
  PRESERVES the `error | exit | throw` class tag through eval, so
  native code catching a BEAM raise can match what `try/catch` would
  see. Emitting `throw` FROM Rust stays out (documented: native raises
  error/exit only). (C3/C4 carry this.)
- The improper-list decode path rejects (never truncates) -- derive
  test (B2 carries this).
- seq_trace token carry -- CHECKED (the fiber-integration spike):
  in-scheduler native sends already carry + bump the sender's token
  (the deliver path reads process flags), so fibers/specialists get
  causal tracing free; the tokenless SYSTEM routes (timer-fire,
  cross-scheduler timer ops) drop it by design. The remaining
  REQUIREMENT (C6/A3): the R1 off-VM alias-channel reply path must
  THREAD the caller's token or Node-caller replies lose trace
  continuity.
- Type-skeleton follow-ups (`spikes/type-skeleton`): (a) the
  real-carrier re-run is RETIRED -- the E4 carrier stress threaded an
  invariant `&mut`-shaped yield handle through the verbs and the full
  tribunal stayed green under both lifetime encodings (the
  owned-Delivery invariant is why; `03`); (b) the off-heap message
  backing is a RUNTIME invariant (the `message_queue_data` tier
  contract -- the shipped `SpawnOpts` field, per the fiber-integration
  check), not provable by the type matrix -- keep its runtime test;
  (c) the untagged-ambiguity property lives in the DERIVE -- B1's
  tests own it (the macro spike settled the Foreign question:
  enforcement is `Delivery` + exhaustiveness, no derive rule). The
  spike's pass/fail cases seed B1/B3's ui-test suite (trybuild note:
  pass-case bodies stay in uncalled fns).
