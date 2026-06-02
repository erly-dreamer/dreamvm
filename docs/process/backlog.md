# DREAM backlog

The durable queue: decided-but-not-yet-done work that is **not** the
current focus. The rolling plan -- *Now* plus the immediately-next item --
lives in `plan.md`; this doc holds everything queued behind it.

Division of labour:

- **Per-crate engineering detail** lives in each crate's
  `docs/crates/<name>.md` *Deferred* / *Out of scope* section. This doc
  carries a one-line survey pointer per such item.
- **Cross-cutting work** lives here in full.
- **Genuine open questions** stay in `plan.md` *Open questions*; this
  doc is decided-not-done only.

**Grooming** rides chunk boundaries: close done (delete entries; the
git log is the canonical history), reclassify stale, promote ripe,
force the question on anything parked across multiple audits with no
movement and no trigger. Without that grooming this doc becomes a
graveyard.

## How items are classified

Per `docs/stewardship/scope-and-completeness.md`, an entry is either:

- **BEAM-compat bug** -- DREAM's observable behaviour diverges from
  C BEAM on a real `.beam` input. Real Erlang/Elixir/Gleam programs
  rely on the OTP behaviour; DREAM is wrong. **Must fix; "no
  internal consumer yet" does not clear the deferral bar.**
- **Performance gap** -- DREAM's *result* is BEAM-faithful; the
  *cost* differs from OTP. Per `performance-bar.md` + simplicity's
  premature-optimization guard, these wait for a profile or a Z4
  budget miss. Legitimate deferral.
- **Engineering blocker** -- a concrete dependency (upstream API
  drift, layer cycle, missing tooling, ambiguous OTP source).
  Legitimate deferral with a named blocker.
- **Milestone prep** -- scheduled work for the next milestone gate.
  Not deferred, just sequenced.

## BEAM-compat bugs (bounded)

Each is a "OTP returns X, DREAM returns Y" gap. A reasonable
`.beam` file from real OTP code would observe the divergence.
Bounded = single chunk of work, no substrate prerequisites.

## BEAM-compat bugs (substantial substrate)

Each is a real architecture chunk -- not blocked, just substantial.
Scope each before opening as a chunk; they need real per-crate
scope-doc updates.

- **`apply_fun` cannot park on closure-side receive.** HO BIFs
  (`lists:foldl/foldr/map/foreach/...`, `maps:fold/map/filter/...`,
  `ets:foldl/foldr`) invoke the user fun via `BifProcess::apply_
  fun`, which runs a recursive `dispatch_loop` on the Rust stack.
  When the closure parks on a receive, the inner loop returns
  `Wait*` and `apply_fun_inner` converts it to
  `apply_fun_interp_fault`. **Fix:** trap-and-resume around
  `apply_fun`. When the inner loop returns `Wait*`, the HO BIF
  body saves its iteration state (current acc + remaining list/
  iter), returns a typed `Trap` up through `dispatch_loop`, the
  scheduler parks the process; on wake, `dispatch_loop` re-invokes
  the HO BIF with the saved state. Substantial: needs a new
  iteration-state shape per HO BIF, a Trap variant carrying the
  state, and `apply_fun` lifecycle integration with the scheduler.

- **`apply_fun_inner` runs with `preemptible = false`.** Closure
  bodies cannot honour `should_yield` at the reduction boundary
  -- a long-running fun monopolises a slot. Reduction *counting*
  fires; only the *yield action* is suppressed. **Fix:** same
  substrate as `apply_fun` trap+resume above; the trap path makes
  preemption safe inside HO BIFs because the BIF's iteration
  state is the saved continuation.

- **`bs_get_integer2` Unaligned deferral.** Non-byte-aligned
  binary inputs raise `UnsupportedInstruction` rather than
  failing the match. Real Erlang code using bit-syntax on
  sub-byte boundaries fails. Pinned by the "bitstring deferred"
  comment in `dispatch/binary.rs`. **Fix:** bit-level binary
  representation in `dreamvm-term` (see scope doc *Deferred*).

- **`telemetry:{attach,attach_many,detach,execute/{2,3},list_
  handlers}` are no-op intercepts.** Phoenix's request-logging
  handler, channel metrics, bandit's connection counters all
  silently see no events. **Fix:** either drop the intercepts
  and require `apply_fun` trap+resume (so the OTP telemetry
  handler chain runs), or replicate the handler dispatch inside
  the BIF (read the handler ETS table, invoke each handler's
  fun via apply_fun -- but apply_fun park is the same gap).
  Most BEAM-faithful: drop intercepts + land trap+resume.

- **`logger:macro_log/{3,4,5}` short-circuit -- CLOSED.** Option
  (a) landed: native `logger:*` chain-bypassing BIFs dropped,
  `logger.beam` drives the full handler chain, `dream_log_handler`
  installed at daemon/test startup. Phase 4 follow-up test
  `phase4_user_handler_fires_on_log_call` green.


## Performance gaps (wait for profile / Z4 budget miss)

Result is BEAM-faithful; cost differs from OTP. Per
`performance-bar.md` + simplicity's premature-optimization guard.
Each names the trigger that promotes it.

- **`bs_init_writable` size hint dropped -> O(N^2) append.** Visible
  BEAM semantics still match -- result is the same binary. Trigger:
  Z4 perf-budget miss on `<<Acc/binary, X>>` workloads (Phoenix
  chunked encoder, ETF encode of large iolists, anything
  hot-looping writable optimisation). Fix needs a mutable binary
  repr in `dreamvm-term` (scope-doc Open Question) or a buffer-
  coalescing fast path in `BinaryBuilder`.

- **`cached_module_repr` uses `Mutex<HashMap>` keyed on
  byte-pointer.** Brief lookup hold, but every concurrent
  `Scheduler::new` serialises on it. Trigger: adding a third
  embedded fixture, or a profile showing contention in `cargo
  test`'s parallel harness. Fix: per-fixture `OnceLock<Arc<
  ModuleRepr>>`.

- **Iter-30's refresh does `Arc::clone(ctx.module_table)` on every
  dispatch entry.** O(1) atomic increment but per-slot. If slot
  count dominates over a long daemon (~10^9 slots), the atomic ops
  could be measurable. Defer until a profile points at it.

- **`prepare_apply2_dispatch` allocates owned strings on every call
  for `closure_mod_name` / `closure_fun_name`** (used only by
  `trace_dispatch`). Trace-disabled cold path pays dead allocs.
  `Cow<'_, str>` or lazy formatter. Defer until profiling shows it
  matters.

- **`user_drv.beam` cannot be IR-lowered** (opcode 139
  `bs_skip_utf8`). Phase 3 sidestepped by `{nouser, []}` in
  synthesised `init:get_arguments/0`. Real CLI tools (Elixir's
  `IO` user-driver path, `mix release`) would surface this.
  Trigger: a real consumer path. Fix: bs_skip_utf8 IR lowering.

## Internal cleanup (engineering blockers)

In-DREAM cleanup blocked on concrete dependencies.

- **`#[bif]` macro registry entries still hand-listed.** The macro
  now emits the per-arity `_shim` wrapper (the
  `BifFn = fn(&[Term]) -> Result<Term, Exception>` sibling) so each
  BIF no longer needs a hand-written shim. The remaining boilerplate
  is the static `BifEntry { module, function, arity, cost, func }`
  array entry. Closing this fully needs `inventory` / `linkme`
  collection so each `#[bif]` emits the registry entry inline and
  `BifTable::new` walks the distributed-slice rather than the static
  array. Promote when the maintenance pain re-surfaces (next big BIF
  add) or when the registry grows past ~300 entries.


- **`dreamvm-term::float_fmt` retirement is blocked by a layer
  cycle.** `Display for Term` routes through `float_fmt` in
  `dreamvm-term`; the erly-side renderer would need
  `dreamvm-term -> dreamvm-etf -> erly-io-lib`, a real cycle.
  `io:format` already uses the erly renderer (Phase 1 DoD met).
  Retiring float_fmt proper needs the `Display` impl moved up the
  layer stack first.

- **`prim_file:get_cwd/0` calls `std::env::current_dir()` directly**
  rather than `erly_file_host_core::fs_ops`, because `fs_ops::get_
  cwd` takes a `FileRoot` and the daemon has no sandbox. Clean fix
  is an erly-side `fs_ops::cwd_raw()` helper. Not on the boot-path
  critical path; route to erly when erly is open for changes.


- **External-fun closure-resolution: BIF priority + autoload paths
  still duplicated.** The entry-IP-by-(function, arity) lookup is
  now shared via `find_function_entry_ip` (one place). The remaining
  duplication: the BIF-priority dispatch (apply_fun_inner +
  prepare_apply2_dispatch only check `bif_table`; dispatch_call_fun_term
  also checks `process_bif_table` -- a latent gap for
  `apply(fun erlang:spawn/3, [M,F,A])`-shaped calls). Consolidating
  is structurally awkward because the three sites return different
  shapes (`Result<Term, Exception>` vs `Apply2Setup` vs internal
  state-mutation + `DispatchStep`). Worth a real chunk; defer until
  the ProcessBif divergence forces it.

- **Six BIF crates still hand-roll their shims (no `#[bif]`
  macro).** `dreamvm-bif-pg`, `dreamvm-bif-crypto`,
  `dreamvm-bif-asn1`, `dreamvm-bif-inet`, `dreamvm-bif-ssl`,
  `dreamvm-bif-file` define `fn shim_X(args)` + hand-written
  registries directly; they never went through ADR 0003's `#[bif]`
  authoring surface. ~48 hand-written shims total. Migrating to
  the macro is per-BIF (annotate, rename `fn X` <- `fn shim_X`'s
  user-fn target, drop the explicit shim) and the macro's
  shim/cost emission would absorb the rest. Worthwhile: it makes
  the BIF surface uniform across the workspace and gets the new
  authors a single mental model. Scope: ~1-2 sessions for the
  6 crates; coordinate with the inventory work above so the
  migration target is the final shape.

- **`Repr::Map` sorted-key invariant still convention-only.** The
  `Repr::Map(Vec<(Term, Term)>)` variant relies on every
  construction site emitting pairs already in OTP map-key order.
  No `Term::map_sorted(pairs) -> Term` constructor exists; raw
  `Repr::Map(unsorted_vec)` is constructable anywhere. Cross-ref:
  `docs/crates/dreamvm-term.md` Open Questions. The risk is a
  future construction site (a new BIF, an ETF decode path, a test
  fixture) emitting unsorted pairs and silently breaking
  `maps:get/2` lookups. Real BEAM-compat hazard; the cost is one
  small constructor + a deprecation sweep of raw construction.

## Known issues (latent)

Test infra glitches and design characteristics worth recording so
a cold pickup sees them.

- **`y_stack` latent slots are never freed pre-process-
  termination.** The y_top watermark refactor keeps slots above
  `y_top` in the underlying `Vec<Term>` so an inner-catch shrink
  followed by an outer-catch fire restores the pre-shrink values.
  GC roots include `y_stack[..max(y_top, max_catch_depth)]`, so
  latent slots may stay rooted for the life of a covering catch
  frame; once all such catches pop the slots are eligible but
  still NOT physically truncated until process termination. For
  typical processes this is bounded by the high-water Y-stack
  depth (small); for a long-running process that grows once and
  shrinks, the memory characteristic is "max-seen" not "current."
  Acceptable; flag for future cleanup if a profile shows it.

- **JIT y_stack runs on a separate model.** The interp's `y_top`
  watermark applies only to `ProcessImpl::y_stack`. The JIT's
  per-function execution carries its own `y_regs` / `y_len`
  pointer pair in `dreamvm-jit-cranelift::shims.rs`. The JIT path
  is per-function and does not currently support cross-catch
  unwinding from JIT-compiled code back into JIT-compiled code,
  so the same data-loss class doesn't apply -- but if the JIT ever
  grows that path, the watermark contract needs porting.

- **Bare-`ProcessTable::new` test paths have `export_lookup = None`.**
  The per-Scheduler `ExportRegistry` lives on `ProcessTable` via
  `set_export_lookup`, installed by `Scheduler::new`. Test paths
  that construct a `ProcessTable` directly (`dreamvm-process`'s own
  tests, `dreamvm-cli/cluster_cmd.rs`, distribution-side doctests
  + integration tests) leave `export_lookup` as `None`, so
  `erlang:function_exported/3` returns `false` for any non-builtin
  MFA in those tests even if the module is "loaded". Acceptable for
  now (those paths don't exercise `function_exported/3`), but a
  future test that does will trip the hidden default and look like
  a regression. If the spread grows, plumb a default
  `Arc<ExportRegistry>` into `ProcessTable::new`.

- **`#[bif]` macro `BifEntry` array entries still hand-listed.** The
  shim auto-emission landed this session; `BIF_REGISTRY` /
  `PROCESS_BIF_REGISTRY` entries themselves still need a hand-typed
  `BifEntry { module, function, arity, cost, func }` line per BIF.
  Closing that fully needs `inventory` / `linkme` collection (the
  macro emits `inventory::submit!` per BIF; `BifTable::new` walks
  the distributed-slice instead of the static array). Cross-ref
  the duplicate entry in *Internal cleanup* above.

## v0.5 milestone prep (Phase 6.2 / Phase 7 scheduled work)

Not deferred; scheduled for the milestone gate. These open as
their phase opens. Phase 6.1 closed (daemon endpoint bind +
`g1a_endpoint_listens_on_each_node` green).

### Phase 6.2 readiness

- **Crypto-BIF surface for TLS 1.3 (blocks HTTPS).** Phase 6.1
  closed the plain-HTTP daemon endpoint bind; HTTPS needs the OTP
  `ssl` application's start_link to succeed, which transitively
  pulls a much wider crypto surface than `dreamvm-bif-crypto`
  ships today. Required additions, with OTP citations:
  - **`crypto:supports/0`** (lib/crypto/src/crypto.erl:843) +
    **`crypto:supports/1`** (same file, line 889) -- discovery
    over `hashs | ciphers | macs | public_keys | curves | kems |
    rsa_opts`. Without these, `ssl:versions/0` -> 
    `tls_record:sufficient_crypto_support/1` returns `false` for
    every TLS version and the listener refuses to bind.
  - **AEAD ciphers** for TLS 1.3: AES-128-GCM, AES-256-GCM,
    ChaCha20-Poly1305 via `crypto:crypto_one_time_aead/{6,7}` and
    the init/update/final streaming variants
    (`crypto:crypto_init/4`, `crypto:crypto_update/2`,
    `crypto:crypto_final/1`).
  - **Key agreement**: ECDH on P-256 + X25519 via
    `crypto:generate_key/{2,3}` + `crypto:compute_key/4`.
  - **Signatures**: ECDSA via `crypto:sign/4` + `crypto:verify/5`
    (P-256 with SHA-256 / SHA-384 is the TLS 1.3 minimum).
  - **HKDF**: `crypto:hkdf_extract/3` + `crypto:hkdf_expand/3`
    (the TLS 1.3 key schedule).
  - **X.509 / public_key**: parse + verify cert chains.
    `public_key.beam` calls `pubkey_*` helpers which call into
    `crypto:*` -- likely a sibling sub-chunk after the crypto
    surface lands. Cert parsing alone is several BIFs in
    `public_key` plus `asn1rt_nif:*`.

  Scope guidance: split into 3-4 sessions (crypto:supports + AEAD
  first; ECDH/ECDSA/HKDF second; X.509/public_key third; G1b
  TLS-handshake assertion fourth). Each session migrates the
  added BIFs to the `#[bif]` macro (paired with the bif-crypto
  shim-migration in the Internal-cleanup queue). RustCrypto
  crates (`aes-gcm`, `chacha20poly1305`, `p256`, `x25519-dalek`,
  `ecdsa`, `hkdf`, `x509-parser`) cover the cipher / KEX /
  signature suite; `webpki` covers chain verification.

- **G1b live-endpoint assertions.** Four `#[ignore]`-d tests in
  `crates/dreamvm-acceptance/tests/cluster.rs` flip one at a
  time as the live-endpoint surface comes online (Phoenix.PubSub.
  PG2 broadcast, Presence diff, session-token handoff, rolling
  reload). All blocked on the Phase 6.2 crypto-BIF lift above
  (the harness's `tls_client::https_connect` cannot reach the
  acceptance app over TLS until the daemon's `ssl` app starts).

### Phase 7 prep

- **Cold-start benchmark harness for Z4 perf.** Z4 gates the tag
  on `<100ms cold start`. Spawn one `dreamvm-cli daemon`, time
  until the HTTPS endpoint accepts a connection, report the
  duration. Measure the release binary, not `cargo run`.

- **Z4 perf workload definition for `<=1.5x C BEAM`.** Per
  `~/projects/dreamvm-docs/roadmap/discussion.md`: Phoenix-stack
  workload. Counter + PubSub broadcast is one candidate;
  `n_clients * m_messages` synthetic is another. Decide before
  Z4 opens so the comparison is reproducible.

- **G2 smoke-persona scripts.** Phoenix dev adopting DREAM;
  embedded operator deploying a daemon; evaluator reading docs
  cold. Land the prompts before Z5 readiness walks.

- **Quality tail (task IDs from earlier task-list):** pg churn
  hardening (#59), K1 robustness follow-ups (#62), match-spec
  `==` loose-equality verify/fix (#64), pdict-through-HO-BIF
  visibility (#69), async-IO delivery hardening (#35).

- **Next bif-gap-sweep batch.** The bounded BEAM-compat bugs
  list above (`float_to_binary` family, `binary_to_integer`)
  is the immediate batch; re-run the sweep after they land to
  surface the next cliff.

## v0.6+ (out of v0.5 scope)

Genuine v0.6+ work per `docs/design/02-roadmap.md`. Named here so a
cold pickup knows it exists.

- **Tier 2 JIT + ThroughputPolicy.** Headline is functional; the
  LiveView workload is IO/latency-bound. Measure on Tier 1 /
  LatencyPolicy; revisit on a real miss.
- **X-register file scale** (NaN-boxing / tagged pointer rep) and
  **true multi-scheduler execution.** v0.5 is single-scheduler +
  K1 trapping; multi-core matters for the perf number, not the
  gate.
- `erlang:error/3` EEP-54 (stacktrace enrichment).
- Dist malformed-peer-reason validation (multi-tenant).
- Send-to-registered-port delivery.
- Remote-process stacktrace.
- `binary_to_term [safe]` (multi-tenant).
- Port serialization (V4_PORT_EXT).
- `phash2` for funs / resources.
- `Signal::Down` producer.
- `io:format` `~p` / `~g` + group-leader polish.
- **Multi-tenant hardening** per `~/projects/dreamvm-docs/multi-
  tenant-security/`: per-tenant resource limits, sandbox primitives,
  trust-model migration from per-crate-tier to runtime-enforced.

## Methodology / cross-session observations

Not work items; design lessons that should bias future decisions.

- **Intercept-shadows-real-code is a recurring design debt
  pattern.** Each new BIF intercept should declare its
  trigger-to-remove in the comment ("remove when math:* lands");
  each intercept-removal should measure that the boot stays green
  AFTER removal, not just before.

- **Intercepts can mask MISSING FIXTURES, not just substrate
  gaps.** Two cases this session were resolved this way: (1)
  dropping the `maps:fold/3` HO intercept surfaced what looked
  like a `gen_server:terminate/9` undef on the supervisor
  termination path, but the real cause was that
  `build_supervisor_vm` didn't preload `otp/maps.beam` -- the
  intercept hid the missing fixture. (2) The native logger BIFs
  hid the same gap for several OTP behaviour modules. **Rule:**
  before deferring an intercept removal as "blocked on
  substantial substrate work," try the removal against a test
  VM that has the OTP modules the intercept would otherwise
  call preloaded. Cheaper than profiling, often dispositive.

- **Parallel worktree dispatch needs a shared base commit.** Six
  worktree agents ran in parallel this session; each agent's
  worktree was forked from an outdated base (`1d78301`, which
  predated this session's backlog rewrite + Term::Drop work). Net
  effect: every cherry-pick into main hit a backlog.md conflict
  (six conflicts, all the same shape: agent had old backlog
  structure, HEAD had reorganised structure). Every cherry-pick
  also needed me to re-fix new `match X.0 {` partial-move sites
  the agent introduced. **For next parallel push:** rebase each
  worktree onto the current main HEAD before dispatching so the
  agents start from the same base as their target merge point.
  Run the Agent tool's `isolation: "worktree"` AFTER any
  refactor that touches many files is on main, not before.

- **Math agent went rogue.** The math:erf/erfc agent decided to
  `cd /home/devuser/projects/dreamvm` (main checkout) instead of
  its assigned worktree, landed its commit directly on main, and
  stashed the in-flight init_args agent's working-tree WIP to
  unblock its own build. Worked out (no lost work; clean commit),
  but the worktree-isolation contract is moot when agents
  unilaterally cd out of it. **Mitigation idea:** prompts should
  explicitly forbid `cd`-ing out of the worktree, OR the
  worktree should be set up with an env var the agent's prompt
  surfaces and re-checks before each Bash call.

- **Backlog grooming was happening in-place** (entries marked DONE
  but not deleted), turning the doc into a graveyard. Rule going
  forward: when an entry is done, delete it -- the git log is the
  history. This pass collapsed ~17 DONE-in-place entries.

- **"No internal consumer yet" is not a valid deferral reason for
  BEAM-compat behaviour.** Per `scope-and-completeness.md`: the
  audience is `.beam` files compiled by real Erlang / Elixir /
  Gleam, not DREAM's own roadmap. Watch for this anti-pattern
  reappearing.

## Standing background threads

Ongoing context for a cold pickup; each awaits a forcing function.

- **Phase 3-5 empirical loop.** The probe at
  `crates/dreamvm/tests/phase{3,4,5}_*_boot.rs` drives the OTP /
  Elixir / Phoenix application tree. Phase 5 closed on the regular
  gate. Phase 6 probe (G1b) is the next.

- **Erly drift watch.** `../erly` changes under us; build breaks on
  upstream API drift are expected -- accommodate minimally on the
  dreamvm side, do not fix erly, route genuine erly concerns to
  the erly workspace.

- **North star (post-v0.5).** Pure-Rust single-binary DREAM =
  erly's OTP-service hosts (on the `NodeSubstrate` seam) + DREAM's
  VM substrate. The Rust OTP services
  (supervisor / gen_server / `application_controller`) converge
  into erly over time. See ADR 0011, `docs/stewardship/
  erly-boundary.md`, `docs/crates/dreamvm-node-substrate.md`.
