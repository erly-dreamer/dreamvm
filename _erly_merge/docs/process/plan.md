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

**Wave 5: `rizer-cover-live` capstone.** Foundation is
clean: Waves 1-4 done, pre-Wave-5 cleanup chunk done.
`rizer-cover-live` composes the existing `rizer-cover`
codec with `rizer-rpc` (BIF calls), `rizer-erl-rewrite`
(form-patch path), `rizer-anchor` (cleanup-on-disconnect),
`rizer-dist-pool` + `rizer-cluster-fanout` (fleet-wide
surveys), and a widened `rizer-cluster`. Single-crate
lifecycle-oriented; ADR 0017's sans-io / `-live` split
does not apply (codec lives in `rizer-cover`). Cross-wave
first steps (workspace `Cargo.toml` additions, xtask
`layer_map`, `rizer-companion-beams` crate scaffold,
oracle probes, harness extensions, multi-OTP CI matrix)
are detailed in `docs/design/02-roadmap.md` "First steps."

## Last completed

**Pre-Wave-5 cleanup chunk.** Nine landed pieces:

- **MONITOR_P auto-reply for fake `self_pid`.** When a peer
  monitors the synthesised Gleader pid (the
  `io.erl:1664-1685` execute_request path), v0.1 dropped
  the inbound `DOP_MONITOR_P` silently; on peers that emit
  it on the wire (`dist.c:2340-2411`), the peer's gen_server
  hung forever waiting for a `'DOWN'` we never sent. The
  fix adds an outbound queue to `Rpc`, populated by
  `on_event` and drained via `take_outbound`; 17 `-live`
  driver loops + cluster / harness / anchor / trace-live
  drivers each gain a drain pattern. Four `rpc_unit` tests
  pin the behaviour. The eprof/fprof realotp tests stay
  `#[ignore]`'d with honest updated diagnoses: OTP 28
  synthesises the DOWN locally (path (b) per the new
  footgun entry) for those specific monitors, so this fix
  doesn't change their behaviour -- their real hang is the
  *second* `io:format/2` routing through `group_leader() =
  user_drv` on `-noshell` peers (separate footgun, already
  documented).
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
- **Sibling-flake `try_with_retry` adoption (5 tests
  total).** Wrapped `link_across_nodes_delivers_exit`,
  `trap_exit_delivers_exit_event`,
  `outbound_reg_send_delivers_to_otp` (rizer-node),
  `iterate_to_completion_clears_trace_state`, and
  `explicit_stop_clears_trace_state` (rizer-trace-live).
  Five full-crate soak runs clean.
- **`LocalCaller` alignment.** `OtpFixture::
  wait_for_registered_name` and trace-live's
  `wait_for_dbg_clear` switched from
  `LocalCaller::try_from_raw` to canonical
  `try_from(&HandshakeIdentity)` per ADR 0022.
- **Standalone-repro discipline for `#[ignore]` mechanisms.**
  Stewardship paragraph in `test-discipline.md`: twice now
  a confident `#[ignore = "OTP X hangs because Y"]` comment
  named the wrong mechanism. New bar: reproduce the
  behaviour outside rizer's call path before recording the
  diagnosis as authoritative.
- **Open Q research + synthesis (preceding session loop).**
  Pruned six resolved entries; rewrote Q5 from a wrong
  port-vs-pid premise; sharpened six others with concrete
  OTP-28 cites; promoted Q6 (simultaneous connect) to the
  real chunk that now lands above.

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

**Eprof / fprof test re-enable.** The MONITOR_P auto-reply
that landed in the pre-Wave-5 chunk does not unblock these
tests on its own (OTP 28 takes path (b) per the new footgun
entry -- DOWN synthesised peer-side, no wire MONITOR_P). The
remaining blocker is the *second* `io:format/2` on the peer
routing through `group_leader() = user_drv` on `-noshell`
nodes. Two unblock paths: (a) provide a real local IO server
via `rizer-node` + `Rpc::call_with_gleader` with a real
mailbox-backed pid (lands when the first Node-hosted
consumer needs it, per ADR 0025's deferred sequencing); or
(b) start the fixture peer without `-noshell` so the real
`user_drv` accepts the io_request. Either works; pick when a
consumer surfaces who needs the eprof/fprof functionality
exercised end-to-end.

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

(empty -- distilled to scope docs + stewardship after the
TlsConfig refactor + driver-extract chunk; the foundation-tier
realotp `rex`-readiness race is now absorbed by an inline
5-attempt retry loop in both `rizer-erldist-blocking` and
`rizer-erldist-tls-blocking` realotp tests.)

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
