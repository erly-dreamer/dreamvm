# Deployment

Deploying a DREAM application is mostly a matter of copying one file. Assembly
produces a standalone executable containing the VM, the runtime profile, and
your BEAM code, so there is no Erlang to install, no ERTS directory, and no
shared objects to locate at startup.

This guide covers running that executable as a long-lived node, the alternative
path for an existing Mix release, and how to check an installation.

Read [known limitations](../reference/known-limitations.md) before committing
to a deployment.

## Running a node

`dreamvm daemon` starts the VM, starts the applications you ask for, and serves
until it is signalled:

```console
dreamvm daemon --name n1@127.0.0.1 --start my_app
```

After readiness, `SIGTERM` and `SIGINT` begin a graceful shutdown: supervisors
stop their children, processes get their configured shutdown budget, and the
node exits. A second signal terminates immediately. Before readiness, `SIGTERM`
cancels boot. That contract is what makes the process behave under an init
system or a container orchestrator.

## Distribution

A clustered node needs a name and a shared cookie:

```console
dreamvm daemon --name n1@127.0.0.1 --cookie mycluster
```

The cookie authenticates the distribution handshake. Without `--cookie`, DREAM
uses `~/.erlang.cookie`, creating it if absent (the same default OTP uses).

EPMD is handled automatically by default: DREAM connects to an existing EPMD if
one is reachable and starts its embedded one otherwise. Set `--epmd-mode`
explicitly only when your environment requires a particular arrangement.

See [Distributed clusters](distributed-clusters.md) for cluster formation and
the registries built on top of it.

## Configuration

Deployment configuration lives in unified `dream.toml`. Validate it without
starting the node:

```console
dreamvm config check
dreamvm daemon --config dream.toml --check
```

This parses the configuration and application metadata and exits. Worth wiring
into CI, since a configuration error found at deploy time is found during an
outage window.

The [unified `dream.toml` reference](../reference/configuration.md) documents
every field, profile, target override, and environment variable.

## Running an existing Mix release

If you already ship a Mix release, you can run it on DREAM without assembling
anything. Build the release without ERTS, so its start scripts use the runtime
they find on `PATH`:

```elixir
releases: [
  my_app: [include_erts: false]
]
```

Put the DREAM installation's `bin/` directory first on `PATH` before invoking
the generated release script. The standard commands (`start`, `daemon`, `rpc`,
and `remote`) then route through DREAM.

One consequence to plan for: Mix disables hot code upgrades when
`include_erts: false`, so this path suits full-node replacement rather than
in-place upgrade.

Alternatively, `dreamvm daemon --release-root DIR` boots an existing release
tree directly, including its boot script, config, and node defaults.

## Checking an installation

```console
dreamvm doctor
```

`doctor` inspects the runtime embedded in the executable and the local node
prerequisites, and reports what it finds. Run it on a new host before the first
deploy.

For health checking from an orchestrator, `--healthz-addr HOST:PORT` (or
`[observability] health_bind` in `dream.toml`) serves `/healthz` and `/readyz`.
See [Observability](observability.md).

## What runs in production today

DREAM boots and runs, verified by the acceptance suite:

- **Phoenix LiveView clusters:** multiple nodes over mutual TLS, serving
  LiveView pages with PubSub and Presence across the cluster.
- **Mix releases:** standard `mix release` builds, unmodified, using their own
  generated start scripts.
- **Rust-owned process homes:** native-only Rust applications using pids,
  mailboxes, links, monitors, and supervision without a BEAM engine.
- **Linked Rust functions and services:** `#[bif]` functions, supported
  Rustler 0.37.4 crates, and runtime-installed Rust service factories callable
  from BEAM; see [Call Rust from BEAM code](calling-rust-from-beam.md) and
  [Use Erlang and Rust](erlang-with-rust.md).

[What works end-to-end today](../reference/what-works.md) names the test or
example behind each claim.

DREAM is pre-1.0 with open compatibility, packaging, and performance work.
Treat it as something to evaluate and pilot rather than a drop-in production
default, and read [known limitations](../reference/known-limitations.md) first.

## What to read next

This guide is the orientation. Two longer references pick up where it stops:

- [Deployment reference](../reference/operations/deployment.md): the full
  process contract, plus worked `systemd` units and Kubernetes manifests.
- [Mix release reference](../reference/operations/mix-releases.md): release
  discovery, configuration overrides, the generated `bin/my_app` script,
  `vm.args` compatibility, and rolling replacement.

Then:

- [Distributed clusters](distributed-clusters.md): cookies, EPMD, and clustered
  registries.
- [Observability](observability.md): logging, inspection, crashdumps, probes.
- [Application assembly](assembly.md): producing the executable you deploy.
- [Troubleshooting](troubleshooting.md) and the
  [diagnostic runbook](../reference/operations/diagnostics.md) when something
  will not start.
