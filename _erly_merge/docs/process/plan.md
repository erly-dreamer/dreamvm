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

**Wave 2 closed.** Wave 3 (fanout, TLS, rewriter) opens.
First chunk: `rizer-cluster-fanout` -- multi-node fan-out
composing pool + strategy + cluster with per-target failure
isolation. See `docs/crates/rizer-cluster-fanout.md` scope doc.

## Last completed

**Realotp test-discipline sweep + `rizer-cluster` widening +
codec-sibling consolidation.** Three threads in one stretch:

1. `rizer-cluster` widening (the planned Wave-2 closing chunk):
   `ets::first_keys` via `rizer_companion:ets_first_keys/2`,
   five Session-level codec-delegation methods over
   `rizer-net-kernel` and `rizer-global`, typed `RemoteError` /
   `NetKernel` / `Global` arms in `ReplyParseError`,
   `ClusterError::CompanionRequired`, `Session::probe_companion`
   over `code:which/1`. Companion `PROTOCOL_VSN` bumped to 2.

2. `RpcEnvelope` consolidation: type promoted from each phase-9.5
   codec sibling into `rizer-rpc` (~9 crates `pub use` the
   canonical type now). Companion `PROTOCOL_VSN` literal
   centralized in `rizer-companion-beams` constant; anchor tests
   use the constant.

3. Realotp test-discipline shift: removed `#[ignore]` from ~22
   realotp/realepmd test files (live tests now run by default).
   `OtpFixture::start` gains an automatic readiness gate (waits
   for kernel + stdlib in `application_controller` running set).
   Surfaced and fixed real test bugs: app-runtime-live boot-race
   transient set widened to include `RpcTimeout`; epmd-blocking
   poll_alive test was passing for the wrong reason (KILL_REQ
   refused while a node is registered), now starts test EPMD with
   `-relaxed_command_check` and asserts `KillResponse::Ok`.
   Surfaced two crate-design issues: `EprofScope::All` traces
   zero processes (empty rootset), and eprof's default
   `{'_','_','_'}` pattern makes profile_stop / analyze iterate
   every loaded module's MFAs on the peer -- both flagged as
   open questions, three eprof + three fprof realotp tests
   gated with that specific reason. Remaining cross-cutting
   flake (fresh-connection NodeDown under workspace-parallel
   load) is captured as its own open question; affected tests
   are gated with that reason while the genuine fixes (auto-
   readiness, NodeDown-aware poll_until on persistent_term,
   `OtpFixture::wait_for_applications`) land in this same sweep.
   Discipline addendum in `docs/stewardship/test-discipline.md`
   on deadlines-over-point-sleeps.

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
Wave 2 now in *Now* (Wave 1 done).

**Wave 3: Fanout, TLS, rewriter.** `rizer-cluster-fanout`
composes pool + strategy + cluster into multi-node fan-out with
per-target failure isolation. `rizer-erldist-tls-blocking`
ships rustls-backed TLS dist (sibling of plaintext, same
`Adapter` trait). `rizer-erl-rewrite` lands in parallel; no
dist-tier dependency.

**Wave 4: Node participation.** `rizer-node` Mode B (hidden) +
Mode C (visible with honest-stub global). Heaviest single
piece; benefits from earlier waves first.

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
  scope docs landed in the Elixir-AST design pass (see *Last
  completed*). Both remain `anticipated` and land when the
  foundation buildout creates breathing room; the split-by-
  consumer-profile decision is preserved either way. Scope:
  `docs/crates/rizer-elixir-quoted.md`,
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
  likely to be promoted by the foundation buildout itself --
  atom-cache header shape and TLS dist defaults both vary
  across OTP versions.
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

(empty -- distilled to scope docs + stewardship after the cluster-strategy
chunk.)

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
- **Foundation-buildout open questions.** Two load-bearing
  ones live in the new scope docs: `rizer-node` Mode C
  concurrency model when `SpawnHandler` is long-running
  (dedicated executor / per-peer task / block read loop);
  `rizer-dist-pool` parallel fan-out trigger (which workload
  makes the benchmark fair). The third -- `rizer_companion`
  deployment story -- is resolved: bundled `.beam` matrix per
  peer-OTP major via new `rizer-companion-beams` crate, with
  rebar3 / mix.exs publication of the `.erl` source as a
  parallel path for consumers who explicitly want it. See
  `docs/crates/rizer-companion-beams.md`, ADR-0022-adjacent
  scope updates in `rizer-anchor.md`, and the bundled-matrix
  section in `docs/stewardship/peer-otp-range.md`.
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
  no typed-source slot to carry it; the wrapping error type
  would have to grow a variant or the close reason would have
  to be reachable from the next poll. Same gap, different
  consumer.
- **rizer-spec-diff per-position consumer-facing data.**
  Internal classification is per-position; consumer-facing
  variant is per-function. Per-position exposure lands when
  `rizer-types` provides typed-lattice support. Detail in
  `docs/crates/rizer-spec-diff.md`.
- **`which_child/2` deferral.** Two unblock triggers: (a)
  supported peer-OTP floor moves from 26+ to 28+, or (b) the
  multi-OTP fixture CI lane graduates to mandatory. Detail in
  `docs/crates/rizer-supervisor.md`.
- **`rizer-logger-events` shape.** Candidate phase-9 crate for
  parsing OTP `logger` event maps + SASL reports + legacy
  `error_logger` formats. Lean parsers-only at v0.1; ingestion
  belongs to a future consumer crate. Earns its place when the
  boundary is settled; add to roadmap once the scope is named.
- **`Term::AtomCacheRef` layering.** The variant lives in
  `rizer-etf::Term`, forcing ten non-dist consumer crates to
  write match arms for a distribution-only artifact (handled
  via `unreachable!()` in parsers and marker renders in display
  code). Cleaner: a separate `DistTerm = Term | AtomCacheRef`,
  or the resolving decoder returning a Term that by construction
  cannot contain it. ADR-tier; earns its place when a second
  consumer pattern hits the same shape, or before 1.0.
- **Structural-atom substitution inside Pid / Port / Reference /
  NewFun / Export.** Atom-cache substitutes atoms in `Tuple` /
  `List` / `Map`, not in structured positions (node atom,
  module, function). OTP substitutes these; we exclude them in
  `collect_atoms` since the encoder cannot substitute them yet.
  Full parity needs threading an atom-encoding hook through
  `rizer_etf::encode_term`. Trigger: workload where Pid- or
  Export-heavy dist traffic measurably loses to OTP on hit rate.
- **OtpFixture fresh-connection retry-through-NodeDown.** Many
  `-live` realotp tests are intermittently flaky under
  workspace-parallel load: the fixture's auto-readiness probe
  runs on a transient connection that's discarded; the test's
  own connection then opens fresh and can hit a NodeDown on its
  first RPC before subsequent calls would succeed. `poll_until`
  on the test side can't recover because the live's adapter is
  hosed. Need a harness helper that returns a live which has
  already round-tripped at least one no-op RPC (or that the
  harness rebuilds internally on NodeDown). Touches every
  `-live`'s `connect_to_fixture` helper. Trigger to act: any
  follow-up willing to take the consolidation work. Affected
  tests are gated with this exact reason. Detail in the
  `#[ignore]` strings.
- **eprof / fprof Pattern restriction.** `EprofScope::All`
  encodes `start_profiling([])` -- empty rootset, traces zero
  processes -- despite the now-corrected docs in `scope.rs`.
  Beyond the naming, eprof's default `{'_','_','_'}` trace
  pattern makes `profile_stop` and `analyze` iterate every
  loaded module's MFAs on the peer; 5-minute timeouts are not
  enough on a fully-loaded real OTP node. Three eprof + three
  fprof realotp tests gated as a result. Fix shape: add a
  Pattern parameter / variant (or a dedicated `AllProcesses`
  variant for the rootset side) so callers can scope tracing
  to a single module like `rex` or `code_server`. Routes
  through `eprof:start_profiling/2`. Detail in
  `docs/crates/rizer-eprof-live.md` open question 4.
- **rizer-explorer + rizer-erldist-blocking realotp use a
  hand-rolled erl spawn + `thread::sleep(500ms)`.** Both
  predate `OtpFixture` and still gate readiness on a fixed
  sleep that isn't enough under workspace-parallel load.
  Porting to `OtpFixture` is straightforward for
  `rizer-explorer`; `rizer-erldist-blocking` sits below the
  harness in the layer DAG, so its readiness probe would have
  to be inlined (an `EPMD-poll-until-alive` helper duplicated
  locally). Both tests are gated with this reason.
- **rizer-instrument-live realotp +Mim flag.**
  `instrument:allocations/1` crashes with `badarg` on the
  mise-pinned OTP 28 unless the node is started with
  `+Mim true` (instrument-aware allocators). `OtpNodeSpec` has
  no `emu_flags` field today; adding one unblocks the
  instrument tests and is generally useful for any future test
  that needs custom emu flags.
- **erldist oracle residual variance in 4 scenarios.** Probe-level
  determinism + canon-level field substitution land 6/10
  scenarios byte-stable; atom_cache_cold/_warm/_full and post_tick
  still diff per regeneration because OTP's startup-message
  ordering (`features_request` to `rex`, `init_connect` to
  `global_name_server`) is timing-dependent and atom-cache header
  content reflects that order. Two viable paths: probe-level
  filter that drops OTP-startup REG_SENDs before recording, or
  canon-level frame re-encoding with deterministic atom-cache
  assignment. Both are substantial; landing either fully closes
  the diff. Detail in `crates/xtask/src/oracle/erldist_canon.rs`
  module header.

Crate-specific open questions live in the *Open questions*
section of each crate's scope doc under `docs/crates/`. Pull
the relevant scope doc when working on that crate; the
questions are not duplicated here.
