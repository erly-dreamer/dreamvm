# Ecosystem citizenship

Rizer ships into the BEAM ecosystem and depends on it for its
correctness ground truth. Being a good citizen is part of what
production-grade means; the toolbox claim above other axes
rests on the ecosystem trusting our outputs and our reads.

## File OTP issues upstream when we find them

Differential testing against `binary_to_term/1`,
`beam_lib:chunks/2`, real EPMD, and real distribution sessions
sometimes surfaces OTP doc ambiguities, undocumented behaviours,
or regressions the docs do not cover. When that happens, we
report it.

Our differential tests are not just internal validation; they
are a quiet correctness oracle for the wider ecosystem. The
shape:

- A scope-doc *Open questions* entry that traces to "the OTP
  source says X but the docs say Y" gets cross-referenced with
  the upstream issue once filed.
- The OTP issue tracker is `github.com/erlang/otp/issues`. We
  link to it from the scope doc; the scope doc links back to
  our test that exposed the question.
- We do not block a release on upstream; if the OTP behaviour
  is the canonical reference, we match it and note the doc gap.

Two project-wide docs collect findings outside the per-scope-doc
references:

- `docs/upstream-issues.md` -- outward-facing list of things we'd
  file (or have filed) with upstream projects. Status per entry:
  `noted`, `filed: <url>`, or `fixed: <release>`.
- `docs/upstream-footguns.md` -- inward-facing audit checklist of
  OTP / ecosystem behaviours that surprised us, with pointers to
  where we mitigated them in our code. Scanned by reviewer /
  auditor agents periodically; bar is "really unintuitive," not
  "every little thing."

Some findings live in both -- the footgun is real on our side AND
upstream should clarify the contract.

## Cite OTP source as authority

When an ADR or a scope doc hinges on a behaviour, the local OTP
source (`~/github/erlang/otp/`) and the published OTP docs are
the reference. We do not rely on memory or training data for
protocol shapes, chunk layouts, ETF tag tables, or BEAM
internals.

The cite shape that has worked: a scope doc points at
`lib/X/src/Y.erl:NNN` for a specific behaviour, and the test
that verifies it links to the same line. When the OTP source
moves (a refactor between OTP 26 and 27), the scope doc and
the test get updated together.

If a behaviour has no source-level cite available, we say so
explicitly rather than assert from memory. ADR 0008 ("no
fabrication") backs this up: an uncertain claim is documented
as uncertain, not asserted.

## Stay compatible with what tools expect

When our outputs are consumable by other tools, we follow the
canonical format rather than inventing parallel ones. Examples:

- ETF outputs we produce are decodable by stock OTP. We do not
  invent a "rizer-ETF" variant.
- BEAM bytes we emit are loadable by stock BEAM. We do not
  invent a "rizer-BEAM" variant.
- Diagnostic shapes we ship match LSP types when feeding into
  an LSP server, match SARIF or JUnit when feeding CI.

If a canonical format has a real defect that a downstream
consumer would care about, that is an upstream conversation
(`File OTP issues upstream`), not a parallel format.

## Be honest about scope

The "see X for that" list in `posture.md` is what good
citizenship looks like in writing: pointing users at the right
tool for their actual need, even when that tool is not us.

Examples in active use:

- `rustler` for Rust-in-Erlang FFI. We are the inverse
  direction.
- `gleam` as a BEAM language. We serve languages; we do not
  compete.
- `dialyzer`, `eqWAlizer`, `diarizer` for working static
  analysers today. We may grow analyser tooling in the
  workspace, but we do not pose as one.
- ELP for Erlang LSP. We may produce LSP servers for our own
  analysers; we are not an LSP framework.

When a user asks "does rizer do X" and X is genuinely served
better elsewhere, the right answer is the pointer, not a
half-feature in our crate.

## Host crates and OTP protocol compatibility

Host crates implement OTP-side server protocols. Their
scope docs MUST pin the supported OTP version range
explicitly (e.g. `Peer-OTP: 25.0+, with explicit
verification on 25.x and 26.x`). The `pg` protocol changed
materially between OTP 22 and 23; the `global` protocol has
had multiple revisions; the gen_server / supervisor system-
message protocols evolved across OTP 21/22/23/25. Hosts MUST
explicitly enumerate what they support and what they don't,
per the no-silent-OTP-drift discipline.

## No silent OTP-version drift

When an OTP release changes a format or protocol we depend on
(a new `Dbgi` backend tag, a new dist capability flag, a
renumbered ETF tag, a new `DFLAG_*` bit), we acknowledge it in
the affected crate's scope doc and bump the supported range
deliberately. We do not silently follow the latest.

The shape:

- The scope doc names the supported OTP range explicitly
  ("OTP 26 through OTP 28").
- The fixture-generation toolchain in `mise.toml` is at the
  current end of the range; the floor is what `ParsedBeam`
  accepts.
- A new OTP release that changes a format gets a scope-doc
  bump and a fixture regeneration, both in one commit.
- A new OTP release that *adds* a feature we do not yet
  decode does not break us; the decoder rejects the unknown
  tag with a typed error and the scope doc gains an *Open
  question* about wiring it in.

## Same-direction work with `diarizer`

Sister project. Many disciplines (real fixtures, BDD analysis,
salsa wiring) were forged there. Code may flow in either
direction. The discipline:

- Borrowing from diarizer is fine as a starting point.
- Assuming diarizer and rizer stay in sync is not. They
  will diverge; rizer's posture stands on its own.
- Memories or scope-doc claims of the form "rizer matches
  diarizer's choice for X" are framed as parallel evolution,
  not authority. Diarizer is not a specification we conform
  to.

This was an explicit early correction; preserving it as a
durable note here.

## Implications for triage

- Findings that surface OTP-side ambiguities or doc gaps:
  capture in a scope-doc *Open questions* entry, file the OTP
  issue, link both ways. Not standalone work.
- Proposals to invent a "rizer-flavoured" variant of a
  canonical format: declined; the reasoning is here.
- Proposals to silently bump a supported OTP range: declined;
  the bump is a deliberate scope-doc edit with regenerated
  fixtures.
- Proposals to position rizer's analyser tooling as a
  Dialyzer / diarizer competitor in messaging: declined; the
  audience is tool builders building analysers, not analyser
  end-users.
