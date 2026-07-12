# DREAM plan

The rolling plan: *Now* plus the immediately-next item. Past items
are pruned; the doc stays small because the loop reads it every
session.

The **durable queue** -- decided-but-not-yet-done work behind *Now*
-- lives in `backlog.md`, not here. **Per-crate engineering detail**
lives in each crate's `docs/crates/<name>.md`. This doc carries
neither; it names the current work-unit and points at the others.

Target: <=250 lines. A growing backlog is `backlog.md`'s problem,
not a reason to bloat this doc.

See `loop.md` for how to update this file.

## Update protocol

- *Now* is **only** in-progress work plus the immediately-next
  item. Not a running history of the milestone.
- *Last completed* is **capped at one item** and overwritten on
  each chunk completion -- not appended to. The git log is the
  canonical history.
- A "chunk" is the DoD-reaching unit, not the commit.
- *Recent discoveries* gets distilled and emptied at each loop
  step. A non-empty section after a commit means the loop was not
  followed.
- Queued work behind *Now* goes to `backlog.md`. *Open questions*
  is for genuinely-undecided items only.

## Where DREAM is

**v0.6 shipped** (v0.6.0 tagged 2026-06-30, internal milestone gate). Full OTP
parity (no known incompatibilities), multi-node Phoenix LiveView with cross-node
presence (`just acceptance` 23/23), empty BEAM-shaped parity backlog. Perf was a
REPORT, not a gate.

**v0.7 shipped** (v0.7.0 tagged 2026-07-11, internal milestone gate): the
performance + native-code release. The ADR-0023-amended ship gate (1.5x-class +
the named-residual exception list) is met -- six of nine wall rows faster than C
BEAM, jemalloc default (ADR 0028), the SHIP-LIST parity items closed,
`bif-gap-sweep` at zero functional gaps. Cut record:
`docs/perf/runs/v0.7-cut-2026-07-11.md`.

**v0.8 is the current target: Rust<->BEAM interop + the test-suite / fuzzing
work.** The parity-or-better PERFORMANCE completion continues v0.8-parallel /
v0.9 (the named residuals, each owned by a landed design on the backlog's
hard-problem shelf). The perf program lab notebook is `docs/perf/`; the forward
backlog is `docs/process/backlog.md`. 1.0 follows the v0.6 production soak per
ADR 0007. See `docs/design/02-roadmap.md` for the milestone arc.

## Now

**v0.8 EXECUTION. PHASE A CLOSED + PUSHED (2026-07-11 evening):
A0-A7 all landed, reviewed, increment-id commits; final sweep
9793/9793 + doctests + layers.** The ordered buildout is
`docs/rust-interop/10-increments.md`; substrate-delta specs are
`docs/design/native-boundary-substrate.md` Part 3. Headlines: A2 =
ADR 0030 (poll-once exit-interrupt, per-class deviation correction);
A5 = ADR 0031 (AwaitMailbox as STATE-on-Process -- Send futures
cannot borrow the Inbox, substrate 3.2 corrected; kill-storm gate
green; a trap_exit awaiter's observable exit resolves `interrupted`
per the promptness contract -- the seam is never BEAM-observable, so
ADR 0030's contract governs, not BEAM receive semantics; the EXIT
stays buffered; route trace in ADR 0031 closed the dist-exit
landmine). **Phase B: B4 + B5 + B6 also landed** (perf-gate net;
test facade minus the adjudicated virtual-clock/persistent-VM
deferrals; term services minus the adjudicated iovec/improper-list
carve-outs -- every carve-out recorded in 10-increments/02/07/
open-questions, nothing silently dropped). The recurring full-sweep
red was root-caused (NOT VM code): code_reload_diff's 40s internal
subprocess cap under parallel differential load; caps right-sized +
scoped nextest override, verified under the reproducing conditions.

**Concurrency: up to 4 lanes/worktrees** (the temporary 2-lane cap
was lifted 2026-07-11 evening).

**B1 TRAIT CORE + B3 LANDED AND PUSHED (2026-07-11 night, both
fable-in-loop):** TermRef/Decode/DecodeRef/Encode/ConvError +
visible-copy rule + syntactic #[bif] decode dispatch; typestate Env
(S: Pole 4th param, BifEnv/new_bif, sealed GAT carrier, the
E0277-diagnostic encoding trybuild-pinned by promoted tribunal F1+F5;
F2/F3 ride C2's arg-slot surface). Sweeps 9794 + 9796 all-green.
**B1 COMPLETE** (derive lane landed + integrated: DecodeRef derive,
frozen tuple/tag grammar, Option key-omission tolerance, untagged
unions, the 4-case codec error matrix; its riders recorded -- B2's
Option::Encode guard, C4's 5 import-matrix cases; sweep 9803/9803,
pushed). IN FLIGHT: **B2 codec coverage** (opus lane, slot-2 --
containers/bignums/IoData/encode-legibility + the improper-list
hand-off; brief brief-lane-b2-codec-coverage.md; encode-legibility
is its one STOP-permitted piece). **PHASE B CLOSED** (B2 landed
with the coherence-forced wire convention: Vec<T>=list, owned binary
= Bytes, String=binary -- loud convention docs + DVM-L050 reserved;
one fixture casualty caught by the sweep and retyped to Bytes).
**Wave 3: C6's independent bundle + E2 LANDED and pushed** (C6:
persistent_term read, typed register/whereis/unregister, process
flags; IntoDest global/via MOVED to C2 per the lane's OTP finding.
E2: interception-as-registry-data + collision/drift, the -vsn
fingerprint realization, the native_info layering breadcrumb).
**C1 GEN_SERVER HALF LANDED, DUAL-REPO** (erly main: additive
handle_continue + the [alias]-block repair that un-broke cargo
xtask; dreamvm main: arm-with-ref timer op + spawn_gen_server +
roundtrip proofs; sweep 9832/9832 pushed). Supervisor evidence
ADJUDICATED NO GAP (citations spot-verified vs supervisor.erl).
IN FLIGHT: lane-c1 continues with the SUPERVISOR WIRING (the C1
remainder; crash -> MonitorDown -> restart is its gate). NEW SDK
increments from owner framing: C1b supervision-tree authoring sugar,
C3b the dreamvm-native SDK crate, E3's Rust-facing introspection
twin. **C1 CLOSED + C2 LANDED (2026-07-11 night, both pushed).** C1: both
cores wired + proven (gen_server home; supervisor with crash ->
MonitorDown -> restart + start-failure-intensity gates), the
SpawnChildRequest child-spawn seam (panic-proof at BOTH layers:
init-level catch with init_it teardown + drain-level catch with
CaughtDispatch + typed ChildSpawnError), erly with_pid on erly main,
AND the drain_rust_host_signals substrate fix (native hosts' signal
queues were never drained -- DOWNs/EXITs sat forever; every native
host benefits). C2: the dreamvm-messaging vocabulary crate
(Delivery/classify both From shapes/ReplyTo pole-generic/Request/
Dest), #[derive(Request)], and the SPECIALIST PROOF -- call-over-
A5-await end-to-end (A5's designated v0.8 consumer); the in-scheduler
plain-Mref From shape adjudicated MORE OTP-faithful than the sheet's
alias pin (gen.erl do_call verified). **C1b + C3b ALSO LANDED + PUSHED** (supervision-authoring builder
with OTP-cited knobs + build-time rejection, auto_shutdown wired
through; the dreamvm-native SDK crate: layer-10 prelude,
one-dependency smoke gate, the author_surface compile guard). NEW
increment from C3b's find: **C2b the typed callback boundary**
(erly_etf callbacks vs TermRef codec -- the two-term-worlds close;
in 10-increments). **C3 PROTOCOL FABLE-PINNED + DISPATCHED** (c3-protocol-sheet.md in
the session scratchpad): HostOp::Eval carrying the A3
CompletionSender; one reply route for success AND crash
(monitor-DOWN folds in); caller-owned timeouts via CancelEval +
runner kill (erpc precedent); the ALIAS-form gen_call wire for
off-VM (complementing C2's plain-Mref in-scheduler shape); Node in
host-runtime; the persistent-headless boot as the internal seam E7
wraps; B5's facade assertion cluster + C3b's scaffolding collapse
land on it. **C3 EVAL HALF LANDED + PUSHED** (HostOp::Eval runner route with
one reply channel for value+crash, CancelEval kill, Node::eval/
eval_blocking, the persistent HeadlessVm boot seam -- L7/L8 split;
two contradictions resolved with tree-blessed patterns).
ADJUDICATED for the messaging half: reply_gen_call's local alias-form
shortcut is a LIVE late-reply-hygiene divergence (gen:reply sends to
the Alias regardless) -- fix the seam, not a proxy; re-validation bar
= C1 roundtrip + C2 specialist + late-reply-drops +
off-VM-channel-receives. **REPLY-FIX + CALL/SEND LANDED + PUSHED** (reply_gen_call routes
alias-form tags through the registry -- the late-reply hygiene
divergence FIXED with both new tests; Node::call/send proven against
real supervised servers over HeadlessVm). Runtime enabler
ADJUDICATED from 14-embedding's ratified two-mode contract (own
runtime default + lent handle; E7 inherits the seam). **C3 COMPLETE + PUSHED**
(the full off-VM surface: eval/call/send/spawn/resolve over the
fixed wire at ~3us hops; the two-mode HeadlessVm runtime E7 inherits
verbatim; the LiveVm facade cluster closing B5's deferral; the one
follow-on = the 06-imports instructions:u re-pin, a perf-stat task).
C3's final rider (the C3b scaffolding collapse -- dreamvm-native
tests at ONE dev-dep) pushed with record 9886/9886 (main 5e4791d4).
**C2b LANDED + INTEGRATED + PUSHED** (typed callback boundary over
the C1 home: TypedGenServer with the REQUIRED handle_foreign
decode-miss arm, spawn_typed_gen_server as an additive
TypedAdapter over spawn_gen_server, SDK prelude re-exports; the
integration riders closed two gaps -- OffHeapTerm re-exported from
dreamvm-messaging, Node::spawn_typed_gen_server reaching the typed
home from the Node/LiveVm surface; sweep 9890/9890, main 0d0b870b).
**C4 + C5 LANDED + INTEGRATED + PUSHED** (main 9a3283c1, sweep
9906/9906): #[beam_module]/#[import] + imports runtime
(NoError/ImportError/ImportInfraError, inventory, doc-hidden
ImportHost seam), boot/reload validation over an abstract exports
oracle, 5-case trybuild matrix; Node ImportHost (eval rung,
real-.beam round trip); R6 catchable {inline_apply_suspended,MFA}
both-profiles. Lane's ImportHost-generic resolution of 06's
env-call-site contradiction ACCEPTED; named residuals in the C4
STATUS note (boot-invocation rides the first daemon consumer at E1;
business wire unpinned; live-reload e2e needs HeadlessVm reload;
inline-rung e2e rides Phase D). Fable review fix landed on top:
STRUCTURAL undef classification ({undef,[{M,F,_,_}|_]} naming the
import's own target; substring match on rendered reasons
misclassified {badmatch, undefined}-style crashes) + the eval-apply
trampoline now mints the OTP undef shape via build_undef_reason.
protocol_consolidation joined the subprocess-differential cap class
(4th member, scoped nextest override). **PHASE C CLOSED + D1/D2
LANDED (main 0d13a1b4, sweep 9937/9937, pushed).** C7: kernel events
as Delivery -- Delivery::{Signal,NodeUp,NodeDown,PgJoin,PgLeave} +
KernelMask + classify_with_kernel (mask-gated, classify untouched);
Env::monitor_nodes (typed NodeInfo, subscribe-then-snapshot) +
Env::trap_signal (scheduler-armed watcher reusing the os:set_signal
producer; erl_signal_server unchanged); Node::multi_call +
_blocking (per-tier physics ADJUDICATED: async alias-form now, the
fiber plain-Mref/A5 gather rides D3). The pg leg (verb + events
drain + P6 mint-first/HostExitRoute + headless install) DEFERRED as
ONE D3-tier unit -- two verified facts: daemon pg = bytecode pg.beam
(ordinary protocol serves native subscribers), pg host has ZERO
production installs (the A1 trigger never fired). D1/D2: ProcessSpec
async_fn/thread, task-is-pid over the C1 bridge, caller-side
AckLatch init handshake (factory never blocks the scheduler),
ReplyTo::reply_via over the new ReplyHost inversion, bounded
ThreadTierPool (default 128, loud PoolSaturated). Fable review fix
on top: name collisions now FAIL LOUDLY with {already_started, Pid}
at ALL THREE spawn homes (tier + spawn_gen_server + spawn_supervisor
-- the C1 swallowed-register defect the tier had copied);
spawn_supervisor signature became Result. NAMED RESIDUALS on the
STATUS notes: supervisor-tree D-tier children (ChildFactory
signature), dream.toml thread-ceiling key, Node lifecycle-door
watch-point. **C6 REMAINDER LANDED + PUSHED (main f8791273, sweep
9963/9963):** seq_trace SEND on the native env.send seam
(token+tracer-gated, mirrors both BEAM seams; call/eval/reply
inherit via the shared send seam), boot-validated #[app_env]
(read-through per OTP ac_tab semantics; daemon wiring rides E1 like
C4's), the log->logger bridge (ContextFn keeps the low crate
dep-free), the TypedTable ETS facade (host-runtime over L7 ets;
select = honest decode-then-filter; native owner-down proven),
narrowed dist wraps (remote send PROVEN, Env::monitor_name built
over the extracted shared monitor arm; outbound spawn_request verb =
focused follow-on; remote NATIVE spawn = post-E1, build_info-gated).
Riders: MnesiaCore.* gitignored; mnesia_deep = 5th env-fragile
nextest cap member. D3 STARTED: dreamvm-fiber scope doc + crate
scaffold landed (corosensei 0.3.4, L5); THE decision + R5 wiring +
the resume protocol (ambient per-poll fiber channel mirroring the
#47 arena mechanism) are pinned in the session scratchpad
d3-fiber-impl-plan.md. D3 CORE LANDED IN-LOOP
(increments 1-2 + spike-alignment fix, main 44ae12ab): the
dreamvm-fiber crate (corosensei 0.3.4, L5), the ambient per-poll
Resume/Desire channel, FiberFuture with THE audited unsafe impl Send
(R5-pinned polls + home-thread drops, debug thread-stamps), panic ->
shipped rust_panic_reason via Exception::exit; fiber EXIT semantics
RESOLVED (a fiber process is a BEAM process whose synthetic entry
calls a capture-free bootstrap BIF that traps into the FiberFuture --
completion/crash exit through EXISTING bytecode paths, zero new
resolution seams; spawn hand-off = pid-keyed one-shot registry).
**E1 LANDED + PUSHED** (main 64eb314d, sweep 9983/9983): the
dreamvm build thin generator (cli lib/bin split; panic-abort refused
in every spelling), dream.build.toml strict manifest, dream.build.lock,
dreamvm:build_info/0 (binaries-not-atoms hashes), [native]
verified_against row, ADR 0032 native-assembly-and-trust; C4's
residual (a) STOP-verified as still consumer-gated.
**D3 THROUGH INC 4 + E6 + E7 LANDED (2026-07-12 morning):** inc 3
(lane-d3a: token-keyed bootstrap registry + synthetic entry + the
fiber-aware poll wrap with BOTH park arms -- the take-first RecvAny
arm ADJUDICATED as a substrate delta beside ADR 0031 after the
lane's STOP proved A5 is ref-selective by construction; 5
spike-mirror proofs; the sweep caught a Process-size regression,
fixed to the rare cluster); inc 4 (R5 verified STRUCTURAL: both
migration exits route through is_migratable; test pins both arms
incl. the belt-and-braces flag); **ADR 0033 CUT** (unsafe-Send
option A + the ambient resume channel + the park arms +
bytecode-riding exits; is_migratable is now load-bearing for MEMORY
SAFETY). E6 lint pack (10/16 Tier-A, enforced scanner invariant;
L043 Tier-B by FP discipline). E7 embedded rung 1
(Dream/DreamConfig/BootError in host-runtime, layering+allocator-
derived home; the dreamvm::Dream spelling resolves via the NEW
dreamvm_native::embed module; node()/schedulers()/dual-idle-cost =
named no-fake residuals). **KNOWN-ISSUES REGISTER LIVE**
(docs/rust-interop/known-issues.md, the owner-directed
capture-then-fix loop): env.send unregistered-name badarg FIXED
(parity bug), EvalHandle::node() FIXED, Sender-Sync probe-resolved,
2 flake-class members registered + the leak-test convergence fix.
OWNER DIRECTIVE: after the main batches -> Phase F -> the register
-> QoL (candidate list in backlog.md section 1). **D3 INCS 5+6 LANDED
(fiber tier functionally complete for v0.8):** inc 5 (lane-d3b:
Fiber handle + recv/recv_for/recv_refs/sleep via 03's OWN
per-verb-shim fallback -- the fiber is NOT Env-holding;
ProcessSpec::sync + Node::spawn_sync + bake-in; replies =
ReplyTo::reply_via, the designed idiom); inc 6 (lane-d3c:
self_pid/send/call/multi_call/pg_monitor resolved poll-wrap-side per
the ADR-0033 precedent -- the captured-tx float was correctly
REJECTED on layering; the latent plain-classify gap fixed with the
fiber KernelMask mirror; pg built against the VERIFIED OTP-29
subscribe protocol after the lane's STOP caught the {monitor,Group}
lore -- C7 STATUS corrected; ADJUDICATED: a fiber gets NO synchronous
apply (03 carve-out, inline-import proof retargeted to the
specialist)). E3 PARTIAL LANDED (lane-e3: initial_call funnel,
blocking_pool_info real counts, build_info-in-crashdump, trace-send
verified+claimed; the interp-L7 native_info home APPROVED;
residuals = the E3-completion brief). Named D3 tail (all
registered): pg headless-host increment (3b), fiber eval verb,
event-driven wake, monitor-DOWN e2e, D-tier arming-verb classify
tripwire. **THE REACHABILITY DAY (2026-07-12).** E3/E3b closed, the env-fragile
class audit landed, and then E5 Stage 1 -- building the acceptance demo
HONESTLY -- exposed the milestone's real state and two VM bugs:

1. **THE REACHABILITY GAP (found, then CLOSED same day).** Every native
   substrate v0.8 built was reachable ONLY from the Rust embedding API's
   in-process Scheduler; the shipped daemon could not host a native
   process at all (no spawn path, no retained handle, and NO `wants_env`
   -- every `Env::new_bif` call site in the workspace was inside
   `#[cfg(test)]`). Five of eight acceptance elements, INCLUDING the
   gating one, were structurally impossible. CLOSED by lane-reach:
   `wants_env` (the interp now builds a real `Env` at its process-BIF
   dispatch site -- the FIRST production `Env` in the project's history;
   forced to `dyn EnvOps` by the layer DAG, which is stronger: a body
   that cannot NAME a suspend verb cannot misuse one), plus the daemon
   native-spawn seam (inventory child-type registry +
   `dreamvm:spawn_native/2,3` start_link-shaped + `native_types/0`,
   installed at boot). Then E1's last mile: `dreamvm build`'s generated
   crate could NEVER have resolved (registry pin vs publish=false); it
   now does, with the `cargo generate-lockfile` test E1 shipped without.
2. **BEAM-COMPAT VIOLATION, FIXED:** `exit(Pid, kill)` on a trap-parked
   process RESUMED it with `{error, closed}` as the BIF's return value,
   so its CONTINUATION ran (the demo's killed job `send`-ed to a
   LiveView from beyond the grave). Both call sites gated on
   `has_pending_observable_exit()`, which never distinguished
   `ExitReason::Kill`. Fixed (59dc57e9): fatal signals apply the exit
   immediately, no resume; the trappable poll-once path is preserved
   exactly (a third test pins the fix does not over-reach).
3. **The trap-seam TOCTOU, FIXED** (7c8d3fee): the shared slot+wake
   discipline's intra-poll window discarded REAL offload results under
   contention and synthesized spurious `{error, closed}` -- dets
   laundered it to phantom `eof` and flagged HEALTHY files. ONE fix
   explained the whole mnesia flake family. Found because the class
   audit's truncation-aware diff helper captured the stderr.

E5 Stage 1 LANDED elements 1+3 (ex_tokenize's byte-identical Elixir
wrapper + dirty-CPU tokenizer with cooperative cancel, through a real
Phoenix LiveView with observable in-flight counts) -- the first
end-to-end native seam in a SHIPPED-SHAPE daemon.

NEXT: **lane-e5s1b** (in flight): acceptance ELEMENT 2 -- a Rust
gen_server supervised from the Elixir tree, GenServer.call'd from
LiveView, with the supervisor-restart beat. Then E5 Stage 2
(observability panel + fiber presence) and Stage 3 (3-node survival
beats); the gate-evidence pack; Phase F; then the known-issues register
+ the QoL/test-ergonomics ladder (backlog section 1).

PROCESS LESSON (durable): the readiness audit read increments as
"landed" without asking REACHABLE FROM WHERE. A substrate proven only
under an in-process test Scheduler is not shipped to the operator.

**Model routing (session orchestrator = fable).** Ceiling-or-horizon
items stay in the orchestrator loop or go to fable subagents:
A5 AwaitMailbox (wake-gate hybrid + save_ptr-undisturbed scan +
kill-storm gate), A2 dirty-cancel OTP-source semantics judgment,
B1 borrow-law core + B3 typestate-Env integration (folding the frozen
tribunal encoding into the real 4-param Env), D3's unsafe core +
the !Send-coroutine-vs-Send-slot decision, C1's supervisor-semantics
verification (significant/auto_shutdown), E5 acceptance assembly
(long-horizon integration). Everything else routes to opus subagents
(A0/A3/A4/A6/A7, B2/B4/B5/B6, C2-C7 bulk, D1/D2, E1-E4/E6/E7/E3b,
F1/F2), with orchestrator review at integration for public-surface
commitments. Sonnet for the purely mechanical (A0 rename class).

**Compaction/session-survival protocol (standing, for all of v0.8
execution).** Execution state never lives only in conversation:
(1) this *Now* section names the in-flight increments + next wave,
updated at every increment boundary; (2) each increment lands as
gate-clean commit(s) whose message names the increment id, so git
log alone reconstructs position; (3) the v0.8 READ-FIRST memory
entry is updated at phase boundaries; (4) subagent briefs are
persisted to files before dispatch, never prompt-only.

v0.7.0 cut record: `docs/perf/runs/v0.7-cut-2026-07-11.md`. The
delegable v0.8-parallel PERF queue (does NOT need fable): #75 Gate-2
A0, #69 bs-inline, #77 Box-Process, #66 socket single-build -- all
audited UNTOUCHED 2026-07-11; designs on the backlog's design shelf.

OPERATIONAL RULES (hard-won 2026-07-11): target dirs NEVER on tmpfs (hard
guards in both repos); prune idle slot targets before dispatching
worktree lanes; RUSTUP_TOOLCHAIN=1.94.0 in shells whose env predates
the mise pin; tool-parented validation only (a host agent kills
detached processes); counters are the determination under load;
partitioned sweep + isolated re-runs is the flake protocol; nudge
idle-without-report lanes ONCE; clear the cherry-pick sequencer state
after manual conflict recovery (git cherry-pick --quit).

Do not re-pick receive-candidate ownership as an isolated patch. It was
correctness-clean but regressed `ring` and `gen_server` counters. The same
batch rejected borrowed local-pid send, a scheduler VM ambient split, an alias
active fast check, and a zero/one same-label `select_val` fold. The common
lesson is that a local process-row tweak can reduce one visible symbol while
adding enough branch, layout, or ownership work to lose runtime. If the
process-op context design is not ready, perform generated-code hot-offset
inspection for `mutual` or a focused scheduler-seam pass for `ring`.

Do not re-pull raw tail `fcalls` threading, branch-table continuation dispatch,
cached-miss `CallExt` probes, receive markers, standalone list/rem admission,
immediate GC-root filtering, the rejected local-send-key fast lane,
receive-candidate ownership, borrowed local-pid send, alias active fast checks,
the scheduler VM ambient split, or typed continuation byte-offset length unless
a fresh profile explains the earlier negative or neutral A/B.

2026-07-09 batch rejects (evidence in `docs/perf/runs/`): yield-state
BUFFER pooling (the drop row is the sites `Arc<[NativeRecursionSite]>`,
not Vec traffic -- R1b is the surviving shape), SSA reduction charging
for GENERIC bodies (the charge is already one fused RMW and shims
mutate `frame.fcalls` in memory across every call; callext ceiling
<1%), fused-body reduction-charge consolidation (already fused into
the budget-threading register moves), continuation-dispatch frequency
reordering (fib's ids are 50/50; the select-fold anti-pattern), and
growth-push capacity-check removal (dead in production but only
removable by weakening overflow safety). Packed continuation words
remain rejected from 2026-07-08.

Recently closed perf lanes that should not be re-picked: large dense
small-integer `select_val` indexing, scheduler code-change Vec reuse,
binary-match u64 reader reuse, atom-name compares without BIF-local cache locks,
ETS table object counts for `info(size)`, the scheduler ambient slot-state
batch, the scheduler slot no-work gates, the scheduler running-slot state pass,
the JIT recursion-mode segment lattice, JIT exact small-integer branch/select
lowering, JIT lower-bound subtract overflow cleanup, the
`cranelift_jit::backend` release-log suppression, the
static `erlang:++/2` call_ext early BIF path, the direct static append dispatch path, the combined
call-profile gate, the direct append single-walk cost path, the direct
`CallExt` append opcode path, the nil-RHS append fast lane, local hot-guard
dispatch, the hot continue return-channel split, the append local-state split,
the JIT static append `CallExt` lowering, the JIT fixnum store drop skip, and
the JIT inline fixnum store, the ring pending-scan scheduler drain fix, the
scheduler continuation timing gate pass, the scheduler continuation cache gate
pass, the scheduler post-dispatch slot join pass, process-BIF call-site hints
with HO dispatch gates, the internal FxHash plus borrowed process-BIF args
pass, the static export call-site cache pass, current-process receive/send
plumbing, resident local monitor/demonitor disjoint access, standalone JIT
list/rem admission, native sieve list-filter helper admission, and standalone
receive markers.

2026-07-10 gen_server-machinery reject: FxHash on the ErlRef-keyed
monitor/alias/timer runtime tables is INSTRUCTION-NEUTRAL (SipHash
vanishes from the cycles profile but hashbrown probe/Eq dominates ins
identically; the cycles "regression" was box noise -- ins is the
verdict). Do not re-try the hashing angle; the row is term-model
bound (~18.3% clone/drop -> #59/#40/#58) + dispatch (~18.7%, ADR
0018). `genserver-machinery-2026-07-11.md` has the full fresh
attribution; timer-tombstone and tokio-frame suspects closed there.

Avoid re-pulling the `call_ext` borrowed-key / cached-miss fastpath until its
static-BIF regression is root-caused. The allocation target remains valid, but
the 2026-07-07 attempt was reverted after `callext_bif` A/B.

Definition of done for the next lane:

- Measure before changing, preferably with both the focused Criterion row and a
  release-binary interleaved A/B when the row can affect `perf-throughput`.
- Keep the change self-contained, fresh-eyes-review non-trivial code, and run
  the relevant focused tests before integration.
- Update the matching experiment / scope docs and route found-but-not-fixed
  items before moving another candidate into *Now*.

---

**v0.6 keystone history** (C4 copying collector, Chain-A `file_server_2`
boot, the R1-R7 release-handling series) is durable in the design docs:
`docs/design/c4-copying-collector.md` (S0-S5 + C2-C15),
`docs/design/release-handling-and-dist-applications.md` (R-series), and the
probe/test files they cite. Pruned from this doc per the update protocol
(2026-07-03); git history carries the full arc.


## Remaining / next (forward-looking)

The forward queue behind *Now* is `backlog.md` (the v0.7-and-beyond queue)
plus `docs/perf/investigate-later.md` (unmeasured perf levers). The
v0.7 differential-tail worklist below is the parallel-fan-out INDEX into
backlog anchors; it fills sessions the NIF track cannot parallelize into.

(The v0.7 forward queue is `backlog.md` `# v0.7`; the ranked parity-tail
worklist that used to live here is retired -- everything landed, stale-retired,
or ADR-decided.)

## Last completed

**The v0.8 interop design program, CLOSED and ratified (2026-07-11,
same day as the v0.7 cut).** `docs/rust-interop/` (17 docs) + ADR
0029 + `docs/why-dream.md`. Full re-derivation: ground-truth
verification against the shipped tree, adversarial review of every
major commitment (5 review lanes), five empirical spike lanes kept
in-repo under `spikes/` (type tribunal, macro grammar, fiber
corosensei + scheduler integration, eval cost, boundary matrix), and
an external prior-art sweep. Key adjudications: typestate Env ADOPTED
with the borrow law; NativeOutcome interpreter-internal; ref-only
`recv_refs`; eval-default cost ladder (measured 0.8-0.9x, estimate
was wrong in direction); fiber tier v0.8-EXPERIMENTAL; dirty-cancel
deviation NARROWED (poll-once-before-drop); assembly manifest SPLIT
from runtime dream.toml. Acceptance = the one-sentence Tokenboard
test + the non-gating "Hello, Mike" showcase (`09-acceptance.md`).
dreamvm-docs got its post-v0.7 drift pass (commit in that repo).


## Scope decisions (v0.5 -> v0.6 carry-forward)

- **OTP-AC is the boot driver** (ADR 0012). The Rust-AC was
  retired from main; preserved on `rust-ac` branch. Revival
  requires a fresh ADR with a real trigger.
- **File I/O + io_lib are erly-first**
  (`docs/stewardship/erly-boundary.md`): consume `erly-file-host`
  + `erly-io-lib`.
- **Acceptance harness extends to v0.6**: from "Phoenix boots"
  to "Phoenix runs production-grade under load" -- concurrent
  sessions, cross-node Presence churn, rolling reload mid-traffic,
  partition+heal, BEAM-developer first-day flow.

## Known landmines

Surface when a chunk reaches them. Detail in `backlog.md`.
(Dispatch/worktree landmines live in `orchestration.md`.)

- **Bit-syntax non-ASCII correctness sweep.** The `Inspect.Reference`
  non-ASCII codepath + `json:decode` non-ASCII still want a bit-syntax
  correctness sweep against the `Repr::BitBinary` interpreter (probed
  clean in isolation; see backlog).
- **C4 collector flag-day is the `Term`-rep exclusion window.** No other
  `Term`-touching chunk may run concurrent with the C4 cons-variant
  ownership flip (the RAII-cons -> GC-owned young-heap flag-day). The
  remaining Term-rep work (N4 bignum/float guard, native-record)
  serializes around it (ADR 0013 / the N3 playbook).
- **Phase 1b pty test race.** One path hangs on the dev-container pty's
  master-to-slave forwarding limit. `#[ignore]`'d; un-ignore once the
  substrate change is confirmed sound under the multi_thread runtime.
- **`Inspect.Reference` non-ASCII node-name residual.** The production
  `ref_to_list` divergence is fixed (numeric channel_no); the remaining
  low-priority residual is non-ASCII node names hitting ArgumentError via
  Elixir's `IO.iodata_to_binary`.
- **CLI panic on user-supplied input** -- UX failure; partially
  addressed (too-long app name now returns usage error).

## Recent discoveries

(Empty per the update protocol. Discoveries get distilled into
durable destinations: scope docs, backlog, memory, ADRs.)

## Open questions

Genuinely-undecided items only. Decided-but-not-done is
`backlog.md`; per-crate questions live in each crate's scope-doc
*Open questions* section. Resolved questions are removed -- the
decision's durable home is its ADR + the design / scope doc, not a
"DECIDED" record left in place here.

(None open. The recent narrow-`Term`, JIT-Tier-2, NodeSubstrate-seam,
multi-scheduler, and observability decisions are settled in ADRs
0013-0017 and the design docs they cite.)

## North star (post-v0.6)

The `dreamvm-node-substrate` seam converges DREAM onto erly's
OTP-service hosts (ADR 0011, `docs/stewardship/erly-boundary.md`).
v0.6 ships on the OTP-faithful path; convergence is a 1.x or 2.0
program. Erly side (`erly-node-substrate`,
`erly-node-substrate-conformance`) is already in flight.
