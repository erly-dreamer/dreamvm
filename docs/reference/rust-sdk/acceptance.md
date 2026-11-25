# Check a Rust and BEAM application

DREAM's acceptance suite runs a Phoenix application on an assembled runtime
and compares BEAM behavior with the pinned OTP release. It exercises
LiveView, Channels, PubSub, Presence, JSON endpoints, TLS, HTTP/2, code
reload, and distribution through real daemon processes. The application
source is in [acceptance/phoenix_app](../../../acceptance/phoenix_app/).

DREAM executes BEAM bytecode with Tier-1 and Tier-2 Cranelift JIT compilation
by default and supports build-time `.text` AOT compilation via `--codegen`.
Runtime-installed compiled Rust service factories and linked `#[bif]` functions
support BEAM callers; see [Use Erlang and Rust](../../guides/erlang-with-rust.md).
For Rust LiveView components backed by Phoenix's socket process, see the
[Tokenboard example](../../../examples/tokenboard/) and the
[LiveView SDK reference](liveview.md).

## Prepare and run

Install the pinned tools and compile the Phoenix fixture from the workspace
root:

```console
just acceptance-fixtures
```

Run the full suite with:

```console
just acceptance
```

The recipe assembles a locked executable, starts temporary nodes and TLS
endpoints, and treats a missing prerequisite or reported skip as a failure.
A bare Cargo test can skip external prerequisites, so use the strict recipe
for release evidence.

For a focused BEAM and Phoenix check:

```console
just acceptance-test phoenix_features
```

For an Elixir source edit, use the source-backed runtime:

```console
just acceptance-test-dev phoenix_features
```

`just acceptance-phoenix-reload` changes an Elixir module and resource,
then checks that Phoenix serves the new revision through DREAM's bundled
Mix. See the [acceptance application guide](../../../acceptance/README.md)
for the assembly layout and test workflow.

## Rust boundary evidence

The Rust SDK's selected boundary is exercised by its external consumer
fixtures and the public test facade. `dreamvm-test` runs committed `.beam`
fixtures, sends typed or portable values through one selected process owner,
and observes detached results. The resource echo fixture covers exact
resource ownership through the selected NIF codec. The external linked-Rustler
consumer loads a committed wrapper through `code:load_binary` and `on_load`,
then checks normal return and exceptions, dirty CPU/I/O resource identity,
reload rejection, and independent VM activation. Its held dirty-call control
kills the original caller before releasing the Rust body, then checks no BEAM
continuation, retained old-generation resource-binary decoding, and final
once-only destruction. The native-only consumer
checks pid, mailbox, and supervision use without a BEAM engine.

The `just preflight` SDK consumer stage checks default, native-only, and
feature-unified dependency graphs. Use focused crate tests while changing one
boundary, then run preflight after an integrated runtime change. For a first
application example, see [Coming from Rust](../../guides/coming-from-rust.md).
