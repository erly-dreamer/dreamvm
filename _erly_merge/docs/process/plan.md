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

**Wave 5 chunk B: form-patch path + companion compile-and-load helper.**
Extend `rizer_companion.erl` with a `compile_forms_and_load/2` helper
(or analogue), regenerate the `.beam` matrix via
`cargo xtask gen-companion-beams`, fill in `form_patch.rs` (today
`unimplemented!()`), add form-patch realotp scenarios for OTP-26
and Elixir line-coverage fallback, and flip `rizer-cover-live`'s
scope-doc Status + roadmap row to `ready (v0.1)`.

## Last completed

**Wave 5 chunk A: `rizer-cover-live` native path.** Full type
surface (`CoverSession`, `ClusterCoverSession`, `CoverageWatcher`,
all snapshot + error types), native path operational (four `code:`
BIFs via `rizer-rpc`), anchor composition via anchor-pid stash
(first live-family consumer of `rizer-anchor`: install in `begin`,
stash pid, reconstruct cleanup_now RPC in `end`/`Drop`). Layer-7
entry wired in `xtask::layer_map`. Test surface: 21 unit tests
(config defaults, error shapes, BranchLabel propagation through
FunctionCoverage, ModuleFilter skip-set spot-check); 8 lifecycle
tests scripted via MockAdapter (begin/snapshot/reset/snapshot_and_reset/end
wire shapes, drop-without-end best-effort cleanup, NoAnchor path);
12 reply_unwrapping tests (one per constructible CoverLiveError
variant on the native path); 3 realotp `#[ignore]`-gated (Function,
FunctionCounters, Line modes on OTP 27+); 2 cluster_realotp
`#[ignore]`-gated (three-fixture survey, one-node-down). Form-patch
path scaffolded with `unimplemented!()` pending chunk B. Scope-doc
Status stays `anticipated` until chunk B flips.

## _Last completed (previous)

**Pre-Wave-5 cleanup chunk.** Twelve landed pieces:

- **`Rpc::set_default_gleader` -- root cause for eprof/fprof
  hang.** Standalone reproducers against OTP 28.3 showed
  user_drv on `-noshell` is alive and responsive in either
  mode; the original `#[ignore]` diagnosis was wrong (third
  case in the session of a confident `#[ignore]` comment
  naming the wrong OTP mechanism). The actual cause: rex
  sets the worker's GL to the request's `Gleader` slot
  (`rpc.erl:176`); Erlang's `spawn`-GL-inheritance rule
  propagates that GL into the eprof/fprof gen_server which
  outlives the worker; subsequent `io:format/2` on the
  gen_server (no explicit Fd, `eprof.erl:791`) writes to
  our dead synthesised `self_pid` and hangs without
  monitor-fallback. Fix: `Rpc::set_default_gleader(Some(Pid))`
  populates the `Gleader` slot of subsequent envelopes; each
  `-live` crate's `connect` performs one `erlang:whereis(user)`
  RPC at session start and feeds the peer-side `user` pid as
  the default. Re-enables 4 realotp tests (1 eprof + 3
  fprof); 10/10 and 5/5 soak stable. Subsumes the previous
  loop's MONITOR_P diagnostic for these tests.
- **MONITOR_P auto-reply for fake `self_pid`.** Separate
  bug-class fix for the same root cause family. When a peer
  monitors our synthesised `self_pid` and emits the wire
  signal (path (a) per the footgun entry; OTP can also take
  path (b) and synthesise the DOWN locally), v0.1 dropped
  the inbound `MONITOR_P` silently. Fix adds an outbound
  queue to `Rpc` (populated by `on_event`, drained via
  `take_outbound`); 17 `-live` driver loops + cluster /
  harness / anchor / trace-live drivers each gain a drain
  pattern. Four `rpc_unit` tests pin the behaviour. Closes
  the wire-signal half of the synthesised-GL bug class;
  `set_default_gleader` (above) closes the
  no-monitor-fallback half. The stewardship paragraph on
  the outbound-queue pattern documents the shape for future
  state machines.
- **Q5 OTP-correct simultaneous-connect tiebreak.** v0.1's
  "second arrival displaces first" was strictly wrong; the
  fix wires up the `AcceptDecision` predicate on the
  listener with OTP's lexicographic atom-comparison rule
  (`net_kernel.erl:1500-1542`, `dist_util.erl:336/341`).
  Pending outbounds tracked in an `Arc<Mutex<HashSet>>`
  populated by `connect` / `connect_at_addr` via RAII.
  Three unit tests exercise the predicate end-to-end via
  `#[doc(hidden)] pub _test_mark_outbound_pending`.
- **`rpc:block_call` reachability.** `dispatch_rex` now
  recognises both `{call, ...}` and `{block_call, ...}`
  request shapes. Realotp test
  (`block_call_reaches_process_info_responder`) exercises
  the path via `rpc:block_call`.
Plus six secondary pieces that ride on the chunk:
sibling-flake `try_with_retry` adoption across 5 tests
(rizer-node + rizer-trace-live); `LocalCaller` alignment in
`OtpFixture::wait_for_registered_name` and trace-live's
`wait_for_dbg_clear`; standalone-repro discipline paragraph
in `test-discipline.md` (now three cases of misdiagnosed
`#[ignore]` mechanisms); state-machine outbound-queue
pattern paragraph in `simplicity.md`; Open Q 12 test-seam
re-audit (4 -> 7); Wave 5 test-infrastructure design pass
(no new harness primitives; clarified
`rizer-cover-live.md`'s "three-node cluster" framing).

The four wishlist follow-up items the prior *Now* listed
turned out to be already shipped in earlier chunks
(sys/supervisor destructive realotp, chained-
`compile_and_load` self-test, eprof-live -> rizer-file dep
migration). Verified by re-running the suites; only the
`wait_for_registered_name` alignment was actually new
work in that group.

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

- **`rizer-elixir-quoted` + `rizer-elixir-dbgi` buildout.** Two
  scope docs landed in the Elixir-AST design pass. Both remain
  `anticipated` and land when the foundation buildout creates
  breathing room. Scope: `docs/crates/rizer-elixir-quoted.md`,
  `docs/crates/rizer-elixir-dbgi.md`.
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

- **`rizer-cover-live` chunk A native path was wrong against real
  OTP -- the `#[ignore]`-gated realotp tests had never been run.**
  Ran them locally (OTP 28.3); all three failed. Three verified
  defects: (1) `get_coverage/2` takes a Level (`function`/`line`),
  NOT the coverage mode atom -- passing `function_counters` raises
  `badarg`; the mode decides bool-vs-int values, the level decides
  granularity. (2) The reply is a BARE proper list `[{{F,A},V}]` /
  `[{Line,V}]`, not `{ok, List}` as the parser assumed; line key is
  a bare integer, not `{F,A,Line}`. (3) A module is only
  instrumented if (re)loaded AFTER `set_coverage_mode`; boot-loaded
  / sticky stdlib modules return `badarg` (surfaces over rpc as an
  `{'EXIT',{badarg,_}}` 2-tuple). Full semantics recorded in
  `docs/upstream-footguns.md` ("Native code coverage"). Fix in
  flight: correct `native.rs` (level vs mode, bare-list decode,
  per-module badarg -> skip), make the survey best-effort per
  module, rewrite realotp to load a fresh module after `begin`, fix
  the mock tests to encode the real shapes, then un-ignore the
  realotp suite so it actually runs. This reopens chunk A; the
  earlier "native path operational" claim was unverified.
- **Process note:** `#[ignore]`-and-never-run realotp gating hid a
  whole-path bug behind green mock tests (mock scripts encoded the
  parser's own wrong model -- the `feedback_wire_roundtrip_not_sufficient`
  failure mode at the BIF level). When OTP is available locally,
  realotp tests should be RUN at buildout time, not deferred.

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
