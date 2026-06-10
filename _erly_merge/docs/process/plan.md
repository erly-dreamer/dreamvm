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

**No active *Now* item.** Pull the next item into *Now* from
`backlog.md` when work begins on it.

## Up next

`backlog.md` carries decided-but-not-yet-done work; every entry
there is presently trigger-gated (consumer-shape, OTP-version
drift, write-BIF fixture orchestration, reap-timing rework,
foreign-substrate emergence, etc.). Pick up items as their
triggers fire.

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

**External audit-triage round (2026-06-10).** Processed an
external automated-audit batch of 43 per-crate findings files
in `~/audits/erly/findings/`, plus a follow-on cross-cutting
sweep based on items surfaced during triage:

- **Per-crate audit fixes (43 files closed).** Mix of doc-drift
  (scope-doc enum-block sync, ADR-citation refresh, signature
  corrections, count-drift), real OTP-fidelity bugs
  (`erly-fprof-{blocking,tokio}` atom-EXIT identity widening,
  `erly-childspec` BigInt charlist codepoints, `erly-file-host-core`
  BigInt codepoints + EFILE_MIN/MAX time clamping,
  `erly-cluster-mutate` exit/3 OTP-28 version + max_heap_size map
  + flag-encoding bignum, `erly-erldist` atom_cache decode
  performance + handshake fail-loud), typed-error preservation
  (`erly-erldist-blocking` cookie validation,
  `erly-cluster-mutate` codec error wrapping), test-gap fills
  (badrpc symmetry, antipattern sweeps), and a high-leverage
  workspace-wide `with_adapter` doc/`#[doc(hidden)]` sweep (15
  sibling crates).
- **Substrate API additions.** `Node::exit_self(self_pid, reason)`
  added to both `erly-node-blocking` and `erly-node-tokio`,
  modeling OTP `exit/2` BIF self-suicide semantics
  (`bif.c:1748-1763` + `erl_proc_sig_queue.c:4758-4763`).
  `dispatch_exit_to_local` widened with `force_kill_on_normal: bool`.
  `docs/by-design.md` carries the consumer-facing rationale for
  the two-method shape. `#[doc(hidden)] Node::_test_inject_mailbox_event`
  added on `erly-node-tokio` so genserver-tokio tests can drive
  structured `MailboxEvent::GenCall` (the wire-decode path
  bypassed by local `Node::send`).
- **Antipattern sweeps.** `BindFailed` on `erly-node-blocking`
  widened from `io: io::Error` to `source: Box<dyn Error>` to
  stop stringifying TLS/EPMD typed errors;
  `erly-instrument-blocking::integer_term` gained BigInt fallback
  to match the cluster-mutate / `*_term`-helpers discipline; 11
  stale `rizer-*` references in fixtures and oracle comments
  swept to `erly-*`.
- **Flake fixes.** `erly-cluster-strategy` scripted-emitter
  half-closes on write then holds-open until client closes
  (loopback ordering race under cgroup-pids pressure);
  `erly-erldist-tls-tokio` test bind-with-retry helper resolves
  the `free_port` TOCTOU AddrInUse.
- **Audit hygiene.** All declines stanzaed in
  `~/audits/erly/false-positives.md` (hard vs soft with
  `Unlock:` lines). `needs-guidance.md` now empty (forward-only;
  three prior items resolved).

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
