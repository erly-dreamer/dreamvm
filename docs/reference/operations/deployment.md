# Deploying a DREAM application

DREAM applications run in the foreground and fit standard service managers
(`systemd`, containers, Kubernetes). An application assembled with
`dreamvm build` bundles its BEAM code, linked Rust code, and runtime profile
into a single executable at `build/<name>`, so the target host needs only that
executable, its configuration, and any application-owned external resources.

## Quick start: deploy in four commands

Assemble the executable, verify runtime prerequisites on the target host, check
the configuration, and start the daemon:

```console
$ dreamvm build --locked --profile prod
$ ./build/my_app doctor
$ ./build/my_app daemon --config dreamvm.toml --check
$ ./build/my_app daemon --config dreamvm.toml
```

- `dreamvm build --locked --profile prod` writes a standalone binary to
  `build/my_app` using committed `Cargo.lock` and BEAM lockfiles while ignoring
  `dreamvm.local.toml`.
- `./build/my_app doctor` checks the embedded runtime digests, EPMD, cookie
  prerequisites, and host environment before first boot.
- `./build/my_app daemon --config dreamvm.toml --check` validates
  `dreamvm.toml`, `vm.args`, `sys.config`, environment overrides, and
  node/cookie settings without booting the BEAM runtime, loading `.app` files
  for `start_apps`, or binding sockets (exiting `0` on success or `2` on error)
  so CI and `ExecStartPre` catch configuration typos before rollout.

On a production host, copy `build/my_app` to `/opt/my_app/bin/my_app` and copy
your production `dreamvm.toml` to `/etc/my_app/dreamvm.toml` (the paths used
in the `systemd` and Kubernetes examples below). Substitute `dreamvm` when
running a loose application tree during development. If you ship an existing `mix release` tree
instead of assembling a single executable, see
[Mix releases](mix-releases.md). See
[Application assembly](../../guides/assembly.md) for build options,
[VM tuning](vm-tuning.md) for scheduler and `vm.args` flags, and
[Known limitations](../known-limitations.md) before committing to a deployment.

## Check the deployment before starting it

Run the same executable and configuration that the service will use:

```console
$ /opt/my_app/bin/my_app daemon --config /etc/my_app/dreamvm.toml --check
dreamvm daemon: DREAM <version> -- node <name@host>
dreamvm daemon: BEAM-compatible VM (OTP-compat dist; -proto_dist inet_tls when [node.tls] set)
dreamvm daemon: config OK (--check), not starting
```

The `DREAM` and `BEAM-compatible VM` lines are the startup banner; the final
`config OK (--check), not starting` line is the success signal, and the process
exits `0` after printing it. On a configuration error the command writes the
offending field to stderr and exits `2`.

`--check` parses and validates `dreamvm.toml`, `vm.args`, `sys.config`,
environment overrides, and node/cookie settings without booting the BEAM
runtime or binding sockets. It does not execute a `.boot` script, load `.app`
files for `start_apps` or other BEAM modules, start applications, validate
native targets, or prove that remote nodes are reachable. Treat it as a fast
configuration gate, not a dry run of boot.

Keep secrets out of `dreamvm.toml`. `DREAMVM_COOKIE` and `ERL_COOKIE` override
the file's distribution cookie. DREAM can also read `$HOME/.erlang.cookie`;
mount a cookie file at that exact path with mode `0600` if an environment
variable is not appropriate. `DREAMVM_COOKIE_MODE=fail_if_missing` stops a
distributed node when none of those sources provides a usable cookie, instead
of minting a development cookie.

Relative paths in `dreamvm.toml` resolve relative to the directory containing
the configuration file (or the process working directory for external runtime
files). Use absolute paths or set the working directory explicitly in service
units.

## Process contract

`my_app daemon` does not fork or write a pidfile. Its stdout and stderr belong
to the service manager. Unless a log file is configured, logs go to stderr.

The health listener is optional:

- `/healthz` returns `200` while the listener is running.
- `/readyz` returns `503` during boot and `200` after configured applications
  have started. `dreamvm daemon` boots through OTP's real `init:boot/1` and
  waits until `{progress, started}` and all `[project] start_apps` / `--start`
  applications finish starting before reporting `/readyz` `200` and
  `sd_notify READY=1`. On a distributed node, DREAM also waits for its
  listener, `sync_nodes` barrier, and deferred distributed applications.

Configure it with `--healthz-addr IP:PORT`, `DREAMVM_HEALTH_BIND`, or
`[observability] health_bind` in [`dreamvm.toml`](../configuration.md). A bind
failure is logged but does not stop the VM, so deployment checks should also
verify that the endpoint becomes reachable.

### Signals

| Signal | Behavior |
| --- | --- |
| `SIGTERM` | Goes to `erl_signal_server`, where kernel's handler calls `init:stop/0`: applications stop, the node leaves EPMD and distribution, and DREAM exits `0`. A daemon that booted no kernel stops the same way without it. |
| `SIGINT` | Starts the same graceful shutdown when no interactive break menu owns Ctrl-C. |
| `SIGUSR1` | Writes a best-effort live crashdump without stopping the VM. |
| `SIGHUP` | Flushes stderr and, on Linux when stderr names a file, reopens it for log rotation. Configuration is not reloaded. |
| `SIGUSR2` | Logged and ignored by `dreamvm daemon` (Unix `-heart` supervision uses its own `{packet, 2}` watchdog protocol). |
| `SIGQUIT` | Goes to `erl_signal_server`, where kernel's handler halts the node. |

The `SIGUSR1`, `SIGHUP`, and `SIGUSR2` rows are `dreamvm daemon` additions.
They apply while the signal keeps its default disposition; once an application
calls `os:set_signal/2` for that signal, the application's choice applies
instead. `dreamvm erl` and the other launchers behave as OTP's `erl`:
`SIGUSR1` halts the node, and `SIGHUP` and `SIGUSR2` terminate it.

A second `SIGINT` during shutdown forces an immediate non-zero exit. This is
the operator's escape hatch for a stuck drain. A service manager can use
`SIGKILL` after its own stop deadline as the final backstop.

Until the node has booted, `SIGTERM` is a boot cancellation: DREAM exits 0
immediately and does not run the application shutdown drain. The node has
booted once its configured applications run and `init` reports `started`.

`dreamvm daemon --shutdown-time MS` bounds the `SIGTERM` drain: a positive
`MS` is forwarded to OTP `init` as `-shutdown_time`, which forces the remaining
processes to stop when it fires, and `0` means no deadline (the drain waits
indefinitely). `dreamvm.toml` `[vm] shutdown_timeout` is resolved in
`dreamvm config effective` for host/SDK configuration consumers; the daemon does
not read it. Also set your service manager's stop timeout (`TimeoutStopSec=` in
`systemd`, `terminationGracePeriodSeconds` in Kubernetes) as the hard wall-clock
kill boundary after `SIGTERM`; see
[VM tuning](vm-tuning.md#shutdown-deadline--shutdown_time-and-code-mode--mode).

### Exit status

| Code | Meaning |
| --- | --- |
| `0` | Successful `--check` or clean shutdown. |
| `1` | Node termination, reboot request, or OTP startup failure (including a missing `.app` file when starting `start_apps` during real boot). |
| `2` | Startup usage or configuration error (including `--check` failures). |
| `3` | Startup boot script, module, or payload load error. |

BEAM code can request another status with `init:stop(N)`; that value becomes
the process exit status and can therefore overlap the startup codes above. A
forced second signal and a Rust panic also exit unsuccessfully. Preserve stderr
and any crashdump when reporting an unexpected exit.

## systemd

DREAM sends `READY=1` at the same point as `/readyz` and `STOPPING=1` before
its shutdown drain, so use `Type=notify` rather than guessing at startup time:

```systemd
[Unit]
Description=My DREAM application
After=network-online.target
Wants=network-online.target

[Service]
Type=notify
NotifyAccess=main
User=my_app
Group=my_app
WorkingDirectory=/opt/my_app
EnvironmentFile=/etc/my_app/environment
ExecStartPre=/opt/my_app/bin/my_app daemon --config /etc/my_app/dreamvm.toml --check
ExecStart=/opt/my_app/bin/my_app daemon --config /etc/my_app/dreamvm.toml
ExecReload=/bin/kill -HUP $MAINPID

Restart=on-failure
RestartSec=2s
TimeoutStartSec=120s
TimeoutStopSec=35s

StandardOutput=journal
StandardError=journal
LimitNOFILE=65536

[Install]
WantedBy=multi-user.target
```

The environment file can contain the cookie without putting it in the unit:

```sh
DREAMVM_COOKIE=replace-with-a-secret
DREAMVM_COOKIE_MODE=fail_if_missing
DREAMVM_LOG_LEVEL=info
```

Protect that file so only the service account and administrators can read it.
`Restart=on-failure` restarts crashes and boot failures, but not a clean
operator stop. Inspect failures with:

```console
$ journalctl -u my_app -n 100
$ journalctl -u my_app -f
```

## Kubernetes

Start with a non-distributed, single-replica application. This keeps ordinary
container deployment separate from cluster identity and discovery. The
application code remains inside the executable, and
`terminationGracePeriodSeconds` enforces the pod's hard shutdown deadline while
`init:stop/0` drains OTP applications:

```yaml
apiVersion: v1
kind: Service
metadata:
  name: my-app
spec:
  selector:
    app: my-app
  ports:
    - name: application
      port: 4000
---
apiVersion: v1
kind: ConfigMap
metadata:
  name: my-app-config
data:
  dreamvm.toml: |
    [project]
    start_apps = ["my_app"]

    [observability]
    health_bind = "0.0.0.0:9090"
---
apiVersion: apps/v1
kind: Deployment
metadata:
  name: my-app
spec:
  replicas: 1
  selector:
    matchLabels:
      app: my-app
  template:
    metadata:
      labels:
        app: my-app
    spec:
      terminationGracePeriodSeconds: 35
      containers:
        - name: my-app
          image: registry.example/my-app:<version>
          command: ["/app/my_app"]
          args:
            - daemon
            - --config
            - /etc/my_app/dreamvm.toml
          ports:
            - name: application
              containerPort: 4000
            - name: health
              containerPort: 9090
          readinessProbe:
            httpGet:
              path: /readyz
              port: health
            periodSeconds: 2
          livenessProbe:
            httpGet:
              path: /healthz
              port: health
            periodSeconds: 10
          volumeMounts:
            - name: config
              mountPath: /etc/my_app
              readOnly: true
      volumes:
        - name: config
          configMap:
            name: my-app-config
```

Pin the `image:` tag to the release being deployed rather than `latest`, so a
pod pull is reproducible and a rollback targets a known build.

Readiness is published after boot. On a distributed node, DREAM waits until the
distribution listener, `sync_nodes` barrier, and deferred distributed
applications are ready as well. Readiness does not perform
application-specific traffic draining or migrate in-flight work before a pod
is replaced; add that behavior at the application or routing layer.

On the distributed compatibility-launcher path, command-line `-s`, `-run`, and
`-eval` functions are spawned just before readiness and begin executing in the
serve loop. Readiness does not wait for those functions to return. Put
service-critical startup in an OTP application listed under `[project]
start_apps`, where DREAM can wait for the application to reach `running`.

### Distributed pods

A BEAM node name is a process identity, not a replica-set identity. Two live
pods must never use the same name. A practical DREAM-only container cluster
needs:

- a StatefulSet and headless Service that give every pod a stable, unique,
  reachable hostname;
- a unique `DREAMVM_NODE=name@host` for every pod;
- the same cookie supplied from a Kubernetes Secret through `DREAMVM_COOKIE`;
- `DREAMVM_COOKIE_MODE=fail_if_missing`;
- one fixed `ERL_DIST_PORT` on every pod, which makes DREAM dial the peer's
  hostname at that port and bypass EPMD; and
- a `[node] seed_nodes` list or another discovery layer that supplies the
  complete `name@host` identities to dial.

If peer discovery is part of boot, set `publishNotReadyAddresses: true` on the
headless Service so pod DNS does not depend on `/readyz` becoming healthy first.
Without it, readiness and `sync_nodes` can wait on each other.

Do not treat one embedded EPMD per pod as cluster discovery. DREAM uses one
configured EPMD address for all outbound peer lookups, and `[node] epmd`
accepts a numeric socket address rather than a Service DNS name. A shared
external EPMD or custom `epmd_module` can be used when OTP-compatible EPMD
discovery is required, while the fixed-port bypass is the simpler DREAM-only
container shape today.

Physical BEAM pids disappear with the old pod. DREAM does not yet provide
transparent process migration or application-aware draining across a rolling
deployment.

## When a node does not start

Check configuration first, then keep the original stderr and crashdump:

```console
$ /opt/my_app/bin/my_app daemon --config /etc/my_app/dreamvm.toml --check
```

For a running node, use the [diagnostic runbook](diagnostics.md) and
[operator observability reference](observability.md). They map boot,
distribution, mailbox, and memory symptoms to the relevant commands and trace
controls.
