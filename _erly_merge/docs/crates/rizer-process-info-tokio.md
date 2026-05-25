# `rizer-process-info-tokio`

**Status**: anticipated (Wave 4 of the concurrency buildout)

Async tokio client for `erlang:process_info/1,2` and `erlang:processes/0`.
The async counterpart of `rizer-process-info-blocking`. Wraps `AsyncClient`
from `rizer-rpc-tokio` over the `rizer-process-info` codec.

## Scope

**In scope** (matches `rizer-process-info-blocking`):

- `ProcessInfoTokioClient<A>` with `connect` + `with_adapter` constructors.
- `info` (default 17-item set).
- `info_items` (caller-specified item subset).
- `list_processes` (`erlang:processes/0`).

**Out of scope (deferred)**: none beyond the blocking sibling's scope.

## Performance budget

Cold-path "don't be embarrassing". Bottleneck is the network round trip.
