# `file_server_2` host seam -- investigation (2026-06-12)

<!-- STATUS: RESOLVED -->
<!-- The NodeSubstrate-over-ProcessTable seam this doc identified as missing
     was built (ADR 0015 C1-C6, see the UPDATE section below). Chain-A P0
     is proven by test "prove Chain-A P0 -- get_supervised_procs/0 enumerates
     file_server_2". The remaining Chain-A work (file_io_server streaming
     open path, daemon boot wire-up) is tracked in backlog.md Chain-A
     remainder. The investigation's diagnosis section is preserved as
     archaeology explaining WHY the substrate seam was the right fix. -->
<!-- Groomed: 2026-06-13 -->

**STATUS: RESOLVED (investigation exit taken; substrate built)**

The `NodeSubstrate` gap this doc identified was the correct diagnosis.
ADR 0015 built the seam (C1-C12: `DreamSubstrateTx`, `DriveRustProcess`,
`SchedulerIo::rust_hosts`, `install_file_server_2`, and the supervised
host boot path). Chain-A P0 is proven. See the UPDATE section at the top
of this file body for the landing summary. The remaining open items
(file_io_server `{open}` decode, daemon boot wiring) are in `backlog.md`
"Application / OTP -> Chain A remainder".

---

## UPDATE (2026-06-13): the seam + the install path landed

The `NodeSubstrate`-over-`ProcessTable` seam this doc called for was built
(ADR 0015 C1-C12; `SupervisedFileHost` + the round-trip test). This session
closed the *remaining* integration gap below it: **nothing drove the supervised
host's mailbox under the scheduler run loop**, so a real boot still raised
`noproc` (reproduced via `net_adm_host_file_probe` un-ignored). What landed:

- `dreamvm-rust-process::DriveRustProcess` -- an object-safe drive surface
  erasing `RustProcessHost<T>` so the scheduler can hold a heterogeneous host
  set.
- `dreamvm-sched`: `SchedulerIo::rust_hosts: Vec<Box<dyn DriveRustProcess>>`,
  `Scheduler::install_rust_host`, and a `run_one` `drive_rust_hosts` pass
  (alongside `drain_host_ops`) that flushes each host's mailbox each slot and
  reaps exited hosts. No-op when no host is installed (byte-identical at N=1).
- `dreamvm-host-runtime::install_file_server_2` -- the new -> `spawn_rust_process`
  -> `start` -> `install_rust_host` convenience (the one production
  host-runtime(8) -> sched(7) downward edge).
- Proof: `crates/dreamvm-host-runtime/tests/file_server_2_boot_install.rs` --
  a `gen_server:call`-shaped `{read_file, Name}` served under the scheduler's
  *own* `run_one` (no manual `host.drive`), no mocks, real `std::fs` sandbox.

**The remaining Chain-A chain** (now the sharpened backlog entry): (1) the
`{open, Name, Modes}` -> `file_io_server` Pid streaming path (erly's host does
not decode `{open}`, so a streaming caller HANGS -- this gates
`net_adm:host_file`, `file:path_consult/2`, `dets`); (2) wire
`install_file_server_2` into the daemon/CLI boot so production runs have a live
`file_server_2`; (3) un-ignore the gated probes. See `docs/process/backlog.md`
*Application / OTP -> Chain A remainder*.

---

## Verdict

**Investigation exit taken.** The `SupervisedFileHost` adapter cannot be
built cleanly today. The blocker is a **DREAM-side gap, not an erly gap**:
DREAM has no `erly_node_substrate::NodeSubstrate` implementation over its
own `ProcessTable`, and the erly `FileHost`'s entire reply path
(`NodeSubstrate::reply_gen_call`) is substrate-bound. Wiring the host onto
the existing pg-pattern substrate (a Mode-A `erly-node-tokio` node) would
register `file_server_2` but every `gen_server:call(file_server_2, ...)`
reply would be routed at a dead end -- the call would hang. The pg host
pattern works only because pg never routes a synchronous reply back to a
DREAM-local caller.

This is a real design seam (a new DREAM crate: a `NodeSubstrate` impl over
`ProcessTable`), not a mechanical port of `SupervisedPgHost`. It should be
sequenced as its own chunk, ideally co-designed with the erly side (the
substrate seam is the same one every other erly host -- code, global, io,
supervisor, erpc -- will need when DREAM hosts them in-process).

## What was verified consumable on the erly side

erly-file-host is **ready and correct**. No erly gap was found. The API
DREAM would consume:

- `erly-file-host-tokio` (`crates/erly-file-host-tokio/src/lib.rs`):
  - `type FileHost = erly_file_host_core::FileHost<erly_node_tokio::AsyncMailbox>`
  - `FileHost::with_substrate(&mut sub, FileRoot, FileHostConfig) -> Result<Self, _>`
    -- spawns + atomically registers `file_server_2` on the substrate
    (`spawn_local_named`, `host.rs:91-107`).
  - `handle_mailbox_event(&mut host, &node, MailboxEvent) -> Result<(), _>`
    -- the drive-loop helper: lifts a `MailboxEvent` to
    `SubstrateEvent::GenCall` and dispatches to `FileHost::handle_event`.
  - re-exports `FileHostConfig`, `FileHostError`, `FileRoot`.
- `erly-file-host-core` (`crates/erly-file-host-core/src/host.rs`):
  - `FileHost::handle_event(&mut self, &mut S, SubstrateEvent)` decodes the
    `'$gen_call'` request (`request.rs::decode_request`), serves it against
    a sandbox `FileRoot` via `std::fs` (`fs_ops`), encodes the OTP wire
    reply, and answers via `substrate.reply_gen_call(&envelope, reply)`.
  - Request surface decoded (`request.rs`): `read_file`, `read_file_info`,
    `read_link_info`, `read_link`, `read_link_all`, `list_dir`,
    `list_dir_all`, `get_cwd`, `write_file`, `make_dir`, `del_dir`,
    `delete`, `rename`, `make_symlink`, `make_link`; `set_cwd` /
    `write_file_info` / `altname` answered `{error, enotsup}`.
  - The host is parameterized by mailbox type `M` (not substrate `S`) so it
    persists across transient guard acquisitions -- exactly the shape pg
    uses.

The drive loop sketch in `erly-file-host-tokio`'s docs is byte-for-byte the
pg-host loop shape (`host.mailbox().recv().await` + `handle_mailbox_event`).
**If DREAM supplied a correct substrate, the adapter would be a near-clone
of `SupervisedPgHost`.** That is the whole point of ADR-0034; the erly side
held up its end.

## Why the pg pattern does not transfer (the actual gap)

The decision doc (`docs/crates/dreamvm-host-runtime.md`, *`file_server_2`
host seam -- DECIDED*) asserts: "DREAM implements `NodeSubstrate` once
(already done here for pg via `erly-node-tokio`'s Mode-A node) and the file
host wires in for free." **This premise is incorrect.** DREAM did not
implement `NodeSubstrate`. It consumes `erly-pg-host-tokio`, which is built
on `erly-node-tokio`'s *own* `NodeSubstrate` impl over `erly-node-tokio`'s
*own* `NodeCore`. DREAM's pg integration never needed a DREAM-side
substrate because the synchronous reply problem never arises for pg.

Concretely, three facts make the pg shape inapplicable to `file_server_2`:

1. **No DREAM `NodeSubstrate` impl exists.**
   `rg 'impl.*NodeSubstrate' crates/` returns nothing; `erly-node-substrate`
   is a dependency of `dreamvm-host-runtime` only (transitively, via
   `erly-pg-host-tokio`), and no DREAM crate names it directly. The pg host
   runs on `erly-node-tokio`'s substrate, which is backed by an erly
   `NodeCore`, **not** DREAM's `ProcessTable`.

2. **The erly host registers `file_server_2` on *its own* erly node, not on
   DREAM's `ProcessTable`.** `FileHost::with_substrate` calls
   `substrate.spawn_local_named("file_server_2", ...)`. On the
   `erly-node-tokio` substrate that registers the name inside the host's
   Mode-A `NodeCore`. A DREAM BEAM process doing
   `gen_server:call(file_server_2, Req)` resolves the name against DREAM's
   `ProcessTable` (`dreamvm_process::ProcessTable::whereis_name`), which has
   no such entry. The two name tables are disjoint. (pg sidesteps this:
   `dreamvm-bif-pg` intercepts `pg:*` at the **BIF layer** and calls
   `PgHostHandle` directly -- it never goes through a `'$gen_call'` to a
   `ProcessTable`-registered name. See `dreamvm-bif-pg/src/host_dispatch.rs`.)

3. **erly's `reply_gen_call` routes the reply over a distribution peer
   transport, which a DREAM-local caller is not reachable through.**
   `erly-node-tokio`'s `NodeCore::reply_gen_call`
   (`crates/erly-node-tokio/src/core.rs:907-947`) builds `{Mref, Reply}`
   (or the alias-tagged form) and dispatches it via
   `send_to_peer_tx(&from_node, DistMessage::Send{ to: from_pid, ... })`.
   It resolves `from_node` from the **caller pid's node** and sends over
   that node's peer connection. For a DREAM-local `gen_server:call`, the
   caller pid is a DREAM-local pid whose node is the DREAM node itself; the
   host's Mode-A erly node has no peer transport to the DREAM node (and the
   caller is not an erly-node mailbox), so the reply is dropped. The call
   hangs. There is no code path by which erly's tokio substrate delivers a
   gen_call reply into DREAM's `ProcessTable` mailbox.

## Secondary gap: `RustProcess::handle_message` cannot carry a gen_call reply

Even ignoring the substrate-routing problem, the `RustProcess` trait surface
is inadequate for the registered-process reply path:

- `RustProcess::handle_message(&mut self, msg: Term) -> Vec<Term>`
  (`crates/dreamvm-rust-process/src/trait_def.rs:52`) returns reply terms
  with **no reply target**. A `'$gen_call'` reply must be `{Tag, Reply}`
  enqueued into the *caller's* (`From`) mailbox, where `From`/`Tag` live
  inside the inbound envelope `{'$gen_call', {From, Tag}, Req}`. The
  `Vec<Term>` carries no destination, and `handle_message` has no
  `&mut ProcessTable` to enqueue into a named pid.
- `RustProcessHost::drive` (`crates/dreamvm-rust-process/src/host.rs:101`)
  collects the `Vec<Term>` and explicitly punts: "The caller is responsible
  for routing replies to their intended targets." No caller does this for a
  gen_call today.
- The scheduler does not drive `RustProcessHost` at all
  (`rg 'RustProcessHost|rust_process' crates/dreamvm-sched/src/` is empty),
  and there is no generic mechanism that delivers a registered
  `RustProcess`'s gen_call reply to a `From` pid.

So even a "DREAM owns the reply" shortcut (skip erly's `reply_gen_call`,
have `handle_message` build `{Tag, Reply}` itself) needs new plumbing: the
envelope's `From`/`Tag` must reach the handler, and the handler must enqueue
into the caller's mailbox via the `ProcessTable`.

## The route forward (the real chunk)

The correct seam is a **DREAM `NodeSubstrate` impl over `ProcessTable`** --
the post-v0.5 north-star `dreamvm-node-substrate` named in the crate map.
Sketch:

- A `dreamvm-node-substrate` crate (or module) implementing
  `erly_node_substrate::NodeSubstrate` with `Mailbox = <DREAM mailbox
  handle>`, `Error = <DREAM process error>`, backed by `&mut ProcessTable`:
  - `spawn_local_named("file_server_2", _)` registers the name in DREAM's
    `ProcessTable` (so DREAM's `whereis` resolves it).
  - `reply_gen_call(envelope, reply)` enqueues `{Tag, Reply}` (or the
    alias-tagged form for `GenCallTag::Alias`) into `envelope.from_pid`'s
    mailbox via `ProcessTable::send` -- the local-delivery analogue of
    erly's peer-transport `reply_gen_call`.
  - `send` / `monitor` / `link` / `register` / `whereis` / `is_local_pid`
    map onto `ProcessTable` operations.
- The drive seam: when DREAM's `dispatch` delivers a `'$gen_call'` to the
  `file_server_2`-registered pid, surface it as a
  `SubstrateEvent::GenCall { envelope }` and run
  `FileHost::handle_event(&mut dream_substrate, ev)`. The reply is delivered
  synchronously into the caller's mailbox; the caller (parked on `receive`
  per the K1 caller-side decision) resumes. No `BifReturn::Trap` -- the
  caller-side decision in the scope doc still holds.
- Whether the host's `std::fs` work runs inline on the scheduler thread (the
  boot-path reads are small) or offloads to the tokio blocking pool for
  large positioned/streaming I/O is the same trade `dreamvm-bif-file`
  already documents.

This is a design chunk on the order of the pg integration itself, not a
copy of it. It also unblocks every *other* in-process erly host
(code/global/io/supervisor/erpc), so the substrate impl earns its keep
beyond `file_server_2` -- it is the generic seam ADR-0034 was built for.

### erly-side follow-up

**None required for erly-file-host.** The erly host is consumable as-is.
The one thing worth a glance on the erly side: confirm
`erly-node-substrate`'s trait surface is sufficient for a `ProcessTable`-
backed impl (it appears so -- `reply_gen_call`, `spawn_local_named`, `send`,
`whereis`, `is_local_pid` are all present and `std`-friendly). If a gap
surfaces while implementing the DREAM substrate, route it to the erly
agent-pool (`~/projects/erly/.claude/agent-pool/slot-{1..4}`, branch
`agent-slot-N`) per the erly-pool pattern -- do **not** fork erly.

## Consequence for the decision docs

`docs/crates/dreamvm-host-runtime.md` (*`file_server_2` host seam --
DECIDED*) and `docs/crates/dreamvm-bif-file.md` (*Open questions*) both
assert the substrate "is already done here for pg." That sentence is the
load-bearing error: pg does **not** go through a DREAM `NodeSubstrate`, and
the pg path never crosses the synchronous-reply boundary. The seam is still
correctly *decided* in shape (erly host in a supervised tokio task,
caller parks via the process model, no trap), but it is gated on a
prerequisite the docs treat as already-satisfied. The prerequisite is the
`dreamvm-node-substrate` impl. Recommend amending those two docs to name the
`NodeSubstrate`-over-`ProcessTable` impl as the explicit Chain-A blocker for
`file_server_2`, rather than implying a near-zero-cost `SupervisedFileHost`
clone.

## What this blocks (Chain A)

`file_server_2` is the Chain-A blocker for: rebar3, dialyzer, ct_run, dets,
mnesia, `net_adm:host_file`, xmerl, `file:path_consult/2`, the
`file_io_server` Pid-device streaming path, and the env-seed-after-AC probe
(all per `docs/process/backlog.md`). None of these advance until the
substrate seam lands. The `file_io_server_probe` test
(`crates/dreamvm/tests/file_io_server_probe.rs`) panics today if
`file_server_2` is not registered after kernel boot -- it currently passes
only when skipped (no mise OTP) since nothing registers `file_server_2`.

## Files read (evidence trail)

- DREAM: `docs/crates/dreamvm-host-runtime.md`,
  `docs/crates/dreamvm-bif-file.md`, `docs/stewardship/erly-boundary.md`,
  `crates/dreamvm-host-runtime/src/{lib,task,handle}.rs`,
  `crates/dreamvm-rust-process/src/{trait_def,host}.rs`,
  `crates/dreamvm-bif-pg/src/host_dispatch.rs` (header),
  `crates/dreamvm/tests/file_io_server_probe.rs`,
  `crates/dreamvm-interp/src/lib.rs` (`dispatch_file_bif`),
  `docs/process/backlog.md` (File I/O section).
- erly: `crates/erly-file-host-core/src/{lib,host,request}.rs`,
  `crates/erly-file-host-tokio/src/lib.rs`,
  `crates/erly-node-substrate/src/{lib,substrate,value_types}.rs`,
  `crates/erly-node-tokio/src/core.rs` (`reply_gen_call`),
  `docs/crates/erly-file-host-core.md`.

## OTP references (protocol shapes, for when the chunk lands)

- `lib/kernel/src/file_server.erl` -- `handle_call/3` clauses (the
  `file_server_2` request set erly's `decode_request` mirrors).
- `lib/kernel/src/file.erl` -- the `file:*` client that forwards through
  `file_server_2` via `gen_server:call`.
- `lib/stdlib/src/gen.erl:240-282` -- `{'$gen_call', {From, Tag}, Req}`
  envelope + `{Tag, Reply}` reply shape (already encoded in
  `erly_node_substrate::GenCallEnvelope`).
