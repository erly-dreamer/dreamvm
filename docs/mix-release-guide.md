# `mix release` -> DREAM runtime guide

How an Elixir team points an existing `mix release` flow at DREAM instead
of the C BEAM. This is a v0.6+-era workflow: the guide documents what works
today and is explicit about what does not.

Cross-references:
- `docs/dream-toml-schema.md` -- full schema for `dream.toml`
- `docs/dreamvm-cli-help.md` -- flag inventory for `dreamvm-cli daemon`
- `docs/vm-tuning-guide.md` -- `vm.args` flag support levels and production tuning advice

---

## What `mix release` produces

`mix release` assembles a self-contained directory tree:

    _build/prod/rel/<app>/
      bin/<app>          -- the startup script (wraps `erl` flags)
      releases/<vsn>/
        <app>.boot        -- the boot script
        sys.config        -- application environment
        vm.args           -- VM flags for `erl`
      lib/<dep>/ebin/    -- compiled .beam files

The startup script in `bin/<app>` shells out to the ERTS binary
(`$ROOTDIR/erts-<vsn>/bin/erl`) with the flags from `vm.args`. Pointing
this at DREAM requires replacing that binary with `dreamvm-cli` and
translating `vm.args` entries into DREAM's flag vocabulary.

---

## ERTS_BIN / ROOTDIR swap mechanics

`mix release` writes the ERTS path into `bin/<app>` at build time as a
relative reference to the bundled ERTS. To use DREAM you need `dreamvm-cli`
on `PATH` and the `bin/<app>` script to call it.

There is no first-class DREAM integration in `mix release` today. The
supported path is:

1. Build with the stock `mix release` (produces the `.beam` files and
   `sys.config`).
2. Use the release tree's `lib/*/ebin` directories as DREAM's code path.
3. Run `dreamvm-cli daemon` directly instead of `bin/<app>`.

**What does NOT work yet:** calling the generated `bin/<app>` script
unmodified; it hardcodes the C BEAM path and ERTS flags that DREAM
does not recognise verbatim. A `REL_VSN_DIR`-aware wrapper that calls
`dreamvm-cli daemon` instead is the right long-term shape but is not
shipped as part of DREAM today.  (deferred to v0.6)

---

## `vm.args` -> `dream.toml` / CLI flag translation

`mix release` generates `releases/<vsn>/vm.args`. Common entries and
their DREAM equivalents:

| `vm.args` entry | DREAM equivalent |
| --------------- | ---------------- |
| `-name n1@host` | `--name n1@host` or `dream.toml: node = "n1@host"` |
| `-sname n1` | `--name n1` (DREAM uses the long-name syntax internally) |
| `-setcookie C` | `--cookie C` or `dream.toml: cookie = "C"` |
| `-config sys.config` | `--sys-config releases/<vsn>/sys.config` |
| `-boot releases/<vsn>/<app>` | `--boot releases/<vsn>/<app>.boot` |
| `+S N` | `dream.toml: [scheduler] schedulers = N` |
| `-pa extra/ebin` | `--pa extra/ebin` (or `dream.toml: [code] paths = [...]`) |
| `-pz extra/ebin` | `--pz extra/ebin` |

The full translation table for the `dream.toml` schema is in
`docs/dream-toml-schema.md`.

### Flags that do NOT map today

| `vm.args` entry | Status |
| --------------- | ------ |
| `+P N` (max processes) | No equivalent; process table is unbounded. (deferred to v0.6) |
| `+K true` (kernel polling) | DREAM uses tokio's async I/O model; no `+K` knob exists. |
| `+A N` (async threads) | Tokio worker threads are the DREAM equivalent; controlled by the tokio builder, not `dream.toml`. (deferred to v0.6) |
| `+Bi` (break on interrupt) | No equivalent. |
| `-heart` | No equivalent; use systemd's `Restart=on-failure`. (deferred to v0.6) |
| `-loader embedded` | No equivalent; DREAM always does lazy on-demand loading. |
| `-proto_dist inet_tls` | TLS dist is enabled via `dream.toml [dist] tls_cert/key/ca`, not via `-proto_dist`. |
| `+hms N` (heap min size) | No per-process heap size knob. (deferred to v0.6) |

Forward-compat flags (`-name`, `-setcookie`, `-config`, `-pa`, `-pz`,
`-boot`, `-mode`) ARE accepted by `dreamvm-cli daemon -- <flags>` and fed
into the precedence chain. Unknown flags are accepted-and-ignored, so a
`vm.args` file passed verbatim via `-- $(cat vm.args)` will not choke, but
only the recognised subset feeds the config.

---

## `rel/env.sh` flag translation

`mix release` sources `rel/env.sh` to set environment variables before the
startup script runs. Common patterns and their DREAM equivalents:

| `rel/env.sh` pattern | DREAM equivalent |
| -------------------- | ---------------- |
| `export RELEASE_NODE=n1@host` | `DREAM_NODE=n1@host` or `--name` |
| `export RELEASE_COOKIE=C` | `DREAM_COOKIE=C` or `--cookie` |
| `export ERL_LIBS=/extra` | `ERL_LIBS=/extra` (same; DREAM honours this variable) |

DREAM does not read `RELEASE_*` variables. Map them to `DREAM_*` equivalents
in a wrapper or supply them as CLI flags.

---

## Practical invocation for a release tree

Given a release tree at `_build/prod/rel/my_app/`:

    dreamvm-cli daemon \
      --name my_app@127.0.0.1 \
      --cookie "$(cat ~/.erlang.cookie)" \
      --sys-config _build/prod/rel/my_app/releases/1.0.0/sys.config \
      --boot _build/prod/rel/my_app/releases/1.0.0/my_app.boot \
      --config dream.toml

Or equivalently with a `dream.toml`:

    node = "my_app@127.0.0.1"
    cookie = "my_cluster_cookie"

    [code]
    paths = [
      "_build/prod/rel/my_app/lib/my_app-1.0.0/ebin",
      "_build/prod/rel/my_app/lib/phoenix-1.x.x/ebin",
      # ... all lib/<dep>/ebin entries from the release
    ]

    [boot]
    start_apps = ["my_app"]

Then:

    dreamvm-cli daemon \
      --config dream.toml \
      --sys-config _build/prod/rel/my_app/releases/1.0.0/sys.config

---

## What does NOT work yet

The following `mix release`-related features are not yet implemented in DREAM:

- **`bin/<app> start` / `bin/<app> remote`** -- no OTP remote shell or
  attach equivalent. (deferred to v0.6)
- **`bin/<app> rpc`** -- no equivalent to `erl_call` or `release remote_rpc`.
  (deferred to v0.6)
- **Hot upgrade / `bin/<app> upgrade`** -- the `release_handler` OTP module
  and BEAM-native hot upgrade protocol. DREAM supports hot code reload via
  the `code:load_file/1` path; `release_handler`-driven upgrade with
  `appup` scripts is not implemented. (deferred to v0.6)
- **`mix release` embedded mode** -- `--boot` can drive a standard `.boot`
  script, but the `embedded` mode assumptions (no code server, all modules
  preloaded) do not match DREAM's lazy-load model. (deferred to v0.6)
- **Windows releases** -- DREAM is Linux/macOS only at v0.5.

For v0.5 use cases: build with `mix release`, take the `.beam` tree, and
drive DREAM directly with `dreamvm-cli daemon` using the translation table
above.
