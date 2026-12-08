# Debugging and inspection commands

Use `inspect` to read a file, `top` to see what a node is doing, or `debug`
to investigate a recorded failure. For clients that speak the Model Context
Protocol, `mcp` serves diagnostic tools over standard input and output.

## Inspect BEAM files, crashdumps, and Rustler compatibility (`dreamvm inspect`)

```console
$ dreamvm inspect chunks example.beam
$ dreamvm inspect atoms example.beam
$ dreamvm inspect ir example.beam example:handle/1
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
to JSON. For CBOR, `query --tier summary` previews up to five processes and
incidents alongside the counts. Select a list with `--section` and control
its length with `--max-items`. The default limit per list is 10 for
`summary`, 100 for `section`, and unlimited for `full`. The JSON
`truncations` field identifies any list cut short. The atom table contains
decoded names, and `--section ets` is an alias for `--section ets_tables`.
See [operator observability](../operations/observability.md) for dump fields.

## Inspect live processes and native memory (`dreamvm top`)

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
| `--node NODE` | Read a live remote node over distribution. Supply `--cookie COOKIE` or use `--cookie-file FILE` to keep the value out of the process list. |
| `--dump FILE` | Read an offline CBOR snapshot. |
| `--native` | Show only native Rust processes. |
| `--grains` | On a live local or remote VM, show resident grains, forwarders, activations, passivations, restores, reminders, and fencing kills. |

## Debug a process or replay a failure (`dreamvm debug`)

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
$ dreamvm debug export --dump erl_crash.dump.cbor --pa _build/prod/lib/my_app/ebin --out incident.sim.cbor
$ dreamvm debug bisect --scenario incident.sim.cbor --good v0.1.0 --bad HEAD
```

| Subcommand | Purpose and key options |
| --- | --- |
| `debug dap` | Serve the Debug Adapter Protocol over `--stdio` or `--listen 127.0.0.1:PORT` (`--freeze-scope process\|tree\|node`, `--lease-ms`, `--dev-mode`, `--pa`), with copy-on-write `.beam` breakpoints, `ShadowRing` frames, stitched polyglot stacktraces, and reverse stepping (`stepBack`, `reverseContinue`). |
| `debug arm-shadow <TARGET>` | Validate bounds and print the `dreamvm_debug:shadow_stack/2` `beam_call` expression (or JSON descriptor with `--json`) to evaluate on a live node (`--head`, `--tail`, `--json`). |
| `debug freeze <TARGET>` | Validate scope/lease guardrails and print the `dreamvm_debug:freeze/3` `beam_call` expression (`--scope process\|tree\|node`, `--lease-ms` default `120000` / max `600000`, `--dev-mode` required for `node`, `--json`). Evaluating that call on the live node returns the `LeaseId` used to thaw. |
| `debug thaw <LEASE_ID>` | Print the `dreamvm_debug:thaw/1` `beam_call` expression (or JSON with `--json`) to release a live `LeaseId` returned by `dreamvm_debug:freeze/3` before its auto-thaw timer expires. |
| `debug rings <PATH>` | Query `FlightRing` and `ShadowRing` excerpts from a CBOR crashdump or snapshot (`--incident ID`, `--json`). |
| `debug replay <SCENARIO>` | Deterministic time-travel replay of `.sim.cbor` counterexamples (`--pa`, `--turn`, `--flight-seq`, `--step-back`, `--step-cause`, `--checkpoint-interval`, `--command`, `--interactive`, `--json`) plus counterfactual branches (`--branch-partition A:B`, `--branch-asymmetric`, `--branch-drop-timers`, `--branch-permute`). |
| `debug lineage <TARGET_OR_DUMP>` | Inspect the 16-slot `StateLineage` transition ring on a CBOR snapshot (`--incident ID`, `--json`) or print the live `dreamvm_debug:arm_lineage/2` and `lineage/1` calls for a process. |
| `debug arm-context --match <M:F/A>` | Print the `dreamvm_debug:arm_context/2` `beam_call` expression (or JSON with `--json`) for an ingress `CausalToken` rule (`--match` / `--target`, `--route LABEL`, `--ttl-ms` default `300000`, `--json`). |
| `debug export` | Reproduce a crash incident from a zero-arity entry point and write a `.sim.cbor` scenario (`--dump`, required `--pa`, `--out`). The entry point is inferred from the incident unless `--module` names it; `--function` (default `sim_entry`) needs `--module`. The scenario is minimized unless `--no-shrink` is given. A failed write leaves any previous file at `--out` unchanged, and `--json` prints ready-to-run `next_verbs` with the paths shell-quoted. |
| `debug bisect` | Find the first failing revision on a linear Git history with `--scenario`, `--good`, and `--bad`. Use `--command CMD` for a custom probe. |

### Bisect a regression

Choose a passing and a failing revision on one branch. The candidate range
must be linear. Each probe runs in a temporary worktree with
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

The `debug dap` session reports what it observed. A request needs a numeric
`seq` and a `command`, or it fails without running. `launch` arguments must be
an array of integers in the small-integer range, and any other entry fails the
request instead of being dropped. Each `launch` that names a call starts a fresh
simulated cluster and an empty rewind history. A `setBreakpoints` reply carries
one result per requested breakpoint, with an unverified entry for a missing or
out-of-range line. A `pause` request answers with a `stopped` event of reason
`pause`; a breakpoint hit reports reason `breakpoint` with the frozen process as
the thread. A `continue` or `next` that exhausts its step budget with work still
runnable emits a `stopped` event with reason `pause`; `terminated` means the
program ran to completion. A reverse step that lands on the launch state reports
reason `entry`. When a rewind cannot replay to its checkpoint, the request fails
with `replay_diverged` and the session is left as it was. Continuing releases
only the debugger's own freeze leases; a process the program suspended with
`erlang:suspend_process/1` stays suspended. The `variables` scope lists the
non-nil inline X registers (the first few) and selected causal fields, not
extended X registers or Y slots.

The `arm-shadow`, `freeze`, `thaw`, and `arm-context` commands print a
validated `dreamvm_debug:*` expression (`beam_call` in JSON). To apply
it, evaluate the expression in the running node's remote shell or via RPC. Evaluating `dreamvm_debug:freeze/3` on
the live node returns the numeric `LeaseId` to pass to `dreamvm debug thaw`.

## Serve diagnostic tools (`dreamvm mcp`)

```console
$ dreamvm mcp --stdio --dump erl_crash.dump.cbor --pa _build/prod/lib/my_app/ebin
```

`dreamvm mcp` serves the Model Context Protocol (MCP) triage server for
crashdump, live-node, replay, and diagnostic tools (`read_only` by default
unless `--allow-mutating` is passed), advertising `capability`,
`runtime_cost`, and `payload_class` alongside `dreamvm://session/summary`.
`dreamvm_incident_annotate` requires a loaded dump and a known incident id and
reports an error otherwise. With `--allow-mutating` it saves the dump through a
temporary file and a rename; if saving fails it returns `persist_failed` and
leaves both the file and the session unchanged. `dreamvm_debug_freeze` rejects
a `scope` other than `process`, `tree`, or `node`, and `dreamvm_sim_check`
rejects integer arguments outside the small-integer range and reports
`turn_limit_reached` when a run stops at its turn bound. Requests that are not
valid JSON-RPC 2.0 envelopes receive error `-32600`, including a `params` that is
not an object. `dreamvm_debug_arm_shadow` only plans: it returns the call to
evaluate on a live node, and the session summary's `planned_shadow_count`
counts those plans, not armed actors.
