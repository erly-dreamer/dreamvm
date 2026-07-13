# `mix release` -> DREAM runtime guide

How an Elixir team can run an existing `mix release` tree on DREAM instead
of the C BEAM. This guide describes the current direct-launch workflow and
calls out the parts of the generated release script that DREAM does not use.

Cross-references:
- `docs/dream-toml-schema.md` -- full schema for `dream.toml`
- `docs/dreamvm-cli-help.md` -- flag inventory for `dreamvm daemon`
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
the generated script at DREAM is not a binary swap: run the `dreamvm`
executable directly and point it at the release's configuration and boot files.

---

## ERTS_BIN / ROOTDIR swap mechanics

`mix release` writes the ERTS path into `bin/<app>` at build time as a
relative reference to the bundled ERTS. DREAM does not currently rewrite that
script. Put `dreamvm` on `PATH` and launch the release with a small service
wrapper or process-manager command instead.

There is no first-class DREAM integration in `mix release` today. The
supported path is:

1. Build with the stock `mix release` (produces the `.beam` files and
   `sys.config`).
2. Keep the release tree intact so its `lib/` code and `releases/` configuration
   remain together.
3. Run `dreamvm daemon` directly instead of `bin/<app>`.

Calling the generated `bin/<app>` script unmodified does not work because it
hardcodes the C BEAM path. DREAM accepts the common release flags, but the
script still launches the wrong executable.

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
| `-pa extra/ebin` | trailing `-- -pa extra/ebin` or `dream.toml: [code] paths = [...]` |
| `-pz extra/ebin` | trailing `-- -pz extra/ebin` |

The full translation table for the `dream.toml` schema is in
`docs/dream-toml-schema.md`.

### Common flags without a direct `dream.toml` equivalent

| `vm.args` entry | Status |
| --------------- | ------ |
| `+P N` (max processes) | Honoured; `[scheduler] max_processes = N` is the `dream.toml` equivalent. |
| `+K true` (kernel polling) | Accepted as a no-op because DREAM uses Tokio for I/O. |
| `+A N` (async threads) | Honoured as the Tokio runtime worker count; no `dream.toml` equivalent yet. |
| `+Bi` (break on interrupt) | Parsed and reported, but daemon signal handling does not yet change with this flag. |
| `-heart` | Accepted with a warning; use the process manager's restart policy because the heart protocol is not implemented. |
| `-loader embedded` | No direct loader selection; use the supported `-mode embedded` release mode. |
| `-proto_dist inet_tls` | TLS dist is enabled via `dream.toml [dist] tls_cert/key/ca`, not via `-proto_dist`. |
| `+hms N` (heap min size) | Not implemented; DREAM warns for this unrecognised VM flag. |

Forward-compat flags (`-name`, `-setcookie`, `-config`, `-pa`, `-pz`,
`-boot`, `-mode`) are accepted by `dreamvm daemon -- <flags>` and feed the
configuration precedence chain. Unrecognised `+` flags produce warnings by
default and fail startup when `DREAM_STRICT_VM_FLAGS=1`. Prefer `--vm-args`
over shell expansion so quoting and nested `-args_file` entries are preserved.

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

    dreamvm daemon \
      --release-root _build/prod/rel/my_app \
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

    dreamvm daemon \
      --release-root _build/prod/rel/my_app \
      --config dream.toml \
      --sys-config _build/prod/rel/my_app/releases/1.0.0/sys.config

---

## Hot upgrade

### Why `release_handler` / `relup` / `appup` are not the current path

OTP's hot-upgrade protocol (`release_handler`, `relup` scripts, `appup` files)
requires in-process emulator upgrade support -- including `restart_new_emulator`
which hot-swaps the ERTS binary itself. DREAM deliberately does not implement
this path.

There are two practical constraints:

1. **Emulator restart:** `restart_new_emulator` requires the replacement binary
   to continue the upgrade. DREAM delegates binary replacement and restart to
   the process manager, so it has no in-process continuation mechanism.

2. **Failure behavior:** when a relup script requests `restart_new_emulator`,
   DREAM returns `{error, no_erts_upgrade_path}`. See
   `docs/design/cluster-atomic-load.md` section 3 for the full
   `restart_emulator` / `restart_new_emulator` contract.

The `bin/<app> upgrade` command generated by `mix release` relies on the
`release_handler` protocol end-to-end. Do not use it against DREAM today.

### Rolling-restart procedure

A rolling restart preserves availability across a DREAM version upgrade when you
have two or more nodes behind a load balancer. Each node is updated in turn; the
rest of the cluster keeps serving traffic.

**Prerequisites:**

- A load balancer (nginx, HAProxy, k8s Service) routing traffic to DREAM nodes.
- Nodes are running `dreamvm daemon --healthz-addr 0.0.0.0:8088` (or the
  `[health]` section in `dream.toml`), exposing `/healthz` (liveness) and
  `/readyz` (readiness) endpoints.
- Nodes joined to an Erlang distribution cluster so state is replicated or can be
  reconstructed.

**Procedure (per node):**

1. **Build the new release.**

       mix release --overwrite

   This produces a new `_build/prod/rel/<app>/` tree with updated `.beam` files.

2. **Deploy to staging or canary first.** Smoke-test the new binary against a
   non-production node or a canary slice before touching production.

3. **Drain one node.** Remove the target node from load-balancer rotation. With
   nginx: mark it `down` in the upstream block and reload. With k8s: remove the
   pod's `ready` label or use a `kubectl drain` equivalent so the Service stops
   routing new connections. Existing connections are allowed to finish naturally.

   Monitor `/readyz` on the node -- once the lb stops routing, this goes to 503.
   In-flight requests finish against the old binary; new connections go to peers.

4. **Stop the node.**

       # systemd
       systemctl stop dream-n1

       # or send SIGTERM directly
       kill -TERM <pid>

   DREAM drains on SIGTERM: it unregisters from EPMD, closes peer distribution
   connections, and runs any `shutdown_func` / `shutdown_timeout` kernel env hooks
   before exiting 0. The `-shutdown_time N` CLI flag (or the `shutdown_timeout`
   kernel env key) sets the maximum drain wait before a hard exit. The
   `shutdown_func` kernel env hook fires first and can do application-level
   cleanup (e.g. flush queues, notify a supervisor).

5. **Update the binary and config.** Replace `dreamvm` with the new build and
   update `dream.toml` / `sys.config` as needed.

6. **Start the node and verify health.**

       systemctl start dream-n1

   Poll `/readyz` until it returns 200:

       until curl -sf http://n1:8088/readyz; do sleep 1; done

   `/healthz` returns 200 as soon as the listener is bound (liveness).
   `/readyz` returns 200 only after all `start_apps` have completed startup
   (readiness). The load balancer should re-add the node only after `/readyz`
   is green.

7. **Restore load-balancer routing** to the updated node, then repeat from
   step 3 for the next node.

**Blue/green variant:** provision a parallel set of nodes running the new binary,
bring them up and into the distribution cluster, then cut the load balancer over
atomically. Drain and tear down the old nodes. This eliminates mixed-version
traffic at the cost of double the node count during the cutover window.

### State migration

**Pure functional state** (process state held in gen_server/gen_statem callbacks,
phoenix LiveView assigns, etc.) is lost on node restart. It is reconstructed
through the normal `init/1` callback when the process restarts on the updated
node. For stateful processes that clients reconnect to, design `init/1` to reload
from a backing store (ETS, Mnesia, external DB) rather than assuming it inherits
in-memory state from the previous incarnation.

**Persistent state** needs explicit migration:

- **Mnesia tables:** if the schema changed, run `mnesia:transform_table/4` or
  `mnesia:add_table_copy/3` after startup. The standard OTP `Mnesia` migration
  discipline applies; nothing DREAM-specific here. Apply migrations before routing
  traffic back to the node.

- **ETS-backed gen_servers:** ETS tables are owned by the creating process. If
  the owning process restarts, the table is destroyed (unless a supervisor or a
  dedicated ETS owner process holds the heir). Design ETS-backed state to be
  reloaded from disk or replicated state in `init/1`, or use a permanent ETS
  owner process that survives application restarts.

- **`persistent_term`:** survives process restarts but is reset when the node
  restarts. Re-seed from your authoritative source in the supervision
  tree's `init/1` path.

For any state that must survive a rolling restart, the OTP discipline is
unchanged: externalise it (Mnesia, pg-replicated ETS, external cache) or accept
reconstruction via `init/1`.

### Multi-node atomic-load alternative

If you need stronger atomicity guarantees -- e.g. you want all nodes to swap code
at the same time or not at all -- see `docs/design/cluster-atomic-load.md`.
DREAM's `dreamvm-code-server-cluster` provides a strict 2PC: the coordinator
broadcasts a prepare, collects per-node votes, and commits only when every node
has voted ok. A single node failure or decode error aborts the whole update, with
no node left on new code. This is the programmatic path for deployment controllers
that cannot tolerate partial-cluster commits.

---

## What does NOT work yet

The following `mix release`-related features are not yet implemented in DREAM:

- **`bin/<app> start` / `bin/<app> remote`** -- the generated commands are not
  wired to DREAM. Start the node with `dreamvm daemon`. To attach an Erlang
  remote shell manually, run:

      dreamvm erl --name console@host --cookie COOKIE -- -remsh app@host
- **`bin/<app> rpc`** -- the generated command is not wired to DREAM. For simple
  atom, integer, and string arguments, use `dreamvm cluster rpc`; complex term
  arguments are not supported by that command yet.
- **Hot upgrade / `bin/<app> upgrade`** -- the `release_handler` OTP module
  and BEAM-native hot upgrade protocol. DREAM supports hot code reload via
  the `code:load_file/1` path; `release_handler`-driven upgrade with
  `appup` scripts is not implemented.
- **Windows releases** -- DREAM currently targets Linux and macOS.

Build with `mix release`, keep the resulting tree intact, and drive it with
`dreamvm daemon` using the translation table above.
