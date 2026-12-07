# Run a Mix release on DREAM

An existing `mix release` tree can run on DREAM without translating its code
paths or rebuilding its launcher arguments by hand. Point `dreamvm daemon` at
the release root:

```bash
MIX_ENV=prod mix release
dreamvm daemon --release-root _build/prod/rel/my_app
```

DREAM prints its banner to stdout, then announces the discovered release layout
so you can confirm discovery picked up the right tree before applications start:

```text
dreamvm daemon: release layout: root=_build/prod/rel/my_app vsn=<version>
```

The `vsn` is the release version DREAM read from `start_erl.data`. Boot progress
and the `started application <name>` lines that follow also go to stdout; the
tracing logs that `DREAMVM_LOG` controls go to stderr.

For a new mixed Rust and Elixir application, prefer `dreamvm build`. It creates
the application executable (`build/<name>`) and embeds the BEAM applications
and runtime in one binary. This page covers teams that already produce a
standard Mix release tree or need that layout for another deployment tool.

See also:

- [Building a mixed application](../rust-sdk/assembly.md) for building a mixed Rust/BEAM executable
- [Deployment](deployment.md) for systemd and container examples
- [VM tuning](vm-tuning.md) for supported `vm.args` settings
- [Unified `dreamvm.toml` configuration](../configuration.md) for DREAM-specific configuration

## What release discovery supplies

Mix produces a tree like this:

```text
_build/prod/rel/my_app/
  bin/my_app
  lib/<application>-<version>/ebin/
  releases/
    COOKIE
    start_erl.data
    <release-version>/
      start.boot
      start.rel
      sys.config
      vm.args
```

`--release-root` reads `start_erl.data` and uses the active version directory.
When the standard files are present, DREAM supplies the same mechanical launch
settings as Mix's generated script:

- `start.boot` is the boot script;
- the release `lib/` directory is bound as the `RELEASE_LIB` boot variable;
- `sys.config` and `vm.args` are loaded;
- the release name comes from `start.rel`;
- `RELEASE_ROOT`, `RELEASE_NAME`, `RELEASE_VSN`, `RELEASE_SYS_CONFIG`,
  `RELEASE_VM_ARGS`, `RELEASE_TMP`, and the other standard release variables
  are visible to BEAM code;
- the cookie defaults to `releases/COOKIE`;
- the node defaults to the release name with short-name distribution, matching
  a Mix release.

The paths are canonicalized during discovery. This keeps `$RELEASE_ROOT` and
`Config.Provider` stable when the service starts from a different working
directory.

An executable placed inside the release's `bin/` directory can discover the
root by walking up to sibling `lib/` and `releases/` directories. An executable
installed elsewhere needs `--release-root` or `DREAMVM_RELEASE_ROOT`.

## Configuration and overrides

Normal DREAM precedence still applies. Explicit CLI options win, followed by
environment settings, `dreamvm.toml`, release defaults, and built-in defaults.
Common overrides are:

```bash
DREAMVM_NODE=my_app@node.example.com \
DREAMVM_COOKIE="$(cat /run/secrets/erlang-cookie)" \
dreamvm daemon --release-root /opt/my_app
```

For a service, mounting the secret at the service account's exact
`$HOME/.erlang.cookie` path avoids putting it in arguments or checked-in
configuration. `DREAMVM_NODE`, `DREAMVM_COOKIE`, `--name`, and `--cookie` also
work.

DREAM honors the release variables used by Mix's launcher when they are
exported before startup:

| Variable | Effect |
|---|---|
| `RELEASE_NODE` | Overrides the default release node name. |
| `RELEASE_COOKIE` | Overrides `releases/COOKIE`. |
| `RELEASE_DISTRIBUTION` | `sname` or `name` enables distribution; `none` disables it. |
| `RELEASE_VM_ARGS` | Selects another `vm.args` file. |
| `RELEASE_SYS_CONFIG` | Selects another `sys.config` path, with or without `.config`. |
| `RELEASE_BOOT_SCRIPT` | Selects another boot script in the active version directory. |

You can also pass `--vm-args` or `--boot`, which replace the discovered file, and
repeat `--boot-var`.

`--sys-config` adds to the release's `sys.config` instead of replacing it. The
release file is read first, then each `-config` and `-configfd` of `vm.args` and
the command line, then each `--sys-config`. The last file that sets a key wins,
and every other key of the release stays. Naming the release file again in
`-config` or `--sys-config` changes nothing: it is still read once, first.

Config providers, such as `config/runtime.exs`, run after `kernel` starts. By
default (`reboot_system_after_config: false`) Mix then sets every key of the
release file and the providers again, over the added files. OTP behaves the same
way. Change such a key in `runtime.exs`, or set `RELEASE_SYS_CONFIG` to replace
the release file itself. With `reboot_system_after_config: true`, Mix writes the
result to its copy of the release file and restarts, so the added files are read
over it and still win.

A release's generated `bin/my_app` script that runs DREAM as its `erl` passes
these files itself. DREAM then uses exactly the ones it was given.

### Custom `env.sh`

DREAM does not execute `releases/<version>/env.sh`. It is a shell program and
may contain arbitrary deployment logic, so silently sourcing it from a Rust
process would be surprising and difficult to make portable.

If the release uses a custom `env.sh`, either source it in the service wrapper
or move its settings into the process manager, `dreamvm.toml`, and the variables
above:

```sh
. /opt/my_app/releases/<version>/env.sh
exec dreamvm daemon --release-root /opt/my_app
```

The stock Mix defaults do not require this wrapper. It is only needed for
application-specific shell logic.

## The generated `bin/my_app` script

Mix's default release includes ERTS, so its generated script selects the C BEAM
copied into `erts-<version>/bin/`. That selection is an absolute path baked
into the generated scripts, so putting DREAM first on `PATH` does not reach it.
There are three ways to run such a release, in increasing order of how much
they change the artifact.

Use the native `dreamvm daemon --release-root` command above to leave the
release untouched.

Overlay the bundled runtime to make the release's own scripts select DREAM:

```bash
dreamvm link --release-root /opt/my_app
/opt/my_app/bin/my_app start
```

This replaces the DREAM-implemented programs in `/opt/my_app/erts-<vsn>/bin`
with entries that start DREAM, keeping each displaced ERTS program next to its
replacement as `<name>.erts-displaced`. Every generated script stays
byte-identical, so a later `mix release` does not have to be re-patched, and
`--list` shows what would change without touching anything. Restore the C
runtime with:

```bash
dreamvm link --release-root /opt/my_app --revert
```

The overlay replaces each command DREAM can run that the bundled ERTS ships:
`erl`, `erlc`, `escript`, `ct_run`, `dialyzer`, `typer`, and `heart`, plus
`run_erl` and `to_erl` on Unix and `erl_call` in builds with the
`distribution` feature. The rest of the bundled ERTS, including `beam.smp` and
`erlexec`, is left in place and unused once `erl` starts DREAM. Because the overlay edits
the deployed tree rather than the build, re-run it after each redeployment.

Or leave ERTS out of the artifact, so the unmodified generated script resolves
its runtime from the target `PATH`:

```elixir
releases: [
  my_app: [include_erts: false]
]
```

Mix disables its release hot-code-upgrade tasks when `include_erts: false`.
Use this shape only when replacing the whole node is the deployment strategy;
choose the native `dreamvm daemon --release-root` route for an ordinary bundled
release that must retain Mix's ERTS-backed upgrade workflow.

Install DREAM's compatibility names and put that directory first on the target
`PATH`:

```bash
dreamvm link /opt/dream/bin
PATH=/opt/dream/bin:$PATH /opt/my_app/bin/my_app start
```

The script's `start`, `start_iex`, `eval`, `rpc`, `remote`, `restart`, `stop`,
and `pid` routes then invoke DREAM's `erl` entry. Its `daemon` and `daemon_iex`
routes use DREAM's standalone `run_erl`; attach with the installed `to_erl`:

```bash
PATH=/opt/dream/bin:$PATH /opt/my_app/bin/my_app daemon
/opt/dream/bin/to_erl /opt/my_app/tmp/pipe/
```

`run_erl` is also usable directly, in either of its forms. Dropping `-daemon`
keeps it in the foreground, which is what a process supervisor that wants to
own the child expects; naming the pipe explicitly, instead of passing a
directory, gives the attach path a stable name:

```bash
/opt/dream/bin/run_erl /opt/my_app/tmp/pipe/my_app /opt/my_app/tmp/log \
  "/opt/my_app/bin/my_app start"
/opt/dream/bin/to_erl /opt/my_app/tmp/pipe/my_app
```

A foreground `run_erl` exits 1 with `Erlang closed the connection.` when the
supervised node is gone; that is OTP's status, not a DREAM error, so a
supervisor must not read it as a failed start. Only one `run_erl` can own an
explicit pipe name: a second one prints `Erlang already running on pipe ...`
and exits 1 rather than silently taking the next number the way the directory
form does.

Mix requires the target runtime to have the exact ERTS version used to assemble
an `include_erts: false` release. Build against the OTP version pinned by this
DREAM distribution. The direct-wrapper test builds that real release shape,
runs the same unmodified script on pinned OTP and DREAM, and also covers the
detached command and rotating log.

If changing the release artifact is undesirable, the native DREAM operator
equivalents remain available:

```bash
# Attach a remote Erlang shell.
dreamvm erl --name console@host --cookie "$DREAMVM_COOKIE" \
  -- -remsh my_app@host

# Make a simple RPC call.
dreamvm cluster rpc my_app@host Module function --arg arg \
  --cookie "$DREAMVM_COOKIE"
```

`dreamvm cluster rpc` currently accepts the command's documented simple
argument forms. The generated Mix `rpc` route executes Elixir's own
`--rpc-eval` implementation and is not constrained to that simple parser.

## `vm.args` compatibility

The discovered `vm.args` file is parsed directly. There is usually no reason to
copy it into `dreamvm.toml`.

| `vm.args` setting | DREAM behavior |
|---|---|
| `-name`, `-sname` | Sets the node name. |
| `-setcookie` | Sets the distribution cookie. |
| `-config` | Adds a `sys.config` source. |
| `-pa`, `-pz` | Adds code paths in OTP order. |
| `-boot`, `-boot_var` | Selects and configures a boot script. |
| `-mode embedded\|interactive` | Selects code loading mode. |
| `+P`, `+Q`, `+S`, `+A` | Applies the corresponding supported capacity setting. |
| `+K true` | Accepted as a no-op; DREAM uses Tokio for host I/O. |
| `-heart` | Supported on Unix (runs DREAM's `{packet, 2}` watchdog and `HEART_COMMAND`); withheld with a warning on non-Unix platforms. |

The `-heart` watchdog follows OTP's `heart`. A command is an OS byte string
shorter than 2048 bytes; `heart:get_cmd/0` gets no reply for a longer
`HEART_COMMAND`. After it runs the restart command, the watchdog logs the
command and its raw `system()` wait status on standard error, so a command that
exits with status 3 is reported as `768`.

Unknown `+` flags warn by default. Set `DREAMVM_STRICT_VM_FLAGS=1` to make them
a startup error. The complete inventory is in [VM tuning](vm-tuning.md).

## Runtime configuration

Mix stores its `Config.Provider` input in `sys.config` using
`RELEASE_SYS_CONFIG` and `RELEASE_ROOT`. Release discovery supplies both, so a
normal `config/runtime.exs` runs during the standard `start.boot` flow.

When Mix marks `sys.config` with `RUNTIME_CONFIG=true`, its launcher expects
the file to be writable during boot. DREAM follows the same launcher behavior:
it copies the file to a new directory under `RELEASE_TMP` that only the service
account can read, points `RELEASE_SYS_CONFIG` and the VM's first config argument
at that copy, and removes the copy when the daemon exits. The release tree itself
is not modified. `--sys-config` files are not copied, and `dreamvm daemon --check`
copies nothing.

Files that `sys.config` includes by a relative path still load from the copy.
DREAM links each one beside the copy at the same relative place, and writes a
path that contains `..` into the copy as an absolute path. A file that is not
beside the original is looked up in the working directory, as in OTP.

`RELEASE_TMP` defaults to `<release-root>/tmp`. If the release is mounted read
only, select a writable runtime directory:

```bash
RELEASE_TMP=/run/my_app \
dreamvm daemon --release-root /opt/my_app
```

DREAM reports a startup error with the failing path when it cannot create the
copy. It does not fall back to modifying the release tree.

If deployment tooling generates a runtime copy of `sys.config`, export its base
path through `RELEASE_SYS_CONFIG` before starting DREAM. As with Mix, omit the
`.config` suffix:

```bash
RELEASE_SYS_CONFIG=/run/my_app/runtime \
dreamvm daemon --release-root /opt/my_app
```

## Upgrades and rolling replacement

DREAM runs OTP's real `release_handler` modules. Same-ERTS, single-node relup
installation is covered by an end-to-end test, including `code_change`.

- **`RELEASES` status lifecycle:** Releases transition through `unpacked` ->
  in-memory `current` -> `permanent` (on `release_handler:make_permanent/1`,
  which demotes the previous permanent entry to `old`). An uncommitted `current`
  release serializes back to `unpacked` on disk so a restart recovers the
  committed permanent release cleanly.
- **`restart_emulator` vs. `restart_new_emulator`:** A relup instruction
  requesting `restart_emulator` performs a clean orderly halt so an external
  supervisor (such as systemd, Kubernetes, or the Unix `-heart` watchdog)
  restarts the binary. A relup requesting `restart_new_emulator` or targeting a
  different `erts_vsn` fails loudly with `{error, no_erts_upgrade_path}`; the
  Rust executable must be replaced by the service manager.
- **OTP `sync_nodes` coordination barrier:** OTP relups use
  `point_of_no_return` and `sync_nodes` as a coordination barrier rather than
  strict two-phase commit: if a peer crashes after the barrier, the cluster is
  left partially upgraded. Coordinating rolling or atomic multi-node upgrades
  belongs to an external orchestrator rather than an in-VM 2PC reload protocol.

That does not yet amount to a proven rolling cluster deployment. The current
suite does not provide application admission control, a ready-to-draining
transition, transparent process migration, or a live multi-node release driver.
`/readyz` reports completion of startup; removing a node from a load balancer
does not make that endpoint turn red.

On SIGTERM, DREAM performs bounded OTP application shutdown. Existing
distribution peers remain available while applications drain, then the node
tears down distribution and exits. Application-specific draining and movement
of long-running work still belong to the deployment controller and application.

The tested boundary is single-node: same-ERTS relup installation including
`code_change` is verified, and `/readyz` reports startup completion. Rolling a
multi-node deployment, draining work across nodes, and migrating live processes
are not yet provided. DREAM does not ship a live multi-node release driver CLI
command.

## Current limits

- A generated script for the default `include_erts: true` release targets its
  bundled C ERTS. Direct DREAM selection requires `include_erts: false` and
  DREAM's compatibility directory first on the target `PATH`, or the native
  `dreamvm daemon --release-root` route.
- A custom `env.sh` must be sourced by the service wrapper.
- Mix releases using `reboot_system_after_config: true` still require
  `init:restart/0`, which DREAM does not implement yet.
- In-place ERTS replacement is unsupported.
- A complete multi-node rolling deployment and transparent work migration are
  not yet claimed.
- Windows release launchers are not currently supported.

Same-ERTS relup installation is covered by an end-to-end acceptance test that
builds a Mix release, boots the same tree on OTP and DREAM, applies
`config/runtime.exs`, calls application code, and compares the observations.
