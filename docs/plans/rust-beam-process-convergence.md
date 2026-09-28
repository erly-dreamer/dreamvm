# Rust and BEAM process convergence

## Purpose

This is the self-expanding implementation and evidence plan for
[ADR 0045](../decisions/0045-rust-and-beam-execution-share-one-process.md).
The endpoint is ordinary same-pid MFA and fun invocation from a live native
process, with one mailbox, lifecycle, resident, and execution owner. The
[normative design](../design/process/rust-beam-process-convergence.md) owns the
semantic contract. This plan owns dependency order, packages, acceptance,
measurements, findings, reprioritization, and bridge deletion.

This program is high priority because it removes both an identity mismatch and
a structural per-call process cost from DREAM's primary Rust and BEAM interop
story. It does not interrupt the authority order in the
[runtime architecture ceiling-removal plan](runtime-architecture-ceiling-removal.md).
It specializes that plan's C1 through C5 work into one product vertical and
keeps incomplete prerequisites visible.

No public behavior changes in the contract or precursor packages. Public
guides, references, examples, generated wrappers, and rustdoc change only in
the activation package which makes same-pid invocation available.

ADR 0050 fixes native ordering for this plan. The current pre-5b legacy product
remains executable and default-on. Slice 5b deletes all legacy generated
production admission and creates an interpreter-only era. The same-pid
interpreter vertical can proceed after its C1 and C3 authorities close. A
narrow generated local-call product opens only after C1, completed C3 with
production `RunLease`, the minimum C5 packet, and the VM-local service binding
proof. It is initially default-off. No P3 or P4 proof keeps the legacy bridge
alive or requires converting every legacy route.

## Priority and maintenance law

This plan grows as evidence reveals new authorities, failure modes, or
performance owners. Every implementation package must update:

- its checklist and evidence status;
- the mismatch or bridge row it changes;
- new structural counters and conservation equations;
- the semantic and performance matrices;
- memory-density results when retained process state changes; and
- the findings queue with disposition and reprioritization.

A finding is not removed because another package may address it. It leaves the
queue only when linked evidence proves it fixed, invalid, duplicated by a more
authoritative row, or outside this program with an exact owner.

Priority order is:

1. identity, mailbox, lifecycle, root, and cancellation correctness;
2. prerequisites which prevent a permanent bridge or double authority;
3. the narrowest complete process-owned MFA vertical;
4. fun generation, reload, purge, and nested re-entry;
5. cross-home capability and observability parity;
6. helper-lifecycle and boundary-work removal measured by counters;
7. retained memory and broader throughput; and
8. optional native-payload representation work.

## Current code-grounded mismatch

| Boundary | Current production behavior | Selected endpoint | Status |
| --- | --- | --- | --- |
| Plain typed import and `Node::eval` | Fresh transient process through `spawn_apply_trampoline` | Live process imports use process-owned apply; `Node` retains explicit isolated eval | Open |
| Fiber eval | `Desire::Eval` parks the fiber while a transient process runs | Park the fiber parent and run the BEAM child as the fiber pid | Open |
| Native callback MFA and fun apply | Out-of-band one-shot reply from a transient process | Exact-pid process-owned apply when a live process is the caller; explicit off-VM callback mode stays labeled | Open |
| Async and thread mailbox | `TaskBridge` removes terms into a channel and counts them separately | One resident mailbox and receive cursor, with notification only outside it | Open |
| Standard mailbox introspection | `message_queue_len` reads the process inbox and can omit forwarded native pending work | One logical queue for BEAM and Rust introspection, limits, tracing, and close | Open |
| Process-local state | `Process`, interpreter state, and native context caches split dictionary, current function, flags, and subscriptions | One resident authority with explicit handoff synchronization | Open |
| Native process call identity | async and thread contexts lack a process-owned call and can fall back to off-VM `Node` paths | send, call, reply, registry resolution, and tracing originate as the real pid | Open |
| Registry callbacks | async and thread reject `global` and `via`; fiber uses transient apply | Registry callback runs through process-owned apply, then uses an ordinary process protocol | Open |
| Cancellation | isolated helper may be killed or a native callback result discarded | Active same-process child reaches a terminal before parent resume | Open |
| Local fun lifetime | Dormant logical ErlFunEntry identity and invocation-time CodeServer leases are converged for selected interpreter routes; native apply still uses a transient runner | Generated-only native binding, and the transient native apply route's replacement | Partly closed |
| External Rust scope | `Node` is the off-VM entry and no ordinary reusable process-owned import scope exists | Explicit scope owns one pid and exclusive context | Open |
| Rust-only density | Native-only boundary exists without the BEAM engine | Preserve zero fixed BEAM execution payload per Rust-only process | Continuous gate |

The table records behavior, not blame. Several current paths are coherent for
their explicit isolated or native-only contract. They become bridges only when
used as the ordinary same-process endpoint.

## Dependency map

```text
C1 execution word, heap, roots, canonical Fragment correctness
              |
              v
C3 one resident, mailbox, ingress, RunLease
              |
              v
C5 parent publication and re-entry
              |
              v
interpreter process-owned MFA and fun vertical
              |
              v
cross-home adoption and public activation

5b legacy admission deletion -> interpreter-only runtime

P3 service store + P4 capability-keyed service directory
              |
C1 + completed C3/RunLease + minimum C5
              |
              v
narrow default-off generated execution joins the same vertical
```

C2 Fragment and heap policy optimization runs after correctness and is not a
gate for C3 or the same-pid vertical.

The current prerequisite checkpoint activates none of ADR 0045:

- C1 has completed its private Slice 4 guarded unique attachment, borrowed
  projection, and immediate tuple-and-cons scan. The 5a typed full-scan audit,
  `ProcessHeap` integration, public and mailbox consumers, and retirement
  remain absent.
- C3 has an inactive process-layer exact resolved-route and source-restoration
  foundation. The production scheduler does not publish `Moving` or consume
  its movement capability. Scheduler cutover, `MigrationOverride` deletion,
  resident flight, and wake ownership remain absent.
- C4 has the P2 closed artifact and one store-free prepared-build prerequisite.
  The VM-local service's P3 store and P4 capability-keyed binding directory
  remain absent. Those proofs may proceed while unreachable, but neither is
  production hook adoption or a reason to retain the legacy bridge past 5b.

### C1 and later C2 policy

Arguments, results, exceptions, parked continuations, and mailbox values need
one non-owning execution word and canonical process or Fragment ownership. No
same-pid package may invent a special detached graph, retain `TermRef`, or scan
an arbitrary Rust stack. Slice 5b and C1 close that ownership law; C2 may tune
only already-correct Fragment and heap policy.

Canonical Fragment is the detached transfer owner, while Slice 5b installs
exactly `Heap(ExecutionWord)` as the resident mailbox value. A future native-
payload or attached entry is a later separately selected candidate within that
queue, never a fallback for missing Fragment or heap-copy work.

### C3

The resident, one mailbox, `RunLease`, close, and pinned-attachment protocols
must be production authority before a native parent can park and expose its
mailbox to a BEAM child. C3 does not need to make every attachment movable.
Pinned async, thread, or fiber payload can remain valid when its final-thread
and close rules are exact.

TaskBridge cannot survive C3 as a second message owner. A readiness transport
may remain only when unconsumed entries stay resident and standard
introspection observes them.

### C4

The selected bytecode and interpreter-backed higher-order Fun routes acquire
exact callable-generation authority when dispatch starts. A dormant local fun
retains logical ErlFunEntry identity, not a generation record, and acquires its
lease only at invocation. Current is checked first, including identical-byte
reload; old is consulted only when distinct current does not own the identity.
An external fun resolves current and acquires that record's lease.

This callable lease is code-server-issued call admission, not generation-
lifecycle, service `BindingOpen`, or `CodeBindingLease` authority. The code
server owns generation lifecycle and exact module/literal ownership. Spawn,
`HostOp::ApplyFunNative`, ordinary MFA execution, and generated generation
binding remain outside the selected C1 boundary.

One VM-local `NativeCodeService` owns P3's bounded artifact store and P4's
binding directory. P3 is immutable ownership and deduplication only. P4 lets
the service mint one `BindingOpen` only from an exact code-server capability
after the complete generation transaction. A service `CodeBinding` leases the
code-server literal owner and compatible text; active activations and suspended
continuations own its `CodeBindingLease` values. The service cannot infer or
own generation lifecycle.

P3 and P4 may be proved while unreachable. Slice 5b independently deletes
`LegacyPerHookBindingV1` production admission and makes generated routes
interpreter-only. Later generated adoption does not convert every route. It
opens only ADR 0050's narrow default-off product after C1, completed C3 with
`RunLease`, and minimum C5. Artifact or store miss, native refusal, excluded
route, or abandoned publication falls back to the interpreter under the
callable-generation lease without leaving a partial binding.

### C5

C5 supplies descriptor-verified parent publication, exact roots, typed child
terminal, exception reconstruction, reduction and interrupt ledgers, and
generated or interpreter resume. It generalizes the same-process re-entry
kernel from a Rust helper called by generated BEAM to every eligible native
process home.

C5 cannot open process-owned apply until C1 through C3 provide the exact
storage, resident, and mailbox authorities it consumes and the code path
supplies the exact callable-generation execution lease. Generated adoption
additionally waits for the service binding proof and the minimum C5 packet,
then remains default-off. This keeps the interpreter and feature-off vertical
independent of native artifact availability.

## Sequencing judgment and controls

Do not retrofit same-pid execution onto the old split process and task runtime
solely to obtain an A/B number. Such a retrofit would need temporary mailbox,
root, cancellation, and execution-owner authority which constrains the real
design. It would also compare different semantics if it quietly omitted
receive, signals, GC, or code lifetime.

Retain these labeled controls:

- current isolated helper for explicit isolated-eval cost and behavior;
- ordinary pure-BEAM local calls as the same-process semantic control;
- a real served-process call for the independent-process protocol control;
- the closest pure-Rust computation for conversion and dispatch context; and
- current public imports until the activation gate passes.

When attribution needs a counterfactual with semantic parity, build it inside
the converged kernel. Examples include a no-op parent publication, an
interpreter-only child, a Fragment attach versus heap-copy policy, or a
generated versus interpreter child under the same pid and roots. Label every
control by semantics and do not collapse them into one speed ranking.

## Ordered packages

### R0: select and integrate the contract

- [x] Accept ADR 0045 without claiming production adoption.
- [x] Add the normative process design and this self-expanding plan.
- [x] Amend ADR 0029's import endpoint and clarify ADR 0043's resident-kind
  model.
- [x] Amend the runtime authority, statepoint, ingress, scheduler-row, and
  active architecture docs without changing public current-behavior guides.
- [x] Complete an independent fresh-eyes review of the staged contract packet.

### R1: freeze semantic fixtures and load-agnostic observation

This package can proceed while C1 through C4 implementation continues because
it changes no execution authority.

Each item has two halves that must stay together: a pinned-OTP fixture stating
the CONTRACT, and a DREAM-side test recording CURRENT behaviour with the
selected endpoint named in its doc comment. A DREAM-side test that asserted the
endpoint would be red for the wrong reason and would hide the mismatch instead
of pinning it.

- [x] Add pinned-OTP fixtures for native pid versus BEAM `self()`, Rust-to-BEAM
  and BEAM-to-Rust mailbox visibility, dictionary retention, and exception
  identity. Priority message reception is covered too, since it is the case
  where "one logical queue" is least obvious.
- [x] Add received local and external fun fixtures for applying pid, captured
  creator, arity, reload, soft purge, hard purge, missing code, distribution,
  and stacktrace.
  - In-process: applying pid and higher-order provenance (a fun created in
    another process runs as the receiver), captured creator including OTP 27+'s
    normalisation to the local init process, arity and `badarity`, reload,
    soft purge refusal and `check_process_code/2`, hard purge terminals,
    missing code, and the two stale-fun edges (`badfun` when another
    generation is current, `undef` when none is). Stacktrace shape is covered
    by the exception fixture.
  - Distribution: a two-node topology on a private epmd, one constant OTP peer
    holding generation 1 for the life of the run while the node under test
    moves to generation 2, so the two nodes disagree about what the module
    means. A received LOCAL fun runs the receiver's copy of the generation
    that defined it; a local fun whose generation the receiver has never
    loaded is refused with `badfun` rather than re-resolved against the
    generation the receiver does hold; and an external `fun M:F/A` invoked
    while the generations disagree returns the PEER's number, which is the
    control proving the call really crossed the wire. DREAM matches pinned OTP
    on every one of those.
  - `erlang:fun_info(Fun, pid)` reproduced the registered dead-`<0.0.0>` row
    exactly as expected, and only on the side DREAM answers: read on the OTP
    peer the value is the peer's own live `init` in both runs, because the
    creator is not a property of the fun and does not travel. Read on the node
    under test for a peer-created fun, OTP names its live `init` and DREAM
    names a dead pid. Asserted as a recorded divergence, so closing it fails
    the test.
- [x] Add one application-shaped mixed Rust loop and one yielding or receiving
  target. Keep source and committed `.beam` provenance together.
- [x] Define counter reset, readiness, terminal snapshot, aggregation, and
  saturation rules before adding production counters. See
  [convergence counter rules](../design/process/convergence-counter-rules.md).
  No production counter is added by this package.
- [x] Add current isolated-helper, served-process, pure-BEAM, and pure-Rust
  controls with semantic labels.
- [x] Record the cross-home public compile shapes as unresolved fixtures. Do
  not bless placeholder method names as API.

#### R1 artifacts

| Artifact | Location |
| --- | --- |
| Pinned-OTP contract fixtures | `crates/dreamvm-test-fixtures/sources/convergence_*.erl` |
| Contract differential | `crates/dreamvm/tests/convergence_semantics_diff.rs` |
| Code-lifetime differential | `crates/dreamvm-cli/tests/dream_fun_generation_lifecycle_diff.rs` |
| Cross-node fun differential | `crates/dreamvm-cli/tests/dream_dist_fun_generation_diff.rs` |
| DREAM current behaviour, controls, mixed loop | `crates/dreamvm-host-runtime/tests/convergence_current_behaviour.rs` |
| Cross-home compile shapes | `crates/dreamvm-host-runtime/tests/convergence_cross_home_shapes.rs` |
| Counter rules | `docs/design/process/convergence-counter-rules.md` |

The pinned fixtures exposed several divergences recorded in the parity
register. Local-fun invocation and purge are now closed for the selected
interpreter routes: admission uses current-first logical identity and purge
closes old entry before CPC. Other recorded divergences include
`erlang:fun_info(Fun, pid)` reporting a dead `<0.0.0>` rather than the live
init process, `erlang:apply/3`'s `badarg` omitting OTP's
`{erlang, apply, [M, F, A]}` stacktrace frame, and
`process_info(P, priority_messages)` staying `false` after a priority alias is
created. The register rows carry their measurement and closing conditions.

### R2: converge mailbox and process-local authority under C3

- [x] Implement ADR 0045's selected resident matrix for post-seat pending
  plans, taskless state, a lazy real BEAM task, and active Rust-host and fiber
  attachments. Prove there is one
  lifecycle, mailbox, runnable token, and `RunLease`. Keep generated and JIT
  continuations in the BEAM task; a later standalone owner needs a real
  consumer and fresh concrete root, lifecycle, generation, and density
  evidence.
- [ ] Replace TaskBridge message ownership with a resident receive operation or
  reversible cursor. An external channel may carry readiness only.
- [ ] Make standard `process_info`, Rust summaries, pending limits, tracing,
  close, and memory accounting observe one logical queue.
- [ ] Inventory every process-local field and name one resident authority.
  Remove caches or bind them to an exact synchronization generation.
- [ ] Preserve receive order, priority messages, save position, markers,
  timeout, signal conversion, and close while Rust and BEAM alternate.
- [ ] Cover async and thread channel close, fiber final-thread drop, service
  serialization, migration refusal, and VM teardown.
- [ ] Delete the second mailbox and pending-authority bridges before marking
  this package complete.

### R3: implement exact process-owned apply admission

- [ ] Define one exact-pid effect carrying VM, pid, directory generation,
  target, arguments, exception edge, process-owned parent continuation, and completion
  terminal.
- [ ] Admit it through P07a and the resident owner, not through unscoped
  `HostOp::Eval` or a numeric scheduler home.
- [ ] Publish arguments and parent roots with no heap borrow, `TermRef`, raw
  stack root, or live `RunLease` borrow crossing the handoff.
- [ ] Dispatch the child under the same resident and ordinary scheduler
  protocol. Charge reductions and preserve signals, tracing, purge, GC, yield,
  receive, and migration eligibility.
- [ ] Make return, caught exception, uncaught exception, cancellation, process
  exit, and VM stop consume exactly one child and parent terminal.
- [ ] Keep explicit isolated eval on its existing helper control throughout
  this package.

### R4: complete the first same-pid MFA vertical

The first supported home is selected only after the R2 resident and R3 root
packet compare the eligible attachment mechanics. The gate records why its
choice provides the shortest complete proof, not merely the easiest demo.

- [ ] Select the first home from fiber, async, thread, service, or an existing
  process-owned Rust callback. Record root, pinning, cancellation, and resume
  evidence for each candidate.
- [ ] Prove `self()`, both mailbox directions, dictionary persistence, normal
  return, caught raise, uncaught failure, yield, receive, forced moving GC,
  tracing takeover, and process exit as one pid.
- [ ] Prove no helper pid admission, runnable publication, mailbox, or cleanup
  occurs for process-owned apply.
- [ ] Exercise interpreter child execution first. Generated child execution
  uses the same parent continuation only after C5 certification.
- [ ] Compare complete fixed work with the labeled controls through structural
  and hardware counters. Do not require a quiet host for iteration.

### R5: complete fun and nested-generation semantics

- [x] Retain local-fun VM, arity, module, closure, and logical ErlFunEntry
  identity while dormant. A fun term never owns `Arc<TextArtifact>`; dormant
  clone and drop pin neither callable-generation nor native binding leases.
  Its module digest is a logical identity component: two byte-identical
  generations share one `ErlFunEntry`, so current deliberately wins at
  invocation. The exact
  `(code server, ordinal)` identity the registry mints per generation is
  lifecycle authority, not something the fun value carries.
- [x] Acquire an exact callable-generation execution lease at each selected
  bytecode, apply/2, higher-order, and interpreter-backed callback invocation.
  The CodeServer checks current first and old only when distinct current does
  not own the logical identity. Structural active, return, catch, and
  higher-order holders retain the lease across suspension. `PurgePending`
  blocks new old entry before CPC; hard purge claims `PurgeKilling`, and an
  abandoned claim stays `PurgeRetiring` until leases drain. Generated binding,
  spawn(Fun), and `HostOp::ApplyFunNative` remain separate work.
- [ ] For the narrow later generated product only, ask the service to mint one
  `BindingOpen` from the exact code-server capability when publication is
  needed. Make each active activation or suspended continuation own its
  `CodeBindingLease`. Fall back to the interpreter on an excluded route,
  artifact or store miss, native refusal, or abandoned publication without
  leaving a partial native binding.
- [x] Resolve external funs through the latest exported generation at
  invocation. An external fun demands the current generation, so a candidate the
  code server has demoted to old code is refused and the current generation
  admits the call.
- [ ] Prove BEAM to Rust to BEAM nesting with parent and child GC, yield,
  migration, exception, tracing, reload, purge, and stacktrace.
- [ ] Prove cross-VM rejection and distributed fun behavior against pinned OTP.
- [ ] Delete transient native MFA and fun apply routes only after every
  process-owned caller has an exact replacement and explicit off-VM users have
  a labeled isolated route.

### R6: adopt every native home and adjacent process operation

- [ ] Async task: exclusive call future, process-owned parent continuation, one mailbox, coherent
  owner-drop cancellation.
- [ ] OS thread: admitted blocking park, pinned attachment, final-thread
  cleanup, no stack roots.
- [ ] Fiber: replace transient `Desire::Eval`, retain home-thread poll and drop,
  support child suspension.
- [ ] Typed and raw service: keep callback serialization while the child is
  active and define the suspending callback action.
- [ ] BEAM-task native and BIF re-entry: keep the continuation in the real task,
  publish general parents before arbitrary child execution, and retain a proven
  leaf optimization only as policy.
- [ ] External Rust scope: own one pid and exclusive context with exact panic,
  cancellation, return, VM-stop, and drop terminals.
- [ ] Give every live home process-owned call and registry resolution so
  caller identity never falls back to an off-VM `Node` path.
- [ ] Close group-leader inheritance, supervision ancestry, initial call,
  current function, dictionary, crash reporting, and restart evidence.
- [ ] Keep Rust-only processes free of fixed BEAM execution state.

### R7: optimize and establish retained performance

- [ ] Attribute cold setup, warm handoff, target execution, conversion,
  scheduling, GC, and retained-state work independently.
- [ ] Remove redundant helper lifecycle, process admission, alias, scheduling,
  and cleanup work only where process-owned semantics no longer require it.
- [ ] Run contention and fairness packets. A single-process latency win cannot
  hide scheduler starvation or unbounded host ingress.
- [ ] Run 10K and 100K Rust-only, initialized-mixed, idle-mixed, receiving, and
  mailbox-bearing process density packets.
- [ ] After canonical Fragment and one-mailbox adoption, run the
  canonical-Fragment versus native-payload tournament if Rust-to-Rust message
  evidence still justifies it.
- [ ] Bank several meaningful improvements before a quiet-host baseline. Use
  counters and hardware instructions for ordinary iteration.

### R8: activate public behavior and delete superseded bridges

- [ ] Close the exclusive process-context, external scope, caught versus
  uncaught exception, service action, cancellation, and isolated-eval naming
  gates.
- [ ] Change generated imports and process-home APIs in one coherent pre-1.0
  activation series.
- [ ] Update guides, references, examples, rustdoc, crate scopes, acceptance,
  performance guidance, and known issues in the same series.
- [ ] Preserve explicit isolated eval and process calls as distinct documented
  operations.
- [ ] Delete every bridge whose replacement matrix is complete.
- [ ] Follow the [working loop](../process/loop.md) for checkpoint and
  integrated-candidate validation. Establish the quiet-host baseline only
  after the retained changes make it meaningful.

## Cross-home acceptance matrix

Each cell advances from `current`, to `proof`, to `production`, to `public`.
No home is called complete because another home uses the same internal enum.

| Home | Current invocation | Same-pid target | Required suspension proof | Activation state |
| --- | --- | --- | --- | --- |
| Async task | Captured `Node::eval` or native callback helper | Park exclusive future owner | no concurrent poll, exact owner-drop terminal, one mailbox | Current only |
| OS thread | Blocking isolated eval or native callback helper | Park admitted thread | pinned attachment, final-thread cleanup, no stack root | Current only |
| Fiber | `Desire::Eval` transient process | Park fiber attachment | home-thread poll/drop, owned retained values, child yield | Current only |
| Typed service | Captured off-VM or callback path | Park serialized callback | no second callback, exact state and reply continuation | Current only |
| Raw service | Captured off-VM or callback path | Park serialized callback | open mailbox and unmatched-message behavior | Current only |
| Scheduler native specialist | Internal direct or callback-specific paths | Publish one process parent | exact roots, effects, reductions, general child exit | Current only |
| BIF or Rust callback entered by BEAM | Non-suspending inline or transient callback path | Preserve original BEAM pid | unwind parent before general re-entry | Partial current identity, re-entry open |
| External Rust scope | No reusable ordinary process-owned import scope | Create and own one pid | exclusive context, panic, cancellation, VM scope | Missing |
| Off-VM `Node` | Fresh isolated helper | Remains isolated | helper kill, timeout, completion cleanup | Retained control |
| Rust-only process | BEAM unavailable | Typed unavailable | zero fixed BEAM payload | Retained boundary |

For every production home, acceptance covers self identity, send, call,
receive, MFA apply, fun apply, registry resolution, links, monitors, timers,
flags, exception, panic, cancellation, tracing, reload, shutdown, and
introspection. An intentionally unavailable cell is documented with its exact
reason.

## Semantic evidence matrix

Status values are: `Missing` (no evidence), `Contract pinned` (the pinned-OTP
fixture exists and DREAM's current behaviour is recorded against it), and
`Passing` (DREAM meets the contract). `Contract pinned` is the R1 outcome; only
an implementation package moves a row to `Passing`.

| Evidence | Independent authority | Required observation | Status |
| --- | --- | --- | --- |
| Applying identity | Pinned OTP and real `.beam` fixture | Rust pid equals imported `self()` | Contract pinned. `convergence_apply_identity` proves it for pure BEAM including a fun received from another process; `fiber_eval_target_reports_the_transient_helpers_pid_not_the_fibers` records that a native apply currently reports a transient helper's pid |
| Mailbox Rust to BEAM | Pinned OTP ordering | Message sent to `P` is received by child without requeue | Contract pinned. `convergence_apply_mailbox` pins visibility, FIFO and `message_queue_len`; `fiber_eval_target_sees_a_separate_mailbox_in_both_directions` records that a queued message stays in the native queue and the applied target sees an empty one |
| Mailbox BEAM to Rust | Pinned OTP ordering | Child self-send remains next eligible Rust receive | Contract pinned. Same fixture pins the self-send; the same test records that it never reaches the native process |
| Selective receive and priority | Pinned OTP differential | Save position, markers, signals, and priority survive mode switches | Contract pinned. `convergence_apply_mailbox` pins save position across an apply, FIFO across the boundary, and an apply inside a receive body; `convergence_priority_messages` pins the two-sided opt-in rule, queue jumping, selective-receive preference and deactivation, all of which DREAM already matches apart from one registered `process_info` item. Signal conversion during a mode switch is not covered and stays open |
| Dictionary and flags | Pinned OTP differential | state persists and native caches cannot become stale | Contract pinned. `convergence_apply_pdict` pins read-through, retention, `erase`, `get_keys`, `process_info(dictionary)` and `trap_exit` across the boundary; `fiber_eval_does_not_retain_process_dictionary_across_applies` records that a native apply retains nothing |
| Links, monitors, aliases, timers | Pinned OTP differential | effects and failures retain `P` identity | Missing |
| Observability | Trace and `process_info` oracle | one queue, status, current function, stack, dictionary, and memory | Partial. One-queue `message_queue_len` and `process_info(dictionary)` are pinned; status, current function, stack, memory and the trace oracle are missing |
| Exception and panic | Independent interpreter plus OTP | caught and uncaught edges, one lifecycle terminal | Contract pinned. `convergence_apply_exception` pins class, reason, `catch` shape, structural apply failures, `raise/3`, and the decisive `caller_frame_present` observation, with one registered `apply/3` frame divergence; `fiber_eval_forwards_a_raise_as_a_value_without_unwinding_the_fiber` records that a native apply forwards a raise as a value instead |
| Cancellation | Fault injection and Loom | no active orphan child and no double parent resume | Missing |
| Local fun | OTP reload and purge oracle | logical `ErlFunEntry` identity, exact selected-route execution lease, generated-only native binding, stale after purge, applying pid | Contract pinned. `convergence_fun_identity`, `convergence_fun_lifecycle`, and `dream_fun_generation_lifecycle_diff` pin identity, arity, reload, purge terminals, `erlang:apply/2`, and both stale-fun edges. A dormant fun carries logical entry identity but no generation owner. At invocation the code server chooses current first, including an identical-byte reload, and consults old only when a distinct current does not own that entry. The bytecode, `apply/2`, higher-order, and interpreter-backed callback routes retain the admitted record in structural execution holders across suspension. `PurgePending` closes old admission before CPC, while hard purge claims `PurgeKilling` and an abandoned claim remains `PurgeRetiring` until live leases drain. `spawn(Fun)`, `HostOp::ApplyFunNative`, generated binding, and universal MFA leasing remain outside this cut. `convergence_fun_dist` pins the cross-node behavior. |
| External fun | OTP reload oracle | latest exported callable generation and execution lease at call, generated-only native binding | Contract pinned and matching: latest-generation resolution, `undef` on missing code, and creation against an unloaded module all agree with pinned OTP. The execution lease now demands the CURRENT generation, which also closed a caller whose home module named the superseded one. `convergence_fun_dist` adds the cross-node reading, where the latest generation that matters is the RECEIVER's |
| Nested re-entry | Independent interpreter plus OTP | parent and child survive GC, yield, migration, raise, takeover | Missing. The yielding, collecting and receiving targets exist in `convergence_mixed_target`; nesting BEAM to Rust to BEAM needs a native re-entry path first |
| Supervision and registry | OTP application fixtures | caller, ancestry, group leader, restart, registry callback parity | Missing. `convergence_apply_identity` pins group-leader stability across a pure-BEAM apply, which is one row of it |
| Pure-BEAM compatibility | Pinned OTP differential | no behavior changes for ordinary BEAM inputs | Continuous |

## Performance evidence matrix

| Workload | Required variants | Primary load-tolerant evidence | Quiet-host role |
| --- | --- | --- | --- |
| Small repeated MFA | process-owned, isolated helper, pure BEAM, pure Rust | instructions, helper and handoff counters, allocations | baseline after retained win |
| Cold first process-owned call | first attach and warm repeat | setup events, mapped and retained bytes, instructions | final cold latency |
| Yielding or receiving apply | process-owned and isolated | reductions, parks, wakes, statepoints, queue transitions | tail latency after correctness |
| Received local fun | transfer once, repeated invoke | Fragment work, callable-generation leases, service `BindingOpen` values from exact code-server capabilities, native binding leases, and child terminals | final latency |
| External fun reload | old and latest targets | current-generation lease and dispatch counters, generated-only native binding counters | none required |
| Nested BEAM to Rust to BEAM | interpreter and certified generated child | statepoints, spills, roots, resumes | final latency |
| Real served-process call | mailbox protocol control | sends, aliases, receives, reductions | comparative baseline |
| Contended mixed processes | each supported home | fairness, reductions, run leases, ingress backlog | final throughput |
| Native P1 to P2 messages | small, deep, shared binary/resource | encode, Fragment, attach/copy, decode, scheduling | later tournament only |
| Cross-mode mailbox and forwarding | tracing, inspection, BEAM switch, remote target | canonical fallback and queue counters | none required |

Fixed logical work, executable identity, runtime topology, reset, readiness,
terminal snapshot, and aggregation are declared before samples. A wall-time
result without counter conservation cannot select an authority change.

## Counters and conservation

Counters are feature-gated, saturating, and load-agnostic. Saturation is sticky
and makes every dependent equation and packet explicitly inconclusive.
Ordinary production builds show that disabled observation adds no material
common-path work. The reset, readiness, terminal-snapshot, aggregation and
saturation rules these counters must obey are normative in
[convergence counter rules](../design/process/convergence-counter-rules.md) and
were declared before any counter was added.

Minimum counters:

- process-owned apply attempts, rejected-before-publication, and published
  parents;
- child dispatch by interpreter, AOT, JIT, MFA, local fun, and external fun;
- child return, raised-to-parent, parent unwind, process terminal, and invalid
  duplicate terminal;
- parent publication words, roots, Fragments, callable-generation leases,
  generated native binding leases, and resume reconstruction;
- helper process admission, activation, schedule, and cleanup by operation
  class;
- mailbox admission, Rust receive, BEAM receive, selective skip, close discard,
  live pending, mode switch, and reconciliation attempt;
- run-lease acquisition, release, park, wake, transfer, migration refusal, and
  pinned attachment;
- statepoint, forced collection, root rewrite, yield, receive, interrupt,
  tracing takeover, and deopt;
- local-fun generation validation, callable-generation lease acquisition,
  release, and live count, stale generation, and external latest resolution;
- P4 binding-open request, refusal, mint, successful publication, abandonment,
  and live count, plus native binding-lease acquisition, release, and live
  count;
- host-effect accepted, applied, cancelled, process-terminal, and outstanding;
  and
- bytes for resident, native attachment, BEAM lazy state, heap, Fragment,
  spill, continuation, code binding, and external manifest.

Required identities include:

```text
apply_attempts
  = rejected_before_publication + parent_published

parent_published
  = child_returned + child_raised_to_parent + parent_unwound
    + process_terminal

mailbox_accepted
  = rust_received + beam_received + close_discarded + live_pending

p4_binding_open_requests
  = p4_binding_open_refused + p4_binding_open_minted

p4_binding_open_minted
  = p4_binding_open_published + p4_binding_open_abandoned
    + live_p4_binding_opens

native_binding_lease_acquired
  = native_binding_lease_released + live_native_binding_leases

callable_generation_lease_acquired
  = callable_generation_lease_released
    + live_callable_generation_leases

host_effect_accepted
  = host_effect_applied + host_effect_cancelled
    + host_effect_process_terminal + host_effect_outstanding
```

Every category is mutually exclusive at the terminal snapshot. A process-owned
apply must report zero helper-process admission and activation. Cold lazy state
setup is counted separately and cannot be renamed as a helper.

## Memory and density gate

The memory packet separates requested payload, resident core, directory and
arrival, queue, heap, Fragment and manifest, native attachment, parent continuation,
BEAM lazy state, running bank, compact spill, code binding, allocator capacity,
and OS totals. Shared code and artifacts use proportional set size.

Required populations include:

- 10K and 100K idle Rust-only processes which never enter BEAM;
- 10K and 100K mixed processes after one small call and after cold storage
  compaction;
- sleeping, runnable, receiving, mailbox-bearing, linked, monitored, and
  supervised mixed processes;
- representative async, thread where safe at its pool bound, fiber, and service
  populations; and
- post-peak shrink after transient child heap and continuation pressure.

Rust-only processes must report zero fixed BEAM heap, register bank, spill,
parent continuation, and binding payload. A lazy mixed attachment may be
performance-neutral and still win when it enables the one-process design, but
its density slope must be explicit and bounded.

## Bridge deletion ledger

| Bridge | Current purpose | Delete or narrow only after |
| --- | --- | --- |
| `spawn_apply_trampoline` for ordinary imports | Real isolated execution and completion | process-owned MFA is active for live contexts; retain only explicit isolated and genuinely separate internal users |
| `Desire::Eval` transient route | Fiber waits for helper | fiber parent publication and same-resident child pass |
| `ApplyMfaNative` and `ApplyFunNative` transient route | Native callback result through one-shot | exact process callers use process-owned apply; explicit off-VM users have a labeled route |
| `TaskBridge` message channel | Async and thread mailbox delivery | one resident queue and cursor serve Rust receive and BEAM receive |
| `PendingMessageTracker` as split visibility | Count channel-forwarded messages | standard and Rust introspection observe one queue; retain only if it measures, not owns, work |
| Native `trap_exit` and kernel-mask caches | Fast native reads | one resident authority plus exact generation synchronization or direct effect exists |
| Off-VM `Node` used from a native process | Missing process-owned call and registry capability | each home has exact-pid operations; keep `Node` for VM and off-VM work |
| Split dictionary and current-function presentation | Interpreter-only execution state | resident process-local state and mode-aware inspection pass |
| Callback receiver-drop result discard | Safe with separate helper | same-process cancellation has an exact child terminal |
| `LegacyPerHookBindingV1` | Current pre-5b executable text and binding bridge | Slice 5b deletes every production admission and invocation route, leaving only stale-tag rejection. The later narrow service product is a new default-off authority, not a conversion of every route |

Bridge deletion is functional. Renaming a channel, route, or registry while it
retains the same second authority does not close a row.

## Findings and reprioritization queue

Append new rows at discovery time. Rank `Critical` when identity, ordering,
root safety, or lifecycle can be wrong; `High` when a structural bridge blocks
the first vertical or creates order-of-magnitude work; `Medium` for cross-home
parity or material retained memory; and `Later` for optional representation or
DX work after activation.

| Priority | Finding | Evidence needed or owner | Disposition |
| --- | --- | --- | --- |
| Critical | TaskBridge can hide forwarded messages from BEAM receive and standard `message_queue_len` | R2 one-mailbox fixture and inspection differential | Open |
| Critical | Dropped callback reply is not a same-process cancellation terminal | R3 fault and cancellation matrix | Open |
| Critical | Parked Rust roots cannot be inferred from arbitrary future, thread, or fiber stacks | Slice 5b and C1 root types plus the C5 parent verifier | Open |
| Critical | `code:purge/1` aborts the VM when a process lingers in the purged generation | R1 pinned the OTP contract (lingerer killed, dormant holders survive); `dream_fun_generation_lifecycle_diff::hard_purge_contract_matches_pinned_otp` now matches every row of it | Closed |
| High | Resident kind alone does not encode active BEAM with parked Rust parent | R2 representation and invalid-state proof | Open |
| High | Native process calls and registry callbacks can lose caller identity through `Node` | R6 process-call and registry matrix | Open |
| High | A dormant local fun loses logical identity across reload or purge | R1 pins the OTP contract. Local-fun dispatch resolves the logical `ErlFunEntry` identity current first, including an identical-byte reload, and consults old only when a distinct current does not own that entry. `dream_fun_generation_lifecycle_diff` compares both halves row for row. | Closed for the selected bytecode and interpreter-backed routes. The dormant value carries no generation owner; invocation acquires the exact code-server record. `spawn(Fun)`, `HostOp::ApplyFunNative`, generated binding, and universal MFA leasing remain excluded. |
| High | P3 cannot activate a native hook and can double compile or map if wired early | P3 request bounds, 5b interpreter-only proof, and later ADR 0050 service admission | Open |
| Medium | Process dictionary and current-function truth are split by active engine | R2 state inventory and observability matrix | Open |
| Medium | Native context caches can become stale after BEAM mutation | R2 generation or cache deletion proof | Open |
| Medium | Group leader and supervision ancestry need complete cross-home evidence | R6 OTP application fixtures | Open |
| Medium | Arbitrary native work and host effects remain outside BEAM reduction preemption | bounded admission and fairness packet | Open |
| Later | Native payload retention may avoid encode and decode for compatible local Rust peers | post-R7 Fragment versus payload tournament | Deferred by gate |
| Later | Restricted local execution realm may need process-shaped private authority | separate trust and realm design | Outside first vertical |

Reprioritize after every retained packet. A lower-priority item moves ahead when
it becomes a dependency for an active package. A benchmark delta alone cannot
move an item ahead of a correctness or authority blocker.

## Documentation and ADR effects

Contract package:

- ADR 0045 amends ADR 0029 and clarifies ADR 0043.
- The runtime authority, native statepoint, process ingress, scheduler row, and
  runtime architecture plan name the selected target and current bridges.
- Maintainer plan indexes and the v0.8 interop backlog put this program first.

Implementation packages update the relevant crate scope and design in the same
functional commit. Public behavior remains unchanged until R8. R8 updates at
least:

- the calling-BEAM guide;
- imports, process homes, lifecycle, and performance references;
- generated import and process-scope rustdoc;
- examples and the Rust interop acceptance scenario;
- known issues and SDK surface inventory; and
- release notes when the public milestone is prepared.

Current-behavior statements remain truthful until activation. Internal docs
must label selected endpoint separately so a helper path is not mistaken for
the final architecture.

## Stop and revision gates

Stop a package when it:

- creates a companion pid or claims same-process semantics through one;
- retains TaskBridge or another channel as a second mailbox authority;
- allows a heap borrow, `TermRef`, raw execution pointer, or arbitrary Rust
  stack root to cross a handoff;
- resumes a parent while its child remains active or terminalizes twice;
- bypasses reductions, signals, tracing, purge, GC, or scheduler fairness;
- infers process context from an OS thread or cloneable ambient handle;
- adds fixed BEAM execution state to Rust-only processes;
- makes native payload retention a prerequisite for canonical Fragment;
- activates P3 as an executable hook, double-compiles or double-maps beside the
  current legacy hook before 5b, uses placeholder runtime identity, or admits
  only after actual build size is known;
- adds a permanent dual authority or compatibility bridge;
- improves one micro-row while regressing application work or process density
  materially; or
- cannot produce exact semantic and counter conservation evidence.

Revise rather than automatically reject a performance-neutral change that
removes an authority split, improves safety or clarity, or enables a retained
downstream design. Name the consumer and deletion gate. If evidence disproves a
semantic premise, amend ADR 0045 rather than silently routing around it.

## Completion gate

The program completes only when:

1. ordinary MFA and fun invocation from every supported live native process
   home runs as that same pid;
2. one mailbox, resident, lifecycle, process-local state authority, and
   `RunLease` cover Rust and BEAM alternation;
3. roots, statepoints, code generations, effects, cancellation, and terminals
   pass independent interpreter and pinned OTP evidence;
4. explicit isolated eval and real process calls remain distinct and
   documented;
5. the helper, TaskBridge, split-state, off-VM caller, and code-lifetime bridges
   are deleted or narrowed to their truthful retained use;
6. structural counters conserve, helper admission is zero for process-owned
   apply, and application-shaped performance is retained;
7. 10K and 100K density gates pass without fixed BEAM payload on Rust-only
   processes;
8. every supported home passes the acceptance matrix; and
9. public APIs, guides, references, examples, rustdoc, acceptance, and the
   integrated verification checkpoint describe the activated behavior.
