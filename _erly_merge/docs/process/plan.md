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

**Tool-builder wishlist sweep.** Pre-empts Wave 4 (Wave 4 moves
to *Up next*). The `rizer-node` operator tool in `rizer-tools`
hit a cluster of upstream gaps; wishlist at
`rizer-tools/docs/tools/rizer-node/brainstorming/10-upstream-wishlist.md`.
Each item resolves to one of resolved upstream / declined with
shape / deferred with engineering reason; wishlist doc rewritten
at the end. Session snapshot:
`docs/process/wishlist-session-bootstrap.md`.

Deliverables, in execution order:

1. **ADR-0024** -- `with_node` as documented multi-family
   adapter-sharing entry point on phase-9.5 `-live` wrappers
   (UW-022). Paper-only; implementation rides Wave 4.
2. **`OtpFixture::compile_and_load`** in `rizer-otp-harness`
   (UW-020).
3. **`with_adapter` doc pass** (UW-021).
4. **`rizer-port-info` + `-live`** pair (UW-006 / UW-014).
5. **`rizer-code` + `-live`** pair (UW-013 / UW-019). Reads +
   purge mutations in one pair; speculative `*-control` sibling
   framing collapsed for new work and removed in items 7-8.
6. **`rizer-file` + `-live`** pair (UW-008). Verify
   `rizer-eprof-live`'s file-read helper for extraction first.
7. **`rizer-sys` + `-live`** scope-widening for `suspend` /
   `resume` (UW-017).
8. **`rizer-supervisor` + `-live`** scope-widening for
   `restart_child` / `terminate_child` / `delete_child` (UW-018).
9. **Wishlist doc rewrite** after 1-8 land.

Order: 1-3 in parallel (paper + small additive), then 4-6 as
parallel new-crate buildouts, then 7-8 sequentially (existing-
crate edits), then 9. Active task graph in `TaskList` (#1-13).

## Last completed

**Post-Wave-3 polish.** Three commits closed rewriter-buildout
adjacencies: round-trip-through-OTP property test for
rizer-erl-ast (7 `.beam` fixtures, no printer divergences);
BranchMap completeness invariant property in rizer-erl-rewrite
(independent counter walks the Module via the public API to lock
in the M1 fix structurally); Uninstrument refuses bump-call
collisions with a typed `RewriteError::BumpCallCollision`
instead of fabricating an `Expr::Atom("ok")` placeholder. ADR
0023 (consumer-controlled deferred replies for `SpawnHandler`)
landed just before the polish commits.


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

**Wave 4: Node participation.** `rizer-node` Mode B (hidden) +
Mode C (visible with honest-stub global). Heaviest single
foundation-buildout piece. Pre-empted from *Now* by the
tool-builder wishlist sweep. Concurrency question resolved by
ADR 0023 (consumer-controlled deferred replies; rizer-node owns
no executor). Buildout-time decisions still open per
`docs/crates/rizer-node.md`: `Mailbox` overflow-policy
semantics, pending-replies queue shape (start `Mutex<VecDeque>`),
`spawn_defer_timeout` knob. The ADR-0024 implementation sweep
(adding `with_node` constructors to existing -live crates)
rides Wave 4 once `Rpc::with_node` lands.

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
