# Production daemons and releases

Run a packaged Erlang or Elixir application as a foreground service that
systemd or Kubernetes can supervise. You'll give it a readiness probe to
control when it receives traffic and a shutdown deadline so it can finish
work when the service manager stops it.

For the [single-file Parcel application](01-single-binary-and-snapshots.md),
try these commands in turn from the directory where you copied it.

```sh
./parcel run
./parcel daemon --healthz-addr 127.0.0.1:9090 --shutdown-time 10000
```

`run` delivers the message and exits when the configured function returns.
`daemon` starts the named OTP application and stays in the foreground, so
your service manager can track the process it actually started. In a directory
without a manifest, this command starts `parcel` from the `[project] start_apps`
list embedded at build time. Loading a manifest or runtime overlay, or passing
`--start APP`, disables that fallback. With runtime configuration, the daemon
starts its configured applications plus any repeatable `--start` entries.
The delivery function is the entry point for `run` only.

**Already have a release directory?** For Elixir, follow the
[Mix release and Phoenix steps](#serve-phoenix-assets-and-start-the-endpoint).
For Erlang, if your `rebar.config` defines a release named `my_app`, build
it from the project root and start it with the distribution CLI.

```sh
rebar3 as prod release
release_dir="$PWD/_build/prod/rel/my_app"
ERL_LIBS="$release_dir/lib" dreamvm daemon --release-root "$release_dir" \
  --healthz-addr 127.0.0.1:9090
```

`--release-root` finds the release's boot script, `vm.args`, and `sys.config`.
The boot script from rebar3 refers to applications under `$ROOT/lib`. Setting
`ERL_LIBS` puts the libraries you shipped on DREAM's code path so it can start
your application. You can use the same readiness probe with either release.

## See when the node is ready

Leave the daemon running and open a second terminal on the same host.

```sh
curl -s -o /dev/null -w '%{http_code}\n' http://127.0.0.1:9090/healthz
curl -s -o /dev/null -w '%{http_code}\n' http://127.0.0.1:9090/readyz
```

Once your application has started, both requests should print `200`. They answer
different questions during boot. As soon as the probe listener is serving,
`/healthz` can answer `200`, while `/readyz` answers `503` until OTP has
finished booting and the requested applications have started. During teardown
`/readyz` goes back to `503` while `/healthz` stays `200` until the listener
closes. If the probe port is already occupied, DREAM can continue running
after logging the bind error, so check the listener as well as the process.

Press Ctrl-C in the first terminal when you're done. For a web service, also
make a request on the application's own port. A ready VM and a working
Phoenix route tell you different things about the deployment.

## Give the same binary different settings

Suppose Parcel is installed as `/opt/parcel/bin/parcel`. Save a runtime
manifest as `/etc/parcel/dreamvm.toml` for the service account to read.
Here the node starts Parcel, uses two scheduler threads, and caps memory
accounted by the VM at 512 MiB. Size that cap for your workload and leave
room for the rest of the process under a container memory limit.

```toml
[project]
start_apps = ["parcel"]

[vm]
schedulers = 2

[limits]
max_memory = "512MiB"

[observability]
health_bind = "127.0.0.1:9090"
```

Inspect the settings with `dreamvm config effective` on a workstation or run
the same command on the deployed binary. Try an environment override for one
invocation, then validate the configuration you'll actually start.

```sh
DREAMVM_LOG_LEVEL=info /opt/parcel/bin/parcel config effective --profile prod \
  --manifest /etc/parcel/dreamvm.toml
/opt/parcel/bin/parcel daemon --manifest /etc/parcel/dreamvm.toml --check
```

Find `logging.level` in the first command's output. Its source names
`DREAMVM_LOG_LEVEL`, so you can tell how the value got there. The second
command parses the settings without booting applications or binding sockets.
Follow it with a real start and a request to check that the application works.

`--manifest FILE` selects the base manifest. Without it, the daemon looks for
`dreamvm.toml` in its working directory. To layer a site-specific runtime file
over the base, use `--config FILE` or `DREAMVM_CONFIG`. Recognized environment
variables override that file, and explicit options such as `--log-level` and
`--healthz-addr` take priority. For settings such as the node name, OTP
flags in `vm.args` take priority over environment and TOML settings, and
an explicit DREAM option such as `--name` wins over both. The daemon
defaults to the `prod` profile.
Keep application settings such as database credentials in the application's
runtime configuration. For all supported keys and their sources, use the
[configuration reference](../../reference/configuration.md).

## Give a distributed node a name

An independent Parcel instance can run unnamed. When peers need to call it,
give the node a name and a shared distribution cookie. EPMD, the Erlang Port
Mapper Daemon, lets another node look up the distribution port for a name.
For a local test, give the service account a private cookie file at
`$HOME/.erlang.cookie` (mode `0600`) and run the following from the directory
holding the binary.

```sh
./parcel daemon --start parcel --name parcel@127.0.0.1 --listen-port 9100 \
  --epmd-mode private --epmd-address 127.0.0.1:4370
```

Here `9100` is the distribution listener and `4370` is the registry.
The default registry address is `127.0.0.1:4369`. For this local test,
pass `--epmd-address 127.0.0.1:4370` to `dreamvm cluster ping` or
`dreamvm top --node` as well. Leave `ERL_DIST_PORT` unset for this example
so the node registers with EPMD. Setting it selects a fixed port for both
listening and dialing. Use `--sname` for a short node name with an undotted host, or
`--name` for long names as above.
The [daemon and cluster command reference](../../reference/cli/daemon-and-cluster.md)
covers cookie sources, Erlang launch arguments, and how to ping a named node.

| `--epmd-mode` | What happens when the node needs EPMD |
| --- | --- |
| `auto` (default) | Reuse a registry that answers at the configured address, or bind that port on all interfaces in the address family. |
| `embedded` | Start a registry on all interfaces in the address family at the selected port. |
| `external` | Use a separately managed registry at the configured address. |
| `private` | Start a registry bound to the exact address supplied. A loopback address keeps it local. |
| `none` | Disable EPMD registration. Peers that rely on EPMD lookup won't find this node there. |

## Serve Phoenix assets and start the endpoint

For a Phoenix project called `my_app`, prepare the files the browser will
request before assembling the server. From the Mix project directory, with
its production dependencies and asset tools installed, run the project's
asset deployment alias and check the digest manifest.

```sh
MIX_ENV=prod mix assets.deploy
test -s priv/static/cache_manifest.json
dreamvm build --profile prod
```

The standard Phoenix alias builds and fingerprints the assets under
`priv/static/`. DREAM's Mix producer runs `mix compile` and packages the
resulting application and its `priv/` files. This order lets a browser fetch
the fingerprinted file that the page names, even on a host with no asset
toolchain.

The single executable from `dreamvm build` does not run Mix's
`config/runtime.exs`. If that file normally reads `SECRET_KEY_BASE`,
`DATABASE_URL`, or `PORT`, supply the corresponding application settings in
`sys.config` at deployment time, or use the Mix release below to read the
variables. In an Erlang `sys.config`, put `{server, true}` in the options for
the Phoenix endpoint. This example shows where the setting goes for
`MyAppWeb.Endpoint`.

```erlang
[{my_app, [{'Elixir.MyAppWeb.Endpoint', [{server, true}]}]}].
```

In Elixir the same setting is `config :my_app, MyAppWeb.Endpoint, server: true`.
Add the server option to your existing endpoint configuration so the HTTP
bind address, port, and secret key base stay in effect. Supply any database
settings your application needs, then pass the completed `sys.config` to the
copied binary.

```sh
./build/my_app daemon --start my_app \
  --sys-config /etc/my_app/sys.config --healthz-addr 127.0.0.1:9090
```

If you already deploy a Mix release and want its generated Phoenix startup
configuration, keep that directory layout. After the same asset step, build
the release and point the distribution CLI at its root. Set the credentials
your `runtime.exs` expects, such as `SECRET_KEY_BASE` and `DATABASE_URL`,
in the service environment.

```sh
MIX_ENV=prod mix release
PHX_SERVER=true dreamvm daemon --release-root _build/prod/rel/my_app \
  --healthz-addr 127.0.0.1:9090
```

The Mix release supplies its boot script, `vm.args`, and `sys.config`.
Its configuration provider runs `config/runtime.exs`, where the generated
Phoenix code reads `PHX_SERVER` and enables the endpoint. A copied binary
only responds to `PHX_SERVER=true` if its startup code reads that variable.
Once `/readyz` succeeds, fetch a real application route and
one fingerprinted asset it references on the HTTP port you've configured.
That checks routing and packaging together. The
[Mix release reference](../../reference/operations/mix-releases.md) explains
release discovery and overrides, and the
[Phoenix release guide](https://hexdocs.pm/phoenix/releases.html) covers
asset preparation and migrations.

## Let the service manager own shutdown

For the installed Parcel binary and manifest above, create a `parcel` service
account with a writable home and use this systemd unit.

```systemd
[Unit]
Description=Parcel delivery service

[Service]
Type=notify
NotifyAccess=main
User=parcel
StateDirectory=parcel
WorkingDirectory=/var/lib/parcel
ExecStartPre=/opt/parcel/bin/parcel daemon --manifest /etc/parcel/dreamvm.toml --check
ExecStart=/opt/parcel/bin/parcel daemon --manifest /etc/parcel/dreamvm.toml --shutdown-time 10000
Restart=on-failure
TimeoutStopSec=15s

[Install]
WantedBy=multi-user.target
```

The service account can write crashdumps in its state directory even if
`/opt/parcel` is read-only. DREAM sends `READY=1` to systemd when it marks
the node ready, so dependent units can wait for application startup.
With the default signal handling,
`SIGTERM` after boot asks OTP to stop its applications and lets their
supervision trees shut down. During teardown DREAM clears readiness and sends
`STOPPING=1`. A `SIGTERM` during boot cancels startup.

Here `--shutdown-time 10000` gives OTP ten seconds to drain before it forces
the remaining processes to stop. An explicit `--shutdown-time 0` allows an
unbounded drain. Without the option, the daemon honors OTP's `-shutdown_time`
in milliseconds from the launch arguments. If that too is absent, it uses an
explicit `[vm] shutdown_timeout` in TOML (integer seconds or a string such as
`"10s"` or `"500ms"`). With all three unset, the drain is unbounded. In a
release's `vm.args`, OTP's own `-shutdown_time 0` starts an immediate timer.
The unit's 15-second stop deadline leaves time for the VM to finish and exit.
For a web service, take the instance out of traffic and let its HTTP server finish
in-flight requests within that budget. Try a stop under load with a request
whose completion you can observe.

In a container, copy a binary built for the image's CPU and C library and
start the daemon directly so it receives `SIGTERM`. This Kubernetes pod spec
fragment assumes a `parcel` image containing `/opt/parcel/bin/parcel`.
The image includes `sleep` for the shutdown hook.

```yaml
spec:
  terminationGracePeriodSeconds: 20
  containers:
    - name: parcel
      image: parcel:0.1
      command: ["/opt/parcel/bin/parcel"]
      args: ["daemon", "--start", "parcel", "--healthz-addr", "0.0.0.0:9090", "--shutdown-time", "10000"]
      lifecycle:
        preStop:
          exec: {command: ["sleep", "5"]}
      readinessProbe:
        httpGet: {path: /readyz, port: 9090}
      livenessProbe:
        httpGet: {path: /healthz, port: 9090}
```

The five-second hook gives routing changes time to propagate before
`SIGTERM`. It counts toward the pod's 20 seconds, leaving ten seconds for
the OTP drain and five for exit. The kubelet reaches the probe on the pod's
IP, which is why this listener binds beyond loopback. Keep the probe port
off the public Service. The [deployment reference](../../reference/operations/deployment.md#kubernetes)
includes a Dockerfile and a StatefulSet with peer discovery. If your builder
runs on a different platform, install the target's linker and native
dependencies and [test the cross-build](02-codegen-shaking-and-cross-builds.md#build-for-the-host-that-will-run-it)
inside the intended image.

Once traffic reaches the node, you can follow a request further than a health
check. Use [metrics, logging, and top](../observability-and-debugging/01-metrics-logging-and-top.md)
to find the worker whose mailbox grows when deliveries slow down.
