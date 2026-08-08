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

Post-fullsweep heap sizing is *not* held; it is routed out. See its package.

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

## Work packages

### Register hygiene

- [x] Add the off-heap binary trigger as an ADDRESS row and post-fullsweep sizing
  as a DEFERRED row beside the `min_heap_size` row it matches.
- [x] Reclassify `length/1`/gc_bif non-trapping and the debugger substrate from
  DEFERRED to ADDRESS. Both are blocked on internal substrate, not on an external
  constraint, and DEFERRED is reserved for the latter.
- [x] Correct the version-stamp backlog entry: `check-version-stamps` and
  `regen-canonical` have landed and are wired into preflight; only the deferred
  matrix tier remains.
- [x] Correct the stale collector status in the runtime architecture plan and in
  `plan.md`. The term and heap kernel migration contract selects moving
  collection; those two pages still describe it as an open tournament.

### Off-heap binary garbage-collection trigger

OTP charges per-process off-heap refc binary memory against a virtual binary heap
limit and forces a collection when the overhead crosses it. DREAM has the
constants and accepts `min_bin_vheap_size`, but has no accumulation counter and
no trigger, and reports the size as zero. A process that receives or builds
off-heap binaries while allocating little on-heap — sockets, file I/O, binary
messaging — never reaches its young limit, never collects, and accumulates
shared binary payloads without bound.

- [x] Account per-process off-heap binary overhead as *owner-level external
  payload* overhead, matching the external manifest shape the term and heap
  kernel migration already selects, rather than as a process-heap region number.
- [x] Wire the trigger into the existing collection entry points beside the young
  limit, honouring `min_bin_vheap_size` and the old-generation binary heap.
- [x] Report real values from `process_info` and the garbage-collection trace
  event, and correct the module comment asserting that DREAM has no separate
  binary virtual heap — shared binary payloads are reference-counted.
- [x] File the non-binary keys that the trace event zeroes while `process_info`
  computes them as its own register row; the two paths currently disagree.
- [x] Tag a full sweep `gc_major_start` / `gc_major_end`. OTP selects the branch
  before it traces (`GEN_GCS(p) < MAX_GEN_GCS(p) && !(FLAGS(p) &
  F_NEED_FULLSWEEP)`, `erl_gc.c:800`), so the sweep kind is knowable up front
  rather than discovered mid-collection: `ProcessHeap::minor_escalates_to_major`
  is the predicate `gc_minor_roots` already applied as its first act, now read
  by the scheduler to pick the tag. Locked by a differential that traces a
  process through allocation-driven passes, an explicit `garbage_collect/0`, and
  `fullsweep_after == 0`.
- [x] Lock with a differential: a process streaming binaries through a socket or
  file shows bounded resident memory and OTP-matching growth.

### Post-fullsweep heap sizing

DREAM grows the post-fullsweep heap with twice the survivor count where OTP
passes the survivor count undoubled, and the comment defending that choice
misquotes OTP's shrink constant. The sizing itself is an allocation strategy
rather than parity surface, so it routes to the performance program's
process-density gate; the honesty defect closes here.

- [x] Correct the OTP citation in the sizing comment and record the deviation as
  a deliberate, unmeasured DEFERRED row.
- [x] File the constant as an input to the process-density gate. Do not measure it
  in isolation: it is tuned against the current two-generation shape and must be
  re-derived under the selected compacting word heap regardless.

### Port monitor death edges

- [x] Thread the owner process's exit reason through port teardown. The monitor
  DOWN record carries no reason field, and the delivery site substitutes
  `normal`, so a monitoring process cannot distinguish a clean close from an
  owner crash. The inet crate's owner-close path already takes a reason and is the
  precedent to copy. A child's nonzero exit continues to ride its own
  `exit_status` message.
- [x] Deliver the owner-exit DOWN at all. The pending queue was drained only in
  the slot epilogue, which runs *before* the exit branches that fill it, so an
  owner-exit DOWN waited for an unrelated process to be scheduled. When the only
  other process was the one blocked waiting for that DOWN, it never arrived. The
  drain now also runs at run-loop entry, which additionally restores OTP's
  arrival order for a watcher of both an owner and its port.
- [x] Make `demonitor/2` with `flush` scavenge a DOWN already moved into the port
  table's pending-delivery queue. The flush BIF drains only the mailbox, so a
  demonitor racing a port death finds nothing in either structure and a spurious
  DOWN arrives afterwards.
- [x] Extend the port monitor differential, which today closes ports explicitly
  and demonitors while the port is still alive, so it enters neither window.

### Socket cluster

One program rather than four lanes: the domain-generic seam is shared. The
`Endpoint` enum in the inet crate's resource module already models an inet or
Unix address and is the datagram peer type this work needs; the remaining
inet-hardcoded points are the bind address, the cached local address, and the
received-datagram tuple, and the synchronous option handle is confined to the UDP
module.

- [x] Unix-domain datagram sockets in the classic API. `dream_uds_datagram_diff`
  runs unignored and green. `{ifaddr, {local, Path}}` and its `{ip, _}` alias now
  bind an `AF_UNIX` socket instead of being dropped, and the IP-level options
  answer the same `{error, einval}` OTP does on that descriptor.
- [x] Two classic-path defects the Unix-domain datagram lane surfaced and left
  in place, both family-independent: a `gen_udp` active-to-passive `setopts`
  transition loses the next datagram to the still-running reader task, and a
  Unix-domain listener's `getopts` omits its socket-level options.
- [x] Modern raw and seqpacket socket types, and modern SCTP. The socket-type
  enum names all four POSIX types and the host owns the domain/type/protocol
  matrix, so an unprivileged `raw` open now returns the kernel's `eperm` rather
  than a DREAM-side rejection, and the address-info decoder no longer reports
  SCTP entries that cannot be opened. Capability answers are host-relative:
  `supports(sctp)` follows a one-time kernel probe, so every protocol DREAM
  names has a working open behind it. `dream_socket_sctp_caps_diff` snapshots
  the pinned installation's build capability instead of assuming one, and
  compares two real associations (one-to-one and one-to-many) against live OTP.
- [x] The modern domain and type cross-check that still rejects Unix datagrams
  in the modern API.
- [x] `gen_sctp`. Hosted natively, on `IPPROTO_SCTP` descriptors sharing the
  datagram registry with `gen_udp`. `open/0,1,2`, `listen/2`, blocking
  `connect/3,4,5` (which waits for the `comm_up` `#sctp_assoc_change{}`, taking
  it from the active reader through a parked pending connect), `connect_init`,
  `send/3,4`, `recv/1,2`, `eof/2`, `abort/2`, `peeloff/2`, `close/1`,
  `controlling_process/2`, and `error_string/1` match OTP 29.0.5, as do
  `MSG_NOTIFICATION` decoding into the `inet_sctp.hrl` records, the
  `{sctp, S, IP, Port, {AncData, Data}}` active message with its `sctp_error`
  variant, and the scalar and fixed-layout `sctp_*` option family.
  `dream_gen_sctp_diff` runs a real association end to end against the live
  oracle. Two boundaries stay open and loud: the five address-bearing options
  and `connectx_init/3,4,5`; both are recorded in the backlog.
- [x] The remaining modern message and option surface: scatter/gather and message
  send and receive, ioctl, opening an existing descriptor, IPv4 receive-ancillary
  controls, IPv6 toggles, network-namespace entry rather than silent acceptance,
  and classic busy-port watermark backpressure.

Every slice re-runs the whole inet regression set, not only its own differential.

### Scheduler fairness

A native body that runs long without yielding stalls every other process on its
scheduler. The yielding continuation machinery already exists and is wired for
external calls; the gc_bif and plain-BIF opcode paths refuse it because the
completion path writes to the first X register, which is the external-call return
convention rather than an opcode's named destination and failure label.

The `length/1` half is done and its register row is closed; durable proof lives
in the `dreamvm-bif-erlang` and `dreamvm-interp` scope documents. The remaining
item is the same class in two other places.

- [x] Carry the destination register and failure label through the parked state
  and branch on them at completion.
- [x] Replace every refusing arm across the gc_bif and plain-BIF opcode handlers.
- [x] Reimplement `length/1` as a yielding continuation with OTP's per-slot cons
  bound. The reduction charge already follows OTP's shape; only the slicing is
  missing.
- [ ] Fix the same class where it appears elsewhere: the module parse and lower
  loop in the finish-loading BIF, and the fused comprehension filter scan.
- [x] Lock with a fairness differential in which a long `length/1` must not
  starve a co-scheduled process.

### Verification breadth

- [x] Close the register's VERIFY row with maintained distributed Common Test
  peer and event-handler differentials, converting any mismatch to ADDRESS.
- [ ] Extend the bump-time sweep from exported-name presence to option and key
  level for the modules whose matrix rows currently hedge, turning each hedge
  into a proven row or a register entry.

### Release and runtime tooling

- [x] A script overlay or documented rewrite for generated releases that select a
  bundled C ERTS. Overlay, not rewrite: the generated scripts bake an absolute
  `ERTS_BIN` into themselves and the release tool regenerates them on every
  build, so a rewrite would have to be reapplied each time while an overlay of
  the one directory they point at leaves them byte-identical. `dreamvm link
  --release-root REL` displaces each DREAM-implemented ERTS program to
  `<name>.erts-displaced` and installs a DREAM entry; `--revert` restores the
  tree exactly. Locked by a differential that runs the same unmodified
  `bin/<app> start` on the bundled C ERTS, on DREAM through the overlay, and on
  C ERTS again after the revert, plus the detached `daemon` route through the
  overlaid `run_erl`.
- [x] `run_erl` foreground and explicit custom-pipe forms. Both dimensions are
  independent and both now run: `-daemon` or foreground, `pipe_dir/` or an
  explicit pipe base name. A grammar differential runs every combination on the
  pinned `run_erl` and on DREAM's and compares usage text, exit statuses, the
  FIFO names allocated while the child runs, the rotating log's bytes, and the
  refusal when an explicit pipe is already owned. Two corrections to the
  original framing: a foreground `run_erl` exits **1**, not 0, because the PTY
  master reports `EIO` once the last slave closes and run_erl reports that as
  `Erlang closed the connection.`; and `run_erl` accepts operands after the
  command string, handing them to `/bin/sh -c` as positional parameters.
- [x] The full standalone `erl_call` interface. DREAM installs an `erl_call`
  entry that joins the cluster as a hidden node over a real dist handshake and
  runs one `rpc:call`, covering the whole documented flag set: `-sname` /
  `-name` / `-n` / `-address`, `-c`, `-h`, `-r`, `-a`, `-e`, `-m`, `-q`, `-s`,
  `-x`, `-v`, `-d`, `-timeout`, `-fetch_stdout`, and `-no_result_term`. Result
  terms render through the `ei_print_term` port and `-a` arguments parse with
  the `ei_format` dialect scanner, so stdout is byte-identical rather than
  merely equivalent. A differential runs 66 command forms on the pinned
  `erl_interface` binary and on DREAM's, comparing stdout, stderr, and exit
  status, with both engines driven against the same live node.

  The register called this entry "partial"; it was in fact absent: not in
  `DREAM_COMPAT_COMMANDS`, not installed by `dreamvm link`, and named in
  `xtask`'s installer only to delete a legacy symlink.

  Three corrections to the original framing. `ei_rpc` puts the **atom** `user`
  in the group-leader slot, not a pid; sending a pid instead makes any call
  that prints hang forever waiting on an io_request the client never answers,
  so this is a hang rather than a wrong value. `ei_format` reads `~` as a
  format directive and `erl_call` supplies no varargs, so *any* tilde in an
  `-a` argument is a parse failure, a rule that lives above the shared term
  scanner, which models the grammar and not the directive escape. And a
  conflicting command line (`-address` with `-sname`, `-e` with `-m`) exits
  **0**, because OTP routes it through `usage()`, which does.
- [x] A real `heart` watchdog: command execution, heartbeat timeout, and the
  reboot-sentinel exit path. DREAM ships the watchdog program as a
  compatibility entry, `heart.erl` starts it over the standard `{packet, 2}`
  protocol, and `-heart` now reaches `init_args` on Unix. Locked by a
  differential that measures six shutdown shapes on the pinned `erl` and on
  DREAM's, including a killed VM and a `SIGSTOP`-wedged one, plus the
  `set_cmd`/`get_cmd`/`clear_cmd` round trip.

  Two corrections to the original framing. The hard part was not the watchdog
  but the *quiet* stop: `heart.erl` reaches `no_reboot_shutdown/1` through
  `{'EXIT', Parent, shutdown}` from `init`, and DREAM has neither half of that
  path. `init:stop/0,1` is answered in the interpreter rather than by
  `init.beam`'s request loop, so `stop_heart/1` never runs, and DREAM's boot
  driver rather than OTP's `init` runs the boot script's `kernelProcess`
  directives, so `init`'s kernel-process list is empty anyway. Without the fix
  a deliberate `init:stop/0` looked to the watchdog exactly like a dead node
  and rebooted it. Second: DREAM's `init` is a message sink registered *after*
  the boot script runs, so the `Parent` `heart.erl` captured is the atom
  `undefined`; the intercept sends both that shape and the registered-pid
  shape, and `heart.erl`'s catch-all drops the one that does not match.

### Distributed application takeover

- [x] Distributed-application takeover serialization. The register's premise was
  wrong: `global:trans` and `set_lock` already worked, because the real OTP
  `global.erl` gen_server owns `global_name_server` on the daemon path, so the
  whole `multi_call` lock protocol is genuine OTP code. The gap was the
  consumer. `dreamvm_dist_ac` elected placement positionally from each node's
  own `nodes()` view, with no lock and no cross-node exchange, so nothing
  stopped two nodes from each hosting the app. Closed by putting `sync_dacs`
  inside a cluster-wide transaction and letting OTP's own
  `dist_ac:takeover_application/2` drive it. Locked by a three-daemon
  placement, kill-9 failover, rejoin, and concurrent-takeover differential
  against a committed C BEAM oracle.
- [x] Stop `gen_server:multi_call/3` hanging on `'nonode@nohost'`. The register's
  diagnosis was wrong about which node: a non-alive node already raised `badarg`
  and an unreachable named node already delivered `noconnection`. The defect was
  that DREAM treated `'nonode@nohost'` as the local node unconditionally, where
  OTP's `dep == erts_this_dist_entry` test makes it local only while the node is
  not alive (`bif.c:872`). On a live node `monitor(process, {Name,
  'nonode@nohost'})` resolved against the local registry and never fired, while
  `erlang:send/3` dropped the message — no reply, no DOWN, and `mc_recv/5` has
  no timer. `monitor/2,3`, `send/3`'s `noconnect`, and `monitor_node/2,3` now
  all classify on `Node == node()` alone. Locked by a `multi_call` /
  `global:trans` differential across the non-alive, live-unreachable, and
  `'nonode@nohost'` cases.

### Debugger

- [x] Retain the executable-line and debug-line markers, which were decoded and
  then discarded during lowering. They lower to ordinary `Line` markers so their
  locations enter `DreamModule::line_map` — the table OTP's own loader records
  them in — with the armable subset in a new `BreakpointLineTable` beside it.
  This landed `breakpoints/1,3` enumeration and `breakpoint/3`'s
  `{badkey, Line}` / `{unsupported, Line}` verdicts, differentially verified
  against OTP 29.0.5 under `erl +D`.

  Two corrections to the original framing. `dreamvm-ir`'s `semantic.rs` was NOT
  the right home: it models lowered-instruction provenance for the statepoint and
  AOT pipeline at instruction granularity, and is consumed only by the crate
  itself, whereas this is per-module source-line data the interpreter must query
  at BIF time with no analysis pass. `line_map` is the existing table of exactly
  that shape, so the new table sits beside it. And the `debugger_flags` are not
  a `.beam` chunk to parse at all: OTP snapshots the *global* instrumentation
  flag into the code header at load. See the unsupported-module note below.
- [x] Answer the register and stack-frame inspection BIFs truthfully. They were
  already truthful: nothing synthesises from `resume_live_x_extent`, which has no
  production caller at all. All four stay `undef`, now pinned by a test.
- [ ] `breakpoint/3`'s `{unsupported, Module}` verdict. Empirically it is NOT the
  answer for a module compiled without `+beam_debug_info` — OTP gives that
  `{badkey, Line}` / `{unsupported, Line}`, which DREAM now matches. It fires
  only when a module was loaded while line-breakpoint instrumentation was off,
  which needs a real global flag plus a load-time snapshot on every
  module-admission path. Routed to `backlog.md`.
- [ ] *Held:* the suspend-point register snapshot and the interleaved stack view.
  See the rearchitecture boundary above.

### Distribution spawn

- [ ] Sequential-trace tokens on distributed spawn. One wire signal carries two
  trace events, so the sender advances its serial twice and the receiver steps
  back once for the request before restoring. Installing the token without that
  arithmetic leaves a silent hole rather than an obvious break, so this needs a
  live-peer differential.
- [x] Drive genuinely improper and non-list spawn options across the wire and
  assert the peer survives in `nodes()`.

### Optional capability packaging

- [x] Decide, in an ADR consistent with the curated C backend decisions, whether a
  single forwarding full-parity mode ships, covering dependency and static
  packaging, prerequisite checks, and embedder behaviour. The exotic crypto and
  PCRE2 tails are genuine out-of-box gaps today even though explicit feature
  builds cover them. This is not a silent default flip, and the
  no-default-features build stays the leanest.

### wx

- [x] Keep wx a declared feature-flag opt-in requiring its own ADR exception to
  the native NIF boundary plus a native `wxe` port design. A maintained Rust
  wxWidgets binding exists and would help the toolkit half, but the dominant cost
  is emulating the `wxe` command and event protocol that OTP's generated modules
  drive, not obtaining widgets. Do not open implementation while earlier packages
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

### Where the first pass ended

The VERIFY section is empty and one full preflight passes on the merged result.
Seven ADDRESS rows remain, each with a stated blocker rather than a deferral:
two debugger substrates held on the register-storage and call-convention
decisions, the modern socket option levels behind `setopt_native`/`getopt_native`,
`gen_sctp`'s address-bearing options and `connectx_init`, a post-boot cookie
that does not reach the inbound handshake, the healed-partition hand-back, the
remaining un-yielded native bodies, and sequential-trace tokens on distributed
spawn.

Two method notes worth carrying into the next pass, because they cost more than
any single row did.

**Roughly half the register's diagnoses were wrong**, and wrong in a way that
mattered. `global:trans` already worked; the gap was in its consumer.
`monitor_node` fabricated a nodedown rather than tearing down a connection.
`erl_call` was absent rather than partial. Map ordering was an atom
intern-index comparison, not a keys-versus-values one. "Timeouts" was never a
gap at all. Treat a row's stated cause as a hypothesis and measure before
building on it.

**The register is a record of what someone noticed, and the noticing was the
bottleneck.** Every lane found defects adjacent to the one it was sent to fix,
because it drove the surrounding surface against live OTP first. The
accepted-and-silently-ignored class is invisible to an exported-name check and
accounted for most of what this pass found; the inet lane's 125-probe option
sweep is the demonstrated technique, and generalising it is the highest-leverage
remaining item.
