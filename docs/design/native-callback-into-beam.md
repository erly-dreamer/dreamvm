# Native-callback-into-BEAM: a native op applies an Erlang MFA and resumes

Status: PRIMITIVE LANDED 2026-07-04. Consumers wired: custom `epmd_module`
(MFA path), custom `erl_tracer`, dynamic TLS `{sni_fun, F}` (closure path --
Blocker A relocation + Blocker B `ApplyFunNative` both cleared), and dynamic TLS
`{verify_fun, {F, InitState}}` (closure path, per-cert, over a blocking verifier
seam). Authority for the primitive shape and the per-consumer path below.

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

### Dynamic TLS `sni_fun` (LANDED)

Wired in `dreamvm-bif-ssl` (`tls::tls_listener_accept_sni`), proven end-to-end
by `dreamvm-sched/tests/sni_fun_dynamic.rs`: a real `Scheduler` runs the user's
`sni_fun` closure on the VM per ClientHello, and a real rustls client observes
the fun-chosen cert actually served (SNI `sni-a.test` -> cert A; any other SNI
-> the `undefined` default cert). The rest of this section records the route +
how the two blockers below were closed.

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
3. Apply the Erlang `sni_fun(ServerName)` on the VM via the handle to
   get the per-connection SSL options (see the two corrections below).
4. Build the `ServerConfig` from those options and
   `acceptor.into_stream(config)` to finish the handshake. `undefined`
   -> keep the listener's default cert; `unrecognized` -> drop the
   connection so the client sees a fatal `unrecognized_name`; an options
   list -> build a per-SNI `ServerConfig`.

All awaits are on the ssl handshake tokio task, off the scheduler. Step 4
(the `LazyConfigAcceptor` path + option-to-`ServerConfig` translation)
is real but bounded ssl-handshake plumbing that lives in
`dreamvm-bif-ssl`. **Steps 1-3, however, hit two substrate blockers that
this doc originally understated. Both were confirmed empirically against
the shipped primitive (OTP 29 `erlc` fixtures on a real `Scheduler`);
neither is solvable inside `dreamvm-bif-ssl`.**

- **Blocker A (CLEARED) -- the handle is not reachable from `dreamvm-bif-ssl`.**
  `NativeCallbackHandle` lives in `dreamvm-sched` (layer 7), and
  `dreamvm-sched` (plus `dreamvm-interp` and `dreamvm-process`) depends
  on `dreamvm-bif-ssl` (also layer 7). A `dreamvm-bif-ssl -> dreamvm-sched`
  edge is therefore a same-layer cycle -- `check-layers` and `cargo`
  both reject it. Threading a handle into the accept path needs the type
  RELOCATED to a layer-legal shared home (e.g. `dreamvm-node-substrate`,
  layer 7, no reverse edge from it into bif-ssl -- add `tokio` for the
  one-shot), `dreamvm-sched` re-exporting it, and a per-slot thread-local
  install (mirroring `async_bif::set_current_vm_state` in
  `dreamvm-resources`) so the on-slot `bif_listen_2` can capture a clone
  into the listener `Resource` and the accept trap can move it in. This
  is mechanical but touches the scheduler slot loop -- it belongs in a
  lane that owns `dreamvm-sched`, not a bif-ssl lane.

- **Blocker B (CLEARED) -- the MFA-only primitive cannot apply the `sni_fun`
  CLOSURE.** `sni_fun` is `fun((string()) -> ...)`, a closure value, not
  an `M:F`. `NativeCallbackHandle::apply` resolves `module:function(args)`
  and converts its `args` from `erly_etf::Term` via `etf_to_dream`.
  Passing the fun through as an ETF arg and applying
  `erlang:apply(Fun, [ServerName])` yields `{'EXIT', undef}`: the
  `etf_to_dream` decode path does NOT reconstruct a callable closure the
  way the interpreter's own `binary_to_term` does (its module-lambda
  fixup is missing). Measured, same fixture: a live closure applies fine
  (`erlang:apply(fun(N)->pick(N)end, [Name])` == the picked value), and
  `binary_to_term(term_to_binary(F))` inside bytecode is callable -- ONLY
  the handle's standalone `etf_to_dream` fun is dead. So applying the
  user's `sni_fun` needs one of: (i) an `etf_to_dream` closure-fixup so a
  fun survives the handle (a `dreamvm-etf`/interp change, broadly useful
  to any fun-valued native arg), or (ii) an `ApplyFunNative` primitive
  variant that carries the fun as an off-heap DREAM term (captured
  `OffHeapTerm::detach`-style at listen, reattached in the transient
  applier, entered directly rather than via `erlang:apply/2`) -- the
  off-heap fun reattach-callability is itself unverified and needs its
  own probe. Either option is a `dreamvm-sched`/`dreamvm-node-substrate`
  (or `dreamvm-etf`) change, not a bif-ssl change.

**How both were cleared (this lane).** Blocker A: `NativeCallbackHandle` +
`NativeApplyPending` were relocated to `dreamvm-node-substrate` (tokio added
there for the one-shot); `dreamvm-sched` re-exports them so
`Scheduler::native_callback_handle` + the epmd / erl_tracer consumers are
unchanged, and installs a per-slot clone into a `dreamvm-node-substrate`
thread-local (`set_current_native_callback_handle`, bracketing the dispatch slot
next to `async_bif::set_current_vm_state`). The per-scheduler token counter moved
onto `SchedulerIo` so every handle a scheduler hands out shares one token space
(the per-slot `sni_fun` handle cannot collide with the epmd handle in the shared
pending map). Blocker B: `HostOp::ApplyFunNative` + `NativeCallbackHandle::apply_fun`
apply the CLOSURE value (the drain resolves the wire-decoded `NEW_FUN_EXT` to its
loaded lambda, the same fixup `binary_to_term`-sourced `apply/2` uses). At
`ssl:listen/2` the fun is captured as ETF (`dream_to_etf`) into the listener;
`transport_accept` grabs the handle from the thread-local on-slot and drives
`tls_listener_accept_sni`. When no handle is installed (off-slot / daemon-less),
`ssl:listen/2` keeps the honest `{error, {options, sni_fun}}` -- serving the
wrong cert silently is still strictly worse than the honest error, so the
degradation is preserved for the no-substrate case.

`{sni_fun, F}` and `{sni_hosts, _}` remain mutually exclusive
(`{error, {options, incompatible, [sni_fun, sni_hosts]}}`), unchanged.

### TLS `verify_fun`-across-trap (LANDED)

Wired in `dreamvm-bif-ssl` (`crate::verify_fun` + the `VerifyFunServerVerifier`
/ `VerifyFunClientVerifier` rustls wrappers), proven end-to-end by
`dreamvm-sched/tests/verify_fun_dynamic.rs`: a real `Scheduler` runs an
OTP-29-`erlc` verify_fun `.beam` per presented certificate on the VM, receives
the decoded `#'OTPCertificate'{}` + the OTP-faithful `valid`/`valid_peer` event,
threads `UserState`, and a `{fail,_}` return aborts.

The route differs from `sni_fun` in one essential way. `sni_fun`'s
`LazyConfigAcceptor` parks on a normal `.await` BEFORE the certificate chain
exists; but the chain is available ONLY inside rustls' SYNCHRONOUS
`verify_server_cert` / `verify_client_cert` callback, and OTP's abort-DURING-
handshake semantics require returning the verdict synchronously. So the
verify_fun apply happens inside that sync callback, over a BLOCKING seam:
`NativeCallbackHandle::request_fun` + `block_in_place` on the one-shot while the
scheduler (a separate thread) runs the transient applier and fulfils it. No
scheduler thread blocks -- only the one handshake tokio worker, freed by
`block_in_place`. This requires a multi-thread runtime (the daemon); on a
current-thread drive (where the trap runs inline on the scheduler thread, so
blocking would deadlock) the option keeps its honest `{error, {options,
verify_fun}}` -- the `sni_fun` no-handle precedent. The wrapped inner verifier
still does the real chain/host/signature checks; its verdict becomes the OTP
event sequence (`valid`/`valid_peer` on success, `{bad_cert, Reason}` on
rejection, which the fun may override). Both fun arities are honoured (3-arity
`F(OtpCert, Event, UserState)` and 4-arity `F(OtpCert, DerCert, Event, UserState)`,
raw DER as arg 2), and the `OtpCert` is the deep `pkix_decode_cert(_, otp)` shape.
RESIDUALS (rustls-bounded: no `{extension,_}` events; peer-attributed
`{bad_cert,_}`; rustls alert atom -- plus a bounded extension-decode surface) are
enumerated in `docs/crates/dreamvm-bif-ssl.md`.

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
