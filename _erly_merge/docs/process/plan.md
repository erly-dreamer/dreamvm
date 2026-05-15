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

**Wave 1, `rizer-erldist` SPAWN opcode family + typed handshake
errors.** Second chunk of the foundation buildout's Wave 1.
Adds the distributed-process-spawn dist control messages
gated on `DFLAG_SPAWN`: `SPAWN_REQUEST` (29), `SPAWN_REQUEST_TT`
(30), `SPAWN_REPLY` (31), `SPAWN_REPLY_TT` (32). Alongside,
tighten the handshake error surface to the typed variants the
widened scope doc declares (move catch-all `BadHandshakeMessage`
usages onto specific variants where the wire shape uniquely
identifies the failure). **DoD:** typed `DistMessage` variants
for the four SPAWN opcodes with encode/decode + round-trip
property tests; ADR-0008 oracle probe extended with at least
one SPAWN scenario; handshake-error widening covered by unit
tests asserting the new variants on malformed handshake frames;
five workspace gates green plus `check-fixtures-compile` and
`check-roadmap-status`; scope-doc Wave 1 sub-bullet updated.
Scope: `docs/crates/rizer-erldist.md`.

After SPAWN lands, the remainder of Wave 1: acceptor +
lifecycle stream + backpressure + clock + health + stats +
send_blocking on `rizer-erldist-blocking`; `erpc_call` +
`server_call` + direct `gen_server_call` + cancellation on
`rizer-rpc`. Wave 1 reads flush when those three scope docs
match the code.

## Last completed

**`rizer-erldist` atom-cache (`DFLAG_DIST_HDR_ATOM_CACHE`)
support.** First Wave 1 chunk. Sans-io codec, per-direction
2048-slot state, prime-2039 hash, `'D'` header with nibble-
packed flag field (LongAtoms at the post-ref nibble position),
ADR-0008 oracle scenarios `atom_cache_cold` / `_warm` /
`_full`, `rizer-etf::Term::AtomCacheRef` variant with match-arm
propagation across ten non-dist consumers, full typed-error
fidelity (`Truncated`, `UnknownCacheSlot`, `DuplicateNewEntry`,
`OverflowEntries`, `InvalidCacheIndex`, `InvalidAtomText` --
each names a real failure mode), `Cursor` decoder helper.
Cross-crate consumers handle the variant via `unreachable!()`
in static-format parsers (rizer_etf::decode rejects tag 82) and
`<<atom_cache_ref:N>>` markers in display code. Scope-doc
Status: `anticipated (widened scope)` with Wave 1 sub-bullet;
full ready flip waits for the rest of Wave 1. Lands as five
commits: prep Status alignment, buildout, review-fix, PM
foundation-hardening pass, collect_atoms negative-yield fix.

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
Wave 1 in *Now*.

**Wave 2: Anchor and pool primitives.** `rizer-anchor` (single-
crate lifecycle per ADR 0017's "split when the seam is load-
bearing") plus the `rizer_companion` Erlang library as anchor's
peer-side dependency. `rizer-dist-pool` generic over `Adapter`
so plaintext + TLS reuse (sequential fan-out at v0.1, parallel
earned by benchmark). `rizer-cluster-strategy` lands alongside.
The companion library also unblocks `rizer-cluster`'s widened
scope (`ets::first_keys` + `Session`-level codec delegation),
which lands in this wave alongside the new wave-2 crates.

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
`layer_map`, `rizer_companion` scaffold, oracle probes, harness
extensions, multi-OTP CI matrix) detailed in
`docs/design/02-roadmap.md` "First steps" section.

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

(empty -- distilled to memory + scope docs after the atom-cache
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
- **Foundation-buildout open questions.** Three load-bearing
  ones live in the new scope docs: `rizer-node` Mode C
  concurrency model when `SpawnHandler` is long-running
  (dedicated executor / per-peer task / block read loop);
  `rizer-dist-pool` parallel fan-out trigger (which workload
  makes the benchmark fair); `rizer_companion` deployment
  story (rebar3 dep / `mix.exs` dep / raw `.beam` -- pick at
  first consumer). Cross-ref each crate's scope doc.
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
- **rizer-spec-diff per-position consumer-facing data.**
  Internal classification is per-position; consumer-facing
  variant is per-function. Per-position exposure lands when
  `rizer-types` provides typed-lattice support. Detail in
  `docs/crates/rizer-spec-diff.md`.
- **`OtpFixture` boot race for application-controller state.**
  EPMD readiness probe confirms net_kernel is listening, but
  application_controller's "running" set is populated slightly
  later. Lift `rizer-app-runtime`'s local helper to generic
  `OtpFixture::wait_for_applications(&[atom,...])` on the
  second crate that hits the application_controller running-set
  race specifically.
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

Crate-specific open questions live in the *Open questions*
section of each crate's scope doc under `docs/crates/`. Pull
the relevant scope doc when working on that crate; the
questions are not duplicated here.
