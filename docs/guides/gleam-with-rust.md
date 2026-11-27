# Use Gleam and Rust with DREAM

DREAM runs Gleam's Erlang-target `.beam` output alongside `gleam_stdlib`,
`gleam_erlang`, and `gleam_otp`. Gleam applications can supervise stateful Rust
workers over typed tuple protocols, and Rust hosts can call compiled Gleam
modules through `#[beam_module]`.

For packaging a Gleam + Rust project (`beam = { kind = "gleam" }`) into
`build/<name>` with `dreamvm.toml`, see [Application assembly](assembly.md) and
the [Gleam conformance summary](../reference/conformance/gleam.md). For a
complete runnable project, see
[`09-gleam-and-rust-workers`](../../examples/09-gleam-and-rust-workers/).

## Match Gleam records with `#[term(tuple)]`

Gleam compiles custom types (`pub type RankQuery { RankQuery(query: String, limit: Int) }`)
into tagged Erlang tuples (`{rank_query, Query, Limit}`). In DREAM's Rust codec,
named-field structs default to BEAM maps, so add `#[term(tuple)]` on Rust
structs and struct variants exchanged with Gleam:

```rust
use dreamvm::prelude::*;

#[derive(Clone, Debug, Decode, Encode, Request)]
#[term(tuple)]
#[reply(Vec<ScoredDoc>)]
pub struct RankQuery {
    pub query: String,
    pub limit: u32,
}

#[derive(Clone, Debug, Decode, Encode)]
#[term(tuple)]
pub struct ScoredDoc {
    pub doc_id: String,
    pub score_millis: i64,
}
```

Unit variants encode as snake-case atoms and single-tuple variants encode as
`{tag, Value}`, matching Gleam's Erlang target directly. See
[Messages and terms](messages-and-terms.md) for tag overrides (`#[term(tag = "...")]`).

## Supervise and call a Rust service from Gleam

Register the Rust `TypedGenServer` constructor with
`dreamvm::register_service!("bm25_scorer", start_scorer)` (returning `true` from
`TypedGenServer::trap_exit` when `terminate` should run during OTP supervisor
shutdown). Bind `dreamvm_native:spawn_link/3` in Gleam with `@external` or a
small Erlang FFI helper module:

```gleam
import gleam/dynamic.{type Dynamic}
import gleam/erlang/atom.{type Atom}
import gleam/erlang/process.{type Pid}

pub type RankQuery { RankQuery(query: String, limit: Int) }
pub type ScoredDoc { ScoredDoc(doc_id: String, score_millis: Int) }

@external(erlang, "dreamvm_native", "spawn_link")
pub fn start_rust_scorer(kind: Atom, init: Int, name: Atom) -> Result(Pid, Dynamic)

@external(erlang, "doc_search_ffi", "search")
pub fn search(server: Atom, query: RankQuery) -> List(ScoredDoc)
```

In `doc_search_ffi.erl`, forward the typed tuple through `gen_server:call/2`
(or supervise the worker in an OTP child spec calling
`{dreamvm_native, spawn_link, [bm25_scorer, InitArg, rust_bm25_scorer]}`). Both
Gleam's `gleam_otp` supervisors and standard OTP supervisors restart crashed
Rust workers from a fresh constructor call while preserving subject and monitor
semantics.

## Run, test, and live reload

With `[project] beam = { kind = "gleam" }` and `[rust] manifest = "..."` in
`dreamvm.toml`, DREAM builds Gleam and preloads your linked Rust crate
automatically across `run`, `test` (including `gleam test`), and `dev`:

```console
cd examples/09-gleam-and-rust-workers
dreamvm run
dreamvm test
dreamvm dev
```

## What to read next

- [`09-gleam-and-rust-workers`](../../examples/09-gleam-and-rust-workers/):
  runnable Gleam search application supervising a Rust BM25 scorer.
- [Call BEAM code from Rust](calling-beam-from-rust.md),
  [Interactive development and hot reload](dev-workflow-and-hot-reload.md), and
  [Application assembly](assembly.md).
