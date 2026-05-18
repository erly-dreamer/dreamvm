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

**Wave 3 chunk 3: `rizer-erl-rewrite`.** Source-text rewriter
sibling to `rizer-erl-ast`; no dist-tier dependency, so it can
land in parallel with the Wave 4 lift. See
`docs/crates/rizer-erl-rewrite.md` for scope.

## Last completed

**`rizer-erldist-tls-blocking` v0.1.** Rustls-backed TLS-dist
sibling of `rizer-erldist-blocking`, same `rizer_erldist::Adapter`
trait, same `Handshake` / `Connection` state machines driven over
`rustls::StreamOwned<_, TcpStream>` instead of raw TCP. Wire-
compatible with OTP's `inet_tls_dist`: TLS handshake first, then
dist handshake over the encrypted channel. Verified against
`inet_tls_dist.erl`'s `do_setup/7` (initiator) and `accept_one/3`
(acceptor).

Public surface: `connect`, `TlsListener::bind` / `accept`,
`TlsDistConnection` with the same lifecycle contract as the
plaintext sibling (`send` / `poll` / `peer` / `negotiated_flags`
/ `negotiated_tls_version` / `negotiated_cipher_suite` /
`lifecycle_events` / `health_check` / `stats` / `close` / `Drop`).
All three `TlsMode`s (ServerAuth, MutualAuth, Insecure)
exercised end-to-end against an in-process TLS harness;
`ClientCertVerifier` / `ServerCertVerifier` hooks with
`catch_unwind` panic-catch shim that surfaces as a typed
`TlsCertVerification` error without propagating across thread
boundaries. `tls_config_from_pem_files` /
`tls_server_config_from_pem_files` ergonomic helpers; per-variant
unit tests for every `TlsDistBlockingError` and `ConfigError`
shape.

Two notable contract refinements landed during the review-fix
chunk: `TlsHandshakeIo` was split from `TlsHandshake` so that
`io::Error` sources during the TLS handshake remain pattern-
matchable rather than collapsed into a `rustls::Error::General`
string; `TlsServerConfig` with `MutualAuth` now requires a
`client_cert_verifier` hook (`ConfigError::MissingClientVerifier`
otherwise) because rustls has no implicit "verify against the
server's own CA" fallback for client certs, and silently
installing an accept-any verifier would have defeated the mode.
`TlsListener::bind` builds the `rustls::ServerConfig` eagerly and
caches it as `Arc<ServerConfig>`, so config errors surface from
`bind` not lazily on first `accept`.

Realotp `#[ignore]`-gated test starts a real OTP node with
`-proto_dist inet_tls -ssl_dist_optfile <path>`, rewriting the
optfile template to absolute paths to the committed PEM fixtures
in `tests/fixtures/tls/` (rcgen-generated). Per ADR 0016
(adapter-crate oracle carve-out), no committed oracle TOML; the
integration test is the live differential.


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

- **Both realotp tests intermittently fail under rapid back-to-back
  local invocation.** With 2s spacing between runs the plaintext
  and TLS realotp pass deterministically; with no spacing roughly
  1-2 of every 5 runs fail with `pending_id became Unknown` (the
  `Connection` emits `DistEvent::Closed` mid-RPC, before the reply
  arrives, and `rpc::on_event` drains pending state). `just
  preflight` passes reliably because it runs each test once. The
  underlying race likely lives in OTP's `rex`/`net_kernel` startup
  ordering: EPMD registration completes before `rex` is fully
  ready to receive a `RegSend`, so an unlucky-timing initiator
  hands off bytes to a peer that immediately closes. The plaintext
  realotp shows the same pattern, which rules out anything
  TLS-specific. The harness primitives that retired this class of
  flake at higher tiers (`Session::probe`, `wait_for_registered_name`,
  `retry_until_threshold`) cannot be reused here -- both crates
  sit below `rizer-otp-harness` in the layer graph. Two options:
  inline a `rex`-readiness probe analogous to `Session::probe`,
  or extract a `rizer-otp-harness-core` at a layer the foundation
  crates can dev-depend on. Not addressed yet; the failures do
  not surface under normal CI workloads.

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
  `docs/crates/rizer-companion-beams.md` and the bundled-matrix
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
- **`LocalCaller::try_from_raw` deferred decision.** Only
  consumers today are test helpers using literal `1`. Delete
  pre-1.0 if no real consumer surfaces by the end of Wave 3.

Crate-specific open questions live in the *Open questions*
section of each crate's scope doc under `docs/crates/`. Pull
the relevant scope doc when working on that crate; the
questions are not duplicated here.
