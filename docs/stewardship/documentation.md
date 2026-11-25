# Documentation

DREAM documentation should welcome a new reader, help them understand why the
project exists, and then help them do something useful. A reader who arrives
knowing nothing about the BEAM should leave the entry points understanding what
DREAM offers and whether it matters to them. A reader who has already decided
to build should find a clear path to a working result.

Internal documentation records the design evidence and project state that
maintainers need.

## Readers

DREAM serves three public audiences:

1. A Rust developer who wants to embed a BEAM runtime, run native Rust
   processes, or expose Rust functions to BEAM code. They may not know OTP
   vocabulary or scheduler semantics.
2. An Erlang, Elixir, or Gleam developer who wants to add Rust to an existing
   application or run that application on DREAM. They may not know Rust
   ownership, traits, features, or async runtime conventions.
3. An operator or packager who needs to assemble, configure, observe, and
   deploy an application. They need operational contracts rather than crate
   internals.

Maintainers and contributors are a separate audience. They read the design,
scope, process, performance, ADR, and stewardship trees.

Pick one primary audience for a page or crate and lead with that reader's goal.
Bridge the other audience's missing vocabulary where it first matters. The
top-level README and the documentation indexes may address all audiences
because their job is routing.

## Welcoming the reader

The README and overview documents are the project's front door. Their job is to
help someone who just arrived understand what DREAM is, why it exists, and what
makes it worth their time. That means explaining the ideas, not just the API.

A Rust developer who has never used Erlang needs to understand why the BEAM
process model is interesting before a code example will mean much. An Elixir
developer needs to understand what native Rust processes add beyond what NIFs
or ports already provide. Conceptual framing, analogies to familiar tools, and
clear statements of what makes this project different are how entry-point
documents do their job. They are not filler.

Entry-point documents (the README, Why DREAM, and documentation indexes) should
lead with the ideas: what this is, who it helps, and why it matters. Code
examples in these documents support the narrative. Guides and reference pages
can lead with outcomes and examples because the reader has already decided to
build.

## The documentation ladder

Most public pages benefit from building up in layers. The exact order depends
on the page's role, but the layers themselves are:

- **Outcome.** What the reader can accomplish and when this path is the right
  one.
- **Smallest useful example.** A runnable command or compiling snippet,
  followed by the result the reader should observe.
- **Vocabulary bridge.** Explain unfamiliar BEAM ideas in Rust terms, or Rust
  ideas in BEAM terms, close to the example that needs them.
- **Mental model.** The important objects, ownership, and which API or workflow
  fits which job.
- **Contracts and limits.** Errors, cancellation, scheduling, compatibility,
  performance characteristics, and unsupported cases.
- **Optional internals.** Links to architecture or design material for readers
  who want to go deeper. Label these as implementation detail; do not make
  internal reading a prerequisite for using the feature.

In guides and reference pages, leading with the outcome and example often works
well. In entry-point documents, leading with the mental model and motivation
often works better, because the reader needs context before the example makes
sense.

Avoid opening any public page with crate layers, ADRs, milestones, or design
history. Those facts may be essential internally, but they do not give a new
reader a foothold.

## Public information architecture

Public documentation has complementary surfaces:

- The top-level `README.md` explains what DREAM is, who it helps, demonstrates
  one useful path, and routes readers by goal.
- `docs/guides/` contains task-oriented tutorials and how-to guides. A guide
  helps a reader complete a workflow.
- `docs/concepts/` builds mental models that apply across workflows.
- `docs/reference/` collects precise, current contracts such as commands,
  configuration, compatibility, and supported limits.
- Example READMEs are runnable end-to-end stories. An example should explain
  *why* the demonstrated capability is interesting, not just *how* to run it.
  Prefer an example that is checked by the repository over a long untested
  snippet in prose.
- Crate and item rustdoc teaches the public Rust API at the point of use.

The Rust SDK's contract pages live in `docs/reference/rust-sdk/`. Each pairs
with a task-shaped guide; `docs/concepts/README.md` lists the pairings.

### Moving pages

A page belongs where its layer says it belongs, and moving one there is
ordinary work. What is forbidden is the *casual* move: relocating files and
leaving references for someone else to discover.

A move is planned when it names its destination, updates every inbound
reference in the same commit (markdown links, code comments, path constants,
and test fixtures alike), and lands with the gate green. Prefer one commit per
moved file, so a mistake is bisectable.

`cargo xtask check-doc-links` catches the half a markdown link checker cannot
see: a `docs/**.md` path named in tracked source. Its ledger only shrinks.

Maintainer documentation lives in:

- `docs/process/` for current work, durable backlog, and runbooks;
- `docs/crates/` for crate ownership, scope, test strategy, and budgets;
- `docs/decisions/` for architectural decisions;
- `docs/design/` for implementation architecture, grouped by subsystem;
- `docs/perf/` for measurement methods and evidence; and
- `docs/stewardship/` for durable project rules.

### Numbering

Number a filename only where the number is an *identifier* people cite. ADRs
qualify: "ADR 0008" appears in prose and code over a thousand times, and the
number is how the decision is named.

Everything else takes a descriptive filename. A number that is not cited
implies a reading order the directory does not have, leaves a permanent hole
when a file is deleted, and costs a rename every time a page is inserted.

### Status on design documents

Every page under `docs/design/` states its status near the top, from a closed
vocabulary: `Current`, `Selected` (names the owning plan), `Research` (names
what would reopen it), `Superseded by <ref>`, or `Closed`. A directory listing
cannot tell a live architecture doc from a finished program, so the answer has
to be greppable. `archive/` holds `Closed` and `Superseded` pages; `future/`
holds `Research`.

### Scope docs and design docs

A crate scope doc states a crate's contract: what it owns, what it refuses, how
it is proven, what it costs. When a section explains *how the implementation
achieves* that contract, it is design material and belongs in `docs/design/`,
linked from the scope doc's design-evidence section.

Some design documents are useful to advanced users. Public guides may link to
them as optional internals, but public pages must remain understandable and
actionable without them.

## Rustdoc structure

A public crate root normally follows this order:

1. one short paragraph beginning with what the reader can do;
2. the smallest useful `no_run` or runnable doctest;
3. a short background bridge for the non-primary audience;
4. the main concepts and entry points;
5. related crates or the next public guide; and
6. runtime stance, feature flags, and user-visible limitations.

Item documentation explains behavior that is not obvious from the signature.
Use the standard sections when they apply: `# Examples`, `# Errors`, `#
Panics`, `# Safety`, and `# Cancellation`.

Rustdoc must stand on its own on docs.rs. Do not require a link into
`docs/crates/`, name an ADR instead of explaining its effect, or narrate the
implementation campaign. A public web guide may link to the repository docs,
but it should still explain the immediate contract before sending the reader
elsewhere.

## Bridging Rust and BEAM

Explain a foreign concept at first use in the vocabulary the primary reader
already has. Keep the bridge short and concrete.

For a Rust-first reader, explain reductions as the scheduler's cooperative work
budget, a process as a lightweight isolated task with a mailbox, and a NIF as a
Rust function callable from BEAM code. For a BEAM-first reader, explain a Rust
borrow as temporary access whose lifetime is checked by the compiler, a trait
as a protocol-like behavior over Rust types, and a Tokio runtime as an async
executor owned by the host application.

When a workflow crosses both languages, show both ends close together. The Rust
declaration and the Erlang, Elixir, or Gleam call site should use the same
names and data shapes. Explain where errors and cancellation appear on each
side.

## Examples and claims

- Prefer snippets copied from checked examples or doctests. If prose must omit
  setup, link to the complete checked example.
- Show expected output when it helps a reader verify success.
- Name prerequisites and supported platforms before the command that needs
  them.
- Do not advertise unfinished or experimental work as available. Future
  capabilities such as Wasm component plugins or unikernel targets belong in
  internal design material until a reader can invoke a supported path.
- State compatibility and performance claims with their scope. Name the OTP
  version, workload, platform, or measurement record that bounds the claim.
- Keep internal inventory counts, agent lanes, commit identifiers, gate status,
  and dated implementation progress out of public pages.

## Examples architecture and storytelling

Every directory under `examples/` is a runnable teaching project, not an
unindexed scratch pad or a conformance suite. Structure each example so a first-
time reader can separate what DREAM asks them to write from ordinary host and
build scaffolding:

- **Open with why this matters.** Lead `examples/<name>/README.md` with a 2 to 4
  sentence plain-English explanation of the problem the example solves for its
  primary reader before showing commands or code.
- **Include a `## File Map` table.** List the project's files and label which
  files hold **DREAM / domain code** versus **host, build, or test
  scaffolding**. A reader evaluating DREAM should see at a glance which files
  they would write themselves.
- **Separate domain code from harness plumbing.** For non-trivial Rust examples,
  keep application types and process logic distinct from `src/main.rs` entry
  points, build scripts, and integration tests. Keep VM-internal types and
  helper plumbing inside `crates/*` rather than leaking them into tutorials.
- **Keep teaching scope concise.** Do not turn an `examples/` directory into a
  multi-thousand-line conformance oracle or latency qualification harness.
  Conformance corpora, compatibility sweeps, and benchmark qualification belong
  under `acceptance/` or crate integration tests. Extracting
  `examples/ported-nif`'s multi-thousand-line compatibility corpus into
  `acceptance/` is tracked in [`docs/process/backlog.md`](../process/backlog.md);
  until that move lands, its `README.md` points readers directly to the small
  entry-point files.
- **Register every example in `examples/README.md`.** Group examples in
  progressive tracks with their Cargo profile or language stack, what the reader
  will see, and the exact run or test command.

## Voice

Write in short, concrete sentences. Start with what happens. Be friendly
without hype, confident about what works, and straightforward about current
limits.

State limitations plainly and offer the next useful action. Let tests,
differential evidence, and measurements carry important claims.

### Say what a thing is

Define by what something *is* and does, not by what it is not. "A process is
scheduled by the VM rather than the OS" beats "a process is not an OS process";
"Rust services are compiled and linked in" beats "Rust is not interpreted."

A negation earns its place when it states a real constraint the reader will hit
(`Resources cannot cross distribution`), corrects a genuine false-friend
collision between the two ecosystems, or names an error condition. It does not
earn its place as a way to pre-empt a misreading.

### Explain an idea once

The first page where an idea appears carries the explanation. Every later page
states the fact and links back. Four guides independently arguing why calls
take an explicit timeout is four places to update and four chances to drift.

When you find yourself re-deriving a rationale you know is written down
elsewhere, link instead. If no page owns it yet, put it in the one a reader
meets first.

### Do not argue with the reader

Explain the behavior, then stop. Prose that defends a design against an
objection nobody raised makes the design sound doubtful and teaches the reader
to look for a problem.

In particular, do not explain a misreading. Fixing the wording that invited it
is the whole fix; a paragraph about how someone *might* misread the sentence
plants the misreading for every reader who did not have it.

- Trim: "The `Duration` is not optional, and that is deliberate. An API with no
  timeout would make waiting forever the default."
- Keep: "Every call takes a `Duration`. The callee may have crashed, be
  saturated, or live on a node that has gone away."

### Get to the sentence

Openers that announce a point delay it. Cut "Three details are worth naming",
"One caveat worth internalising", "The catch is that", "It is worth noting
that", and "The important thing here". The list or the sentence that follows is
the content, and it is stronger without the throat-clearing.

The same goes for closers that restate the paragraph above them in a more
satisfied tone: "That is the honest boundary", "That is the trade that keeps it
available", "That is exactly the point".

### Common smells

Remove these from public prose:

- several paragraphs restating the purpose before showing the API;
- review, audit, milestone, lane, or roadmap narration;
- ADR numbers used as a substitute for explaining behavior;
- filler such as *powerful*, *keystone*, *load-bearing*, *faithful*, *honest*,
  *clear-eyed*, or *production-grade*;
- "that is deliberate" and its relatives, used to justify rather than describe;
- long defenses against objections the reader has not raised;
- promises about work that is not usable yet; and
- links to internal scope documents as the only explanation of a public
  contract.

These are patterns, not banned strings. The question for each is whether
cutting it loses information the reader needed. If the sentence survives the
cut with its meaning intact, it was decoration.

## Writing style

Use pure 7-bit ASCII on new and edited pages across the documentation ladder
(`README.md`, `AGENTS.md`, `docs/**.md`, and `examples/**.md`). Avoid UTF-8
em-dashes (U+2014), smart quotes, emoji, and exotic UTF-8 unless a specific
reason calls for them, and never commit machine-local paths (personal home
directories or local file URIs).

Do not use `--` as a separator or em-dash substitute in the documentation
ladder: `docs/`, `examples/`, root `*.md` (`README.md`, `AGENTS.md`, and other
top-level markdown files), and any user-facing guide prose. Use a single `-`
for list item separators, and reword sentences to avoid inline dashes (use
commas, periods, colons, or parentheses instead). `--` appears only as part of
CLI flag names (for example `--watch`, `--release`) or markdown table rules and
no-data cells.

The rule is scoped to that tier deliberately, and the scope was narrowed rather
than the rule dropped. It had read "prose, docs, comments, or bullet lists",
which reaches every Rust comment in the workspace, but the workspace has never
followed it there: ` -- ` appears about 14,600 times across 1,410 files under
`crates/`, a convention the same authors used while writing this rule. The
stewardship docs, by contrast, observe it almost exactly. A rule that its own
tier follows and 1,410 code files ignore is two different rules; this says
which is which rather than pretending the second one is enforced.

Rewording 14,600 comment sites would also be the wrong trade even if someone
wanted it. This rule asks for rewording, not character substitution, so a
mechanical sweep cannot satisfy it, and the value delivered is typographic
rather than functional. Inside `crates/`, ` -- ` is the established em-dash
substitute; leave it alone.

Now that the scope is one the tier actually observes, the `--` rule is checked
automatically. `cargo xtask check-doc-style` runs in `just gate` and scans
every tracked markdown file under `docs/`, `examples/`, and top-level `*.md`
for prose `--` (pure 7-bit ASCII is enforced by review on new and edited
pages). CLI flag names, fenced and indented code blocks, inline code spans
(including ones that wrap across a line break), table separator rows, `--`
table cells used as no-data markers, HTML comments, and link targets are all
exempt, because a check that flags a command example teaches people to ignore
it. Files still carrying violations are listed with a reason in
`crates/xtask/doc-style-baseline.txt`, a ledger that only shrinks: clean a
listed file and the check fails until its line is deleted.

Do not name commit SHAs in durable docs (scope docs, ADRs, design, stewardship,
and process, plan, or backlog material). Reference work by what it did rather
than by its commit. SHAs rot when history is rebased; commit message bodies are
exempt.

## Documentation is part of the change

Every task brief and implementation review must classify its documentation
effect:

- **Public behavior or API changed:** update the relevant guide, example,
  reference page, and rustdoc in the same change. Not every surface needs an
  edit, but the brief must name the ones that do.
- **A usable capability was added:** provide a laddered entry point and a
  checked example before calling the capability complete.
- **Only internals changed:** update scope, design, performance, or process
  material when the maintainer contract changed, and state why no public
  documentation changed.
- **Future capability was designed:** keep it internal until users can exercise
  it. Record where its public guide will live once it becomes usable.

A task is not complete when a user-visible contract changed but a reader can
only discover the new behavior from tests, source, or the internal plan.

## Review checklist

Before merging public documentation, ask:

- Can a new reader tell what the project is and why it exists from the first
  few paragraphs of an entry-point document?
- Does every entry point, concept page, and guide opening establish a plain-
  English human foothold before naming internal VM structs, runtime record
  formats, or compiler and linker flags?
- Does the page give a reader who has never used Erlang enough context to
  understand why DREAM's approach is interesting?
- Is there a smallest useful, checked example or a direct link to one?
- Does the page explain the first unfamiliar Rust or BEAM concept it uses?
- Are API choices, errors, scheduling, ownership, and limitations clear at the
  level needed for this task?
- Does every claim describe current behavior rather than project history or a
  future intention?
- Would the page still make sense to someone who has never read the internal
  docs tree?
- Are deeper internals optional and clearly labeled?

On the prose itself:

- Is every idea explained once, with later mentions stating the fact and
  linking back?
- Does any paragraph defend a choice against an objection the reader has not
  raised, or explain a way the text might be misread?
- Do the definitions say what things are rather than what they are not?
- Can any sentence be cut without losing information the reader needed?

Maintainer documents may use project-internal vocabulary and status because
their purpose is accountability and design continuity. The boundary is the
reader, not the topic.
