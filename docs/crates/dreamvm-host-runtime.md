# dreamvm-host-runtime

Status: ready
Milestone: v0.5 (C6; C7 wires enable_peer_broadcast + the REG_SEND bridge)
Layer: 8 (see `crates/xtask/src/main.rs::layer_map`)

## What this crate is

The adapter that runs `erly-pg-host-tokio`'s host-side pg scope server as a
tokio task supervised by a DREAM Rust process. This is "pg integration Option
A" from the v0.5 plan: rather than teaching the interpreter to host a pg scope
in pure BEAM, DREAM owns a real tokio task (the pg host) and supervises it
through a `dreamvm-rust-process` so its lifecycle is tied to a DREAM process
(restart, link, monitor, shutdown) exactly like any other supervised child.

`dreamvm-bif-pg` (layer 8) consumes this crate: at v0.4 the pg BIFs are
client-only (read-only RPC to a remote C BEAM pg host); v0.5 makes DREAM a real
pg host, and the host-side scope server plus its cross-node peer-broadcast wiring
(chunk C7, built on the ERLY-1 peer-broadcast work in `erly-pg-host-tokio`) live
behind this adapter. The host runtime is the seam between the async erly host
task and DREAM's synchronous process/scheduler world.

### Current wiring status (pg:* BIF dispatch)

This adapter's `PgHostBifDispatch` is built and integration-tested
(`crates/dreamvm-bif-pg/tests/host_bif_dispatch.rs`,
`crates/dreamvm-node/tests/pg_*`), but it is NOT installed in the
interpreter's BIF-dispatch path: `dreamvm::build_bif_table` records pg:*
as a follow-up ("wiring it into the scheduler is a follow-up"), and the
interpreter has no pg:* intercept. In the running VM, pg:* calls
(`join/3`, `leave/3`, `get_members/2`, `monitor/2`, `demonitor/2`, ...)
run as **auto-loaded OTP `pg.beam` bytecode** executing as an ordinary
DREAM BEAM process -- the mechanism documented in
`docs/beam-compat-matrix.md` (pg = `auto-loaded`). Cross-node pg sync is
carried at the distribution/node-coordinator layer (v0.5 Phase 6.3).
This adapter therefore remains a tested-but-not-BIF-dispatched
alternative host path; do not describe it as the live pg:* surface.

### Layer decision (8) and reasoning

The layer is constrained from both directions:

- **Lower bound (its dependencies):** it depends on `dreamvm-rust-process` and
  `dreamvm-sched` (both layer 7) to own and supervise the host task, plus
  `erly-pg-host-tokio` (an erly crate, below the DREAM graph). Dependencies are
  downward, so this crate must sit at layer >= 7.
- **Upper bound (its consumer):** `dreamvm-bif-pg` is at layer 8 and consumes
  this crate. A consumer cannot depend upward, so this crate must sit at layer
  <= 8.

That bounds it to layer 7 or layer 8. Layer 8 is the correct choice and is
**not ambiguous**: it places `dreamvm-host-runtime` alongside the other
distribution-tier crates (`dreamvm-distribution`, `dreamvm-jit-cranelift`,
`dreamvm-bif-pg` are all layer 8), depends cleanly downward on the layer-7
process/scheduler crates, and lets `dreamvm-bif-pg` (8) consume it as a
same-layer dependency (the same-layer DAG is allowed per the erly-equivalent
rule, ADR 0001). Layer 9 is explicitly wrong: `dreamvm-bif-pg` (8) would then
have to depend upward on a layer-9 crate, a layer violation. Layer 7 would also
satisfy the bounds, but layer 8 keeps it grouped with the cross-node/
distribution adapter tier it belongs to conceptually, and reserves layer 7 for
the core runtime + process/scheduler crates rather than network-host adapters.

So: **layer 8, unambiguous.** (The plan's "8/9" note reflected pre-analysis
uncertainty; the consumer at 8 forecloses 9.)

Option B (a generic `erly-host-trait`-based adapter) is revisited only if
`erly-host-trait` lands; until then Option A (concrete `erly-pg-host-tokio`
wrapper) is the shape.

## Scope

- Spawn `erly-pg-host-tokio`'s host scope server as a tokio task on DREAM's
  runtime.
- Supervise that task via a `dreamvm-rust-process`: the host task's lifecycle
  (start, link/monitor, shutdown, restart-on-crash) is owned by a DREAM process
  so it participates in DREAM supervision semantics.
- Bridge between the async host task and the synchronous BIF/scheduler world
  (the `block_on` / channel seam, mirroring `dreamvm-bif-pg`'s `PgScope`
  bridge but on the host side).
- Provide the handle that `dreamvm-bif-pg` (C7) uses to wire the host-side pg
  scope server, local pg BIFs (`join/3`, `leave/3`, `monitor_scope/1`,
  `monitor/2`, `demonitor/2`), and the cross-node peer-broadcast fan-out
  (consuming ERLY-1's sync protocol in `erly-pg-host-tokio`).
- Lifecycle integration with `dreamvm-node`'s peer pool (C3) and nodedown
  fan-out (C4) so peer connect/disconnect drives the host's remote-view sync.
- Member auto-removal on death: `PgHostHandle::member_down(pid)` reaps a dead
  local member from every group in every scope (one `PgHost::leave` per
  occurrence, so the per-occurrence `leave` notifications and the broadcast
  delta match OTP's `pg.erl::handle_info({'DOWN', ...})` -- verified against
  OTP 29.0.1). The host's own erly node cannot observe a single-node DREAM
  process exit (`Node::monitor` on a scheduler pid records but never fires), so
  the scheduler is the authority that drives this command. The
  scheduler-exit -> `member_down` wiring is the same deferred cross-layer seam
  as the subscriber-cleanup hook (see `dreamvm-bif-pg`'s deferred list).

## Out of scope

### Out of domain

- **The pg wire protocol and sync state machine.** Lives in `erly-pg` (codec)
  and `erly-pg-host-tokio` (host membership + the ERLY-1 cross-node sync). This
  crate adapts and supervises that host; it does not implement pg semantics.
- **The pg BIF surface.** `dreamvm-bif-pg` owns `join`/`leave`/`monitor`/
  `which_groups`/`get_members`; this crate provides the host handle those BIFs
  drive (C7).
- **Distribution transport / EPMD / handshake.** `dreamvm-distribution` and
  `dreamvm-node` own the peer connections; this crate consumes the peer
  connect/disconnect events.

### Deferred (with engineering reason)

- **Generic host-trait adapter (Option B).** Engineering reason: a generic
  `erly-host-trait`-based adapter only earns its abstraction once a second host
  consumer exists; with pg as the sole host this milestone, a generic trait
  would be a single-user abstraction (a "costume" per simplicity.md). Revisit
  when a second `erly-*-host-tokio` needs the same supervision wrapper.
  **The second consumer is now named: the `file_server_2` host** (Chain A; see
  the decided seam below). When that lands, the supervision shape (tokio task +
  `RustProcess` lifecycle + async<->sync mpsc/oneshot bridge) is shared between
  pg and file; whether that justifies extracting a generic trait or stays two
  concrete adapters is a judgment to make *at* the file-host chunk, not before.

### `file_server_2` host seam -- DECIDED (2026-06-12)

The `erly-file-host` open question (plan.md) is settled, BUT a 2026-06-12 build investigation CORRECTED the original "near-zero-cost `SupervisedFileHost` clone" framing.
The erly side is consumable (`erly-file-host-tokio::FileHost::with_substrate`
+ `handle_mailbox_event` decode the full `file_server_2` request set and
reply via `NodeSubstrate::reply_gen_call` -- erly held up ADR-0034); the
gap is **DREAM-side**.

- **The real prerequisite: a DREAM `NodeSubstrate` impl over `ProcessTable`.**
  There is NO DREAM `NodeSubstrate` impl today -- pg runs on `erly-node-tokio`'s
  OWN Mode-A substrate and its BIFs intercept at the BIF layer calling
  `PgHostHandle` directly, so pg NEVER crosses the synchronous-reply-to-a-
  DREAM-caller boundary that `file_server_2` lives on. A `SupervisedPgHost`
  clone would register `file_server_2` on erly's disjoint name table and
  route `reply_gen_call` over a dist-peer transport the local DREAM caller
  has no path to -- every `gen_server:call` would HANG. The correct chunk is
  a `dreamvm-node-substrate` impl of `NodeSubstrate` over DREAM's
  `ProcessTable` whose `reply_gen_call` enqueues `{Tag, Reply}` into the
  caller's mailbox via `ProcessTable::send`, plus the plumbing for the
  scheduler to drive a `RustProcessHost` (today it does not) and a
  reply-target on `RustProcess::handle_message`. This is the GENERIC
  in-process-erly-host seam ADR-0034 was built for -- it unblocks code /
  global / io / supervisor / erpc hosts too, AND it is DREAM's north-star
  convergence seam (ADR 0011). It earns its keep over a one-off file adapter.

- **Caller side (interp + sched) -- the K1 decision STILL holds.** A BEAM
  process executing `gen_server:call(file_server_2, ...)` parks on the
  *reply message* via ordinary `receive` scheduling, **not** a
  `BifReturn::Trap`. Once the `NodeSubstrate`-over-`ProcessTable` seam
  delivers the reply into the caller's mailbox, the caller resumes normally.

So the sequence is: build the `dreamvm-node-substrate` `NodeSubstrate`-over-
`ProcessTable` seam FIRST (the Chain-A keystone), THEN the `FileHost` (and the
other in-process hosts) register on it. **The concrete design is now decided:
`docs/design/node-substrate-over-process-table.md` + ADR 0015** -- the crate,
the layer, the `reply_gen_call`->mailbox mechanism, the two-half (tokio-task
push + scheduler-slot drain) drive model that reconciles with ADR 0014's
per-scheduler lock-free `ProcessTable`, and the C1-C5 chunk sequence. Note the
drive model lands the file host's tokio task under a `RustProcess` *supervisor*
(reusing this crate's `SupervisedPgHost` shape); the reply path is a queued
`HostOp` drained by the scheduler, not a widened `RustProcess::handle_message`. The pure `prim_file:*` BIFs in
`dreamvm-bif-file` keep their direct-`fs_ops` path (no registered process);
only the `file_server_2`-routed surface (`file:open/2`, `file:path_consult`,
the Pid-device) needs the seam. erly-boundary doctrine holds: erly owns the
host loop + file semantics; DREAM owns the substrate seam + supervision.

#### C3 -- `file_server_2` drive task + supervisor: LANDED

`SupervisedFileHost` (`src/file_host.rs`) is the C3 wiring: a `RustProcess`
supervisor whose `ProcessTable` pid is the identity `file_server_2` resolves
to, plus a tokio drive task owning the erly `FileHost` + a
`dreamvm_node_substrate::DreamSubstrateTx`. The two halves meet at an inbound
`tokio::sync::mpsc` -- the mirror of the outbound `HostOp` `std::mpsc` the
scheduler drains:

- **Inbound** (caller -> host): a DREAM `gen_server:call(file_server_2, Req)`
  resolves the name via `whereis_name` to the supervisor pid and
  `ProcessTable::send`s the `{'$gen_call', {From, Tag}, Req}` envelope into the
  supervisor's mailbox. `RustProcessHost::drive` (on the scheduler thread)
  flushes it through `SupervisedFileHost::handle_message`, which forwards the
  raw envelope term over the inbound `tokio::mpsc`. The drive task `recv`s it,
  converts DREAM -> etf (`dreamvm_etf::dream_to_etf`), decodes the envelope
  with `erly_node_substrate::GenCallEnvelope::try_from_term` (handling both the
  bare-`Mref` and `[alias | Mref]` tags -- not hand-rolled), and calls
  `FileHost::handle_event(&mut tx, SubstrateEvent::GenCall { envelope })`.
- **Outbound** (reply): `handle_event` runs the `std::fs` op ON the tokio task
  (honouring the `Handle::block_on` ban -- the scheduler thread is never
  blocked) and calls `tx.reply_gen_call`, which pushes
  `HostOp::Reply { to: from_pid, msg: {Tag, Reply} }`. C2's `drain_host_ops`
  delivers `{Tag, Reply}` into the caller's mailbox and unparks it; the parked
  `receive {Tag, Reply}` re-runs.

**Construction order (the mint-then-Register window).** The name must bind to
the supervisor's pid (the driven mailbox), which is only known after
`spawn_rust_process`. So construction is two steps: `SupervisedFileHost::new()`
returns the `RustProcess` + a `FileHostInbound` (the inbound receiver); after
`spawn_rust_process` yields the supervisor pid,
`SupervisedFileHost::start(supervisor_pid, inbound, wiring, root, cfg, runtime)`
pushes the authoritative `HostOp::Register {file_server_2 -> supervisor_pid}`
and spawns the drive task. The host's own `spawn_local_named("file_server_2",
_)` (inside `with_substrate`) queues a duplicate `HostOp::Register` to its
minted self-pid that loses the race (C2's `register_name` returns `Err` for the
duplicate, dropped by `apply_host_op`). `start` takes the three scheduler-side
inputs bundled as a `SubstrateWiring { host_op_tx, pid_gen, atom_table }` (the
`DreamSubstrateTx::new` inputs, plus the register sender).

**Lifecycle.** `SupervisedFileHost`'s `Drop` (on `RustProcessHost::exit` or the
GC drop hook) drops the inbound sender, so the drive loop's `recv().await`
returns `None` and the task ends -- the same lifecycle tie as `SupervisedPgHost`.

#### C3-install -- booting the host into a live `Scheduler`: LANDED (2026-06-13)

C3 built the host adapter and proved it with a hand-driven `host.drive` in the
round-trip test. The missing integration half -- *the scheduler driving the
supervised host's mailbox each slot* -- landed here, closing the Chain-A
`file_server_2` boot gate at the runtime level:

- **`dreamvm-rust-process::DriveRustProcess`** -- an object-safe drive surface
  (`pid` / `drive(&mut ProcessTable)` / `is_closed`) erasing
  `RustProcessHost<T>`, so the scheduler can hold a heterogeneous set of hosts
  (file / global / io / ...) in one collection.
- **`dreamvm-sched`** -- `SchedulerIo::rust_hosts: Vec<Box<dyn DriveRustProcess>>`,
  `Scheduler::install_rust_host`, and a `run_one` `drive_rust_hosts` pass
  (ordered alongside `drain_host_ops`) that flushes each installed host's
  mailbox through `handle_message` and reaps exited hosts. Early-returns when no
  host is installed, so behaviour is byte-identical at N=1 for every non-host
  scheduler.
- **`install_file_server_2`** (`src/file_host.rs`) -- the new ->
  `spawn_rust_process` -> `start` -> `install_rust_host` convenience that boots
  the file host into a `Scheduler`. This is the **one production
  `dreamvm-host-runtime`(8) -> `dreamvm-sched`(7) edge**: downward and acyclic
  (sched does not name host-runtime), verified by `check-layers`. Every other
  host adapter stays scheduler-agnostic (push-only over the `HostOp` channel);
  this install helper is the deliberate exception, since *booting* a host needs
  the `Scheduler` it installs into. Proof:
  `tests/file_server_2_boot_install.rs` serves a `gen_server:call`-shaped
  `{read_file, Name}` under the scheduler's own `run_one` (no manual
  `host.drive`), no mocks, real `std::fs` sandbox.

#### C3-device -- the `file_io_server` streaming-device drive: LANDED (2026-06-13)

`install_file_server_2` now also wires the `{open, Name, Modes}` streaming path
the erly `FileHost` grew (`erly-file-host-core::device`): `{open, ...}` spawns a
`file_io_server` **device pid** the caller drives with `{io_request, ...}` /
`{file_request, ...}`. The DREAM gap was that the host mints the device pid via
`substrate.spawn_local()`, which allocates **no** `ProcessTable` slot, so a
caller's `{io_request, ...}` to the bare pid was dropped. Two pieces close it
(`src/file_host.rs`):

- **`DeviceObservingTx`** -- a `NodeSubstrate` wrapper the drive task serves
  `handle_event` / `handle_device_event` through. It delegates every op to the
  real `DreamSubstrateTx` but captures each `spawn_local` (a device birth -- the
  host's own self-pid uses `spawn_local_named`, so an *unnamed* `spawn_local` is
  always a device) and each `terminate_local` (a death) onto a lifecycle channel.
- **`FileDeviceDriver`** -- a second `DriveRustProcess` `install_file_server_2`
  installs alongside the supervisor. Each slot it (1) drains the lifecycle
  channel and seats a bare `Process` at each new device pid via
  `ProcessTable::install_migrated` (the device pid came from the same
  `PidGenerator` the table spawns from, so it is unique + node-valid), so caller
  `{io_request, ...}` sends land; (2) drains each live device pid's mailbox and
  ships every message to the tokio drive task, which routes it through
  `FileHost::handle_device_event` -- serving the request against the open handle
  and `substrate.send`ing the `{io_reply, ...}` / `{file_reply, ...}` back to the
  request's `From` (a `HostOp::Send` the scheduler delivers + unparks); (3)
  forgets device pids the table no longer owns after a `close` / owner-DOWN
  `terminate_local`.

  Ordering is safe because `open_device` runs `spawn_local` (birth announced)
  *before* `reply_gen_call` queues the `{ok, DevicePid}` reply: in the slot that
  drains the reply (unparking the caller), `drive_rust_hosts` runs right after
  `drain_host_ops` and before `pool.dequeue`, so the slot exists before the
  unparked caller sends. Proof: `tests/file_open_device_read_line.rs` (`{open}`
  -> device pid -> `get_line` x2 -> `close`, all real pieces, no mocks).

**The remaining Chain-A follow-on.** The erly device serves `get_line` /
`get_chars` / `put_chars` / `setopts` / `getopts` / `position` / `close`, but NOT
the `{get_until, ...}` io_request `io:read/2,3` drives -- so `file:path_consult/2`
/ `file:consult/1` / `dets` work only via the kernel-boot OTP `file_io_server`
(green: `net_adm_host_file_probe`, `file_io_server_probe`), not yet via the
bare-VM native host. The native host's `file:open/2` -> `file:read/2` /
`file:read_line/1` / `io:get_line/2` path works today. Retiring OTP's
`file_server` boot child + the interp `dispatch_file_bif` intercept (the native
host as the sole front door) stays parked until the erly device reaches full
`file_io_server` parity (`get_until`). See `docs/process/backlog.md`
*Chain A remainder*.

#### C4 -- real-`.beam` differential: LANDED (with a scope correction)

C4 is the ADR-0008 differential that closes Chain A's file foundation:
`crates/dreamvm/tests/file_diff_oracle.rs` + the committed
`crates/dreamvm-test-fixtures/sources/file_diff_oracle.erl` fixture run the
identical `.beam` on real OTP 29.0.1 `erl` (the oracle, captured as
`term_to_binary/1` and decoded into a DREAM term) AND through the full DREAM VM
(kernel-booted, fixture loaded, driven to exit), against the SAME on-disk
sandbox, and assert the result terms are structurally equal. It pins the
boot-path-critical `file:*` shapes: `read_file/1`, `read_file_info/2` (all three
`{time, T}` modes), `list_dir/1`, `get_cwd/0`, and the `enoent`-vs-`badarg`
ordering. DREAM matched OTP on every shape; no divergence surfaced.

**Scope correction (2026-06-12).** The C3 brief's C4 framing -- "wire the native
`SupervisedFileHost` into kernel boot under `file_server_2`, route
`file:read_file/1` through the C3 drive task, un-ignore `file_io_server_probe.rs`
(nothing registers `file_server_2`)" -- rested on stale premises corrected during
C4 (full reasoning in `docs/design/node-substrate-over-process-table.md` under
the C4 chunk):

- OTP's own `file_server` ALREADY provides `file_server_2`: DREAM boots the real
  OTP kernel, and `kernel_sup`'s child `{file_server, start_link, []}`
  (`lib/kernel/src/kernel.erl`) registers the name. `file_io_server_probe.rs` is
  NOT `#[ignore]`d and passes today through that OTP-native path
  (`file:open/2` -> `file_server` -> `file_io_server`). Booting the native
  `SupervisedFileHost` under the same name would double-register `file_server_2`
  and destabilise a working boot.
- `file:read_file/1` (and `read_file_info`, `list_dir`, `get_cwd`) is intercepted
  in the interp's `dispatch_file_bif` straight to the `prim_file:*` BIFs -- it
  never reaches `gen_server:call(file_server_2, _)`. Only `file:open/2`/`write`/
  `close` route through the gen_server. So routing `read_file` through the C3
  drive task would require retiring the interp intercept (an interp-lane change,
  out of this chunk) and regressing the working `prim_file` path.
- Therefore C4 does NOT boot the native host. The C1-C3 `SupervisedFileHost` +
  `NodeSubstrate`-over-`ProcessTable` machinery stays intact, proven by the C3
  constructed-input round-trip, as the north-star convergence seam for when DREAM
  eventually runs erly's Rust-native `FileHost` *instead of* OTP's BEAM
  `file_server` (a deliberate, sequenced swap that retires the interp intercept +
  the OTP `file_server` boot child together -- not a C4 deliverable). C4 proves
  the file foundation is OTP-faithful on the path real code takes today.

#### C7 -- `code_server` query host + supervisor: LANDED

`SupervisedCodeHost` (`src/code_host.rs`) is the C7 wiring: the second
in-process host on the `NodeSubstrate` seam, proving the seam is generic at
zero new-seam cost (ADR 0015 roadmap Tier 1). It mirrors `SupervisedFileHost`
exactly -- a `RustProcess` supervisor whose `ProcessTable` pid `code_server`
binds to, a tokio drive task owning the erly `erly_code_host_core::CodeHost` +
a `DreamSubstrateTx`, and the same two-step `new()` / `start()` mint-then-
Register construction. Inbound `'$gen_call'` / `{code_call, ...}` terms land
in the supervisor's mailbox, `handle_message` forwards them to the drive task,
the host dispatches against its read-only snapshot table, and replies cross
back over the `HostOp` channel: `HostOp::Send` (`{code_server, Reply}`, the
`code_call` path) or `HostOp::Reply` (gen_call).

**What it serves -- the read-only query protocol.** The erly `CodeHost` is the
*query* half of OTP's `code_server`: `get_object_code/{Module}` and the
bare-atom `all_loaded`, over both the internal `{code_call, CallerPid, Req}`
protocol (the exact `code_server:call/1` path, `code_server.erl:160-170`) and a
`gen_server:call` envelope. `is_loaded` is deliberately no-reply over both
(OTP serves it as a direct ETS lookup, bypassing the gen_server -- the
`code_server.erl:373-375` catch-all). This closes the gap that DREAM had no
`code_server` process to answer peer / `rpc:call` code queries.

**The dynamic-load front door stays scheduler-side (ADR 0010 reconciled).**
`code:load_binary/3` / `code:ensure_loaded/1` / `code:delete/1` / `purge` are
NOT served by this host, by design. erly's `CodeHost` core is read-only and
explicitly defers dynamic loading (`erly-code-host-core.md`), and the actual
DREAM loading machinery (parse -> `dreamvm_ir::lower` -> dispatch-table
`register_module` -> on_load run-loop chain, plus soft/hard purge) is
irreducibly scheduler-thread work needing `&mut Scheduler` (ADR 0014). DREAM
already has the complete dynamic-load front door: the scheduler-owned
`Arc<Mutex<dreamvm_code_server::CodeServer>>` reached BIF-side
(`Scheduler::ensure_module_loaded`, the `code:*` BIFs, the boot path). So the
front-door split is: **the `CodeServer` is the authoritative backend; this host
is the gen_server/`code_call` query facade**, reading a `ModuleEntry` snapshot
projected out of that registry. No second code-loading path. Moving the dynamic
surface onto the host is gated on the erly dynamic-op extension + the C10
`SubstrateQuery` scheduler-callback hatch (so the drive task can lower +
register under `&mut`); both flagged in `code_host.rs`, neither faked.

**`soft_purge` / `check_process_code` -> O4d.** The erly host exposes no purge
op, so C7 wires no purge path and neither regresses nor relies on
`CodeServer::soft_purge`'s known-non-conservative `spawn_intent` proxy. The
live-frame-correct scan lands in O4d (the introspection substrate); when the
dynamic surface eventually moves onto the host, the purge path wires the O4d
call.

**Real-`.beam` proof.** `tests/code_server_roundtrip.rs` compiles a module with
the `mise`-pinned `erlc` (29.0.1), serves its bytes through the host over the
`{code_call, ...}` protocol, then parses + lowers + registers + RUNS the served
bytes (`c7_target:answer/0 -> 42`) -- proving the host returns runnable
bytecode, not an opaque blob. A second leg drives `all_loaded` through
`reply_gen_call`. Like C3 the round-trip test takes `dreamvm-sched` (+ loader /
ir) as dev-deps only; production never edges host-runtime -> sched.

#### C8 -- `group_leader` io device host + supervisor: LANDED

`SupervisedIoHost` (`src/io_host.rs`) is the C8 wiring: the third in-process
host on the `NodeSubstrate` seam (ADR 0015 roadmap Tier 1). It mirrors
`SupervisedCodeHost` -- a `RustProcess` supervisor whose `ProcessTable` pid
`group_leader` binds to, a tokio drive task owning the erly
`erly_io_host_core::IoHost` + a `DreamSubstrateTx`, and the same two-step
`new()` / `start()` mint-then-Register construction. Re-exports `IoSink` +
`IoRequest` so a consumer supplies the device backend (a `Box<dyn IoSink>`,
wrapped in a `BoxedSink` delegating newtype).

**What it serves -- the io_protocol (a plain message, NOT gen_call).** Unlike
C3/C7, the io protocol is a plain `!` message: peers send `{io_request, From,
MRef, Request}` to the device pid, and the device replies with a SEND of
`{io_reply, MRef, Status}` back to `From` (`stdlib/src/io.erl::io_request`,
`kernel/src/group.erl`). So inbound terms lift to `SubstrateEvent::Message`
(no gen_call decode), `IoHost::handle_event` decodes the envelope, renders the
chardata to the `IoSink`, and replies via `tx.send` -> `HostOp::Send` -- the
`reply_gen_call`/`HostOp::Reply` path is NOT used. This unblocks the OTP
group_leader I/O path: a process whose group leader resolves to this device
pid has its `io:put_chars`/`io:format` traffic decoded + answered by the real
device protocol.

**The Decision-2a `HostOp::Send { from }` widening (C8's one seam delta).**
Because the reply is a SEND (not a gen_call reply), `HostOp::Send` now carries
`from: Pid` filled with the host's own (group_leader) pid -- a pure DREAM
change, NO erly change (the trait's `send(target, message)` is correctly
senderless; the reply target lives in the payload's `From`). `DreamSubstrateTx`
records the host's self-pid on its first `spawn_local` (`record_self_pid`,
which `IoHost::with_substrate` triggers) and stamps every `send` with it
(`send_from`). The C2 drain's `apply_host_send` takes `from`: the local
mailbox arm ignores it; the remote arms thread it into `queue_host_dist_send`
as the dist `From`, retiring the node-local sentinel for the host case (so a
cross-node `{io_reply, ...}` names the real device process).

**prim_tty reconciliation (additive device front door).** DREAM's existing
`io:format` output (`dreamvm-bif-erlang::io_format`) keeps its fast path
(direct stdout/stderr for GL-less processes) and its best-effort custom-GL
send; the `prim_tty` NIF surface is the terminal device backend, unchanged.
This host is the **device front door for the group_leader I/O protocol** -- a
process pointed at this device gets a real `{io_reply, ...}` round-trip. It is
ADDITIVE: there are not two conflicting output paths (fast path = no-custom-GL
shortcut; this host = the protocol device a custom GL routes through).
Migrating the BIF custom-GL send to *await* this device's reply (the
synchronous round-trip the `io_format` doc defers) is a follow-on needing the
BIF to trap on the reply -- the same scheduler-callback shape C9/C10 sequence.
C8 wires the device + records the migration, exactly as C7 did with ADR 0010.

**Real round-trip proof.** `tests/io_device_roundtrip.rs` `!`s a raw
`{io_request, From, MRef, {put_chars, unicode, "Ahoy"}}` to the device pid
against a REAL `Scheduler` + REAL erly `IoHost` + REAL `DreamSubstrateTx`, and
asserts BOTH the capturing `IoSink` rendered "Ahoy" (the device did the work)
AND `{io_reply, MRef, ok}` round-tripped into the caller's mailbox + unparked
it (the Decision-2a `HostOp::Send` path). Like C3/C7 it takes `dreamvm-sched`
as a dev-dep only; production never edges host-runtime -> sched.

#### C10 -- `global_name_server` registry host + supervisor: LANDED

`SupervisedGlobalHost` (`src/global_host.rs`) is the C10 wiring: the local
`global` name registry served over the seam, the first host that forces the
authoritative-read query hatch. The supervisor + drive-task topology mirrors
the code / io hosts (a `RustProcess` whose pid `global_name_server` binds to, a
tokio drive task owning the erly `GlobalHost` + a `DreamSubstrateTx`). Two C10
specifics:

- **The drive task owns the gen_server-protocol decode.** Unlike file / code /
  io (whose erly hosts expose `with_substrate` + `handle_event`), erly's
  `GlobalHost` is a pure registry *struct* with direct methods. So the C10
  drive task decodes the `global` `'$gen_call'` protocol itself (`{register,
  Name, Pid}` -> `yes`/`no`; `{unregister, Name}` -> `ok`; `{whereis_name,
  Name}` -> pid|`undefined`; `{send, Name, Msg}`) and dispatches to the core,
  passing the query-wired Tx as the substrate the core consults for liveness +
  routing. An unsupported request (the cluster-protocol calls erly's local-node
  core defers) replies `{error, not_supported}` -- loud, never a silent hang.

- **The `SubstrateWiring.query_tx` is `Some` for this host.** The drive task
  builds its Tx with `DreamSubstrateTx::with_query(sched.substrate_query_sender())`
  so the registry's `global:where/1` liveness gate reads the authoritative
  `ProcessTable` over the `SubstrateQuery` hatch (the request/reply mirror of
  the `HostOp` drain), not the push-only snapshot. The file / code / io hosts
  pass `query_tx: None` and keep the snapshot path.

**Real round-trip proof.** `tests/global_name_server_roundtrip.rs` drives a
`{register, my_service, Pid}` -> `yes`, a `{whereis_name, my_service}` -> the
pid, and a re-register of the same name to a LIVE pid -> `no` (the decisive
leg: the `no` is produced by `register_name`'s `where/1` gate calling
`is_process_alive` over the `SubstrateQuery` hatch, reading the real table) --
all against a REAL `Scheduler` + REAL erly `GlobalHost` + REAL query-wired
`DreamSubstrateTx`. The hatch round-trip itself is unit-proven in
`dreamvm-node-substrate/tests/substrate_query.rs`. Dev-dep on `dreamvm-sched`
only, as C3/C7/C8.

#### C11 -- `net_kernel` host + nodeup/nodedown forwarding: LANDED

`SupervisedNetKernelHost` (`src/net_kernel_host.rs`) is the C11 wiring: the OTP
`net_kernel` gen_server moved onto the substrate, the host that forces the
inbound node-up/down `SubstrateEvent` surface. The supervisor + drive-task
topology mirrors the global host (a `RustProcess` whose pid `net_kernel` binds
to, a tokio drive task owning a `DreamSubstrateTx` + the live-node set + the
host's `monitor_nodes` subscribers). C11 specifics:

- **No `erly-net-kernel-host-core` crate exists.** erly's `erly-net-kernel` is a
  sans-io *codec* over the query surface, not a substrate host loop. So -- like
  the global host -- the drive task owns the net_kernel gen_server protocol
  itself: it serves the read-only state queries (`nodename` / `get_state` /
  `ticktime` / `get_net_ticktime` / `longnames`) from host config, plus a
  host-level `{monitor_nodes, Flag}` subscribe/unsubscribe. The
  connection-control surface (`connect` / `disconnect` / `new_ticktime` /
  `setopts` / `getopts` / `allow` / kernel-spawn) replies `{error,
  not_supported}` -- loud, never a silent hang -- and stays owned by DREAM's
  existing dist control until a consumer needs net_kernel-as-controller.

- **The seam delta -- nodeup/nodedown forwarding (the producer wiring).** The
  scheduler's `DistEvent::NodeUp`/`NodeDown` drain arm
  (`dreamvm-sched/src/run_loop/{drain,helpers}.rs`,
  `forward_node_event_to_net_kernel`) delivers a `{'$nodeup', Node}` /
  `{'$nodedown', Node, Reason}` sentinel into the registered `net_kernel`
  mailbox, additive to (not replacing) the existing emulator `monitor_nodes`
  fan-out, and a no-op when no host is registered. The tags are the shared
  contract on the seam crate (`dreamvm_node_substrate::{NODEUP_FORWARD_SENTINEL,
  NODEDOWN_FORWARD_SENTINEL}`). The host lifts the sentinel to a
  `SubstrateEvent::NodeUp`/`NodeDown`, updates its node set, and fans
  `{nodeup, Node}` / `{nodedown, Node}` to each host subscriber via
  `HostOp::Send`. Reuses the existing mailbox-delivery primitive (applied under
  `&mut ProcessTable` at the existing drain arm), so no new scheduler channel
  and ADR-0014-safe. `SubstrateWiring.query_tx` is `None` (push-only host).

**Real round-trip proof.** `tests/net_kernel_roundtrip.rs` drives a
`{monitor_nodes, true}` -> `ok` host subscribe, then a real
`Scheduler::apply_dist_events([NodeUp{peer}])` -> forward -> host ->
`{nodeup, peer}` to the subscriber, and the symmetric `NodeDown` ->
`{nodedown, peer}`, plus a `nodename` state query -- all against a REAL
`Scheduler` + REAL `SupervisedNetKernelHost` drive task. Dev-deps on
`dreamvm-sched` + `dreamvm-resources` (the `DistEvent` producer input), as
C3/C7/C8/C10.

#### C9 -- `erpc` spawn-request host + the SPAWN_REPLY requester widening: LANDED

`SupervisedErpcHost` (`src/erpc_host.rs`) is the C9 wiring: erly's
`erly_erpc_host_tokio::ErpcHost` (the substrate-generic `erpc:execute_call/4`
handler) moved onto the substrate, the host that forces Decision 2b's
real-requester SPAWN_REPLY. It is the cluster-path host -- it closes the C-series.
C9 specifics:

- **The inbound is a typed `SpawnRequest` channel, not the mailbox.** An erpc
  spawn request is a dist-protocol *event* (`DOP_SPAWN_REQUEST`), not a `!`
  message, so the supervisor `RustProcess` carries no registered name and no
  mailbox protocol; inbound requests arrive on a typed `ErpcHostHandle.forward`
  channel and the drive task feeds them to `ErpcHost::handle_event`
  (`SubstrateEvent::SpawnRequest`). The drive task drains completed results
  (`ErpcHost::drain_results` -> `exit(work_pid, {Ref, return|error, ...})`) on
  each inbound event and on a short tick. The push-only host passes
  `query_tx: None`.

- **The seam delta -- `HostOp::SpawnReply { requester }` (Decision 2b).** OTP's
  `{DOP_SPAWN_REPLY, Ref, To, Flags, From}` `To` is the requester pid, not
  recoverable from the correlation `Ref`. erly's widened
  `NodeSubstrate::reply_spawn_request(request_ref, requester, response)` (erly
  ADR 0035) threads it; `DreamSubstrateTx` forwards it into the widened
  `HostOp::SpawnReply { requester }`; the C2 drain
  (`dreamvm-sched/src/run_loop/drain.rs`) fills `PendingDistSpawnReply.to` with
  that real requester (and `peer_node` from its node), mirroring the BEAM-native
  `DistEvent::SpawnRequest` builder. This deletes the C2-reserved
  INCOMPLETE-by-design sentinel (`Pid::new(ref.node(), 0, 0, 0)`), which would
  have routed the reply to a non-existent pid and hung the requester's
  `receive {spawn_reply, Ref, ...}` -- the exact failure the seam exists to kill.

- **The scheduler-side erpc-MFA forward is the follow-on.** Routing an inbound
  `DistEvent::SpawnRequest` whose MFA is `erpc:execute_call/4` onto
  `ErpcHostHandle.forward` (instead of `apply_dist_spawn_request`) at the daemon
  dist drain is the producer wiring, sequenced with daemon host-boot registration
  (the same "no daemon wiring yet" status as the C7/C8/C10/C11 hosts, all of
  which land host + roundtrip test first). The host + the seam it drives land
  here, proven end-to-end against a real `Scheduler`.

**Real round-trip proof.** `tests/erpc_spawn_reply_roundtrip.rs` forwards a real
inbound `erpc:execute_call/4` `SpawnRequest` from a PEER-node requester through a
REAL `SupervisedErpcHost` drive task + REAL `Scheduler`, then asserts the queued
`PendingDistSpawnReply.to` is the real requester pid (and `peer_node` its node)
-- NOT the node-local sentinel -- the resolve-not-hang Decision 2b guard. The
monitor-down result unwrap (`{Ref, return, V}` exit) is BEAM-native dist
machinery proven by `dreamvm-node/tests/daemon_spawn_reply_monitor.rs`.

- **Host-task overload protection / backpressure tuning.** Engineering reason:
  the acceptance workload (counter + PubSub + Presence, DB-free) does not push
  the pg host into overload; a backpressure policy with no load to validate it
  against would be untested. Folds into the v0.6 cluster-ops hardening pass.

## Host-task panic surfacing

Every host runs its event loop as a tokio task. Those tasks are spawned through
`supervise::spawn_supervised(runtime, service, fut)`, which owns the task's
`JoinHandle` in a sibling watcher and, on a panic, logs a structured
`tracing::error!` with the service name and the panic payload. Before this, each
site spawned with a bare `runtime.spawn(...)` and dropped the handle, so a
panicked host task vanished silently -- the task's channels closed and peers saw
only a closed channel with no reason.

This is deliberately *not* a restart supervisor: the crate ties a host task's
lifetime to its `RustProcess` (`Supervised*::Drop`), and there is no tokio-side
restart loop to hook. `spawn_supervised` makes the existing failure signal ("the
task is gone, its channels closed") *observable* rather than silent; a restart
policy folds into the same v0.6 cluster-ops hardening pass as backpressure.

## Dependencies (v0.5)

- `dreamvm-term` (workspace, layer 4) -- `Term`, the `RustProcess::handle_message`
  signature surface on `SupervisedPgHost`.
- `dreamvm-rust-process` (workspace, layer 7) -- the supervising DREAM process
  (`RustProcess` impl; `spawn_rust_process` registers it in the `ProcessTable`).
- `dreamvm-atom-table` (workspace, layer 5) -- the VM's shared `AtomTable`, held
  by `SupervisedPgHost` so `handle_message` resolves the inbound REG_SEND DREAM
  term against the same interned atoms the coordinator's router used.
- `dreamvm-distribution` (workspace, layer 8) -- `term_conv::dream_to_etf`, the
  DREAM-term -> `erly_etf::Term` conversion `SupervisedPgHost::handle_message`
  runs before feeding an inbound REG_SEND into the host's peer-broadcast state
  machine. Same-layer edge (both at layer 8), no cycle.
- `erly-pg-host-tokio` (workspace) -- the host scope server being adapted, plus
  the erly types its API speaks: `erly-node-tokio` (`Node`, `AsyncMailbox`,
  `MailboxEvent`), `erly-etf` (`Term`), `erly-symbols` (`Pid` / `Ref` / `Atom`).
- `erly-file-host-core` (workspace, ADR 0015 C3) -- the substrate-generic
  `file_server_2` host DREAM drives directly (BYO substrate; NOT the
  `-blocking` / `-tokio` bridges).
- `erly-code-host-core` (workspace, ADR 0015 C7) -- the substrate-generic
  read-only `code_server` query host (`get_object_code` / `all_loaded` /
  `is_loaded`), same BYO rationale as the file host.
- `erly-erpc-host-tokio` (workspace, ADR 0015 C9) -- the substrate-generic
  `erpc:execute_call/4` spawn-request handler `SupervisedErpcHost` drives. Its
  substrate-neutral `handle_event` / `drain_results` API runs against
  `DreamSubstrateTx`; the `erly-node-tokio` it pulls is for the (unused) concrete
  `handle_node_events` bridge only.
- `dreamvm-node-substrate` / `dreamvm-etf` / `dreamvm-process` (ADR 0015 C3/C7)
  -- the `DreamSubstrateTx` + `HostOp` the drive tasks push, the etf <-> DREAM
  term conversion at the mailbox boundary, and the `PidGenerator` the substrate
  mints from.
- `tokio` (workspace) -- runtime handle (`block_on` for query replies, `spawn`
  for the host task) + channels for the async<->sync bridge.
- `thiserror` (workspace) -- the `HostRuntimeError` enum.

### Reconciliation vs the S0 dep list

The S0 scope listed `dreamvm-error` and `dreamvm-sched` as deps; the C6
implementation drops both, per the simplicity discipline (no deps we do not
use):

- `dreamvm-error` (`Exception`) is not used: errors at this seam are the
  crate-local `HostRuntimeError` (the host is a supervision/bridge adapter, not
  an interpreter surface that raises `Exception`). Conversion to a BEAM
  exception, if any, is C7's job at the BIF boundary.
- `dreamvm-sched` is not used: the bridge is a `std::sync::mpsc` the scheduler
  *drains* (`PgHostEvents::drain`), so the dependency edge runs scheduler ->
  host-runtime (downward, the consumer side), not host-runtime -> sched. A
  host-runtime -> sched edge would be a needless coupling and would not change
  the layer (both at the consumer's reach). The scheduler holds the
  `PgHostEvents` and drains it; this crate exposes the receiver and never names
  `dreamvm-sched`.

`erly-node-tokio` / `erly-etf` / `erly-symbols` are added as explicit deps: they
appear in `erly-pg-host-tokio`'s public API (`Node`, `Term`, `Pid`/`Ref`/`Atom`)
that the handle/task surfaces speak, so they are direct, not transitive-only.

## Definition of done

- [x] `erly-pg-host-tokio` host scope server runs as a supervised tokio task
      (`PgHostHandle::spawn` builds a Mode-A `Node` + `PgHost` and spawns
      `task::run` onto the runtime).
- [x] Host-task lifecycle owned by a `dreamvm-rust-process`
      (`SupervisedPgHost`: a `RustProcess` whose `Drop` sends `Shutdown`, tying
      the task's lifetime to the DREAM process -- start via `spawn_rust_process`,
      shutdown on exit; restart-on-crash is the standard `dreamvm-process`
      respawn of the supervising process, which re-runs `spawn`).
- [x] Async-host <-> sync-BIF bridge implemented (commands in over a
      `tokio::sync::mpsc` + per-call `oneshot` reply the handle `block_on`s;
      events out over a `std::sync::mpsc` the scheduler drains, modelled on A7's
      `dreamvm_resources::socket_delivery`).
- [x] Handle surface consumed by `dreamvm-bif-pg` C7 (host scope + local BIFs:
      `join` / `leave` / `monitor_scope` / `monitor` / `demonitor` /
      `get_members` / `which_groups` / `get_local_members`; peer-broadcast via
      `peer_connected` / `peer_disconnected`).
- [x] **(H1) `join` / `leave` take `Vec<ErlPid>` and delegate to
      `PgHost::join_many` / `leave_many`** (OTP-atomic list semantics: validate
      locality for all pids before mutating; `not_joined` only when none were
      members). A non-local pid surfaces as the typed
      `HostRuntimeError::PidNotLocal { pid }` -- the task identifies the first
      non-local pid via the node identity (erly's `PgHostError::PidNotLocal`
      carries none) so the pg BIF builds OTP's `error:{nolocal, Pid}` without
      string-matching a flattened message (the Z3-flagged smell).
- [x] Peer connect/disconnect receive-end wiring: `peer_connected` ->
      `PgHost::handle_peer_connected`, `peer_disconnected` ->
      `PgHost::handle_peer_disconnected`, as handle entry points the node
      coordinator (C3 pool / C4 nodedown) calls. (C6 shipped this seam.)
- [x] **Remote-view sync over REG_SEND wired (C7).** C7 adds
      `PgHostHandle::enable_peer_broadcast` (flips the host into peer-broadcast
      mode + registers the scope name on the host's erly node) and
      `PgHostHandle::peer_message` (an inbound protocol term ->
      `PgHost::handle_peer_message`). `SupervisedPgHost::handle_message`
      converts an inbound REG_SEND DREAM term (delivered by
      `dreamvm_distribution::router` to the scope-name-registered host process)
      to ETF and forwards it via `peer_message`. The outbound leg is
      `DreamNode::send_pg_protocol` / `broadcast` (REG_SEND to the scope name on
      a peer); the L9 coordinator owns the optional `PgHostHandle` and drives
      `peer_connected` on dial/accept + `peer_disconnected` on nodedown.
- [x] **Self-initiated outbound capture wired (ERLY-4) -- convergence closed.**
      The host's *self-initiated* sends (its `on_discover` `local_data` reply,
      the mutual discover-back, the `broadcast_update` join/leave fan-out, the
      discover-on-connect probe) are produced inside the host's Mode-A erly node,
      which has no peer transport, so erly previously dropped them silently. The
      host task now calls `Node::enable_outbound_capture` and, each service
      cycle, drains `Node::drain_captured_outbound` (the new erly seam),
      forwarding each captured send as a [`PgOutbound`] over a `std::sync::mpsc`
      (the outbound twin of [`PgHostEvents`], surfaced as [`PgOutboundEvents`]).
      The L9 coordinator drains that receiver in its drive paths and re-emits
      each as a REG_SEND to the scope name on the peer. This closes the
      cross-node convergence loop that C7 could not prove: two live DREAM nodes
      now learn each other's pg members over the wire
      (`dreamvm-node/tests/pg_cross_node_convergence.rs`, the load-bearing
      two-node test).
- [x] Depends on ERLY-1 (peer-broadcast in `erly-pg-host-tokio`) and C3
      (multi-peer pool); sequenced after both.
- [x] All workspace gates green (fmt, clippy, build, test, check-layers).
- [x] Scope doc flipped to `Status: ready` with the ADR-0005 release-readiness
      walk clean.

## Command contract: queries vs best-effort controls

`PgHostHandle` exposes two distinct kinds of command, and they make different
promises about what their return value means.

- **Query methods** (`join`, `leave`, `monitor_scope`, `monitor`, `demonitor`,
  `get_members`, `get_local_members`, `which_groups`) carry a `oneshot` reply
  the handle `block_on`s. Their `Ok`/`Err` *is* the host-side outcome: a
  `PgHostError` (e.g. a non-local pid) surfaces as the typed
  `HostRuntimeError` the BIF turns into the OTP exception. These are the paths
  whose result the caller must inspect.

- **Peer-control methods** (`enable_peer_broadcast`, `peer_message`,
  `peer_connected`, `peer_disconnected`) are **best-effort fire-and-forget**.
  They only enqueue a `HostCommand`; there is no reply path. The
  `Result<(), HostRuntimeError>` they return signals *one* thing -- whether the
  command channel was still open (`Ok`) or the host task is gone
  (`Err(HostGone)`). It does **not** report host-side success. Once the command
  crosses into the task, any host-side error is intentionally dropped and the
  host degrades to a safe local-only state:
  - `enable_peer_broadcast`: a failed scope-name register (e.g. a duplicate)
    leaves the host local-only rather than crashing the task.
  - `peer_message`: a non-protocol or undecodable inbound term is dropped. This
    matches OTP's `data_publisher` catch-all `handle_info/2`, which returns
    `{noreply, State}` for an unrecognised message rather than crashing the
    scope `gen_server` (`lib/kernel/src/data_publisher.erl`).
  - `peer_connected` / `peer_disconnected`: a malformed node name is ignored;
    the underlying `handle_event(NodeUp)` / `handle_peer_disconnected` are the
    `{nodeup, Node}` / `{nodedown, Node}` info messages OTP's pg services as
    casts with no reply (`lib/kernel/src/pg.erl`).

  This is deliberate: these four entry points model OTP info/cast messages, not
  `gen_server:call`s, so adding a reply path would diverge from the semantics
  they mirror. The production coordinator call sites in `dreamvm-node` discard
  the result (`let _ = host.peer_connected(...)`) precisely because the only
  actionable error is `HostGone`, which the supervising process already owns.

## C4 nodedown wiring seam (for C4 / C7)

C6 is built off the C3 multi-peer pool; C4 (concurrent nodedown drive) may land
concurrently. The host-runtime cannot depend on `dreamvm-node` (layer 9, above
this crate at 8), so the wiring direction is L9 -> L8: the node coordinator (or
C7's BIF glue) calls `PgHostHandle::peer_connected` /
`peer_disconnected(node_name)` from its peer-connect / nodedown path. C3 exposes
the peer-event surface (`DreamNode::poll_all`'s `closed` collection is the C4
hook point); C4 / C7 thread each `closed` node name into
`peer_disconnected(...)`. The handle takes a plain node-name `&str`, so it is
agnostic to whether C4 has merged: the caller (coordinator) owns the
`PeerConnection` -> name extraction. This crate ships and tests the receiving
end (the commands reach the host and drive the remote-view sync) and leaves the
L9 call sites to C4 / C7.

## Monitor DOWN forwarding (member departure)

Member-pid departure is handled *inside* the host task, not via DREAM-side DOWN
plumbing: `PgHost::ensure_monitored` monitors each joined member via the host's
own erly `Node`, and a member's exit fires a `MailboxEvent::MonitorDown` the
task services (auto-removing the member + notifying subscribers). So no
DREAM-supervisor -> host-task DOWN forwarding is required for member removal.
The one remaining wire is delivering harvested `HostEvent` notifications into
DREAM subscriber mailboxes: C7 drains `PgHostEvents` each scheduler slot,
converts each `HostEvent.notification` (an `erly_etf::Term`) to a DREAM term,
and enqueues it to `HostEvent.subscriber`'s mailbox.

## Resolved questions

- **Single host process vs one per pg scope** (confirmed during C6): one host
  process owns one scope task. `PgHostHandle::spawn` takes the `scope` atom and
  spawns one task / one `PgHost` / one erly `Node` per call, supervised by one
  `SupervisedPgHost`. The acceptance workload (Phoenix.PubSub + Presence on the
  default `pg` scope) needs exactly one scope; multi-scope (Phoenix.PubSub
  shards) would be N independent `spawn` calls, each its own supervised process,
  with no shared state to coordinate -- so the single-scope shape generalises
  cleanly without a multi-scope abstraction here (which would be a single-user
  costume today, per simplicity.md).
- **Where the host's erly `Node` comes from** (decided during C6): the host task
  builds its *own* Mode-A erly `Node` (`Node::new`: no listener, no EPMD) under
  the DREAM node's name. `PgHost` is built on `erly_node_tokio::Node` (member
  monitoring, subscriber-notification delivery, peer protocol sends), and the
  DREAM coordinator (`dreamvm-node`) wraps `dreamvm-distribution` for the *wire*
  transport rather than exposing an `erly-node-tokio::Node`. The host node's
  identity matches the DREAM node's name so the local DREAM member pids the BIFs
  hand in pass `PgHost`'s `ensure_local` check (`pid.node() == node.name()`).
  The host node uses creation 1 (not the `nonode@nohost` / 0 boot sentinel), so
  the host pid + member pids that ride the wire in captured outbound sends
  (ERLY-4) pass through the coordinator's C4c encode-time resolver untouched --
  the latent "host name diverges from the coordinator's registered identity"
  footgun is the same one C4c's `PidGenerator` resolution owns (see
  `docs/crates/dreamvm-node.md` "Added at v0.5 C4c").

## v0.8: the native service tier (C1 + C1b)

- **`gen_server_host.rs` -- `spawn_gen_server<G>`** (C1): the default
  service home. Atomic pid+name mint, `G::init` on the caller thread
  (panic-caught -> the `init_it`-faithful teardown with a typed
  truncated reason), a tokio drive loop threading mailbox terms
  through the erly genserver core (classify / dispatch_event /
  apply_outcome / dispatch_continue), receive/init timeouts over the
  A6 substrate timer op, P2-supervised ({rust_panic, Msg} to peers).
  Known bounds (documented in-module): mandatory name registration
  (anonymous variant is a follow-up); shutdown reason is `shutdown`
  (exact exit-reason forwarding is a follow-up).
- **`gen_supervisor_host.rs` -- `spawn_supervisor`** (C1): the OTP
  supervisor over erly-supervisor-host-core (adjudicated NO GAP vs
  supervisor.erl) with the SpawnChildRequest child-spawn seam
  (factories run on the scheduler under catch_unwind at BOTH layers),
  restart-intensity accounting, `auto_shutdown` threaded (C1b).
  simple_one_for_one dynamic-add is a follow-up.
- **`supervisor_spec.rs` -- `SupervisorSpec` / `Child`** (C1b): the
  authoring sugar. Typed child constructors (native gen_server /
  nested supervisor / BEAM {M,F,A}), OTP-cited defaults + build-time
  bad_combination rejection; lowers onto spawn_supervisor with no new
  semantics. BEAM children + simple_one_for_one reject typed
  NotYetSupported (riding C3 / the C1 follow-up).

## v0.8: the Node handle (C3)

- **`node.rs` -- `Node`**: the off-VM caller's typed door into a
  running VM -- the ergonomic, `Encode`/`Decode` surface over the raw
  `Scheduler::eval_handle()` `EvalHandle`. Cheap-clone, `Send`.
  - `Node::eval` (async): encodes the args through the codec, mints a
    channel alias, awaits ingress capacity (the A4 bounded-lane
    backpressure), then awaits the reply under a caller timeout,
    cancelling + killing the runner on expiry. `Node::eval_blocking`
    is the thread-tier twin (plain blocking receive, no timeout). Both
    decode `{Ref, Outcome}` into the requested Rust type and map the
    `{'EXIT', Reason}` OTP-`catch` crash shape to `EvalError::Crashed`
    (the same value/crash ambiguity `HostOp::ApplyMfaNative` carries).
  - `Node::call<R: Request>` / `call_blocking`: builds the OTP 24+
    alias-form `{'$gen_call', {From, [alias|Ref]}, encode(Req)}`
    envelope (`HostOp::Call` registers the reply channel alias then
    sends the envelope to the resolved server), the server's ordinary
    `gen:reply` routing the alias-tagged reply back through the channel
    alias to the off-VM caller (the `reply_gen_call` local-alias fix),
    decoded into `R::Reply`. Caller owns the timeout (reuses
    `CancelEval` to unregister the alias).
  - `Node::send` over `IntoDest`: fire-and-forget `!` (a gen_server
    sees `handle_info`). `EvalHandle` carries a synthetic off-VM caller
    pid (the send origin / envelope `From`; the alias is the reply
    route, so this pid is never a reply target).
  - The reply detaches off-heap before crossing the channel to the
    off-VM thread (the boundary-detach discipline).
- **Enabled by the `reply_gen_call` local-alias fix** (its own commit):
  `reply_gen_call` routed a LOCAL caller's `[alias|Ref]` reply straight
  to the caller pid's mailbox -- a fidelity divergence (OTP `gen:reply`
  does `Alias ! {Tag, Reply}` REGARDLESS of locality; the shortcut both
  delivered a post-timeout late reply as mailbox garbage where OTP drops
  it, and left the channel-alias route unreachable locally). Fixed to
  key on the tag shape: an `[alias|Ref]` tag routes to the alias ref
  (local -> `SendDest::LocalAliasRef` through the alias registry; remote
  -> dist `DOP_ALIAS_SEND`); a bare-Mref tag keeps its pid delivery (the
  C2-pinned in-scheduler `gen_server:call` shape, untouched).
- **Deferred to a further C3 follow-on, gated on ONE enabler**:
  `Node::spawn_gen_server`, the `{global,_}`/`{via,_,_}` resolver (via
  `Mod:whereis_name` eval), the `dreamvm-test` facade cluster
  (`assert_received`/`assert_no_message`/`drain`/`vm.kill`), and the
  eval/call bench + the idle-wake `Notify` + the `06-imports` re-pin.
  The shared enabler: `HeadlessVm` must run its scheduler thread UNDER a
  tokio runtime (`Handle::enter()`). Today it drives pure BEAM only, so
  a gen_server drive task has no runtime (spawn), `do_park_for_io`'s
  `tokio::select` on an ingress `Notify` is unreachable (it falls back
  to the `thread::sleep` backstop -- so the Notify would not help
  latency, and a wall bench is backstop-dominated), and async BIFs run
  inline. Landing the runtime enabler unblocks all four at once.

## v0.8: embedded mode -- `Dream`/`DreamConfig`/`stop` (E7)

The public embedding surface (`14-embedding.md`): DREAM as a crate a Rust
binary links, the way SQLite links into an app. `embed.rs` promotes the
internal `HeadlessVm` mechanics to `Dream::start` / `DreamConfig` / `Dream::stop`.

- **Crate home = here (layer 8), not `dreamvm` (7) or `dreamvm-cli` (9).**
  `Dream::start` composes the layer-7 boot wiring
  (`dreamvm::Vm::build_persistent_scheduler`) with the layer-8 `HeadlessVm`
  wrapper + `Node`. It cannot live in `dreamvm` (7): a `Node` cannot be named
  from layer 7 (the same reason `HeadlessVm` is here). It deliberately does NOT
  live in `dreamvm-cli` (9): that crate sets a `#[global_allocator]` in its
  LIB, and `14-embedding.md`'s idle-cost contract forbids a library allocator
  imposition on the embedder ("jemalloc is a CLI-binary default, not a library
  imposition -- the host's allocator choice stands"). This crate sets no global
  allocator. The new prod edge `dreamvm-host-runtime (8) -> dreamvm (7)` is
  downward; `dreamvm`'s reciprocal dep is DEV-only, so the graph is acyclic in
  production and check-layers stays green.
- **The two runtime-ownership modes** are inherited verbatim from `HeadlessVm`:
  DREAM owns its runtime (default) or the host lends one via
  `DreamConfig::tokio_handle(h)`. `Dream::start` builds the transient
  `dreamvm::Vm` on a dedicated thread so the `Vm`'s (unused) current-thread
  tokio runtime is dropped OFF any caller async context -- `start` is a
  first-class call from an embedder's async `main`, and dropping a tokio
  `Runtime` in an async context panics.
- **panic=unwind boot check**: `Dream::start` refuses `panic = "abort"` via
  `cfg!(panic = "abort")` (a whole-binary codegen property, so an embedder
  building `-C panic=abort` compiles this crate with it too) -- the same refusal
  `dreamvm build` makes, at start time for an embedder's own build.
- **One `Dream` per process**: a process-global guard; a concurrent second
  `start` returns `BootError::AlreadyRunning`; a sequential start after `stop`
  succeeds (the per-VM statics are quiescent).
- **`DreamConfig::erl_libs(..)` -- BEAM code on the embedded code path.**
  Without it the embedded VM's module set is EMPTY: not `lists`, not
  `gen_server.beam`, not `erl_eval` -- native Rust processes and nothing else.
  That is the intended "Lua mode" floor, but it is a surprise for an embedder
  who expects to reach OTP, so the knob is explicit: a `:`-separated list of
  OTP-style LIBRARY dirs (the `ERL_LIBS` rule -- each entry holds `<app>/ebin`
  children, so an OTP install is `<root>/lib`, and Elixir rides the same list).
  Modules lazy-load from it exactly as in the daemon. It makes code *reachable*,
  not *started*: no application controller, no OTP application, no `.boot`
  script (see the Elixir note below).
- **Runtime code definition works, in-process, with no toolchain.** With a code
  path, an embedder can *write BEAM code into its own VM at runtime*: `erl_scan`
  -> `erl_parse` -> `compile:forms/2` -> `erlang:load_module/2`, the OTP
  compiler executing INSIDE DREAM, no `erlc` and no files -- and the module it
  just defined can `gen_server:call` a native Rust gen_server registered on the
  same VM. The whole round trip is pinned by
  `tests/embed_runtime_compile.rs`. The heterogeneous term arguments this needs
  (a token list, an options list) are why `Node::eval_blocking_terms` exists
  alongside `Node::eval_blocking<T, A: Encode>`, which is generic over ONE arg
  type and cannot express them.
- **Elixir seam (measured).** DREAM runs Elixir's EVALUATOR on this profile --
  `Code.eval_string`, including `Enum`, bindings, interpolation, and a
  `GenServer.call` straight into a native Rust server. It does NOT run
  `defmodule` / `Code.compile_string`: those read an `elixir_config` ETS table
  that the **`:elixir` application** creates, and starting an application needs
  an application controller this profile does not boot
  (`application:ensure_all_started(elixir)` -> `noproc` on
  `application_controller`). A BOOT-PROFILE gap, not a capability gap -- filed,
  not worked around.
- **Headless profile only.** `DreamConfig::headless()` (rung 1: embedded logic +
  native supervision, no distribution) is fully delivered. The full
  cluster-citizen profile (`DreamConfig::node(name, cookie)`, rung 2) and the
  `schedulers(n)` knob are NOT shipped: they need the daemon's distribution /
  multi-scheduler-serving machinery, which the promoted headless seam excludes
  (`headless.rs`: "minus distribution / EPMD / signal handling"). Not stubbed;
  routed to a follow-on when that machinery is promoted. The feature-gate
  footprint documentation + the idle-cost floor publication (headless-no-OTP vs
  full embedded stdlib) ride that same follow-on, since half the comparison is
  the OTP profile.
