# Scope and completeness

This page distinguishes a deliberate ownership boundary from unfinished work.
That distinction keeps important compatibility gaps from disappearing behind
an "out of scope" label.

## Release completeness

A milestone is ready when its advertised workflows run end to end, required
prerequisites fail clearly when absent, and the known limitations are narrow
and accurate. Landed behavior must also satisfy the standing project rules:

- BEAM-observable behavior matches the pinned OTP release;
- bytecode tests use real fixtures and compatibility-sensitive crates have a
  differential oracle;
- user input and resource failures follow the resilience contract;
- the layer graph and identity ownership rules remain clean; and
- performance claims meet the measured bar in
  [performance.md](performance.md).

[What works today](../reference/what-works.md) summarizes verified user-visible
workflows, while [OTP parity gaps](../reference/otp-parity-gaps.md) and
[Known limitations](../reference/known-limitations.md) record remaining gaps.

## Out of domain

An item is out of domain when the current crate or subsystem is deliberately
not its owner. The classification is durable for that owner and names where the
responsibility belongs, if anywhere.

Examples include:

- JIT compilation is not an interpreter responsibility; it belongs in the JIT
  crate and must preserve the interpreter contract.
- Hostile-workload isolation is not an in-process `Vm` guarantee; it requires a
  process and OS sandbox design.
- Application dependency graphs and include resolution do not belong in the
  small `Node::compile_and_load` helper; they need an application compiler
  boundary.

"Not in this crate" does not mean "never in DREAM." Point to the real owner or
state the project-level non-goal.

## Deferred work

Deferred work belongs to the current owner but cannot be completed in the
present slice for a concrete engineering reason. Useful reasons include:

- a named upstream capability is unavailable;
- the required reference oracle or real fixture does not exist yet;
- a performance-sensitive design needs a representative benchmark; or
- an OTP ambiguity has a reduced reproducer and awaits an upstream answer.

These are not sufficient reasons:

- no DREAM crate consumes it yet;
- it can be done later;
- the API has not been designed; or
- the implementation has not been written.

BEAM compatibility is driven by what real `.beam` code observes, not by
whether DREAM itself currently calls the function. Pre-1.0 API uncertainty is
a reason to research and choose a design while changes are still inexpensive.

## Classify findings once

- Put crate-local deferred work in the crate scope document.
- Put cross-cutting decided work in the repository backlog.
- Put an unresolved, consequential design question in the current plan until
  it is decided.
- Put a durable architectural decision in an ADR.
- Remove completed entries; Git history records the implementation.

An old "out of scope," "declined," or "unrepresentable" label is not authority
by itself. Recheck it against the current owner, stewardship rules, and
technical evidence.

## Compatibility check

For BEAM behavior, ask whether a reasonable Erlang, Elixir, or Gleam program
could rely on it. If so, it belongs somewhere in the compatibility surface and
must match OTP.

For a DREAM extension, ask whether it provides a concrete benefit without
changing the behavior of code that does not opt in. Then give the extension an
explicit owner, contract, and test rather than folding it into an unrelated
runtime path.
