# Debugging and inspection commands

Use `top` to see which processes are busy on a running node, or `inspect`
to read a compiled module or crashdump offline. For a recorded failure,
`debug` can export and replay a scenario, and `mcp` exposes diagnostic tools
to a Model Context Protocol client.

[Inspect files](#inspect-beam-files-crashdumps-and-rustler-compatibility-dreamvm-inspect) |
[Process and memory usage](#inspect-live-processes-and-native-memory-dreamvm-top) |
[Debugger commands](#debug-a-process-or-replay-a-failure-dreamvm-debug) |
[Bisect](#bisect-a-regression) | [Replay](#replay-and-debugger-sessions) |
[MCP](#serve-diagnostic-tools-dreamvm-mcp)

## Inspect BEAM files, crashdumps, and Rustler compatibility (`dreamvm inspect`)

Pass the compiled module to `chunks`, `atoms`, or `ir`. For example, after
compiling either version of the [checkout worker](../../guides/observability-and-debugging/03-time-travel-and-forensics.md),
you can inspect its `submit/0` function (zero arguments).

```console
$ dreamvm inspect chunks checkout.beam
$ dreamvm inspect atoms checkout.beam
$ dreamvm inspect ir checkout.beam checkout:submit/0
$ dreamvm inspect ir Elixir.Checkout.beam Elixir.Checkout:submit/0
```

For a packaged executable or a crashdump, use the corresponding report.

```console
$ ./build/my_app inspect rustler-compatibility
$ ./build/my_app inspect rustler-compatibility --json
$ dreamvm inspect crashdump erl_crash.dump | jq '.header.slogan'
$ dreamvm inspect crashdump query --tier summary erl_crash.dump.cbor
$ dreamvm inspect crashdump query --tier section --section incidents --max-items 20 erl_crash.dump.cbor
```

`chunks` reads the chunk counts and MD5 from a compiled module without
loading its code. Use `atoms` to see the module's atom table, or `ir` to
inspect the instructions DREAM generates for a particular function.

Run `inspect rustler-compatibility` on the assembled executable to see which
Rustler crates and native functions it links, their scheduling modes, and
resource callbacks. On the workstation CLI the JSON report has `build: null`
and `crates: []`. The [Rustler report reference](../rustler-compatibility-report.md)
explains the fields and coverage gaps.

`inspect crashdump` converts either an OTP text dump or a DREAM CBOR dump
to JSON. For CBOR, the default `query --tier summary` shows counts, up to five
processes each by reductions and queue length, and up to five incidents.
Select a list with `--section` and control its length with `--max-items`.
The default limit per list is 10 for
`summary`, 100 for `section`, and unlimited for `full`. For section queries,
`truncations` identifies lists cut short. The atom table contains
decoded names, and `--section ets` is an alias for `--section ets_tables`.
See [operator observability](../operations/observability.md) for dump fields.

## Inspect live processes and native memory (`dreamvm top`)

Bare `dreamvm top` starts a fresh local VM with no application workload.
The note on stderr identifies this as a temporary VM. To see your application
processes, pass the running node's name or a saved CBOR dump.

```console
$ dreamvm top --node api@127.0.0.1 --cookie local-dev --sort memory --limit 25
$ dreamvm top --grains --node api@127.0.0.1 --cookie local-dev
$ dreamvm top --native --sort mailbox --json --dump erl_crash.dump.cbor
```

`dreamvm top` renders scheduler run queues, combined VM and tracked native heap
memory totals, and process rows sorted by `executing`, `memory`, or `mailbox`.
The header's `reductions` total sums every scheduler. Per-process reductions
are not sampled, so each row reports `executing_us`, the microseconds the
process has spent executing on a scheduler, instead.

| Option | What to inspect |
| --- | --- |
| `--node NODE` | Read a live node over distribution. Supply `--cookie COOKIE` or `--cookie-file FILE`. With neither, DREAM reads `~/.erlang.cookie`. On Unix the cookie file must have owner-only permissions. |
| `--dump FILE` | Read an offline CBOR snapshot. |
| `--pa DIR` | Load compiled modules into the new local VM. Repeat for more directories. |
| `--name NODE`, `--epmd-address IP:PORT`, `--timeout-ms MS` | For remote queries, set the probe node name (default `dreamvm_top@127.0.0.1`), registry address (default `127.0.0.1:4369`), or RPC timeout (default 10000 ms). |
| `--sort FIELD`, `--limit N`, `--json` | Sort descending (default `executing`), limit process rows (default 50, minimum 1), or write the report as JSON. |
| `--native` | Show only native Rust processes. |
| `--grains` | On a live local or remote VM, show resident grains, forwarders, activations, passivations, restores, reminders, and fencing kills. |

## Debug a process or replay a failure (`dreamvm debug`)

For `--pa`, supply the code that was running when you took the dump. A
rebar3 build normally puts it in `_build/default/lib/my_app/ebin`. Mix uses
`_build/dev/lib/my_app/ebin` in development and `_build/prod/lib/my_app/ebin`
in production.

```console
$ dreamvm debug dap --pa _build/dev/lib/my_app/ebin
$ dreamvm debug dap --listen 127.0.0.1:4711
$ dreamvm debug arm-shadow my_worker --head 16 --tail 64
$ dreamvm debug freeze my_worker --scope process --lease-ms 30000
$ dreamvm debug thaw 1
$ dreamvm debug rings erl_crash.dump.cbor --json
$ dreamvm debug replay counterexample.sim.cbor --pa _build/test/lib/my_app/ebin --step-cause
$ dreamvm debug lineage erl_crash.dump.cbor --json
$ dreamvm debug arm-context --match my_web:handle/2 --route "POST /checkout"
$ dreamvm debug export 17 --dump erl_crash.dump.cbor --pa _build/prod/lib/my_app/ebin --out incident.sim.cbor
$ dreamvm debug bisect --scenario incident.sim.cbor --good v0.1.0 --bad HEAD
```

| Subcommand | Purpose and key options |
| --- | --- |
| `debug dap` | Serve the Debug Adapter Protocol over `--stdio` or `--listen 127.0.0.1:PORT` (`--freeze-scope process\|tree\|node`, `--lease-ms`, `--dev-mode`, `--pa`), with copy-on-write `.beam` breakpoints, `ShadowRing` frames, stitched polyglot stacktraces, and reverse stepping (`stepBack`, `reverseContinue`). |
| `debug arm-shadow <TARGET>` | Print the `dreamvm_debug:shadow_stack/2` `beam_call` expression (or JSON descriptor with `--json`) to evaluate on a live node (`--head` defaults to 16, `--tail` to 48). |
| `debug freeze <TARGET>` | Validate scope/lease guardrails and print the `dreamvm_debug:freeze/3` `beam_call` expression (`--scope process\|tree\|node`, `--lease-ms` default `120000` / max `600000`, `--dev-mode` required for `node`, `--json`). The live call returns the lease ID in its success tuple. |
| `debug thaw <LEASE_ID>` | Print the `dreamvm_debug:thaw/1` `beam_call` expression (or JSON with `--json`) to release a live `LeaseId` returned by `dreamvm_debug:freeze/3` before its auto-thaw timer expires. |
| `debug rings <PATH>` | Query `FlightRing` and `ShadowRing` excerpts from a CBOR crashdump or snapshot (`--incident ID`, `--json`). |
| `debug replay <SCENARIO>` | Deterministic time-travel replay of `.sim.cbor` counterexamples (`--pa`, `--turn`, `--flight-seq`, `--step-back`, `--step-cause`, `--checkpoint-interval`, `--command`, `--interactive`, `--json`) plus counterfactual branches (`--branch-partition A:B`, `--branch-asymmetric`, `--branch-drop-timers`, `--branch-permute`). |
| `debug lineage <TARGET_OR_DUMP>` | Inspect the 16-slot `StateLineage` transition ring on a CBOR snapshot (`--incident ID`, `--json`) or print the live `dreamvm_debug:arm_lineage/2` and `lineage/1` calls for a process. |
| `debug arm-context --match <M:F/A>` | Print the `dreamvm_debug:arm_context/2` `beam_call` expression (or JSON with `--json`) for an ingress `CausalToken` rule (`--match` / `--target`, `--route LABEL`, `--ttl-ms` default `300000`, `--json`). |
| `debug export [<INCIDENT>]` | Reproduce an incident from a CBOR dump. Supply a numeric incident ID or omit it to select the latest. Requires `--dump FILE`, `--out FILE`, and at least one `--pa PATH` naming a compiled `.beam` file or directory containing the reproducing code. |
| `debug bisect` | Find the first failing revision on a linear Git history with `--scenario`, `--good`, and `--bad`. Select a repository with `--repo DIR` (default current directory), add code with `--pa PATH`, or supply a custom probe with `--command CMD`. Use `--json` for a structured verdict. |

Use an `incident_id` from the dump's `incidents` section in place of `17`,
or omit it to export the latest incident. Export infers a zero-argument
entry function from the dump. To select your
own, pass `--module MOD` (default function `sim_entry`), or supply both
`--module MOD --function FUN`. Export minimizes the reproduced scenario
unless you pass `--no-shrink`. A failed write preserves an existing output
file. With `--json`, `next_verbs` provides replay commands when the paths
can be represented as shell arguments.

### Bisect a regression

Choose a passing and a failing revision on one branch. The built-in probe
compiles and replays each revision's code with the same compiler and
simulator. A custom `--command` runs in a temporary worktree with
`DREAMVM_BISECT_SCENARIO`, `DREAMVM_BISECT_COMMIT`, `DREAMVM_BISECT_SEED`,
and `DREAMVM_BISECT_WORKTREE` set.

| Probe exit | Verdict |
| --- | --- |
| `0` | Good revision. |
| `125` or killed by a signal | Skip this revision. |
| `126` | The scenario can no longer run against the same interface. Bisect names the revision and exits with status `2`. |
| Other | Bad revision. |

If skipped revisions precede the first testable bad commit, the JSON result
uses `status: found_with_skips`, leaves `first_bad_commit` null, and names
`first_testable_bad_commit`.

### Replay and debugger sessions

`debug replay` reports what the recording supports. `--flight-seq` seeks to the
first turn whose flight rings reach that sequence and fails when no replayed
turn does. `--step-cause` follows a sampled link from a receive to a send,
matched by a digest of the message's first bytes; a receive that several sends
could explain stays unlinked. A counterfactual branch reports
`failure_observed`: whether an uncaught root exception, an error-headed root
result or a recorded incident appears after the mutation, not whether it is the
failure seen before the branch. An out-of-range focus node is an error.

For an editor using `debug dap`, each request needs a numeric `seq` and a
`command`. A launch that names a function starts a fresh simulated cluster
with an empty rewind history. Pass its arguments as an array of small integers.

| Debugger action | What the response tells you |
| --- | --- |
| Set breakpoints | Each requested line gets a result. A missing or out-of-range line is marked unverified. |
| Pause or continue | A breakpoint reports `stopped` with reason `breakpoint` and the frozen process as the thread. An explicit pause or exhausted step budget with runnable work reports `pause`. A completed program reports `terminated`. |
| Rewind | Returning to the launch state reports `entry`. If replay cannot reach its checkpoint, the request fails with `replay_diverged` and preserves the session state. |
| Resume | Continuing releases the debugger's freeze leases. A process suspended by the program stays suspended. |
| Inspect variables | The scope shows non-nil inline X registers and selected causal fields. Extended X registers and Y slots are unavailable. |

The `arm-shadow`, `freeze`, `thaw`, and `arm-context` commands print a
`dreamvm_debug` call (`beam_call` in JSON). Evaluate it on the target node
to apply it. For a process registered as `my_worker`, these remote shell
expressions freeze it for up to 30 seconds and capture the ID needed to
thaw it early:

| Action | Erlang shell | IEx |
| --- | --- | --- |
| Freeze | `{ok, LeaseId, _} = dreamvm_debug:freeze(my_worker, process, 30000).` | `{:ok, lease_id, _} = DreamVM.Debug.freeze(:my_worker, :process, 30_000)` |
| Thaw | `dreamvm_debug:thaw(LeaseId).` | `DreamVM.Debug.thaw(lease_id)` |

## Serve diagnostic tools (`dreamvm mcp`)

```console
$ dreamvm mcp --stdio --dump erl_crash.dump.cbor --pa _build/prod/lib/my_app/ebin
```

MCP uses standard input and output by default. To accept a TCP client, use
`--listen IP:PORT` (a non-loopback address requires `--allow-remote`).
Tools are read-only by default. Pass `--allow-mutating` to permit changes
and `--dev-mode` for operations that require a development grant. Each tool
advertises its capability, cost, and payload class. Read
`dreamvm://session/summary` for the session state.

| Tool or request | Result |
| --- | --- |
| `dreamvm_incident_annotate` | Annotates an incident in the loaded dump (default first incident). Notes stay in the session by default. With `--allow-mutating` they are also saved to disk unless `persist` is false. A failed save returns `persist_failed` and preserves the previous file and session. |
| `dreamvm_debug_freeze` | Prints the call for a `process`, `tree`, or `node` freeze. Whole-node scope requires `--dev-mode`. |
| `dreamvm_debug_arm_shadow` | Returns a call to evaluate on a live node. The session's `planned_shadow_count` counts these requests. |
| `dreamvm_sim_check` | Requires integer arguments within the small-integer range. Returns `turn_limit_reached` when the run exhausts its turn budget. |
| Invalid JSON-RPC 2.0 envelope | Returns `-32600`, including when the supplied `params` value is not an object. |
