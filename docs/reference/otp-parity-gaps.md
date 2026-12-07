# OTP parity gaps and deferrals

This is the authoritative register of every known way DREAM's behaviour differs
from pinned OTP 29.1.2: what diverges, why, and how each live gap is tracked.
The per-module coverage snapshot lives in
[`beam-compat-matrix.md`](beam-compat-matrix.md).

DREAM targets full OTP parity. A deviation is treated as a bug unless it is
documented here as additive, intentional, or out-of-domain, or in
[`otp-implementation-differences.md`](otp-implementation-differences.md) as an
unspecified implementation-defined detail (such as 61-bit small integers, map
and atom iteration order, physical heap word counts, or reduction scaling).
Completed or rejected findings leave the live register; durable proof belongs in
the compatibility matrix and the relevant crate's current-capability
documentation.

OTP pin: **29.1.2**.

> **Four crash-avoidance deviations**, each where OTP crashes rather than answering.
> `socket:ioctl(S, sifflags, _, Flags)` with a flag map OTP cannot encode
> segfaults pinned OTP 29.1.2; DREAM returns the `{error, {invalid, {ioctl_flag, _}}}`
> that OTP's own encoder built and stays up. A hand-assembled `bs_init_writable`
> with a valid OTP-small hint above DREAM's binary limit
> enters OTP's fatal binary allocator; DREAM raises catchable
> `error:system_limit` before allocating. When dynamic atom creation reaches
> the configured `+t` atom-table cap, pinned OTP 29.1.2 aborts the entire emulator via
> `erts_exit(ERTS_DUMP_EXIT, "no more index entries in atom_tab ...")` whereas
> DREAM raises catchable `error:system_limit` in the creating process (fails the
> module load, or drops the peer connection on inbound distribution decode) and
> stays up. When a
> message match specification clears a process's last active trace flag without
> `{message, false}`, pinned OTP 29.1.2 dereferences a freed/NULL tracer ref in
> `trace_send_session` / `trace_receive_session` and crashes with `SIGSEGV`;
> DREAM drops trace emission cleanly and completes the send/receive. These choices favour
> resilience over bug-for-bug replication of an upstream crash. The strongest
> safe evidence for each deviation is named below; the fatal huge-allocation
> case is source-locked rather than executed against OTP. All remain
> reversible pre-1.0. See
> [Intentional deviations](#intentional-deviations) below.

## Taxonomy

Each deviation is classified as one of:

- **ADDRESS**: a real parity gap to close.
- **VERIFY**: expected to work but unproven; proved (or converted to ADDRESS)
  by a differential test against live OTP.
- **FEATURE-FLAG**: a heavy or host-dependent optional that ships
  present-but-off, enabled deliberately.
- **DEFERRED**: a genuine external constraint (an upstream library cannot
  express it, or matching OTP would compromise the safe-Rust posture).
- **OUT-OF-DOMAIN**: a durable ownership boundary (external client libraries,
  arbitrary C-NIF loading, hostile-tenant isolation, C-BEAM internals).

## Parity principle

A deviation is only acceptable when it falls under DEFERRED, OUT-OF-DOMAIN, a
trivial detail no realistic OTP build can observe, or a FEATURE-FLAG opt-in.

**"No consumer yet", "later", or "when a workload needs it" is not a valid
reason to defer parity.** DREAM is a general-purpose BEAM runtime: a user who
hits a missing OTP feature should not silently encounter broken behavior.
Consumer, workload, and measurement triggers apply to optimization work, not to
skipping documented OTP semantics.

The stock `dreamvm` CLI retains jemalloc, Cranelift JIT native execution,
and the embedded OTP/Elixir bundle. Regular expressions (`re`) run natively in
every BEAM profile through DREAM's safe pure-Rust `erly-pcre2` engine with no C
toolchain requirement. The curated C crypto backend is different: `c-openssl`
is a default-off optional Cargo feature, forwarded by the CLI as `c-openssl`,
still default-off. That keeps the C-only crypto tail reachable by opt-in while
the ordinary build stays free of a host OpenSSL dependency. Enabling it is not
"full parity": the DEFERRED and OUT-OF-DOMAIN rows below are untouched by it.

## Detailed register

Every known live deviation follows, grouped by classification.

### ADDRESS: parity gaps to close

- **Boot does not start the dirty-process signal handlers.** `erl_start`
  (`erl_init.c`) starts `init` first, then `erts_code_purger` and
  `erts_literal_area_collector` at high priority, three
  `erts_dirty_process_signal_handler` processes (normal, high and max priority)
  and `erts_trace_cleaner` at normal priority. DREAM starts the others in that
  order and at those priorities but not the handlers, so every process started
  after the literal-area collector, `erts_trace_cleaner` included, takes the
  pid OTP gives the process started three before it.
  `dream_boot_process_order_diff` compares the order and priorities. Closing
  the gap means starting the handler processes, which also need the
  dirty-scheduler signal requests they serve.

- **Pid numbers follow the scheduler a process runs on.** OTP numbers local
  pids in allocation order, so `init` is `<0.0.0>` and the processes boot
  starts follow it as `<0.1.0>`, `<0.2.0>` and so on. A DREAM pid names the
  scheduler that owns the process and its slot there, and its serial starts at
  1: with one scheduler `init` is `<0.0.1>` and the purger `<0.1.1>`; with
  several, pids placed round-robin spread over the number field (`<0.0.1>`,
  `<0.0.16385>`, ...), and term order follows creation order only while each
  scheduler takes one process in turn. Pid text, `pid_to_list/1` and the term
  order of pids created on different schedulers therefore differ from OTP's.
  Closing the gap means an OTP-shaped pid number and serial that do not encode
  the owning scheduler, which DREAM's current scheduler-indexed routing relies on.

- **`list_to_pid/1` refuses a connected peer's pids.** OTP accepts the text of an
  external pid, `<N.Number.Serial>` with a nonzero channel number `N`, when `N`
  names a node it is connected to, so `list_to_pid(pid_to_list(Pid))` round-trips
  a connected external pid. DREAM answers `badarg` for every nonzero channel.
  Closing the gap means resolving the channel and the peer's current creation
  through the distribution entry table and building the pid with the external
  pid allocator.

- **`list_to_pid/1` serials stop at 24 bits.** OTP accepts any 32-bit serial, so
  `list_to_pid("<0.1.16777216>")` answers a pid there. A DREAM local pid word
  holds a serial below 2^24 beside its scheduler home and generation, so the
  same text is `badarg`. Closing the gap is a change to the local pid layout in
  `dreamvm-core-word` and to the routing that reads it, not to the parser.

- **`process_info(Pid, parent)` is always `undefined`.** OTP reports the pid of
  the process that spawned `Pid` (`init` for the processes boot starts); only
  `init` has no parent. DREAM records no spawner. Closing the gap means keeping
  the spawning pid on every local spawn path and reporting it.

- **Boot processes take `user` as their group leader.** On OTP `init` is its
  own group leader and the processes boot starts inherit it. DREAM starts its
  native I/O servers before `init` and gives `init` and the system processes
  `user` as their group leader. Closing the gap means starting boot's
  processes with `init` as their group leader, as `erl_first_process_otp` and
  `erl_system_process_otp` do, and handing `user` to the processes `init`
  starts.

- **Rustler resource binaries copy their bytes once.** `ResourceArc::make_binary`
  copies the selected bytes when it builds the binary, which keeps the resource
  alive and decodes back to it. OTP's `enif_make_resource_binary` points the
  binary into the resource's memory, so a resource that changes those bytes
  through interior mutability shows the change in an existing binary on OTP but
  not on DREAM. `binary:referenced_byte_size/1` and the virtual binary heap
  already use the resource's OTP allocation size on both.

- **References decoded with a third id print DREAM's own parts.** A reference
  that arrives through `binary_to_term/1` or distribution keeps its three wire
  ids, but `ref_to_list/1` and `erts_internal:term_to_string/1,2` print the
  28-, 18- and 18-bit parts of DREAM's local reference word and ignore the third
  id. OTP prints the wire ids, so `#Ref<0.3.2.1>` on OTP reads
  `#Ref<0.0.32768.1>` on DREAM. References DREAM creates round-trip through
  `list_to_ref/1` either way.

- **Retrying an autoloaded module whose `on_load` failed.** When a module that a
  call or `code:ensure_loaded/1` needed fails its `on_load`, every waiting call
  answers once (`{error, on_load_failure}` from `ensure_loaded`), but later calls
  do not load the module again until another image of it is loaded explicitly or
  the code path changes. OTP's `code_server` reads the file and runs `on_load`
  again on each request, so a later attempt can succeed.

- **Reloading the current bytes of a module with `on_load`.** When
  `code:load_binary/3` loads the bytes that are already current, and those
  bytes have an `on_load` function, it answers `{module, Mod}` but does not run
  `on_load` again. OTP installs a new instance and runs `on_load` on every load.
  Closing the gap means identifying a re-run by its pending answer rather than
  by the image's content. `dream_code_load_caller_mail_diff` loads distinct
  outcomes and leaves out this reload.

- **`erlang:load_module/2` does more than OTP's.** When the module already has
  old code that no process uses, DREAM purges it and loads the new code; OTP
  answers `{error, not_purged}` until the caller purges. When the module has an
  `on_load` function, DREAM runs it before it answers; OTP answers
  `{error, on_load}` and leaves the module pending. Closing the gap means
  running OTP's own `load_module/2` over `prepare_loading/2` and
  `finish_loading/1`, and giving DREAM's callers that rely on the extra steps a
  function of their own.

- **`code:load_binary/3` before `code_server` runs.** Without OTP's
  `code_server`, as in an embedded VM that does not boot `kernel`, DREAM loads
  the module itself and answers `{error, not_purged}` when a process still uses
  its old code. OTP's `code_server` kills such a process and loads the module.

- **Alias and priority options of a remote `spawn_request/5` monitor.** DREAM
  accepts `{monitor, [{alias, Mode}]}` and `{monitor, [priority]}` for a spawn on
  another node, but the request reference is not an alias and the `'DOWN'`
  message takes its ordinary place in the queue. Local spawns honour both.
  Closing the gap means allocating an alias reference for the request and
  registering the options with the caller's monitor.

- **Break menu `(i)nfo` sections.** `break.c::info` prints `erts_memory`,
  then hash- and index-table statistics for the atom, module and export
  tables, the register, fun, node and distribution tables, and the
  allocator areas. DREAM prints the `=memory` block (the same values as
  `erlang:memory/0`) and the atom and module tables' `limit` and `entries`;
  the hash-table statistics, index `size`, and the remaining tables and
  allocator sections need readers the VM does not expose.

- **`os:set_signal/2` error_info cause.** An invalid option raises `badarg`,
  but the error_info lacks OTP's `cause => badopt`
  (`erl_bif_os.c::os_set_signal_2`), so `erl_kernel_errors` explains the
  signal argument instead of the option. Native-BIF exception lowering
  currently drops the cause; the BIF itself already raises it.

- **`spawn_opt/2` with an `{M,F}` pair and invalid options.** The call
  raises `badarg` with `cause => badopt`, as OTP does, but from
  `erlang:spawn_opt/2` with its two arguments. OTP's wrapper reports
  `erlang:spawn_opt(erlang, apply, [{M,F},[]], BadOpts)` first and then an
  `{erlang,spawn_opt,2,[]}` frame; matching that top frame needs a synthetic
  wrapper frame the shared error builder cannot insert yet.

- **Binary match units above 255.** `erlc` output that matches a binary with
  `unit:256` (for example `<<X:N/binary-unit:256, _/bits>>`) fails to load with
  an implementation-limit error, where OTP matches a 256-bit segment. The loader
  descriptor holds the unit in one byte; widening it also widens the snapshot
  fields that carry it.

- **`ets:match_object/2,3` pattern depth.** OTP accepts a pattern of any
  nesting depth (it returned `[]` at one million levels); DREAM raises
  `system_limit` above 4,096 levels, the same bound match specifications have.

- **Non-migrable processes on an offline scheduler.** When
  `erlang:system_flag(schedulers_online, N)` takes a scheduler offline, DREAM
  evacuates eligible unbound runnable BEAM processes onto online schedulers and
  parks processes bound to the offline scheduler until it returns online,
  matching OTP (`process_flag(scheduler, N)` also moves an eligible BEAM caller
  between turns). Non-migrable actors (native Rust processes attached to that
  scheduler home, BEAM processes holding an active timer on the offline
  scheduler's timer wheel, or processes inside a suspended continuation) remain
  on the offline worker until eligible or finished, so their
  `erlang:system_info(scheduler_id)` can still report an offline scheduler. A
  Rust process that calls `process_flag(scheduler, N)` through BEAM code
  records the binding while remaining on the scheduler its native side is
  attached to.

- **`max_heap_size` non-killing breach log and stacktrace.** The settings, the
  `killed` exit, the logged report's shape, and the collection-time checks
  enforce `max_heap_size` (`dream_max_heap_size_flag_diff`). A breach with
  `kill => false` currently logs nothing, where OTP logs at each collection over
  the limit. The report's `Stacktrace` argument is always `[]`, where OTP
  reports the process's stack at the refused collection. (Differences in physical
  object word counts, 61-bit small integers, and unread message placement are
  implementation-owned internals listed under `OUT-OF-DOMAIN` below rather than
  parity gaps.)

- **Locations in a replaced preloaded module.** OTP's preloaded modules
  (`erlang`, `init`, `atomics`, `prim_eval`, and the rest of the emulator's
  built-in set) carry no line information, so their stacktrace frames have
  no `file` or `line`, and DREAM omits them the same way. DREAM decides this by
  module name, so a module that replaces one after `code:unstick_mod/1` also
  reports frames without locations, where OTP shows the replacement's own
  `{file, ...}` and `{line, ...}`.

- **Same-pid apply with more than 255 arguments.** A Rust home's `apply` or
  `apply_caught` resolves like `erlang:apply/3` and raises `undef` for 256 to
  1022 arguments and `system_limit` beyond, as `beam_common.c::apply` does. OTP
  reaches that `undef` through `error_handler:undefined_function/3`, so it
  first autoloads the module and an uncaught one carries `[{M, F, Args, []}]`;
  DREAM raises the bare reason without loading the module.

- **`setnode/2` without a transport.** OTP's `setnode/2` names a node that has
  a registered `net_kernel` but is not yet alive, with no listener behind it
  (the state `net_kernel:start_protos_no_listen/4` uses). DREAM's distribution
  owner always brings a transport with the name, so that one state raises
  `notsup`; every other call answers OTP's `badarg`.

- **`busy_dist_port` names the node.** A sender that suspends on a busy
  distribution connection reports `{monitor, Pid, busy_dist_port, Node}` where
  OTP names the connection's controller port, because DREAM's connections are
  native and have no port. How often the event fires depends on when the
  connection drains, as in OTP.

- **Sequential trace tokens on system messages queued before any token.** A
  `'DOWN'`, timer or port message leaves the receiver's token as it is, as
  OTP's `am_undefined` does, once any process in the VM has held a token. One
  queued before that, and received after its receiver has set a token, resets
  the token, where OTP keeps it: DREAM marks system messages only once
  `seq_trace` is in use, so that untraced work pays nothing
  (`dream_seq_trace_send_reset_diff`).

- **Emulator reports without a logger.** When no logger process is running,
  DREAM drops emulator reports such as `Too many processes`, where OTP prints
  `(no logger present) unexpected logger message` to stderr.

`cargo xtask bif-gap-sweep` lists the `erlang` functions that pinned OTP has and
`dreamvm` lacks. Each raises `error:undefined` from the `erlang.beam` stub where
OTP returns a value or `badarg`. A differential test against pinned OTP closes
each row; where one already exists it is named.

- **`erlang:memory/0,1` counts.** The items, their order, how they sum, and
  the `memory/1` errors match OTP. `processes` is process heaps, queues, and
  the process table, and `processes_used` leaves out the table's vacant slots.
  `atom` and `atom_used` are the atom table's index structures plus its
  reserved and used name space. `system` is atom, binary, code, and ETS memory
  only: VM memory outside those categories, which OTP's `system` includes, is
  not counted. The category counters are shared by every VM in one OS
  process, so an embedder running several VMs sees their sum. An improper
  list argument raises `badarg` where OTP's `erlang.erl` raises
  `function_clause` from `memory_1/2`.

| Functions | State needed | Existing differential |
|---|---|---|
| `term_to_iovec/1,2` segmentation | OTP also returns a binary of 64 bytes or more, when byte-aligned, as its own segment that shares the source's backing; DREAM returns one segment holding the whole encoding. The concatenation is identical. The scattered `local` hash differs from the flat one in OTP only | `dream_local_ext_diff` (its segment-size rows) |
| Match-spec `get_tcw` and `set_tcw` | reading and setting the trace control word from a trace match spec; `system_flag(trace_control_word, N)` and `system_info(trace_control_word)` keep the word | `dream_error_info_rest_diff` |
| `match_spec_test/3` | the ETS and trace match-spec linter with OTP's warning and error text, and the trace-spec runner | `dream_ets_match_spec_nesting_diff` |

`list_to_port/1` and `list_to_ref/1` accept the strings that `port_to_list/1`
and `ref_to_list/1` print for this node: channel `0`, a port number below
`2^32`, and the reference parts `ref_to_list/1` prints (28, 18 and 18 bits). OTP also accepts larger numbers
and other channels' external identifiers.

The sweep also lists missing `erts_internal` exports that no OTP module
imports. They are emulator plumbing, not part of the standard surface, and the
sweep does not count them.

These observability and process-control behaviors are still missing. The rest
of each surface matches pinned OTP:

| Behavior | What is missing | Differential |
|---|---|---|
| Call profiles and meta traces | `eprof` reads back only the modules `code:all_loaded/0` lists, which omits modules DREAM loaded outside the code server. `call_memory` charges DREAM's physical heap allocations during the call (`0` words for off-heap process-dictionary updates, and `5` words when appending twice to a non-byte-aligned bitstring prefix `P = <<X/binary, 1:3>>` where OTP clears `P`'s writable flag and charges `8`). A message's words count when received onto the process heap. Tracer modules (`{tracer, Module, State}`, `{meta, Module, State}` and a `{Module, State}` session tracer) run their `enabled` and `trace` callbacks as on OTP. `trace_info(MFA, call_time)` and `trace_info(MFA, call_memory)` list processes in the order they were first charged, not in OTP's hash order. A dropped session handle is not destroyed by garbage collection. Function patterns, `meta` traces, and the `call_count`, `call_time` and `call_memory` breakpoints of each session, with their `trace_info/2` and `trace:info/3` readback, match OTP, as do `trace_pattern(on_load, ...)` requests, which arm each module that becomes current later. | `dream_trace_pattern_profile_diff`, `dream_profiler_trace_diff`, `dream_trace_meta_diff`, `dream_intercept_profile_charge_diff`, `dream_trace_pattern_on_load_diff` |
| Order of `garbage_collection` trace events | A turn's GC events reach the tracer before the turn's other trace events, so a tracer that also gets `send`, `'receive'`, or `call` events from the process can see a GC event ahead of an event OTP reports first. | `dream_gc_trace_info_diff` |
| `system_profile/2` with `runnable_ports` or `exclusive` | A signal a process runs on an open port reports its edges as OTP does. Port work the host runs on its own, such as output from a spawned program or a queued write, reports none, where OTP reports the port's run-queue edges. A port profiler receives no events. Under `exclusive`, the caller's `Where` names the function making the call, where OTP names the process's `current` pointer, which inside a BIF can be an internal function such as `erlang:bif_handle_signals_return/2`; around `Port ! Msg`, DREAM's `Where` is 0. | `dream_trace_observability_diff` |
| Port tracing edge cases | A port keeps the entry of a tracer that has exited. OTP drops that entry at the port's next event of a flag the entry traces, so a later `trace(Port, true, Flags)` by another tracer leaves only `Flags`; DREAM keeps the union with the old flags. A port's events for a call wait for the end of the caller's turn when the caller already sent its tracer a signal earlier in that turn, and data the port reads back meanwhile can reach the tracer first. Two ports that trace each other differ too: OTP writes each trace frame to the other port as a command it traces in turn, and the pair livelocks, while DREAM does not trace a tracer port's own frame write. | `dream_port_trace_lifecycle_diff` |
| Port close notices while output flushes | On OTP 29.1.2, a close that leaves queued output draining (`Port ! {Owner, close}`, `erlang:port_close/1`, or `erlang:exit(Port, Reason)` with any reason except `kill`) delivers linked `'EXIT'`s and monitor `'DOWN'`s when close starts, while a message close's `{Port, closed}` waits until queued output drains. DREAM matches this behavior for TCP and inherited descriptor ports; spawned OS command ports still discard queued stdin and deliver `{Port, closed}` immediately on close. | `dream_port_trace_lifecycle_diff` (open/close rows) |
| `system_monitor` `long_schedule` | Ports never report a long schedule: DREAM runs a port's work inside the calling process's turn or on the host, never as a timed port task (`monitor_long_schedule_port`, erl_trace.c). A process's first long turn reports `in` as `undefined` when the process waits in a `receive` at the entry of the function it was spawned in, because DREAM charges no reductions for reaching it and so cannot tell it from a process that has not run yet. | `dream_system_monitor_events_diff` (processes) |
| `save_calls` under `sensitive` | `process_flag(save_calls, N)` (`0..=10000`), `process_flag(Pid, save_calls, N)`, and `process_info(Pid, last_calls)` record export calls (`{M, F, A}`), `send`, `'receive'`, and `timeout` in a bounded oldest-drop ring buffer and pass OTP's `save_calls_SUITE`. In OTP's `sensitive_SUITE`, however, enabling `process_flag(sensitive, true)` still records a subsequent `process_info/2` entry in `last_calls` on DREAM, whereas OTP 29.1.2 suppresses new entries while `sensitive` is enabled. | `dream_save_calls_diff`, `save_calls_SUITE`, `sensitive_SUITE` |
| Time warp modes and time offset monitors | Whatever clock policy `+C` selects, `system_info(time_warp_mode)` answers `no_time_warp` and `system_flag(time_offset, finalize)` answers `final`, where OTP 29 answers `multi_time_warp` and `volatile` by default and `single_time_warp` and `preliminary` under `+C single_time_warp`. A time offset monitor never receives `{'CHANGE', Ref, time_offset, clock_service, Offset}`, so finalizing a single time warp delivers nothing. The monitors are not recorded on the process either: `process_info(Pid, monitors)` omits `{time_offset, clock_service}` and `demonitor(Ref, [info])` answers `false`. | `dream_time_offset_monitor_diff` (`no_time_warp`) |
| `process_display/2` output | It prints DREAM's own frames: instruction-index addresses, `y` registers, and compound terms shown by shape. OTP leaves the format unspecified. | `dream_process_suspend_resume_diff` (return values) |
| SCTP association socket options | On a host whose kernel has SCTP, `socket:open(inet, seqpacket, sctp)` succeeds, but DREAM serves only the plain integer and boolean `sctp` options (`autoclose`, `disable_fragments`, `i_want_mapped_v4_addr`, `maxseg`, `nodelay`). The record-valued ones (`associnfo`, `events`, `initmsg`, `rtoinfo`, `status`, `get_peer_addr_info`, and the rest) answer `{error, {invalid, {socket_option, Opt}}}` from `socket:getopt/2,3` and `socket:setopt/3`, where OTP built with SCTP encodes and decodes them, including the association value `getopt/3` passes for `status` and `get_peer_addr_info`. `socket:supports(options)` still lists them with their option numbers, and `socket:getopt_native/3` and `socket:setopt_native/3` reach the kernel with them, by name (`{sctp, rtoinfo}`) or by number (`{132, 0}`), so those are the way to read or write one. | None yet: the pinned OTP build used for differentials has no SCTP |
| Port message queue limit | `open_port/2` accepts and validates `{busy_limits_msgq, {Low, High}}` and `{busy_limits_msgq, disabled}` with OTP's range rules, but the limits have no effect: a port never goes busy because of the length of its message queue, where OTP suspends senders to a port whose queue passes `High`. `{busy_limits_port, _}` is enforced. | None yet: the limit shows only under a long message backlog |
| Borrowed-fd select steal diagnostic | Closing or re-wrapping a borrowed descriptor through `socket:open/1,2` retires any stale reactor registration cleanly without leaking or cross-firing readiness, but does not emit OTP's `"stealing control of fd"` error-logger diagnostic line. | None yet: observable only in error-logger text |

### VERIFY: behavior still to prove

No open rows.

### FEATURE-FLAG: explicit optional capabilities

The optional C crypto backend (`c-openssl`) is default-off in both the library
crates and the stock CLI. Explicit feature builds are maintained, but they do
not make the default executable parity-complete. wx is a separate
host-capability gate.

| Item | Feature / area | Shape |
|---|---|---|
| c-openssl exotic crypto (Ed448, brainpool/binary curves, DSS, RSA-X9.31) | `c-openssl` (`crypto` module) | The optional suite passes under `c-openssl`; stock CLI builds do not enable it. X448 has moved to the safe default. Ed448 remains optional until a stable mature Rust backend exists. |
| **wx** (+ `observer`/`debugger`/`et`/`reltool` GUI frontends riding it) | Optional GUI | See below. The GUI frontends ride the wx flag; the backends (`observer_backend`, `et_collector`, `reltool_server`) already auto-load and work. |

#### Packaging direction

`c-openssl` is an additive default-off feature forwarded by the stock `dreamvm`
CLI. Leaving it off keeps `--no-default-features` lean and avoids a host
OpenSSL dependency in ordinary builds, while keeping the exotic crypto tail
reachable by opt-in. Enabling `c-openssl` leaves SLH-DSA, wx, and every other
DEFERRED and OUT-OF-DOMAIN row below untouched. There is no static-packaging or
prebuilt-binary promise; an embedder enables `c-openssl` on its own dependency
edge.

#### wx detail

The real cost is large, and this is not "flip the bundled `.beam` on":

- wx is a C-NIF application (`wxe_nif.c`, `ERL_NIF_INIT`/`enif_*`), so it rides
  the general C-NIF ABI that DREAM permanently keeps out of scope. `load_nif`
  returns `{error,{load,not_supported}}`, so the wx `.beam` files are dead
  without the NIF and every GUI frontend raises.
- The binding is ~236 generated `.erl` modules plus ~95k lines of generated C++
  glue over the wxWidgets class tree.
- A real opt-in needs either a dedicated native `wxe` port bridging wxWidgets
  or a curated Rust GUI backend mirroring the `wxe` surface, plus wxWidgets and
  a display server at runtime.

The current disposition is a future opt-in requiring a native `wxe` design, not
a packaging toggle. For a typical headless server or library project it is not
a blocker (many teams use `observer_cli`, a pure-Erlang TUI that auto-loads).

### DEFERRED: genuine external constraints

| Item | Area | Reason (verified) |
|---|---|---|
| SLH-DSA | `crypto` | A crate exists, but no mature, audited stable safe-Rust backend currently meets DREAM's security-primitive bar. Re-evaluate on backend maturity, not merely publication. |
| SRP (`srp_value_B_nif/5`, `srp_user_secret_nif/7`, `srp_host_secret_nif/5`) | `crypto` | Private SRP NIF leaves remain unimplemented in both default and `c-openssl` builds; `crypto:supports/0,1` omits SRP until end-to-end leaves land. |
| Argon2 direct-MFA raw versions other than 16/19 | `password` feature | The reference C NIF accepts any `u32` version; RustCrypto Argon2 models versions 16 and 19. DREAM is exact for those and the package wrapper normalizes to 19. |
| Exact numeric value of large-map `erts_internal:map_next/3` paths | `maps` / `erts_internal` | Large-map paths decode packed child indices against DREAM's canonical routing-hash trie. Negative Small paths use their unsigned immediate payload; negative boxed paths raise `badarg`. OTP's private hash bits and raw numeric path sequence are not portable between VM implementations. Public `maps` iterators round-trip their own paths; hand-authored paths can select different associations or fail against different trie geometry. See [OTP implementation differences](otp-implementation-differences.md) for map iteration guarantees. |
| Backward (N-1) OTP stdlib selection | Release policy | Post-1.0, and about running against older OTP, not a current-pinned-parity gap. |

### OUT-OF-DOMAIN: durable boundaries

Not parity gaps, but durable ownership boundaries:

- `erl_interface` / `jinterface`: C/Java client libs for external programs,
  never loaded in-VM.
- `erl_ddll`: arbitrary `.so` loading is permanently out of scope under DREAM's
  safe-Rust posture. `try_load/3` of a shared object that exists answers
  `{error, no_ddll_available}` where OTP loads it; every answer for the static
  drivers and for missing files matches OTP (`dream_erl_ddll_static_drivers_diff`).
  `runtime_tools`' `trace_ip_drv` is linked in rather than loaded, so `dbg`'s
  failed load is ignored and the driver opens anyway.
- General C-NIF ABI: permanently out of scope (the reason wx needs a dedicated
  native bridge rather than loading `wxe_nif.so`).
- Hostile-tenant isolation: needs an OS/process boundary.
- Erlang-driven distribution carriers: DREAM terminates distribution
  connections in Rust, so no Erlang process is ever a dist controller and no
  dist handle resolves. A custom `-proto_dist` module whose controller calls
  `erlang:dist_ctrl_get_data/1` and its siblings cannot run. The functions
  exist and raise the exceptions OTP raises for a handle that does not resolve
  (`dist.c`): `notsup` from `dist_ctrl_input_handler/2`, `dist_ctrl_get_data/1`,
  `dist_ctrl_get_data_notification/1`, `dist_ctrl_get_opt/2` and
  `dist_ctrl_set_opt/3`; `badarg` from `dist_ctrl_put_data/2` and
  `dist_get_stat/1`. `erts_internal:new_connection/1` and
  `abort_pending_connection/2` keep OTP's pending-entry state per VM, so a
  handle they return resolves in those calls, and
  `erts_internal:create_dist_channel/3` returns `badarg` as OTP does when no
  true `net_kernel` runs. The distribution BIF differential test compares all
  of this behavior with pinned OTP.
- SCTP through the classic inet driver: DREAM links in `tcp_inet` and
  `udp_inet` but not `sctp_inet`, so `gen_sctp:open/0,1,2` answers
  `{error, eprotonosupport}` and `open_port({spawn_driver, "sctp_inet"}, _)`
  raises `badarg`. That is what OTP does on a host whose kernel lacks SCTP; on
  a host with SCTP, OTP opens the socket.
- C-BEAM internal observability: run-queue edges of port work the host runs
  on its own, lock counting, and DTrace/SystemTap probes.
- Ephemeral mid-turn GC status: OTP's `process_info(Pid, status)` can observe
  `garbage_collecting` concurrently while `ERTS_PSFLG_GC` is active. In DREAM,
  garbage collection executes synchronously within a single scheduler turn
  while holding exclusive resident slot access, so concurrent callers do not
  observe a mid-collection `garbage_collecting` window unless GC yields across
  turns.
- Cross-scheduler `process_info` signal round-trip latency: DREAM gives each
  scheduler private process records without shared cross-scheduler process-table
  locks, so `process_info(P, K)` for a process homed on a sibling scheduler
  uses a request/reply signal round trip (~7 us at `+S 8`) rather than OTP's
  `erts_try_lock_sig_free_proc` in-place read.
- Implementation-owned memory, hash, sizing, and reduction internals: per
  [BEAM compatibility](../concepts/beam-compatibility.md) and the full
  subsystem-by-subsystem callout table in
  [OTP implementation differences](otp-implementation-differences.md),
  DREAM owns its internal word widths (61-bit signed small integers vs. OTP's
  60-bit smalls), per-object word layouts (DREAM's physical heap word sizes vs.
  ERTS C struct sizes in `erts_debug:{flat_size,size_shared}` and `process_info`
  heap metrics), atom-table creation order, internal map hashes and 32-way HAMT
  geometry, heap-growth and GC trigger timing, and exact per-BIF / per-signal /
  per-GC reduction numbers and trap mechanics. Differential tests on these
  surfaces verify bounded growth, reclamation, and cooperative preemption rather
  than reproducing ERTS's exact internal numbers.
- Undefined map and ETS iteration order, including the exact sequence of a
  valid `digraph_utils:topsort/1` result (which depends on the unspecified
  traversal order of underlying ETS tables). Within one map, `maps:keys/1` and
  `maps:values/1` preserve the association order of `maps:to_list/1` and the
  default iterator, including after updates that share a literal key tuple.
  The `sofs:family_to_digraph/2` documentation example reaches that boundary
  because OTP leaves graph vertex traversal order unspecified.

<a id="intentional-deviations"></a>

### Intentional deviations: DREAM diverges deliberately

- **Port packet size limit.** A `{packet, N}` port from an OS command refuses
  a packet whose header declares more than 64 MiB (less for a host configured
  with a smaller port buffer) and exits with `enomem`, the reason OTP uses when
  it cannot allocate a packet buffer. OTP has no such cap and waits for the
  bytes while the allocation succeeds. Records completed before the oversize
  header are delivered first.
- **`erts_debug` emulator probes.** `erts_debug:instructions/0` answers `[]`:
  DREAM's interpreter runs none of OTP's specific instructions, whose names
  OTP lists. DREAM has no dirty schedulers, so the dirty-scheduler test BIFs
  `dirty_cpu/2`, `dirty_io/2`, `dirty/3` on a dirty type, and `dirty/3`'s
  `copy`, `send`, `wait`, `reschedule` and exit-probe operations raise
  `notsup`; `dirty(normal, scheduler, type)` and `dirty(normal, error, E)`
  answer as OTP does. `erts_internal:term_type/1` reports a small
  `erts_debug:unaligned_bitstring/2` result as `heap_binary`, the type every
  other small bitstring has in OTP, where OTP reports `sub_binary`. Pinned by
  `dream_erts_debug_surface_diff`.

- **Scheduler and allocator flags without the machinery.**
  `erlang:system_flag(multi_scheduling, _)` records blocks, returns, and
  releases them on exit as OTP does, and `system_info` reports them, but the
  other schedulers keep running. A process runs on the scheduler its pid
  names, so DREAM cannot move the blocker to scheduler 1. A change to
  `schedulers_online` or `dirty_cpu_schedulers_online` reads back at once
  where OTP applies it asynchronously. `scheduler_bind_type` accepts OTP's
  orders and reports the one set, but schedulers do not bind to CPUs.
  `erts_alloc` answers `notsup` for every OTP allocator, OTP's answer for a
  disabled one, because DREAM runs none of them; OTP can answer `ok` for an
  enabled allocator's `sbct`.

- **Microstate accounting measures three states on scheduler threads.**
  `erlang:system_flag(microstate_accounting, true | false | reset)` returns
  what OTP returns, and `erlang:statistics(microstate_accounting)` returns one
  map per thread with OTP's seven states, in nanoseconds. DREAM times
  `emulator` (a process turn, less its garbage collections), `gc`, and `sleep`
  (a scheduler parked waiting for work). It does not track `aux`, `check_io`,
  `other`, or `port`, which always report 0, so time between turns is not
  counted. Only `scheduler` threads are listed: DREAM runs no separate poll,
  aux, async, or dirty scheduler threads to account for.

- **OS signals in an embedded VM.** One VM per OS process owns the signal
  dispositions. In a VM that does not own them, `os:set_signal/2` answers
  `ok`, as OTP does for any valid signal on Unix, but changes nothing: that
  VM's `erl_signal_server` never receives signals. The CLI's VM always owns
  them; an embedded VM opts in through its configuration.
- **`ignore` is a caught, dropped signal.** OTP installs `SIG_IGN`. DREAM
  catches the signal and drops it, so programs started afterwards do not
  inherit the ignore, and `sigchld` set to `ignore` (OTP's boot setting) does
  not make the kernel reap children, which DREAM's port and child-process
  waits rely on. BEAM code observes the same thing in both runtimes: the
  signal has no effect.
- **SIGTERM during boot.** OTP drops a SIGTERM that arrives before kernel
  adds `erl_signal_handler` to `erl_signal_server`. DREAM's boot is slower, so
  until its configured applications run and `init` reports `started` it exits
  0 on such a SIGTERM instead.

BEAM-compat is the rule; these are the consciously-chosen exceptions where DREAM
does not match OTP because OTP's behaviour is a bug, not intended semantics.
Each deviation carries executable or source evidence for its shape, and
reportable upstream OTP defects are filed independently. None of them changes a
result OTP actually returns.

- Term copying preserves internal sharing. OTP's `copy_struct` unfolds a
  shared graph into a tree, so a term crossing into another process, an ETS
  table, or off-heap storage costs its TREE size; DREAM's copy memoises by
  source word past a small threshold, so a graph reachable by several paths is
  copied once and stays shared. The result is structurally identical (same
  equality, same ordering, same `flat_size`) and strictly smaller in memory.
  Not a stylistic choice: without it, `maps:put/3` into a large map re-expanded
  a shared value on every insert, and compiling one `gleam_stdlib` module under
  the `inline` compile option passed 56 GB RSS where C BEAM takes 0.23 s.
  Measured on a 22-deep shared DAG sent between processes: C BEAM 95 ms and
  100 MB, DREAM 140 ms and no measurable growth. OTP specifies no sharing
  behaviour for copies and ships `erts_debug:size_shared/1` and `copy_shared/1`
  precisely because the unfolding is an artifact rather than a contract, so
  nothing a pure-BEAM program can observe changes, only the footprint
  downward. The threshold keeps small copies, which is nearly every message
  send, on exactly the path they were on before. Pinned by
  `dream_inline_copy_blowup_diff`.

- `socket:ioctl(S, sifflags, Name, Flags)` with a flag map OTP cannot encode.
  `prim_socket:ioctl/4` forwards `enc_ioctl_flags/1`'s own
  `{error, {invalid, {ioctl_flag, _}}}` to the NIF as if it were the flag map,
  and pinned OTP 29.1.2 segfaults on both an unknown flag name and a non-boolean flag
  value. DREAM returns that error and stays up. There is no oracle to diff
  against, so
  `dream_socket_modern_ops_diff::dream_rejects_unencodable_sifflags_where_otp_crashes`
  pins DREAM's own answer.

- A valid OTP-small `bs_init_writable` hint above DREAM's binary limit. Pinned
  OTP 29.1.2 passes the value directly to `erts_bin_nrml_alloc`, whose rejection
  invokes `erts_alloc_enomem` instead of raising a BEAM exception. DREAM checks
  its 2^45-byte writable-binary limit first and raises catchable
  `error:system_limit` with the opcode's top frame, leaving X0 and the
  instruction pointer unchanged until exception installation commits. The
  real differential uses bounded hints because asking OTP to allocate tens of
  terabytes risks killing the child or host. The writable-binary capacity guard
  pins the capacity classification and exception-only allocation retry;
  `dream_binary_append_growth_diff` pins bounded hint and OTP-small fallback
  behavior on both engines.

- A `SPAWN_REQUEST` whose argument list is not a proper list. OTP accepts the
  frame, sends the spawn reply, and the child then exits `badarg` from
  `erlang:apply(M, F, Args)` in `erts_internal:dist_spawn_init/1`. DREAM closes
  the carrying connection as a bad frame instead. The scheduler's inbound
  spawn path builds exactly one argument per list element, so carrying a
  non-list would require a separate malformed-spawn carrier for a frame no
  released VM emits. A conforming peer is unaffected; an argument-count versus
  MFA-arity mismatch is not a deviation, because OTP ignores the arity field
  and DREAM does too.

- Atom-table cap exhaustion raises catchable `error:system_limit` rather than
  aborting the emulator. DREAM enforces the configured `+t` capacity directly
  (whereas OTP rounds `+t` up to whole 1024-entry `index.c` pages, so `+t 20000`
  holds 20 000 on DREAM and 20 480 on OTP). Creating
  one more past the cap makes pinned OTP 29.1.2 terminate the entire emulator via `erts_exit`
  (`erts/emulator/beam/index.c::index_put_entry`), writing a crash dump and
  killing every process on the node. DREAM's atom table refuses the atom
  instead, and its callers report the failure where it arose: `list_to_atom/1`,
  `binary_to_atom/1,2`, and `binary_to_term/1,2` raise `error:system_limit` in
  the creating process; `erlang:prepare_loading/2` and `code:load_binary/3`
  return `{error, system_limit}` and a failed autoload surfaces as `undef`; an
  inbound distribution frame that needs a new atom takes its connection down as
  a bad frame. The VM and all sibling processes keep running, and existing
  atoms keep resolving. This choice reflects DREAM's resilience model (typed
  errors rather than process aborts) and the embedded model, where aborting the
  OS process would tear down unrelated host services. Atoms made by native code
  through the Rustler bridge (`Atom::from_str` and friends, OTP's
  `enif_make_atom`) raise `system_limit` the same way. Atoms the VM itself
  names bypass the cap, as OTP creates its equivalents at boot. The atom-limit
  differential test proves the shared capacity, OTP's abort, and DREAM's
  surviving behaviour.

- `dreamvm_net_kernel` answers unhandled `gen_server` calls with `{error, unsupported}`
  immediately instead of timing out. OTP's `net_kernel` handles its known request
  tuples and answers everything else with `{noreply, State}`
  (`lib/kernel/src/net_kernel.erl:1341-1342`), so a caller using
  `gen_server:call(net_kernel, UnknownReq)` blocks until its call timeout
  (default 5000 ms) and exits `{timeout, {gen_server, call, ...}}`. DREAM's
  `dreamvm_net_kernel` surrogate answers unhandled calls with
  `{reply, {error, unsupported}, State}` immediately, failing fast on
  unsupported distribution control requests rather than freezing the caller for
  5 seconds. Exercised in the remote-shell PTY tests.

- `net_kernel:monitor_nodes/1,2` returns `{error, system_limit}` when an
  enable would exceed the VM's 65,536 retained subscriptions. Duplicate
  enables count toward the limit, including while distribution is stopped.
  OTP 29.1.2 tracks enable counts per process and option set without this
  VM-wide ceiling (`erts/emulator/beam/dist.c`).

- A process with `async_dist` enabled suspends when the command queue of the
  distribution connection is full. As on OTP it does not suspend at the busy
  limit (`+zdbbl`), but OTP queues its signals without any bound.

- `erts_internal:purge_module(Module, complete)` answers `false` and keeps the
  old code when a process still uses it. OTP removes the code without looking,
  because `erts_code_purger`, the only process allowed to call it, has checked
  every process by then. `code:purge/1` and `code:soft_purge/1` behave the same
  on both.

- Pending distribution auto-connect operations share a budget of 4,096
  operations and 256 MiB of estimated retained data across peers that are still
  connecting. At the limit, sends suspend until capacity is released or return
  `nosuspend` when requested. Links, monitors, exits, and spawn requests follow
  the `noconnection` path. Exit signals go undelivered without a reply.

- Blocking-pool / dirty-NIF admission saturation raises catchable
  `error:system_limit` rather than queuing unboundedly. When in-flight tasks on
  the blocking pool (used for `DirtyCpu`/`DirtyIo` Rustler NIFs and blocking
  BIF offloads) reach `pool_size + 64`, DREAM rejects new admissions and raises
  a catchable `error:system_limit` in the calling BEAM process instead of
  growing an unbounded queue or stalling normal schedulers.

- `dreamvm daemon` `[node] seed_nodes` background reconnect policy. When
  `[node] seed_nodes` is non-empty in `dreamvm.toml`, DREAM's cluster manager
  periodically re-dials configured seeds and dropped peers as an additive
  daemon-mode mesh feature. When `[node] seed_nodes` is empty (including all
  `erl`-compatible CLI invocations and `net_kernel:connect_node/1` sessions),
  background reconnect is disabled so pure-BEAM distribution and `global_group`
  observe OTP's manual reconnection semantics unchanged.

- Message match-spec association removal during event evaluation cleanly drops
  trace emission rather than segfaulting. When a match specification action such
  as `{disable_trace, Flag}` or `{disable_trace, [all]}` clears the last active
  trace flag for a process during message send or receive event evaluation,
  pinned OTP 29.1.2's `clear_tracer_ref` and `delete_tracer_ref` unlink and free the tracer
  reference, setting `ref->session = NULL`. When `{message, false}` is omitted,
  OTP's `trace_send_session` / `trace_receive_session` proceeds to call
  `is_tracer_ref_enabled` and dereferences `ref->session` at
  `erts/emulator/beam/erl_trace.c:3330`, crashing ERTS immediately with
  `SIGSEGV` (exit code 139). DREAM avoids this crash: removing the process's
  trace association during event evaluation drops trace message emission cleanly
  for that session and completes the send or receive normally, without treating
  the absent association as a semantic failure or raising `error:system_limit`.
  Pinned by
  `dream_trace_event_pattern_diff::send_message_match_spec_association_removal_case_c_divergence`.

- Custom NIF tracer meta callback ABI avoids out-of-bounds stack read. In
  pinned OTP 29.1.2 (`erts/emulator/beam/erl_trace.c:1234`), `erts_call_trace` invokes
  `call_enabled_tracer` with `TRACE_FUN_T_CALL` (`trace_call/5`) instead of
  `TRACE_FUN_E_CALL` (`enabled_call/3`) over a 3-element stack array
  `argv = {tag, ERTS_TRACER_STATE(tracer), t_p_id}`. If the custom tracer NIF
  exports `trace_call/5`, `erts_tracer_nif` invokes it with `argc = 5`, reading
  two uninitialized words past `argv[3]`. If `trace_call/5` is omitted, OTP falls
  back to `enabled/3`, meaning `enabled_call/3` is never queried by OTP. A
  related defect in `erl_trace.c:3405` (`erts_is_tracer_ref_proc_enabled_send`)
  passes `TRACE_FUN_T_SEND` (`trace_send/5`) instead of `TRACE_FUN_E_SEND`
  (`enabled_send/3`). DREAM diverges intentionally for memory safety: the
  enable probe queries `enabled_call/3` (falling back to `enabled/3`) with 3
  arguments, and trace event delivery queries `trace_call/5` (falling back to
  `trace/5`) with 5 arguments. Qualified and pinned by
  `dream_trace_meta_diff` and
  `dream_native_call_trace_and_profile_diff`.

- Match-variable rewriting preserves canonical map invariants and rejects duplicate normalized keys. Ordinary conditional whole-source rewriting is supported for table and trace match specifications. Pinned OTP can additionally preserve duplicate keys when distinct source atoms normalize to the same numbered label: under head `'$25'`, a constant map with keys `'$0'` and `'$4294967296'` retains size 2 and both `'$0'` entries in its list and ETF representation. DREAM's canonical builder detects the collision and refuses compilation rather than silently collapsing entries or producing a malformed map with duplicate keys, intentionally preserving canonical map invariants.

- `zstd:get_frame_header/1` rejects incomplete frame headers instead of reading
  uninitialized C stack memory. In pinned OTP 29.1.2
  (`erts/emulator/nifs/common/zstd_nif.c`), `get_frame_header_nif` checks only
  `ZSTD_isError(res)` and ignores positive `res > 0` return codes from
  `ZSTD_getFrameHeader` (which indicate more input bytes are needed), so inputs
  such as `<<>>` or `<<40,181,47,253>>` return `{ok, Map}` populated from
  uninitialized stack `ZSTD_frameHeader` storage. DREAM intentionally rejects
  incomplete headers (`code > 0`) with `{error, <<"Src size is incorrect">>}`
  and leaves valid complete headers matching OTP.

### Open work and follow-ons

The detailed rows above are authoritative for what each deviation is. Any newly
discovered `ADDRESS` or `VERIFY` gap against pinned OTP is treated as a bug to
close with a differential test against live OTP, prioritizing silent wrong
results and resource/lifecycle failures ahead of loudly missing features.

The generated status pages ([OTP](conformance/otp.md),
[Elixir](conformance/elixir.md), and [Phoenix](conformance/phoenix.md)) render
the same baselines as a per-suite view, so "how far along is DREAM" has an
answer that regenerates rather than being remembered.

The upstream conformance corpus is now a second source of rows. Its per-case
baselines classify every recorded divergence with this register's taxonomy, and
a case that stops diverging shows up in a regeneration diff, signaling that a
row here can close. The baselines record what a suite observed; this register
stays authoritative for what the deviation *is*.
