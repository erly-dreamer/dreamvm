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

**Actionable backlog cleared -- residue is infra-/
trigger-gated.** The mutation-gap arc, the post-arc scope-doc-audit
wave, and the follow-on tail-clearing wave are all complete and
`just preflight`-green on `backlog-work` (branch not yet advanced
toward `main` -- maintainer's call). Every remaining backlog item
is now one of two kinds, neither appropriate to force autonomously:

- **Infra needing iterative BEAM validation:** the `erly-test-epmd`
  workspace-coordinator (latent EPMD leak). Decided direction is
  in `backlog.md`; it rewrites the shared `SHARED_EPMD` harness
  path, so it wants a hands-on preflight-validated session, not a
  fire-and-forget subagent.
- **Trigger-gated:** `erly-cluster-fanout` `fan_out_to`
  (per-query peer filter -- needs the primitive design + dist
  testing), the `erly-node-blocking` rex-handler hook (optional
  consistency seam so consumers can answer additional rex MFAs;
  `undef` stays the correct default -- see the crate scope doc's
  "Unsupported MFAs" analysis, and ADR 0035 for the inbound-seam
  precedent), `MockAdapter` modes 5/7/8, the per-crate deferrals
  below, multi-OTP fixtures, and the `-live`-tier host fleet.

The tail wave shipped: `erly-cprof` pause + scoped stop/restart,
`erly-fprof` start/stop/cpu_time, `erly-cluster-tokio` parity trio,
`erly-genserver` bridge continue-path + tokio trap_exit,
`erly-erpc-host` cast + typed exit shapes, `erly-node-blocking`
`DOP_PAYLOAD_EXIT2` (exit/2) and `DOP_SEND_SENDER` outbound
framing, and `erly-erldist-tls-tokio` up_pending classification.
See *Last completed*.

Pool workflow (`scripts/agent-pool-*.sh`,
`ERLY_POOL_BASE=backlog-work`): up to 3 sonnet subagents +
main-session orchestrator; subagents do codec/clients/tests/
scope-doc sync + oracle *code* (no BEAM); the orchestrator runs
BEAM steps (oracle regen + realotp) serially at merge and
cherry-picks each `agent-slot-N` onto `backlog-work`. Detail in
the `agent-pool-orchestration` memory.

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

**Post-arc scope-doc-audit wave + first buildout, then the
tail-clearing wave** (agent-slot pool, ~30 chunks across both,
all merged to `backlog-work`; both waves `just preflight`-green).
Together they cleared the entire actionable backlog. Wave one
cleared the standing scope-doc-audit / code-issue backlog and
shipped the two crates the mutation-gap arc surfaced:

- **Typed-error preservation** (CLAUDE.md stringify pitfall):
  relup/appup/app-resource `SourceParse` and beam-disasm
  `ChunkDecode` now carry the typed source; beam-format gained
  `IndexTableMalformed` for the misnamed index-table sites.
- **Capability fills:** trace-tokio now enforces `Limits` (reuses
  the blocking `LimitTracker`); childspec resolves multi-var
  `c_let`; file-host `write_file_info`; dets `lookup`; erl-term
  utf16/32 + signed + little/native + sub-byte segments;
  erl-rewrite RenameModule / RenameFunction / ConstantFold.
- **`erly-etf::compare_terms`** -- the workspace's canonical
  Erlang term-order comparator (oracle-backed vs OTP 29); wired
  into io-lib `~k` map sort and mnesia `ordered_set`.
- mnesia `current_state` DCD/DCL fold; release sys_config/vm_args;
  project-probe SCM URLs; cluster `code:which/1`. Scope-doc
  reconciliation: node-blocking, cluster-family, crashdump, mnesia
  (FALLBACK.BUP / secondary-index deferrals verified-stand).
  Sweeps: ZeroCreation unit test x16; EprofMfa/CprofMfa alias
  removal; with_adapter reframing; iter-guard (verified n/a).
- **Buildout (2 new crates):** `erly-inet-opts` (sans-io typed
  inet-option model, layer 3) and `erly-sys-tokio` (completes the
  sys codec/blocking/tokio triple, layer 5); then
  `net_kernel:setopts` wired via erly-inet-opts, closing the last
  net-kernel mutation deferral.

Wave two cleared the tail: `erly-cprof` pause + scoped
stop/restart; `erly-fprof` start/stop/cpu_time; `erly-cluster-tokio`
parity trio (code_which / ets_first_keys / nodes_connected);
`erly-genserver` bridge init-continue + tokio trap_exit;
`erly-erpc-host` cast + typed exit shapes; `erly-node-blocking`
flag-conditional `DOP_PAYLOAD_EXIT2` (exit/2) and `DOP_SEND_SENDER`
outbound framing; `erly-erldist-tls-tokio` up_pending
classification; and the dormant charlist-helper truncation
hardening. Several tasks returned honest no-ops (charlist
wire-divergence was an inverted premise; iter-guard sweep n/a) or
disciplined partials (erpc noconnection, genserver callback-continue
deferred with real blockers).

Each chunk: full tests + scope-doc sync; two carried regenerated
OTP-29 oracles (compare_terms, erl-term). Pool workflow +
gotchas in the `agent-pool-orchestration` memory.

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
