# User-journey smoke tests

A green test suite proves the behavior it exercises. A user-journey smoke test
checks whether the documented entry point, public API, and surrounding tools
compose into the task DREAM claims to support.

Use one when a change makes a statement such as:

- a Rust developer can add a native service;
- an Elixir application can supervise Rust code;
- an operator can assemble and diagnose a standalone executable;
- a new maintainer can change a runtime boundary safely.

## Run the journey

- Name one reader and one concrete outcome.
- Start from the documented entry point with only the stated prerequisites.
- Use the public commands and facade that reader is expected to use.
- Build and run the result when the claim is executable.
- Record the first point where the reader must guess, reach into an internal
  crate, or supply an undocumented conversion or tool.
- Check the resulting behavior, not just whether the example compiled.

A read-only review can find navigation and explanation problems. Prefer a
checked example or external-shaped fixture when the workflow can be executed;
it catches dependency, feature, path, and runtime assumptions that prose review
cannot.

## Typical findings

- Two documents refer to an interface that neither one defines.
- A public API works alone but does not compose with the next step.
- The documented crate feature pulls in more runtime than the example needs.
- A command depends on a tool, path, cache, or environment variable that the
  guide did not name.
- An error reports an implementation detail instead of the action the reader
  can take.
- A deployment claim stops at build success and never runs the copied artifact.

Fix a local documentation or facade problem in the same slice. Route a broader
product gap to the backlog or the narrowest crate scope document, then add an
executable regression when the missing contract becomes supported.

The point is not another approval ceremony. It is to test the task from the
reader's side before calling the task complete.
