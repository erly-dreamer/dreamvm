# 08 -- Observability: native pids that never lie

Principle: mirror the BEAM surface where the underlying data is real,
extend under `dreamvm:*` where it is not, and NEVER fabricate -- a marked
sentinel beats a plausible lie. The existing ecosystem tooling
(observer_cli, recon, etop -- all pure Erlang over `process_info` /
`statistics` / `system_info`) must work on a node full of native pids
without crashing, without special-casing, and without being lied to.

## `process_info` on a native pid

- REAL (the data exists): `message_queue_len`, `messages`, `links`,
  `monitors`, `monitored_by`, `registered_name`, `trap_exit`,
  `priority`, `group_leader`; `status` for in-scheduler processes
  (honest sentinel for host-driven ones).
- SCOPED: `memory` / `heap_size` / `stack_size` report the VM-tracked
  portion only -- Rust-side state is system-heap and explicitly NOT
  included (that number lives in `dreamvm:native_info`, honestly labeled).
- SENTINELED: `current_function` on a native pid is `undefined` -- the
  in-contract value OTP itself uses when there is no meaningful current
  function, which every tool already handles. (Not a fake MFA and not a
  negative arity: `-1` violates the `arity()` type and trips typed
  consumers.) The type identity lives where identity belongs:
  `initial_call` = `{dreamvm_native, TypeName, 0}`-shaped with a valid
  arity, plus `dreamvm:native_info/1`.
- `dictionary` = `[]` (native code has no pdict; the shape stays a
  proplist).
- RULE: no `process_info` field ERRORS on a native pid. This surface is
  additive/DREAM-only and never differentially compared against OTP.

## `dreamvm:native_info` -- the native-tier lens

- `dreamvm:native_info/1` -> `#{type, home => scheduler | host_runtime,
  crate (name+version), rust_memory (bytes | unknown), pending => none |
  trap | await, resources => [{TypeName, Count}]}`. `rust_memory` is
  `unknown` at v1, and `resources` is `[]`. Both are the SAME question --
  what is inside this process's Rust state -- and the VM cannot see inside
  it: a native process's state is Rust values, not BEAM terms. The three
  ways to get a number, their prices, and why the self-report from where
  the state lives is the one that fits DREAM (and why the memory-budget
  kill needs the expensive one) are worked out in `05-lifecycle.md`'s
  "Native memory" section. Also lists currently-dangling native imports
  after a breaking reload (`06-imports.md`).
- `dreamvm:native_info/0` enumerates native pids by type;
  `dreamvm:resource_info/1` reports live resource counts by type;
  `dreamvm:build_info/0` reports the native manifest (`07-assembly.md`).
- **`dreamvm:blocking_pool_info/0`** -- in-flight dirty/offload count +
  pool size. Small, honest, and the one introspection surface the
  acceptance demo's cancellation beat actually depends on ("kill the
  request, watch the pool free"). `in_flight` is a real per-VM count of
  DREAM closures currently running on blocking-pool threads; async socket/TLS
  waits and unrelated host jobs are not included. `pool_size` is real when
  DREAM built the runtime and supplied the same value it configured through
  `max_blocking_threads`. A host-lent or shared runtime answers `unknown` unless
  its host supplied a trustworthy cap. Tokio exposes only the pool's momentary
  population, never its ceiling, and DREAM does not relabel one as the other.

## The verb contract: costs, bounds, one API

Rules for the whole `dreamvm:*` family, mined from the
agent-operability design and applied from day one:

- **Every verb carries a cost class** (runtime: O(1) / O(n)-capped /
  heavy / stop-the-world; plus resource footprint where it arms
  anything). The poster child: `get_state/1` LOOKS like a read but is
  a control-message round trip with a `'$busy'` timeout -- its docs
  say so. No verb ships without its class.
- **Enumeration verbs are bounded by default.** `native_info/0` and
  `resource_info/1` return capped pages with a continuation, not an
  unbounded table walk -- neither a REPL user nor a future agent
  should be able to exhaust a large node by enumerating it.
- **One API for humans and agents.** No parallel machine-facing verb
  set: whatever a future MCP/agent surface projects, it projects THESE
  verbs, so guardrails and docs cannot drift apart.
- **Rankings carry the victim-vs-culprit caveat.** The process with
  the largest `rust_memory` may be a backpressure VICTIM of an
  upstream producer, not the leak; tooling built over these verbs
  presents caller/callee context, not bare top-N lists.

## The boundary-cross event (the trace vocabulary's native entries)

The prototype archaeology named it twice independently: the canonical
cross-language provenance event. Every native boundary crossing --
import call out, BEAM-to-native call in, trap/offload submit + resume
-- is a first-class trace event carrying direction, tier, MFA (or
native type + fn), duration, and trap-vs-immediate. Two consumers from
day one: the trace/3-compatible surface (so `:dbg` shows boundary
crossings inline with sends/receives) and the deschedule-reason
vocabulary (schedule-out events say WHY: preempt / receive-block /
trap-or-offload -- which is exactly where suspended fibers and parked
traps become visible to profiling instead of vanishing).

The same events make **wait profiles** answerable: "why is my Rust
process slow" decomposes into time-in-run-queue / time-receive-blocked
/ time-in-trap-or-offload / time-executing -- the time-attributed
history behind `native_info`'s point-in-time `pending` field. Profile
first, then this is the four-bucket answer the point sample cannot
give.

## State inspection: `#[derive(Inspect)]`

One derive renders a process's Rust state as a map-shaped term on
demand -- serving `dreamvm_native:get_state/1` (the `:sys.get_state`
analog), the crash dump, and any future frozen-process debugger from
the same rendering. `#[inspect(redact(field))]` renders `'$redacted'`;
no derive renders `'$opaque'`.

Rendering runs WHERE the state lives -- a fiber answers at its next
suspend point, a thread-tier process via control message, an async task
on its runtime -- never by another thread poking `!Send` state. A busy
process that does not reach a suspend within the timeout returns
`'$busy'` (a deliberate softening of `:sys`'s exit-on-timeout: an
introspection tool should degrade, not kill). All three sentinels are
documented atoms: no lies, visibly.

## Crash forensics

**The proc_lib-shaped crash report.** A native process's abnormal exit
routes through the SAME logger crash-report path OTP processes use --
`initial_call` (`{dreamvm_native, Type, 0}`), ancestors, the reason --
so recon, logger handlers, and every crash-report consumer see native
crashes in the format they already parse. Small, and on-principle: an
operator's tooling must not need a second format for the native tier.

The BEAM-visible exit reason stays terse (`{rust_panic, Msg}`, bounded)
-- it fans out to every linked process. The crash DUMP carries the fat
context: the captured Rust backtrace, the `Inspect`-rendered (redacted)
state of the dying process, and the `build_info` manifest in every
dump, so "which native crate versions was this node running" is never a
forensic question. This is the same terse-reason / fat-dump split BEAM
already practices.

**The tiered cross-language stack model** (the mined design, adopted):

- **Tier 1 -- crash-time stitching (cheap, ships with E3).** A stitched
  trace is one list interleaving BEAM frames
  (`{Module, Fun, Arity, [{file, _}, {line, _}]}`), boundary markers
  (`{dream_boundary, import | bif | spawn, MFA}`), and Rust frames
  (`{rust, PathBinary, [{file, _}, {line, _}]}`) -- tag-dispatchable by
  ordinary pattern match, so existing formatters degrade gracefully
  and native-aware ones render the whole story. (Depth default is
  generous -- callback stacks eat frames faster than pure code.)
- **Tier 2 -- live mixed stacks for suspended fibers.** A parked fiber
  has a complete, walkable native stack at its suspend point; the sync
  tier can answer "where is this process" with a genuinely mixed LIVE
  stack, not just a crash-time one. The coroutine library documents
  parent-stack linkage from the last resume point; NOT yet
  spike-verified (the fiber spike tested cancellation/panic/cost, not
  backtraces) -- verify during D3 before claiming.
- **Tier 3 -- step-across debugging in one session:** research-grade,
  explicitly not promised.

Two more crash-forensics mechanisms adopted from the mining pass:
**send-ring provenance** -- the crash path freezes a bounded
recent-senders ring so the native crash report can answer "who sent
this pid what, recently" without live tracing having been on; and
**crash-loop re-arming** -- a bounded recently-crashed set means the
SECOND crash of a crash-looping native process comes up pre-armed
(deeper backtrace, state capture on), so the diagnostics you wish you
had are on by the time the loop repeats.

The canonical native-boundary failure of other
ecosystems is observability that "feathers out" at the seam; DREAM
treats cross-boundary attribution (the stitched stacks, boundary-cross
events, reduction accounting via substrate delta R3, watchdog naming
the native type + function on a long schedule) as part of the product,
not tooling polish. One honest asymmetry to state with the rest:
`process_info(group_leader)` is real on native pids, and the Logger
bridge routes through it -- raw `println!`/stderr from native code does
NOT follow group-leader redirection (it is host stdout); the bridge is
the blessed path for output that should behave like BEAM IO.

## The operator's existing tools work (verified, then claimed loudly)

Two mechanisms are nearly free because native processes share the BEAM
seams by construction; both were probed as part of the E3 observability
increment:

- **`erlang:trace/3` `send` on native pids -- VERIFIED and CLAIMED.**
  Message tracing observes the mailbox seams, which native processes
  share with BEAM processes. The `send` hook fires on the SENDER's
  `send` opcode, before the shared `deliver_send`, so it is
  target-agnostic: `:dbg` on a message flow INTO a Rust pid works with
  zero native-specific machinery. Proven by
  `send_trace_fires_when_the_target_is_a_native_process`
  (`dreamvm-sched/tests/trace_hooks.rs`): a bytecode sender with
  `TRACE_SEND` at a native host produces `{trace, From, send, Msg,
  NativePid}`.
- **`erlang:trace/3` `receive` on native pids -- VERIFIED and CLAIMED.**
  Native receives emit at the scheduler-owned mailbox visibility seam, before
  a detached term crosses to an async task, OS thread, or gen_server drive
  task. This matches OTP's
  `erl_proc_sig_queue.c::handle_message_enqueued_tracing`, which calls
  `trace_receive` when a message becomes visible to the process. Every home
  therefore produces `{trace, Pid, 'receive', Msg}` once per enqueued message,
  including messages skipped by a selective receive. Sequential-trace token
  handling stays at matched removal, matching `msg_instrs.tab::remove_message`.
  `native_receive_trace.rs` proves exact shape and FIFO event order through the
  public async, thread, fiber, and native gen_server boundaries;
  `fiber_recv_refs_resolves_on_watched_reply` proves that an unmatched enqueue
  is traced and later removal does not double-emit. The lower-level specialist
  and sequential-token paths remain covered by `trace_hooks.rs`.
- **seq_trace continuity** (`04-messaging.md`): the token crosses the
  boundary invisibly, so seq-trace-based causal tooling sees one
  system.

## Out of scope (deliberate)

Live native stack traces off the crash path; cross-node aggregated
views; any write/control surface (this family is read-only); per-fiber
live stack-depth metrics (the debug-build red-zone probe is a build
tool, not a runtime surface).
