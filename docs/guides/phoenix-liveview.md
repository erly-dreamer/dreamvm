# Phoenix and LiveView on DREAM

DREAM runs the Phoenix application under
[`acceptance/phoenix_app`](../../acceptance/phoenix_app/) as BEAM code. The
selected runtime drives LiveView, Channels, PubSub, Presence, HTTP, TLS, and
distribution through real daemon processes. Application code in this checked
path is Elixir; a Rust LiveView adapter is not part of the current runtime.

## Run the checked application

Install the pinned tools and prepare the fixture from the workspace root:

```console
mise install
just acceptance-fixtures
```

Run the Phoenix feature check or the full acceptance suite:

```console
just acceptance-test phoenix_features
just acceptance
```

The feature test covers JSON endpoints and BEAM application behavior. Other
acceptance binaries cover LiveView WebSocket joins and events, cross-node
PubSub and Presence, Channels, HTTP/2, and TLS. See the
[acceptance guide](../reference/rust-sdk/acceptance.md) for the exact test
surface and commands.

## Develop and deploy

The assembled executable can run the application's Mix commands:

```console
./build/bin/dreamvm mix phx.server
```

`just acceptance-phoenix-reload` edits an Elixir module and resource, then
checks that Phoenix serves the new revision. For an existing Mix release,
use DREAM's compatibility entries as described in [Deployment](deployment.md).

Runtime-installed compiled Rust service factories can be started from BEAM;
see [Use Erlang and Rust](erlang-with-rust.md). Generated native execution
remains unavailable. The former Tokenboard Rust integration remains in Git
history. Use the BEAM-only Phoenix fixture for current runtime evaluation.

See [known limitations](../reference/known-limitations.md) before a production
trial, and [What works today](../reference/what-works.md) for the checked
scenarios.
