# Compiler metadata for future Rust bindings

Status: Research. Reopen when a concrete binding-generation consumer is selected.

The useful result of the compiler-observatory investigation is a boundary:
BEAM artifacts can supply much of a raw callback interface, but they cannot
supply the Rust application's intended decode and API contracts. The throwaway
capture and generator code are retired. No binding generator is shipped or
selected by this document.

## Available information

The investigation used Elixir 1.20.0-rc.6 and Phoenix LiveView 1.1.30. These
findings describe those compiler artifacts, not a stable public introspection
API or qualification of the current pinned release.

| Source | Useful information | Limit |
| --- | --- | --- |
| Behaviour callbacks and optional callbacks | Callback names, arities and declared argument/result shapes | Optionality does not decide which callbacks a Rust adapter should require |
| `Docs` and `debug_info` chunks | Declared documentation and compiled definitions | Compiler-private structures need version checks |
| Elixir `ExCk` chunk | Inferred exported function signatures | Private variables and per-call-site types are not persisted |
| Compilation tracer | Macro/module events and expansion call-site metadata | Events do not contain the complete macro expansion result |
| HEEx-expanded definitions | Per-dynamic assigns dependencies through changed-assign checks | This is an internal engine representation, not a public dependency API |

Elixir 1.20 already persists inferred exported signatures. Live compiler
hosting is therefore not a prerequisite for reading them. The investigated
format was `elixir_checker_v8`; `Module.ParallelChecker` reads its cached
signatures and `Module.Types.Descr` renders their types. A future consumer must
verify the current compiler version and reject unsupported formats explicitly.

Live compilation adds tracer events and control of options such as keeping
debug information or enabling cross-module signature inference. A future
implementation should reuse the same artifact reader for existing BEAM files
and newly compiled modules instead of inventing two authorities.

## What requires application intent

The counter-view investigation recovered assigns names, literal initial-value
types, event names and payload keys, the `:tick` info-message shape, and the
ordered template dependency sets. It did not infer the intended integer decode
contract of an event's string-valued input. A socket assign initialized through
arbitrary code also did not acquire a reliable type from its name or use.

These remain application or adapter decisions:

- typed assigns, event and info associated types;
- required callbacks and supported callback subset;
- registry names, builders and error types;
- a template-as-value interface; and
- conversion contracts for values whose compiler type is only `term()`.

Do not fabricate precise Rust types from missing information. Literal/AST
analysis can refine simple initializers, but is not general type inference.
The experimental result enums used a hand-written mapping of callback result
unions; that was not proof of automatic spec-to-Rust lowering.

## Reopening the design

Use the current [Rust LiveView design](../rust-liveview.md) as the application
contract. If a binding-generation consumer is selected, first verify the
artifact formats and callback shapes against its pinned Elixir and dependency
sources. Exercise the real application's corpus before choosing a CLI or build
integration surface.

The original bounded investigation did not qualify nested assigns, always-render
slots, comprehensions, live-component subtrees or strong signatures from
specified modules. Those are concrete coverage questions for that consumer,
not reasons to preserve an inactive capture pipeline.
