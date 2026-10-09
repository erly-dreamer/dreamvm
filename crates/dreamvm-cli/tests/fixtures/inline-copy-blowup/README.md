# Shared-graph map and compiler regression fixtures

These fixtures exercise shared graphs across map updates and compiler
execution. They remain useful with the ordinary ProcessHeap, ExecutionWord
and OwnedTerm authority.

- `hamt_put_sharing.erl` builds a recursively shared tuple graph and uses it
  in repeated map updates, covering both flat maps and HAMT maps.
- `inline_blowup.erl` is a reduced Gleam-generated module that exercises
  Core Erlang inlining with shared subtrees stored as map values.

## Original defect

The retired runtime copied map values without preserving sharing. A compact
DAG expanded into a tree during each update, causing exponential work and
memory growth. The compiler fixture exposed that defect because its inlining
pass repeatedly updates maps containing shared Core Erlang subtrees.

The old copy implementation and its measurements belong to repository
history. They do not describe a surviving runtime backend or current timing.

## Provenance

The compiler fixture is reduced from `gleam_stdlib` 1.0.5's
`gleam@dynamic@decode.erl`, compiled against pinned OTP 29.0.5. Reduction
preserves its `inline` option and the mutually recursive `run`, `one_of`,
`path_segment_to_string`, `push_path`, `index` and `optionally_at` group.
Other functions are stubbed with `erlang:error(stubbed)`.
