# Native-callback-into-BEAM: a native op applies an Erlang MFA and resumes

Status: PRIMITIVE LANDED 2026-07-04 (design + one consumer proven
end-to-end; the real-consumer wiring is documented, not yet wired).
Authority for the primitive shape and the per-consumer path below.

## Problem: several v0.7 parity gaps converge on one primitive

A handful of OTP-parity gaps all need the same missing capability: a
Rust **native** operation, mid-flight, must apply an Erlang fun/MFA on
the VM and use its result. The applied code is arbitrary loaded
bytecode -- it cannot be special-cased in Rust, and it must run on a
scheduled BEAM process under `catch`.

- **Dynamic TLS `sni_fun`** (`docs/process/backlog.md`,
  `docs/crates/dreamvm-bif-ssl.md`): at ClientHello, apply the Erlang
  `sni_fun(ServerName)` to choose per-connection SSL options.
- **Custom `epmd_module`** (`-epmd_module Mod` /
  `-kernel epmd_module Mod`; `net_kernel:epmd_module/0`): the dist
  coordinator must call `Mod:register_node/3` at listen and
  `Mod:port_please/2` at connect. DREAM returns
  `NodeCoordError::CustomEpmdModuleUnsupported` today
  (`crates/dreamvm-node/src/error.rs`).
- **TLS `verify_fun`-across-trap**: per-certificate verification calls
  an Erlang fun during the handshake.
- **Socket `select`/`nowait`**: an Erlang resolver applied at a native
  socket readiness point.
- **Custom `erl_tracer` module**: trace emission applies
  `Module:trace(...)`.

Four of the five are literally "a native site needs the result of
applying a BEAM MFA." The primitive is exactly that.

## What already exists: the KA-3 VM-apply trampoline

The native erly file device (`docs/design/ka3-ka4-native-file-front-door.md`)
already lifts a single `catch Mod:Func(...)` to the VM. The mechanism,
end to end:

1. The host (off the scheduler, on a tokio task) calls
   `NodeSubstrate::request_apply(device, token, module, function, args)`,
   which pushes `HostOp::ApplyMfa { device_pid, token, module, function,
   args }` onto the scheduler's `HostOp` channel
   (`DreamSubstrateTx`, `crates/dreamvm-node-substrate`).
2. The scheduler's C2 drain (`apply_host_apply_mfa`,
   `crates/dreamvm-sched/src/run_loop/drain.rs`) resolves the module,
   spawns a **transient BEAM process** entering `function(args)`, and
   records a one-shot result route keyed on the transient pid.
3. When the transient exits, `run_one`'s exit arms call
   `route_transient_apply_result(pid, outcome)` with the return value
   (normal) or `{'EXIT', Reason}` (raise -- OTP `catch`). The route
   delivers `{'$file_io_apply_result', token, Result}` into the device
   pid's mailbox; the `FileDeviceDriver` resumes next slot.

This is a real, working Rust->BEAM apply bridge. **The transient-applier
machinery is exactly what the convergent consumers need.**

## The gap: the result sink is device-mailbox-only

`request_apply`'s result is routed only into a **device pid's mailbox**,
drained by a **device driver loop** (`FileDeviceDriver`). The convergent
consumers are not file devices: the dist coordinator (`DreamNode`), the
rustls handshake, and the socket op sites are native tokio tasks (or
scheduler-side native ops) with **no device pid and no driver loop**.
They cannot obtain a `(device, token)` and cannot consume a mailbox
message. So the bridge, as shipped, is unreachable from those sites.

## The primitive: a native result sink over the same trampoline

Add ONE thing: a result **sink** that is a native awaiter instead of a
device mailbox. Everything else -- module resolution, the transient
applier, the exit-arm routing, the `catch` outcome shape -- is reused
verbatim.

### Shape

- **`HostOp::ApplyMfaNative { token, module, function, args }`**
  (`crates/dreamvm-node-substrate/src/host_op.rs`): the native sibling
  of `ApplyMfa`. It carries a `token`, not a device pid. It does NOT
  carry the one-shot sender: `HostOp` is `Clone + Eq` and a one-shot
  sender is neither, so the sender is handed off out-of-band.
- **`SchedulerIo::native_apply_pending`** (`crates/dreamvm-sched/src/io.rs`):
  a shared `Arc<Mutex<HashMap<u64, oneshot::Sender<EtfTerm>>>>` -- the
  token -> sender handoff. The handle deposits the sender BEFORE pushing
  the op; the drain pops it back out by token.
- **`ApplyResultRoute`** becomes an enum:
  `Device { device_pid, token }` (the KA-3 mailbox path, unchanged
  behaviour) and `Native { reply: oneshot::Sender<EtfTerm> }`.
- **`deliver_apply_outcome`** dispatches on the route: `Device` ->
  the existing mailbox delivery; `Native` -> `dream_to_etf` (encode the
  outcome into the `Send`-safe, heap-independent ETF form) and
  `reply.send(...)`.
- **`NativeCallbackHandle`** (`crates/dreamvm-sched/src/native_callback.rs`),
  obtained from `Scheduler::native_callback_handle()`: a cloneable,
  `Send` handle a native op holds. `request(module, function, args)`
  queues the apply and returns a `oneshot::Receiver<EtfTerm>`;
  `apply(...)` is the `async` convenience that awaits it.

The `.beam`-facing contract is identical to `request_apply`: the outcome
mirrors `catch module:function(args)` -- the value on a normal return,
`{'EXIT', Reason}` on a raise, `{'EXIT', undef}` for an unresolvable
target.

### Why this rides trap+resume without blocking the scheduler

The native caller `await`s the one-shot receiver **on its own tokio
task, off the scheduler thread**. The scheduler thread only ever
`send`s on the one-shot (non-blocking) at applier exit. No scheduler
thread blocks -- the resilience discipline (ADR 0012 amendment,
`docs/stewardship/resilience.md`: never `block_on` a scheduler thread;
genuine async awaits a future). Unlike the KA-3 file device's *pure*
tokenizer (which runs to completion in one slice), the native applier is
a full scheduled process: it may send/receive/spawn and run across many
slots. The route fires on its exit regardless, so blocking applied code
is supported -- the caller's `await` simply spans those slots. This is
strictly more general than the KA-3 assumption, at no extra cost.

### Reuse ledger

Reused verbatim: `spawn_apply_trampoline` (module resolve + autoload +
transient spawn + undef guard, factored out of the old
`apply_host_apply_mfa`), the exit-arm `route_transient_apply_result`
call sites, the `catch` outcome shaping. New: the `Native` route
variant, the token->sender registry, `dream_to_etf` at the sink, and the
`NativeCallbackHandle`. No change to the KA-3 file-device path's
observable behaviour.

## Proven consumer (end-to-end)

`crates/dreamvm-sched/tests/native_callback_into_beam.rs` drives the
primitive the exact shape a real native consumer does: a native site
(the test body) holds a `NativeCallbackHandle` and applies a REAL
`.beam` MFA (compiled by the `mise`-pinned OTP 29 `erlc`) on a REAL
`Scheduler`, through the REAL `HostOp` drain + transient applier, and
resumes with the ETF result. Differential vs OTP `catch`:

- `native_cb_probe:add(7, 35)` == `42`
- `native_cb_probe:tag(9)` == `{ok, 9}`
- `catch native_cb_probe:boom()` (which does `erlang:exit(byebye)`) ==
  `{'EXIT', byebye}`
- an unexported function == `{'EXIT', undef}`

Nothing is stubbed: real scheduler, real bytecode, real result routing,
native awaiter resume.

## Path for the real consumers

Each real consumer needs the SAME two steps, and no new primitive
capability: (1) obtain a `NativeCallbackHandle` at wiring time (clone it
where the boot path already clones `host_op_sender` /
`dist_inbox_sender`), (2) call `handle.apply(...)` at the native op site
and use the ETF result. The remaining work is per-consumer plumbing, not
substrate design.

### `epmd_module` (the lowest-risk first real wiring)

- **Where**: `DreamNode` (`crates/dreamvm-node/src/node.rs`) returns
  `CustomEpmdModuleUnsupported` at listen (register) and connect
  (port_please). Give `DreamNode` a `NativeCallbackHandle` (threaded
  from the daemon boot, alongside the scheduler it already reaches).
- **Register**: at listen, `handle.apply(mod, "register_node",
  [Name, Port, Family]).await` -> `{ok, Creation}` | `{error, _}`
  (`inet_tcp_dist.erl` `fam_listen`).
- **Connect**: at connect, `handle.apply(mod, "port_please",
  [Name, Ip]).await` -> `{port, Port, Version}` | `noport`
  (`inet_tcp_dist.erl` `fam_setup`).
- **Cost note**: the coordinator's connect/listen paths are already
  async; awaiting the one-shot there is natural. This is the cleanest
  first real consumer -- **but** it still touches the delicate dist
  coordinator's construction (threading the handle in), which is why the
  primitive was proven separately first.

### Dynamic TLS `sni_fun` (the harder consumer)

The genuine complication is NOT the primitive -- it is that rustls'
`ResolvesServerCert::resolve(&self, ClientHello) -> Option<Arc<CertifiedKey>>`
is a **synchronous** trait method. You cannot `.await` a native callback
inside it. The primitive does not (and must not) offer a blocking apply;
blocking the scheduler thread there would freeze every BEAM process.

**Route: rustls `LazyConfigAcceptor` + trap-around-the-accept.**
Instead of a `ResolvesServerCert` impl, drive the handshake with
`LazyConfigAcceptor`:

1. `await` the acceptor to the point it has parsed the ClientHello
   (async -- this is a normal tokio await, off the scheduler).
2. Read the SNI `server_name()` from the accepted ClientHello.
3. `handle.apply(sni_fun_mod, sni_fun_name, [ServerName]).await` to get
   the per-connection SSL options (the Erlang `sni_fun` result).
4. Build the `ServerConfig` from those options and
   `acceptor.into_stream(config)` to finish the handshake.

All awaits are on the ssl handshake tokio task, off the scheduler. This
is a real but bounded piece of ssl-handshake plumbing (the
`LazyConfigAcceptor` path + option-to-`ServerConfig` translation); the
substrate primitive it needs is the one landed here. Until that
plumbing lands, `{sni_fun, F}` stays the honest `{error, {options,
sni_fun}}` it is today.

### TLS `verify_fun`-across-trap

Same synchronous-trait constraint: rustls' `ServerCertVerifier` /
`ClientCertVerifier` `verify_*` methods are synchronous. The route is
the same shape as `sni_fun` -- surface the certificate chain at a
point on the handshake task where a native callback can be `await`ed
(around the accept/verify seam), not inside the synchronous verifier
callback. This needs a custom verifier that defers to a pausable seam;
document as a follow-on once `sni_fun` proves the `LazyConfigAcceptor`
route.

### Socket `select`/`nowait`

Distinct from the above: `{select, SelectInfo}` + a readiness message is
primarily the socket A7 delivery path (async readiness notification),
not an MFA-apply. Where an Erlang resolver is genuinely applied at the
native socket point, it uses this primitive identically; where it is
pure readiness plumbing, it does not need this primitive at all. Scope
the exact split when the socket lane picks it up.

### Custom `erl_tracer`

Trace emission runs at a **scheduler-side** trace site that already
holds `&mut` on the process table, so it can spawn the transient applier
directly (the `spawn_apply_trampoline` core) without the one-shot hop --
or use this primitive if the emission point is off the scheduler.
Decide against the trace lane's emission-site location.

## What does NOT fit a thin layer (and why that is fine)

The only genuine friction is the synchronous rustls trait methods
(`resolve`, `verify_*`). The correct answer is architectural (move the
await to `LazyConfigAcceptor` / a pausable verifier seam), NOT to make
the primitive block a scheduler thread. The primitive stays a thin,
non-blocking layer over the existing trampoline; the rustls consumers
carry their own handshake-restructuring cost, which is theirs to own.
```
