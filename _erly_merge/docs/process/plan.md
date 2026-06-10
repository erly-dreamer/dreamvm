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

**External audit-triage round (2026-06-10, second pass).**
Processed a fresh external automated-audit batch of 23 per-crate
findings files in `~/audits/erly/findings/`, plus follow-on
cross-cutting sweeps and one latent-bug fix surfaced during
review:

- **Per-crate audit fixes (23 files closed).** Doc-drift sweeps
  (count-rot dropped, scope-doc enum-block sync, ADR + OTP
  citation refresh including a workspace-wide
  `rpcify_exception/1 lines 540-563` correction across 25
  sites), real fixes (`erly-erl-term` `?UNICODE` validation on
  raw chars in `lex_string` / `lex_char` / `lex_quoted_atom` +
  `/utf8` segment value guard before `u32` cast;
  `erly-trace-blocking` `dbg:stop_clear` migration to `dbg:stop`,
  `Pattern::Raw(Nil)` rejection, `integer_term` widened to `u8`
  to eliminate the `debug_assert` silent-truncation path;
  `erly-symbols` OTP-compatible `\NNN` octal escape emission,
  `ParseIntError` source preserved across Pid/Port/Mfa `FromStr`,
  `FromStr for Ref` paired with the existing `Display`,
  `Mfa::Display` written directly to the `Formatter` via
  `write_atom_name`; `erly-erldist-tokio` typed `Resolve` variant
  for DNS failure (no more 127.0.0.1 fabrication), tick-interval
  validation (rejects net_ticktime / tick_intensity combos that
  yield `Duration::ZERO`), `accept_with_timeout` actually awaits
  on the semaphore permit; `erly-crashdump` cache consistency on
  `parse_persistent_terms` / `parse_literals` + ParseWarning
  surfaced from lazy decode paths; `erly-net-kernel`
  proptest-shrink-past-cap fixed with `BigInt` fallback).
- **Workspace-wide sweeps.** `close() -> ShutdownResult` swept
  across 14 sibling `-tokio` capability clients (was discarded
  via `let _`); `NodeDown` variants plumbed `ClosedReason`
  through 16 sibling `-tokio` capability clients (was discarded
  via `{ label, .. }`).
- **Latent bug, post-audit.** `erly-rpc::SpawnReply::Spawned`
  unconditionally `remove()`d the pending entry, then re-inserted
  only on `AwaitingSpawn` match -- a duplicate or late `Spawned`
  against an entry already advanced to `AwaitingExecute` would
  destroy the entry and orphan the pending. Switched to a
  three-arm `match` (advance / put-back / drop). Test added.
- **Shared blocking connect reorder.** Moved
  `LocalCaller::try_from` ahead of `erly_erldist_blocking::connect`
  in `BlockingClient::connect`, so the `ZeroCreation` typed error
  fires before any EPMD lookup / TCP attempt. Earlier the check
  ran only after a successful handshake, which made the
  `ZeroCreation` arm unreachable from any standalone unit test.
  Now reachable across the 17 `-blocking` capability sites that
  share the connect path (test added for port-info-blocking;
  rest are sibling-similar).
- **Cluster API self-containment.** `erly-cluster-{tokio,blocking}`
  re-export `erly_etf::Term` and `erly_symbols::NodeName` at the
  crate root and alias `erly_net_kernel::NodeName` to
  `KernelNodeName` to resolve the type-name collision -- the
  canonical identity type wins the unqualified name; the
  net-kernel `Named|Ignored` sentinel takes the disambiguated
  alias.
- **Test infrastructure.** `Rpc::debug_pending_variant`
  (`#[doc(hidden)]`) added for state-transition pinning; oracle
  field-level slice per entity added (crashdump); `with-distribution`
  fixture reclassified as constructed-input (not oracle-differential).
- **Audit hygiene.** All declines stanzaed in
  `~/audits/erly/false-positives.md` (hard vs soft with
  `Unlock:` lines on the soft ones). Findings directory empty.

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
