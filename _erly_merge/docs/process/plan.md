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

**ADR-0022 / ADR-0024 `with_node` placement.** Promoted from
*Open questions* now that `rizer-node` exists. The scope-doc
declaration `impl Rpc { fn with_node(&Node, ...) }` cannot live
as written (rizer-rpc layer 4 vs rizer-node layer 7).
Three resolutions per ADR 0024: feature-gated dep, sibling
`rizer-rpc-node` adapter crate at layer 7, or moving the entry
point onto `Node` itself as `Node::start_rpc(spawn_negotiated)
-> (Rpc, Pid)`. Make the architectural call; once the rpc-side
shape lands, the matching sweep across phase-9.5 `-live` crates
(adding `XLive::with_node`) follows. The chunk-4 in-process TCP
test harness gap (a `flush_peer_then_drain` helper for the
10 #[ignore]d unit tests) is the secondary item for this slot,
non-blocking since chunk-5 realotp tests cover the same surface
against a real OTP peer.

## Last completed

**Wave 4: `rizer-node` Mode B + Mode C.** Five chunks across
the full crate buildout. **Chunk 1**: type scaffold + identity
allocation + named-process registry. **Chunk 2**: `Node::start`
with listener bind + EPMD registration via
`rizer_erldist_blocking::bind`, Mode B acceptor in `poll`,
outbound `connect` / `disconnect`, peer registry. **Chunk 3**:
mailbox manager + `Mailbox` handle, `Node::send` to all five
target shapes, link / monitor / exit, `GenCallEnvelope::
try_from_term` for both Mref and Alias wire shapes,
`reply_gen_call`, `NodeReplyHandle` queue, `invoke_handler`
catch_unwind primitive. **Chunk 4**: SPAWN_REQUEST / SPAWN_REPLY
dispatch with handler panic semantics, Mode C global / net_kernel
/ sys / process_info responders. **Chunk 5**: real-OTP
integration tests via `OtpFixture` (eight passing tests covering
Mode B / Mode C visibility, inbound + outbound RegSend,
SPAWN_REQUEST refuse round-trip, NodeDown on fixture kill,
link / monitor across nodes), plus the `NodeConfig.epmd` field
threading. Status flipped to `ready (v0.1)`. 33 passing unit
tests + 10 #[ignore]d unit tests (in-process TCP harness gap;
chunk-5 realotp covers the same surface against real OTP) +
8 ignored realotp tests (all pass when run with --ignored).


## Up next

### Foundation buildout, Wave 5

Waves 1-4 done. Remaining capstone is `rizer-cover-live` plus
the wishlist-sweep follow-ups that benefit from rizer-node now
existing as a consumer.

**Wishlist-sweep follow-ups.** Surfaced during the wishlist sweep:

- Realotp tests for the destructive verbs in `rizer-sys-live`
  and `rizer-supervisor-live`. Unit-test coverage shipped; the
  real-BEAM round trip didn't.
- Chained-`compile_and_load` self-test in `rizer-otp-harness`.
  Would have caught the fresh-connection NodeDown race in the
  UW-020 commit rather than in the rizer-code review-fix.
- `rizer-eprof-live` migration to depend on `rizer-file`.
  Deletes the duplicate `file:read_file/1` decoder buried in
  eprof-live's client.
- `LocalCaller` construction alignment in
  `OtpFixture::compile_and_load` (the helper uses the older
  `try_from_raw` path; other `-live` crates use the newer
  `try_from` per ADR 0022).
- Anchor-backed safe-destructive-verb wrapper. The destructive
  verbs (`suspend`, `terminate_child`, `purge`) have no
  built-in dead-man's-switch -- if the caller dies the peer
  stays in the half-mutated state. The `rizer-anchor`
  linked-anchor pattern is the missing piece; candidate scope
  on `rizer-anchor` or as a sibling crate.
- `supervisor:start_child/2` -- the one un-shipped supervisor
  mutating verb. Trigger: typed `ChildSpec` decoding earns its
  place (a consumer profile that pattern-matches spec fields
  rather than passing raw `Term`).

**Wave 5: Live-coverage capstone.** `rizer-cover-live` composes
all prior waves: existing `rizer-cover` codec plus `rizer-rpc`
(BIF calls), `rizer-erl-rewrite` (form-patch path),
`rizer-anchor` (cleanup-on-disconnect), `rizer-dist-pool` +
`rizer-cluster-fanout` (fleet-wide surveys), widened `rizer-
cluster`. Single-crate lifecycle-oriented; ADR 0017's sans-io /
`-live` split does not apply (codec lives in `rizer-cover`).

Cross-wave first steps (workspace `Cargo.toml` additions, xtask
`layer_map`, `rizer-companion-beams` crate scaffold with the
`gen-companion-beams` / `check-companion-beams` xtask targets,
oracle probes, harness extensions, multi-OTP CI matrix)
detailed in `docs/design/02-roadmap.md` "First steps" section.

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
- **ADR-0022 / ADR-0024 `with_node` placement.** The scope-doc
  declaration `impl Rpc { fn with_node(&Node, ...) }` cannot
  live as written: rizer-rpc is layer 4, rizer-node is layer 7,
  and check-layers rejects the upward dep. ADR 0024 contemplates
  three resolutions (feature-gated dep with `node` feature in
  rizer-rpc; a sibling `rizer-rpc-node` adapter crate at layer 7;
  or moving the entry point onto `Node` itself as
  `Node::start_rpc(spawn_negotiated) -> (Rpc, Pid)`). Pick when
  rizer-node chunks 3-5 land and the first node-bound consumer
  surface materialises. Same architectural choice applies to the
  family of `XLive::with_node` constructors across the
  phase-9.5 `-live` crates that ADR 0024 contemplates -- the
  resolution should be uniform across the family. The scope-doc
  declarations in `rizer-rpc.md` and all `-live` crate scope
  docs that name `with_node` are aspirational until this is
  resolved.
Crate-specific open questions live in the *Open questions*
section of each crate's scope doc under `docs/crates/`. Pull
the relevant scope doc when working on that crate; the
questions are not duplicated here.
