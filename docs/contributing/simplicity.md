# Simplicity

Code is maintained more often than it is written. Prefer the design that makes
ownership, invariants, and failure behavior easiest to recover from the code.

## Readability and locality

Readability wins when correctness and measured performance are comparable. A
small hot-path improvement can justify specialized code when the benchmark
matters; it does not justify making ordinary paths difficult to follow.

Keep related logic together. Three short functions in distant modules are not
simpler than one cohesive function merely because each is smaller. At crate and
module boundaries, use explicit interfaces instead of hidden coupling.

## Abstractions

- A few similar lines are often clearer than a helper with one caller.
- A third real use is a reason to consider an abstraction, not an automatic
  instruction to create one.
- Generics, traits, and extension points need a current consumer or a clear
  boundary they simplify.
- Delete an abstraction when its remaining use is easier to express directly.

Future flexibility has a current reading and maintenance cost. Add it when a
real requirement establishes the shape.

## Architecture and identities

The layer graph in ADR 0001 is enforced by `cargo xtask check-layers`. If a
useful change needs an upward dependency, move the shared type or service to
its proper owner instead of adding an exception.

Atoms, pids, references, ports, and node names remain canonical in
`erly-symbols` under ADR 0004. `dreamvm-core-word` may pack or wrap those
identities for VM storage; it does not define competing identities.

## Rust style

Use Rust's ordinary strengths where they improve the code:

- pure functions for computation and explicit effects at boundaries;
- immutable values unless mutation makes the ownership model clearer;
- enums instead of combinations of boolean state flags;
- `Result` and typed errors at recoverable boundaries; and
- panics only for violated implementation invariants.

User input, bytecode, configuration, resource exhaustion, and absent features
are not implementation invariants. Return or raise the error defined by the
owning boundary.

## Dead code

Before 1.0, remove unused variants, fields, functions, and compatibility
wrappers. Adding a needed item later is cheaper than carrying a misleading one.
Use `#[allow(dead_code)]` only for a narrow test or diagnostic reason that is
clear at the declaration.

## Documentation and comments

Public documentation explains behavior not visible in the signature: errors,
cancellation, panics, ownership, cost, and important invariants. Crate and
module pages state what the component owns and link to the next useful layer.

Comments explain why the code has a surprising constraint, not what the next
line does. Useful subjects include protocol requirements, lock or lifetime
invariants, and workarounds with a source citation. Construction history,
ticket language, and commit narration belong in Git history.

Use the established concept name consistently across code and design docs.
Preserve OTP names where they make source comparisons easier. Avoid private
abbreviations that make a reader reconstruct the vocabulary.
