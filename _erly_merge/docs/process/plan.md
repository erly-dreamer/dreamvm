# erly plan

The rolling plan: *Now* plus the immediately-next item, and the
forward-looking framing around them. Past items are pruned; the doc is
forward-looking and stays small because the loop reads it every session.

The **durable queue** -- decided-but-not-yet-done work behind *Now* --
lives in `backlog.md`, not here. **Per-crate engineering detail** lives in
each crate's `docs/crates/<name>.md` *Deferred* / *Out of scope* section.
This doc carries neither; it names the current work-unit and points at the
others.

Target: <=250 lines. A growing backlog is `backlog.md`'s problem (groomed
by the periodic audit), not a reason to bloat this doc.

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
- Queued work behind *Now* goes to `backlog.md` (cross-cutting in
  full; per-crate as a one-line survey pointer whose detail lives in
  the crate's scope doc). It does NOT accumulate here. *Open
  questions* below is for genuinely-undecided items only -- decided
  -not-done is backlog.

## Now

**Cross-substrate behavioural differential (top design follow-up).** With the
`erly-file-host` family landed (see *Last completed*) the erly-side DREAM-v0.5
prep is done, and the top-ranked backlog item is the conformance battery that
guards `erly-node-blocking` / `erly-node-tokio` / DREAM against drift. The OTP
exit/link/monitor/trap_exit rules cannot be shared across the three substrates
(the effects-core extraction was researched and DECLINED -- see `by-design.md`),
so a differential is the only guard. DoD: extend the spike's `differential.rs`
(today identity/registry ops over blocking + stub) to
exit/link/monitor/terminate, add the tokio node as a subject, author the
scenarios as a reusable conformance battery (the executable spec of
`NodeSubstrate`), and graduate it out of `-spike`. Forcing function: the
`normal`-from-link drift bug shipped and was caught only by review. Full
framing in `backlog.md`. (Not yet started -- pulled into *Now* at the
`erly-file-host` chunk boundary.)

## Up next

Items the `erly-file-host` work teed up, all in `backlog.md`:

- **Host-fleet `NodeSubstrate` retrofit (DREAM-blocking).** The biggest
  follow-on: most of the tokio host fleet plus `io-host` / `net-kernel-host`
  are still concrete `with_node(&Node)`, so DREAM cannot consume them via its
  own `NodeSubstrate`. `file-host` and now `code-host` are retrofitted to the
  generic `-core` pattern (the proof it generalises); `io-host` /
  `net-kernel-host` are the next clean ones; `pg-host` / `genserver` /
  `supervisor-host` / `global-host` tokio siblings need a design pass for their
  runtime-specific divergence. Also blocked here: the `Node::exit`
  normal/kill fix (a correct fix attempted + reverted this cycle because it
  needs a process-normal-completion primitive the node lacks; the supervisor
  host depends on the old behaviour -- see `backlog.md` Known bugs).
- **Status-accuracy + readiness fleet pass** (existing top-of-backlog item),
  now including the three new `erly-file-host-{core,blocking,tokio}` crates:
  they are built + tested + reviewed but carry `Status: anticipated`, with the
  ADR-0008 differential oracle **deferred** (real-OTP-as-client host harness
  not landed; round-trip vs the `erly-file` codec pins the wire shape in the
  interim, the ADR-0016 host-crate analogue). The ready-flip needs the
  ADR-0005 readiness-checklist walk + a deliberate sign-off on the
  deferred-oracle carve-out -- folded into the fleet pass, not done ad hoc.
- **Tokio node: structured `MailboxEvent::GenCall` + `From<MailboxEvent>`**
  (new). `erly-node-tokio` delivers inbound `'$gen_call'` as a raw `Message`
  with no structured event, so every substrate-generic gen_call host on tokio
  (file-host today; genserver / supervisor-host next) must re-decode with
  `decode_gen_call`. Mirroring the blocking node's structured gen_call event
  removes the duplication. Detail in `backlog.md`.

The Rust-OTP-service host fleet (`genserver` / `supervisor-host` /
`erly-app-control`, on `NodeSubstrate`) remains the post-v0.5 Rust-path work,
sequenced later in the wave plan.

## Last completed

**`erly-file-host` family -- the local file-server host (DREAM-v0.5 prep
done).** Three crates: `erly-file-host-core` (the substrate-generic
`FileHost<M>` + `std::fs` handlers + request routing + reply encoding +
`FileRoot` / `FileHostConfig` / `FileHostError`), `erly-file-host-blocking`,
and `erly-file-host-tokio` (thin runtime bridges). The host registers
`file_server_2`, routes inbound `SubstrateEvent::GenCall` envelopes for the
non-streaming `prim_file` / `file_server_2` request set, serves them against a
sandbox `FileRoot`, and replies through the substrate -- the server side OTP
needs to boot an app (`application:load` -> `prim_consult` ->
`erl_prim_loader:read_file`). Generic over `NodeSubstrate` (ADR 0034); DREAM
consumes `-core` directly. **First `-host-core` in the fleet** (justified: no
runtime-divergent dispatch + DREAM needs a node-agnostic crate; ADR 0031).

Two design findings, both in `by-design.md`: (1) `FileHost` is parameterized by
the **mailbox type `M`**, not the substrate `S` -- storing `S::Mailbox` would
bind the host to the tokio node's transient `NodeSubstrateGuard<'a>` lifetime;
this is the pattern every mailbox-owning substrate-generic host must use (the
spike's `EchoHost<S>` shape is blocking-only). (2) erly-node gen_call hosting is
**dist-peer-only** (`reply_gen_call` routes solely to peers; a local caller's
reply drops), and the tokio node lacks a structured `MailboxEvent::GenCall`, so
the tokio bridge decodes `'$gen_call'` itself -- a tokio-node gap queued in
*Up next*. Fidelity: the host serves the `prim_file` layer, so `#file_info{}`
times are **posix integers** (no calendar conversion -- that is `file.erl`'s
client-side job), which round-trips cleanly through the `erly-file` codec.
`write_file_info` / `altname` reply `{error, enotsup}` (answered, not dropped,
so a `gen_server:call` peer never hangs); streaming `{open, ...}` / `{copy, ...}`
deferred. Differential oracle deferred (real-OTP-as-client harness pending);
round-trip vs the codec pins the wire shape. Fresh-eyes review caught two
hung-peer blockers (the enotsup answers) + the mailbox/orphan-pid/enotempty
fixes; all folded in. Status-flip to `ready` pending the fleet-pass walk
(*Up next*).

## Recent discoveries

(empty -- prior discoveries routed to scope docs / by-design / git
log; see the *Update protocol* note above on the loop's expected
state for this section.)

## Eventually

Phases 7-11 of `docs/design/02-roadmap.md`. Detail there, not
here. Pull items into *Now* as they come into view.

## End state

`erly` is "as far as we want to take it" when the foundations
have proved solid through real use, the applications worth
building exist (cluster explorer, HCR safety, possibly more),
and the maintenance burden is sustainable. There is no formal
finish line; the maintainer declares done. Until then, the loop
runs.

## Open questions

Genuinely-undecided items only. Decided-but-not-done work is in
`backlog.md`; per-crate questions live in each crate's scope-doc *Open
questions* section.

- **Sibling-repo references in committed docs/rustdoc (POLICY CALL).** ~10
  `crates/*/src` rustdoc comments and ~11 `docs/` files (ADRs 0010/0011,
  design 01/02, several scope docs, by-design, companion) name sibling-repo
  crates as "(in rizer-tools)" -- `rizer-spec-diff`, `rizer-cover-report`,
  `rizer-hcr-safety` -- against `feedback_no_outside_repo_paths`, in public
  rustdoc that ships. The clearest instance
  (`erly-code-server-model::ModuleVersion`) is already reworded as the
  template. The rest needs a maintainer policy decision on SCOPE before a
  sweep: src rustdoc + scope docs are clear candidates to scrub; ADRs are
  arguably historical record and the design/architecture docs may
  intentionally describe the erly<->rizer ecosystem split. Do not blind-sweep
  -- it would erase deliberate ecosystem context.
- **First foundation crate to hit 1.0.** `erly-etf` is the confirmed leading
  candidate (exercised without surface gaps across phases 3, 6, and 7).
  Trigger: a consumer that wants the SemVer / Hyrum's Law contract ADR 0007
  names. Revisit when one appears.
- **Foundation-buildout open question.** `erly-dist-pool-blocking` parallel
  fan-out trigger (which workload makes the benchmark fair) is the only
  load-bearing one remaining. (`erly-node-blocking` Mode C concurrency is
  resolved per ADR 0023; `erly_companion` deployment is resolved via the
  bundled `.beam` matrix.)
- **`LowLevelInstruction` consolidation.** `erly-relup` defines a
  strict-subset enum; `erly-appup` defines a unified enum. Reconciliation
  earns its place when a downstream consumer confirms which representation
  consumers prefer.
- **Post-handshake `DistBlockingError` variant consolidation.** The
  `DistEvent::Closed` reason-payload half is done (ADR 0026). Collapsing the
  per-shape post-handshake variants (`PeerNotResponding`, `Read`, `Write`,
  `DecodeAfterHandshake`) was deliberately not done -- they carry typed
  sources and return outside the closure path. Revisit only if a consumer
  surfaces real friction from the variant count. (The blocking `-live` path
  still folds to a bare `NodeDown`; the async path threads the real
  `ClosedReason` -- revisit the blocking side if a consumer needs to branch on
  the reason inside a blocking `-live` call.)
- **`erly-logger-events` shape.** Candidate phase-9 crate for parsing OTP
  `logger` event maps + SASL reports + legacy `error_logger` formats. Earns
  its place when the boundary is settled; add to the roadmap once the scope is
  named.
- **erldist oracle residual variance in 4 scenarios.** A known deferred item;
  detail in `docs/crates/erly-erldist.md` Open Q8 and
  `crates/xtask/src/oracle/erldist_canon.rs`.
