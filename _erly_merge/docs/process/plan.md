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

**Wave 4: `rizer-node` Mode B + Mode C.** Resumed from *Up next*
after the tool-builder wishlist sweep landed. Heaviest single
foundation-buildout piece. Concurrency question resolved by
ADR 0023 (consumer-controlled deferred replies; rizer-node owns
no executor). Buildout-time decisions still open per
`docs/crates/rizer-node.md`: `Mailbox` overflow-policy semantics,
pending-replies queue shape (start `Mutex<VecDeque>`),
`spawn_defer_timeout` knob. The ADR-0024 implementation sweep
(adding `with_node` constructors to all existing `-live` crates)
rides this wave once `Rpc::with_node` lands.

## Last completed

**Tool-builder wishlist sweep.** Eleven commits closed the
upstream gaps the rizer-node operator tool in `rizer-tools` had
collected. ADR-0024 ratifies `with_node` as the canonical
multi-family adapter-sharing entry point on phase-9.5 `-live`
wrappers (implementation gated on Wave 4). `OtpFixture::
compile_and_load` lands in `rizer-otp-harness` (UW-020) with an
internal retry that absorbs the fresh-connection NodeDown race.
Three new ADR-0017 pairs ship: `rizer-port-info` + `-live`
(UW-006 / UW-014), `rizer-code` + `-live` (UW-013 / UW-019, with
the `code:module_status/0` bulk form and `code:get_path/0` /
`code:get_mode/0` added during review-fix to remove a
prohibited-deferral antipattern), `rizer-file` + `-live` (UW-008).
Two existing pairs widen with destructive verbs (UW-017,
UW-018): `rizer-sys` gains `suspend` / `resume`,
`rizer-supervisor` gains `restart_child` / `terminate_child` /
`delete_child`. The speculative `rizer-sys-control` /
`rizer-supervisor-control` sibling-crate framing in the existing
scope docs is collapsed -- mutations live alongside reads, with
future tier-based crate feature flags as the path to read-only-
by-construction if a consumer surfaces. The wishlist doc itself
is rewritten with per-entry resolution and usage sketches.

Follow-up items surfaced by the sweep are tracked in *Up next*
below.


## Up next

### Foundation buildout, Waves 2-5

Scope docs for nine new crates plus four widened crates landed
end-to-end: dist / cluster / node / live-coverage foundation.
New crates: `rizer-anchor`, `rizer-dist-pool`, `rizer-cluster-
strategy`, `rizer-cluster-fanout`, `rizer-erldist-tls-blocking`,
`rizer-node`, `rizer-erl-rewrite`, `rizer-cover-live`, plus the
`rizer_companion` Erlang library. Widened in place: `rizer-
erldist`, `rizer-erldist-blocking`, `rizer-rpc`, `rizer-cluster`.
Pre-1.0 widening; no version bumps. Per-crate detail in
`docs/crates/<name>.md`; implementation runs in five waves with
Wave 4 now in *Now* (Waves 1-3 done).

**Wave 3: Fanout, TLS, rewriter.** Done.
`rizer-cluster-fanout` composes pool + strategy + cluster into
multi-node fan-out with per-target failure isolation.
`rizer-erldist-tls-blocking` ships rustls-backed TLS dist (sibling
of plaintext, same `Adapter` trait). `rizer-erl-rewrite` ships the
AST-rewriter framework downstream of `rizer-erl-ast` with
desugar / renumber / instrument / uninstrument passes; no
dist-tier dependency.

**Wave 4: Node participation.** Now in *Now* (see above).

**Wishlist-sweep follow-ups.** Surfaced during the sweep and
parked behind the Wave 4 / Wave 5 buildout:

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
Crate-specific open questions live in the *Open questions*
section of each crate's scope doc under `docs/crates/`. Pull
the relevant scope doc when working on that crate; the
questions are not duplicated here.
