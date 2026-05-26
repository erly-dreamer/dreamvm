# rizer-explorer

Status: ready
Release: v0.1
Layer: 9 (see xtask layer map; depends on `rizer-symbols`,
`rizer-cookie`, `rizer-erldist`, `rizer-epmd-blocking`,
`rizer-erldist-blocking`, `rizer-rpc`, `rizer-cluster`)

## What this crate is

A single-shot CLI for read-only introspection of a running BEAM
cluster. Each subcommand maps to a `rizer-cluster` verb: list
processes, query `process_info`, walk supervision trees, dump ETS
table info, read `erlang:memory` and `erlang:statistics`. The
intent is "what `escript` would feel like if you wrote it in
Rust" -- one process, one connection, one or two RPCs, print the
result, exit.

This is the validation app phase 5 calls out: not the cool app,
the proving ground. The forcing function for `rizer-cluster`'s
ergonomics. Per `02-roadmap.md`: **if `rizer-cluster` is awkward
to use here, fix `rizer-cluster`, not the explorer.** Friction
discovered while building `rizer-explorer` lands as scope-doc
amendments or `Open questions` on `rizer-cluster.md`, not as
local hacks here.

With the foundation buildout, explorer is also the first
consumer that exercises the full foundation stack end-to-end:
`rizer-dist-pool-blocking` for multi-peer connections, `rizer-anchor` for
peer-side cleanup on disconnect, `rizer-cluster-strategy` for
node discovery, and `rizer-cluster-fanout` for cluster-wide
queries. Explorer's primary role is still validating
`rizer-cluster`'s ergonomics; its secondary role -- emerging from
the broader audience reframing -- is as a reference
implementation showing tool builders how the foundation crates
compose. v0.1 leans on the single-connection shape; the
multi-peer surfaces enter the subcommand tree as they earn their
place (see Notes on shape).

The CLI is single-shot by design. Long-lived monitoring (a
`top`-style refresh loop or an observer-grade TUI) is a separate
concern with separate ergonomics; see Out of scope.

Reference: OTP's `escript` shape (`lib/stdlib/src/escript.erl`),
the `observer` CLI surface (`lib/observer/src/observer_cli.erl`,
where one exists in older releases), and ad-hoc `erl -eval ...
-noshell` invocations operators reach for today. None of these
are the contract; they are the taste profile.

## Scope

A binary crate (`rizer-explorer`) that produces a single
executable. The executable is a clap-derived subcommand tree;
each subcommand is a thin wrapper around `rizer-cluster::Session`.
A small `lib.rs` exposes a `cli::run(argv) -> ExitCode` entry
point so integration tests can drive the CLI without spawning a
subprocess.

### Connection model

Every subcommand that talks to a remote node takes the same
connection-shaping flags. The flags resolve to a single
`Connection` value the subcommand drives:

```text
--node NAME@HOST       (positional: target node, mandatory for cluster verbs)
--cookie COOKIE        (or RIZER_COOKIE env, or ~/.erlang.cookie default)
--epmd HOST[:PORT]     (default: 127.0.0.1:4369)
--name NAME            (local node name; default: rizer-explorer-<pid>@127.0.0.1)
--connect-timeout SECS (default: 5)
--rpc-timeout SECS     (default: 5)
--ipv6                 (force IPv6; default: IPv4)
```

Cookie resolution order, first match wins: `--cookie` -> env
`RIZER_COOKIE` -> `rizer-cookie::default_cookie()` (which itself
walks `~/.erlang.cookie` and the rebar3 default). A missing
cookie when one is required is a hard error with exit code 2.

The local node name is synthesised by default. Operators who
need a specific local name (e.g. for firewall rules or
distribution audit logs) override with `--name`. The local node
does not register with EPMD -- it is an initiator-only client,
matching the `rizer-erldist-blocking::connect` shape.

### Subcommand surface

Subcommands group by `rizer-cluster` submodule. Output is
human-readable text by default; structured JSON output is
deferred (see Out of scope).

```text
rizer-explorer nodes [--epmd HOST[:PORT]]
    epmd:NAMES_REQ; lists every node registered with the named
    EPMD daemon. No --node flag (this is the discovery step).

rizer-explorer process list           [conn flags] --node N
    erlang:processes/0; prints one pid per line.

rizer-explorer process info           [conn flags] --node N
                                      --pid PID
                                      [--keys K1,K2,...]
    erlang:process_info/2; pretty-prints a process_info record
    in two-column "key: value" form. --keys defaults to a
    curated subset (status, current_function, message_queue_len,
    memory, reductions, registered_name, group_leader,
    total_heap_size, links). The cluster-crate-curated 23-key
    default set is available via --keys default; every unit
    variant of Item (40 keys) via --keys all.

rizer-explorer process registered     [conn flags] --node N
    erlang:registered/0; prints "Name -> Pid" lines (uses an
    additional whereis call per registered name).

rizer-explorer process whereis        [conn flags] --node N
                                      --name NAME
    erlang:whereis/1; prints the pid or exits 3 if undefined.

rizer-explorer process is-alive       [conn flags] --node N
                                      --pid PID
    erlang:is_process_alive/1; exits 0 if alive, 3 if dead.

rizer-explorer app list               [conn flags] --node N
                                      [--loaded]
    application:which_applications/0 by default;
    application:loaded_applications/0 with --loaded. Prints
    "Name Version Description" rows.

rizer-explorer app tree               [conn flags] --node N
                                      --supervisor PID|NAME
    supervisor:which_children/1 (one level only at v0.1; the
    --recursive flag is reserved for the helper-module-backed
    walk that lands later).

rizer-explorer app master             [conn flags] --node N
                                      --app APP
    application_controller:get_master/1; prints the master pid
    or exits 3 if undefined.

rizer-explorer ets list               [conn flags] --node N
    ets:all/0; prints one tid-or-name per line.

rizer-explorer ets info               [conn flags] --node N
                                      --table NAME|REF
                                      [--keys K1,K2,...]
    ets:info/2; pretty-prints in two-column form. --keys
    defaults to a curated subset (name, type, size, memory,
    owner, protection, keypos).

rizer-explorer system info            [conn flags] --node N
                                      [--key KEY]
    erlang:system_info/1. Without --key, prints a curated set
    (system_version, otp_release, process_count, schedulers,
    schedulers_online, atom_count). With --key K, prints just
    that key's value (one shot).

rizer-explorer system memory          [conn flags] --node N
    erlang:memory/0; prints the keylist as bytes / KiB / MiB /
    GiB columns.

rizer-explorer system stats           [conn flags] --node N
                                      --key KEY
    erlang:statistics/1; prints a typed StatisticsValue. Each
    StatisticsKey gets a key-specific renderer because the
    shapes vary widely.

rizer-explorer system schedulers      [conn flags] --node N
    erlang:system_info(schedulers_online); prints the integer.

rizer-explorer system peers           [conn flags] --node N
    erlang:nodes/0; prints one node atom per line. The result
    typically includes the rizer-explorer client itself
    (because by then it is a connected node); a comment in the
    output explains this.
```

This is 14 subcommands across 5 groups. The groupings mirror
`rizer-cluster`'s submodules so the operator's mental model and
the toolbox's mental model coincide.

### Argument parsing

`clap` v4 with the derive feature. Each subcommand is a struct;
shared connection flags live in a `ConnectionArgs` struct that
gets `#[command(flatten)]`-ed into every subcommand that needs a
node.

PID parsing: accept the OTP textual format `<X.N.M>` (rendered
by `erlang:pid_to_list/1`), where `X` is a node-id tag (0 for
local pids on the emitting node), `N` is the pid id, and `M` is
the serial. Creation is **not** in the textual form; it lives
on the connection. The CLI extracts the negotiated creation
from `DistConnection::peer().creation` and binds the parsed
`(N, M)` to that creation plus the `--node` atom. The leading
`X` is accepted but otherwise ignored (the bound node atom
already carries the full node identity).

The renderer mirrors this frame: pids belonging to the remote
node are emitted as `<0.N.M>` (NodeIdTag = 0 from the remote
node's own perspective), so an operator can copy a rendered
pid back into `--pid` without round-trip loss. References:
`erts/preloaded/src/erlang.erl::pid_to_list/1`,
`erts/preloaded/src/erlang.erl::list_to_pid/1`.

ETS-table reference parsing: accept atom names (e.g. `inet_db`)
and the OTP textual `#Ref<...>` format. Atom names are simpler;
references are the trickier case (the `Reference` words encode
node + creation + id). The CLI parses references against the
target node's identity, so an inadvertent paste from a
different cluster is rejected at parse time.

### Output rendering

Two-column key-value output for `process info`, `ets info`,
`system info` (no --key), and `system memory`. Tabular output
for `app list` and `app tree`. One-per-line for the simple list
verbs.

A small `render` module owns the printers; one printer per
output shape. Printers take `&mut dyn Write` so unit tests can
capture the output to a `Vec<u8>`.

Color and Unicode are off by default. ASCII only. A future
`--color` flag is deferred.

### Exit codes

```text
0   success
1   I/O / connection / RPC failure (text on stderr)
2   bad CLI argument or environment (text on stderr)
3   target not found (whereis returned undefined,
    is-alive returned false, application_master returned
    undefined; the operator asked about something that
    is not there)
4   reply parse error (the remote node spoke an
    unexpected shape; usually an OTP version skew)
```

`SessionError::BadRpc(_)` (a `{badrpc, Reason}` reply from the
remote rex worker) maps to exit 1 with the reason printed.

## Out of scope

### Out of domain

- **Mutation of remote state.** No `kill`, no `stop`, no
  `gc`, no `apply`-anything-with-side-effects. v0.1 is
  read-only. A `rizer-explorer-mutate` sibling shipping a
  separate binary is the right shape if the demand surfaces;
  collapsing both shapes into one CLI is not.
- **Long-lived monitoring / dashboards.** A `top`-style
  refresh, a TUI grid, an observer-grade GUI -- each is a
  fundamentally different ergonomics surface. Separate crates:
  `rizer-explorer-tui` for the observer-shaped TUI;
  `rizer-explorer-watch` for periodic-refresh single-screen
  monitoring. Each ships when its scope doc is nailed down.
- **Trace event subscription.** Lives in `rizer-cluster::trace`
  (deferred there); when `rizer-cluster` ships trace, an
  explorer subcommand follows, but driving the streaming
  surface is meaningfully different from one-shot RPC.
- **Bytecode-level tools.** Module decompilation, BEAM diff,
  HCR safety analysis. Each is its own crate / app at later
  phases.
- **Cross-node fan-out.** "Run this query against every node in
  the cluster." A higher-level orchestrator (`rizer-fleet`?)
  decides the policy; this CLI talks to one node per
  invocation.
- **EPMD daemon management.** No `start`, no `kill`, no `dump`.
  The `epmd` binary is the canonical management tool.
- **Authentication beyond the standard distribution cookie.**
  TLS-distribution support waits on `rizer-erldist`'s
  TLS-aware adapter (anticipated, not v0.1). Per-call audit
  logging waits on a real consumer asking for it.

### Deferred (with engineering reason)

- **Structured (JSON) output.** Tool-builder test: an operator
  scripting against `rizer-explorer | jq` would expect this.
  Engineering reason: every `rizer-cluster` reply type needs a
  well-defined JSON shape (atom encoding, pid encoding,
  reference encoding, charlist encoding; these are not all
  obvious). Land it once the human-readable surface is shaken
  down so the JSON shape can mirror it. v0.1 ships text only;
  scripting consumers parse the text or wait for a follow-on
  release.
- **`--watch SECS` periodic refresh.** Tool-builder test: a
  reasonably modern ops CLI offers `watch -n 5 cmd` shape
  inline. Engineering reason: terminal control, SIGINT
  handling, redraw vs append, and timing-vs-RPC-completion
  semantics each have a wrong choice that's subtly painful;
  the right choice probably wants `crossterm` or similar
  (engineering bounded; lands alongside JSON output if that
  proves valuable).
- **`--filter EXPR` for `process list`.** A natural shape
  would be `--filter 'memory > 1MiB'` over a small DSL.
  Engineering reason: the DSL design decision is non-trivial
  (own grammar vs reuse `match_spec` semantics; per-key
  predicate vs free-form expr). v0.1 dumps the full list; the
  operator pipes through `awk`/`sort`. Lands when the right
  DSL is clear.
- **Recursive supervision walk.** Same blocker as
  `rizer-cluster::Session::supervision_tree` recursive walk
  (Open Q3 in `rizer-cluster.md`); ships when the cluster-side
  walk does.
- **Process-info `messages` printer.** `--keys messages` works
  but renders `[N message(s)]` (a count summary) rather than
  the individual terms, because pretty-printing arbitrary BEAM
  terms is its own design pass. Richer rendering -- one term
  per line in Erlang syntax -- follows when a BEAM-term
  pretty-printer is available in the workspace.
- **Color and Unicode rendering.** ASCII-only is the project
  convention. A `--color` flag and Unicode tree characters
  follow when an operator asks for them.

## Definition of done for v0.1

- A `rizer-explorer` binary crate with a clap-derived
  subcommand tree covering every verb listed in the
  Subcommand surface section.
- A small `lib.rs` exposing `cli::run(argv: &[OsString], stdout:
  &mut dyn Write, stderr: &mut dyn Write) -> ExitCode` so
  integration tests drive the CLI in-process.
- Connection flags resolve via the documented order. Cookie
  loading goes through `rizer-cookie`. EPMD lookup goes through
  `rizer-epmd-blocking`. Distribution connect goes through
  `rizer-erldist-blocking`. RPC orchestration goes through
  `rizer-cluster::Session`.
- Output rendering is ASCII, two-column / tabular / one-per-line
  per the subcommand. No color, no Unicode tree characters.
- Real-OTP integration test at
  `crates/rizer-explorer/tests/realotp.rs`: `#[ignore]`-gated.
  Spins up `epmd` + an OTP node, drives every subcommand via
  `cli::run`, asserts on captured stdout / stderr / exit code.
- Unit tests covering: every clap subcommand's argument parsing
  (round-trip a few argv shapes); every renderer's output for
  a constructed input; every exit-code path.
- Layer 9 entry in `crates/xtask/src/main.rs::layer_map`. All
  five gates green.
- Scope-doc Status set to `ready` (Release: v0.1) and the
  per-crate at-a-glance row in `02-roadmap.md` updated.
- `--help` for every subcommand reads cleanly. `--version`
  prints the workspace version.
- Friction encountered while building this app is recorded:
  if `rizer-cluster` was awkward, the awkwardness lands as a
  scope-doc amendment or `Open questions` entry on
  `rizer-cluster.md` -- not as a local workaround here.

## Trust model

Inherits from the layers below. The remote BEAM node is treated
as a trusted authenticated peer (cookie-authenticated); any
mutation we performed would be the operator's own action. Since
we do not mutate, the only attack surface is reply parsing,
which inherits `rizer-cluster`'s typed-shape discipline (every
unexpected reply maps to a `ReplyParseError` with a printable
context).

Cookie material is read from disk via `rizer-cookie` and held
in memory only as long as the connection lasts. The CLI does
not log the cookie. `--cookie` on the command line is the
operator's choice; environments that prefer not to expose it on
argv use `RIZER_COOKIE` or the on-disk default.

## Performance budget

- Workload: cold-start CLI invocation. Wall-clock dominated by
  TCP connect, distribution handshake (~3 round trips for the
  challenge dance), and one to a few RPC round trips. The
  CLI's own time budget is "don't be embarrassing."
- Targets: under 100 ms wall-clock for a single-RPC verb on
  loopback with epmd already warm; under 500 ms over a typical
  LAN. We do not benchmark; if we ever feel slow, we measure.
- Benchmarks: not earned. The CLI is a thin layer over
  `rizer-cluster`; if perf becomes a concern, it is
  `rizer-cluster` or below.

## Test strategy

- **Unit tests** (`tests/args.rs` or per-subcommand files).
  Each subcommand: round-trip a representative argv and assert
  on the parsed `Args` struct. Each renderer: feed a
  constructed value, capture output to a `Vec<u8>`, assert.
  Each exit-code path: invoke `cli::run` with a mock
  rizer-cluster `Adapter` (a small in-memory fake that returns
  scripted replies) and assert on the exit code + captured
  stdout / stderr.
- **Real-OTP integration test (ADR 0016 adapter posture).**
  `tests/realotp.rs` -- `#[ignore]` by default. Walks every
  subcommand against a real `erl` node. Mirrors the
  `rizer-cluster::tests::realotp` pattern.
- **No fuzz target.** Subcommand parsing is clap; clap is
  exhaustively tested upstream. Renderers are pure functions
  over typed structs; the input space is enumerated by
  `rizer-cluster`'s reply-shape coverage.
- **No oracle file.** This crate has no wire-format surface;
  the live-differential surface is the realotp test, with the
  oracle responsibility one layer down (`rizer-cluster` itself
  has no oracle either, and inherits ETF / dist oracles
  further down).

## Runtime stance

A binary crate. Std + clap + `rizer-*` deps. No async runtime
(the underlying I/O is `rizer-erldist-blocking`'s synchronous
TCP). No logging crate (the CLI prints to stdout / stderr
directly; no log lines from below).

The `lib.rs` surface (`cli::run`) is `Send + Sync` neutral --
the CLI runs in one thread; if a future test harness wants to
parallelise, it spins up multiple processes.

## Open questions

1. **PID textual format edge cases.** `<0.NNN.M>` is the OTP
   `pid_to_list/1` shape. Are there OTP releases or tools that
   emit a different shape (e.g. `#Pid<0.NNN.M>` with the
   Reference-style prefix)? Verify against OTP source before
   v0.1 lands; if a second shape is current, accept both.
2. **Reference textual format scope.** `#Ref<a.b.c.d>`
   includes node and creation only implicitly. Parsing a Ref
   without that context is ambiguous. v0.1 binds the parsed
   Ref to the target node; out-of-cluster Refs are rejected.
   Lands as `--ref-node NAME@HOST` flag if a cross-cluster
   use case appears.
3. **Subcommand naming: nested vs flat.** `rizer-explorer
   process list` (nested) vs `rizer-explorer ps` (flat).
   Nested mirrors `rizer-cluster`'s submodule structure and
   scales (more verbs ahead); flat is shorter to type. v0.1
   uses nested. A future shell-completion pass might add
   short aliases (`ps`, `apps`, `tables`).
4. **`--connect-timeout` vs `--rpc-timeout` semantics.**
   Currently distinct: connect for the TCP + handshake,
   rpc for the post-handshake RPC. An operator might expect
   one `--timeout` for the whole invocation. v0.1 keeps them
   separate (matches the underlying adapter shape);
   reconsider if operators report friction.
5. **JSON output triggers.** The deferral above asks "when
   does JSON earn itself?" The answer is: when a real consumer
   (a CI shell script, a Prometheus exporter, a GitOps audit
   tool) asks for it. Until then, the text shape is the
   contract.
6. **realotp test migration to `OtpFixture`.** The existing
   integration tests predate `OtpFixture` and use a hand-rolled
   erl spawn + `thread::sleep(500ms)` readiness probe. Porting to
   `OtpFixture` is straightforward; the tests are gated with this
   reason. Trigger: `OtpFixture` adoption pass across the older
   crates.

## Notes on design choices

Three load-bearing decisions:

- **Single-shot, not long-lived.** The CLI does one thing and
  exits. `--watch`, TUI grids, and dashboards are different
  ergonomics surfaces; collapsing them into one binary is
  feature-creep. Each gets its own crate when it is its turn.
- **clap-derive for argument parsing.** A binary-only layer-9
  crate can afford a derive-macro dep. The declarative model
  produces consistently good `--help` output and shell
  completion (a future opportunistic add). Hand-rolled argv
  parsing for 14 subcommands grows brittle.
- **Library + binary, not binary-only.** The `cli::run`
  library entry point lets integration tests drive the CLI
  in-process and capture output cleanly. Spawning the binary
  as a subprocess works but is slower and harder to assert on.
  The lib stays minimal -- it does not aim to be a public API,
  but it is too useful for tests to forgo.

## Notes on shape

The CLI's output formats are this crate's choices; the wire
formats and reply shapes come from `rizer-cluster` (which in
turn derives them from the OTP source). No format claim
originates here.

The `process info`, `ets info`, and `system info` two-column
renderers share a small `KeyValueTable` helper; the `app list`
and `app tree` renderers share a small `Tabular` helper.
Renderers do not know about the wire; they take typed values
from `rizer-cluster` and produce ASCII text.

## Foundation cross-references

Explorer is a reference implementation for the foundation stack.
The crates below are not v0.1 dependencies (v0.1 ships the
single-connection shape so the validation forcing function for
`rizer-cluster` stays sharp), but the surfaces they ship are how
a tool builder following explorer's lead would scale beyond
one node:

- **`rizer-dist-pool-blocking`** -- when an explorer-shaped consumer needs
  to hold connections to several nodes at once, the pool owns
  per-peer lifecycle, reconnect policy, and the
  `tick(timeout) -> PoolEvent` event loop. A future
  `rizer-explorer --watch` mode (deferred) is the natural first
  consumer; until then, the single-connection shape is the
  pool's degenerate case.
- **`rizer-anchor`** -- the cleanup-on-disconnect primitive for
  peer-side state. Explorer's v0.1 verbs are read-only and
  install no peer-side state, so anchor does not enter the
  picture yet. A future mutating-explorer sibling
  (`rizer-explorer-mutate`, see Out of scope) that installs
  tracers or registers as a peer for the duration of a verb
  would reach for anchor to guarantee cleanup on dropped
  connection.
- **`rizer-cluster-strategy`** -- the discovery half of the
  dynamic-cluster picture. Explorer's `nodes` subcommand
  currently calls EPMD directly via `rizer-epmd-blocking::names`;
  a future `rizer-explorer discover --strategy dns:...` shape
  would route the same question through a `DiscoveryStrategy`
  and demonstrate the wiring tool builders adapt for their own
  long-running services. `EpmdLocalStrategy` is the obvious
  first-class reference; the strategy trait shapes the surface
  for `Dns`, `Static`, and consumer-defined variants.
- **`rizer-cluster-fanout`** -- the multi-node query surface
  built on `rizer-dist-pool-blocking` + `rizer-cluster`. A future
  `rizer-explorer process list --cluster` (cluster-wide
  enumeration with per-peer failure isolation) is the natural
  consumer; the single-node shape is what v0.1 ships.

The foundation crates above let explorer's roadmap expand
incrementally without restructuring: each subcommand that wants
multi-peer behaviour picks up the pool / fanout / strategy /
anchor surface as a focused addition rather than a rewrite. This
incremental composability is the explicit shape rizer's
foundation-tier design targets, and explorer is the proof.
