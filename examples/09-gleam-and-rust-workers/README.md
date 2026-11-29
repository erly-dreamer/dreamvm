# Example 09: Gleam and Rust Workers

## The Everyday Problem

A team writes its internal search service in Gleam: custom types keep the
request and result shapes checked at compile time, and OTP keeps the service
running. Ranking documents is the heavy part. Scoring every document against
every query word is plain number crunching over large in-memory tables, which
Rust handles well with compact vectors and hash maps that the garbage collector
never scans.

The usual ways to combine them each cost something. An external program behind
an Erlang port adds a second process to deploy and a serialization format to
maintain. A NIF runs inside the VM, but its glue code converts terms by hand
and a crash in native code can take the whole VM down. This example runs the Rust scorer
as an ordinary supervised process inside the same DREAM VM. Gleam calls it
with typed values, and the OTP supervisor starts and stops it like any other
worker.

## New Concepts in Plain English

- **Tuple wire contract (`#[term(tuple)]`):** A Gleam custom type compiles to a
  tagged Erlang tuple, so `Document(id, text)` travels as
  `{document, Id, Text}`. DREAM's Rust codec turns a named struct into a map
  by default; `#[term(tuple)]` makes it use that same tagged tuple instead.
  With matching shapes on both sides, Gleam values decode straight into Rust
  structs and Rust replies decode straight into Gleam records. Gleam
  developers can read the Rust structs as the same type declared twice; Rust
  developers can read the Gleam types as the wire format.
- **A Rust worker under an OTP supervisor (`dreamvm_native:spawn_link/3`):**
  The Rust scorer is a typed service, the Rust form of a `gen_server`.
  `register_service!` gives it a name, and the supervisor's child spec starts
  it with `dreamvm_native:spawn_link(bm25_scorer, Options, rust_bm25_scorer)`,
  which returns `{ok, Pid}` like any `start_link`. Because the scorer traps
  exits, stopping the application runs its `terminate` callback before the
  process ends.
- **One project file for both languages (`dreamvm.toml`):** `dreamvm run` and
  `dreamvm test` build the Rust crate, load it into every VM they start
  (including the one `gleam test` starts), and build the Gleam package.

## Step-by-Step Walkthrough

`dreamvm run` builds everything and runs `doc_search.main()`:

1. **Step 1 - Start the supervised Rust scorer:** `start()` starts the
   `doc_search` OTP application. Its supervisor starts the Rust `Bm25Scorer`
   through `dreamvm_native:spawn_link/3` and registers it as
   `rust_bm25_scorer`.
2. **Step 2 - Index and search:** Gleam indexes three runbook articles and
   searches for `"quorum lease timeout"`. The reply decodes into a Gleam
   `List(ScoredDoc)`, best match first. The certificate runbook shares no
   words with the query, so it is left out. `search` checks its `limit`
   before sending it, because the Rust side reads it as an unsigned 32-bit
   number and Gleam's `Int` has no such bound.
3. **Step 3 - Stop the application:** `stop()` stops the application. The
   supervisor asks the scorer to shut down, the scorer's `terminate` sends its
   final counts (documents indexed and queries served), and then the process
   exits with reason `shutdown`.

## File Map

Read the files in this order:

| File | Role | What It Does |
| :--- | :--- | :--- |
| `src/doc_search.gleam` | **DREAM (Gleam)** | The typed search API (`start`, `index_doc`, `search` with a checked `limit`, `stop`) and the walkthrough in `main` |
| `native/scorer/src/lib.rs` | **DREAM (Rust)** | The `#[term(tuple)]` request and reply types and the `Bm25Scorer` service with `trap_exit` and `terminate` |
| `native/scorer/src/bm25.rs` | **DREAM (Rust)** | The BM25 index and scoring, with a unit test |
| `src/doc_search_ffi.erl` | **Host Support (Erlang bridge)** | The OTP application and supervisor callbacks and the `gen_server:call` bridge |
| `test/doc_search_test.gleam` | **Tests** | Round trips Gleam records through Rust and checks ranking order, limit checks, and stop and restart |
| `test/doc_search_test_ffi.erl` | **Test Support** | Runs each test with the application started and always stops it afterwards |
| `gleam.toml`, `manifest.toml` | **Gleam Manifest** | The Gleam package, its dependencies, and its OTP start module |
| `native/scorer/Cargo.toml` | **Build Manifest** | The Rust crate, which depends on the full `dreamvm` SDK |
| `dreamvm.toml` | **Config** | Marks the directory as a Gleam project on DREAM and names the Rust crate |

The project uses the `dreamvm` command's full runtime (OTP plus Rust services),
and the Rust crate depends on the full `dreamvm` SDK so it can define typed
services that BEAM code starts and calls.

## Run and Test

You need the `dreamvm` command on your `PATH`
([Installing DREAM](../../docs/guides/install.md)), Gleam 1.19.2 for the
Gleam package, and the Rust toolchain with Cargo for the scorer crate.

```bash
cd examples/09-gleam-and-rust-workers
dreamvm run
dreamvm test
```

Expected output from `dreamvm run` after the build messages (OTP prints the
standard report when an application stops):

```text
Step 1: started doc_search; the supervisor started the Rust scorer
Step 2: indexed 3 runbooks
Step 2:   rb-101 scored 2.248
Step 2:   rb-303 scored 0.49
=INFO REPORT==== ... ===
    application: doc_search
    exited: stopped
    type: temporary

Step 3: stopped doc_search; the scorer's terminate reported 3 documents and 1 query
```

`dreamvm test` runs `gleam test` with the Rust crate loaded, then `cargo test`
for the scoring unit test in `native/scorer`.
