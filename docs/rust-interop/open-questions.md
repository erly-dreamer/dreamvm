# Open questions -- deliberately unresolved, each with its trigger

Not a wish list: every entry names the evidence that would activate it.
Items with no plausible trigger were rejected outright and live in the
design docs' "non-goals" instead.

## Receive / messaging

- **Structural pattern matching in native receive.** `recv_refs` is
  ref-only by design; the widen path (a compiled term-shape matcher,
  still no user code in the inbox path) is verified additive, and the
  names `recv_matching`/`recv_pattern` are reserved for it.
  Trigger: a real consumer the stash + EEP-76 idioms cannot express
  without contortion.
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
  the tier's promotion from experimental.
- **Fiber-tier promotion (experimental -> candidate).** Trigger: the
  overflow ladder holding under real workloads + the double-panic
  documentation proving sufficient + no soundness findings against the
  borrow law for one full increment cycle.
- **Default stack reservation number.** Generous-by-default is decided
  (idle RSS tracks touched depth, spike-verified); the exact default
  (512K? 1M? arch-dependent?) gets pinned by the D3 bench on real
  service workloads.

## Surfaces

- **Counting-allocator `rust_memory`.** Upgrades `native_info`'s
  `unknown` to real per-process native bytes; costs an opt-in allocator
  build. Trigger: an operator need the crash-dump manifest + type-level
  resource counts cannot serve.
- **Native coverage of `:sys` beyond get_state** (`replace_state`,
  `trace`, `handle_continue` analogs). Trigger: tooling that needs
  them; `handle_sys` via the erly cores already answers the common set.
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
  Tier-0 registry and inventory land as data, not code).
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
