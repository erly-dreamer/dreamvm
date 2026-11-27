# Changelog

All notable changes to DREAM are documented here. Format roughly
follows Keep a Changelog; pre-1.0 versioning per ADR 0007.

## [Unreleased]

Pre-0.1 (`0.1.0-dev`) work accumulates here following reset from internal
`0.1` through `0.7` construction tags: the unified `dreamvm-core-*` micro-core,
the Rust and BEAM interoperability SDK, native process lifecycle, mixed-language
assembly, embedding, examples, documentation, test-suite acceleration, and
inside-out performance closure. See `docs/reference/what-works.md` and
`docs/reference/known-limitations.md`.

### Literal storage

`persistent_term` values are now literals, as on OTP: `put/2` copies the key and
value once into the VM's global literal pool, and `get/1,2` return that stored
object, so repeated reads in any process are `erts_debug:same/2` and allocate
nothing. `get/0` copies keys and shares values, and `info/0` reports OTP's
memory figure. Module literals share the same pool, and loading a module no
longer copies the pool twice. A local message and a spawn's arguments now share
literals with the sender, as on OTP: a sent module literal or persistent term
arrives as the same object, and `erts_debug:size_shared/1` of a received message
no longer counts its literals.

Replaced and erased `persistent_term` bindings and purged modules now give their
literals back, through OTP's own literal-area collector: DREAM starts
`erts_literal_area_collector` at boot and implements its
`release_area_switch/0` and `send_copy_request/3`. Before an area is freed,
every process that still holds one of its literals gets its own copy, so the
values it holds keep their contents and sharing, and the copy counts toward its
heap and `max_heap_size` as on OTP. Code reloading no longer leaks each old
instance's literals. `erlang:garbage_collect/1,2` on another process now collects
that process rather than the caller.

### Distributed nodes

An embedded VM can run as a distributed Erlang node. With the `cluster` feature,
`dreamvm::distribution` exposes `NamedVm` and `VmCluster`. `NamedVm` boots a VM
under a node name, registers it with EPMD, and accepts connections from Erlang,
Elixir, and DREAM nodes. `VmCluster` starts several connected named VMs in one
process over a private EPMD.
`EpmdStrategy::Private` starts an EPMD that listens on exactly the configured
address, never probes or borrows a daemon that answers there, and takes an
OS-assigned port at port zero, so `127.0.0.1:0` gives a daemon only this host
can reach on a port no other daemon uses. `VmNodeExt::named_node_epmd` reports
the EPMD address a running `Vm` registered with and its `EpmdOwnership`, and a
VM-owned daemon's port is free once the VM stops or drops.

`dreamvm daemon` no longer halts when its standard input closes. Without
`--shell` it boots as `erl -noinput`, so kernel no longer starts an Eshell that
exited on end of input under a service manager. A node named with `--name`,
`DREAM_NODE` or `dream.toml` now reaches kernel as the `-name` / `-sname` init
flag, so OTP's `net_sup` runs during kernel startup and `sync_nodes_mandatory`
and `sync_nodes_optional` peers can connect while kernel waits for them.

`net_kernel:start/1,2` now runs OTP's own `net_kernel:start_link/1` and the
`inet_tcp_dist` listen sequence, so a custom `epmd_module` chooses the listen
port (`listen_port_please/2`) and registers the name (`register_node/3`) from
the `net_kernel` process, and its creation names the node, as under OTP. OTP's
`erl_epmd` holds the EPMD registration for a default node. Its dials resolve
peers through the same module (`address_please/3`, then `port_please/2`), so a
node started this way can run without EPMD. A `-sname`/`-name` boot takes the
same path: kernel's own `net_sup` binds and registers the node, so a custom
`epmd_module` (also with `-master`) is supported at boot, `node()` stays
`nonode@nohost` until `net_kernel` names it, and a registration failure prints
OTP's `register/listen error` and halts with status 1. `ERL_EPMD_PORT` now
reaches `erl` as the `-epmd_port` init flag, as erlexec passes it.

A link to a process on another node is now kept for that process: `link/1` to
a remote pid takes effect (its exit used to be lost, so a linked caller neither
received `{'EXIT', Pid, Reason}` nor died), `process_info(Pid, links)` lists
each remote pid, and `unlink/1` removes it. An exit signal from another node
now names the remote process. A process that
traps exits receives `{'EXIT', RemotePid, Reason}` when a linked process there
exits, when one sends it `exit/2`, and once per link when the connection goes
down; it used to receive the peer's node name in place of the pid, which left
`ct_master:run/1` waiting for a node controller whose exit it could not match.

OTP's own `pg.beam` now serves every `pg` scope, distributed or not. The native
`pg` service that took over its host arities on distributed VMs (the
`dreamvm-bif-pg` crate) and `dreamvm-host-runtime`'s Rust-side `CorePgHost`
scope are deleted, so there is one `pg` authority; a Rust process joins a scope
through `pg.beam` like a BEAM process. `monitor/3` honours `{tag, UserTag}`, and
`demonitor(Ref, [flush])` removes a tagged message, as
`erts_internal:flush_monitor_messages/3` does.

### Runtime and compatibility

A panic inside a linked `#[bif]` now raises `error:rust_panic` in the calling
process and the VM keeps running; it used to unwind the scheduler thread. A
`#[bif]`'s declared `cost` is now charged to the caller's reductions, as OTP's
`BUMP_REDS` charges a BIF's work, including an expression such as
`cost = "len(arg1) / 16 + 1"`; the declaration was recorded but never read. A
port's wire number is its id and generation only, as in OTP; the home
scheduler used to occupy high bits an OTP peer never sees.

`EntryBudget::max_idle` for `Node::eval_bounded` and a multi-scheduler
`VmIsolate::run_scheduled_etf_bounded` is now the wall time the run spends with
nothing runnable. It used to be charged up front from the earliest timer
deadline in the VM, which ended a run waiting for a host or port message when
some unrelated timer was further away than the budget, and could fail a run
whose own timers fit when it read the deadline as a timer fired. A wait for a
distant timer now ends the run when the budget runs out instead of at once.

A map of more than 32 keys now uses DREAM's 32-way HAMT, which supersedes the
earlier OTP-shaped trie. Unordered traversal, formatted output, plain ETF
entry order, and layout-dependent debug sizes can differ from OTP. Ordered
and reversed iterators and ETF with `[deterministic]` match OTP.
`erlang:map_size/1` reads the size in constant time.
`erts_debug:size/1` works on maps again through `erts_internal:term_type/1`,
`map_hashmap_children/1` and `map_to_tuple_keys/1`. `maps:to_list/1` accepts an
iterator, and `maps:put/3`, `maps:update/3`, `maps:merge/2` and map update
expressions return the original map when the result equals it, as OTP does.

`file:read_file_info/1,2` reports a host file's access as OTP does, from
`access(2)` rather than the mode's owner bits, so a file the caller cannot write
reads `read`. Files inside an embedded application or OTP archive report
`undefined` times through every interface, including `erl_prim_loader`.

`erlang:halt/1,2` follow OTP. `halt("Slogan")` prints the slogan, writes an
Erlang crash dump to `ERL_CRASH_DUMP` (default `erl_crash.dump`; skipped when
`ERL_CRASH_DUMP_SECONDS=0`), and exits 1; it used to exit 1 silently. A status
above 255 is truncated as the operating system does instead of raising `badarg`,
`{flush_timeout, 0}` exits 255, and invalid options raise `badarg` with
`cause => badopt`. A custom `-user` module now starts before `.erlang` and
`-eval`, and a raw `{Pid, get_plain_arguments}` request to `init` is answered
with binaries, as OTP's `init` does.

A process that dies of an uncaught error or throw now logs OTP's emulator
report, `Error in process <Pid> with exit value: ...`, through the system
logger with OTP's event shape and metadata. It used to exit without a report.
An `exit/1` death stays quiet, as on OTP.

`erlang:system_flag/2` answers `multi_scheduling`, `dirty_cpu_schedulers_online`,
`outstanding_system_requests_limit`, `scheduler_bind_type`, and `erts_alloc`
as OTP does, and `system_info/1` reads the results back: blocker lists,
`blocked` and `blocked_normal`, the dirty CPU schedulers online (scaled with
`schedulers_online`), the request limit (two per scheduler by default), the
bind type with OTP's deprecation warning, and `notsup` for allocator
parameters. An unknown flag raises `badarg` with `cause => badopt`; it used to
raise `undefined`. Schedulers are not actually blocked or bound to CPUs; see
the parity register.

`max_heap_size` and `message_queue_data` now behave like OTP's settings.
`process_flag/2`, `spawn_opt/2`, and `system_flag/2` take the integer or map
forms with OTP's `badarg` rules. `process_flag/2`, `process_info/2`, and
`system_info/1` report the four-key map, and `system_flag(max_heap_size, _)`
sets the default for new processes. A process killed at its limit logs OTP's
`maximum heap size reached` report when `error_logger` is set.
`message_queue_data` is recorded and read back for any process, and
`system_info(message_queue_data)` answers `on_heap`. Previously the flag
returned a three-key map, `system_flag` changed nothing, and
`process_info(Pid, message_queue_data)` raised `badarg`. Native service,
thread, and scoped processes now collect their heap between messages, so a
long-running native service no longer grows without bound.

A monitor or link on a process that has already exited now answers with
`noproc` only after the messages that process sent the caller before exiting,
as OTP orders it. The `'DOWN'` (or trapped `'EXIT'`) used to go straight into
the caller's mailbox, so with parallel schedulers it could overtake such a
message. `file:open/2` depends on that order: its opener sends
`{Ref, {error, enoent}}` and exits before being monitored. Some boots therefore
logged `file:path_eval(..., ".erlang"): unknown POSIX error: noproc` and a stray
`handle_Info({Ref, {error, enoent}}, _)` from `file_server_2`.

One process's remote signals now reach the wire in the order it produced them.
The node drained the scheduler's outbound queues by category, so
`exit(R, kill), R ! go` delivered `go` before the kill, and `unlink(R), link(R)`
delivered LINK before UNLINK_ID, leaving the peer with no link while the sender
believed it was linked. Each signal is stamped when it commits and one claim
replays them in that order, on the node's own scheduler and on worker
schedulers. A process that unlinked a remote peer and then died no longer sends
a link-death EXIT for the link it had already dropped, as OTP does not.

`erlang:unlink/1` and `erlang:exit/2` accept a port. Both take one on every OTP
release, and both used to raise `badarg` because their bodies see only the
process table. The pair matters more than it looks: OTP's own test system stops
a build it has finished reading with `unlink(Port), exit(Port, die)`, so the
`badarg` failed `init_per_suite` for every Common Test suite whose data
directory ships C sources. A port exit now travels over the owner link
`open_port` creates and nowhere else, so an owner that unlinked first neither
receives an `'EXIT'` nor dies when the port later does; `port_info(Port, links)`
empties with it. `exit(Port, kill)` arrives as `killed`, leaving a port exit
trappable where `exit(Pid, kill)` is not, and a port's monitors now observe the
reason it actually died of instead of `normal`.

`io:format/2` from a process running under an OTP application returns again.
Every such process has that application's `application_master` as its group
leader, and the master does not write: it resolves `group_leader() ==
whereis(init)` once, at its own start, and relays every later io_request to what
that resolution recorded. DREAM registered `init` after the applications had
already started, so each master recorded the transient boot driver's pid
instead, and once the driver exited an io_request relayed through an
application's own group leader was delivered to a dead process, producing no
output, no `io_reply`, and a caller parked forever on an otherwise idle VM. `init` now
comes up before the boot script, and the boot driver adopts it as its group
leader while `user` is still unregistered, which is the order OTP boots in.
Application masters therefore record the atom, so their io follows whichever
process holds `user` when the request arrives.

The modern socket's kernel options moved into a declarative table, and the
table brought thirty more options with it. `{socket, bindtodevice | debug |
dontroute | oobinline | passcred | peek_off | priority | rcvlowat | sndlowat |
timestamp | timestampns}`, `{ip, freebind | hdrincl | minttl | mtu |
multicast_all | multicast_ttl | nodefrag | recverr | router_alert |
transparent}`, `{tcp, congestion | cork | keepcnt | keepidle | keepintvl |
maxseg | user_timeout}`, and the whole `udp` level now work, where they used to
answer `{error, {invalid, {socket_option, _}}}`. Each is one row naming a
`setsockopt(2)` level and number and one of four value shapes, mirroring OTP's
own option tables and their four codecs, so the shapes agree too: a boolean
takes only `true` and `false`, `{socket, debug}` is an integer option despite
its name, `{tcp, user_timeout}` is unsigned and refuses `-1`, and `{ip, mtu}`
is read-only and refuses a write before any syscall.

`socket:supports(options)` and `socket:is_supported(options, _)` now read that
same table instead of a list restated beside it, so an option cannot be hosted
without being reported or reported without being hosted. The advertised set
grew from 42 names to 71, and every one of them agrees with the pinned OTP.

The ten structured `{ip, _}` options are hosted, which closes the IPv4 option
level: `add_membership`, `add_source_membership`, `block_source`,
`drop_membership`, `drop_source_membership`, `msfilter`, `mtu_discover`,
`multicast_if`, `pktoptions`, and `unblock_source`. Their values are
structures rather than scalars, so each has a decoder rather than a table row:
a multicast membership takes `#{multiaddr, interface}` and a source filter that
plus `sourceaddr`, with every address decoding from a 4-tuple or the atoms
`any`, `loopback`, and `broadcast`; `msfilter` takes `null` or
`#{multiaddr, interface, mode, slist}`, whose source count sizes the request;
and `mtu_discover` takes a named mode or any integer. A value that does not
decode is `{invalid, {socket_option, _, _}}` before any syscall, while a
well-formed request the kernel refuses reports its errno. `{ip, pktoptions}`
reports a stream socket's pending ancillary data in the same
`#{level, type, data, value}` shape `recvmsg` uses. `socket:supports(options)`
now advertises 81 names, still with nothing DREAM cannot serve.

`socket:setopt(S, {ipv6, mtu_discover}, N)` accepts an integer mode. OTP's
`decode_ipv6_pmtudisc` takes a known atom *or* any `int`, and DREAM took only
the atom, so a mode with no name (`IPV6_PMTUDISC_INTERFACE`, for instance)
could not be written even though it read back as a number.

`socket:bind/2`, `connect/2,3`, `sendto/3,4,5`, `sendmsg/2,3,4`, and
`sendmmsg/4` now validate a `sockaddr()` map the way OTP does, instead of
accepting addresses it refuses. A map with no `family` key was read as IPv4, so
`socket:sendto(S, Data, #{addr => loopback, port => 9})` reported `ok` after
sending to `0.0.0.0:0`, and `socket:bind(S, {1,2,3})` reported `ok` after
binding `0.0.0.0:0`. IPv4 and IPv6 maps also took any key at all, including the
IPv6-only `flowinfo` on an IPv4 address. Each family now admits only the keys
its defaults define, a non-map raises as `enc_sockaddr/1` does, and the error
carries OTP's shape: the rejected keys in OTP's order, the encoder's reason
answered verbatim by `bind`, `connect`, `sendto`, and `sendmsg` alike, and
`sendmmsg`'s uncaught throw. One deliberate deviation: `socket:connect/2,3` on
a *malformed address value* reports the structured error where OTP 29.0.5
reports `einval`, because `nif_connect` overwrites its own error and connects
with the address a failed decode left behind. That is filed in the upstream
registers rather than reproduced.

`socket:info/1` reports a real `ctype`. It always said `normal`, so a
descriptor adopted from a file descriptor was indistinguishable from one the
runtime created. It is `{fromfd, FD}` when the adoption duplicated the caller's
descriptor and a bare `fromfd` when it did not, and closing does not erase it.

Comparing or hashing a large map keyed by a pid, port, or reference is no
longer quadratic. Both operations walk a map in ascending key order, and a map
holding such a key cannot cache that order, because activating distribution
changes what a VM-local identity compares as. The uncached walk used to rescan
the whole map for its next key at every step: one walk of a 4 097-entry map
spent 25 million key comparisons where sorting the keys once spends 51
thousand, and the cost grows with the square of the map. A `#{Pid => State}`
registry of any size was enough to reach it: comparing two of them, sorting a
list of them, or using one as an ETS `ordered_set` key would stall a scheduler
for minutes. Values, ordering, and iteration order are unchanged.

The modern socket's `otp` option level is hosted. These options never reach
`setsockopt(2)`: OTP keeps them on the esock descriptor and answers from there.
DREAM had three of the eleven, so `socket:setopt(S, {otp, rcvbuf},
{12, 1024})` and `socket:getopt(S, {otp, controlling_process})` both answered
`{error, {invalid, _}}` on a perfectly ordinary socket. `debug`, `iow`,
`select_read`, `meta`, `controlling_process`, `rcvbuf`, `rcvctrlbuf`, and
`sndctrlbuf` now work, with OTP's defaults and its `{error, closed}` on a dead
descriptor.

Two of them do real work. `controlling_process` moves ownership, so a socket
stops dying with the process that opened it and starts dying with the one that
holds it, and only the current holder may hand it on or write `meta`
(`{error, {invalid, not_owner}}` otherwise). `rcvbuf` sizes a `Length = 0`
receive, and its default was observably wrong even for callers that never
touched the option: `socket:recv(S, 0)` on a 20 000-byte datagram returned all
20 000 bytes where OTP returns 8192, and `socket:recvmsg/1` dropped the `trunc`
flag that goes with the cut. Its `{Reads, Size}` form now reads up to `Reads`
buffers from a stream, as OTP's `recv_check_full_maybe_done` loop does. The
receive control buffer picks up OTP's 1024-byte default at the same time.

Relatedly, a `recvmsg` whose control buffer is too small for the ancillary data
is a truncated success with the `ctrunc` flag, as it is on OTP, rather than
`{error, enobufs}`. DREAM does not yet recover the control messages that fit
before the cut, so a partially-truncating buffer reports an empty `ctrl` list
where OTP reports the ones that fit.

Sending to a destination on a node DREAM is not connected to now brings the
connection up and delivers, instead of silently going nowhere, and the same is
true of a remote spawn. In BEAM a send is one of the things that ESTABLISHES a
connection: `!` and `erlang:send/2` always ask for one, `erlang:send/3` asks
unless you write `[noconnect]`, and `spawn/4` and `spawn_request/4` ask with no
way to turn it off. DREAM answered as though the attempt had already failed.
A remote send was parked and then dropped because no peer was in the pool, and
a remote spawn returned `{error, noconnection}` without ever dialling. So
`{Name, Node} ! Msg`, `gen_server:cast/2`, and every `pg` or `global` broadcast
to a node that had not already been meshed by some other means went nowhere,
and a first contact that OTP makes routinely could only be made by pinging the
peer first. `[noconnect]` is unchanged and still refuses to connect;
`spawn_request/4` to a genuinely unreachable node still answers
`{error, noconnection}`, now after the dial has been tried rather than instead
of trying it. A node with no distribution identity is unaffected: it has no
dialler, so it keeps answering immediately.

`run_erl` no longer hangs when the command it supervises leaves a process
running behind it. The supervisor used to notice the child exit and then drain
the PTY to end-of-file, but a PTY master reports end-of-file only once the last
slave descriptor closes, and a backgrounded job or a detached daemon still
holds one. So `run_erl pipe/ log/ 'start-my-thing &'` parked forever on a
command that had already finished: the FIFO pair was never removed, an attached
`to_erl` never learned the VM was gone, and a foreground `run_erl` never
returned to its caller. The supervisor now flushes what is already waiting and
finishes, which is the same bound OTP reaches from the other side by arming a
five-second alarm when its own `waitpid` reports the child gone. Output the VM
wrote before exiting is still delivered to the log and to an attached client.

Bit-syntax parsing runs about twice as fast again. A BEAM process picks, once
per scheduler slot, between a dispatch loop that carries the JIT's call hooks
and one that does not, and it gives the hooks up after a few slots that used no
generated code. The rule for how many slots dated from when DREAM charged a
reduction per instruction; it now charges one per call, as OTP does, so a slot
covers far more work and occurs far less often. A loop that parses a binary
natively and then spends a handful of calls in `binary:matches`,
`binary:split` and a fold was giving the JIT up on every iteration and running
the next parse interpreted. Waiting six idle slots instead of three, and
retrying after 128 instead of 64, keeps it: the maintained binary-parse
measurement falls by half. Pure compute and pure message-passing workloads are
unchanged to four significant figures. VM startup and a few
codec-and-socket measurements cost between 0.3% and 3.4% more, because a
process that has not met a call site before pays to find out whether it can be
compiled. Nothing observable to Erlang or Elixir code changes either way.

`net_kernel:start/1,2` now applies its options instead of reading `name_domain`
and discarding the rest. The old behaviour was not merely a dropped option:
`net_kernel:start(foo, #{bogus_key => 1})` returned `{ok, Pid}` and brought
distribution up, where OTP raises `{invalid_option, bogus_key, 1}` and starts
nothing, so a node could go distributed on a configuration its own author had
got wrong. Every key OTP validates is now validated on the same guards
(`name_domain`, `net_ticktime`, `net_tickintensity`, `dist_listen`, `hidden`,
and unknown keys), and an invalid option set is declined rather than answered,
which lets `net_kernel.beam`'s own validation raise the authentic error. The
deprecated list form is checked against OTP's three clauses the same way, so a
four-element list or a non-integer tick time raises `function_clause` rather
than starting a node. Accepted options now take effect: `net_ticktime` is
carried in milliseconds and rounded up to a whole multiple of
`net_tickintensity`, as OTP keeps it, because the tick interval is the tick
time divided by the intensity and whole seconds cannot express it;
`net_kernel:get_net_ticktime/0` reports what the caller asked for rather than a
hardcoded 60. `dist_listen` and `hidden` are applied to the node's flags, with
OTP's rule that `dist_listen => false` implies `hidden => true`. Options the
caller omits leave the node's boot-derived flags in force, matching OTP's
fallback to `-dist_listen` and `-hidden`.

`erlang:trace/3` and `trace:process/4` on another process, or on
`existing_processes`, now return only after each tracee has applied the change,
as on OTP. Whatever reaches a tracee after the call returns is traced, whoever
sends it, and so is anything the tracee does next, even while it runs on another
scheduler. Before, the change reached the tracee only after the caller's turn
ended, so an event in between could go untraced.

A `receive`-traced process now reports a message once it is scheduled in to
handle it, as on OTP, so with `running` traced too `{trace, Pid, in, _}` comes
before the message's `{trace, Pid, 'receive', Msg}`. A message that reaches a
suspended process is reported when it resumes, or after its `in` when it is
killed.

`erlang:trace_pattern(on_load, How, FlagList)` now covers the modules loaded
after it, instead of being accepted and ignored. It is the only mechanism BEAM
offers for reaching code that is not loaded yet (an ordinary pattern covers the
code that was loaded when it ran and nothing more), and `eprof` and `fprof` each
install one on every run, beside the `{'_','_','_'}` wildcard it completes, so a
module loaded inside a profiling window was silently missing from DREAM's
profile. The request is recorded on the session and replayed as a module-scope
pattern at the same seam that prunes a reloaded module's breakpoints, in that
order: the new generation starts clean, and an on-load pattern is the one thing
entitled to arm it again. Successive requests merge rather than replace, so
`trace_info(on_load, Item)` now reads the merged request back across all eight
items instead of answering `undefined`. Custom meta tracers run their
`enabled` and `trace` callbacks when the resulting patterns fire.

`RegisteredName ! {Owner, {command, Data}}` now commands the port that name is
registered to, instead of raising `badarg`. OTP's `do_send` reaches its port
branch two ways: straight from a port target, and from an atom target once
`erts_whereis_name_to_id` finds no process and `erts_port_lookup` finds a port.
DREAM implemented only the first, so registering a port and writing to it by
name, which is the ordinary reason to name a port at all, failed out of the
mailbox resolver. `erlang:send(Name, Msg)` already worked; the two entry points
now share one resolver, as they share one routine on OTP.

`erlang:send(Port, Msg)` and `erlang:send(Port, Msg, Opts)` now emit the
sender-side `send` trace event that `Port ! Msg` has always emitted. OTP serves
all these forms from `do_send`'s port branch, which traces the send before the
command reaches `erts_port_command`, so a `send`-traced process was silently
invisible whenever it wrote through the function form rather than the operator.
The event reports the resolved PORT even when the caller addressed a registered
name, which is what OTP reports and what `Port ! Msg` previously got wrong for
the name form.

An intercepted MFA's `call` trace event can now be delivered at the point the
claiming arm commits, rather than after its body. OTP's breakpoint sits on the
callee's export entry, so a `call` event precedes everything the body does;
DREAM's ordered intercept chain only learns which arm claimed an MFA by running
it, so its default emit point is after. That is unobservable for an arm whose
body delivers nothing and inverted for one that does: `erlang:send(Port, Msg)`
reported its `send` event before its own `call`, and `erlang:apply/2,3`, which
re-enters the dispatch funnel for its target, reported the TARGET's `call` event
before its own. A debug build asserts the division is complete: any trace
event delivered while an intercept still owes its `call` event fails the
assertion rather than reaching a tracer out of order, which is how the `apply`
pair was found.

Sending `{Owner, {command, Data}}` to a BUSY port now suspends the sender until
the port drains, instead of returning at once. `Port ! Msg` and
`erlang:send/2,3` share OTP's `do_send`, whose port branch answers
`ERTS_PORT_OP_BUSY` by suspending the sender on the port and yielding with
nothing sent, so a writer flooding a port whose reader has stalled feels the
back-pressure the watermarks exist to apply. DREAM was discarding the write's
parking trap on that path, so a flooding writer ran ahead at memory speed and
the port's busy state was invisible from BEAM: a process writing 64 blocks to a
port whose child never reads finished all of them and exited, where OTP's writer
is still suspended on the first busy edge. `port_command/2` was already parking
and is unchanged. A command an idle port accepts still returns immediately, as
it does on OTP.

A busy-port command now also takes exactly ONE read of the port's busy flag,
before its iodata is framed, and every consumer of that decision agrees. The
sender's suspend, the `system_monitor` `busy_port` event, and the enqueue used
to be driven by two independent reads with packet framing between them, and the
flag is cleared from write futures on the reactor, so a `busy_port` event could
name a process that did not suspend.

`peer:start/1` and `slave:start/1,2,3` now boot a child whose first argument is
an emulator `+` flag. OTP recognises two flag sigils, not one: `-` introduces
the init and user flags, `+` introduces the emulator's own (`+S`, `+P`, `+K`).
An unnamed peer puts the caller's `args` first in the child's command line, so
`peer:start(#{connection => standard_io, args => ["+S1:1"]})` handed `dreamvm`
an argv leading with `+S1:1`, which the launcher answered with a usage error
instead of booting. The child died in argument parsing and the caller saw
`{boot_failed, {exit_status, 2}}`, or nothing at all until its boot timeout on
the connection modes that cannot observe a child's exit status.

A node name whose host part the selected name domain cannot run under is now
refused at startup rather than booted. `dreamvm erl -sname n@127.0.0.1`, and a
release whose `RELEASE_NODE` is dotted while `RELEASE_DISTRIBUTION` is `sname`,
print `Can't set short node name!` and exit 1 without running user code, which
is what the same configuration does on OTP. Previously DREAM booted such a node,
and the node it booted contradicted itself: `node()` reported the dotted name
while `net_kernel:longnames()` reported `false`, which is the answer OTP library
code reads to decide how to name a child. A dotless host is unaffected under
either domain, and `-name` with a dotted host is unaffected: OTP accepts both.

A bare `-name` now derives its host part from the resolver, and is refused when
the resolver has no domain. `net_kernel:create_hostpart/2`'s long-name clause
requires both a hostname and a domain and never falls back to the bare
hostname, so `erl -name n` on a host whose `/etc/resolv.conf` carries a `search`
line but no `domain` line prints `Can't set long node name!` and exits 1 without
running user code. DREAM qualified such a name from the kernel hostname alone
and booted, and what it booted was not a long node name at all: `n@myhost`
carries a short host part under the long name domain. Where a domain does exist
the node is now named `n@myhost.example.com` rather than `n@myhost`. The domain
is read the way `inet_config` reads it: from the hostname when the hostname is
fully qualified, then from a `domain` line in `resolv.conf`, then from the
host's canonical name (which is where a Debian-style `/etc/hosts` supplies it).
A `search` line does not supply a domain, on DREAM or on OTP. `-sname` and an
explicit `name@host` are unaffected.

Passing bare Erlang runtime flags to `dreamvm` now starts the VM. Any first
argument beginning with `-` or `+`, other than `--help`/`-h` and
`--version`/`-V`, is read as an emulator command line and runs as though it had
been written `dreamvm erl ...`. This is what lets OTP re-execute the launcher as
the emulator when it starts a peer, slave, or CT node, which resolves the
program to run from `progname` and appends flags with no subcommand word. The
consequence for a non-emulator invocation is that an unrecognised flag now boots
a VM where it used to exit 2 with a usage error: `dreamvm -eval '...'` evaluates
its argument, and a mistyped flag such as `-v` opens an interactive shell that
waits on standard input rather than failing fast. Scripts that pass unvalidated
arguments to `dreamvm` should use an explicit subcommand.

`open_port/2` now accepts the whole legal `busy_limits_port` /
`busy_limits_msgq` watermark band. OTP takes any integer from `1` to
`16#FFFFFFFFFFFFFFFE` (one below the `disabled` sentinel) for each of `Low` and
`High`, and most of that band does not fit a DREAM small integer, so every
watermark above `2^60 - 1` used to raise `badarg`. Both spellings are read now,
and the edges match OTP exactly: `0` and the sentinel itself are still refused,
a negative watermark is still refused, and a `Low` above `High` is still
clamped down to `High` rather than refused.

Large maps (more than 32 associations) now enumerate in their internal
representation order instead of ascending term order. `maps:keys/1`,
`maps:values/1`, `maps:to_list/1`, `maps:iterator/1`, `maps:fold/3`,
`maps:map/2`, `maps:filter/2`, `maps:foreach/2`, and `K := V <- Map`
comprehensions all report that one order and still agree with each other, but
the sequence they report has changed and a `~p` of a large map now prints its
associations in it. Code that folds a non-commutative operation over a large
map, or that compares formatted output byte for byte, sees the difference. BEAM
has always documented this order as unspecified; `maps:iterator(Map, ordered)`
remains the supported way to ask for ascending term order. Map comparison,
`erlang:phash2/1,2`, and deterministic ETF retain OTP semantics.

The reason for the change is that a total order is not survivable even though
it is conforming. Ascending term order puts a given key in the same relative
position at every size, forever, so an upstream loop that grows a map until a
probe key has neighbours on both sides can never terminate:
`ets_SUITE:make_lm_with_dollar/3` doubled until DREAM ran out of memory,
stranding 64 of that suite's cases. Enumeration now follows the map's hash
trie, and the trie's `BuildHasher` is fixed rather than randomly seeded per
process, so the order is hash-distributed and still reproducible from run to
run.
A distribution peer that connects and then stops reading can no longer stop the
node. Ordinary messages already reached the wire through an accumulating
producer that queues the frame, attempts one non-blocking flush, and parks the
sending process behind the distribution-buffer busy limit. Every control signal
(link, unlink, exit, monitor, demonitor, spawn request, spawn reply, and the
noproc replies) instead awaited a blocking socket write, and so did an alias
send. The node coordinator drives those flushes on the same task that drives the
scheduler, so one stalled peer stopped every BEAM process on the node until its
socket drained, which for a peer that never reads is never. All of them now use
the accumulating producer, control signals parking no sender because they have
none to park, which is what OTP does with them.

A peer node started with `peer:start/1` is now a DREAM emulator. OTP re-execs
the emulator by resolving `progname` on `PATH`, and DREAM reported a name that
was faithful but unresolvable: the binary is normally run by absolute path out
of a build or release directory, where OTP's own `erl` script is on `PATH` by
construction. `peer:exec/1` therefore fell back to `default_erts()` and derived
the child from `code:root_dir()`, which under the embedded OTP has no tree on
disk, so starting a `standard_io` peer raised `badarg`. Where a real OTP
installation happened to be reachable the fallback succeeded silently and
started that instead, so peer children were not DREAM at all. The launcher's own
name now joins the compat basenames DREAM already publishes on the VM `PATH` for
`erl`, `mix`, and the rest; `progname` itself is unchanged, since OTP's is
always a bare name too.

`slave:start/1,2,3` and `slave:start_link/1,2,3` now start a node. Those arities
take no emulator argument and re-exec whatever `progname` names, the same
contract `peer` uses, so making the name resolve was only half of what they
need: the launcher must also boot an emulator when it is run under its own name
with bare emulator flags. It recognised only `peer`'s own `-user peer` marker,
and `slave` emits no `-user` flag at all, so its child hit the launcher's
subcommand parser, exited with a usage error, and `slave:start/3` answered
`{error, timeout}` after 32 seconds. Any argument list that leads with a `-`
flag other than `--help` or `--version` is now taken as an emulator invocation;
DREAM's own subcommands are bare words, so they are unaffected. The arities that
name the emulator explicitly (`slave:start/4,5`) and `ct_slave`, which asks for
`erl` by name, already worked and are unchanged.

`net_kernel:longnames/0` no longer contradicts the node name in use. A node
named in `dream.toml` or `DREAM_NODE` resolved to short names whatever its
host part looked like, so a node running `n@127.0.0.1` reported short names for
a name OTP will only run under long names: `net_kernel:create_hostpart/2`
rejects a dotted host under `shortnames` outright. The domain is now derived
from the resolved name when the source named no flag form, and every source
that does name one still wins. OTP code reads this answer and acts on it, so
the effect is not cosmetic: `peer:start/1` takes it when the caller passes no
`longnames` option and was launching peer children with `-sname` on a dotted
host, where they could never connect back to their long-named origin.

A boot-eval expression that sleeps longer than the drive loop's liveness budget
no longer reports a spurious wedge. `erl -noshell -eval 'timer:sleep(35000)'`
was called wedged after 30 seconds because a pending `receive ... after`
deadline was charged against a budget documented as bounding how long the loop
may sit on a drained run queue *without the node moving*, and a pending
deadline is precisely the node scheduled to move. A `receive ... after infinity`
leaves no deadline and is still reported.

Wedge diagnostics now name what the node was waiting on instead of printing an
anonymous process list, and the process list reports the execution owner rather
than the presence of an interpreter task. A Rust-hosted process is described as
a native host with its host type instead of as a BEAM process with a missing
module, and queued signals and cross-scheduler staged messages are reported
alongside the folded mailbox count. A process holding an unprocessed exit
signal no longer renders as one with an empty mailbox and nothing to do.

`erlang:purge_module/1` over live old code no longer aborts the VM. A hard
purge reaches its kill phase only while some process still holds a live frame
in the old generation, and DREAM reaps those holders in bounded batches,
re-parking the purging process between them. That re-park did not save the
process's current module, so the next slot resolved its resume position against
the process's entry module. The two coincide for a `code:purge/1` issued from
the caller's own module, which is why that arm looked healthy;
`erlang:purge_module/1` has its call site in preloaded `erlang`, so the resume
landed at a position with no instruction behind it. Both entry points, and a
holder count that crosses OTP's outstanding-kill bound so the kill phase takes
more than one batch, are locked by a real-BEAM differential against OTP 29.0.5.

`erlang:trace_info/2` now tells a missing function apart from an untraced one.
OTP answers `undefined` when no such function exists, `false` when it exists and
carries no breakpoint, and a value when it is armed; DREAM had no existence
probe, so a typo and an unarmed function read identically, and under the
`{'_','_','_'}` wildcard that `cprof`, `eprof`, `fprof` and `tprof` all install
a nonexistent MFA answered `0`, indistinguishable from "armed, never called".
Existence spans both the loaded-function table and the native BIF registries,
because DREAM serves whole modules natively without loading their `.beam`.
Fixed alongside it: an unknown item now raises `badarg` as OTP does, in place of
the `{Item, undefined}` DREAM used to return. A real-BEAM differential locks all
three states, every item, both orders of the item and existence checks, and the
wildcard read-back against OTP 29.0.5.

`code:purge/1` with a process parked inside the purged generation no longer
takes the VM down, and the whole OTP hard-purge contract is now pinned against
it rather than the crash. The purge returns `true`, the lingering process is
killed, both dormant-fun holders survive untouched, `code:delete/1` and the
final purge report what OTP reports, and the module's loaded state tracks OTP
row for row.

A local fun now calls the code version that created it. Reloading a module left
every dormant closure captured from the old version pointing at the new one, so
a fun made by generation 1 ran generation 1's body before a reload and
generation 2's body after it, and did so by reusing generation 1's entry
label against generation 2's instruction stream, which only lands on the
corresponding function when the two versions happen to agree on labels.
Keeping a local fun on its creating generation is the documented difference
between it and `fun M:F/A`, which follows the latest version and always did.
The same rule settles the stale-fun edges: a fun whose generation has been
purged raises `badfun` instead of silently re-resolving against the surviving
one, a fun whose generation `code:delete/1` merely made old keeps running that
still-loaded code, and a fun whose module has no current generation at all now
raises `undef`, which is what OTP's `error_handler:undefined_lambda/3` raises,
in place of `badfun`. Resolution compares the module digest OTP itself keys fun
entries on, so reloading identical bytes still adopts the retained closures.
`erlang:apply(Fun, Args)` follows the same rule as a direct fun call, which
matters more than it sounds: `erl_eval` applies every fun it evaluates through
that route, so the shell and `-eval` expressions reached a local fun by a path
the fun-call opcodes did not share.

The `undef` those stale funs raise now also carries the frame OTP puts above
it. OTP reaches it through `error_handler:undefined_lambda/3`, whose
`crash(Fun, Args)` builds `{Fun, Args, []}`: three elements naming the fun
VALUE, where an ordinary missing-function `undef` reports a four-element
`{Module, Function, Args, Location}`. Code that inspects an undef stacktrace to
tell "this callback is not exported" from "this fun outlived its code" can now
make that distinction on DREAM.

The reload half, the purge half, the `apply/2` route, and the frame shape were
checked against OTP 29.0.5. For a local
`binary_to_term(term_to_binary(Fun))` round trip, the decoder now resolves
the fun by its module digest, including when that generation is still
loaded as old code.

A function called as `M:F(Args)` with a run-time function name is now traced.
The compiler emits the `apply` opcode for that shape, not `call_ext`, and the
opcode jumps straight into the callee's labelled entry; OTP's breakpoint sits on
that entry and fires whatever route reached it. DREAM's `Apply` and `ApplyLast`
opcodes ran no call-entry seam on their user-module arm, so the callee was
invisible to every tracer: no `call_count`, no `call` event, no
`{return_trace}`. It is an ordinary shape, reached by behaviour dispatch, plugin
tables, and any `lists:foreach(fun(I) -> Mod:F(I) end, L)` whose function name
arrives as a parameter. A parity-register row had attributed the symptom to the
JIT's callee-entry hooks under a forced-inline compile shape; it reproduces cold
at three calls with no compilation involved, so that diagnosis was wrong and the
row now records only the JIT coverage that genuinely remains. A real-BEAM
differential locks the cold arm, a JIT-warm arm, and both the counter and the
`call` message surface against OTP 29.0.5.

A traced function is now reported however DREAM's dispatch reached it. OTP has
ONE breakpoint per function, on the callee's code entry, and it fires whatever
route control took; a traced BIF export is re-dispatched through the export
entry rather than called directly. DREAM resolves an MFA through several
independent routes and only some ran the call-entry seam, so whether a function
could be traced at all depended on which internal table happened to own it:
`erlang:term_to_binary/1` was reported and `/2` was not. The process-BIF table,
the ETS and ETS higher-order tables, the interpreter's whole intercept chain
(the process dictionary, `erlang:system_info/1`, `persistent_term`, `code`,
`file`), and a function reached only as `fun M:F/A` through a higher-order
caller produced neither a `call` event nor a `call_count`. `trace_pattern/3`
still answered with a match count, so the silence read as "this code never ran"
rather than "this VM does not trace it": `binary_SUITE:rinse_and_repeat/2` waits
on exactly the `erlang:term_to_binary/2` event that never arrived. All of those
routes now run the seam, verified across roughly sixty MFAs against OTP
29.0.5 and locked by a real-BEAM differential covering one case per route.

An installed trace pattern no longer reaches into code that was loaded after it
ran. OTP resolves a pattern once, against the code that is current when
`trace_pattern/3` executes, and the breakpoint it installs lives inside each
matched function, so a module loaded (or reloaded) later carries none of it,
not even from the `{'_','_','_'}` wildcard that `cprof`, `eprof`, `fprof` and
`tprof` all install. DREAM stores the pattern and matched it per call, so a
wildcard silently kept growing: `cprof` reported counts for functions that were
not loaded when it started, a reloaded module resumed its pre-load total, and
`dbg:tpl({'_','_','_'}, ...)` delivered `call` events from code the pattern
never matched. Module registration now prunes every breakpoint class covering
that module, and drops its accumulators with them. A real-BEAM differential
locks the late load, the reload, the re-arm that does cover it, and the `call`
message surface against OTP 29.0.5.

Tracing a recursive binary walker now delivers the same term C BEAM delivers.
The compiler reuses such a function's binary match context as the callee's
argument register instead of building a fresh sub-binary, so every call after
the first was traced with an internal, position-carrying value: the tracer saw
`is_binary/1` answer false, `~p` and `term_to_binary/1` raise `badarg`, and an
order comparison against the received term abort the VM. A match spec whose
guard compared the argument aborted the VM from the traced process itself. The
argument list is now normalized where it is built, so a match context is
published as an ordinary bitstring of its unconsumed bits, to the match-spec
evaluator and the tracer alike, with the context's own read position untouched.
A real-BEAM differential locks byte-aligned and sub-byte walks against OTP
29.0.5.

A process spinning in a self-tail-recursive loop now observes the signals sent
to it, whatever engine runs the loop. The reduction boundary reached inside
JIT-compiled native code drains the signal queue before surrendering the slot,
exactly as the interpreter's own boundary does, so `loop() -> loop().` is
killable by `exit(Pid, kill)`, a linked `trap_exit` parent receives the
`{'EXIT', Pid, Reason}` the exit owes it, and `erlang:garbage_collect(Pid)`
aimed at such a process answers instead of blocking forever. The JIT is
default-on in the shipped binary, so this was the default path for any hot loop
it admitted. A real-BEAM differential over five loop shapes locks all three
guarantees against OTP 29.0.5.

Explicitly suspending a process already parked in `receive` now holds it as
OTP does: it reports `suspended`, keeps accepting messages in order without
running, and wakes only after the suspender's last matching resume. While
held it still handles signals: trapped exits and monitor downs convert into
its mailbox in arrival order, `exit(Pid, kill)` terminates it immediately,
and `erlang:garbage_collect/1` and `check_process_code` requests are served
against its saved state with completion replies and reduction accounting,
all without executing its code. A real-BEAM differential locks the contract
against OTP 29.0.5, including a live heap payload surviving the
under-hold collection. DREAM saves the remaining receive time on the
first hold and restarts the timer with that duration on the final release.

Signals queued behind a fatal exit are no longer lost when the target is
parked on an asynchronous operation. A process blocked in a socket read, a
file operation, or any other trapping call used to have its whole signal
queue discarded while the scheduler searched it for the exit, so a `link/1`
or `monitor/2` request that arrived in that window was answered to nobody:
the observer waited on a `DOWN` that could never arrive, and a supervisor
built on that `DOWN` parked forever. The queue is now folded exactly as it is
for any other process, so a request that reached the target reports the
target's real exit reason, one that arrived after it reports `noproc`, and a
pending `unlink/1` still gets its acknowledgement. In the same path an
abnormal port exit (`badsig`) is now fatal to a parked non-trapping owner
instead of being dropped, which had left the owner alive with its parked
operation silently abandoned and running the code after the blocking call. A
real-BEAM differential locks the port-exit behaviour against OTP 29.0.5.

Unix `os:cmd/1,2` no longer blocks a scheduler thread while a command runs.
The caller traps while a cancellable worker owns the shell and one merged
stdout/stderr pipe, so other processes keep running, and a background child
that inherits the pipe (`os:cmd("sleep 100 &")`) no longer delays the return
past OTP's end-of-transmission marker. `max_size` bounds the bytes read
instead of truncating a complete allocation, `infinity` imposes no fabricated
cap, and with `exception_on_failure` the framed subshell status is decoded as
an arbitrary-precision Erlang integer under OTP's own `max_size` re-check,
including its `badarg` when the bound cannot contain the frame. Killing the
caller releases the worker promptly and leaves the command to finish under a
shared reaper. A real-BEAM differential locks the framing, bounds, status,
scheduler-progress, and lifecycle surface against OTP 29.0.5.
Deeply nested ETS and trace match specifications now raise `system_limit`
instead of exhausting a scheduler stack: the sole match-spec compiler bounds
its active frames like OTP's `dmc_expr` stack guard, and every ETS BIF,
cached handle, and continuation preserves OTP's malformed-source `badarg`
versus resource `system_limit` distinction, including `select_replace`'s
badarg precedence for key-changing clauses.

`erlang:trace_pattern/2,3` and the session forms now publish call profiles
with OTP's semantics: real source compiles before profile-only and subject
checks, `local`, `meta`, and the profile classes publish to independent
surfaces, and `pause`/`restart` follow OTP's shared per-function breakpoint:
on a function that already carries any breakpoint class they materialize an
absent profile class as an active zeroed breakpoint, while on a bare function
they install nothing. A live differential covers these rules against OTP 29.0.5.

Map term ordering now follows BEAM: two maps compare by size, then by their
key sets in ascending term order, then by their values in ascending key order,
with all keys compared before any value. The previous comparator reached the
values first and ordered atom keys by DREAM's intern index rather than by name,
so two equal-size maps with different keys could sort backwards, silently
reordering `lists:sort/1,2`, `lists:max/min`, `lists:merge`, `ordsets`,
`gb_trees`, `gb_sets`, ETS `ordered_set` traversal, and every guard or
comparison operator applied to maps. A live differential against OTP
29.0.5 drives each of those surfaces.

Generated Mix release scripts can now select DREAM directly when assembled
with `include_erts: false` and DREAM's compatibility directory first on the
target `PATH`. The launcher treats `-boot_var` as init state instead of
misparsing its uppercase variable as application environment syntax. Unix
installations now include standalone `run_erl` and `to_erl` entries backed by
the existing PTY, FIFO, version-1 session, and rotating-log implementation.
They use monotonic pipe numbers, OTP's terminal profile, live resize and SIGINT
forwarding, and restore the terminal on detach, so generated `daemon` and
attach workflows do not require a system ERTS.

Modern TCP sockets now serialize concurrent stream readers, stream writers,
and listener acceptors with OTP's one-current plus bounded FIFO queues. Head
completion, cancellation, and process exit promote exactly one successor;
close aborts all waiters, live waiter counts are accurate, and forced
backpressure no longer lets concurrent writes interleave. A real-BEAM
differential locks the public ordering, cancellation, exit, close, count, and
no-leak behavior against OTP 29.0.1.

Modern `socket` Unix-domain streams now cover open, pathname and Linux abstract
bind/connect, listen/accept, endpoint names, live options and metadata,
send/receive, shutdown, close, and both deadline and `nowait` sendfile calls.
They use the same bounded FIFO operation queues and tracked cancellation as IP
streams, report unnamed endpoints as `<<>>`, and advertise the `local`
capability. Local sockaddr validation matches OTP's strict map-key and
255-element/byte limits, including native-name encoding of nested Unicode
lists without recursive Rust parsing. The pinned OTP release's observable
AF_LOCAL counter placement under `num_dinet6` is retained and documented as an
upstream issue. Modern Unix-domain datagram sockets also support binding,
addressed sends and receives, and connected sends and receives where the
host supports them.

Modern stream and datagram operations now encode OTP's named and integer
message-flag lists into the live host syscall mask. Capability discovery is
truthful, unknown and malformed flags retain OTP's error split, and `peek` and
out-of-band behavior are differential-locked across the ordinary, address, and
message APIs. Closing a connected stream with `{socket, linger}` set to `abort`
now suppresses Tokio's implicit graceful write shutdown, so the peer observes
the same reset as OTP.

Named embedded nodes now support multiple scheduler workers. Distribution keeps
peer ownership on one coordinator while routing worker operations, lifecycle
events, and migration-aware completions across the scheduler set.

Normal Rustler-compatible NIFs now convert arguments and returns through
Rustler 0.37.4's `Decoder`, `Encoder`, and semantic return contracts in one live
call arena. Application codecs, return-type aliases, `NifResult<Term>`, every
`Error` variant, `Return`, and owned-binary returns work through the shim;
decode, body, and encode panics raise `nif_panicked` as on stock BEAM.
The ordinary compatibility surface now also covers options, tagged results,
maps, ranges, paths, truthiness, Erlang-style options, safe binary ownership
and iodata conversion, term inspection, and list/tuple/map helpers. The
three-leg stock-BEAM/shim/native oracle pins exact map duplicate behavior and
Rustler 0.37.4's flattened-binary iodata re-encoding rule. The shim and stock
oracle are now exact-pinned to 0.37.4; safe default/NIF-version/serde feature
spellings unify through the upstream chain, `BigInt` is gated exactly by
`big_integer`, and the raw-ERTS `allocator` feature remains a loud permanent
boundary.
Rustler resource magic references now have one joined stock/shim certification
path for exact equality, hashing and map keys across clones, ordinary ETF,
`LOCAL_EXT`, and textual references. The same unchanged NIF source also checks
safe/trusted live recovery, registered-name lookup plus `Env::send`, and old
encoding rejection after delete, purge, and reload; focused DREAM tests retain
the foreign, expired, stale-incarnation, terminal-VM, distribution-return,
callback, and scheduler ownership cases that stock ERTS cannot expose under one
NIF's authority.
Rustler's `NifMap`, `NifTuple`, `NifRecord`, `NifStruct`, and `NifException`
derives now keep their upstream product shapes, directional selection, generic
and borrowed bounds, field errors, and exception-marker asymmetry. Invalid
derive declarations receive stable diagnostics, and unknown options are never
silently swallowed.
Rustler's `NifUnitEnum`, `NifTaggedEnum`, and `NifUntaggedEnum` derives now
preserve upstream atom and tuple/map shapes, snake-case names, directional and
generic bounds, field failures, and declaration-order first-success decoding.
The same-source stock-BEAM/shim/native oracle covers overlapping untagged
decoders and canonicalizes only Rustler-unspecified map visitation order.
Rustler `NewBinary` source now builds mutable bytes inside a normal call and
consumes them into `Binary` or `Term` through the same call arena. Root and
module paths, lifetime confinement, and the non-codec trait boundary have
compile-time coverage. The stock-BEAM/shim/native oracle checks fully
initialized mutation, both consuming conversions, and a zero-length buffer.
DREAM safely zero-initializes and currently copies completed nonempty bytes at
freeze time; callers must initialize bytes and cannot assume zero-copy or ERTS
storage placement. Dirty environments remain unsupported because they do not
carry DREAM's call-scoped term arena.

Server-side TLS accepts now preserve OTP's pre-handshake socket contract:
`ssl:peername/1`, `ssl:sockname/1`, and `ssl:controlling_process/2` work on the
socket returned by `ssl:transport_accept/1,2`, and the endpoint and owner survive
the staged handshake transition. The inets `httpd` HTTPS differential locks the
real accept, handoff, inspect, handshake, and request-serving sequence.

Rust-to-BEAM evals and typed imports now dispatch registered native BIFs with
ordinary BEAM precedence. Built-ins can be direct targets even when the loaded
OTP module contains a `nif_error` stub for the same function.

ETS default-backed counter and element updates now validate and publish in one
keyed transaction, so a rejected `update_counter/4` or `update_element/4`
leaves no default row and concurrent first updates cannot overwrite each
other. `ets:new/2` now requires an atom name for anonymous tables too, and its
two-element `{heir, Pid}` option matches OTP's silent ownership transfer while
the explicit three-element form remains message-bearing.
Snapshot restore now returns and loads through the restored table's public
handle (its name atom or ETS magic-reference tid) without leaking an internal
numeric ID. `tab2file/3` option failures are ordinary error tuples, missing
names and stale tids return `badtab`, invalid identifiers still raise
`badarg`, and validation failures leave an existing destination untouched.
`ets:info/1,2` now rejects invalid identifier shapes instead of treating them
as missing, hash-backed navigation raises `badarg` for an absent anchor while
retaining `'$end_of_table'` for a present terminal anchor, and malformed
`repair_continuation/2` calls report OTP's wrapper `function_clause` frame.
The `stats` info item now exposes an OTP-shaped tuple backed by DREAM's actual
hash geometry, and `binary` reports the shared roots retained by large stored
binaries and sub-binaries while omitting copied small values.
The exported ETS internal request/delete BIFs now preserve their stdlib
protocol: `internal_request_all/0` returns a live request ref with one reply per
scheduler, and the two internal deletion paths return exact counts while
retaining access checks, continuation-holder behavior, scan accounting, and
atomic all-shard mutation.
Fixed hash-table `ets:slot/2` walks now retain deleted positions as empty slots
until the last `safe_fixtable/2` holder releases them. A caller that advances
the slot number while deleting every returned key therefore visits the complete
initial table, matching OTP. Serialized `select/3` continuations are also
differential-locked through `repair_continuation/2`; their opaque tuple layout
remains native to each VM backend.

Process edge behavior now matches OTP when monitor tags, exit cleanup, and
timer options overlap: `demonitor(Ref, [flush])` removes custom-tagged monitor
messages, registration rejects observably dead targets before publishing a
name, and `read_timer/2` rejects the cancel-only `{info, Bool}` option.
On an unnamed node, monitoring an external pid now returns a reference and
immediately delivers `DOWN(noconnection)`, while the remote registered-name
form retains OTP's `badarg`. Push-only Rust substrate monitors use the same
terminal message; acknowledged process-home monitors retain their typed
`RemoteUnsupported` result.

Sequential tracing now keeps OTP's process-local clock and LastCnt separately
from the event/wire token snapshot. Consecutive sends preserve LastCnt;
receive, spawn inheritance, explicit serial updates, token clearing, global
reset, distribution, exits, and scheduler migration now share that model.

Atom-table inventories and crashdumps now follow each VM's own atom admission
order. A co-resident VM that interned the same canonical atom earlier can no
longer reorder another VM's diagnostics.
Every higher-order row in the committed `lists` differential oracle now runs
through a real pinned-OTP closure fixture and the scheduled interpreter. The
ten rows that the layer-local BIF runner must skip are no longer accepted on
the strength of adjacent broad tests alone.
The `dreamvm crashdump` OTP-text path now decodes quoted atom rows before
rendering JSON. Quote delimiters and escaped backslashes from real
`erl_crash.dump` files no longer become part of the reported atom identity.

`erlang:system_flag(dirty_cpu_schedulers_online, N)` now validates OTP's
positive configured bounds, returns the previous per-VM count, and updates
`system_info(dirty_cpu_schedulers_online)`. The compatibility count remains
separate from DREAM's actual worker topology.

RAM-file positional reads and writes now decode their offsets as signed
32-bit values. Negative scalar, vector, and raw-driver positions return OTP's
`einval` replies before indexing, allocation, or buffer mutation.

Raw `prim_file` descriptors now retain the exact VM-local identity of their
opening process. Sibling reads, writes, positioned I/O, seek, sync, truncate,
copy, native-handle extraction, and close raise
`not_on_controlling_process` before filesystem effects; opener exit closes the
resource without blocking a scheduler behind in-flight dirty I/O. Closed
descriptor close now returns OTP's `{error, einval}` tombstone result.

OTP launcher and code-path edge semantics now match the pinned runtime when
both `-sname` and `-name` occur, including the selected hostname qualification;
when `code:where_is_file/2` names a directory; and when code-path
application-name matching classifies a bare `ebin` entry.

Named nodes now preserve `net_kernel:longnames/0` when native distribution
withholds OTP's boot flags, and `net_kernel:set_net_ticktime/1,2` drives OTP's
rounded transition protocol across every live plaintext and TLS peer instead
of reporting an unsupported mutation.

Crypto public-key operations now accept negative `key_integer()` terms with
OTP's exact wrapper semantics: minimal signed two's-complement octets are fed
to the unsigned backend. RSA, DSS, and DH component lists also match OTP's
integer-headed whole-list conversion and mixed-list error ordering.

Sendfile capability discovery now advertises the compiled modern socket
backend. Public `socket:sendfile/5` returns immediately with OTP's sendfile
select token under backpressure, retains the input descriptor across
`prim_socket:sendfile/4` continuations, and participates in tracked
cancellation, close, and owner-exit cleanup; its ordinary deadline path keeps
the same final byte counts. Public `file:sendfile/2,5` also reaches the
existing native transfer for DREAM's classic socket resource, preserving
OTP's byte counts, payloads, option validation, and filesystem error shapes.

Classic inet `{deliver, port}` now changes active TCP and UDP data to OTP's
port-protocol shape. TCP preserves framing while bypassing HTTP term parsing;
UDP carries the raw family, peer port, and address prefix. Open-time and live
option changes honor list, binary, and header payload forms while close, error,
and passive notifications retain their normal inet tags.

Crypto wrapper failures now preserve OTP's exception taxonomy and top stack
MFA across unknown ciphers, key families and curves, public-key algorithms and
digests, RSA crypt directions, `supports/1`, and `bytes_to_integer/1`.
`strong_rand_bytes/1` also rejects sizes above `INT_MAX` before allocation.

OTP oracle tooling now recursively canonicalizes maps and round-trips nested
partial-bit binaries, shares the interpreter JSON fixture path inventory, and
reports runtime errors distinctly from malformed oracle entries. Trace fixture
rewrites and the BIF gap inventory now cover their complete registered
surfaces. The orphaned mailbox-value-crate generator has been retired; mailbox
and selective-receive parity remain owned by the maintained process oracle.

Crypto metadata now covers every hash and cipher advertised by `supports/1`,
including SHA-512 truncations, SHAKE, BLAKE2, legacy ciphers, SM4 modes, and the
generic AES-CFB8 alias. Complete public metadata maps are differentially
checked against OTP 29.0.1, and advertised-inventory completeness is also
checked with the optional OpenSSL backend enabled.

Bounded system and I/O edges now match OTP's wrapper and native boundaries:
`os_mon:init/1` accepts only `[]`; `prim_file` ignores unknown proper mode
elements, preserves improper-list and copy-length clause failures, and accepts
any atom as copy-to-EOF; service-port lookup performs OTP's unsigned extraction
and 16-bit truncation; and resolver `EAI_ADDRFAMILY` remains distinct from
`EAI_FAMILY`. A committed real-BEAM differential pins the exact results,
exception classes, and top MFAs against OTP 29.0.1.

Unicode `~tc` now preserves `io_lib`'s raw integer chardata until the group-
leader device boundary. Negative integers, surrogates, and values above
U+10FFFF fail there with OTP's `{error, format}` device reply and `badarg`
surface, including the public `io:format` frame, original arguments, and
EEP-54 device cause. Rejected writes emit no partial output, unhandled `-eval`
failures terminate with status 1 instead of entering the no-shell serve loop,
including on named/distributed nodes, and diagnostics retain the exact input
expression bytes. Valid scalar boundaries continue to render byte-identically.

The `{caller}` trace match-spec action now reports the frame a tail call did not
consume, which is the frame OTP reports. `matchCaller` does not read the traced
process's running position: it reads the word on top of its stack and resolves
that as a return address. A tail call has already removed the calling function's
frame (`call_last` deallocates it, and `call_only` never allocated one), so
the caller OTP names is the nearest ancestor whose frame survives. A local,
cross-module or `apply_last` tail call therefore reports the function one level
further out, a stacked tail chain collapses to the last function that made a
non-tail call, and a tail call made by a process entry point reports
`undefined`. DREAM resolved the action from the running position for every call
shape, which is right for a non-tail call but named the tail-calling function
everywhere else. Because `fprof` rebuilds its call graph from this action, the
previous answer attributed callees to a frame that was already gone. Non-tail
calls are unaffected, and an armed `{return_trace}` does not change the answer
on either engine.

`call_time` and `call_memory` are now charged for an MFA served by an
interpreter intercept. `erlang:put/2`, `persistent_term:get/1`, `code:which/1`,
`file:read_file/1` and the rest of the ordered intercept chain are ordinary
exported functions to OTP, which arms and reports them like any other, but DREAM
opened neither per-process cursor for them: `trace_info({erlang, put, 2},
call_time)` answered an empty list where OTP answers a row. An empty list is not
a small number, because `tprof` drops absent rows, so the function vanished from
the profile rather than reporting zero. Which arm of the chain claims an MFA is
only decidable by running it, so the seam fires after the intercept body, and a
cursor opened there would charge the caller with the callee's cost and the
callee with the caller's next span. A finished call needs no cursor: the seam
now charges the interval from both of its ends, flushing the caller as of the
call's start and resuming it at the return. Hit counts are exact.
`call_memory` charges DREAM's physical process-heap allocations, so off-heap
updates such as writes to the process dictionary contribute zero words.

A dynamic `apply(M, F, A)` whose target is `erlang:apply/2` is now counted once
rather than twice. That entry was counted by a special case in the apply/3 path,
added when the intercept chain ran no call-entry seam and nothing else would
have counted it. The chain grew a seam, the special case stayed, and every
profiling class reported 2 against OTP's 1. `eprof:profile/2` runs its workload
through exactly that shape, so its `erlang.apply/2` row carried the doubled
figure. The seam is now the single owner of the entry. A static
`erlang:apply(Fun, Args)` still reports nothing at all, matching OTP, because it
compiles to an instruction that never reaches the export entry.

## [0.7.0] - 2026-07-11

The performance and native-code internal milestone. The type-specializing
Cranelift JIT, multi-scheduler serving scale-out, and curated Rust-native NIF
boundary shipped together with the standing OTP 29 compatibility sweep.
Several measured performance residuals remain assigned to the v0.8 parallel
program and v0.9 cleanup. See `docs/perf/runs/v0.7-cut-2026-07-11.md`
in the annotated `v0.7.0` tag for the cut evidence.

## [0.6.0] - 2026-06-30

The production-grade OTP-fidelity milestone (ADR 0020): "give it a try; it
should feel basically the same." ~2300 commits since v0.5.0. An internal
milestone gate, not a public release. The five v0.6 gates (roadmap section
"v0.6"): no known incompatibilities, runs-anything-but-NIFs via the same
interfaces, multi-node Phoenix LiveView with cross-node presence, no fidelity
regressions, and an empty BEAM-shaped backlog. Perf is a REPORT, not a gate
(the dispatch-ratio close is v0.7).

### Headline: multi-node Phoenix LiveView, cross-node presence

The `just acceptance` gate boots three same-host DREAM nodes over mutual-TLS
dist + a shared EPMD, runs the real Phoenix app on each, and asserts genuine
cross-node behaviour: a LiveView on n1 observes n2's `Phoenix.Presence.track`
via the `pg` PubSub mesh, then n2's broadcast reaches n1. 23/23 acceptance
files green (cluster, liveview_wire/deep_wire, phoenix_features, http2,
partition_heal, tls_mesh, global_converge, mnesia_dist, cross-node alias/exit).

### Distribution + clustering (completed)

BEAM-triggered outbound connect (`net_kernel:connect_node` + `net_adm:ping`
dial from inside a daemon, byte-matching OTP 29.0.1); on-demand
`net_kernel:start/1,2`; default-dist `peer:start_link` boot-concurrency +
socket-alt connection; inbound-ping reply over dist; dist-startup ordering;
`DOP_*_FRAG` fragmentation; remote group-leader I/O + `rpc`/`erpc` over
`spawn_request`; alias send; OTP-28 unified signal; registered-name cross-node
monitors; growing-backoff auto-reconnect after dropped peers; node-down
EXIT/DOWN fan-out; `mnesia` end-to-end over dist.

### Observability / introspection (ADR 0016)

Trace match-spec evaluation + `enable_trace`/`disable_trace` actions; trace
timestamps + scheduler/proc events + `exception_from`; `system_monitor`
busy/long_message_queue; cross-process `process_info` introspection (backtrace,
stack_size, dictionary, garbage_collection_info, live `sequential_trace_token`);
IP-tracer port + `:dbg`; `seq_trace`; `:recon` / `observer_cli`; crash-dump
text producer; `statistics(io)` live counters.

### Coverage of `erlang:*` BIFs

Zero `erlang:*` residual where a standard OTP 29 build succeeds (the sole gap
is the out-of-domain `wxe_util` GUI NIF). NIF-absent surfaces stay
honest-`notsup`-matching-a-NIF-absent build. Opcode coverage 91.7% (every
opcode a standard OTP 29 `erlc` emits). Per-module stdlib coverage verified
against the OTP 29.0.1 export surface.

### Compat-binary tree: drop-in toolchain

`erl`, `erlc`, `iex`, `elixir`, `mix` symlinked drop-in; VM startup flags
(`+S`, `+P`, `+W`, `+fnu/+fna`, `+pc`); `$ELIXIR_ERL_OPTIONS`; `-user <Mod>` +
`peer:start(standard_io)` round-trip; ERTS break menu (full input surface);
`prim_tty` libc `wcwidth` FFI for host-faithful columns. Single self-contained
binary: embedded OTP (`.beam` + include + priv) + embedded Elixir stdlib
(`embedded-otp` / `embedded-elixir` features), `dreamvm link` relative
symlinks, copy-anywhere proven; a real embedded Elixir `mix release` boots
end-to-end.

### Substrate / scheduler / GC

Narrow-`Term` program N0-N5 (shrink-the-enum, dense node-index table, immediate
pid/port packing, magic refs); multi-scheduler N-thread runtime (ADR 0014
R1-R6) with `+S N` parallel-independent-compute scaling + N=CPU default; the C4
copying collector default-on (the GC-spine milestone); HAMT backing for maps
>32 entries (byte-identical to OTP 29.0.1); cross-scheduler `process_info`
request/reply RESUME primitive.

### Perf: the Application-latency report (FAIL at +S1, expected; closers are v0.7)

The ADR-0019 aggregate application-latency rig landed + was first run
2026-06-30 (`docs/process/perf-phase05-aggregate-2026-06-30.md` in the
`v0.6.0` tag). Real-application latency classes
cluster at a coherent 2.9-3.9x isolated interpreter-dispatch floor; the
dispatch-ratio close (the JIT) and the parallel-scaling close (R6) are v0.7.
Per ADR 0020 perf is a REPORT, so it does not gate the milestone.

### Resilience + correctness

`dreamvm escript` O(n^2)-HAMT-copy host-OOM fix; Rust-substrate OOM safety
bounds; `code:delete`/`code:purge` dispatch invalidation; `zlib:deflateParams`
via necessary-FFI (ADR 0021); SSL compat gaps (close/2, certs_keys, active-N
passive, transport_accept timeout); native `file:consult`/`path_consult` +
`dets` `get_until` via the VM-apply trampoline (KA-3). Hundreds of
differential-sweep BEAM-compat fixes against the pinned OTP 29.0.1.

## [0.5.0] - 2026-06-04

### v0.5: active-mode socket delivery (A7)

- **Active-mode socket messages**: `gen_tcp`/`ssl` `setopts({active, once | true
  | N})` now deliver `{tcp, S, Data}` / `{ssl, S, Data}` (and `{tcp_closed, S}`
  / `{tcp_error, S, R}` and the `ssl_*` equivalents, plus `{tcp_passive, S}` /
  `{ssl_passive, S}` when an `active:N` budget reaches zero) into the
  controlling process's mailbox. A tokio reader task over the socket's read half
  feeds a process-global delivery registry (`dreamvm_resources::socket_delivery`)
  that the scheduler drains each slot, applying OTP's `once`/`N`/`true` re-arm
  semantics (`inet_drv.c` `INET_CHECK_ACTIVE_TO_PASSIVE`) and waking a parked
  owner. `getopts` reports the live `active` state. This unblocks the
  LiveView/WebSocket path (Bandit/Thousand Island `setopts(active, once)`).
- **Port message delivery wired**: `PortTable::drain_port_messages` existed since
  v0.3 but was never called in the scheduler, so port stdout never reached a
  mailbox. The scheduler now drains it each slot alongside sockets, delivering
  `{Port, {data, Bytes}}` / `{Port, eof}` / `{Port, {exit_status, N}}` /
  `{Port, closed}`.
- **Deferred**: `controlling_process/2` owner-check (`{error, not_owner}`) and
  the `tcp_sync_input` mailbox flush; both need the caller pid, which the
  shared `fn(&[Term])` BIF dispatch surface does not thread down.

### v0.5: scheduler run-loop (K1)

- **Unified single-scheduler run-loop**: a DREAM node now serves real
  workloads (HTTP/WS + cross-node dist + timers) on one scheduler thread
  without wedging. Reductions, BIF trap/resume, and the node drive loop are
  one cohesive model.
- **BIF trap-and-resume**: blocking `gen_tcp`/`ssl` BIFs (accept/recv/send/
  connect) trap instead of `block_on`-ing the scheduler thread. They spawn a
  tokio driver task, arm a result channel, flag the trap, and return a
  placeholder via the new L5 `dreamvm_resources::async_bif` registry (sibling
  of `socket_delivery`). `dreamvm-interp` surfaces `InterpError::Trapped` after
  each synchronous BIF dispatch (`CallExt`/`CallExtOnly`/`Apply`/`ApplyLast`)
  when the trap flag is set; `dreamvm-sched` parks the caller and
  `resume_completed_traps` drains finished traps each slot, writing the result
  into `X[0]` and unparking. Off a scheduler slot the BIFs fall back to
  `block_on` (unit-test path). `inet`/`ssl` resource tables moved from
  thread-local to `OnceLock<Mutex<HashMap>>` so the worker-thread driver can
  register the accepted socket itself.
- **Distinct trap-park state**: trap-park uses `ProcessStatus::TrapWaiting`,
  not `Waiting`: a receive-parked process wakes on any message, a trap-parked
  process must not (its IP is past the call), so the two have opposite wakeup
  semantics.

### v0.5: substrate opcodes (A1-A5)

- **Binary pattern matching (A1)**: real consume/match side of BEAM bit syntax,
  replacing the v0.4 `UnsupportedInstruction` stubs for `bs_match`,
  `bs_start_match*`, and `bs_get_tail`. New `Repr::MatchContext`
  (`BinaryMatchContext`) is a bit-cursor over `Arc<[u8]>` sharing storage with
  sub-binaries (no copy, no `unsafe`); bit-extraction is bit-exact against OTP
  `erts_bs_get_integer_2` (`erl_bits.c:170`): MSB-first, big/little/native
  endian, signed two's-complement, `i64`->`BigInt` promotion.
- **Binary construction (A2)**: real produce side (`bs_create_bin`). DREAM can
  now build binaries (HTTP responses, JSON, WS frames) from bytecode. New
  `BinaryBuilder` accumulates sub-byte fields across byte boundaries
  (`push_integer`/`push_binary`/`push_utf8`/`16`/`32`/`push_float`/
  `push_string`/`from_prefix`), truncating per `erl_bits.c:1019`. Added
  `Exception::system_limit_no_interner` (error code 15). Float16 rounds
  nearest-even (BEAM-compat).
- **Float-arithmetic opcodes (A3)**: the BEAM float-opcode family DREAM could
  not execute (`fconv`, `fmove` (load/store directions), `fadd`/`fsub`/
  `fmul`/`fdiv`, `fnegate`) now evaluate in a dedicated grow-on-demand
  float-register bank (`fr_regs: Vec<f64>`) held separate from the X/Y files,
  with the FP-exception model.
- **`>i64` inline-literal promotion (A5)**: inline integer literals that do not
  fit `i64` now promote to `Repr::BigInt` at lowering rather than raising
  `IntegerTooWide`.
- **Idle-process timer wakeup (A4)**: a process parked on `receive ... after
  Timeout` now wakes when the timer fires (scheduler park/unpark integrated
  with the timer wheel).

### v0.5: application boot (B-tier)

- **`dreamvm-application` (B1/B1b)**: the OTP `application_controller` as a
  registered DREAM process with a Rust body (same posture as the logging
  backend): tracks loaded/started apps + start types, owns the `ac_tab` env
  table (`{{env, App, Key}, Val}` shape), and the `application:start` boot path.
  The interpreter intercepts `application_controller:*` external calls (load/
  start/stop/which/loaded/is_running/get_env/set_env/unset_env). B1b mirrors
  OTP's `application_master`: `start_application/2` redirects the caller into
  `dreamvm_app_master:boot/4` (a DREAM-shipped `.beam` module) which spawn-links
  a master process running `Mod:start(Type, Args)`, so the callback's
  `proc_lib:start_link` + supervisor `init` park and resume like any other
  process, with no native stack ever blocked. Start-type exit policy
  (permanent/transient/temporary) is live (`application_controller.erl:856`,
  `application_master.erl:67`).
- **`dreamvm-config` (B2)**: `dream.toml` -> `VmConfig` (serde + toml,
  `deny_unknown_fields`), with precedence CLI flags > env > `dream.toml` >
  defaults resolved per-field. Ingests `sys.config`/`.app`/`vm.args`, seeding
  B1's `ac_tab` through `ApplicationController::set_env` (precedence
  `set_env` > `sys.config` > `.app` env, matching OTP). CLI gains `--config`
  / `--log-level`; `[code]` paths join the resolver at ADR-0010 rung 3.
- **`dreamvm-logging` (B3/B3b)**: a real `:logger`/`error_logger`/SASL backend
  replacing the v0.4 no-op stubs. Native `logger:*`/`error_logger:*` BIFs (all
  levels x arities, `allow/2` hot-gate matching OTP `less_or_equal_level`,
  process-metadata trio, report formatting), a process-global `Backend`
  singleton with a bounded ring buffer (the crashdump read API), an 8->5
  tracing bridge preserving `otp.level`, SASL report framing per
  `error_logger_tty_h`, and idempotent `tracing-subscriber` init
  (`DREAM_LOG` > `RUST_LOG`). B3b adds the logger config/handler boot MFAs +
  process-metadata warn-once.
- **`counters:*` + time BIFs (B4)**: a Phoenix/LiveView dep-tree audit found
  `counters:new/2`/`get/2`/`add/3` (HEEx engine, every template diff) and
  `System.unique_integer`/`system_time` on the mount path; both land natively
  in `dreamvm-bif-erlang`.
- **ETS `select`/`match` family (B5)**: `ets:select/3`, `select/1`,
  `select_delete/2`, `match_delete/2` for `Phoenix.Tracker.State`'s CRDT
  (presence join/leave/list). `select/3` snapshots the full match result on the
  first call (sound under the single-scheduler model); empty -> `'$end_of_table'`,
  non-positive limit -> `badarg`.

### v0.5: distribution + clustering (C-tier)

- **Inbound acceptor (C1)**: `DistServer`, the receiver half of the dist
  handshake: binds a listener, runs the acceptor-role handshake (cookie
  validated inside erly's `Handshake::accept` per `dist_util.erl:202`), and
  routes an accepted connection identically to a dialed one. Shares
  `default_dflags(published)` (incl. `DFLAG_V4_NC`) with the client.
- **EPMD registration + visible mode (C2)**: swaps to erly's public `bind`
  (which performs `ALIVE2_REQ`), advertises `DFLAG_PUBLISHED`, and threads node
  identity (name, cookie, listen addr, EPMD addr) into both registration and
  handshake. The L9 coordinator holds the `DistListener` (and its EPMD
  registration) for node lifetime.
- **Multi-peer pool + accept loop (C3)**: collapses the separate accepted/dialed
  maps into one `HashMap<String, PooledPeer>` the L9 coordinator owns, with a
  continuous `accept_loop`; `poll_all` drives every peer in one step;
  `broadcast(to_name, msg, from)` fans a term to a registered name on every peer
  (the surface D2's 2PC consumes).
- **Concurrent drive loop + nodedown fan-out (C4)**: `poll_all` splits into a
  concurrent gather (`join_all` over each peer's `poll_with_timeout(50ms)`,
  disjoint `&mut`, no task spawning) and a sequential route, so a quiet peer no
  longer stalls delivery on an active one for up to a tick. On peer disconnect,
  `nodedown_fanout` mirrors the reverse-exit hook; `send_net_tick_failed` kept
  distinct from `connection_closed` in `nodedown_reason` (`net_kernel.erl:583`).
- **Node-creation identity (C4b/C4c)**: the EPMD-assigned creation word is
  adopted into the node identity; a local pid/port/ref's node + creation are
  resolved at wire-encode time.
- **TLS distribution transport (C5)**: the `-proto_dist inet_tls` equivalent.
  Handshake + dist frames over a mutual-TLS socket via
  `erly-erldist-tls-tokio`, beside the plaintext path. `DistTransport` /
  `DistListenerHandle` enums keep the router transport-blind; `DistTlsConfig` +
  `PeerVerifyMode` build the erly TLS config from cert/key/CA PEM; a no-cert /
  wrong-CA peer is rejected at the TLS handshake.
- **pg host adapter + cross-node (C6/C7)**: `dreamvm-host-runtime` supervises an
  `erly-pg-host-tokio` adapter (C6); C7 wires the pg host cross-node over
  distribution + adds the local pg BIFs. The node re-emits captured pg sends to
  close cross-node convergence.
- **Cluster mesh on boot (C8/C9)**: the daemon dials seed nodes on boot,
  accepts inbound handshakes off the tick budget, and gains a `[cluster]
  seed_nodes` + `[dist]` EPMD-address knob; simultaneous-connect arbitration
  follows OTP's `MyNode > Node` tiebreak; the TLS poll read window is bounded to
  speed mesh convergence.

### v0.5: on-demand code loading (D-tier)

- **Runtime code search path (D1)**: an on-disk lazy loader + `CodePath`
  resolver per ADR 0010 (`-pa`/`-pz`/`ERL_LIBS`/`dream.toml [code]` rungs).
- **Auto-load hook wired end-to-end (D1b)**: a cross-module call/apply miss
  (`CallExt`/`CallExtOnly`/`apply`/`apply_last` + `apply_fun` re-entry) now
  signals `InterpError::ModuleNotLoaded { module, resume_ip }` instead of
  `undef`; the scheduler resolves the `.beam` on the `CodePath`, loads +
  registers it in both the `CodeServer` and the interp `module_table`, then
  re-runs the slot at `resume_ip`. On `NoFile` it arms a `failed_autoload` hint
  and re-runs so the dispatch raises a real `undef` (no infinite load/retry
  loop), mirroring OTP `error_handler:undefined_function/3`. Auto-load fires
  only when a code server is wired; a present-but-missing-export stays a genuine
  `undef`. Adds the `code:*` BIFs (`ensure_loaded/1`, `load_file/1`, `which/1`,
  `get_path/0`, `add_path*`, `lib_dir`, `priv_dir`, `is_loaded/1`,
  `where_is_file/1`) via native dispatch-loop interception. The daemon builds a
  real `CodePath` and application-boot code path.
- **Cross-node hot reload 2PC (D2)** and **canary routing + rollback (D3)**: a
  `dreamvm-code-server-cluster` 2PC coordinator for cross-node hot reload, plus
  per-process canary pin, `can_load` probe, `rollback_to_old` reverse swap, and
  reverse-migration enforcement.

### v0.5: acceptance + tooling (G/Z-tier)

- **3-node acceptance harness (G1a/G1-prep/G1b)**: a private-EPMD harness + an
  in-process TLS-mesh oracle, the cluster-formation + crash-handling halves, the
  acceptance LiveView fixture (Presence + lock + `mix.lock`), and the
  TLS-handshake test un-ignored (C8/C9). The 6 Phoenix-boot G1b assertions
  remain `#[ignore]`d pending the OTP-runtime boot; a substrate blocker
  (file I/O + BIF-dispatch shadowing) is recorded.
- **CLI growth (Z1)**: `dreamvm-cli` gains daemon / node-runner + cluster
  subcommands.
- **CBOR crashdump (Z2)**: a CBOR crashdump writer in `dreamvm-logging` + a
  `dreamvm crashdump` reader.
- **Differential-oracle pass (Z3)**: oracle coverage extended across the merged
  v0.5 surface (ADR 0008).

### v0.5: audit + correctness fixes

- **Unified node-wide Ref counter (#56)**: `make_ref/0` and the
  monitor/spawn_monitor minter now draw from a single node-wide counter in
  `dreamvm-term`. Before this, three allocators each started at 1 and minted
  byte-identical refs, so a `make_ref/0` tag could collide with a live monitor
  ref and let a `{DOWN, Ref, ...}` be mis-matched as a `gen_server` call reply.
  Adds `erlang:monotonic_time/0` (Elixir `System.monotonic_time/0` + telemetry
  span path); `monotonic_time` is `Instant`-backed (not wall-clock) with a real
  `time_offset`; `make_ref/0` is single-atomic unique.
- **Application-lifecycle teardown (#54)**: `application:stop/1` now delivers
  `exit(MasterPid, shutdown)` so the master + top supervisor + every owned
  gen_server/ETS table/socket tear down (was a per-stop/start leak);
  `NodeTerminated` drives OTP's controller terminate pass first; the controller
  signal queue is drained (`application_controller.erl:856`,
  `application_master.erl:67`).
- **Faithful `hibernate` (#55)**: `erlang:hibernate/0` made faithful + a real
  `hibernate/3` (the `proc_lib` path).
- **Owner-EOL socket/listener close (#63)**: `close_owned_sockets_for_owner`
  closes owner-held sockets and listeners on process exit.
- **GC force-close gate (#61)**: `ForceCloseResourceDropHook` now gates on
  last-reference (`strong_count == 1`).
- **Type-test dedup (#60)**: a full `Term::is_*` predicate set in `dreamvm-term`
  is the single source of truth for the `is_*/1` BIFs and the ETS match-spec
  guard eval; `is_integer`/`is_number` match stored bignums; a debug-assert
  pins the eager-demote invariant.
- **Guards + comparison (#57)**: `erlang:==/2` made exact at the integer-vs-float
  edge; ETS match-spec splits guard `==`/`=:=` (arithmetic vs exact) and makes
  the expr position strict (rejects a bare tuple) like OTP.
- **pg `$gen_cast` wire-form (#58)**: corrected the `local_data` `$gen_cast`
  wire form (DREAM->OTP interop bug); pg `join/3`/`leave/3` error reasons match
  OTP.
- **`H1b` hygiene**: `bs_set_position` bounds guard; `dispatch_table` derived
  invariants + `unsafe` forbidden; `inet`/`ssl` `setopts` bad-active-value
  handling aligned; logging test-isolation sweep.

Post-v0.4 cleanup pass (no new milestone; hygiene + correctness).
Includes the Phase-2 independent audit resolution: ~159 accepts across
26 crates, 42 recorded declines, and documented deferrals.
50 commits since the v0.4.0 post-ship base with full `just preflight` green
at every step.

### BEAM-compat error shapes

- **`erlang:error/2`**: implements the 2-argument form (`error(Reason, Args)`);
  `Args` is threaded into the caught exception for OTP-faithful error reporting.
- **`badmap` exceptions**: `maps:get/2`, `maps:get/3`, `maps:put/3`,
  `maps:update/3`, and `maps:remove/2` now raise `{badmap, NotAMap}` rather than
  `badarg`, matching OTP's `map.c` error paths. New `Exception::badmap` and
  `Exception::badmap_no_interner` constructors in `dreamvm-error`.
- **`raise/3` stacktrace validation**: validates that the `Stacktrace` argument
  is a proper list of `{M,F,A,_}` tuples; raises `badarg` if malformed (OTP
  `bif.c:raise_3`).
- **`erlang:error/3`** (`EEP-54 error_info`): deferred to v0.5; see Deferrals.
- **Port registration**: `register/2` and `whereis/1` now accept ports in
  addition to pids. `ProcessTable::register_name` extended to hold either
  a pid or a port (OTP `register.c:175-231`).
- **pg non-atom Scope**: `pg:which_groups/1` raises `function_clause`; the two
  members BIFs return `[]`, matching OTP's asymmetric handling (`pg.erl`).
  `pg:group()` ETF conversion now preserves the arbitrary term shape.
- **ssl error shapes**: `ssl:listen/2` with empty options -> `{error, nooptions}`;
  non-integer port -> `error:function_clause`; non-socket setopts/getopts ->
  `error:function_clause`. iodata accepted in `ssl:send/2`.
- **inet/gen_tcp improvements**: iodata accepted in `gen_tcp:send/2`; atom and
  tuple addresses accepted in `connect`; service-name port atoms resolved;
  `peername`/`sockname` return live kernel addresses; `recv(_,0)` drains all
  buffered data.
- **jiffy structured errors**: all encode/decode failures now raise the
  jiffy-faithful inner reason term (`{invalid_string, Bin}`, `{invalid_ejson, T}`,
  `{Pos, invalid_json}`, `invalid_argument`) instead of a bare `badarg`.
- **crypto error shapes**: iodata accepted in `crypto:hash/2` and
  `crypto:mac/4`; `crypto:strong_rand_bytes/1` raises `{error, low_entropy}`
  on RNG failure rather than panicking; oracle reason-checks tightened.

### Distribution protocol: DFLAG_V4_NC and link/monitor completeness

- **`DFLAG_V4_NC`** (`0x1000_0000`): added to DREAM's mandatory capability set.
  Without this flag OTP 26+ rejects the handshake; DREAM could not connect to
  any modern OTP node.
- **`DOP_UNLINK_ID` / `DOP_UNLINK_ID_ACK`**: two-message unlink protocol per
  OTP 26+ requirement; replaces the old one-message `DOP_UNLINK`.
- **`DOP_EXIT` link semantics**: `DOP_EXIT` carries `link_exit: true` to
  distinguish link-propagated exits from explicit `exit/2` signals; the signal
  drain removes the link on link-propagated exits.
- **`DOP_MONITOR_P` (pid target)**: incoming monitor requests now routed
  correctly to `Signal::Monitor` with monitor entry recorded.
- **REG_SEND routing**: inbound `DOP_REG_SEND` resolves against
  `ProcessTable`'s registered-name table via `DreamNode::route_reg_send`.
- **Reverse dist exit hook**: `DreamNode::exit_local_process` drives
  `DOP_EXIT` / `DOP_MONITOR_P_EXIT` to all peers that linked to or monitored
  the dying local process; the forked per-node name registry removed (dead
  variant deletion; the shared `ProcessTable` registry is authoritative).
- **Oracle**: distribution client unit tests assert the mandatory dflag set
  directly; live-node integration test (`TEST_ERL_SNAME`) covers the
  handshake round-trip.

### ASN.1 PER opcode correctness

- **Complete PER encoder**: `encode_integer`, `encode_length`,
  `encode_constrained_whole_number`, `encode_normally_extensible_constrained`,
  `encode_bit_string`, `encode_octet_string`, `encode_enumerated`,
  `encode_boolean`: all implemented OTP-faithfully from `asn1_erl_nif.c`.
- **BER error positions**: `{error, {position, N}}` tuple matches OTP's C NIF
  error shape; iolist inputs accepted.
- **Differential oracle**: `gen-asn1-oracle` xtask spot-checks PER encoding
  results against live OTP 28.3; 12 oracle entries.

### GC heap-size growth table

- **OTP heap-size table**: GC now uses the 26-entry Fibonacci-derived growth
  table from `erts/emulator/beam/erl_gc.c` (sequence 233, 309, 421, ...,
  capping at `sys::MAXHSIZE_DEFAULT`). Previously used a fixed 2x multiplier,
  which diverged from OTP's observed heap-growth pattern.

### Scheduler fairness and exit-reason fixes

- **Normal/Low priority fairness**: Normal-priority processes now get 3
  reductions per scheduling round, Low-priority processes get 1; matching
  OTP's priority-queue scheduler ratio (`erl_process.c`).
- **Undef spawn fix**: spawning a process for a missing function now raises
  `error:undef` in the spawned process (rather than silently returning a
  bad term to the spawner).
- **`exit(self(), normal)` semantics**: a process calling `exit(self(),
  normal)` exits normally without leaving a residual `kill` marker; matches
  OTP's cross-vs-self distinction in `erl_process.c:exit_2`.
- **Exit reason preservation**: when a signal kills a process the actual
  reason (`kill` signal -> exit reason `killed`) is now preserved in the
  process exit record rather than being overwritten.

### FunClosure rework

- **`FunKind` discriminant**: `FunClosure` gains a `kind: FunKind` field
  distinguishing `Local` (make_fun3) from `External` (export-fun) funs.
  `dreamvm-ir`'s `NewFun`/`Export` lowering tags the kind at compile time.
- **Creator pid**: `FunClosure` gains `creator: Option<Pid>` stamped by
  `make_fun3` in the interpreter.
- **`fun_info/2`**: `erlang:fun_info/2` implemented, returning `{Key, Value}`
  pairs for `module`, `name`, `arity`, `type`, `env`, `pid`; matches
  `erl_bif_info.c:fun_info_2`.
- **ETF NEW_FUN_EXT blocker recorded**: the `old_uniq` (first 27 bits of the
  module MD5) is not yet computed; the `dreamvm-etf` crate records the blocker
  explicitly.
- **`dreamvm-bif-pg` closure compatibility**: tests updated for new
  `FunClosure` fields.

### Oracle keystone and reason-checking

- **Exception class assertion**: the oracle's `then_exception` arm now asserts
  the exception class (error/exit/throw) from the oracle entry. Previously the
  class was bound to `_expected_class` but never checked.
- **`expected_reason` field**: `OracleEntry` gains an optional
  `expected_reason: Option<String>` field; when set the harness parses the
  term-notation string and asserts the caught reason matches.
- **Bignum parser**: the integer parser in `parse_term_notation` widened from
  i64 to arbitrary-precision via `num_bigint::BigInt`; bignum oracle entries
  now expressible.
- **Per-crate oracle expansion**: ~30 new entries across interp, lists, sched,
  mailbox, crypto, jiffy, asn1, bif-erlang, test-fixtures, atom-table, all
  with exception-class and reason assertions.

### Port registration and process exit semantics

- **Port registration live path**: `ProcessTable::register_name` extended to
  accept `ErlPort` in addition to `ErlPid`; `register/2` and `whereis/1` BIFs
  updated to dispatch to either the pid or port arm.
- **Exit signal routing**: `Scheduler::distinguish kill-vs-link` distinguishes
  kill signals from link-propagated exits; the exit reason delivered to the
  dying process's links reflects the correct cause.

### BIF additions and correctness

- **`erlang:error/2`**: registered in `BifTable`; oracle entry pinning the
  caught reason shape.
- **`erlang:fun_info/2`**: implemented (see FunClosure rework above).
- **`lists:reverse/1` on non-list**: raises `function_clause` (was `badarg`);
  matches OTP.
- **`lists:sum/1` with non-number element**: raises `badarith` (was `badarg`);
  matches OTP.
- **Lists higher-order BIF front-guards**: `map/2`, `filter/2`, `foldl/3`,
  etc. now check `is_function(Fun, Arity)` at the entry guard and raise
  `function_clause` when the argument is not a fun of the right arity,
  matching OTP's guard-fail path.
- **`atom-table` length guard**: atoms with names exceeding OTP's 255-character
  limit now return `AtomTableError::NameTooLong` instead of panicking.
- **`atom-table` ord0 formula**: OTP's staggered-shift collation formula
  corrected; oracle entries verified against live OTP.
- **`code_server` `on_load` detection**: reads from the Code chunk (not the
  Attr chunk); matches OTP compiler's `beam_asm.erl:113-122` which deletes the
  key from attributes and emits the `on_load` instruction in the Code chunk.

### Infrastructure

- **Tokio `current_thread` runtime**: `Vm::start` now builds a
  `current_thread` runtime (not `multi_thread`). The BEAM execution model
  is cooperative/preemptive at the Erlang level; a multi-thread runtime
  introduces unsynchronized concurrent execution of BIF calls.
- **Non-ASCII hygiene**: en-dash character in `dreamvm-error` module doc
  replaced with ASCII `--` (project ASCII-only rule).
- **Stale BIF count removed**: hardcoded total-BIF-count from `dispatch.rs`
  docs removed; the count was stale and misleading.
- **OTP-fixture drift check**: `gen-*-oracle` xtasks now include an explicit
  drift-check step so stale committed oracle entries are flagged.
- **OTP citations corrected**: `dreamvm-rust-process` doc comments had
  fabricated OTP citations replaced with accurate references.

### Deferred to v0.5 (with engineering reasons)

See "Deferrals" section below for the full list with engineering reasons.

### Deferrals (Phase 2, v0.5 targets)

- **Float-opcode execution** (`fmove` family + FP exception model): DREAM cannot
  execute float arithmetic from bytecode today; the `fmove`/`fadd`/`fsub`/`fmul`/
  `fdiv` opcode group requires the FP exception model from
  `erts/emulator/beam/instrs.tab`. Engineering reason: float execution is a
  coherent sub-project; partial implementation without the exception model
  produces silently wrong output.
- **Idle-process timer wakeup** (scheduler park/unpark loop): processes parked
  on a `receive ... after Timeout` do not wake up when the timer fires; the
  scheduler park loop does not yet integrate with the timer wheel. Engineering
  reason: requires a dedicated "timer fires -> unpark process" path in the
  scheduler that does not exist; the timer wheel itself shipped but the
  integration is incomplete.
- **`>64-bit` inline-literal loader**: `erly-beam-disasm` raises
  `IntegerTooWide` for inline integers that do not fit i64; the DREAM IR
  loader does not yet promote these to `Repr::BigInt`. Engineering reason:
  requires coordination with erly (the disasm crate must expose the raw
  bignum bytes, not just the error); erly-coordinated fix.
- **`erlang:error/3`** (EEP-54 `error_info` map): the 3-argument form adds a
  `{error_info, Map}` payload to the exception. Engineering reason: no current
  Phoenix-path consumer; the 2-argument form covers the v0.5 acceptance test.
- **Distribution malformed-peer-reason validation**: incoming EXIT / DOWN
  reason terms from remote peers are not yet validated for shape; a malformed
  peer could propagate junk through DOWN messages. Engineering reason: a
  peer is cookie-authenticated (partially trusted) at v0.3-v0.4; full
  validation is a trust/resilience hardening item for v0.5.
- **Send-to-registered-port delivery**: `erlang:send/2` (and `!`) to a
  registered port name queues the message but the port driver does not yet
  deliver it; requires real port mailboxes. Engineering reason: `dreamvm-port`
  uses pipe I/O, not an Erlang-style mailbox; the mailbox integration is v0.5
  work.
- **Oracle generators as true regenerators**: with `gen-asn1-oracle` as the
  exception, the `gen-*-oracle` xtask subcommands verify a subset of the
  committed oracle against live OTP. Full regeneration would overwrite
  hand-curated entries. The regenerator vs spot-checker distinction is a
  deferred ADR-0008 decision.
  The current approach is honest about its provenance (headers say "spot-check").

### Workspace gates (Phase 2)

All Phase-2 commits landed with `just gate` green (fmt-check + clippy -D
warnings + check-layers). Final `just preflight` green (fmt + build +
clippy + test + check-layers) on the consolidated tree.

### Phase-1 changes (post-v0.4 cleanup, pre-audit)

- **apply_fun unsafe removed**: `BifProcess` gains a `Ctx` GAT; the
  raw-pointer escape hatch in `ProcessImpl::apply_fun` and the
  `BifCtx`/`BifCtxHandle` indirection are deleted; `dreamvm-interp`
  is back to `unsafe_code = forbid` (closes ADR 0009 deviation).
- **Process name registry**: `ProcessTable` now owns the registered-name
  table; `register/2`, `unregister/1`, `whereis/1`, `registered/0` are
  live; `gen_server:start_link({local, Name}, ...)` registers correctly.
- **BIFs added**: `erlang:phash2/1,2` (BEAM-exact); `io:format/1,2` and
  `io:fwrite/1,2`; `term_to_binary/1` and `binary_to_term/1` (via new
  `dreamvm-etf` crate).
- **Signal / cluster fixes**: signal-queue drain order locked at
  `LoopRec`; apply_fun recursion depth-guard (`system_limit`); hibernate
  GC roots fixed; stacktrace catch error-class wrap; reduction-boundary
  preemption + signal check wired.
- **Timer wheel**: new `dreamvm-timer` crate; `start_timer/cancel_timer`
  are real; scheduler polls expiry each slot.
- **Float Display**: `impl Display for Term` matches OTP
  `io_lib:format("~p", _)` float semantics.
- **Tokio-runtime safety**: `bif-inet` and `bif-ssl` use `Handle::try_current`
  + `block_on` fallback; safe inside and outside a tokio runtime.
- **Dispatch modularization**: `dreamvm-interp` dispatch loop split into
  per-category submodules (data, guards, maps, control).
- **Layer-8 restructure**: `dreamvm-node` moves to layer 9; `dreamvm-cli`
  moves to layer 9; `dreamvm-distribution` stays at layer 8.

## [0.4.0] - 2026-05-28

The OTP-behaviour-end-to-end + Phoenix-readiness-substrate release.
Ships 7 new crates (`dreamvm-types`, `dreamvm-rust-process`,
`dreamvm-jit-cranelift`, `dreamvm-bif-asn1`, `dreamvm-bif-ssl`,
`dreamvm-bif-pg`, `dreamvm-bif-inet`), 31 new BEAM opcodes, real
higher-order BIFs for `lists:*` and `maps:*`, ETS production
hardening, and the full gen_server + supervisor + gen_statem +
hot-reload OTP-behaviour loop running on DREAM.

### Headline

`g1b_gen_server_full_lifecycle` and `g1d_supervisor_restart_end_to_end`
both pass: a real `gen_server:start_link/3` returns `{ok, Pid}`,
`gen_server:call/2`/`cast/2` round-trip messages, `gen_server:stop/1`
terminates cleanly, and a `supervisor:start_link/2` with
`one_for_one` strategy correctly restarts a worker after
`exit(Pid, kill)`. Workspace ships at 1379 tests passing / 0
failed / 0 ignored.

### What landed

**Pre-foundation (P chunks)**:
- `Repr::Resource(ResourceRef)` + `ErasedResource` trait
  (relocated to layer 4 so `Repr` can wrap NIF resources without
  inverting layers; P1 + A2 added `as_any` for typed downcast).
- `Repr::BigInt(NumBigInt)` with eager-demote invariant; arith
  BIFs use `checked_add` + BigInt fallback (P2).
- `BifProcess::apply_fun` trait surface (P3; real impl at A1c
  with `ProcessImpl<P>` re-entrant dispatch; A1c also added the
  `Repr::Fun(Box<FunClosure>)` term).

**Opcode coverage (A1)**: 31 new BEAM opcodes across A1a-d:
structural (jump, case_end, get_hd/tl/list, get_map_elements,
put_map_assoc/exact, is_map/tuple, select_tuple_arity, trim,
update_record, wait_timeout), guards (is_nonempty_list,
is_tagged_tuple), try/catch (catch, catch_end, try, try_case,
try_end, raise), fun-call (make_fun3, call_fun, call_fun2, apply,
apply_last), recv-marker (4 near-no-ops), test_arity,
binary-match stubs (bs_start_match4, bs_get_tail, bs_match).

**Foundation BIF + ETS hardening (A2-A6)**:
- A2 `bif-crypto`: 14 hash algorithms + `crypto:hash_xof/3`
  (SHAKE) + `crypto:mac/4` HMAC + streaming hash via
  `Repr::Resource`.
- A3 `bif-ets`: `update_element`, `update_counter` (incl. BigInt
  overflow promotion), `lookup_element`, `foldl`/`foldr` HO.
- A4 higher-order `lists:*` (11 BIFs) and `maps:*` (5 BIFs) via
  `BifProcess::apply_fun`; `Term::cmp_equiv_eq` for BEAM `==`
  numeric coercion.
- A5 dispatch shim sweep: 38 lists + 16 maps + 7 crypto + 7
  persistent_term + 3 asn1rt_nif + 13 gen_tcp/inet + 14 ssl MFAs
  merged into the static `BifTable`; ETS HO BIFs threaded through
  `ProcessBifCtx`.
- A6 `bif-inet`: 13 BIFs (gen_tcp + inet:*) via `tokio::net`
  directly with `Handle::block_on` v0.4 stance.

**Mid-stack new crates (B chunks)**:
- B1 `dreamvm-types`: `Type` lattice for JIT type-guarded entries.
- B2 `dreamvm-rust-process`: `RustProcess` trait +
  `RustProcessHost<T>`; replaces `NoopResourceDropHook` with
  `ForceCloseResourceDropHook` at `sched::gc_minor` and
  `process::hibernate`.
- B3 `dreamvm-bif-asn1`: BER TLV codec transcribed from OTP 28.3
  `asn1_erl_nif.c`.

**Hard new crates (C chunks)**:
- C1 `dreamvm-jit-cranelift`: Tier 1 non-specialized JIT;
  deopt-to-interpreter for unsupported opcodes;
  `--features unsafe-jit` gate; rust-toolchain 1.85 -> 1.92.
- C2 `dreamvm-bif-ssl`: 14 BIFs via rustls + tokio-rustls; cert/key
  PEM loading fails loud on parse error.
- C3 `dreamvm-bif-pg`: 3 client-side BIFs via `erly-pg-tokio`;
  `join`/`leave`/`monitor_*` deferred to v0.5 host-side.

**OTP behaviour + post-mortem (G chunks)**:
- G1+G1b+G1c+G1d+G1e+G1f: full OTP behaviour end-to-end including
  the gen_server lifecycle (root cause: `monitors_in` re-keyed by
  monitor ref instead of observer PID) and supervisor restart
  (root cause: apply_fun stack barrier + link wakeup wiring +
  `maps:update_with` HO BIF).
- G2-prep + G2-main: `impl Display for Term` matching OTP
  `io_lib:format("~p", _)` semantics, `.provenance.toml` sha256
  source hashes, DAG acyclicity check in
  `cargo xtask check-layers`, real `get_stacktrace/0` via
  `build_stacktrace_term`, ExceptionFlags bit-mask fix
  (`REASON_CODE_MASK` 0xFC00 -> 0x7C00: was incorrectly setting
  reserved bit 15), port owner-EOL scheduler hook, on_load `repr`
  restoration, workspace-wide `pending_signal_wakeups` ->
  `pending_wakeups` rename.
- G3 hot reload polish: async module loading via
  `tokio::fs::read`; `code_change/3` callback chain end-to-end.
  Cluster-wide 2PC deferred to v0.5.

**Cross-cutting (Z chunks)**:
- Z1 differential oracle coverage pass: oracle entries for
  `erlang:raise/3`, `lists:append/2`, `lists:subtract/2`, 21 v0.4
  A1a fixture entries, plus extended crypto/ets coverage.
- Z2 smoke-test discipline: two persona-driven explorations
  (v0.5 implementor + Phoenix boot evaluator); findings routed to
  project memory for the v0.5 bootstrap agent.
- Z3 release-readiness walks per ADR 0005 across 23 crates;
  at-a-glance roadmap table updated.

### Deferred to v0.5 (with engineering reasons)

- `application:start/1` end-to-end (needs `application_controller`
  registered named process; routes to a new `dreamvm-application`
  crate at v0.5).
- Real `logger` backend (v0.4 stubs all `logger:*` BIFs to no-op
  to unblock the supervisor error-reporting path).
- pg host-side (DREAM ships `pg` client-only at v0.4).
- Distribution inbound acceptor + 3-node cluster fixture.
- `gen_tcp:controlling_process/2` and `ssl:controlling_process/2`
  ownership transfer (no-ops at v0.4; Phoenix's per-connection
  worker pattern depends on real wiring).
- A4-fixup ADR 0009 cleanup: `unsafe_code = "allow"` on
  `dreamvm-interp` for the BifCtx handle deref; redesign apply_fun
  to be generic over the ctx type OR land a proper feature-gated
  unsafe path with benchmark evidence per ADR 0009 §5.
- Reduction-counter active decrement in the JIT (`fcalls` is
  threaded but not actually decremented at Tier 1; Tier 2 work).

### Migration notes

None. Pre-1.0 per ADR 0007; no backcompat obligation.

## [0.3.0] - 2026-05-27

The stdlib-core + distribution-begins + first-NIFs + OTP-behaviour-
substrate release. Ships 10 new crates and the substrate for OTP
behaviours (gen_server / supervisor / gen_statem / application) to
run on DREAM at the callback-body level. Full behaviour-loop
end-to-end + cross-node distribution defer to v0.4 with documented
engineering reasons (the ~30 BEAM opcodes the OTP behaviour modules
emit are enumerated for the v0.4 interp-coverage chunk).

### Headline

The v0.1 factorial(20) headline continues to ship correctly, and
ring(3,300) now returns 100. New v0.3 acceptance via the release binary at the
callback-body level:

```
$ dreamvm-cli run g1_counter.beam g1_counter:init/1 '[]'
{ok,0}

$ dreamvm-cli run g1_crasher.beam g1_crasher:init/1 '[]'
{ok,alive}
```

Callback-body verification (gen_server `init/1`, `handle_call/3`,
`handle_cast/2`, `terminate/2`) passes on the v0.3 substrate: the
process-BIF surface, signal queue, ETS, persistent_term, and
code-server two-version model all execute the standard OTP module
bodies correctly. The full gen_server.behaviour boot loop (mailbox
round-trip through `gen:do_call` etc.) lands at v0.4 alongside the
opcode-coverage chunk.

### Crates added (10)

Foundation BIFs (layer 6):
- `dreamvm-bif-lists`: 38 `lists:*` BIFs on `#[bif]` (load-bearing
  subset for OTP behaviours + Phoenix-readiness survey); higher-order
  functions deferred to v0.4 pending `Dispatcher::apply_fun`.
- `dreamvm-bif-maps`: 18 `maps:*` BIFs on `#[bif]`; sorted-Vec map
  repr via `Repr::Map(Vec<(Term, Term)>)`; higher-order deferred.
- `dreamvm-persistent-term`: 7 BIFs (get/0-2, put/2, erase/0-1,
  info/0). Global K-V with `RwLock<HashMap>`; heap-scan-on-write
  coordination deferred to v0.5+ (deep-copy-on-get is correct at v0.3
  scale per `Term::clone()` deep-ownership semantics).
- `dreamvm-bif-crypto`: `crypto:hash/2` (sha/sha1/sha256/sha512/
  md5/sha3_256/sha3_512) + `strong_rand_bytes/1` via `ring`;
  streaming hash + HMAC + bignum deferred to v0.4 with the
  `Repr::Resource` extension.
- `dreamvm-bif-jiffy`: `jiffy:encode/1` + `decode/1` via
  `serde_json`. Full term-JSON mapping including maps; 35 unit tests
  + 22 oracle entries.

Mid-stack subsystems (layer 7):
- `dreamvm-ets`: four logical table types (set / bag /
  duplicate_bag / ordered_set) over Hash + BTreeMap backends with
  table-level rwlock. Match-spec compiler + interpreter (list-body
  shape per OTP); 20 BIFs incl. `select/2`, `match/2`; heir /
  give_away protocol; owner-exit signaling. `update_element` +
  CATree deferred to v0.4.
- `dreamvm-code-server`: two-version module model (curr + old);
  soft / hard purge with module-precise process-stack scanning;
  on_load detection + rollback (Fail restores old -> curr); boot-
  script interpreter (8 instruction types); `erts_code_purger`
  equivalent as sub-module.
- `dreamvm-port`: Erlang Port driver mechanism via
  `tokio::process::Child` + pipe I/O; 5 BIFs (`open_port/2`,
  `port_command/2`, `port_close/1`, `port_info/1-2`). Owner-EOL
  hook API present; scheduler wiring deferred to G1+.

Distribution (layer 8):
- `dreamvm-distribution`: initiator-only client. Consumes erly
  Wave 2 (`erly-erldist-tokio`, `-epmd-tokio`, `-rpc-tokio`).
  Bridges incoming dist control messages to the in-VM process model;
  19 unit tests; visible-node mode deferred to v0.5.
- `dreamvm-node`: per-node coordinator. Wraps `erly-node-tokio`;
  owns per-peer dist connection pool (single-peer at v0.3); routes
  incoming dist signals to `dreamvm-mailbox` via the E2 signal
  queue path; populates `pending_signal_wakeups` so the scheduler
  wakes parked-on-receive processes (closes the C1->C2 contract).

### v0.1/v0.2 crates that grew at v0.3

- `dreamvm-interp`: D1 ring.beam fix (`CallExt` + `Send` IP
  advancement bug); E2 dispatcher signal-drain at `LoopRec`; F1
  process-BIF wakeup drain; G1 `Repr::Map` introduction (sorted by
  `Term::cmp` per the bif-maps invariant).
- `dreamvm-sched`: D2 GC trigger wireup (`gc_minor`/`gc_major`
  between slots with `ResourceDropHook` slot); C2 signal-wakeup
  drain path.
- `dreamvm-gc`: D2 ResourceDropHook contract finalised.
- `dreamvm-process`: E2 signal queue (typed `Signal` enum: Exit /
  Down / Monitor / Link / Unlink) + `pending_signal_wakeups` stash
  + `trap_exit` gating. F1 module-precise purge check.
- `dreamvm-mailbox`: E2 signal queue separation.
- `dreamvm-bif-erlang`: F1 process-BIF expansion onto
  `#[bif(wants_process = true)]`: migrated 3 v0.2 hand-rolls +
  added 13 new BIFs (process_flag, monitor/2-3, demonitor/1-2,
  exit/2, link/1, unlink/1, spawn_link/3, send/3, cancel_timer/2,
  process_info/2, function_exported/3). Closes the v0.2 partial-
  ADR-0003 exception.
- `dreamvm-bif-macro`: E1 `#[bif(wants_process = true)]` macro
  extension.
- `dreamvm-bif-traits`: E1 trait surface adjustments.
- `dreamvm-term`: G1 `Repr::Map` materialised in lowering.
- `dreamvm-ir`: G1 Map literal lowering (sorted-Vec per
  bif-maps invariant).
- `dreamvm-loader`, `dreamvm-test-fixtures`, `dreamvm-test-harness`,
  `dreamvm`, `dreamvm-cli`: G1 grew fixtures + acceptance tests +
  the `otp/` fixture prefix in the harness.

### Discipline

- 9 ADRs (0001-0009, no new ADRs at v0.3). ADR 0003 v0.2 partial-
  compliance exception closes when F1 migrates the 3 hand-rolled
  process BIFs onto `#[bif(wants_process = true)]`.
- Per-crate scope docs (ADR 0005) for all 26 v0.3-shipping +
  v0.3-grown crates, walked through the 7-item Definition of Done
  at Z3.
- Layer rule enforced (`cargo xtask check-layers`). Layer map adds:
  layer 6 (bif-lists, bif-maps, persistent-term, bif-crypto,
  bif-jiffy); layer 7 (ets, code-server, port); layer 8
  (distribution, node alongside cli).
- Differential oracle coverage (ADR 0008): consolidated via Z1's
  new `gen-all-oracles` xtask subcommand. 11 OTP-backed oracles
  pass against OTP 28.3 + 3 hand-curated (jiffy, distribution,
  node) with documented engineering reasons.
- Smoke-test discipline pass (Z2): 2 personas (day-1 v0.4
  implementor + Phoenix-readiness evaluator). Findings routed:
  TCP listener BIFs gap (v0.4 scope clarification); `Repr::Resource`
  extension as v0.4 P1; ETS BIF-shim `#[bif]` wiring as v0.4 sweep.
- Worktree-isolated parallelism pattern validated: 4-5 chunks ran
  concurrently in isolated git worktrees with rebase + ff-only
  merge back, preserving linear history.

### Known issues deferred to v0.4

- **Full OTP behaviour-loop end-to-end**: ~30 BEAM opcodes that
  `gen_server.beam` / `proc_lib.beam` / `supervisor.beam` emit are
  not yet in `dreamvm-interp`'s dispatch table. Enumerated in
  `docs/crates/dreamvm-interp.md`'s v0.4 opcode-coverage section.
- **Cross-node dist round-trip integration test**: a sibling-`erl`-
  spawn acceptance test is needed; deferred to a v0.4 G1-style
  chunk.
- **`Repr::Resource(ResourceRef)` variant**: blocks streaming hash,
  `bif-ssl`, `bif-public-key`, `bif-asn1`, stateful NIFs.
- **TCP listener BIFs** (`inet:*`, `gen_tcp:*`, `socket:*`): not
  owned by any v0.3 chunk. Needed for any Phoenix HTTP serving.
- **HMAC** (`crypto:mac/4`): blocks Plug.Crypto, Phoenix.Token,
  signed cookies.
- **Fun-invocation surface** (`Dispatcher::apply_fun` at layer 7
  callable from layer-6 BIFs): blocks higher-order lists/maps BIFs.
- **ETS `update_element/3`, `update_counter/3-4`, CATree**: blocked
  on per-shard locking design.
- **JIT-amenable Term representation + GC<->JIT contract**: v0.4 JIT
  pre-foundation work.

### Toolchain

- Rust 1.85+ (edition 2024).
- OTP 28.3 (pinned via `mise.toml`).
- Elixir 1.19.4-otp-28 (pinned via `mise.toml`).
- Gleam 1.15.0 (pinned via `mise.toml`).

## [0.2.0] - 2026-05-26

The process-model release. Ships the BEAM-faithful process lifecycle
(spawn / send / receive / link / monitor / hibernate), the per-process
generational copying GC, the `#[bif]` proc-macro, and the
`SchedulingPolicy` substrate for the v0.5 multi-pool roadmap. v0.1's
factorial headline continues to ship correctly through the new
scheduled execution path.

### Headline

`dreamvm-cli run factorial.beam factorial:fact/1 20` prints
`2432902008176640000` via the new scheduled execution path
(Vm::run_scheduled -> Scheduler -> Pool<LatencyPolicy> -> Dispatcher).
Demonstrates that the v0.2 substrate runs v0.1's headline workload
end-to-end.

### Crates added (7)

Foundation / traits (layer 5):
- `dreamvm-bif-traits`: two traits (`BifProcess` + `SchedulingPolicy`)
  the `#[bif]` macro emits against. Decouples macro-generated wrapper
  code from any specific runtime crate; lets `dreamvm-bif-erlang`
  (layer 6) host `#[bif]`-decorated BIFs without depending on
  `dreamvm-interp` (layer 7).
- `dreamvm-mailbox`: untyped FIFO process mailbox with BEAM-
  equivalent selective-receive (save-pointer optimisation; OTP
  semantics cited from `erl_proc_sig_queue.c`).
- `dreamvm-resources`: `Arc<T>` wrappers with explicit-close +
  tombstone Drop coordination. `Resource<T>` (typed) + `ResourceRef`
  (type-erased) for the BIF surface to hold scarce Rust state.

Subsystems (layer 6):
- `dreamvm-gc`: per-process generational copying GC, stop-the-world,
  matching BEAM defaults (233-slot initial heap, u16::MAX
  max_minor_gcs, escalation on counter saturation or old-gen full).
  Hibernate routes through the major-GC pipeline so ResourceDropHook
  fires consistently.
- `dreamvm-process`: BEAM process lifecycle (spawn / link / monitor
  / exit / hibernate). PID identity wraps `erly_symbols::Pid` per
  ADR 0004. Signal dispatch is synchronous at v0.2; per-process
  signal queue with `handle_exit_signal` preemption is v0.3+.

Runtime (layer 7):
- `dreamvm-sched`: single `Pool<LatencyPolicy>` + `Scheduler`
  coordinator. Composes `dreamvm-process::Process` (lifecycle) with
  `dreamvm-interp::ProcessImpl<P>` (execution) via `Task<P>` (lifecycle
  is canonical in ProcessTable; Task holds the execution slot).
  Spawn-intent handoff between `bif_spawn_3` and the pool via
  `drain_spawn_intents` after each slot.

Build-time (proc-macro):
- `dreamvm-bif-macro`: the `#[bif]` proc-macro. Generates per-pool
  monomorphized wrappers with reduction accounting, panic isolation
  (catch_unwind + OnceLock-cached `rust_panic` atom), exception
  conversion, and metadata constants. Cost DSL accepts integer
  literals, `len(argN)`, and binary arithmetic with parens.

### v0.1 crates that grew at v0.2

- `dreamvm-term`: `Repr::NonValue` variant + `Term::NON_VALUE` const
  + `Term::is_non_value()` + `Term::atom(Atom)` constructor (for
  the macro's panic-recovery branch).
- `dreamvm-error`: `Exception::badarg_no_interner()` and
  `Exception::badarith_no_interner()` constructors that produce
  Exceptions with the correct `reason_code_index` using OnceLock-
  cached atoms.
- `dreamvm-ir`: new opcodes for v0.2 process model (PutList, PutTuple,
  GetTupleElement, IsTaggedTuple, IsPid).
- `dreamvm-bif-erlang`: 18 v0.1 BIFs rewritten on `#[bif]` (oracle
  unchanged, byte-identical against OTP 28.3); 3 new v0.2 process
  BIFs (`spawn/3`, `send/2`, `self/0`) via a parallel
  `ProcessBifTable` (hand-written; the `#[bif(wants_process = true)]`
  macro extension is v0.3 work).
- `dreamvm-interp`: `SchedulingPolicy` generic + `Dispatcher<P>` +
  `LatencyPolicy` (A1 reshape); `ProcessImpl<P>::set_exception` +
  `charge_reductions`; `Repr::NonValue`-aware dispatch loop;
  `WaitingForMessage` error + `ProcessBifCtx` for v0.2 process BIFs.
- `dreamvm`: `Vm::run_scheduled(module, function, args)` builds a
  Scheduler, spawns the entry process, drains the pool, returns the
  entry's value. The CLI's `run` subcommand routes through this for
  both single-process (factorial) and multi-process (ring) modules.
- `dreamvm-cli`: `run` subcommand wired through `Vm::run_scheduled`;
  handles the v0.2 `Repr::NonValue` sentinel in `format_term`.
- `dreamvm-test-harness`: term-notation parser extension (atoms,
  lists, tuples, Pid/Ref placeholders) for C3 oracles.
- `dreamvm-test-fixtures`: ring.erl source + ring.beam fixture
  committed for the v0.2 process-model demonstration.

### Discipline

- 9 ADRs (0001-0009). ADR 0009 (feature-gated unsafe performance
  paths) codifies the safe-by-default + per-crate opt-in pattern
  for hot paths that have a real safety/performance trade-off the
  type system can't span. ADR 0001 amended with the dev-dep /
  build-dep exemption for layer enforcement. ADR 0003 amended with
  the v0.2 partial-compliance exception (3 process BIFs hand-
  written pending the v0.3 `#[bif(wants_process = true)]` macro
  extension).
- Per-crate scope docs (ADR 0005) for all 18 v0.2-shipping crates,
  walked through the 7-item Definition of Done at C6.
- Layer rule enforced by `cargo xtask check-layers`. Layer map
  updated: layer 5 adds dreamvm-mailbox / dreamvm-resources /
  dreamvm-bif-traits; layer 6 adds dreamvm-gc / dreamvm-process;
  layer 7 adds dreamvm-sched. dreamvm-bif-macro joins the excluded
  set (proc-macro crate sits outside the runtime layer graph).
- Differential oracle coverage (ADR 0008):
  - `dreamvm-bif-erlang`: 37 cases, including three exercised through
    separate process BIF dispatch. The spot-check passes against OTP 28.3
    with no value drift after the `#[bif]` rewrite.
  - `dreamvm-interp`: 10 entries (unchanged from v0.1).
  - `dreamvm-process`: 6 entries (spawn / linked-exit / DOWN /
    demonitor-flush / trap_exit-to-message / normal-exit).
  - `dreamvm-mailbox`: 8 entries (FIFO + selective-skip + save-
    pointer mechanics).
- Smoke-test discipline pass (per
  `docs/process/smoke-test-discipline.md`): 2 personas (day-1 v0.3
  OTP-behaviour implementor + GC-stress evaluator) read the
  substrate; verdicts BLOCKED + AMBIGUOUS with all findings routed
  to v0.3 chunks with concrete engineering reasons.
- Criterion benchmark harness (C4) with per-crate benches under
  `crates/dreamvm-{interp,bif-erlang,mailbox,gc}/benches/`. Uses
  `iter_batched` to keep input construction outside the timed
  region; baseline numbers feed ADR 0009's measurement gate.

### Known issues deferred to v0.3

- **v0.3 D1 (ring.beam end-to-end)**: the C1 `ring.beam` fixture
  runs the full v0.2 substrate (spawn-intent handoff, scheduler,
  dispatch_loop receive-handling, wakeup on message arrival) but
  returns a Pid where it should return the hop count. Suspected:
  function-exit register convention with case + receive + spawn
  sequence in `dreamvm-interp` / `dreamvm-ir` lowering. Needs a
  focused debug pass with a smaller reproduction case.
- **v0.3 D2 (GC trigger wire-up)**: `dreamvm-gc` ships correct
  collection semantics but the scheduler does not yet call
  `gc_minor`/`gc_major` between slots, and the `ResourceDropHook`
  from `dreamvm-resources` is not installed into `ProcessHeap` by
  the scheduler. The 17 unit tests are the only exercise; no real
  `.beam` workload exercises the trigger. Wire-up + ResourceDropHook
  installation + GC-stress differential oracle land together at D2.
- Process BIF surface expansion (process_flag, monitor/2,
  demonitor/1, exit/2, link/1, unlink/1, spawn_link/3): bundled
  with the `#[bif(wants_process = true)]` macro extension and the
  v0.3 signal queue.

### Toolchain

- Rust 1.85+ (edition 2024).
- OTP 28.3 (pinned via `mise.toml`).
- Elixir 1.19.4-otp-28 (pinned via `mise.toml`).
- Gleam 1.15.0 (pinned via `mise.toml`).

## [0.1.0] - 2026-05-26

The bootstrap release. Proves the end-to-end loader → IR →
interpreter → BIF path with a Rust BEAM-compatible VM that loads
`.beam` files compiled by the canonical Erlang toolchain and runs
them.

### Headline

`dreamvm-cli run factorial.beam factorial:fact/1 20` prints
`2432902008176640000`, matching C BEAM exactly.

### Crates shipped (11)

Foundation (layer 4-5):
- `dreamvm-term`: `Term(Repr)` + in-VM identity wrappers
  (`AtomIndex`, `Pid`, `Ref`, `Port`, `BifRef`). BEAM term ordering
  with deterministic Rust-Ord tie-breaks.
- `dreamvm-loader`: `.beam` file loader producing `ModuleRepr` +
  `ModuleRegistry`.
- `dreamvm-atom-table`: sharded in-VM atom table with index-
  recycling GC and ABA-safe generation counter.
- `dreamvm-error`: three-class exception machinery (error / exit /
  throw) with OTP-faithful `freason` bit layout and pre-built
  exception constructors.

IR + BIFs (layer 6):
- `dreamvm-ir`: fixed-size IR `Instruction` enum + lowering from
  `erly_beam_disasm::Instruction`; `BifResolver` trait for BIF
  resolution at lowering time.
- `dreamvm-bif-erlang`: 18 hand-written BIFs from `erlang:`
  (arithmetic, comparison, type tests, exception-raising).

Runtime (layer 7):
- `dreamvm-interp`: synchronous bytecode interpreter; handles
  Move / Allocate / Deallocate / Call / CallOnly / CallExt /
  CallExtOnly / Return / IsEqExact / IsInteger / IsAtom / SelectVal /
  GcBif1 / GcBif2 / Bif1 / Bif2.
- `dreamvm`: top-level `Vm` facade. Non-generic public surface;
  per-pool machinery encapsulated behind the Vm handle.

Application (layer 8):
- `dreamvm-cli`: the `dreamvm-cli` binary. `run` and `inspect
  chunks / atoms / ir` subcommands.

Test infrastructure (exempt from layer rule):
- `dreamvm-test-fixtures`: committed `.beam` fixtures + `.erl`
  sources (factorial, arith, compare, guards, exceptions); xtask
  `gen-fixtures` regenerates against pinned OTP.
- `dreamvm-test-harness`: BDD-shaped fluent helpers
  (`given_module`.`when_called`.`then_returns`/`then_exception`),
  oracle TOML deserialization, `assert_matches_oracle`.

### Discipline

- Eight ADRs (0001 through 0008).
- Stewardship docs (posture, goals, scope-and-completeness, BEAM
  compatibility, trust, resilience, performance, simplicity, test,
  ecosystem citizenship).
- Process docs (bootstrap, loop, plan, smoke-test-discipline).
- Layer rule enforced by `cargo xtask check-layers`.
- Differential oracle coverage:
  - `dreamvm-bif-erlang`: 34 entries against OTP 28.3.
  - `dreamvm-interp`: 10 entries against OTP 28.3.
- GitHub Actions CI workflow runs `just preflight` (fmt + build +
  clippy `-D warnings` + test + check-layers).
- All 11 v0.1 scope docs at `Status: ready` per ADR 0005's release-
  readiness checklist.

### What v0.1 does NOT include

Per the milestone roadmap, the following land in subsequent
milestones:

- Process spawning, mailboxes, message passing (v0.2:
  `dreamvm-process`, `dreamvm-mailbox`, `dreamvm-sched`).
- Generational garbage collection (v0.2: `dreamvm-gc`).
- The `#[bif]` proc-macro (v0.2: `dreamvm-bif-macro`).
- Distribution + OTP behaviours (v0.3: `dreamvm-distribution`,
  `dreamvm-node`, gen_server / supervisor / etc.).
- ETS (v0.3: `dreamvm-ets`).
- Hot code reload (v0.3: `dreamvm-code-server`).
- Cranelift JIT (v0.4: `dreamvm-jit-cranelift`).
- TLS distribution + pg + Phoenix LiveView clustered (v0.5:
  the headline acceptance test).

### Toolchain

- Rust 1.85+ (edition 2024).
- OTP 28.3 (pinned via `mise.toml`).
- Elixir 1.19.4-otp-28 (pinned via `mise.toml`).
- Gleam 1.15.0 (pinned via `mise.toml`).

### Acknowledgements

DREAM consumes erly foundation crates via path dependency:
`erly-symbols`, `erly-etf`, `erly-beam-format`, `erly-beam-disasm`.
The two-workspace shape (DREAM standalone, erly standalone) is
documented in ADR 0006 and the erly-consumption design notes.
