# Run a Mix release on DREAM

A Mix release is the directory Elixir builds with your compiled applications,
a boot script, and runtime settings. If you already ship that directory,
`dreamvm daemon` can start it directly.

- [Discover the active release](#what-release-discovery-supplies)
- [Override settings](#configuration-and-overrides) or [use a custom env.sh](#custom-envsh)
- [Run the generated launcher](#the-generated-binmy_app-script)
- [Check vm.args support](#vmargs-compatibility) and [runtime configuration](#runtime-configuration)
- [Plan an upgrade](#upgrades-and-rolling-replacement) and [check platform limits](#current-limits)

From the Mix project directory, build the release, then give DREAM its root.

```bash
MIX_ENV=prod mix release
dreamvm daemon --release-root _build/prod/rel/my_app
```

Look for `release layout:` in the daemon's startup output. The `root` field
shows the absolute path and `vsn` shows the version from `start_erl.data`.
Together they tell you which tree the service is about to boot.

For a service unit or container probe, follow
[Production daemons and releases](../../guides/build-and-ops/03-production-daemons-and-releases.md).
To ship a mixed Rust and BEAM application as one executable, follow
[Build a single binary](../../guides/build-and-ops/01-single-binary-and-snapshots.md).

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
      <release-name>.rel
      sys.config
      vm.args
```

`--release-root` reads `start_erl.data` and uses the active version directory.
When the standard files are present, DREAM supplies the same mechanical launch
settings as Mix's generated script:

- `start.boot` is the boot script;
- the release `lib/` directory is bound as the `RELEASE_LIB` boot variable;
- `sys.config` and `vm.args` are loaded;
- the release name comes from the matching `.rel` file, falling back to the
  release directory name if there is no unique match;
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

For the node name and cookie, explicit `--name` or `--cookie` options win
over OTP flags such as `-name` and `-setcookie` in the release's `vm.args`.
Those flags in turn override `DREAMVM_NODE` and `DREAMVM_COOKIE`, which
override `dreamvm.toml`. If `vm.args` leaves the name and cookie unset,
you can supply both from the service environment.

```bash
DREAMVM_NODE=my_app@node.example.com \
DREAMVM_COOKIE="$(cat /run/secrets/erlang-cookie)" \
dreamvm daemon --release-root /opt/my_app
```

To mount the secret as a file, set `[node] cookie_file` to its path and
give the service account sole access. A release's `releases/COOKIE` takes
precedence over the service account's default `$HOME/.erlang.cookie`. Check
the [cookie lookup order](../configuration.md#cookie-precedence) if a node
boots but peers reject its credentials.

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
the release file itself. Keep `reboot_system_after_config: false` on DREAM.
The rebooting provider path requires an in-process restart during boot.

A release's generated `bin/my_app` script that runs DREAM as its `erl` passes
these files itself. DREAM then uses exactly the ones it was given.

### Custom `env.sh`

Mix runs `releases/<version>/env.sh` in its generated launcher. Starting
DREAM directly bypasses that shell script.

If the release uses a custom `env.sh`, either source it in the service wrapper
or move its settings into the process manager, `dreamvm.toml`, and the variables
above:

```sh
release_vsn=$(cut -d ' ' -f2 /opt/my_app/releases/start_erl.data)
. "/opt/my_app/releases/$release_vsn/env.sh"
exec dreamvm daemon --release-root /opt/my_app
```

Export settings the daemon should inherit. The stock Mix defaults work
without a wrapper.

## The generated `bin/my_app` script

Mix's default release includes ERTS, the Erlang runtime system, so its
generated script selects the C BEAM
copied into `erts-<version>/bin/`. The script resolves that path inside the release, so changing the host's
`PATH` alone leaves it running the bundled runtime.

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

The overlay covers the following commands when the bundled ERTS ships them.
`erl`, `erlc`, `escript`, `ct_run`, `dialyzer`, `typer`, and `heart`, plus
`run_erl` and `to_erl` on Unix and `erl_call` in builds with the
`distribution` feature. The rest of the bundled ERTS, including `beam.smp` and
`erlexec`, stays in place. Apply the overlay to each newly deployed tree.

Or leave ERTS out of the artifact, so the unmodified generated script resolves
its runtime from the target `PATH`:

```elixir
releases: [
  my_app: [include_erts: false]
]
```

With `include_erts: false`, every target needs a compatible runtime on
its search path.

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
export PATH="/opt/dream/bin:$PATH"
/opt/dream/bin/run_erl /opt/my_app/tmp/pipe/my_app /opt/my_app/tmp/log \
  "/opt/my_app/bin/my_app start"

# In a second terminal on the same host:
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
DREAM distribution. Run `dreamvm doctor --compat` to check the OTP and ERTS
versions before assembling the release.

If changing the release artifact is undesirable, the native DREAM operator
equivalents remain available:

```bash
# Attach a remote Erlang shell.
dreamvm erl -setcookie "$DREAMVM_COOKIE" -remsh my_app@host

# Make a simple RPC call.
dreamvm cluster rpc my_app@host erlang system_info --arg schedulers_online \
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
| `-shutdown_time MS` | Sets the OTP drain timer in milliseconds. An explicit `--shutdown-time MS` wins. With neither flag, an explicit `[vm] shutdown_timeout` supplies integer seconds or a duration string such as `"500ms"`. Otherwise the drain is unbounded. |
| `+K true` | Accepted as a no-op; DREAM uses Tokio for host I/O. |
| `-heart` | Supported on Unix (runs DREAM's `{packet, 2}` watchdog and `HEART_COMMAND`); withheld with a warning on non-Unix platforms. |

The `-heart` watchdog follows OTP's `heart`. A command is an OS byte string
shorter than 2048 bytes; `heart:get_cmd/0` gets no reply for a longer
`HEART_COMMAND`. After it runs the restart command, the watchdog logs the
command and its raw `system()` wait status on standard error, so a command that
exits with status 3 is reported as `768`.

Unknown `+` flags warn by default. Set `DREAMVM_STRICT_VM_FLAGS=1` to make them
a startup error. Look up defaults and capacity limits in [VM tuning](vm-tuning.md).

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

On a single node, OTP's `release_handler` can apply a release upgrade plan
(a `relup`) that keeps the same ERTS version, including calls to an
application's `code_change` callback.

- An unpacked release becomes `current` in memory after installation.
  Call `release_handler:make_permanent/1` to commit it and mark the previous
  permanent release `old`. Until then, the new release remains `unpacked`
  on disk, so a restart returns to the permanent version.
- A `restart_emulator` instruction halts the node cleanly. Configure its
  external supervisor to restart on a clean exit if you use this instruction.
  A relup requesting `restart_new_emulator` or targeting a different
  `erts_vsn` returns `{error, no_erts_upgrade_path}`. Deploy a replacement
  executable for that change.
- A relup can use `sync_nodes` to wait for peers at the
  `point_of_no_return`. If a peer crashes after that point, nodes can be
  running different versions. Coordinate recovery in the deployment
  controller.

For rolling replacement, take one node out of traffic and let the application
finish its in-flight work before sending `SIGTERM`. Removing a node from a
load balancer leaves `/readyz` unchanged. The daemon keeps distribution
available while applications stop. Give OTP a drain deadline with
`--shutdown-time MS` and give the service manager a longer stop timeout.
Check the new node's readiness and an application request before replacing
its peer.

## Current limits

- A generated launcher with bundled ERTS uses that runtime unless you install
  the [DREAM release overlay](#the-generated-binmy_app-script).
- A direct daemon launch needs a service wrapper for custom `env.sh` logic.
- Releases that need a config-provider reboot (`reboot_system_after_config:
  true`) cannot complete that restart on DREAM.
- Replacing ERTS or transferring work between nodes needs an external
  deployment controller. Live processes stay on the node that owns them.
- Use Unix for generated release launchers. Windows release launchers are
  currently unsupported.
