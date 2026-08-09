# OTP parity closure

Status: active.

## Purpose

This plan owns the ordered program for closing DREAM's remaining parity gaps
against pinned OTP 29.0.5. The
[parity register](../reference/otp-parity-gaps.md) stays authoritative for what
each deviation *is*; the [compatibility matrix](../reference/beam-compat-matrix.md)
owns per-module coverage; crate scopes own implementation contracts; ADRs own
durable decisions. This plan owns priority, sequencing, collision boundaries with
the in-flight performance rearchitecture, and completion gates.

Parity is not consumer-gated. A dependency, workload, or measurement trigger is
legitimate only for performance work; an observable pinned-OTP success that
DREAM fails is a bug regardless of whether anyone has asked for it.

## Outcome

The register carries no ADDRESS or VERIFY rows outside the explicitly held set,
every remaining row is a genuine DEFERRED, OUT-OF-DOMAIN, or FEATURE-FLAG
classification with a verified blocker, and each closed gap is locked by a
differential against pinned OTP rather than a unit assertion.

## Ordering principle

Most impactful first. Silent wrong behaviour outranks loudly-missing capability:
a caller who receives `eafnosupport` knows they reached a limit, while a caller
whose process grows without bound does not. A deviation DREAM took without a
strong reason ranks above a missing capability of similar size.

The line between a parity bug and an implementation choice is the observable
contract in [BEAM compatibility](../stewardship/beam-compatibility.md). A missing
garbage-collection *trigger* that lets memory grow without bound is inside it. A
heap *sizing constant* is an allocation strategy and is not, which is why the
register already carries the `min_heap_size` post-GC floor as DEFERRED.

## Boundary with the performance rearchitecture

The runtime architecture program has landed a large arc that is overwhelmingly
additive shadow tournaments rather than production rewrites. The production files
this plan targets took small or zero deltas from it, and the port, scheduler
helper, and inet paths took none. Most parity work is therefore clear to proceed.

Two items are held, and the reasons differ:

- **Debugger register snapshot.** Held on the register-storage tournament, which
  is deciding where running X registers live. It is *not* on the deletion list:
  that list names permanent process X-bank widening for native entry, which is a
  different object from a transient live-X capture at a breakpoint suspend. The
  durable fact — a breakpoint suspend must retain the live X registers and their
  count — survives either outcome, so this is held on cost-of-rework only.
- **Debugger stack-frame view.** Held on the call-convention decision, which
  defines what a frame is. It cannot be designed before that lands.

Post-fullsweep heap sizing is not held here at all. A heap sizing constant is an
allocation strategy rather than observable-contract surface, so whether DREAM's
differs from OTP's is a process-density question owned by that program, and the
register carries it as DEFERRED beside the `min_heap_size` floor it matches.

## Execution model

Work proceeds in agent-pool worktrees (`scripts/agent-pool-init.sh`,
`scripts/agent-pool-reset.sh`, present in both this workspace and erly), each with
an isolated on-disk Cargo target. History stays linear; slots integrate by
worktree merge.

While implementing, test only the surfaces a change plausibly affects — the
relevant crate's tests plus that lane's differential — and run `just gate` on
ordinary commits. Run **one** `just preflight` at the end of the program, after
every intended package is merged, and treat its fallout as a closing work item.
Preflight is long and oversubscribes the host when several slots run it at once;
no slot runs it independently.

Packages touching `dreamvm-bif-inet`, `dreamvm-interp`, and `dreamvm-port` are
separable. The binary-heap and port packages both touch
`dreamvm-bif-erlang`'s `process.rs` and must share a slot or be sequenced.

## Open work

Each item below is an open [parity register](../reference/otp-parity-gaps.md)
row plus the one method item. Closed packages are not carried here: the register
records what still diverges, and crate scopes record current behaviour.

### Unblocked

Each row names the upstream suite that decides it. A row with an oracle behind
it is closed by making that suite's cases agree, which is a stronger and
cheaper gate than a bespoke differential — and one that keeps working when the
pin moves.

- [ ] **Modern socket option levels and multihoming entry points.** Oracles:
  `socket_SUITE` (15,780 lines) and `inet_sockopt_SUITE`, both in
  `lib/kernel/test` and both reachable now that the driver starts
  distribution. The option
  levels DREAM refuses outright (`{socket, priority|dontroute|oobinline|timestamp|…}`,
  the `{ip,…}` options beyond tos/ttl/recv-enables, `{tcp, congestion|cork|keep*|maxseg|user_timeout}`,
  `{udp,cork}`, modern `{sctp,…}`), and the six entry points raising
  `error:notsup`: `setopt_native/3`, `getopt_native/3`, `bind/3`, `peeloff/2`,
  `socknames/2`, `peernames/2`. The native-option pair is the escape hatch for
  every level above it, so close that first.
- [ ] **A cookie changed after boot reaches the inbound handshake.** No upstream
  oracle: OTP's own suites set the cookie before distribution starts, which is
  why this survived so long. Outbound
  handshakes resolve the cookie per dial; inbound still authenticates against the
  cookie captured at `bind`. Needs an erly `DistListener` per-accept hook, so it
  is cross-repo.
- [ ] **Long native bodies that still do not yield.** Oracles: `scheduler_SUITE`
  and `dirty_bif_SUITE`, both pure Erlang and both in the erts paths the corpus
  already fetches. The module parse-and-lower
  loop in the `finish_loading` BIF and the fused comprehension filter scan in the
  JIT shim. The seam exists: the gc_bif and plain-BIF opcode paths carry a
  destination register and failure label through a `YieldingBifContinuation`, so
  these are consumers of built machinery. Lock each with a fairness differential
  proving a co-scheduled process makes progress.
- [ ] **Sequential-trace tokens on distributed spawn** — oracle: `seq_trace_SUITE`
  (`DOP_SPAWN_REQUEST_TT`
  op 30, `DOP_SPAWN_REPLY_TT` op 32). One wire signal is two trace events: the
  sender advances its serial twice and the receiver steps back one for the
  request before restoring. Installing the token without that arithmetic leaves a
  silent hole rather than an obvious break, so it needs a live-peer differential.
  The exact OTP arithmetic for the accepted and refused paths is recorded in
  `backlog.md`. Open design question: DREAM decodes the argument list in the
  router rather than delivering it to the child as a message, so OTP's second
  seq-trace message has no direct counterpart.

### Waiting on something concrete

- [ ] **Debugger suspend-point register snapshot** — waits on the
  register-storage decision. See the boundary section above.
- [ ] **Debugger interleaved stack view** — waits on the call-convention
  decision, which defines what a frame is.
- [ ] **`gen_sctp` address-bearing options and `connectx_init`.** The five
  address-bearing options embed a `sockaddr_storage` under `packed, aligned(4)`;
  a mis-encoded value is *accepted* by the kernel while meaning something else,
  so closing them means encoding those layouts exactly and covering each with a
  live-association round trip. `connectx_init/3,4,5` needs `sctp_connectx(3)`,
  a libsctp helper with no `socket(2)` equivalent.
- [ ] **`breakpoint/3`'s `{unsupported, Module}` verdict.** Needs OTP's
  load-time instrumentation-flag snapshot: `debugger_flags` is not a `.beam`
  chunk but a copy of a global flag taken per module at load. DREAM has no `+D`
  gate and instruments every module, so the verdict is unreachable by
  construction.
- [ ] **Healed-partition hand-back in the distributed application controller.**
  DREAM's `{nodeup,_}` clause hands the application back where real `dist_ac`
  has no `nodeup` clause. Unprovable either way until the harness can sever a
  link without the seed dialer redialing; close that harness gap first.

### Method

- [x] **Generalise the option-and-key-level sweep** — superseded by the
  conformance corpus tier rather than built. The item wanted a bespoke sweep
  that enumerates what OTP accepts for a target module, drives both engines,
  and diffs the observable result, because `cargo xtask bif-gap-sweep` checks
  exported-name presence and so cannot see a function that exists and silently
  ignores an option.

  Upstream's own suites *are* that sweep, written by the people who define the
  behaviour, and they already assert readbacks and behavioural effects rather
  than setter return values — which was the hard part of the idea. Running them
  on both engines and diffing per case is what
  [the corpus program](conformance-corpus-breadth.md) does, and it has produced
  register rows a name-presence sweep could not reach. Building a second,
  weaker enumerator alongside it would compete for the same maintenance with
  less authority behind its expectations.

  What does not come free: the corpus covers a module only to the depth its
  upstream suite does, so a hedged compatibility-matrix row whose suite is thin
  stays hedged. Those are closed by pointing the row at its suite and reading
  the recorded verdicts, per the matrix work in the corpus plan.

### wx

- [ ] Keep wx a declared feature-flag opt-in requiring its own ADR exception to
  the native NIF boundary plus a native `wxe` port design. A maintained Rust
  wxWidgets binding exists and would help the toolkit half, but the dominant cost
  is emulating the `wxe` command and event protocol that OTP's generated modules
  drive, not obtaining widgets. Do not open implementation while earlier items
  remain.

## erly boundary

Parity-observable from DREAM but owned by erly, and fixed there:

- integer truncation in the io-library's small-integer path, which misclassifies
  printable strings and is observable through `~p`;
- the default process-information key set including full message queues where
  OTP's own introspection tools use the queue length, which is a node-memory
  hazard across distribution; and
- the distributed spawn `badopt` auto-reply, which OTP answers without ever
  surfacing the request to a host.

## Completion gates

A gap closes when a differential against pinned OTP proves it, not when a unit
assertion passes. The program completes when the register's ADDRESS and VERIFY
rows are empty outside the held set, the held set carries current blockers, and
one full preflight passes on the merged result.

### Current standing

The VERIFY section is empty and a full preflight passes on the merged result.
The open items are listed above, split by whether they are ready to take or
waiting on something concrete.

Two working rules that pay for themselves on this surface:

- **Treat a register row's stated cause as a hypothesis and measure before
  building on it.** Rows are written from symptoms, and a symptom often sits a
  layer away from its cause.
- **Drive the surface around a row, not only the row.** The
  accepted-and-silently-ignored class does not announce itself; it is found by
  enumerating what OTP accepts and diffing the observable result.
