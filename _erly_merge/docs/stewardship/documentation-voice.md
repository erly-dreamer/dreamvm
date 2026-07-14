# Documentation voice

How erly's public-facing documentation is written. Public-facing
means any surface a crates.io or docs.rs reader sees: the crate-root
`//!` docs, item-level rustdoc, the top-level README, and the short
note in `CONTRIBUTING.md`. The internal scope docs at
`docs/crates/<name>.md` are maintainer-facing and follow different
rules (see *Public vs internal* below).

This is the reference behind every polish pass and every subagent
brief. The aim is a voice that feels like good Elixir community
documentation: calm, complete, and approachable, with no assumption
that the reader already knows the implementation's history.

## Audiences

Two primary readers, plus a maintainer:

1. **A Rust developer who needs BEAM-adjacent tooling.** Building a
   profiler, parser, analysis tool, or cluster explorer in Rust.
   Likely unfamiliar with BEAM internals.
2. **A BEAM developer (Erlang, Elixir, or Gleam) who wants Rust-side
   access.** Wants typed access to supervisor state, a Rust CLI that
   walks crash dumps, an async cluster introspection client. Likely
   unfamiliar with Rust idioms like traits, sans-io, or async runtimes.
3. **A maintainer or contributor to erly.** Reads the internal docs
   tree, not the rustdoc.

Pick one primary reader per crate and lead with it. The other
audience is bridged by a short *Background* section that explains the
concept they're missing (see *Bridging* below). The README is the
only surface that addresses both at once.

## Crate rustdoc structure

A crate's `//!` docs land on the crates.io and docs.rs page in this
order:

1. **Purpose.** One short paragraph opening with what the reader can
   do. Lead with the verb: *decode*, *drive*, *parse*, *wrap*. If you
   cannot find the verb, the crate may be shapeless.
2. **Smallest useful example.** A `no_run` doctest when practical.
   Stateful examples that need a live peer use `no_run`; examples
   that cannot even compile without external state use `ignore`.
3. **Background.** Two or three sentences on the BEAM or Rust concept
   behind the crate, written for the non-primary audience. Skip if
   the crate is self-evident (a `Sha256` crate needs no background).
4. **Main concepts and entry points.** Which type or function fits
   which job. A short list or a paragraph, not an essay.
5. **Cross-links.** The parent codec, sibling clients (`-blocking`
   and `-tokio`), related formats. Helps a reader navigate the
   toolbox.
6. **Runtime stance and limitations.** Sans-io or runtime-bound.
   Feature flags. The one or two things the crate deliberately does
   not do, stated plainly.

Item-level rustdoc (`///`) documents behavior not obvious from the
signature. Use the standard sections where applicable: `# Examples`,
`# Errors`, `# Panics`, `# Safety`, `# Cancellation`. Repeat parameter
and return types only when rustdoc's auto-render does not already
show them.

## Voice

- Start with what the reader can do. The first sentence is the most
  important one on the page.
- Prefer short, concrete sentences and ordinary words.
- Be warm without performing enthusiasm. Exclamation marks and words
  like *powerful*, *amazing*, *awesome* do not appear in this voice.
- State limitations directly and give the next useful action.
- Let evidence carry important claims. If something is fast, name the
  workload. If something is correct against OTP, name the version.
- Do not announce that a claim is honest, real, exact, faithful, or
  verified. State the behavior; the reader will judge.

## Bridging

When a crate touches a concept the primary audience may not know,
explain it inline in two or three sentences. Do not link out to the
internal docs tree (those links are dead on crates.io).

- **BEAM term for a Rust reader:** explain the OTP concept in Rust
  vocabulary. *Erlang's `term_to_binary/1` (the function that
  serializes any Erlang value to bytes, roughly serde for the BEAM)*.
- **Rust term for a BEAM reader:** explain the idiom in BEAM
  vocabulary. *Sans-io means the codec takes bytes in and gives
  values out, without owning a socket or a runtime; your code drives
  it, the same way a gen_server's handle_info callback is driven by
  the VM rather than calling recv on a socket directly.*

The bridging is part of the *Background* section, not a separate
glossary. Each crate owns its own first-principles bridge.

## Sans-io and the codec/client triplet

Several recurring patterns appear across many crates. The phrasing
should be consistent so a reader who learns it once recognizes it
everywhere.

**Sans-io.** A sans-io crate takes bytes in and gives typed values
out, with no socket, no runtime, and no internal threads. Your code
owns the I/O and feeds bytes to the codec when they arrive. The
benefit is runtime neutrality: the same codec works under blocking
I/O, tokio, or any custom runtime.

**Codec / client triplet.** Many OTP BIF surfaces ship as three
crates. The bare-name codec (for example `erly-supervisor`) owns the
wire shapes and typed replies, with no I/O. The `-blocking` sibling
(for example `erly-supervisor-blocking`) drives the codec over a
blocking dist connection. The `-tokio` sibling drives it over a
tokio adapter. A consumer who wants full control uses the codec; one
who wants typed replies without ceremony uses a client.

When a crate is part of a triplet, name the siblings in the
*Cross-links* section so a reader can navigate.

## Smells to remove

The following recur in agent-generated prose. Remove them on sight:

- **Repeating the thesis in several forms before showing the API.**
  One sentence of purpose, then the example.
- **Meta-narration about reviews, audits, sweeps, dates, or status
  flips.** Phrases like *the 2026-06 sweep found*, *axis-4 batch*,
  *originally deferred then closed* belong in maintainer docs, never
  in rustdoc.
- **ADR-number dropping as shorthand.** A crates.io reader does not
  know what ADR 0017 is. Cite an ADR only when it constrains the
  public API in a way the user needs to know, and even then, name
  the constraint rather than the number.
- **Filler intensifiers.** *Load-bearing*, *keystone*, *the whole
  point*, *faithful*, *production-grade*, *honest*. Each is a
  missed opportunity to name the actual behavior or tradeoff.
- **Long parenthetical defenses** against objections the reader has
  not raised. State the limitation; move on.
- **Milestone, status, or roadmap framing** in API documentation.
  *Currently*, *for now*, *until v0.2*, *will be added when*.
- **Dead links to the internal docs tree.** `See docs/crates/...`
  rots the moment the crate publishes.

## Public vs internal

The crate's `//!` rustdoc and item-level `///` docs are user-facing.
They must stand on their own without referencing internal paths.

The scope doc at `docs/crates/<name>.md` is maintainer-facing. It
owns:

- *Out of scope*, with the out-of-domain vs deferred distinction and
  concrete engineering reasons.
- *Performance budget*, with the workload and the measured numbers.
- *Test strategy*, naming the fixtures and oracles that back the
  crate.
- *Open questions*, where the design is genuinely unsettled.
- *Design notes*, citing ADRs and OTP source for decisions that
  constrain the implementation.

None of that belongs in user-facing rustdoc. When polish work ports
content from a scope doc into rustdoc, it ports only the user-
relevant slice (usually the purpose, the example, and the concepts),
not the maintainer-accountability content.

A one-line note at the top of `docs/crates/README.md` marks the
directory internal-facing so the boundary is explicit.

## Review test

Before keeping a paragraph in user-facing rustdoc, ask:

- Does it help the reader use this crate?
- Would it make sense to someone who has never read the internal
  docs tree?
- Does it say what happens, or insist the design is good?
- Can a code example or a cross-link replace it?
- Does it lean on a filler intensifier where a concrete behavior
  would do?

If a paragraph does not survive these questions, cut it.

## When this doc applies

Every public rustdoc edit and every README or CONTRIBUTING edit is
held to this voice. Maintainer docs (scope docs, ADRs, stewardship,
process) may use the project-internal vocabulary freely; that
vocabulary carries information to people who already know the
history. The boundary is the audience, not the topic.
