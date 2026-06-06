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

## Hot upgrade

### Why `release_handler` / `relup` / `appup` are not the v0.6 path

OTP's hot-upgrade protocol (`release_handler`, `relup` scripts, `appup` files)
requires in-process emulator upgrade support -- including `restart_new_emulator`
which hot-swaps the ERTS binary itself. DREAM deliberately does not implement
this path in v0.6.

Two reasons:

1. **ADR 0007 (versioning and 1.0 stability):** v0.6's production-grade gate is
   full OTP behavioural parity, not API freeze. The `release_handler` surface is
   in scope for v0.6, but the emulator-restart half of a relup (`restart_new_emulator`)
   is a different contract: it requires the new binary to continue the upgrade
   after restart. DREAM delegates restart to the process manager; there is no
   in-process continuation mechanism.

2. **Restart semantics:** when a relup script fires `restart_new_emulator`, DREAM
   returns `{error, no_erts_upgrade_path}` and logs loudly rather than attempting a
   silent in-process swap that would leave the heap in an undefined state. This is
   the correct model for a containerised Rust binary without an external watchdog
   loop. See `docs/design/cluster-atomic-load.md` section 3 for the full
   `restart_emulator` / `restart_new_emulator` contract.

The `bin/<app> upgrade` command generated by `mix release` relies on the
`release_handler` protocol end-to-end. Do not use it against DREAM v0.6.

### Rolling-restart procedure (v0.6 workaround)

A rolling restart preserves availability across a DREAM version upgrade when you
have two or more nodes behind a load balancer. Each node is updated in turn; the
rest of the cluster keeps serving traffic.

**Prerequisites:**

- A load balancer (nginx, HAProxy, k8s Service) routing traffic to DREAM nodes.
- Nodes are running `dreamvm-cli daemon --healthz-addr 0.0.0.0:8088` (or the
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

5. **Update the binary and config.** Replace `dreamvm-cli` with the new build and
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

- **`persistent_term`:** survives within a node's lifetime but is reset on
  process-restart. Re-seed from your authoritative source in the supervision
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
