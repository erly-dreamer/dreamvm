# `rizer-code-tokio`

**Status**: anticipated (Wave 4 of the concurrency buildout)

Async tokio client for the code BIF family. The async counterpart of
`rizer-code-blocking`. Wraps `AsyncClient` from `rizer-rpc-tokio` over the
`rizer-code` codec.

## Scope

**In scope** (matches `rizer-code-blocking`):

- `CodeTokioClient<A>` with `connect` + `with_adapter` constructors.
- `all_loaded`, `which`, `module_status`, `module_status_all`.
- `get_path`, `get_mode`.
- `purge` (destructive), `soft_purge` (safe-destructive).

**Out of scope (deferred)**: none beyond the blocking sibling's scope.

## Performance budget

Cold-path "don't be embarrassing". Bottleneck is the network round trip.
