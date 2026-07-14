# Rust interop issue register

This is the maintainer register for confirmed Rust interoperability defects,
missing runtime mechanisms, and sharp edges. User-visible deployment limits are
summarized in [Known limitations](../known-limitations.md). Planned work belongs
in the [interop backlog](../process/backlog.md#1-the-interop-buildout).

Delete an entry when it is fixed. Git history records the fix; this page does
not keep resolved items.

## Missing runtime mechanisms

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

### Interrupted producers can outlive `dreamvm build`

Producer deadlines terminate the command's Unix process group, but interrupting
the parent build does not run that cleanup. For example, start a clean Phoenix
assembly with:

```console
dreamvm build --manifest acceptance/tokenboard.dream.build.toml --locked
```

Press Ctrl-C while `mix compile` is running, then inspect `ps`: the producer VM
continues after `dreamvm build` exits. The build command must own its producer
process group on cancellation and termination as well as on its configured
deadline. A regression should interrupt the parent, prove that the compiler and
any descendants exit, and verify that build scratch can be removed.

The default self-hosted Mix path also has no practical large-Phoenix acceptance
proof yet. In the first Tokenboard clean build it stopped producing application
output after the first four dependencies while the VM remained alive. The
Tokenboard release fixture uses an explicit pinned host-Mix wrapper so artifact
assembly and runtime acceptance remain separate from that compiler workload.
Do not treat the wrapper as proof that the default producer handles this graph;
add a bounded self-hosted regression before making that claim.

Owner: `dreamvm-cli` producer execution and mixed-language assembly.
