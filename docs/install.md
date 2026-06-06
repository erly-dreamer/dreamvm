# Installing DREAM

DREAM is a Rust BEAM-compatible VM. This guide covers the three
installation paths and how to verify a working install.

**Current version:** v0.6 (production-grade BEAM replacement milestone).
**Stability:** pre-1.0; no API backcompat shims. See ADR 0007 for the
1.0 trigger (v0.6 ships + external consumer in production + ~3 month
soak).

---

## Prerequisites

All install paths require a working Rust toolchain (stable, 1.75+) for
the `cargo install` path, or your OS package manager if building from
source. The Erlang / OTP toolchain is NOT required to run DREAM -- DREAM
loads `.beam` files directly.

For the compat-binary tree install (`erl`, `erlc`, `iex` symlinks),
OTP's standard tools can co-exist with DREAM; they occupy different
paths.

---

## Method 1: `cargo install` (developer path)

The quickest way to get `dreamvm-cli` on your `$PATH`:

    cargo install dreamvm-cli

This installs the `dreamvm-cli` binary. To run a single function:

    dreamvm-cli run factorial.beam factorial:fact/1 20

To run a long-lived distributed node:

    dreamvm-cli daemon --name n1@127.0.0.1 --cookie mycluster

See `docs/dreamvm-cli-help.md` for the full flag inventory.

**Notes:**

- The installed binary is `dreamvm-cli`, not `erl`. Use
  `dreamvm-cli daemon` in place of `erl -noshell -s`.
- Building from source: `cargo build --release -p dreamvm-cli` in the
  workspace root. The binary lands at `target/release/dreamvm-cli`.

---

## Method 2: `mise install dream@0.6` (recommended -- pending plugin)

Once the `mise-dream` version-manager plugin lands, the recommended
install is:

    mise install dream@0.6
    mise use dream@0.6

This installs the compat-binary tree (`erl`, `erlc`, `iex`, `mix`,
`elixir`, `gleam`, and `dream` itself) and wires them on your `$PATH`
so tools that invoke `erl` by name -- `rebar3`, `mix`, `kerl` scripts
-- resolve to DREAM automatically.

**Status:** The `mise-dream/` plugin is in the compat-binary tree work
cluster (`docs/process/backlog.md`: Compat-binary tree). The `asdf-dream`
plugin (asdf-protocol-compatible, same install shape) is in the same
cluster. Until the plugin lands, use Method 1 or Method 3.

---

## Method 3: compat-binary tree install (FHS layout)

For teams that need standard BEAM tool paths (`/usr/local/bin/erl`,
etc.), the compat-binary tree ships as a crate (`dreamvm-compat-bins`)
that installs thin wrappers alongside `dreamvm-cli`.

**Status:** The `dreamvm-compat-bins` crate is a v0.6 work item (backlog
entry "Compat-binary tree / FHS layout decision"). When it ships, the
install will be:

    cargo install dreamvm-compat-bins

The wrappers (`erl`, `erlc`, `iex`, `mix`, `elixir`, `gleam`) delegate
to `dreamvm-cli` with the flags that DREAM's compat layer understands.
Where a flag is not yet wired, DREAM accepts-and-ignores it with a
notice at startup.

For the current state of each wrapper's flag coverage, see the
"Compat-binary tree" section in `docs/process/backlog.md`.

Until `dreamvm-compat-bins` lands, you can create manual symlinks:

    # Minimal erl compat shim
    cat > /usr/local/bin/erl << 'EOF'
    #!/bin/sh
    exec dreamvm-cli daemon -- "$@"
    EOF
    chmod +x /usr/local/bin/erl

This covers `-name`, `-setcookie`, `-config`, `-pa`, `-pz`, and other
OTP flags that `dreamvm-cli daemon` accepts via the forward-compat `--`
passthrough.

---

## Verification

### Basic version check

    dreamvm-cli --version

### Configuration validation

    dreamvm-cli daemon --config dream.toml --check

This resolves config, initialises logging, prints the banner, and exits
0 without binding any socket. Use it to confirm the config file parses
and the code paths resolve before starting the daemon.

### Connectivity check

    dreamvm-cli cluster ping n1@127.0.0.1 --cookie mycluster

Dials the named peer and prints `pong` (reachable) or `pang`
(unreachable). The underlying handshake exercises the full distribution
connection path.

---

## Common gotchas

### Cookie permission errors

The distribution cookie must match across every node in the cluster,
including EPMD registration. DREAM resolves the cookie in precedence
order:

    --cookie flag  >  DREAM_COOKIE env  >  ERL_COOKIE env  >  dream.toml cookie

Common failure mode: the daemon starts with an empty cookie (no flag,
no env, no `dream.toml` entry) and a peer rejects it with a dist
handshake failure. Run with `--check` first to see the resolved config
in the startup banner.

If no cookie is supplied via flag, env, or `dream.toml`, DREAM reads
`~/.erlang.cookie` (the same file OTP reads by default). If the file is
absent, the default behaviour is to mint it automatically (`auto_mint`
mode). Set `[security] cookie_mode = "fail_if_missing"` in `dream.toml`
to make a missing file a hard boot error instead.

If you run `dreamvm-cli cluster ping` and see a connection refused
rather than pang, EPMD is likely not running or is on a non-default
address. Start EPMD separately (`epmd -daemon`) or set `--epmd-address`
to point at a running instance.

### Missing OTP modules from auto-load

DREAM auto-loads OTP `.beam` files from the code path when a module is
not intercepted natively. If the OTP code path is not set, modules that
DREAM does not implement natively will raise `{error, nofile}` on load.

Set the code path in `dream.toml`:

    [code]
    paths = ["/usr/lib/erlang/lib/stdlib-5.2/ebin",
             "/usr/lib/erlang/lib/kernel-10.0/ebin"]

Or use `ERL_LIBS` (OTP-compatible env var):

    ERL_LIBS=/usr/lib/erlang/lib dreamvm-cli daemon --config dream.toml

The OTP code path location depends on your OTP install. `erl -eval
'io:format("~s~n", [code:lib_dir()])' -s init stop` prints it if OTP
is installed alongside DREAM.

Note: most DREAM-native OTP modules (`erlang`, `lists`, `maps`,
`binary`, `ets`, `persistent_term`, `gen_tcp`, `ssl`, `crypto`,
`pg`, `application`, and the full Phoenix stack) do not require the
OTP code path -- they are intercepted at the VM dispatch layer or auto-
loaded from committed DREAM fixtures. The code path matters for modules
DREAM does not yet intercept. See `docs/beam-compat-matrix.md` for
coverage status.

### Headless-only: no interactive I/O

DREAM v0.6 supports headless daemon mode only. The `prim_tty` /
`user_drv` / IEx REPL path is not implemented. Attempts to start an
interactive shell will suppress the TTY cascade and fall back to
`nouser` mode. This is documented in the compat matrix under
`io: unimplemented (interactive path)`.

For remote inspection, use `dreamvm-cli cluster ping` and
`dreamvm-cli cluster nodes` to probe reachability. Full remote shell
(`erl -remsh`) requires the `user_drv` + `group` process stack, which
is in the v0.6 work cluster (backlog: "remsh / user_drv + group stack").

---

## Next steps

- `docs/dream-toml-schema.md` -- full config file reference.
- `docs/dreamvm-cli-help.md` -- full CLI flag reference.
- `docs/deploy-guide.md` -- systemd and Kubernetes operator guide.
- `docs/diagnostic-runbook.md` -- first-look troubleshooting.
- `docs/known-limitations.md` -- what is not yet supported; read
  before evaluating DREAM for a production use case.
