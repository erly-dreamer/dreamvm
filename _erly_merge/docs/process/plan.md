# erly plan

> Agent-operational. Human contributors: start with `CONTRIBUTING.md`.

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

DREAM's actual managed auth process needs asynchronous cookie selection from
its original mailbox. Keep the sans-io Handshake as the sole continuation
owner: a validated name pauses before challenge publication, the existing
TCP/TLS adapter awaits the cookie source, and a typed result resumes that
exact pending state once. Outbound callers await the same actual source.
Preserve fail-closed errors, empty-cookie authentication, dynamic and alive
sequencing, timeout and cancellation. The shared selected checkout remains
unchanged while this isolated source and its current consumers qualify.

The parent PM's isolated DREAM distribution consumer needs to apply its
original kernel tick configuration after preboot transport construction.
Expose atomic validated time-and-intensity configuration on the existing
Tokio TCP and TLS connection owners, preserving deadline fractions and later
time-only mutation. Project the actual periodic deadline through the same
traffic eligibility predicate so original static and dynamic idle parks do
not add another interval after polling. Qualify exact state/refusal/deadline
laws and the real DREAM/OTP wire consumers before shared dependency selection.
No listener policy or alternate ticker is introduced.

## Up next

`backlog.md` carries decided-but-not-yet-done work; every entry
there is presently trigger-gated (consumer-shape, OTP-version
drift, write-BIF fixture orchestration, reap-timing rework,
foreign-substrate emergence, etc.). Pick up items as their
triggers fire.

- **DREAM R5 handoff.** DREAM owns iterative DREAM-to-erly /
  erly-to-DREAM conversion plus
  fallible atom-callback coverage.

- **Periodic-audit continuation.** Axes 1-4 saturated. Axes 5-9
  swept fresh in the 2026-06 sweep: axis-2 closed 2 findings
  (ADR 0030 status drift, ADR 0025 implementation status); axis-5
  closed 7 findings (NodeDownCause/PeerDirection consolidation,
  DEFAULT_RPC_TIMEOUT unification, Atom::known + 26+200+146
  call-site sweep, trace MockAdapter switch, cluster-mutate
  describe_term, variant-named-atom sweep); axis-9 closed 2
  (process-info + supervisor BadRpc framing). Axis 1 found 8
  scope-doc drifts (closed). Run again opportunistically when
  drift suspected.

- **Small followups (XS each, opportunistic):**
  - **`erly-supervisor` `significant` map key**: ChildSpec builder
    currently omits the OTP-24+ `significant => boolean()` flag;
    deferred with the `auto_shutdown` supervisor-flags pairing
    note. Earns its place if a consumer needs the matched pair.

Three `MockAdapter` modes remain design-blocked per
`by-design.md`: mode 5 (`with_lifecycle_script`, needs a
`MockDistConnection` at the blocking tier), mode 7
(`with_handshake_cert`, TLS-tier verifier mock, not Adapter-tier),
and mode 8 (`with_panicking_handler`, needs a Node-tier
wrapper).

The Rust-OTP-service host fleet (`genserver` / `supervisor-host` /
`erly-app-control`, on `NodeSubstrate`) remains the post-v0.5 Rust-path work,
sequenced later in the wave plan.

## Last completed

**Re-export ledger burn-down and the rule it corrected.** The
`check-reexports` baseline went from 714 lines to 16, worked in four
parallel waves. What survives carries no `todo:` marker: seven entries
are reachable only through the profiling crates' `#[doc(hidden)]
_internals` test seam, and nine are `pub type` alias collisions where a
`pub use` of the generic form would be `E0255`.

The sweep also corrected the gate's rule. It demanded a re-export at the
crate root, full stop; that is right whenever a signature renders a bare
name, and wrong for a crate organised into public domain modules, whose
root already spells `system::SystemInfo` in its own signatures. The rule
is now *the path the signature prints has to resolve*, with "at the
root" as the case that reduces to. Resolution is relative to where the
mentioning item is reachable rather than where it is defined, so a
function reachable only at `erly_etf::portable_hash::phash2` may render a
bare `HashError` that `portable_hash` itself re-exports. Nineteen ledger
lines were carrying that argument in prose; it is now checked.

Two blind spots in the gate are recorded rather than closed: it never
sees the types a *re-exported trait's* method signatures mention (a real
consumer took a dependency on `erly-erldist` purely to name
`EnqueueError`), and its `todo:pre-dates-the-gate` arithmetic compares
against `main`'s tip rather than the merge-base, so every branch based on
an older ledger goes red through no fault of its own.

**Monitoring across an unconnected peer.** `monitor` and `monitor_named`
recorded a monitor row for a peer the node had never connected to, and
nothing could ever fire it -- `on_peer_disconnect` is the only thing that
turns a remote monitor into `noconnection`, and no disconnect arrives for
a peer that never connected. Both node crates now answer `noconnection`
on the spot, as OTP's `remote_process:` label does on
`ERTS_DSIG_PREP_NOT_CONNECTED`. `docs/by-design.md` records why that is
the right answer inside a node that never connects on demand, and names
the narrower divergence that remains: OTP treats a connection *being set
up* as a success path and establishes the monitor.

**Audrey findings re-verification.** A prior triage pass over the audrey
findings was re-done from scratch, treating its 89 proposed commits as a
proposal rather than a baseline. Roughly a third were amended or
re-implemented and several rejected outright; the recurring defect was a
correct conclusion resting on a fabricated or drifted citation. Every
findings file is resolved and deleted, all escalations closed, and the
decline ledger lives at `~/audrey/erly/adjudicated.md`.

Substantive outcomes beyond the findings themselves: a distributed
deadlock in the RPC drive loop (fixed by adopting OTP's enqueue-then-
flush model, `+zdbbl` semantics); three process-abort-on-untrusted-input
defects; an atom-cache divergence that permanently desynchronises a peer;
`ordered_set` key equality selected by table type as OTP does; monitor-
based `global` registry cleanup replacing a rejected cap; `noproc` on
monitoring a dead pid, and the accepted-spawn link that made the
predicate honest. Four OTP-divergent recursion depth caps were removed in
favour of heap frames, with the ~5% structure-dense cost measured and
recorded rather than implied. `erly-gleam-cache` follows Gleam off Cap'n
Proto, with a by-name differential against the compiler's own decoder
after the round-trip form was shown blind to field transposition. An
io_uring backend was declined on a measured margin (ADR 0037, amended by
ADR 0038 after its central figure turned out to be benchmark-harness
placement). New gates: `check-reexports` and `check-conflict-markers`.

**Shared named-type arguments.** `erly-types` user-type and opaque atoms now
retain immutable argument slices across arena and walker snapshots, while
zero-arity atoms keep an allocation-free empty representation. Exact
canonical-handle properties, recursive/opaque integration tests, backing
identity checks at common and large arities, and a 32-argument recursive
benchmark pin semantics and the allocation shape.

## Recent discoveries

(empty -- discoveries get distilled and routed to backlog /
scope docs / stewardship at each loop step; a non-empty section
after a commit means the loop was not followed)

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

- **First foundation crate to hit 1.0.** `erly-etf` is the confirmed leading
  candidate (exercised without surface gaps across phases 3, 6, and 7).
  Trigger: a consumer that wants the SemVer / Hyrum's Law contract ADR 0007
  names. Revisit when one appears. Workspace-level, not per-crate -- belongs
  here, not in a scope doc.
- **`erly-logger-events` shape.** Candidate phase-9 crate for parsing OTP
  `logger` event maps + SASL reports + legacy `error_logger` formats. Earns
  its place when the boundary is settled; add to the roadmap once the scope is
  named. Genuinely-undecided shape (which formats in one crate vs split
  per source); not yet routable to a scope doc because no scope doc exists.
  The dreamvm audit surfaced seed evidence: `dreamvm-logging`'s `level.rs`
  (an OTP-faithful, cleanly sans-io severity/threshold model) plus its
  `msg()` variant taxonomy (`{Format,Args}` / `{report,Report}` /
  `{string,Chardata}` over the `#{level,msg,meta}` map). Not a lift-and-shift
  -- dreamvm's version eagerly renders to `String` over the VM term -- but it
  is domain knowledge for the typed `LogEvent` decoder this crate would be,
  in the same forensics-tier pattern as `erly-trace-events` / `erly-crashdump`.
- **`erly-etf-derive` trait-layer shape.** The dreamvm audit flagged
  dreamvm-nif-derive's term<->struct derive engine as erly's highest-leverage
  extraction (a rustler-style `#[derive(Encode/Decode)]` -- erly's first
  proc-macro), but it presupposes an Encode/Decode *trait layer* over owned
  `erly_etf::Term` that does not exist yet. Undecided: the trait surface
  (owned-only, or a borrow variant like dreamvm's `DecodeRef` that the owned
  model likely drops), and whether the derive + traits are one crate or two.
  Blocks the roadmap `erly-etf-derive` entry until the shape is chosen.
