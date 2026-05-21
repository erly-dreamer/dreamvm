# rizer plan

The rolling-resolution plan. Detail decreases with distance from
*Now*. Past items are pruned; the doc is forward-looking.

Target: <=250 lines. Far-term sections stay short by design --
detail in *Eventually* is a smell. The budget guards against
dumping-ground use; losing genuinely useful detail to make a
number is the wrong trade.

See `loop.md` for how to update this file.

## Update protocol

- *Now* is **only** in-progress work plus the immediately-next
  item. Not a running history of the phase. Once a chunk reaches
  DoD, its narrative moves to *Last completed*.
- *Last completed* is **capped at one item** and overwritten
  on each chunk completion -- not appended to. The git log is
  the canonical history; this section is just the most-recent
  hand-off for an agent picking up cold.
- A "chunk" is the DoD-reaching unit, not the commit -- a
  buildout that ships across buildout + review-fix +
  status-flip commits is one chunk; replace *Last completed*
  when the chunk lands, not after each commit within it.
- Items move *into* *Now* from *Up next* when work begins.
- *Recent discoveries* gets distilled and emptied at each loop
  step. A non-empty discoveries section after a commit means the
  loop was not followed.
- *Eventually* mostly points at the roadmap; do not duplicate
  the roadmap here.
- Per-crate detail belongs in `docs/crates/<name>.md`; this doc
  names work-units and cross-references the scope docs.

## Now

No item is pulled into *Now*. The BIF-codec consolidation thread is fully
closed (chunks 1 + 2a + 2b -- see *Last completed*). Next is a maintainer
decision. Candidates:

- **`rizer-cover-report`** (pullable now; closes the coverage story --
  renders a `CoverageSnapshot` to lcov/cobertura/coveralls/HTML, now that
  branch coverage emits real labels/lines).
- Up-next wishlist items below (anchor-backed destructive-verb wrapper;
  `supervisor:start_child/2`).
- Other parked threads (Elixir-AST tier is complete; phase-9.5 deferrals;
  multi-OTP CI matrix; serde adoption remainder).

## Last completed

**BIF-codec ETF decode-helper consolidation.** Eliminated the verbatim
duplication the broad audit flagged. Added canonical, error-agnostic
helpers to `rizer-etf::term_shape` (`expect_atom`/`expect_bool`/
`expect_nonneg_integer`/`expect_list_ref`/`expect_tuple_ref`/`expect_pid`/
`decode_string`, returning `Result<T, TermDescription>`), with 26 unit
tests. Swept the 3 crates that hand-rolled identical named copies
(`rizer-app-runtime`, `rizer-system-info`, `rizer-process-info`): their
local helpers are now thin wrappers delegating to the canonical ones and
mapping the `TermDescription` to each crate's error (call sites unchanged;
the real logic lives once). **Fixed a real defect**: system-info's
`decode_string` silently skipped invalid codepoints (lossy truncation) and
mishandled `Nil` -- the strict canonical fixes both. Crate-specific helpers
left local (signed-i64 `expect_integer`, u32-narrowing `expect_nonneg_u32`,
`expect_atom_str`). Recurrence vector closed: AGENTS.md/CLAUDE.md pitfall
entry steers new BIF-codec crates to the shared helpers from day one. Two
fresh-eyes reviews (the rizer-etf helpers; the audit itself); chunk-1 nits
fixed (decode_string now also rejects improper charlists; doc/test
hardening). Rode along: three small audit follow-ups (boot-script
`Mfa`->`ApplyMfa`; process-info `MonitorTarget` doc note; the elixir-spec
oracle's annotated-argument fixture coverage).

Chunk 2b (the 7 inline-matching codec crates) is also done. A defect-hunt
audit found the system-info lossy-decode bug class does **not** recur
anywhere -- a clean result. Only real work: migrated `rizer-port-info`'s 4
exact-copy `require_*` helpers to the canonical ones, and tightened the 3
charlist-only decoders (`code`/`port-info`/`file`) to reject improper
charlists (matching the canonical `decode_string`'s strictness, per the
fail-loud discipline). The other 5 crates (`supervisor`/`sys`/`net-kernel`
+ the non-charlist paths in code/file) and cosmetic-only `pg` were left
untouched -- strict + domain-specific, no real duplication to remove.

## Up next

**Genuinely deferred wishlist follow-ups.** Two items earn
their own consumer-driven triggers:

- **Anchor-backed safe-destructive-verb wrapper.** The
  destructive verbs (`suspend`, `terminate_child`, `purge`)
  have no built-in dead-man's-switch -- if the caller dies
  the peer stays in the half-mutated state. The `rizer-anchor`
  linked-anchor pattern is the missing piece; candidate scope
  on `rizer-anchor` or as a sibling crate.
- **`supervisor:start_child/2`.** The one un-shipped
  supervisor mutating verb. Trigger: typed `ChildSpec`
  decoding earns its place (a consumer profile that
  pattern-matches spec fields rather than passing raw `Term`).

(The previous "eprof/fprof test re-enable" entry is closed
-- the `set_default_gleader` fix re-enabled all four tests
this loop. See *Last completed*.)

### Other active threads (parked behind the buildout)

- **Phase 9.5 sequence.** Nine ADR-0017 BIF-query pairs +
  three lifecycle wrappers shipped. Two BIFs deferred with
  documented unblock triggers (`supervisor:which_child/2` --
  OTP-28+ only; `net_kernel:nodes_info/0` -- opaque internal
  record). `rizer-crashdump-trigger` parked on peer-crashdump-
  channel design conversation.
- **Multi-OTP fixture infrastructure + CI matrix.** Shared
  helpers landed; adoption opt-in per crate via `--otp <vsn>`
  pattern in `docs/stewardship/multi-otp-fixtures.md`. Drift
  findings accumulated across edoc, behaviours, supervisor,
  exdoc. The deferred multi-version CI matrix (needs
  `.github/workflows/matrix.yml`, a `just preflight-matrix`
  recipe, a per-version `oracles/fixture-compile/` oracle) is
  likely to be promoted by the foundation buildout itself.
- **Serde adoption (ADR 0014).** Shipped on rizer-symbols,
  rizer-crashdump, rizer-etf, rizer-trace-events, plus
  fprof's siblings. Remaining candidates wait for a non-test
  consumer.
- **`rizer-project-probe/gleam_demo` third-party drift.**
  Committed `build/packages/glisten` uses `list.range/2`
  which no longer exists in `gleam_stdlib`; filtered out by
  `check-fixtures-compile` today. Needs an upstream-version-
  pinned regeneration pass eventually. Not blocking.

## Recent discoveries

(empty -- the Elixir-AST pair's findings are routed: the `@macrocallback`
debug-info encoding is in `docs/upstream-footguns.md`. The
`rizer-eprof-live::realotp manual_named_profiling_observes_workload`
flake is resolved -- root-caused to a dead workload generator, not a
quiet window: the test drove activity over a second Rust-side dist
connection, and a freshly-booted peer clean-closes its first user
connection during net_kernel's early-life setup window often enough
(~15%) to kill the generator before the profiling window opened,
yielding `nothing_to_analyze`. Fixed by generating the workload
peer-side via the boot `-eval`. The investigation also surfaced a
real harness bug: `OtpFixture::wait_for_registered_name` returned
`false` on the first `undefined` lookup instead of waiting through it,
so it never actually waited for a slow `-eval` registration; now fixed
to retry until the budget is spent.

The `rizer-explorer` verb-walk realotp test is un-ignored: its
"remote node disconnected" flake was misdiagnosed as a readiness-gating
problem -- the real causes were same-local-node-name reconnects across
its 17 in-process subcommands (net_kernel teardown race) and a ~5%
post-handshake transient; fixed test-side with unique `--name` per
connecting invocation plus transient-retry.

`rizer-rpc` no longer synthesises identical `<node.0.0>` pids and
reset reference counters across `Rpc`s -- each `Rpc` now claims a unique
incarnation slice (unique `self_pid`, non-colliding reference
namespace), matching OTP's per-incarnation pid/ref uniqueness. This was
a real modelling shortcut, not just cosmetic.

The `rizer-cover-live` cluster form-patch tests' 60-120s stall is
fixed and the four cluster tests are un-`#[ignore]`d (full suite 8/8,
~20-25s). Root cause (confirmed against OTP `net_kernel` `accept_pending`):
the pool connector reconnected under one local node name per peer, so a
reconnect to a peer still holding our prior `up` connection landed in
`up_pending` limbo (handshake OK, never serviced/ticked) until the peer's
own net_ticktime (~60s) evicted the stale entry; the pool marked that
dead-on-arrival connection `Up` and the first RPC ate net_ticktime. Fix:
the connector `health_check`s each connection before returning it (rejects
a dead one in microseconds so the pool retries fresh), and
`Pool::with_connector`'s contract now documents that connectors must
return a live connection. Detail in `docs/crates/rizer-cover-live.md`
Open question 0.

The 11 phase-9.5 BIF `-live` wrappers now expose a configurable per-call
RPC timeout (`set_rpc_timeout` / `rpc_timeout`, default still 5s) -- a
production-toolbox completeness gap (tool builders could not tune it) and
the reason the `rpc_timeout_surfaces_on_no_reply` tests were `#[ignore]`d
as slow. With the timeout injectable those tests run by default (~0.05s).

Net: every flaky/slow `#[ignore]` in the suite is resolved. The only
`#[ignore]`s left are the two crashdump `gen_digest` fixture *generators*,
which are correctly gated (invoked via `cargo xtask ... -- generate
--ignored`; running them in CI would overwrite committed fixtures). Full
`just preflight` green.)

## Eventually

Phases 7-11 of `docs/design/02-roadmap.md`. Detail there, not
here. Pull items into *Now* as they come into view.

## End state

`rizer` is "as far as we want to take it" when the foundations
have proved solid through real use, the applications worth
building exist (cluster explorer, HCR safety, possibly more),
and the maintenance burden is sustainable. There is no formal
finish line; the maintainer declares done. Until then, the loop
runs.

## Open questions

- **First foundation crate to hit 1.0.** `rizer-etf` is the
  confirmed leading candidate (exercised without surface gaps
  across phases 3, 6, and 7). Trigger: a consumer that wants
  the SemVer / Hyrum's Law contract ADR 0007 names. Revisit
  when one appears.
- **Foundation-buildout open questions.** `rizer-dist-pool`
  parallel fan-out trigger (which workload makes the benchmark
  fair) remains the only load-bearing one. `rizer-node` Mode C
  concurrency is resolved per ADR 0023 (consumer-controlled
  deferred replies; rizer-node owns no executor). `rizer_companion`
  deployment is resolved: bundled `.beam` matrix per peer-OTP
  major via `rizer-companion-beams`, with rebar3 / mix.exs `.erl`
  publication for consumers who want the source path.
- **`LowLevelInstruction` consolidation.** rizer-relup defines
  a strict-subset enum; rizer-appup defines a unified enum.
  Reconciliation earns its place when rizer-hcr-safety confirms
  which representation consumers prefer.
- **`DistEvent::Closed` reason payload + post-handshake error
  consolidation.** Today `Closed` is payload-free; consumers
  call `Adapter::poll` again to get the reason. A
  `Closed { reason: ClosedReason }` variant would surface the
  reason at event-emission time AND collapse the per-shape
  `DistBlockingError` post-handshake variants. ADR-tier API
  change; earns its place when a consumer pattern surfaces
  that matches on specific channel-down variants frequently
  enough that variant-count surface is friction. Touches
  rizer-erldist, rizer-erldist-blocking, rizer-rpc, harness
  mock, plus phase-9.5 live wrappers' `NodeDown` variants.
  Third data point landed with the anchor buildout:
  `drive_install_pending` silently discards the adapter `Err`
  into `OrphanedInstall { DisconnectFired }` because there is
  no typed-source slot to carry it.
- **rizer-spec-diff per-position consumer-facing data.** Lands
  when `rizer-types` provides typed-lattice support. Detail in
  `docs/crates/rizer-spec-diff.md`.
- **`rizer-logger-events` shape.** Candidate phase-9 crate for
  parsing OTP `logger` event maps + SASL reports + legacy
  `error_logger` formats. Earns its place when the boundary is
  settled; add to roadmap once the scope is named.
- **erldist oracle residual variance in 4 scenarios.** The four
  non-deterministic oracle scenarios are a known deferred item.
  Detail in `docs/crates/rizer-erldist.md` Open Q8 and
  `crates/xtask/src/oracle/erldist_canon.rs`.
Crate-specific open questions live in the *Open questions*
section of each crate's scope doc under `docs/crates/`. Pull
the relevant scope doc when working on that crate; the
questions are not duplicated here.
