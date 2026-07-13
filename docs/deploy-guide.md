# DREAM deploy guide

Operator-facing guide to running `dreamvm daemon` as a managed
long-lived service. Covers systemd, Kubernetes, signal semantics, and
the crash/restart story.

For troubleshooting a running daemon, see `docs/diagnostic-runbook.md`.
For VM flag tuning (`+P`, `+S`, `-mode`, etc.), see `docs/vm-tuning-guide.md`.

---

## Foreground / signal / exit-code contract

`dreamvm daemon` is a foreground process. There is no background-mode
flag; process management is delegated to systemd, a container runtime, or
equivalent.

### Signals

| Signal | Behaviour |
| ------ | --------- |
| `SIGTERM` | Graceful shutdown. Unregisters from EPMD, closes all peer connections, then exits 0. |
| `SIGINT` (Ctrl-C) | Same as `SIGTERM`: graceful shutdown and exit 0. |
| `SIGUSR1` | Writes a best-effort live crashdump without stopping the VM. |
| `SIGHUP` | Flushes stderr and, on Linux when stderr names a file, reopens it for log rotation. It does not reload configuration. |
| `SIGUSR2` | Reserved for the unimplemented `heart` protocol; logged and ignored. |
| A second `SIGTERM` / `SIGINT` during the disconnect drain | Hard-kills the process mid-drain. The double-tap is an accepted operator override. |

### Exit codes (daemon subcommand)

| Code | Meaning |
| ---- | ------- |
| 0 | Clean shutdown (SIGTERM / SIGINT drain completed). |
| 2 | Usage error: bad flags, malformed `--epmd-address`, etc. |
| 3 | Load error: `dream.toml` parse failure, `.boot` script error, missing module. |
| 4 | Internal DREAM fault; structured diagnostic on stderr. |

A DREAM panic (Rust-level invariant violation) exits with a non-zero code
and prints a backtrace to stderr. That is always a DREAM bug; file a report.

### Pidfile / working directory / log destination

- **Pidfile:** none. DREAM does not write a pidfile. Use `systemd` or
  `docker` to track the process ID.
- **Working directory:** the daemon inherits the shell's working directory.
  Relative paths in `dream.toml` (e.g., `[code] paths`) resolve relative
  to that directory. Set `WorkingDirectory` in the unit file.
- **Log destination:** `DREAM_LOG_FILE` overrides `[logging] file`; when
  neither is set, logs go to stderr. Text and JSON formats are supported.
  Capture the stderr fallback at the process-management layer. Diagnostic
  targets selected through `DREAM_LOG` use the same configured destination.

---

## systemd unit

A minimal but runnable unit file. Adjust paths and environment to match
your deployment.

    [Unit]
    Description=DREAM VM node n1
    After=network-online.target
    Wants=network-online.target

    [Service]
    Type=simple
    User=dream
    Group=dream
    WorkingDirectory=/opt/dream/nodes/n1
    ExecStart=/usr/local/bin/dreamvm daemon --config /etc/dream/n1.toml
    ExecReload=/bin/kill -HUP $MAINPID

    # Environment overrides (alternative to dream.toml entries)
    Environment=DREAM_LOG_LEVEL=info

    # Restart on failure (exit code != 0); not on clean exit (SIGTERM/shutdown).
    Restart=on-failure
    RestartSec=2s
    StartLimitIntervalSec=60s
    StartLimitBurst=5

    # Capture stderr to journald (default for systemd-managed services).
    # Access with: journalctl -u dream-n1 -f
    StandardOutput=journal
    StandardError=journal

    # Reasonable resource limits.
    LimitNOFILE=65536
    LimitNPROC=16384

    [Install]
    WantedBy=multi-user.target

**Key points:**

- `Type=simple`: the daemon does not double-fork; the foregrounded process
  IS the service process.
- `Restart=on-failure`: systemd restarts only when the exit code is non-zero.
  A clean SIGTERM (code 0) does not trigger a restart. `RestartSec=2s` adds
  a brief cooling-off window between restarts to prevent rapid-restart spirals
  on a persistent boot error.
- `ExecReload`: `SIGHUP` asks DREAM to flush and, when possible, reopen
  stderr for log rotation. It does not reload `dream.toml`; restart the unit
  to pick up configuration changes.
- With no configured log file, logs are captured by journald through
  `StandardError=journal`. Access them:

      journalctl -u dream-n1 -f
      journalctl -u dream-n1 --since "5 minutes ago"

**Restart-on-crash story:** if the daemon exits with a non-zero code
(internal fault, load error, OOM kill), systemd restarts it after `RestartSec`.
After `StartLimitBurst` restarts within `StartLimitIntervalSec`, systemd
stops retrying and marks the unit as failed. Investigate with
`journalctl -u dream-n1 -n 100` and `docs/diagnostic-runbook.md`.

---

## Kubernetes manifest

A minimal Deployment + Service for a single DREAM node. Adjust namespace,
image, and config-map names for your environment.

    apiVersion: v1
    kind: ConfigMap
    metadata:
      name: dream-n1-config
      namespace: dream
    data:
      dream.toml: |
        node = "n1@dream-n1.dream.svc.cluster.local"
        cookie = "my_cluster_cookie"

        [code]
        paths = ["/app/lib/my_app/ebin", "/app/lib/phoenix/ebin"]

        [logging]
        level = "info"

        [crashdump]
        enabled = true
        path = "/tmp/dream-n1.dump"

        [dist]
        port_min = 9100
        port_max = 9100
        epmd = "dream-epmd.dream.svc.cluster.local:4369"

        [boot]
        start_apps = ["my_app"]
    ---
    apiVersion: apps/v1
    kind: Deployment
    metadata:
      name: dream-n1
      namespace: dream
    spec:
      replicas: 1
      selector:
        matchLabels:
          app: dream-n1
      template:
        metadata:
          labels:
            app: dream-n1
        spec:
          containers:
            - name: dream
              image: my-registry/dream-app:latest
              command:
                - dreamvm
                - daemon
                - --config
                - /etc/dream/dream.toml
                - --healthz-addr
                - 0.0.0.0:9090
              ports:
                - name: http
                  containerPort: 4000
                - name: dist
                  containerPort: 9100
                - name: health
                  containerPort: 9090
              env:
                - name: DREAM_LOG_LEVEL
                  value: info
              volumeMounts:
                - name: config
                  mountPath: /etc/dream
              readinessProbe:
                httpGet:
                  path: /readyz
                  port: health
                initialDelaySeconds: 5
                periodSeconds: 2
              livenessProbe:
                httpGet:
                  path: /healthz
                  port: health
                initialDelaySeconds: 5
                periodSeconds: 10
              resources:
                requests:
                  memory: "256Mi"
                  cpu: "250m"
                limits:
                  memory: "1Gi"
                  cpu: "2"
          volumes:
            - name: config
              configMap:
                name: dream-n1-config
    ---
    apiVersion: v1
    kind: Service
    metadata:
      name: dream-n1
      namespace: dream
    spec:
      selector:
        app: dream-n1
      ports:
        - name: http
          port: 4000
          targetPort: 4000
        - name: dist
          port: 9100
          targetPort: 9100

**Key points:**

- `replicas: 1`: a DREAM node is a stateful single process; do not scale
  this deployment horizontally. Run multiple single-replica deployments with
  distinct node names to form a cluster.
- `--healthz-addr` exposes `/healthz` as liveness and `/readyz` as readiness.
  The readiness endpoint returns 200 only after configured applications have
  started. `dreamvm daemon --check` validates startup configuration without
  binding sockets; it is a deployment gate, not a recurring liveness probe.
- Crashdumps land in `/tmp` (ephemeral per container). Mount a persistent
  volume at that path if you need post-mortem access after a pod restart.
- EPMD: the manifest assumes a separate EPMD service (`dream-epmd`). Deploy
  EPMD as its own DaemonSet or sidecar; DREAM registers with the address in
  `[dist] epmd`.

---

## First-look flow when something is wrong

Start with `docs/diagnostic-runbook.md`. The runbook maps visible symptoms
(won't start, won't join cluster, messages lost, process stuck, memory
growing) to the first trace knob to reach for.

For systemd deployments:

    # Last 100 lines of daemon output
    journalctl -u dream-n1 -n 100

    # Config validation without starting the daemon
    dreamvm daemon --config /etc/dream/n1.toml --check

For Kubernetes:

    kubectl logs -n dream deployment/dream-n1 --tail=100
    kubectl exec -n dream deployment/dream-n1 -- \
      dreamvm daemon --config /etc/dream/dream.toml --check
