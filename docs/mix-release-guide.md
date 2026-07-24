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
tracing logs that `DREAM_LOG` controls go to stderr.

For a new mixed Rust and Elixir application, prefer `dreamvm build`. It creates
the application executable and embeds the selected BEAM applications and
runtime in one binary. This guide is for teams that already produce a standard
Mix release tree or need that layout for another deployment tool.

See also:

- `docs/rust-interop/07-assembly.md` for building a mixed Rust/BEAM executable
- `docs/deploy-guide.md` for systemd and container examples
- `docs/vm-tuning-guide.md` for supported `vm.args` settings
- `docs/dream-toml-schema.md` for DREAM-specific configuration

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
installed elsewhere needs `--release-root` or `DREAM_RELEASE_ROOT`.

## Configuration and overrides

Normal DREAM precedence still applies. Explicit CLI options win, followed by
environment settings, `dream.toml`, release defaults, and built-in defaults.
Common overrides are:

```bash
DREAM_NODE=my_app@node.example.com \
DREAM_COOKIE="$(cat /run/secrets/erlang-cookie)" \
dreamvm daemon --release-root /opt/my_app
```

For a service, mounting the secret at the service account's exact
`$HOME/.erlang.cookie` path avoids putting it in arguments or checked-in
configuration. `DREAM_NODE`, `DREAM_COOKIE`, `--name`, and `--cookie` also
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

You can also use `--vm-args`, repeat `--sys-config`, pass `--boot`, or repeat
`--boot-var`. Explicit CLI values take precedence over discovered values.

### Custom `env.sh`

DREAM does not execute `releases/<version>/env.sh`. It is a shell program and
may contain arbitrary deployment logic, so silently sourcing it from a Rust
process would be surprising and difficult to make portable.

If the release uses a custom `env.sh`, either source it in the service wrapper
or move its settings into the process manager, `dream.toml`, and the variables
above:

```sh
. /opt/my_app/releases/<version>/env.sh
exec dreamvm daemon --release-root /opt/my_app
```

The stock Mix defaults do not require this wrapper. It is only needed for
application-specific shell logic.

## The generated `bin/my_app` script

Mix's generated script starts the bundled ERTS executable. Leaving it unchanged
will therefore start the C BEAM, not DREAM. Start `dreamvm daemon` directly, or
replace the service entry point with the application executable produced by
`dreamvm build`.

The generated `eval`, `rpc`, `remote`, and `restart` commands are shell-level
features of that script. They are not automatically redirected to DREAM.
Current equivalents include:

```bash
# Attach a remote Erlang shell.
dreamvm erl --name console@host --cookie "$DREAM_COOKIE" \
  -- -remsh my_app@host

# Make a simple RPC call.
dreamvm cluster rpc my_app@host Module function --arg arg \
  --cookie "$DREAM_COOKIE"
```

`dreamvm cluster rpc` currently accepts the command's documented simple
argument forms. Use an Erlang or IEx remote shell when the call needs arbitrary
BEAM terms.

## `vm.args` compatibility

The discovered `vm.args` file is parsed directly. There is usually no reason to
copy it into `dream.toml`.

| `vm.args` setting | DREAM behavior |
|---|---|
| `-name`, `-sname` | Sets the node name. |
| `-setcookie` | Sets the distribution cookie. |
| `-config` | Adds a `sys.config` source. |
| `-pa`, `-pz` | Adds code paths in OTP order. |
| `-boot`, `-boot_var` | Selects and configures a boot script. |
| `-mode embedded|interactive` | Selects code loading mode. |
| `+P`, `+Q`, `+S`, `+A` | Applies the corresponding supported capacity setting. |
| `+K true` | Accepted as a no-op; DREAM uses Tokio for host I/O. |
| `-heart` | Accepted with a warning; use the service manager's restart policy. |

Unknown `+` flags warn by default. Set `DREAM_STRICT_VM_FLAGS=1` to make them a
startup error. The complete inventory is in `docs/vm-tuning-guide.md`.

## Runtime configuration

Mix stores its `Config.Provider` input in `sys.config` using
`RELEASE_SYS_CONFIG` and `RELEASE_ROOT`. Release discovery supplies both, so a
normal `config/runtime.exs` runs during the standard `start.boot` flow.

When Mix marks `sys.config` with `RUNTIME_CONFIG=true`, its launcher expects
the file to be writable during boot. DREAM follows the same launcher behavior:
it copies the file to a unique path under `RELEASE_TMP`, points
`RELEASE_SYS_CONFIG` and the VM's config argument at that copy, and removes the
copy when the daemon exits. The release tree itself is not modified.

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
installation is covered by an end-to-end test, including `code_change`. A relup
that requests an ERTS replacement returns `{error, no_erts_upgrade_path}`; the
Rust executable must be replaced by the service manager.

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
are not yet provided. DREAM does not ship a live multi-node release driver, so
do not treat any internal cluster state machine as a ready-made deployment
command.

## Current limits

- Mix's generated `bin/<app>` commands still target bundled ERTS unless a
  deployment wrapper replaces them.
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
