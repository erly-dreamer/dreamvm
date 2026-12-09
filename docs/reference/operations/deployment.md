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

List the OTP applications to start in `[project] start_apps`. An OTP
application is a named group of BEAM modules that can start and stop
together. Build on a machine with the project's toolchains,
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

If you deploy only the executable, `./build/my_app daemon` uses the start
list embedded by `dreamvm build`. This fallback applies only when the daemon
loads no manifest (including a discovered `dreamvm.toml`), loads no overlay
from `--config` or `DREAMVM_CONFIG`, and receives no `--start`. Otherwise it
starts the runtime configuration's list plus any `--start APP` entries. An
empty list in a deployed manifest stays empty unless you add `--start`.

A single executable built by `dreamvm build` does not execute Mix's
`config/runtime.exs`. If that file reads `SECRET_KEY_BASE`, `DATABASE_URL`,
or `PORT`, provide the resulting endpoint and database settings in a protected
`sys.config` and pass `--sys-config FILE`. To have the release read those
variables itself, deploy its Mix release directory with `--release-root`.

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
For overlapping settings such as the node name, explicit DREAM options take
priority over OTP flags from `vm.args`, which override the environment and
TOML. For example, check `vm.args` for `-name` before changing `[node] name`.

## Process contract

`my_app daemon` does not fork or write a pidfile. Its stdout and stderr belong
to the service manager. Unless a log file is configured, logs go to stderr.

The health listener is optional:

- `GET /healthz` returns `200` whenever the listener can answer, including
  during boot and teardown. It does not check application progress. After
  the listener closes, neither probe can return an HTTP status.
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
| `SIGHUP` | Flushes stderr. On Linux and macOS, when stderr points to a file, reopens it for log rotation. Configuration is not reloaded. |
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
indefinitely. Without the option, OTP's `-shutdown_time` in milliseconds
applies, including an immediate timer for `-shutdown_time 0`. The next
fallback is an explicit `[vm] shutdown_timeout` in `dreamvm.toml`, given as
integer seconds or a string such as `"30s"` or `"500ms"`. With all three
unset, the drain is unbounded. Allow extra time in the service manager for
shutdown hooks and process exit. For the full precedence rules, see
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
StateDirectory=my_app
WorkingDirectory=/var/lib/my_app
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

By default, the daemon writes crashdumps in its working directory. Here
systemd creates a writable state directory for `my_app`, so the executable
can stay on a read-only mount. If `WorkingDirectory` must be read-only,
set `[observability.crashdump] path` to an absolute file in the writable
directory, such as `/var/lib/my_app/erl_crash.dump`.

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

Start with a single-replica application. For a statically linked Linux
`build/my_app` targeting the pod's CPU, this Dockerfile copies the binary
and starts it as PID 1. BusyBox supplies the `sleep` and `kill` commands
used below. For a dynamically linked build, choose a base with its required
C library and shared libraries.

```dockerfile
FROM busybox:1.36
COPY build/my_app /app/my_app
USER 65534:65534
WORKDIR /tmp
ENTRYPOINT ["/app/my_app"]
CMD ["daemon"]
```

Build and publish the image to your registry, then substitute its tag for
`registry.example/my-app:1.0` in the manifests below. This Deployment mounts
the start list and probe address from a ConfigMap.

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
      terminationGracePeriodSeconds: 40
      containers:
        - name: my-app
          image: registry.example/my-app:1.0
          command: ["/app/my_app"]
          args:
            - daemon
            - --manifest
            - /etc/my_app/dreamvm.toml
            - --shutdown-time
            - "30000"
          lifecycle:
            preStop:
              exec: {command: ["sleep", "5"]}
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
During an incident, [request a live crashdump](observability.md#crashdumps)
and copy it from the pod before replacement if you use ephemeral storage.

Put service-critical initialization in an OTP application named in
`[project] start_apps`. The daemon waits for that startup call to finish.
An Erlang startup expression such as `-eval` can still be running after the
boot script has reported `started`. During pod termination, the five-second
`preStop` delay gives Service routing changes time to propagate before
`SIGTERM`. The hook uses part of the 40-second grace period, leaving 30
seconds for the OTP drain and five for process exit. Adjust the delay to
the time your load balancer needs. See the [pod termination sequence](https://kubernetes.io/docs/concepts/workloads/pods/pod-lifecycle/#pod-termination-flow).

### Distributed pods

Each BEAM node needs a distinct, reachable name. This two-pod example uses
the first pod as a seed. Create a Secret named `my-app-cookie` with the
shared cookie under the key `cookie` in the same namespace. The headless
Service publishes pod names before readiness so peers can find each other
during boot. Keep client traffic on a separate Service that honors readiness.

```yaml
apiVersion: v1
kind: Service
metadata: {name: my-app-peers}
spec:
  clusterIP: None
  publishNotReadyAddresses: true
  selector: {app: my-app-cluster}
  ports: [{name: distribution, port: 9100}]
---
apiVersion: v1
kind: ConfigMap
metadata: {name: my-app-peers}
data:
  dreamvm.toml: |
    [project]
    start_apps = ["my_app"]
    [node]
    seed_nodes = ["my_app@my-app-0.my-app-peers"]
    [observability]
    health_bind = "0.0.0.0:9090"
---
apiVersion: apps/v1
kind: StatefulSet
metadata: {name: my-app}
spec:
  serviceName: my-app-peers
  replicas: 2
  selector: {matchLabels: {app: my-app-cluster}}
  template:
    metadata: {labels: {app: my-app-cluster}}
    spec:
      terminationGracePeriodSeconds: 40
      containers:
        - name: my-app
          image: registry.example/my-app:1.0
          args: ["daemon", "--manifest", "/etc/my_app/dreamvm.toml", "--shutdown-time", "30000"]
          env:
            - name: POD_NAME
              valueFrom: {fieldRef: {fieldPath: metadata.name}}
            - {name: DREAMVM_NODE, value: "my_app@$(POD_NAME).my-app-peers"}
            - {name: ERL_DIST_PORT, value: "9100"}
            - {name: DREAMVM_COOKIE_MODE, value: fail_if_missing}
            - name: DREAMVM_COOKIE
              valueFrom: {secretKeyRef: {name: my-app-cookie, key: cookie}}
          readinessProbe: {httpGet: {path: /readyz, port: 9090}}
          livenessProbe: {httpGet: {path: /healthz, port: 9090}}
          lifecycle: {preStop: {exec: {command: ["sleep", "5"]}}}
          volumeMounts: [{name: config, mountPath: /etc/my_app, readOnly: true}]
      volumes: [{name: config, configMap: {name: my-app-peers}}]
```

The second pod dials `my_app@my-app-0.my-app-peers` on port 9100.
`ERL_DIST_PORT` sets the default distribution listener port and tells DREAM
to dial peers on that fixed port without EPMD. Use the same port on each
pod. It takes priority over both `--listen-port` and `[node] port_range`.
Without `ERL_DIST_PORT`, `--listen-port` sets only the local listener
and takes priority over `[node] port_range`. With only a range, the listener
tries ports from low to high. With none of these settings, the OS chooses.

If peers use the Erlang Port Mapper Daemon (EPMD) to find distribution
ports, configure a registry they can all reach. DREAM uses one numeric
`--epmd-address IP:PORT` (or `[node] epmd`) for peer lookups. The default
address is `127.0.0.1:4369`. For a custom registry, pass its reachable numeric
address to `dreamvm top --node` and `dreamvm cluster ping` with
`--epmd-address`. These clients require EPMD registration. Select how
the node uses it with `--epmd-mode`, `DREAMVM_EPMD_MODE`, or `[node] epmd_mode`.

| Mode | Registry behavior |
| --- | --- |
| `auto` (default) | Use the registry if it answers, otherwise bind the configured port on every interface in the address family (by default, `0.0.0.0:4369`). |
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
