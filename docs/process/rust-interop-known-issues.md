<!-- Maintainer-only internal record. Not part of the public learning path. -->

# Rust interop issue register

Maintainer-only internal record. Not part of the public learning path.

This is the maintainer register for confirmed Rust interoperability defects,
missing runtime mechanisms, and sharp edges. User-visible deployment limits are
summarized in [Known limitations](../reference/known-limitations.md). Shared
work follows [current direction](plan.md) and the
[backlog](backlog.md#1-the-interop-buildout).

Delete an entry when it is fixed. Git history records the fix; this page does
not keep resolved items.

## Missing runtime mechanisms

### Native-only VMs do not have a scheduler topology

Native-only `Vm` deliberately has no scheduler-topology builder. Its
`ProcessKernel` has no sibling ownership or work-distribution mechanism, while
native async, thread, and fiber homes already promise distinct execution
contracts. Add a native-only topology only if a concrete workload can define
what another kernel worker should distribute without making those process-home
contracts misleading.

Owner: native process-home design and `dreamvm-host-runtime` composition.

### Assembly is not hermetic; development coverage is incomplete

Runtime inspection is self-contained: `dreamvm doctor` validates the selected
embedded profile and assembled provenance without requiring the build checkout
or external BEAM tools. Build inputs are not yet fully hermetic, and the
development workflows do not cover every supported BEAM language and framework.

`dreamvm build` drives host-installed Cargo and any explicit producer-tool
override. Its default Mix producer uses the current DREAM executable. Omitted
rebar3 and Gleam tools are version-checked against `mise.toml`, acquired from a
matching host executable or a checked official release, and kept in a
content-addressed cache. External producers use the DREAM executable for
standard Erlang and Elixir subprocesses. Mix build and dependency trees are
isolated per producer. `--package-cache` gives Hex, rebar3, and Gleam one
explicit persistent package-object root instead of their default user caches.
DREAM does not seed that cache, acquire Rust or full BEAM toolchains remotely,
or replay those broader inputs without network access. Registry credentials,
Git dependencies, other external tools, and network policy still come from the
build host.
`dreamvm build --locked` refuses changes to the generated Cargo graph, but it
is not an offline producer sandbox. `dream.build.lock` still records only that
Cargo graph; each BEAM producer keeps its own native lock.

The carried runtime archives solve reconstruction of an ordinary assembled
application. Creating a distribution with a different OTP or Elixir version
still relies on host-supplied inputs; pinned runtime acquisition and a
fine-grained content manifest remain open.

The application bundle is an immutable production baseline. Loose `-pa`,
`-pz`, `ERL_LIBS`, configured code paths, and Mix `_build` output take
precedence over it. The checked supervised-counter workflow recompiles changed
Elixir source and `priv` resources through the assembled executable. The
checked Erlang workflow likewise runs an external rebar3 archive through the
assembled OTP runtime and loads two changed source and `priv` revisions ahead
of the bundle without host `erl` or `erlc`. The checked Gleam workflow invokes
the external compiler with only DREAM's BEAM commands on `PATH`, then loads two
changed source and `priv` revisions ahead of the bundle. Phoenix's
request-driven reload is checked through an assembled executable after both an
Elixir module and resource change. DREAM does not provide its own watcher;
frameworks and applications retain their normal reload policy.

Owner: mixed-language assembly and code loading in the
[interop backlog](../process/backlog.md#1-the-interop-buildout).

### Self-hosted Elixir compilation is too slow for a large Phoenix build

The default self-hosted Mix path has no practical large-Phoenix acceptance
proof yet. The producer is making progress rather than waiting on child-command
or Mix orchestration: an isolated `Plug.Debugger` compile completes on DREAM,
but the post-correctness workload still retires 287.154 billion instructions.
The bounded EEx-200 probe retires 81.174 billion. A quiet-host wall-time
baseline has not yet been repeated after real system-task execution and
physical-word arena accounting landed. See
[the maintained performance status](../perf/status.md#remaining-coverage)
for current numbers rather than treating older timing snapshots as release
claims.

Borrowing ordinary closures and using pointer-key hashing in the collector
reduced work in both benchmarks, but did not remove the compiler-form
throughput cliff. The
Tokenboard release fixture
therefore continues to use an explicit pinned host-Mix wrapper so artifact
assembly and runtime acceptance remain separate from this workload. Do not
treat that wrapper as proof that the default producer handles the graph. Keep a
bounded `Plug.Debugger` compile and synthetic EEx curve while investigating the
remaining compiler-form copying, hashing, and allocation costs, then add a
bounded clean self-hosted Tokenboard build before closing this issue.

Owner: `dreamvm-cli` producer execution and mixed-language assembly.

## Rustler drop-in shim source-compatibility edges

### `rustler::Atom` is `Clone`, not `Copy`

Rustler's `Atom` is a `Copy` term handle; DREAM's atom identity is an `Arc<str>`
(`erly_symbols::Atom`), which the shim's `Atom` wraps, so it is `Clone` but not
`Copy`. The `atoms!` common case (an accessor called per use site) is
unaffected. An unmodified crate that moves ONE `Atom` value into two positions
without cloning (`let a = ok(); f(a); g(a);`) fails to COMPILE on DREAM and needs
a `.clone()`. This is inherent to DREAM's atom representation, not a shim
shortcut: no `Copy` atom identity carrying the required `Encode`/`Decode` exists
to wrap. Documented so a porter hitting the move error has a breadcrumb.

Owner: `dreamvm-rustler-shim` type surface; see
[the shim roadmap](../plans/rustler-shim-ledger.md).

## Socket host edges (`dreamvm-bif-inet`)

### Modern closed socket identity is retained until VM retirement

OTP keeps a socket's NIF resource (and its final metadata) reachable until
the `{'$socket', Ref}` term is garbage-collected, so `socket:info/1` on a
just-closed handle returns the closed-state map. DREAM's modern sockets are
ref-keyed registry entries with no term-GC hook, so `close` instead retains a
lightweight closed snapshot (held out of the live registry, leaving every other
operation and the `socket:info/0` live counts unaffected) until the VM registry
is dropped. Controller exit cannot reclaim closed identity because another
process may still hold the socket reference. Explicit close, controller death,
and transfer to a dead controller publish this snapshot before removing the
live entry. Snapshots retain scalar metadata and counters, no descriptor or
resource metadata. The missing reference-GC hook prolongs internal retention
compared with OTP, including in a long-lived VM that closes many sockets.

Owner: `dreamvm-bif-inet` modern socket host.

### Classic `inet:info/1` omits the C-port accounting fields

OTP's `inet:info/1` includes `memory`, `input`, and `output`, which are
C-port-internal accounting (for example `output` counts port-command bytes, not
wire bytes, and `memory` is port allocation). DREAM's classic sockets are
resources with no faithful equivalent for those figures, so the crate omits the
keys rather than fabricating values (no-fabrication discipline). The socket's
real wire counters remain available through `inet:getstat/1,2`.

Owner: `dreamvm-bif-inet` classic socket host.

## SDK promotion candidates

### Elixir module casing inconsistency (`DreamVm.Grain` vs `DreamVM.LiveView.Adapter`)

Public Elixir helper modules currently mix `DreamVm.*` (`DreamVm.Grain`) and
`DreamVM.*` (`DreamVM.LiveView.Adapter`). Standardize the public Elixir module
prefix before `0.1` so user-facing guides and code share one spelling.

Owner: `dreamvm-cli` / Elixir runtime facade and `dreamvm-liveview`.

### No public `dreamvm::codec` / `dreamvm::bif::BifCtx` API for zero-copy dynamic `FlatMap` lookup and `SPACE_LITERAL` key-tuple identity checks

`dreamvm::codec::{TurnDecoder, TermSink}` and `dreamvm::bif::BifCtx` currently
expose typed wrappers, while dynamic zero-copy `FlatMap` atom-key scanning
(`dreamvm_core_heap::flatmap::find_atom_key_fast`) and `SPACE_LITERAL`
key-tuple pinning remain internal to `dreamvm-core-word` and
`dreamvm-core-heap`. Downstream frameworks that bind arbitrary contract-defined
Elixir/Erlang maps on live BIF hot paths (such as `dreamvm-koba`) therefore
have to import `dreamvm-core-word`, `dreamvm-core-heap`, and `dreamvm-core-bif`
directly rather than staying on the public `dreamvm` facade.

A safe public `dreamvm::codec::{TurnDecoder, TermSink}` / `dreamvm::bif::BifCtx`
promotion should preserve the underlying heap safety invariant: comparing a
`FlatMap` key tuple's raw `u64` (`RawWord`) coordinate for O(1) schema-cache
hits is sound **only** when **both** conditions hold: (1) the reference key
tuple lives in `SPACE_LITERAL` and is pinned for the lifetime of the consumer's
execution plan (for example via `persistent_term` / `LiteralPool`), **and** (2)
both coordinates belong to the identical `LiteralPool` identity (`Arc::ptr_eq` /
same VM). Comparing raw `RawWord` coordinates across different `LiteralPool`
instances or on movable `SPACE_YOUNG` or `SPACE_OLD` actor heaps is unsound
because distinct VMs have independent pools and minor/full GC cycles relocate
mutable heap objects.

Owner: `dreamvm` facade and `dreamvm-nif` core codec boundary.
