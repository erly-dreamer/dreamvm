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

**BIF codec mutation gap (arc).** Closing the documented
completeness gap where codec crates ship the query half of an OTP
module and route mutation BIFs to `-control` siblings that do not
exist (`backlog.md` "BIF codec mutation gap";
`scope-and-completeness.md` "BIF codec completeness"). No new
crates -- mutations land in the existing codec + `-blocking` +
`-tokio` triplet, per the `erly-supervisor` / `erly-sys`
precedent. DoD per crate: encoders + decoders + client methods +
encoding/decoding unit tests + mock-adapter reply tests (both
runtimes) + realotp round-trip + differential oracle regen +
scope-doc sync (mutation moved from Known-gaps/Out-of-scope into
Scope).

Ordered smallest-first so the template is proven before the
heavier codecs: **persistent-term (done)** -> **pg (done)** ->
**process-info (done)** -> **global (done)** -> **net-kernel
(done: set_net_ticktime + allow; ...)** -> **sys (done:
terminate/no_debug/change_code/remove; replace_state/install
fun-deferred; no -tokio sibling exists)** -> **app-runtime
(done: 17 lifecycle BIFs)** -> **code (done: 18 path+load
BIFs)**. Arc's remaining tail: `cprof` (pause/stop/restart --
a `-blocking`/`-tokio` lifecycle pair, different shape from the
codec triplets) and the non-mutation-gap backlog items
(typed-error un-stringifying in beam-disasm/relup/appup,
trace-tokio Limits enforcement, etc.).
See the `backlog.md` table for the full per-crate BIF lists.

Now run via the agent-slot pool (`scripts/agent-pool-*.sh`,
`ERLY_POOL_BASE=backlog-work`): up to 3 sonnet subagents in
parallel do codec + clients + tests + scope-doc sync + oracle
*code*; the orchestrator runs the BEAM steps (oracle regen +
realotp) serially at merge and cherry-picks each `agent-slot-N`
onto `backlog-work`. Keeping BEAM single-threaded avoids the
epmd/pid-ceiling contention.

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

**BIF-codec-mutation-gap arc -- 8 crates shipped** (5 solo, then
2 pool batches of 3). Each closed its codec's mutation BIFs in
the existing codec + `-blocking` (+ `-tokio` where it exists)
triplet, per the `erly-supervisor` precedent; every one carries
full tests + differential oracle + three-scope-doc sync, and
each made OTP-evidenced ship/defer judgments:

- **persistent-term** (`put`, `erase`), **pg** (`join`, `leave` +
  `LeaveOutcome`, `ensure_local` caveat) -- solo, reviewed.
- **process-info** (`process_flag/3`; `/2` reclassified
  out-of-domain -- ephemeral rex worker).
- **global** (`register_name/2`, `unregister_name/1`,
  `re_register_name/2`, `set_lock/1,2`, `del_lock/1,2` + `LockId`;
  resolve-fun / external-C-node forms deferred).
- **net-kernel** (`set_net_ticktime`, `allow` + typed outcomes;
  connect/disconnect/setopts/start/stop deferred with blockers --
  surfaced the "no typed inet-opts surface" backlog item).
- **sys** (`terminate`, `no_debug`, `change_code`, `remove`;
  `replace_state`/`install` fun-deferred; **no `-tokio` sibling
  exists** -- separate chunk).
- **app-runtime** (17 lifecycle BIFs + 5 types; raw AppSpec /
  legacy dist_ac deferred).
- **code** (18 path+load BIFs + 10 types; no deferrals).

Infra: ported dreamvm's agent-pool scripts with **btrfs reflink
target seeding** (~99.5% fewer physical writes per cold slot;
`chore(scripts)` commit). Workflow + gotchas in the
`agent-pool-orchestration` memory.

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
