# Deploying a DREAM application

DREAM applications run in the foreground and fit standard service managers
(`systemd`, containers, Kubernetes). An application assembled with
`dreamvm build` bundles its BEAM code, linked Rust code, and runtime profile
into a single executable at `build/<name>`, so the target host needs only that
executable, its configuration, and any application-owned external resources.

- [Build and launch the application](#quick-start-deploy-in-four-commands)
- [Validate the service configuration](#check-the-deployment-before-starting-it)
- [Check readiness, signals, and exit status](#process-contract)
- [Install a systemd unit](#systemd) or [deploy to Kubernetes](#kubernetes)
- [Troubleshoot startup](#when-a-node-does-not-start)

## Quick start: deploy in four commands

For an application named `my_app`, list the OTP applications to start in
`[project] start_apps` in your production manifest, or pass `--start my_app`
to the daemon. An OTP application is a named group of BEAM modules that can
start and stop together. Build on a machine with the project's toolchains,
then run the last three commands on the target with the executable and manifest.

```console
$ dreamvm build --locked --profile prod
$ ./build/my_app doctor
$ ./build/my_app daemon --manifest dreamvm.toml --check
$ ./build/my_app daemon --manifest dreamvm.toml
```

The locked build uses the project's lockfiles and ignores `dreamvm.local.toml`.
On the target, `doctor` checks the executable and its host. The last command
keeps the node in the foreground so the service manager can follow its lifetime.

The systemd example assumes you installed the executable at `/opt/my_app/bin/my_app` and
the manifest at `/etc/my_app/dreamvm.toml`. For a worked example with probes
and Phoenix assets, follow [Production daemons and releases](../../guides/build-and-ops/03-production-daemons-and-releases.md).
If you already deploy a directory built by Elixir's release tool, use the
[Mix release reference](mix-releases.md).

## Check the deployment before starting it

Validate the same executable, environment, and base manifest that the service
will use. To layer site-specific settings over that manifest, add
`--config FILE` or set `DREAMVM_CONFIG` for both the check and the service.

```console
$ /opt/my_app/bin/my_app daemon --manifest /etc/my_app/dreamvm.toml --check
```

After the banner, look for `dreamvm daemon: config OK (--check), not starting`
and exit status `0`. That confirms DREAM could resolve the manifest,
`vm.args`, `sys.config`, and the node and cookie settings. A real boot also
loads the application code and binds sockets, so check readiness and make a
request on the application's own port before sending it traffic.

Keep the distribution cookie, the shared secret used by peer nodes, out of
the manifest. `DREAMVM_COOKIE` and `ERL_COOKIE` override `[node] cookie`.
You can also mount a cookie file at the service account's
`$HOME/.erlang.cookie` with mode `0600`. Set
`DREAMVM_COOKIE_MODE=fail_if_missing` to refuse startup of a named node
when no cookie is available.

A relative path such as `[logging] file` resolves against the directory of
the manifest or overlay that sets it. A relative path supplied on the command
line or in the environment uses the service's working directory.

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
  During teardown, `/readyz` returns `503` until the listener closes.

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

`--shutdown-time 30000` gives OTP's `init` 30 seconds to stop applications
before it forces the remaining processes to terminate. Zero lets them drain
indefinitely. When you omit the option, a guest `-shutdown_time` takes
precedence over an explicit `[vm] shutdown_timeout` in `dreamvm.toml`. Set a
longer wall-clock deadline in the service manager, such as the 35 seconds in
the examples below. For the full precedence rules, see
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
ExecStartPre=/opt/my_app/bin/my_app daemon --manifest /etc/my_app/dreamvm.toml --check
ExecStart=/opt/my_app/bin/my_app daemon --manifest /etc/my_app/dreamvm.toml --shutdown-time 30000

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
            - --manifest
            - /etc/my_app/dreamvm.toml
            - --shutdown-time
            - "30000"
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

Use an immutable image tag or digest so you can roll back to the same build.
The Service exposes application port 4000, while the kubelet probes port
9090 directly. A successful readiness probe confirms VM startup. Make an
application request to check that the service can handle traffic.

Put service-critical initialization in an OTP application named in
`[project] start_apps`. The daemon waits for that startup call to finish.
An Erlang startup expression such as `-eval` can still be running after the
boot script has reported `started`. Before replacing a pod, remove it from
traffic and give the application time to finish in-flight requests.

### Distributed pods

Each running BEAM node needs its own name so peers can reach a specific
pod. For a DREAM cluster that dials peers on a fixed port, configure the
following settings.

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

If peers use the Erlang Port Mapper Daemon (EPMD) to find distribution
ports, configure a registry they can all reach. DREAM uses one numeric
`--epmd-address IP:PORT` (or `[node] epmd`) for peer lookups. Select how
the node uses it with `--epmd-mode`, `DREAMVM_EPMD_MODE`, or `[node] epmd_mode`.

| Mode | Registry behavior |
| --- | --- |
| `auto` (default) | Use the registry if it answers, otherwise start one on the configured port. |
| `embedded` | Start a registry on that port on all interfaces of the address family. |
| `external` | Connect to a separately managed registry at the configured address. |
| `private` | Bind exactly the configured address. A loopback address keeps the registry local. |
| `none` | Skip EPMD registration. Peers need another way to find the node, such as a fixed `ERL_DIST_PORT`. |

For remote reachability checks and the full set of launch options, use the
[daemon and cluster command reference](../cli/daemon-and-cluster.md).

Physical BEAM pids disappear with the old pod. DREAM does not yet provide
transparent process migration or application-aware draining across a rolling
deployment.

## When a node does not start

Check configuration first, then keep the original stderr and crashdump:

```console
$ /opt/my_app/bin/my_app daemon --manifest /etc/my_app/dreamvm.toml --check
```

For a running node, use the [diagnostic runbook](diagnostics.md) and
[operator observability reference](observability.md). They map boot,
distribution, mailbox, and memory symptoms to the relevant commands and trace
controls.
