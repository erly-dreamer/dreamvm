# Cross-crate prose / by-design drift -- axis-2 batch 3, 2026-06

## Methodology

Same methodology as batches 1 and 2. Read each target document
end-to-end noting: stale code citations; stale ADR references;
stale cross-crate references (renamed/deleted crates); forward-looking
framing for shipped work; outside-repo path references; patterns
described that the code no longer follows. Spot-checked specific code
and crate claims against source files and scope docs. Did NOT re-sweep
scope-doc-vs-code drift -- that is axis-1's territory. Did NOT re-audit
files already swept in batches 1 and 2 (00-overview.md, 01-architecture.md,
02-roadmap.md, 06-concurrency-direction.md, 07-concurrency-patterns.md),
though new ROT found in those files is noted where observed.

Documents covered:

- `docs/by-design.md` (entire file, excluding batch-1-already-fixed
  entries for Findings 1-5 and 7-12)
- `docs/stewardship/scope-and-completeness.md`
- `docs/stewardship/trust-model.md`
- `docs/stewardship/resilience.md`
- `docs/stewardship/performance-bar.md`
- `docs/stewardship/test-discipline.md`
- `docs/stewardship/simplicity.md`
- `docs/stewardship/ecosystem-citizenship.md`
- `docs/stewardship/substrate-conformance.md`
- `docs/stewardship/multi-otp-fixtures.md`
- `docs/stewardship/peer-otp-range.md`
- `docs/stewardship/triage.md`
- `docs/upstream-footguns.md`
- `docs/upstream-issues.md`
- `docs/design/03-axes-of-growth.md`
- `docs/design/04-analysis-substrate.md`
- `docs/design/08-cluster-member-walkthrough.md`
- `docs/design/glossary.md`

## Findings

### docs/by-design.md

**Finding 1: "When `erly-erl-term` lands" -- already shipped**

- Lines 238-241: "When `erly-erl-term` lands and the three crates
  gain `from_source_bytes`, they will gain optional source-position
  tracking via that crate; until then, no-`Anno` is honest about
  what the input shape can carry."
- `erly-erl-term` is `Status: ready`. All three named crates
  (`erly-appup`, `erly-relup`, `erly-release`) now have
  `from_source_bytes` (confirmed: `erly-appup::from_source_bytes` at
  `crates/erly-appup/src/lib.rs:67`; `erly-relup::from_source_bytes`
  at `crates/erly-relup/src/lib.rs:85`; `erly-release` composes
  `erly_erl_term::parse_term` directly at
  `crates/erly-release/src/lib.rs:76`).
- Severity: **drift** (forward-looking language on shipped work)
- Resolution: rewrite to past tense: "`erly-erl-term` shipped; all
  three crates now offer `from_source_bytes` with optional
  source-position tracking."

**Finding 2: bare `false-positives.md` reference is an outside-repo path**

- Line 1638: "(`false-positives.md`: erly-spec-lower F-0002)"
- `false-positives.md` does not exist in this repository
  (`find docs/ -name "false-positives.md"` returns empty). This is
  a reference to an outside-repo audit artifact. Batch 1 Findings 1
  cleaned the two path-qualified occurrences at the former lines
  1608-1609 and 1665-1666; this bare filename reference at line 1638
  was not caught in that sweep.
- Severity: **discipline** (outside-repo path in committed doc, same
  class as batch 1 Finding 1)
- Resolution: remove the parenthetical "(false-positives.md:
  erly-spec-lower F-0002)" or replace with inline prose referencing
  the audit finding generically ("an axis-1 audit finding").

**Finding 3: NodeSubstrate seam entry lists only three host-core
retrofits as "done" -- seven have shipped**

- Lines 919-920: "This is why the host-fleet `-core` retrofit
  (`file-host`, `code-host`, `pg-host` done) is the right shape..."
- The full set of shipped `-core` crates is: `erly-file-host-core`,
  `erly-code-host-core`, `erly-pg-host-core`, `erly-global-host-core`,
  `erly-genserver-core`, `erly-io-host-core`, `erly-supervisor-host-core`.
  `erly-erpc-host-{blocking,tokio}` followed as the ADR-0035 buildout.
  The "done" list is four retrofits short.
- This is a partial fix of batch 1 Finding 4 (which found "`file-host`,
  `code-host` done; `pg-host` next" -- pg-host was added but the full
  fleet was not). The entry is still significantly stale.
- Severity: **drift** (a reader would think only three cores exist)
- Resolution: update to name all eight as done:
  "`file-host`, `code-host`, `pg-host`, `global-host`, `genserver`,
  `io-host`, `supervisor-host` done; `erpc-host` followed via the
  ADR-0035 event-seam extension."

---

### docs/design/03-axes-of-growth.md

**Finding 4: Axes 4, 5, 6, 7 all say "Started: none" --
substantial work has shipped on all four**

- Axis 4 (Static analysis breadth), line 84: "**Started:** none in
  erly; callgraph / typesig / dataflow are deferred until a concrete
  analyser consumer wires onto the substrate."
- Axis 5 (Cluster operations), line 121: "**Started:** none."
- Axis 6 (Forensics and post-mortem), line 140: "**Started:** none."
- Axis 7 (Source-level tooling), line 156: "**Started:** none in erly;
  prior-art source-analysis crates..."

Actual state per `crates/`:

- **Axis 4:** `erly-spec`, `erly-spec-lower`, `erly-types`,
  `erly-types-stdlib`, `erly-beam-diff` are all `Status: ready`.
- **Axis 5:** `erly-cluster`, `erly-cluster-blocking`,
  `erly-cluster-tokio`, `erly-cluster-fanout`, `erly-cluster-mutate`,
  `erly-cluster-strategy` are all `Status: ready`.
- **Axis 6:** `erly-crashdump`, `erly-dets`, `erly-disk-log`,
  `erly-fprof`, `erly-eprof`, `erly-cprof`, `erly-msacc`, `erly-ttb`,
  and their `-blocking` / `-tokio` siblings are all `Status: ready`.
- **Axis 7:** `erly-source`, `erly-edoc`, `erly-exdoc`,
  `erly-elixir-quoted`, `erly-elixir-dbgi`, `erly-elixir-spec`,
  `erly-behaviours`, `erly-project`, `erly-project-lock`,
  `erly-project-probe`, `erly-erl-ast`, `erly-erl-rewrite`,
  `erly-core-erlang`, `erly-gleam-cache` are all `Status: ready`.

The "Started: none" labels are comprehensively wrong for all four axes.

- Severity: **drift** (significant; a tool builder reading the axes doc
  would conclude none of the major axis bodies have shipped)
- Resolution: update each "**Started:**" block to list the shipped
  crates. For axes with clear "ceiling" vs "anticipated" distinctions,
  retain those; only the "Started" claim needs updating.

---

### docs/design/04-analysis-substrate.md

**Finding 5: "Status and sequencing" describes `erly-types` as
current in-progress work -- it has shipped, and `erly-spec-lower`
also shipped but is not mentioned**

- Lines 135-141: "`erly-types` (+ `erly-types-stdlib`) is the current
  substrate work; see `docs/process/plan.md` for the immediate item
  and `docs/design/02-roadmap.md` for the tier's place in the roadmap.
  Items 2-5 are anticipated entries with the trigger named above:
  build when an analyzer (or another concrete consumer) is being wired
  onto the substrate, so the design is validated against real use
  rather than guessed."
- `erly-types` and `erly-types-stdlib` are both `Status: ready (v0.1)`.
  `erly-spec-lower` (the semantic bridge from `TypeExpr` to lattice
  `Type`s, described as tier "1b" in this same doc) is also
  `Status: ready (v0.1)` at `docs/crates/erly-spec-lower.md`. The
  section frames tier 1 as the current work, but tiers 1 and 1b are
  both complete.
- Severity: **drift** (the section reads as if this is the active
  buildout, not completed work)
- Resolution: rewrite "Status and sequencing" to reflect that tiers 1
  (`erly-types`, `erly-types-stdlib`) and 1b (`erly-spec-lower`) have
  shipped. Items 2-5 remain anticipated. The trigger for those
  remains "a concrete analyser consumer wires onto the substrate."

---

### docs/design/08-cluster-member-walkthrough.md

**Finding 6: Document header declares the walkthrough "not buildable
today" and all named crates "not implemented yet" -- all have shipped**

- Lines 3-10: "> **Status: target shape, not buildable today.** This
  walkthrough references crates that exist as drafted scope docs but
  have not been implemented yet: `erly-node-tokio`,
  `erly-genserver-tokio`, `erly-supervisor-host-tokio`,
  `erly-pg-host-tokio`. The example sketches the shape these crates
  will compose into. Per the buildout plan, those crates land across
  Waves 5 -- 8. Read this doc as design intent; do not paste-and-run."
- All four named crates exist and are `Status: ready`:
  `erly-node-tokio` (`docs/crates/erly-node-tokio.md`: "Status:
  ready (v0.1)"); `erly-genserver-tokio` ("Status: ready");
  `erly-supervisor-host-tokio` ("Status: ready");
  `erly-pg-host-tokio` ("Status: ready").
- Severity: **drift** (the header discourages running code that
  actually works; a tool builder would skip usable docs)
- Immediate-fix flag: this warning is actively harmful. Someone
  reaching for the walkthrough is told not to run code that is
  production-ready. Recommend removing or rewriting the header block
  before the next release.
- Resolution: remove the "target shape, not buildable today" banner.
  Replace with a brief note that the walkthrough shows the tokio path
  and that all crates referenced are `Status: ready`. The blocking
  variant at the bottom is also accurate.

**Finding 7: "Where to go next" section marks all scope-doc links as
"(future)" -- those scope docs all exist**

- Lines 409-420: The "Where to go next" bullets list
  `docs/crates/erly-node-tokio.md` (future),
  `docs/crates/erly-genserver-tokio.md` (future),
  `docs/crates/erly-supervisor-host-tokio.md` (future),
  `docs/crates/erly-pg-host-tokio.md` (future), followed by "This
  walkthrough will be revisited as the host crates land and the
  scope-doc references above materialise."
- All four scope docs exist at `docs/crates/`.
- Severity: **drift** (same root as Finding 6; the "future" labels
  and the closing note are stale)
- Resolution: remove the "(future)" qualifiers and the "will be
  revisited" note; replace with plain cross-reference links.

**Finding 8: "Blocking variant" section references `ADR 0023:
CallReply::Defer` -- the SpawnHandler mechanism was removed by
ADR 0035; the Defer pattern reference is separately confusing**

- Lines 399-401: "the gen_server `CallReply::Defer` pattern, ADR 0023:
  the worker channels the `Send` `GenCallEnvelope` + reply back to the
  drive thread, which calls `Node::reply_gen_call`"
- This is a mechanics description for the blocking gen_server path.
  ADR 0023 established the deferred-reply *principle* (node owns no
  executor; consumers compose). The `SpawnHandler` mechanism ADR 0023
  originally described was removed by ADR 0035. The blocking gen_server
  walkthrough's reference to ADR 0023 in this context implies ADR 0023
  specifies the `CallReply::Defer` machinery -- it specifies the
  principle, not the gen_server callback shape. The reference is
  misleading in the post-ADR-0035 world.
- Severity: **cosmetic drift** (the description is accurate about
  *what* happens; the ADR citation is misleading about *why*)
- Resolution: remove the "ADR 0023:" citation from this sentence or
  replace with "the consumer-controlled deferred-reply principle
  (ADR 0023, mechanism per genserver-blocking implementation)."

---

### docs/design/glossary.md

**Finding 9: Foundation-tier example includes `erly-iff` -- phantom
crate**

- Line 12: "Examples: `erly-symbols`, `erly-etf`, `erly-iff`. No
  runtime, no I/O."
- `erly-iff` does not exist as a standalone workspace crate. IFF
  parsing is implemented as the `iff` module inside `erly-beam-format`
  (confirmed: `crates/erly-beam-format/src/lib.rs`). This is the same
  finding as batch 2 Finding 14 in `06-concurrency-direction.md`; the
  phantom name propagated separately into the glossary.
- Severity: **stale crate name** (phantom crate in the tier example)
- Resolution: replace `erly-iff` with `erly-beam-format` or just
  `erly-beam-format`, `erly-cookie` (which are distinct foundation crates).

**Finding 10: "Rewrite vs port" entry says the ownership model choice
"surfaces during the host-tier-1 buildout" -- choice was made,
crate shipped**

- Lines 147-148: "The choice surfaces during the host-tier-1 buildout,
  which stabilises the API surface first."
- `erly-node-tokio` is `Status: ready (v0.1)` and uses
  `Arc<tokio::sync::Mutex<NodeCore>>`. The choice was made. Same drift
  class as batch 1 Findings 2 and 12, batch 2 Findings 7 and 13; the
  same forward-looking language entered the glossary as well.
- Severity: **drift** (the glossary entry should name the chosen
  approach, not present it as an open future decision)
- Resolution: update to: "The choice was made: `Arc<Mutex<NodeCore>>`
  -- straight ownership translation with a per-drive-loop lock acquire.
  The actor pattern was considered and declined. Detail in ADR 0028."

**Finding 11: MSRV entry says "Updated to 1.75 for `trait-variant`"
-- current MSRV is 1.88**

- Line 231: "Updated to 1.75 for `trait-variant` (async-fn-in-trait)
  support."
- ADR 0033 set MSRV to 1.85 for edition 2024, amended to 1.88 for
  let-chain support. `Cargo.toml` confirms: `rust-version = "1.88"`.
  The 1.75 pin is three major bumps out of date.
- Severity: **drift** (a reader using the glossary as a reference
  would target the wrong Rust version)
- Resolution: update to "Current MSRV: 1.88 (edition 2024, let-chain
  support -- ADR 0033 set 1.85, amended to 1.88). The workspace was
  originally on 1.75 for `trait-variant` / RPITIT; both are superseded
  by the current MSRV."

---

### docs/stewardship/scope-and-completeness.md

**Finding 12: "Drift" subsection describes a future cleanup sweep
for control/runner entries -- the sweep is already done**

- Lines 360-370: "Some pre-existing scope docs say 'this control /
  runner adapter is deferred until a consumer surfaces' (e.g.
  `erly-cprof::erly-cprof-control`, `erly-eprof::erly-eprof-control`).
  Under the toolbox philosophy this is too conservative for clean
  live-adapter shapes; they are candidates, not 'waiting on a consumer.'
  A future cleanup sweep should walk the existing scope docs and
  reclassify the runner / control / live entries as `candidate` per
  the roadmap status tier."
- The sweep is complete. Both scope docs now say "candidate" not
  "deferred until a consumer surfaces" (confirmed:
  `docs/crates/erly-cprof.md` line 225 -- "candidate";
  `docs/crates/erly-eprof.md` line 328 -- "candidate").
- Severity: **stale** (the "future cleanup sweep" has already happened;
  the call-to-action is moot)
- Resolution: rewrite or remove the "Drift" subsection. Either drop it
  (the problem it described is resolved) or convert to a retrospective
  note: "this reclassification was completed; `candidate` is now the
  correct status tier for deferred-but-viable live-adapter shapes."

---

### docs/stewardship/trust-model.md

No findings. All crate names resolve; ADR references resolve; the
host-crate section accurately describes the shipped host-crate trust
model. The "shared-service-mode.md" forward reference is deliberately
framed as a future direction, not a stale anticipation.

---

### docs/stewardship/resilience.md

No findings. ADR references (0030) resolve. The cancellation safety
section is accurate against the shipped async API. The blocking pool
no-tracing statement ("The blocking pool may opt in if a consumer
surfaces a debuggability need") is still accurate --
`erly-dist-pool-blocking`'s Cargo.toml has no `tracing` dependency.
No outside-repo paths.

---

### docs/stewardship/performance-bar.md

No findings. Pool crate names (`erly-dist-pool-blocking`,
`erly-dist-pool-tokio`) resolve. ADR 0030 reference resolves. The
Raspberry Pi idle-draw constraint is accurate against the pool
implementations. No cross-crate name drift.

---

### docs/stewardship/test-discipline.md

No findings. Crate names resolve across all sections. The live-tests
section accurately reflects the OtpFixture self-skip pattern in code.
ADR 0008, ADR 0016 references resolve. Async testing discipline
section accurately describes the mock and sibling-equivalence
capabilities.

---

### docs/stewardship/simplicity.md

No findings. ADR citations (0004, 0007, 0009, 0017, 0029) resolve.
The outbound-queue pattern is consistent with `erly-rpc::Rpc`
(confirmed: `struct Rpc { outbound: VecDeque<DistMessage> }` in
`crates/erly-rpc/src/state.rs`). No outside-repo paths.

---

### docs/stewardship/ecosystem-citizenship.md

No findings. No phantom crate names. ADR and crate cross-references
resolve. The "shared-service-mode.md" forward reference is correctly
framed as a future direction. No outside-repo paths.

---

### docs/stewardship/substrate-conformance.md

No findings. ADR 0034 reference resolves. `erly-node-blocking` and
`erly-node-tokio` exist and are `Status: ready`. Coverage counts (27
pinned scenarios / 24 OTP-cited rules) reference the scope doc
which is axis-1 territory; no drift in the stewardship doc itself.
The "DREAM post-v0.5" forward reference is appropriately framed.

---

### docs/stewardship/multi-otp-fixtures.md

No findings. No crate names cited by crate path. xtask commands are
template references, not specific crate names. No outside-repo paths.

---

### docs/stewardship/peer-otp-range.md

No findings. The "Current default rows" (OTP 26.2.5.21, 27.3.4.12,
28.5, 29.0.1) match `otp-matrix.toml` exactly. `mise.toml` confirms
`erlang = "29.0.1"` as the canonical pin. No crate names cited. No
outside-repo paths.

---

### docs/stewardship/triage.md

No findings. ADR references resolve (0002, 0003, 0004, 0005, 0007,
0008, 0028, 0029, 0030, 0031, 0032). The routing rules are abstract
enough not to drift with crate names. No outside-repo paths.

---

### docs/upstream-footguns.md

No findings. Sibling project mentions (`rizer-callgraph`,
`rizer-explorer`) are allowed under the no-outside-repo-paths
discipline (project names, not file paths). All crate references
resolve. No outside-repo file paths. No phantom crate names.

---

### docs/upstream-issues.md

No findings. All four entries are clearly status-labelled. The
`noted` status entries are honest about not yet being filed. No
crate names or ADR references that could drift.

---

## Summary

- Documents clean: 10 (trust-model.md, resilience.md,
  performance-bar.md, test-discipline.md, simplicity.md,
  ecosystem-citizenship.md, substrate-conformance.md,
  multi-otp-fixtures.md, peer-otp-range.md, triage.md,
  upstream-footguns.md, upstream-issues.md)
- Documents with drift: 5 (by-design.md, 03-axes-of-growth.md,
  04-analysis-substrate.md, 08-cluster-member-walkthrough.md,
  glossary.md, scope-and-completeness.md)
- Total findings: 12
  - discipline (outside-repo path): 1 (Finding 2)
  - drift (forward-looking language on shipped work): 6
    (Findings 1, 3, 5, 6, 7, 10)
  - drift (stale crate name / phantom crate): 2 (Findings 4, 9)
  - stale (completed work framed as future): 2 (Findings 8, 12)
  - drift (factual divergence -- version number): 1 (Finding 11)

## Immediate-fix flags

Finding 6 (08-cluster-member-walkthrough.md header) is flagged for
immediate fix. The "not buildable today" banner on a document
describing four `Status: ready` crates is actively harmful to tool
builders who read the doc and conclude the crates are unavailable.

## Cross-cutting patterns observed

1. **The "Started: none" axes labels in 03-axes-of-growth.md are the
   most significant single finding.** Four of eight axes are marked as
   unstarted when substantial bodies of work have shipped on each. The
   doc was written as a framework before any crates in those domains
   existed; it was never updated after the crates shipped. Finding 4
   covers all four axes in one resolution.

2. **The 08-cluster-member-walkthrough.md drift is the highest
   end-user impact.** It is the single doc that a first-time tool
   builder would consult when trying to build a Rust-side BEAM node,
   and it tells them the crates are not ready. The immediate-fix flag
   on Finding 6 reflects this.

3. **Phantom-crate propagation.** `erly-iff` appeared in batch 2
   Finding 14 (06-concurrency-direction.md) and again here in
   Finding 9 (glossary.md). Both docs were written around the same
   time from the same design vocabulary; the phantom propagated via
   template-copying. When the batch 2 fix lands, the glossary fix
   should land in the same pass.

4. **"Choice surfaces during the host-tier-1 buildout" is a
   recurring phrase.** Batch 1 Findings 2 and 12, batch 2 Findings
   7 and 13, and now Finding 10 (glossary.md) all share the same
   root: the node-tokio ownership-model description was written before
   the decision was made and propagated across several docs. Each
   site needs a one-line update to name the chosen model.
