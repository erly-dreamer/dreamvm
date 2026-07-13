# B1: on-demand `net_kernel:start([Name, shortnames])`

Status: LANDED 2026-06-26 (inline-duplication variant; differential test
`crates/dreamvm-cli/tests/dream_net_kernel_start_diff.rs`). Two design claims
below were WRONG and corrected at implementation time -- see the addendum
immediately after this paragraph; the backlog entry tracks the residual
follow-ups (DRY extraction, boot-`-eval`-direct, `node/1` of pre-start pids).

> **Update (boot-`-eval`-direct residual CLOSED):** a `net_kernel:start/1,2`
> issued DIRECTLY from the synchronous boot-eval expression (`-eval`/`-s`/`-run`/
> escript) -- where it traps the boot driver itself, before
> `drive_scheduler_until_signal` exists -- no longer hangs. `BootExecutor` now
> carries an optional `BootIdleHook` (`dreamvm-sched`,
> `controllers/boot_executor.rs`); the non-daemon `dreamvm erl` path
> (`run_erl_shim_inner`) supplies a hook that, on each run-queue drain, drains the
> `net_kernel:start` request queue and brings distribution up via
> `bring_up_on_demand_dist` wrapped in `tokio::task::block_in_place` +
> `handle.block_on` (the boot pump runs on the `runtime.block_on(run_node)`
> thread, where a bare `handle.block_on` would runtime-panic; `block_in_place`
> hands the worker back to the pool so the IO driver keeps ticking for the bounded
> bring-up). The `OnDemandDist` is handed back through the shim chain into
> `drive_scheduler_until_signal` so a non-halting `-noshell` node keeps
> distribution alive (verified: an OTP peer pings the persistent DREAM node). The
> on-demand bring-up now also honours the configured `-setcookie`/`ERL_COOKIE`/
> `dream.toml` cookie (seeded into the cookie store before the shim runs;
> `get_default_cookie_for` reads it from the scheduler's `Arc<VmRegistries>` on
> the boot-pump thread, where the thread-current VM is unreliable) -- without it a
> cookie-protected cross-node ping returned `pang`. New differential cases
> `net_kernel_start_from_boot_eval_directly_matches_otp` and
> `net_kernel_start_from_boot_eval_pings_otp_peer` (the latter pings a real OTP
> peer). The daemon serve loop (`run_until_signal`) is byte-untouched; the hook is
> inert (`None`) for in-process boots.

> **Update (local multi-VM ownership):** pending starts are held by a typed
> `NetKernelStartQueue` in each VM's `VmRegistries`. The interpreter enqueues
> only through the currently installed VM; there is deliberately no off-slot
> fallback queue. Both the boot idle hook and the non-distributed drive loop
> capture that scheduler's queue explicitly. This keeps requests and oneshot
> replies attached to the exact local VM even when two VMs have colliding
> `nonode@nohost` pid spaces.

> **Addendum (what actually landed vs the design):**
> 1. **Wall 2 was NOT fully dissolved.** The design claimed `erlang:node/0`
>    reads `VmRegistries.live_node` and that the daemon runs with `pid_gen` at
>    `nonode@nohost`. BOTH are false: `node/0` reads `ProcessTable::local_node()`
>    -> `pid_gen.node()`, and the daemon sets `pid_gen` to the node name via
>    `Scheduler::with_node`. The fix kept the design's INTENT (node/0 reflects the
>    live name without a ~70-site `local_node()` ripple) by making `bif_node_0`
>    prefer the seeded `live_node`, falling back to `pid_gen`. The daemon path is a
>    no-op (both agree); only the on-demand path differs. `pid_gen` still stays
>    `nonode@nohost` on-demand so existing local pids keep `home_is_local`
>    locality -- but that means `node(self())`/`node(LocalPid)` of a PRE-start pid
>    still returns `nonode@nohost` (a residual divergence; needs a pid-retag).
> 2. **The eval runs in `BootExecutor`, not the drive loop.** A `-eval`/escript/
>    `-s` boot expression runs in `BootExecutor::drive_until_exit`, INSIDE
>    `runtime.block_on(run_node)`, so the on-demand bring-up (its own `block_on`)
>    cannot be driven from the boot-eval expression itself -- it traps and hangs.
>    It works from any process the eval SPAWNS and from application/shell code
>    (all run later in `drive_scheduler_until_signal`, where the activation drain
>    + `block_on` bring-up live). The differential test uses the spawn shape.

Authority for the implementation. The one remaining known v0.6 OTP-parity item:
`net_kernel:start([Name, shortnames])` / `start(Name, #{name_domain=>shortnames})`
must bring up DREAM's OWN distribution listener on-demand from a live scheduler
and return `{ok, Pid}` matching OTP. Today it crashes `{error, eafnosupport}` via
the deliberate `prim_inet:open` stub (the BEAM-native programmatic dist-start
path; the daemon multi-node headline already works, bypassing prim_inet).

## Headline: both "walls" from the reverted impl-attempt DISSOLVE into reuse

The 2026-06-26 impl-attempt called B1 a tower with two walls. Both are gone:

- **Wall 1 (interp yield-boundary) -- needs no new primitive.** The existing TRAP
  path IS the "yield + resume on a result cell" mechanism. `bif_trap_step(future,
  is_tail)` (`dreamvm-interp/src/lib.rs:~15221`) returns
  `Err(InterpError::Trapped { resume_ip: ip+1, future })` straight from a
  `dispatch_instr` BIF arm; it flows out the loop's terminal `Err` arm (flushes
  `fcalls` + saves `dispatch_module`), the scheduler Trapped arm
  (`dreamvm-sched/src/run_loop/mod.rs:~2471`) parks `TrapWaiting` + sets
  `ip=resume_ip`, and `resume_completed_traps` (`drain.rs:~3128`) polls the future
  each slot and on `Ready(Ok(v))` writes `v -> x_regs[0]` + wakes at `resume_ip`.
  `has_pending_traps()` keeps the idle park awake (`mod.rs:~3170`). The earlier
  attempt looked at `InterpError::Yielded` (raised only in `run()`'s reduction
  check at `lib.rs:~8836` where loop-locals are flushed first -- unreachable from
  an intercept); that was the wrong mechanism. The trap path is the right one and
  ships today.

- **Wall 2 (`local_node()` owned-return ripple across ~10 prod + ~60 test sites)
  -- NOT NEEDED AT ALL.** Proven by the daemon (production multi-node) running
  full distribution with `PidGenerator::node()` permanently `nonode@nohost` /
  creation 0. There are two independent node-identity surfaces:
  - BIF-observable (`erlang:node/0` via `local_node_atom()` ->
    `VmRegistries.live_node: RwLock<Option<Atom>>`; `is_alive/0` via an
    `AtomicBool`; `system_info(creation)` via `AtomicU32`) -- ALL already
    runtime-mutable via `seed_live_node` / `seed_node_alive` / `seed_node_creation`
    (`dreamvm-*/src/lifecycle.rs:~738/709/775`).
  - Locality-compare (`ProcessTable::local_node()` `table.rs:~2100` ->
    `PidGenerator::node()` `pid_gen.rs:~94`) -- stays `nonode@nohost`; wire
    correctness comes from `LocalNodeIdentity::resolve`
    (`dreamvm-distribution/src/local_identity.rs:~109`) rewriting node-name +
    creation for locally-minted pids/ports/refs at the SEND boundary, and
    `normalize_target_pid` (`table.rs:~2104`) stripping it on inbound round-trip.
  So B1 re-stamps ONLY the BIF-observable surface (the daemon's exact sequence),
  and the `pid_gen` node stays `nonode@nohost` like production. The ~70-site
  refactor is avoided. (And `Atom` is `Arc<str>` cheap-clone -- one atomic
  increment, `erly-symbols/src/atom.rs:7-21` -- so even if it WERE taken it would
  be a mechanical signature change, not a perf concern. It is not taken.)

Net new work: a trap-based intercept arm + a `None`-guarded activation branch in
the non-daemon drive loop + a `serve_dist_step` extraction. One focused session.

## 1. The intercept (Lane A -- gate-independent)

In `try_intercept_net_kernel` (`lib.rs:~11774`) add a `("start",1) | ("start",2)`
arm BEFORE the pure `dispatch_net_kernel` free fn (which stays value-only):
1. Parse `Name` + name-domain (`shortnames` from the list form; `#{name_domain
   => shortnames}` from the map form).
2. No-collide guard: if `whereis_name(net_kernel)` resolves (same check as
   `daemon_cmd.rs:~6124`) return `{error,{already_started,Pid}}` SYNCHRONOUSLY via
   `finish_intercept_value` (`lib.rs:~11276`) -- no trap. In the daemon net_kernel
   is registered at boot (`daemon_cmd.rs:~2683`), so the arm is INERT there.
3. Else `request_net_kernel_start(name, longnames) -> oneshot::Receiver<Result<
   ErlPid,_>>` (new seam, see Lane C), build a `TrapFuture` that awaits the reply
   and maps `Ok(pid)->{ok,Pid}` / `Err->{error,Reason}`, and
   `return Some(self.bif_trap_step(fut, is_tail))`. `net_kernel:start` returns
   errors as `{error,Reason}` VALUES, so the future always resolves `Ok(Term)`.

Byte-identical common case: every other net_kernel / non-`start` call uses the
unchanged value path; only `start/1,2` on a node with no net_kernel traps.

## 2. Re-stamp (folds into Lane C; no separate refactor)

On activation, run the daemon's exact sequence (`daemon_cmd.rs:~2733/2737/2839`):
`seed_node_alive(&vm,true)` -> `seed_live_node(&vm,name)` -> `node.listen()` ->
`seed_node_creation(&vm, node.node_creation())`. Do NOT call `pid_gen.set_creation`
(matches production; keeps `is_local` on `(nonode@nohost,0)`). The oneshot reply is
sent AFTER the full re-stamp, so the caller never observes a half-stamped identity;
`node()` reflects `n1@host` the instant the trap future resolves.

## 3. Drive-loop integration + serve-loop extraction (Lane C -- gate-dependent)

The non-dist eval/escript/compute path runs `drive_scheduler_until_signal`
(`daemon_cmd.rs:~6546`), a `handle.enter()`-guarded `std::thread` (`:~6712`) with
body `loop { ...; for _ in 0..1024 { run_one() } }`. It is enter-guarded but NOT
inside an outer `block_on` (proven: `do_park_for_io` itself calls
`handle.block_on`, `mod.rs:~3177`), so `handle.block_on(...)` is callable here. Add:

```
let mut dist: Option<DreamNode> = None;
loop {
    // existing stop/teardown checks ...
    for req in lifecycle::drain_net_kernel_start_requests(&queue) { // (A) usually empty
        match handle.block_on(bring_up_on_demand_dist(&mut scheduler, req, &handle)) {
            Ok((node, pid)) => { dist = Some(node); req.reply.send(Ok(pid)); }
            Err(e)          => { req.reply.send(Err(e)); }
        }
    }
    if let Some(node) = dist.as_mut() {                             // (B) only when active
        handle.block_on(serve_dist_step(node, &mut scheduler));
    }
    for _ in 0..1024 { scheduler.run_one() }                        // unchanged
}
```

CADENCE PROOF BY CONSTRUCTION: for any code that never calls `net_kernel:start`,
`drain_net_kernel_start_requests(&queue)` returns an empty Vec (one `Mutex::lock` +
`is_empty`) and `dist` stays `None`, so block (B) never runs and the reduction
batch is byte-identical. The drain is per-OUTER-iteration (~1024 reductions), not
per reduction. This is a STRONGER guarantee than the reverted serve_dist_step had:
it adds an inert branch to the NON-dist loop, not a change to the daemon serve
loop's executed path.

Seam (reuse the existing BIF<->drive-loop bridge pattern -- `VmRegistries`
already owns disconnect, node-flag, and connect queues): `NetKernelStartQueue`
carries `{name, longnames, reply: oneshot::Sender<Result<ErlPid,_>>}`. The
intercept passes the current VM's queue to `request_net_kernel_start`; the boot
hook and drive loop pass the same explicit queue to
`drain_net_kernel_start_requests`.

`bring_up_on_demand_dist`: `DreamNode::with_epmd(&name,&cookie,scheduler.
arc_atom_table(), epmd_addr)?.with_visibility(true)` (`daemon_cmd.rs:~2809`) ->
`node.listen(SocketAddr([0,0,0,0],0)).await?` (port 0 = ephemeral + epmd) ->
re-stamp (S2 order) -> `install_net_kernel_host(scheduler, name_atom, 60,
longnames, handle)` returns the supervisor `ErlPid` = the `{ok,Pid}`
(`net_kernel_host.rs:~240`) -> `scheduler.run_one()` to drain `HostOp::Register`
so `whereis(net_kernel)` resolves (mirrors `daemon_cmd.rs:~6156`).

`serve_dist_step` extraction: move `run_until_signal`'s per-iteration dist body --
accept-detach (`daemon_cmd.rs:~7324`), the `flush_pending_dist_*` block
(`:~7337-7359`, KEEP order; spawn-reply-before-link-exit is load-bearing),
`poll_all` (`:~7369`), disconnect drain (`:~7389`) -- into `async fn
serve_dist_step(node:&mut DreamNode, scheduler:&mut Scheduler)`; the daemon calls
it at the same point (pure substitution). NOTE: this is the move the prior session
reverted on a FALSE-ALARM flaky gate (the env was degraded; code-identical origin
failed liveview 5/5). It must be re-validated on a CLEAN box -- see gate below.

OPTIONAL de-risk if the clean gate is unavailable: instead of EXTRACTING
serve_dist_step (which touches the daemon serve loop -> needs the acceptance
gate), DUPLICATE the dist-leg sequence inline in the on-demand branch only,
leaving the daemon loop byte-untouched. Cost: a DRY violation (two copies of the
flush sequence). Benefit: Lane C becomes gate-INDEPENDENT (the daemon loop is not
edited at all; only the None-guarded on-demand branch is added). Prefer the
extraction when a clean gate is available; fall back to duplication if not.

## 4. Test plan + gate

Failing-first parity (gate-independent): an oracle escript in the
`r5b/r6/dist_exit_link` shape. On a node with NO `-sname`: `{ok,_} =
net_kernel:start([n1,shortnames]), n1@Host = node(), true = is_alive(), pong =
net_adm:ping('peer@Host')` vs a real `erl -sname peer`. Also assert the
`start(Name,#{name_domain=>shortnames})` map form and 2nd-start ->
`{error,{already_started,Pid}}`. Touches only the trap intercept + bring-up +
re-stamp (not the daemon serve loop in the duplication variant), runs under
`cargo test --workspace`.

No-regression gate (gate-dependent, EXTRACTION variant only): the serve_dist_step
extraction changes a shared dist body, so proof = `just acceptance` (liveview +
multi-node Phoenix) + `cbeam_peer.rs` green + the intercept inert in the daemon.
HARD PREREQUISITE: run on a FRESH CI / clean machine / reboot. As of 2026-06-26
`just acceptance` is UNUSABLE on the dev box (liveview fails 3/3 then 5/5 on ORIGIN
code with all daemons cleaned -- env degradation, not code; see the
Test-infrastructure liveview entry in backlog). Clean orphan epmd/daemons first;
do NOT attribute a liveview failure to B1 on a single A/B of a known-flaky test.
Cadence-preservation proof: because (B) is None-guarded for non-dist code, run the
`+S N` eval/escript timing tests and a liveview run before/after on the clean box
and assert no delta (liveview never calls net_kernel:start).

## 5. Lane sequencing + risk register

Order (ONE cohesive session -- A alone ships a queue with no consumer):
- Lane A: trap intercept arm + `net_kernel_start_queue` seam. Gate-independent.
- Lane C: `serve_dist_step` extraction (or inline-duplicate) + `Option<DreamNode>`
  activation drain in `drive_scheduler_until_signal` + `bring_up_on_demand_dist`.
  Gate-dependent (extraction variant) or gate-independent (duplication variant).
Land A+C together.

Risks: (1) serve_dist_step extraction perceived as a cadence regression on a flaky
local gate -- HIGH(env)/LOW(real); mitigate with clean-box `just acceptance`, the
verbatim move, and the None-guard proof; or use the duplication variant. (2) trap
future never re-polled if the loop parks -- `has_pending_traps()` keeps the park
awake. (3) EPMD absent for ephemeral bring-up -- `with_epmd`+`listen(0)` is the
daemon's exact path; on failure `listen().await` -> `{error,Reason}`, not a crash.
(4) daemon double-activation -- the `whereis_name(net_kernel)` guard makes the arm
inert in the daemon. (5) `pid_gen` left `nonode@nohost` -- proven-safe production
config (`LocalNodeIdentity` + `normalize_target_pid` handle wire identity).

One lookup (not a redesign): the cookie + epmd-addr defaults for the on-demand
`DreamNode` (an eval session has neither). Read `run_node`'s cookie/epmd_addr
derivation (near `daemon_cmd.rs:~2809`) and reuse it with eval-context fallbacks:
`~/.erlang.cookie` (or OTP's auto-generated cookie, as `net_kernel:start` does) +
epmd `127.0.0.1:4369`. ~20 lines at impl time.

## Why this is not implemented yet

The IMPLEMENTATION (specifically Lane C's serve_dist_step extraction, the
EXTRACTION variant) needs a working `just acceptance` no-regression gate, which is
broken on the current dev box (env degraded over a long session; liveview fails on
ORIGIN code). The duplication variant avoids that dependency at a DRY cost. Either
way B1 is now DESIGN-COMPLETE and tractable (walls dissolved); execute it in a
fresh-env focused session, preferring the extraction + clean-gate path.
