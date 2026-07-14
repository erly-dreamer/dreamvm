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

**`erly-ei-print` -- the `ei_print_term` port (the `erl_call`
result-print direction).** New layer-2 sans-io crate, sibling to
`erly-ei-term` (which `erly-ei-term`'s scope doc already named as the
deferred print-direction sibling, leaning standalone). Faithful Rust
port of OTP's `ei_print_term` (`lib/erl_interface/src/misc/
ei_printterm.c`): formats one `erly_etf::Term` into the exact text
`erl_call` prints for an RPC result. Public surface
`print_term(&Term) -> String` and `write_term<W: fmt::Write>`.

- **Every arm ported** against the C source: atom quoting
  (`!islower` + `isalnum||_||@`, empty atom `''`); `%ld` integers;
  `ei_big_to_str` (decimal `<=64-bit` band vs `16#HEX` band with
  leading-zero suppression and the all-zero fallback); `%f`
  six-fractional-digit floats; the string-vs-integer-list tag
  dispatch (reconstructed from `erly-etf`'s own STRING_EXT encoder
  predicate, so `print_term(t) == ei_print_term(encode_term(t))` by
  construction); tuples; proper / nested / improper lists; `#{=>}`
  maps; `#Bin<...>` binaries with BINPRINTSIZE=30 truncation;
  `#Bits<...>` bitstrings with the trailing `value:bits` partial
  byte; pids / ports / refs; export + closure funs.
- **Two load-bearing OTP quirks reproduced** (both caught by the
  oracle / fresh-eyes review, both verified against live `libei`):
  `print_string` reads each byte into a SIGNED `int`, so bytes
  `>= 0x80` sign-extend and render `\xffffffNN`; and pid/port/ref
  identity words print with SIGNED `%d`, so bit-31-set words render
  negative (and `port.id` is 64-bit truncated to its low 32 bits
  first). Both matter for real distributed `erl_call` results
  (random 32-bit creations / ref words). Recorded in
  `docs/upstream-footguns.md`.
- **Differential oracle (ADR 0008).** `gen-ei-print-oracle` compiles
  `oracles/ei-print/probe.c` against the pinned OTP `libei`, drives
  the real `ei_print_term` (via `ei_s_print_term`, same `print_term`
  core) over a 66-case `Term` corpus fed as version-less ETF hex, and
  captures the text. The oracle test decodes each term and asserts
  `print_term` matches string-for-string. `NativeRecord` (no `ei`
  arm) renders as an additive `#Record{...}` -- the one documented
  non-`ei` output (`docs/by-design.md`).
- Scope doc `docs/crates/erly-ei-print.md` (Status: ready, v0.1);
  roadmap row; layer-2 map + workspace-member registration. 34 unit
  tests + oracle; `just preflight` green. Fresh-eyes review found one
  Critical (the signed-`%d` identity divergence) -- fixed in-scope
  with corpus + unit-test coverage before landing.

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
