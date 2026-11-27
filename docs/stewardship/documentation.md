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

Maintainers and contributors are a separate audience. They read
`CONTRIBUTING.md`, `AGENTS.md`, crate-level rustdoc, and `docs/stewardship/`.

Pick one primary audience for a page or crate and lead with that reader's goal.
Bridge the other audience's missing vocabulary where it first matters. The
top-level README, features overview, and documentation indexes may address all
audiences because their job is routing.

## Welcoming the reader

The README, features overview, and index pages are the project's front door.
Their job is to help someone who just arrived understand what DREAM is, why it
exists, and what makes it worth their time. That means explaining the ideas,
not just the API.

A Rust developer who has never used Erlang needs to understand why the BEAM
process model is interesting before a code example will mean much. An Elixir
developer needs to understand what native Rust processes add beyond what NIFs
or ports already provide. Conceptual framing, analogies to familiar tools, and
clear statements of what makes this project different are how entry-point
documents do their job.

Entry-point documents (`README.md`, `docs/features.md`, and documentation
indexes) lead with the ideas: what this is, who it helps, and why it matters.
Code examples in these documents support the narrative. Guides and reference
pages can lead with outcomes and examples because the reader has already
decided to build.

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
- `docs/features.md` is the high-level capability showcase (lowercase
  filename). It groups what DREAM can do by user outcome, pairs each capability
  with a focused runnable code or CLI excerpt (sized to the excerpt), and
  points to the best starting guide, runnable example, and reference page.
- `docs/guides/` contains task-oriented tutorials and how-to guides. A guide
  helps a reader complete a workflow.
- `docs/concepts/` builds mental models that apply across workflows.
- `docs/reference/` collects precise, current contracts such as commands,
  configuration, compatibility, and supported limits.
- Example READMEs are runnable end-to-end stories. An example explains *why*
  the demonstrated capability is interesting, not just *how* to run it. Prefer
  an example that is checked by the repository over a long untested snippet in
  prose.
- Crate and item rustdoc teaches the public Rust API at the point of use.

The Rust SDK's contract pages live in `docs/reference/rust-sdk/`. Each pairs
with a task-shaped guide; `docs/reference/rust-sdk/README.md` lists the
pairings.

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

Repository documentation under `docs/` stays focused on long-lived reader
surfaces:

- `docs/features.md` for the high-level capability showcase;
- `docs/guides/` for task-oriented walkthroughs;
- `docs/concepts/` for cross-cutting mental models;
- `docs/reference/` for exact CLI, configuration, SDK, and compatibility
  contracts; and
- `docs/stewardship/` for durable project principles and engineering rules.

Contributor setup and repository checks live in `CONTRIBUTING.md` and
`AGENTS.md`, while crate-level `//!` rustdoc owns per-crate orientation.

### Numbering

Number a filename only where the number is an *identifier* people cite (such as
an ADR number or the ordered `01`..`14` progressive example tracks under
`examples/`). Documentation pages under `docs/` take descriptive lowercase
filenames.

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

Rustdoc must stand on its own on docs.rs. Do not require external maintainer
documents, name an ADR instead of explaining its effect, or narrate the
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

- **Canonical configuration and environment variables:** Always use
  `dreamvm.toml` (and gitignored `dreamvm.local.toml`) in documentation and
  examples. Use the single canonical `DREAMVM_*` environment-variable prefix
  (`DREAMVM_CONFIG`, `DREAMVM_NODE`, `DREAMVM_COOKIE`, `DREAMVM_LOG_LEVEL`,
  `DREAMVM_DEV`, etc.) for all DREAM-owned settings while keeping standard
  upstream OTP, Elixir, and Rust variables (`ERL_*`, `RELEASE_*`, `MIX_ENV`,
  `HEX_HOME`, `RUST_LOG`, `RUST_MIN_STACK`, `CARGO_*`) verbatim.
- **No pre-1.0 deprecation notes or migration tables:** DREAM has not shipped a
  public release (`0.1.0-dev`). Never add deprecation callouts, `"changed
  from ..."` notes, legacy-name cross-references, or migration tables anywhere
  in `docs/` or `examples/`. Document the current surface directly as the only
  surface.
- **Zero-env runnable commands:** Guides and examples must run with plain
  `cargo run`, `cargo test`, or `dreamvm ...` commands without requiring manual
  `export DREAMVM_OTP_ROOT=...` or hardcoded `/opt/otp` paths. Rely on DREAM's
  bundled stdlib, `RuntimeBundle`, or automatic toolchain discovery, and never
  show unpublished `version = "0.1"` Cargo snippets before crates.io release.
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
unindexed scratch pad or a conformance suite. Structure each example so a
first-time reader can separate what DREAM asks them to write from ordinary host
and build scaffolding:

- **Use the consistent five-section `README.md` layout:** Every example README
  uses five sections in order (`## The Everyday Problem`,
  `## New Concepts in Plain English`, `## Step-by-Step Walkthrough`,
  `## File Map`, and `## Run and Test`), with matching `Step 1..N` comments in
  the walkthrough code.
- **Label every file in `## File Map`:** List files in recommended reading
  order and label each as **DREAM / Domain** versus **Host Support**,
  **Build Support**, or **Test Support** so a reader evaluating DREAM can see
  at a glance which files they would write themselves.
- **Separate domain code from harness plumbing:** Keep application types and
  process logic distinct from `src/main.rs` entry points, build scripts, and
  integration tests. Keep VM-internal types and helper plumbing inside
  `crates/*` rather than leaking them into tutorials.
- **Keep teaching scope concise:** Conformance corpora, compatibility sweeps,
  and benchmark qualification belong under `acceptance/` or crate integration
  tests; example READMEs point readers directly to concise entry-point modules.
- **Register every example in `examples/README.md` and `README.md`:** Group
  examples in progressive tracks with their Cargo profile or language stack,
  what the reader will see, and the exact run or test command, keeping
  `examples/README.md` and root `README.md` synchronized in the same batch.

## Voice

Write in plain everyday English with short, concrete sentences. Start with what
happens. Be friendly without hype, confident about what works, and
straightforward about current limits.

1. **Choose plain everyday words over metaphors and insider shorthand:** Say
   directly what happens instead of reaching for indirect metaphors (such as
   `Door A`, `Door B`, or `authoring doors`) or internal refactor labels (such
   as `micro-core`, `next-gen`, `CoreVm`, `selected authority`,
   `selected ownership`, or `selected runtime`). Refer to DREAM simply as DREAM
   or the VM, and name options plainly ("Option 1: Write a DREAM-native
   function", "Option 2: Keep existing Rustler source").
2. **Work up to unfamiliar concepts gradually:** Never assume a newcomer
   already knows virtual actors, consistent hash rings, tail-call frame
   overwriting, reduction budgets, OTP applications, or Tokio executors. Start
   from the everyday engineering problem the reader recognizes, define each new
   term in one or two plain sentences before code uses it, and keep low-level
   ERTS or storage internals in `docs/reference/` or an explicitly labeled
   optional section.
3. **Show a concrete snippet early:** Every concept page and task guide should
   include at least one crisp 6-to-15 line Rust, Elixir, Erlang, Gleam, TOML,
   or CLI snippet illustrating the core idea. Pair cross-language workflows
   with both sides close together using the same names and data shapes.
4. **Describe what code does, never a list of what it is not:** Avoid opening a
   guide, example, or feature bullet with negative litanies or defensive
   disclaimers ("Notice what is not...", "No Erlang, no ERTS, no shared
   objects", "zero `.beam` engine, zero C deps", "zero Tokio"). State plainly
   what the feature provides and how it runs; state real prerequisites or
   capability limits once in a factual table or note.
5. **Keep a calm, direct tone without hype or filler:** Use periods instead of
   exclamation marks in prose and comments, avoid all-caps emphasis (`NEVER`,
   `ONLY`, `ALWAYS`, `WITHOUT`, `BEFORE`), cut performative throat-clearing
   ("Two consequences worth knowing", "A caveat worth planning around", "The
   honest starting point", "That is deliberate"), and avoid hype adjectives
   ("seamlessly", "first-class", "powerful", "superpowers",
   "production-grade").
6. **Describe engineering trade-offs honestly without straw-manning:** Never
   caricature stock OTP, Tokio, or SQL to make DREAM sound better. Explain what
   standard tools already do well (for example, Tokio's async ecosystem for
   request-scoped I/O, or stock OTP when dynamic C NIF `.so` libraries are
   required) and name the concrete structural problem DREAM addresses.
7. **One canonical owner per topic, cross-linked everywhere else:** Explain an
   idea once in its owning page (`docs/concepts/` for mental models,
   `docs/guides/` for task walkthroughs, `docs/reference/` for exact schemas,
   flags, and error contracts). Later pages state the one-line fact and link
   back. Never duplicate a tutorial in a reference page or copy a reference
   table into a guide.

### Do not argue with the reader

Explain the behavior, then stop. Prose that defends a design against an
objection nobody raised makes the design sound doubtful. Fix wording that
invites a misreading instead of adding a paragraph explaining how someone might
misread it.

- Trim: "The `Duration` is not optional, and that is deliberate. An API with no
  timeout would make waiting forever the default."
- Keep: "Every call takes a `Duration`. The callee may have crashed, be
  saturated, or live on a node that has gone away."

## Writing style

Use pure 7-bit ASCII on new and edited pages across the documentation ladder
(`README.md`, `CONTRIBUTING.md`, `AGENTS.md`, `CHANGELOG.md`, `docs/**.md`, and
`examples/**.md`). Avoid UTF-8 em-dashes (U+2014), smart quotes, arrows, emoji,
and exotic UTF-8, and never commit machine-local paths (personal home
directories or local `file:` URIs).

Do not use `--` as a separator or em-dash substitute in the documentation
ladder (`docs/`, `examples/`, and top-level `*.md` files). Use a single `-` for
list item separators, and reword sentences to avoid inline dashes (use commas,
periods, colons, or parentheses instead). `--` appears only as part of CLI flag
names (for example `--watch`, `--release`) or markdown table rules and no-data
cells.

This rule applies to the documentation ladder (`README.md`, `CONTRIBUTING.md`,
`AGENTS.md`, `CHANGELOG.md`, `docs/**.md`, and `examples/**.md`); Rust source
comments under `crates/` are out of scope.

`cargo xtask check-doc-style` runs in `just gate` and scans markdown files on
the documentation ladder. CLI flag names, fenced and indented code blocks,
inline code spans (including ones that wrap across a line break), table
separator rows, `--` table cells used as no-data markers, HTML comments, and
link targets are exempt from the prose `--` check. Files still carrying
violations are listed with a reason in `crates/xtask/doc-style-baseline.txt`, a
ledger that only shrinks: clean a listed file and the check fails until its
line is deleted.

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
- Does every claim describe current behavior rather than project history,
  pre-1.0 migration history, or future intention?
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
