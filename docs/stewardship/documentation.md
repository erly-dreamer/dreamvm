# Documentation

DREAM documentation should help a reader do something useful before asking
them to understand how the VM is built. Public documentation starts with an
outcome, teaches the vocabulary needed for that outcome, and adds detail in
layers. Internal documentation records the design evidence and project state
that maintainers need.

This page is the writing standard for READMEs, guides, examples, rustdoc, and
maintainer documentation. It also defines the documentation work expected in
every implementation change.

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

Pick one primary audience for a page or crate and lead with that reader's
goal. Bridge the other audience's missing vocabulary where it first matters.
The top-level README and the documentation indexes may address all audiences
because their job is routing.

## The documentation ladder

A public page should climb only as high as its subject requires:

1. **Outcome.** Say what the reader can accomplish and when this path is the
   right one.
2. **Smallest useful example.** Show a runnable command or a compiling snippet,
   followed by the result the reader should observe.
3. **Vocabulary bridge.** Explain unfamiliar BEAM ideas in Rust terms, or Rust
   ideas in BEAM terms, close to the example that needs them.
4. **Mental model and choices.** Explain the important objects, ownership, and
   which API or workflow fits which job.
5. **Contracts and limits.** Cover errors, cancellation, scheduling,
   compatibility, performance characteristics, platform constraints, and
   unsupported cases that affect use.
6. **Optional internals.** Link to architecture or design material for readers
   who want to go deeper. Label the link as implementation detail; do not make
   internal reading a prerequisite for using the feature.

Do not open with crate layers, an ADR, a milestone, or the history of a design
decision. Those facts may be essential internally, but they do not give a new
reader a foothold.

## Public information architecture

Public documentation has complementary surfaces:

- The top-level `README.md` explains what DREAM is, demonstrates one useful
  path, and routes readers by goal.
- `docs/guides/` contains task-oriented tutorials and how-to guides. A guide
  helps a reader complete a workflow.
- `docs/concepts/` builds mental models that apply across workflows.
- `docs/reference/` collects precise, current contracts such as commands,
  configuration, compatibility, and supported limits.
- Example READMEs are runnable end-to-end stories. Prefer an example that is
  checked by the repository over a long untested snippet in prose.
- Crate and item rustdoc teaches the public Rust API at the point of use.

The task and concept material in `docs/rust-interop/` remains public. Its
generated inventories, dated contract reviews, compatibility roadmaps, and
maintainer issue registers are internal even though they share that directory.
New public pages should be routed through the public indexes, and may move into
the guide, concept, or reference structure when a focused edit makes that move
worthwhile. Do not mass-move working links merely for taxonomy.

Maintainer documentation lives in:

- `docs/process/` for current work and durable backlog;
- `docs/crates/` for crate ownership, scope, test strategy, and budgets;
- `docs/decisions/` for architectural decisions;
- `docs/design/` for implementation architecture;
- `docs/perf/` for measurement methods and evidence; and
- `docs/stewardship/` for durable project rules.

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
Use the standard sections when they apply: `# Examples`, `# Errors`,
`# Panics`, `# Safety`, and `# Cancellation`.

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

When a workflow crosses both languages, show both ends close together. The
Rust declaration and the Erlang, Elixir, or Gleam call site should use the same
names and data shapes. Explain where errors and cancellation appear on each
side.

## Examples and claims

- Prefer snippets copied from checked examples or doctests. If prose must omit
  setup, link to the complete checked example.
- Show expected output when it helps a reader verify success.
- Name prerequisites and supported platforms before the command that needs
  them.
- Do not advertise unfinished or experimental work as available. AOT and
  checkpoint/restore documentation, for example, belongs in internal design
  material until a reader can invoke a supported path.
- State compatibility and performance claims with their scope. Name the OTP
  version, workload, platform, or measurement record that bounds the claim.
- Keep internal inventory counts, agent lanes, commit identifiers, gate status,
  and dated implementation progress out of public pages.

## Voice

Write in short, concrete sentences. Start with what happens, not with an
assessment of the design. Be friendly without hype.

Remove these common smells from public prose:

- several paragraphs restating the purpose before showing the API;
- review, audit, milestone, lane, or roadmap narration;
- ADR numbers used as a substitute for explaining behavior;
- filler such as *powerful*, *keystone*, *load-bearing*, *faithful*, *honest*,
  or *production-grade*;
- long defenses against objections the reader has not raised;
- promises about work that is not usable yet; and
- links to internal scope documents as the only explanation of a public
  contract.

State limitations plainly and offer the next useful action. Let tests,
differential evidence, and measurements carry important claims.

## Writing style

Prefer the purity of ASCII. Avoid em-dashes (U+2014), emoji, and exotic
UTF-8 unless a specific reason calls for them.

Do not use `--` as a separator or em-dash substitute in the
documentation ladder: `docs/`, `README.md`, and any user-facing guide
prose. Use a single `-` for list item separators, and reword sentences
to avoid inline dashes (use commas, periods, colons, or parentheses
instead). `--` appears only as part of CLI flag names (for example
`--watch`, `--release`).

The rule is scoped to that tier deliberately, and the scope was
narrowed rather than the rule dropped. It had read "prose, docs,
comments, or bullet lists", which reaches every Rust comment in
the workspace, but the workspace has never followed it there:
` -- ` appears about 14,600 times across 1,410 files under
`crates/`, a convention the same authors used while writing this
rule. The stewardship docs, by contrast, observe it almost
exactly. A rule that its own tier follows and 1,410 code files
ignore is two different rules; this says which is which rather
than pretending the second one is enforced.

Rewording 14,600 comment sites would also be the wrong trade even if
someone wanted it. This rule asks for rewording, not character
substitution, so a mechanical sweep cannot satisfy it, and the value
delivered is typographic rather than functional. Inside `crates/`,
` -- ` is the established em-dash substitute; leave it alone.

Now that the scope is one the tier actually observes, the rule is
checked. `cargo xtask check-doc-style` runs in `just gate` and reads
every tracked markdown file under `docs/` plus the top-level `*.md`
files. CLI flag names, fenced and indented code blocks, inline code
spans (including ones that wrap across a line break), table separator
rows, `--` table cells used as no-data markers, HTML comments, and
link targets are all exempt, because a check that flags a command
example teaches people to ignore it. Files still carrying violations
are listed with a reason in `crates/xtask/doc-style-baseline.txt`, a
ledger that only shrinks: clean a listed file and the check fails
until its line is deleted.

Do not name commit SHAs in durable docs (scope docs, ADRs, design,
stewardship, and process, plan, or backlog material). Reference work by
what it did rather than by its commit. SHAs rot when history is rebased;
commit message bodies are exempt.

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

- Can a new reader tell what they can do from the first paragraph?
- Is there a smallest useful, checked example or a direct link to one?
- Does the page explain the first unfamiliar Rust or BEAM concept it uses?
- Are API choices, errors, scheduling, ownership, and limitations clear at the
  level needed for this task?
- Does every claim describe current behavior rather than project history or a
  future intention?
- Would the page still make sense to someone who has never read the internal
  docs tree?
- Are deeper internals optional and clearly labeled?

Maintainer documents may use project-internal vocabulary and status because
their purpose is accountability and design continuity. The boundary is the
reader, not the topic.
