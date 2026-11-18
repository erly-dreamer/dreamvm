# `dreamvm-bif-inet`

## Responsibilities

- Create, bind, connect, listen, accept, read, write, configure, and close TCP
  and UDP sockets.
- Implement classic active and passive socket modes, packet framing, ownership
  transfer, and owner-exit cleanup.
- Implement the supported `prim_socket` reference-handle and select-message
  protocol used by `socket.erl`.
- Resolve host and service names, parse and format IP addresses, and enumerate
  host interfaces for `inet` and `net`.
- Keep wait-bearing work off scheduler threads by trapping the caller or using
  the `prim_socket` select protocol.
- Isolate the small POSIX FFI surface used for raw socket options, interface
  enumeration, and the `prim_net` host.

TLS runs as OTP's `ssl` bytecode over this crate's sockets and the crypto provider. Erlang distribution belongs to the
distribution crates. This crate does not implement the C NIF ABI. The selected
runtime also owns a typed descriptor for OTP's linked `tcp_inet` and `udp_inet`
drivers: pure BEAM `prim_inet` calls `open_port({spawn_driver, Drv}, [binary])`
before sending its byte control protocol. The descriptor starts without a host
socket, following pinned `inet_drv.c::tcp_inet_start` and `udp_inet_start`;
`INET_REQ_OPEN` opens the socket later. `dreamvm-port` retains it under the
BEAM Port identity. The selected open control prepares a socket without
publishing it, so a refused caller result drops only the candidate socket.
Linked TCP CONNECT and LISTEN, UDP BIND and CONNECT, and passive receive
use that same descriptor and Port. Successful setup promotes only its backing
into the existing canonical socket owner. Host success remains behind the
original Home reply barrier until backing admission succeeds; destination
refusal never repeats the syscall. TCP CONNECT preserves its opened socket on
host error and closes it on timeout. Accepted receives retain the original
passive slot through caller death, discarding only the dead caller's reply.
Listener accepts retain their distinct multiaccept queue.

Raw SETOPTS applies the admitted prefix in its original order. Kernel options
before OPEN are accepted but ignored, as in the OTP driver; after OPEN they
operate on the same socket. A later malformed or rejected option preserves
earlier effects. GETOPTS reads the original local fields and actual kernel
options. NAME, PEER, GETFD, GETTYPE, GETSTATUS, GETSTAT and output subscriptions use
the original descriptor or promoted backing. TCP and UDP commands reuse the
existing framing and datagram delivery owners.

Original activity admission precedes host effects. Observer activation runs
outside the table loan, then the consumed callback requalifies its exact Port,
descriptor generation and state. SETOPTS reads current local fields and binds
passive notices to the current same-Port owner under the original VM notice
credit. Captured-caller async replies keep their original recipient. Independent
sources retire outside loans even after callback or destructor panic.

The direct protocol remains partial. FD adoption and readiness withdrawal,
TCP UNRECV, fake address aliases, legacy interface and service queries,
UDP disconnect, and remaining variable option records still need their original
protocol consumers. These are not completed by canonical high-level birth.

## Descriptor consumer contracts

The canonical classic ACCEPT request retains the same SocketState Resource,
TCP route and original caller/VM context until the Port bank selects its
current-role input. It contains no independent accept future or timer.
Successful child construction reads current parent soft options at that input
boundary, as `tcp_inet_copy` does, and starts raw-passive; loaded `prim_inet`
accept options own later active inheritance. Canonical listen and linked
LISTEN publish this same SocketState with Listening role. Native Resource
listen and accept providers retain their existing separate ListenerState.

Setup FDOPEN can replace the original plain socket created by raw OPEN.
The same accepted callback prepares the borrowed source and readiness before
surrendering the overwritten socket through its safe consuming ownership API;
refusal retains the original socket and generation. Repeated borrowed setup
replacement uses the same ClassicSocket instead of constructing another
selection authority. Registered backing remains fenced by its original
CONNECT or datagram handoff, including retained failed/finished setup. The original Port roundtrip differential now
qualifies both Open and listener attachment, restoration, and reuse without
changing its transcript or limits. This does not qualify datagram replacement
or the remaining pending-operation and timeout state combinations.

The input lender retains the actual read half and selected event through a
role change. Actual selected read events remain with that original descriptor
selection. A current-data wake after EAGAIN can nominate work but cannot replace
an old event's actual readiness. Repeated FDOPEN moves only this disposable
current-data wake to the newly current queue. Before an owned descriptor becomes
prebound, retained read and write registrations receive independently owned
observers; all fallible preparation precedes releasing the old socket owner.
Connected restoration nominates the original read and write wakers only after
the role and selection guards end. A changed active kind selects or withdraws
only the current event. Changing a Multi packet count does not select a new
fd. Physical registration is prepared before mode publication, and a new
reader starts only after selection commits. The original bank lender retains
this admitted phase instead of restarting it. Raw option entries update the
original mode and numeric passive notices in wire order. Only a successful
complete callback selects input from its entry mode and packet type; a rejected
suffix retains field effects without applying a fresh selection. Intermediate
active changes cannot manufacture an event when the final mode is unchanged.
The packet-only buffered trigger, physical first attempt and reply frontier
remain unfinished with the canonical active delivery and byte consumer.
The input lender retains its same strong SocketState Resource, whose inner
state has no bank or lender back-edge. Short resource loans lend the original
active channel capability before framing awaits; no resource mutex crosses
suspension. Native and bank publication share the original read-result,
framing and terminal consumer. The same pending publication owns the lender's
existing buffer until completion. A retained physical read is buffered without
consuming its passive token unless the current role is Connected and its
current mode is passive. Mode changes while waiting for that buffer loan use
the same lender and active publication path, without another descriptor read.
Canonical channel installation and bank
eligibility still need the complete producer/consumer join; this preparation
does not qualify active token delivery or closure.
The lender's existing Vec length captures the first physical input extent.
Positive RECV length takes precedence over the current buffer option and
limits read-ahead; otherwise a new allocation uses current SoftOpts.buffer.
EAGAIN and incomplete framing retain the original extent. Only actual logical
buffer retirement clears it, including settlement of a retained active
publication. A later allocation then observes the updated option. The original
half loan precedes the receive-buffer loan, and a mode change retires only the
unconsumed framing waiter before active publication takes that same buffer.

Input preparation preserves the original closed-versus-capacity distinction:
an inaccessible Resource returns closed, while only buffer reservation raises
SystemLimit. Scalar mode queries do not clone channel capabilities. The lender
also retains the original request or birth runtime for later bank polling.
Unchanged exclusive owned sockets retain
their direct registration. Its role transitions use the same role mutex, with
role before selection and no guard across suspension. A new Listening ACCEPT resets a
retired selection for its own first attempt. Full current-role byte, token,
timer and active-admission consumers remain unfinished in the original Port
bank; this source checkpoint does not qualify those runtime behaviors.
The original write half shares that same role. A fresh non-Connected send
returns enotconn before stream output accounting, while an admitted blocked
writer keeps its selected wait parked in other roles. An initial partial
write, EAGAIN or EINTR captures the original descriptor queue before
acknowledging the queued tail, detached polling or FDOPEN. Successful queued progress retains that same event while the original
accepted backlog remains. The existing send history lock serializes its zero
frontier with new admission and withdraws only a Queued-purpose write wait.
Native sendfile keeps a scoped Native-purpose receipt after acquiring the same
writer mutex; ordinary cancellation cannot withdraw that event. Successful
native partial progress retains the same event until that scoped retirement.
Native retirement either releases it or transfers it to the existing queued
backlog before writer serialization ends. No second output queue or byte count is
introduced. Complete control and cross-role runtime qualification remain open.

Write selections now retain actual admitted descriptor events independently
of the current-data wake, under that same SocketSelection. An initial output
EAGAIN selects its original descriptor; an old-event callback which gets
EAGAIN on the replacement does not select another descriptor. A second FDOPEN
retargets only the disposable wake. Current queued-zero or native retirement
withdraws only the current event. Both event-vector capacity and any old owned
observer are prepared before accepted replacement releases ownership. The
real Unix-socket law drains and refills the old donor to distinguish actual
selection from a writable proxy. CONNECT admission and its current-event
withdrawal still require the original bank consumer cut.

The CONNECT lender now borrows that same output wait without taking the
writer half. Its Connecting purpose retains the parked writer's original
purpose and waker; queued-zero and native retirement update only that return
capability. Output readiness reads current SO_ERROR without peername, then
releases the borrowed purpose after the current-role guard ends. Successful
current Connecting callbacks select current input; other current roles return
to their existing writer without inventing a CONNECT result. A writer which
has not attempted I/O retains no descriptor snapshot merely because its role
parked it. Real socket laws keep the writer half borrowed through CONNECT and
replace an unattempted writer's donor before resuming it. These primitives
serve raw CONNECT on an installed canonical TCP backing. Canonical OPEN
still uses its original setup owner; there is no inactive alternative OPEN
promotion recipe. Shared driver-alarm set/cancel and owned versus prebound
timeout cleanup remain incomplete in the same bank. The original causal
old-output-ready CONNECT differential now matches both timeout and logical-ok
arms, including its complete original donor cleanup.

SocketSelection retains the logical FD_WRITE interest independently of old
physical event registrations. Explicit selection sets it even when the current
fd is already registered; current withdrawal and accepted IGNOREFD clear it.
Unignore does not manufacture old interest, but can expose new output intent
authored while ignored. FDOPEN preserves the original logical fact. Canonical
Port close uses that fact under the same output history loan as ordinary
syscalls, then revokes the original cohort when output is no longer selected.
The old worker cannot write after that revocation or debit a replacement.
Prepared drain retirement and notices use their original independent incident
containment after guards end. Borrowed linger-zero queue discard does not
imply donor shutdown; native Resource close retains its physical-completion
contract. LINGER_ZERO now lives in the original callback lifetime alongside
its alarm and Closed claim. Raw setup and backed SETOPTS author it before the
kernel call, including an accepted prefix before a rejected suffix. Direct
birth derives it from the authored option recipe; accepted children copy the
parent's flag. FDOPEN does not reconstruct it from current SO_LINGER. The
original physical control qualifies normal flushing across a replacement whose
kernel option requests zero linger, followed by both donors' survival. Native
Resource close retains its kernel policy and common durable close signal;
canonical queue retirement uses only the original driver flag and logical
write interest. Other linger/state combinations, sendfile and kill flush
dispositions remain unfinished alongside the full role and alarm gaps.


Canonical classic weak publication borrows the already reserved empty slot.
Its original registry lock and VM qualification precede the lifecycle loan;
commit only moves the staged weak locator into that slot. Cancellation uses
the original captured domain for exact row removal after sealing, while live
lookup and publication still require current local identity admission.

Canonical classic GETOPTS at Port Home borrows the same installed typed
listener, connected socket or datagram allocation. Named, raw and packet-info
options read that owner directly; they do not depend on executing-provider TLS
or a derived ResourceRef registry lookup. Resource-facing selected calls retain
their original current-route and VM qualification. The pinned inet_fill_opts
option encoding, omissions and error precedence remain unchanged.

Layer: 6 (see `crates/xtask/src/main.rs::layer_map`)

`dreamvm-bif-inet` is DREAM's native host for Erlang's socket APIs. It backs
the classic `gen_tcp`, `gen_udp`, and `inet` modules, the modern `socket` API
through `prim_socket`, and the modern `net` API through `prim_net`.

The crate sits at layer 6. It translates BEAM terms into host networking
operations and translates results, readiness notifications, and active-mode
messages back into BEAM terms. The ordinary composition publishes canonical lexical `BifRegistration`
inventory rows. Owning-term provider callbacks, the private owning registry,
and the runtime selector are absent. Host operations retain typed resources
and host data; the destination process owns every constructed result.
The same-layer dependency on `dreamvm-process` supplies the selected sendfile
effect declaration and current caller identity. The process crate does not
depend on this provider; the scheduler joins its admitted request to the file
provider and existing blocking workers.

Linked inet GETOPTS reports the initial passive receive mode of its original
linked descriptor, which has no admitted active-mode setter. OTP
`inet_drv.c::inet_start` initializes this mode to `INET_PASSIVE`, and
`inet_fill_opts` encodes it for option 22.
Active receive setters remain unsupported at their existing admission
boundary.

Selected classic `inet:getstat/1,2` validates the complete requested name list
before observing current TCP, listener or UDP resource state. It preserves
request order and duplicates, then builds the result in bounded destination
steps. Octet counters use the driver 64-bit representation; other replies use
the driver 32-bit width. The existing receive producers and output admission
retain OTP's floating average and receive-deviation recurrences. Ordinary TCP send admission
tracks the exact buffer remainder through FIFO writes and cancellation; native
sendfile does not enter that ordinary output backlog or packet accounting.

TCP receive accounting follows `inet_drv.c::tcp_deliver`: only complete
packets call the existing Stats recurrence. The shared framing consumer records
the actual buffer length consumed, including stripped transport headers;
physical reads merely append input. Canonical passive input, shared active
publication, and native framed/HTTP receives use that consumer. Raw receives
count their completed result. Timeout, FDOPEN and active/passive transitions
retain uncounted partial input in the original buffer, without a separate
accounting ledger. Canonical framing releases its role guard before the
Stats history update, preserving output admission lock order. The real controls cover the retained line across FDOPEN,
length headers across Once/passive delivery, buffered raw SETOPTS and HTTP
lines; other post-timeout selected-event combinations remain unqualified.

An invalid classic socket or non-list Stats argument raises `function_clause`
at the real `prim_inet:getstat/2` guard boundary. A closed canonical Port still
satisfies that term guard; its validated request returns driver `einval`.
The frame retains the original socket and Stats graph; `getstat/1` uses its default names from the same provider
list in an existing inventoried root. No resource argument passes through ETF.
Real port and module-backend socket forms keep their own dispatch boundary.
An improper statistics-list tail raises the genuine `function_clause`
parser error. Its retained tail is the failing `prim_inet:enc_stats/1`
argument; validated names contribute recursive parser frames before the
ordinary bounded caller stack. Allocation refusal retains the same parser
progress and never takes a second statistics snapshot.

Classic TCP birth parsing retains `recbuf` and `sndbuf` in the existing
ordered kernel-option recipe as well as the listener construction inputs.
Connect applies that recipe to the original socket before connecting, including
DNS retries and local sockets. Repeated options retain their original order.
The public option contract is unchanged. Existing classic sendfile close and
inet option differentials exercise the resulting kernel buffer behavior.

The classic birth API parses listen, connect, accept and UDP-open
arguments before host effects. Its owned future retains the original caller,
accounting and delivery routes, and returns the same unpublished resource
allocation without inserting a provider registry row. The upper selected port
consumer admits its canonical pending seat before polling that future,
retains the candidate through destination refusal, and withdraws cancellation
sources through its existing postlease retirement receipt. Reader activation
and passive notification are separate from resource construction and run after
canonical seat and caller-result publication, outside heap, table and lifecycle
loans. The admitted canonical Port identity enters the same delivery custody
before the host effect and remains the active-message and passive-notice
identity; the original resource handle remains the exact backing for table
publication. Ordinary BEAM TCP and UDP births use this canonical Port boundary;
Rust-native Resource providers keep their explicit typed-handle operations.
The classic TCP plan carries the OTP-selected `inet_tcp`, `inet6_tcp`, or
`local_tcp` family rather than treating local sockets as IPv4. For the local
family, `any` and `undefined` leave the Unix socket unbound, while `loopback`
and an explicit empty local address request the kernel's abstract autobind.
An explicit path or abstract name uses the existing Unix address decoder.
The actual bound Unix address is retained as the canonical endpoint. A direct
backend `accept` carries only its original module name until Port publication;
the Port datum then owns that `inet_db` backend identity, including direct
cross-family accepts. No parallel resource backend flag is retained.

Canonical classic backing construction also retains the original table activity
source. Reader work reserves its original profile edges only after retaining
actual bytes, before publication. Capacity waits observe canonical socket
shutdown. UDP keeps the original datagram in its existing parked FIFO during
that wait, so passive receive can observe the oldest source. Active delivery
rechecks current credit before taking that front. Reader
lifetimes and idle I/O waits do not count as runnable port work. The existing
provider registries reserve derived weak lookup rows before host effects; the
original canonical seat owns rollback and removal. Those rows neither retain
socket lifetime nor authorize membership, ownership or close.

An active UDP reader retains the socket admission's original VM System
account through task spawn, every poll, and cancellation drop. Its receive
scratch and copied datagram bytes enter that VM's Binary category; reader
queues, control metadata, and delivery receipts remain System work. Rearming
the same socket reuses its captured account, including when a later call runs
under another ambient VM. This attribution does not certify complete memory
coverage or change datagram custody and credit order.

## Runtime model

Each `Vm` installs its own `TcpRegistry`, `UdpRegistry`, and
`PrimSocketRegistry`. `PrimSocketRegistry::new` requires the same
`VmIdentityDomain` as the VM's ProcessState and resident Store, so a socket created in one VM is
never found through another VM's registry. Production socket creation captures
the calling process as the initial owner. The Resource monitor registry also
requires this explicit identity domain. Selected monitor, cancel and close
providers borrow the scheduler-installed registry before publishing a terminal
or closing a descriptor; a missing installation returns the existing internal
error terminal instead of creating a standalone identity domain. Direct resource
fixtures install or pass their own same-domain registry. There is no monitor
fallback registry.

Ordinary classic inet sockets are canonical Ports with table-owned typed
backing. Rust-native callers use explicit Resource handles. Connected TCP streams are split into
independent owned read and write halves so a pending receive cannot prevent a
concurrent send. Active-mode reader tasks send typed deliveries through
`dreamvm-resources`; the scheduler builds the final BEAM message in the owning
process's region. Ordinary deliveries retain the canonical Port identity;
native Resource deliveries retain their explicit typed handle across reader
and scheduler turns. Neither path creates a second owning socket term.
Active `{packet, http}` charlist fields retain parsed bytes
behind an arrival-positioned inbox placeholder and build at most 256 cons cells
per owner turn. The placeholder also owns the immediately-following passive
notification when an active-N budget reaches zero. Binary and `http_bin`
deliveries have no unbounded cons spine and keep the direct delivery path.

Modern `socket` handles use the shape expected by `socket.erl`:
`{'$socket', Reference}`. The reference identifies an entry in the current
VM's `PrimSocketRegistry`. The registry key retains all three OTP reference
words; word two contains the shared counter's high 32 bits and cannot be
discarded without permitting handle-key reuse after `2^32` allocations.

## Invariants

- A wait-bearing operation must never call `block_on` from a scheduler slot.
  Classic operations trap and park the calling process. `prim_socket`
  `accept`, `connect`, `send`, `sendto`, `recv`, and `recvfrom` use nonblocking
  attempts plus OTP-compatible select notifications. Classic reverse lookup
  runs through the bounded blocking-trap pool.
- Trap producers store their host result before waking the scheduler. Term
  construction happens after resume in the destination process through a
  selected resume recipe. Off-slot completion returns host data directly. The
  shared blocking producer uses the VM's bounded worker pool; admission
  saturation raises `error:system_limit`. I/O and non-I/O callers supply their
  own dead-producer result through the same completion contract.
- Selected close terminals retain the exact socket resource allocation until
  the descriptor, delivery registration, and monitor record are retired.
- Selected UDP open prepares a descriptor and private passive delivery before
  building `{ok, Socket}` in the caller. A rejected build drops the descriptor
  and retracts the delivery. Successful publication inserts the resource in
  the VM registry and only then arms the requested active reader. The open
  option fold borrows the resident list and retains only host values before
  binding; the `inet_udp` boot probe maps its no-runtime failure to the OTP
  fallback value.
Canonical UDP Port births retain one owned `ClassicSocket` before publishing
the original shared datagram allocation. Raw bound setup moves that same
socket into the shared owner and restores it on registration refusal. Native
Resource births retain their Inet or Unix provider. The former Registered
datagram variant has no remaining constructor or consumer. UDP FDOPEN mutates
that same descriptor and original reconnect publication, leaving the driver
logically open. Active input selects the current source; passive input keeps
its accepted event and reselects current only on EAGAIN, as packet_inet_input
does. The original passive slot distinguishes admitted from physically
attempted input. Its same host future starts the deadline after that attempt,
and the exact Port/reference holds the Home reply through the existing
cutoff. Active-reader quiescence precedes passive selection; retiring a passive
guard preserves current active selection after a mode handoff. Native Resource
receivers keep their original provider. These controls do not establish every
pending-state, reconnect and option combination.

- Selected connected UDP send flattens full iodata under the caller's lexical
  root with an iterative owner walk. The host future retains only bytes and a
  socket handle; its `ok` or `{error, Reason}` terminal is built after the
  caller resumes. A closed handle is classified before trapping. Selected UDP
  connect parses the address and service port while rooted, then reuses the
  serialized descriptor reconnect transaction to publish the new peer.
  Destination sends use the same host result path for `{Host, Port}` and
  separate Host/Port forms, including local paths and service names.
- Selected passive UDP receive carries an owned datagram or host error through
  the trap. The caller builds IP, port, ancillary values, and list or binary
  payload after resume. `recv/3` adds the driver's finite timeout validation
  and bounds only the host receive, leaving destination construction outside
  the deadline. The original descriptor admits one passive operation shared
  across its cloned handles. A second receive returns `ealready`. Caller death
  drops only its result waiter; the accepted operation still consumes its
  result, discards an unclaimed reply and releases its slot. Timeout or explicit
  descriptor close ends the operation; controlling-owner and VM teardown use
  the existing canonical close authority. The same slot lives on TCP backing
  and shared UDP/SCTP backing, while the listener's multiaccept queue is separate.
  The producer owns only host data, the original allocation account and existing
  scheduler wake. The slot retains no descriptor or task. Normal completion and
  unwind release the original operation before publishing or closing its result
  channel and waking the scheduler. Generic native traps retain their existing
  abort-on-caller-drop behavior.
  The paired close and receive-slot controls cover TCP and UDP. SCTP uses the
  same backing slot and close signal; its paired control runs only when the
  pinned OTP build includes the classic SCTP driver.
- Active-mode TCP and UDP messages go only to the current controlling process.
  In the default composition, one scheduler transaction quiesces the reader,
  stages its completion, drains any retained suffix, performs a fresh registry drain,
  pauses delivery, forwards the matching mailbox prefix, and grants ownership
  to the live target. No delivery admitted before the cutoff can appear under
  the new owner, and no delivery admitted after it can return to the old owner.
- Deferred active-HTTP charlists are process-lifecycle state: on-heap partial
  terms are GC roots, while `message_queue_data = off_heap` builds directly in
  independent fragments and stays outside heap/root accounting. The non-`Send`
  owner remains on its fixed admission scheduler, and both forms are dropped on
  owner exit.
  Interpreter, native-host, taskless, and fiber owners all advance one bounded
  slice before they may observe messages behind the placeholder.
- Closing a socket stops its reader task, removes the registry entry, and
  releases the host descriptor. Process exit closes sockets owned by that
  process.
- `TcpRegistry::has_resources_owned_by` and
  `UdpRegistry::has_resources_owned_by` are narrow, value-only scheduler
  integration hooks. They inspect whether a live classic listener or socket
  is currently attributed to one pid without removing the entry, changing its
  owner, closing it, or retaining cleanup authority. The selected scheduler
  combines that observation with its prepared port and TLS cohorts before it
  decides whether the current owner-exit attempt must acquire an entered Tokio
  handle. `PrimSocketRegistry` is deliberately outside that classification:
  its owner cleanup is synchronous and always runs after the prepared close.
- **Closing a socket ends every wait already parked on it**, with the same
  `{error, closed}` value OTP gives. Removing the registry entry is not enough:
  every wait-bearing path clones the socket or listener out of the resource
  before awaiting, and that clone keeps the descriptor open on its own, so a
  wait left unwoken sits on a descriptor no BEAM process can reach again. The
  signal needs two parts, because either alone loses a close. It is a
  *broadcast* (`notify_waiters`), since one descriptor can carry an active
  reader and a passive receive at the same time and a single-waiter wakeup
  strands the rest. It is paired with *durable closed state* read after the
  waiter registers, since a broadcast stores no permit for a waiter that
  arrives later; close writes the state before notifying and each waiter arms
  its `Notified` before reading it, so a close landing between the two is seen
  by one of them rather than missed by both. The listener cells encode that
  state as an emptied cell; a connected socket cannot, because its halves live
  behind async mutexes a synchronous `close/1` must not take, so it carries an
  explicit `SocketInner::closed`. Any new wait-bearing path in this crate
  inherits the obligation.
- **A `listen`/`open` option list is applied to the descriptor before
  `bind(2)`,** which is the order OTP uses (`inet:open_setopts/5` runs
  `prim_inet:setopts/2` and only then `bind/3`). The order is observable, not
  cosmetic: `SO_REUSEADDR` and `IPV6_V6ONLY` mean nothing once the socket is
  bound, so applying them afterwards is a silent no-op that shows up as a
  restarted acceptor pool failing `eaddrinuse` and as `{ipv6_v6only, true}`
  reading back `false`.
- Socket-holder processes follow the runtime-wide fixed-residency rule. Their
  registry-local resources remain with the admission scheduler until owner
  exit.
- Packet framing state is shared by passive receives and active readers.
  Changes to packet mode, line delimiter, header size, delivery mode, and
  active budget must be observed by subsequent reads.
- Host errors cross the BEAM boundary as Erlang error tuples or exceptions;
  malformed arguments must not panic the VM.

Off-slot calls exist for focused unit tests and higher-order native re-entry.
Tests install an explicit registry; higher-order re-entry inherits the
scheduler thread's installed VM registry. There is no ambient standalone
`prim_socket` registry: a contextless open fails before creating a host
descriptor. Trap helpers may drive their future synchronously when there is no
BEAM process or scheduler slot to park, but that execution choice does not mint
VM identity or socket ownership.

## Supported surface

### Classic TCP and UDP

Where the code lives, under `src/resource/` (`src/resource.rs` keeps the
module doc, `SocketInner`, send, receive, close and shutdown, and the module
index):

- `halves.rs`: socket descriptors, read and write halves, accepted streams and
  endpoints.
- `datagram.rs`: datagram sockets and ordinal datagram receive.
- `sctp.rs`: the SCTP descriptor and its pending-connect registry.
- `listener.rs`: listener cells, accept membership and listener state.
- `terminal.rs`: the directional I/O terminal state machine.
- `stats.rs`: socket statistics, deferred shutdown and output subscriptions.
- `state.rs`: packet mode, soft options and per-port socket state.
- `reader.rs`: the active-mode reader task and active-frame draining.
- `framing.rs`: OTP packet framing for line, length-prefixed, asn1, sunrm, cdr,
  fcgi and tpkt.
- `setters.rs`: kernel socket-option setters.
- `kernel_opts.rs`: kernel option snapshots and requested-kernel option reads.
- `sendfile.rs`: classic `sendfile` over a socket descriptor.
- `tests.rs` and `transient_io_tests.rs`: the module's unit tests.

`gen_tcp:listen/2` takes its bind address and bind port from the option list as
well as from its positional argument. `inet_tcp:listen/2` folds
`[{port, Port} | Opts]`, so the positional port is the first entry of a
last-wins fold and any `{port, _}` in the option list overrides it, and
`{ip, _}` and `{ifaddr, _}` are one field rather than two, so the last of either
kind chooses the address and an IPv6 value of either infers `inet6`. This is the
only way Ranch passes a port at all — `ranch_tcp:listen/1` calls
`gen_tcp:listen(0, [..., {port, P}])` — so it is the shape every Cowboy acceptor
pool and every Phoenix endpoint on the Cowboy adapter arrives in.

The selected `gen_tcp:listen/2` prepares its host listener privately and
publishes the typed resource only after the return terminal installs. Its
paired selected `accept/1,2` keeps an accepted descriptor private across the
trap and publishes it when the resumed destination build succeeds. The current
selected parser covers explicit kernel and soft listen options; the kernel
application default-listen environment and descriptor adoption still need a
typed projection for complete parity.
The selected `connect/3,4` path detaches host, port, options, and an optional
local bind before its DNS and connect trap. It publishes the connected typed
resource after the destination accepts `{ok, Socket}`. The default-connect
environment still needs the same typed admission work for complete parity. The selected `connect/3` also accepts OTP's overloaded sockaddr
map form, while its address guard distinguishes binary input from `connect/4`.
The selected `send/2` and `recv/2,3` paths detach iodata or framing state
before asynchronous host I/O. When a connected socket's write half and output
backlog are uncontended on a scheduler slot, `send/2` attempts the nonblocking
write directly and installs its terminal in-slot if the buffer drains
immediately, handing contended or partial `WouldBlock` remainders to the
asynchronous trap without double-billing output statistics. Trapped operations
retain the typed socket across the trap, race close and timeout against the
wait, and build data, HTTP, or error results under the destination owner. The
direct immediate receive branch uses that same selected destination builder.
The selected `shutdown/2` and `inet:peername/1`, `sockname/1`,
`peernames/1`, `socknames/1`, and `port/1` entries query the live typed
descriptor and build their classic result shapes under the destination owner.
Selected `inet:close/1` installs `ok` before retiring a TCP listener, TCP
stream, or UDP resource; a repeated close remains successful.
Selected `inet:setopts/2` detaches the full option list before host effects
and applies entries in the order produced by OTP's `prim_inet` option encoder.
For repeated settings, the first source-list entry wins. A connected TCP
socket serializes this complete synchronous callback with its existing active
reader's framing pass. A newly armed or already active reader observes the
applied option prefix only after callback completion, including rejection;
it cannot frame between an active arm and a later mode or packet setting.
The same original socket gate precedes framing option and buffer locks and
never crosses an await. OTP's `inet_ctl` SETOPTS calls `inet_set_opts` before
its resulting `tcp_deliver` or `tcp_recv` work. The TCP and UDP
paths share typed kernel, soft, active, and timeout setters; SCTP option
values use the selected SCTP socket helper. Some descriptor-specific options
still need typed effects before this route is complete. The selected UDP path
also applies multicast TTL, loopback, interface, and IPv4 or IPv6 membership
settings through the live descriptor. The driver propagates host errors only
for its selected option names; receive-control delivery bits change only
after a successful host write.

The native path covers the ordinary `gen_tcp` and `gen_udp` lifecycle:
listen/open, connect, accept, send, receive, shutdown, close, endpoint queries,
ownership transfer, active delivery, socket monitoring, and owner-exit cleanup.
In the selected composition, `controlling_process/2` is one transaction across
the provider, delivery registry, old-owner mailbox, and new owner. It first
quiesces the active reader, admits the complete pre-cutoff delivery prefix
under the old owner, pauses future delivery, and forwards matching priority and
ordinary mailbox messages in their existing order. Sequence tracing publishes
RECEIVE before the exact removal and SEND. Only then does the new owner receive
the grant and the reader resume with its prior `true`, `once`, or counted
active mode. Cancellation before the registry cutoff restores the old reader;
after the cutoff it leaves the socket passive rather than exposing two owners.

The called wrapper selects the forwarding grammar, while any live classic TCP
socket, TCP listener, or UDP socket can pass the common inet ownership gate, as
in OTP. UDP grammar includes SCTP-shaped messages already queued for that
socket without enabling a selected SCTP provider route. A forwarded
`tcp_closed` notification latches passive completion but does not truncate the
remaining matching prefix. Malformed handles, malformed owners, and closed
resources fall through to the loaded OTP wrappers so their distinct exception
frames and closed-result shapes remain authoritative.
Canonical Port `inet:monitor/1` and `inet:cancel_monitor/1` use their loaded
OTP wrappers after the shared readiness and trace boundary. The wrapper owns
`inet_db` type metadata and delegates the monitor halves, immutable original
Home, and cancellation FIFO to the canonical Port monitor protocol. Only an
exact reference still retained by the Resource monitor registry selects the
native Resource cancellation provider; no Port identity is reconstructed from
a wire reference or mirrored into that registry.
`inet:monitor/1` delivers the classic
`{'DOWN', Ref, port, Socket, Reason}` shape on explicit close or owner death;
`inet:cancel_monitor/1` retires an active monitor. Both IPv4 and IPv6 stream
and datagram sockets are supported. `inet:info/1` reports OTP-compatible
lifecycle states, controlling-process ownership and linkage, and live
per-socket wire counters for listeners, TCP connections, and UDP sockets. Its
`monitors` field matches OTP's outgoing-monitor meaning (`[]` for classic inet
sockets); `inet:monitor/1` watchers are the separate `monitored_by` relation.
In the selected term-kernel composition, owner exit closes TCP and UDP
resources with an immutable `OwnedTerm` reason. The inet monitor registry
retains typed `Ref` and `ResourceRef` identities and queues FIFO typed DOWN
envelopes without constructing a `Term` or using `OffHeapTerm`. The scheduler
is the remaining destination boundary: it drains those envelopes and imports
each reason into the watcher's process region when it constructs the final
BEAM tuple. Selected `inet:monitor/1` retains the socket identity and installs
its returned reference before publishing the monitor record. A liveness
recheck after registration resolves a concurrent close with one `noproc` DOWN.
Selected `inet:cancel_monitor/1` holds the registry lock while it installs its
boolean terminal and retires the record, so a close cannot change the answer
between lookup and cancellation. Active delivery retains host bytes and
builds the mailbox term at the destination; the old native-message inbox ABI
and raw payload builders are absent.

Selected async and blocking trap adapters retain only plain host data and a
destination-scoped `ResumeRecipe`; their worker slots cannot retain `Term`,
`OffHeapTerm`, or a process-local exception. TCP, UDP, SCTP, hostname, and
registry-order waits now cross that boundary as typed host DTOs and build their
exact result under the resumed destination. Generic ready results use the
shared `resume::return_build` adapter, and abandoned I/O returns
`{error,closed}` through the fixed-arity `resume::return_tuple` adapter. The
blocking-worker `system_limit` exception remains a dedicated semantic recipe.
Modern socket registry transitions from selected callbacks prepare their
source-free reference recipe and exact registered-name destination before
mutating the descriptor. Publication follows that mutation through the
canonical Arrival transaction before the callback returns, preserving the
caller's ordering with later ordinary sends on the same or another scheduler.
The receiver builds the original notification under its complete resident
roots; encoding fences use the existing deferred-message placeholder. Missing
or closed registry recipients consume the same prepared no-delivery outcome.
Successful open, accept, peeloff, close, registry enabling and transfer to a
dead controller retain their rootless callback result across destination retry,
without replaying the resource mutation. Close and dead-controller transfer
claim the existing closing flag while holding the descriptor state lock; that
same lock gates cleanup's claim and excludes later enabling. The original
registry option remains unchanged in both a live closing descriptor and its
closed identity snapshot, matching OTP's post-close `use_registry` getter.
Only the caller or cleanup owner that wins the closing claim emits the delete.
The selected caller publishes its saved delete even if owner-exit wins
physical slot removal. A socket outside the registry prepares no registry delivery. Accept and
SCTP peeloff mint their private child identity and preadmit the optional Add
before the syscall can consume a connection or detach an association. The
existing descriptor state lock keeps inherited registry selection coherent
with concurrent enabling and close. Would-block and host-error returns retire
the unused preparation without publication. Descriptor adoption also prepares
the optional Add before changing a caller-owned nonduplicated descriptor to
nonblocking mode. Pure integer-range validation keeps its original argument
and ordinary build path.
Cleanup without a caller retains the per-VM native inbox with no selected
calling-process ordering contract. Direct off-slot unit
consumers retain that same inbox path. Select and abort notifications continue
to carry typed reference and atom recipes through the native inbox. Cancellation uses the recipe publication identity,
preserving the exact queued notification and FIFO promotion order. Classic
`prim_inet:async_accept/2` carries only listener and accepted resource
identities, a reference scalar, or an error atom. The scheduler builds every
final tuple under the destination's complete resident publication transaction.
`prim_net:getaddrinfo/2`
now keeps only copied `addrinfo` host data in its blocking future and builds the
complete result under the resumed destination. Its address-info maps use the
exact `addr`, `family`, `protocol`, and `socktype` fields from pinned OTP 29
`prim_net_nif.c::make_address_info`. Nested IPv4 maps use `addr`, `family`, and
`port`; IPv6 adds `flowinfo` and `scope_id`, following
`socket_util.c::make_sockaddr_in6`. Every set is supplied to the term kernel in
strict canonical atom order. The notification boundary stays
compiler-visible instead of reintroducing a legacy detached-term bridge or
changing an OTP result shape.
The selected public entry checks both Erlang clause guards before decoding
either string, copies each Latin-1 list into a host C string, and admits DNS
work to the bounded blocking pool when running on a scheduler slot. A direct
off-slot call builds the same result through its synchronous selected owner.
Dropping the trap retires its unpublished host result.

`inet:getstat/1,2` exposes those same counters for both transports, including
OTP's default key order, selected-key order and duplicates, and error shapes.
A `gen_tcp` listener does not carry `SO_REUSEADDR` unless the caller passes
`{reuseaddr, true}`, matching OTP: address reuse changes which binds succeed
against a port in `TIME_WAIT`, so it is not enabled by default.
`inet:getopts(L, [active])` on a listener reports the setting each accepted
socket inherits, not the listener's (nonexistent) delivery state, and
`exit_on_close`, `send_timeout`, and `send_timeout_close` set on a listener are
stored, reported, and inherited alongside the other options.
TCP listeners follow OTP's address-family selection rules: the first explicit
`inet` or `inet6` option chooses the family, an IPv6 `{ip, Address}` infers
`inet6` when no family was named, and the last `{ip, Address}` wins. The `any`
and `loopback` atoms are resolved in the selected family.

Classic sockets also address the Unix domain. `gen_tcp:listen/2` and
`gen_tcp:connect/3,4` accept a `{local, Path}` address, and `gen_udp:open/2`
selects an `AF_UNIX` datagram socket from `{ifaddr, {local, Path}}`, its
`{ip, _}` alias, or the bare `local` family option (that last form leaves the
socket unbound, OTP's unnamed end). `Path` is a binary or a charlist. A
Unix-domain socket reports `inet:sockname/1` as `{ok, {local, PathBinary}}`
(`{local, <<>>}` when unbound) and, because `inet:port/1` simply destructures
that pair, reports the path binary as its "port". Datagram peers appear the
same way: `gen_udp:recv/2,3` returns `{ok, {{local, PeerPath}, 0, Data}}` and
the active-mode message is `{udp, Socket, {local, PeerPath}, 0, Data}`, with the
port always `0`. A sender that never bound a path is reported as
`{unspec, <<>>}`, matching the zero-length address the kernel hands back for it.
`gen_udp:send/3` takes the `{local, Path}` destination directly,
`gen_udp:send/4` takes it with the redundant zero port or an ancillary list,
and `gen_udp:connect/3`
fixes it as the default peer for `send/2` and as `inet:peername/1`'s answer.
Binding a path that already exists fails with `{error, eaddrinuse}`; DREAM does
not unlink it first.

On Linux a `{local, Path}` whose first byte is NUL names an *abstract* address:
it lives in a kernel namespace with no filesystem entry, no permissions, and no
unlink on close. Listen, connect, open, send, and the endpoint queries all take
one, and `sockname` / `peername` report it with the leading NUL retained.
Address length follows the driver's own rule: a pathname is capped at 107 bytes
because it needs a NUL terminator, an abstract address may use all 108 because
it is already NUL-led, and an over-long address is `{error, einval}` before any
syscall.

IP-level options are refused on a Unix-domain socket exactly where OTP's inet
driver refuses them. `tos`, `ttl`, `multicast_if`, `add_membership`,
`drop_membership`, and the `recvtos` / `recvttl` / `recvtclass` receive enables
return `{error, einval}` (the driver propagates their `setsockopt` failure),
while `multicast_ttl` and `multicast_loop` still answer `ok` because the driver
deliberately does not propagate theirs. The `SOL_SOCKET` options (`recbuf`,
`sndbuf`, `priority`, `broadcast`, `dontroute`, `reuseaddr`) apply normally.
The selected `inet:getopts/2` continuation retains the socket and list
cursor in its existing process root inventory. It validates the complete
request before reading canonical descriptor and soft-option state, then
installs each result entry with bounded progress. Raw queries borrow the
current descriptor; fixed-layout SCTP queries use the same canonical socket.
No process coordinates escape into the portable result recipe.

`inet:getopts` omits descriptor queries whose reads fail, including `tos`,
`ttl`, `nodelay`, `multicast_ttl`, and `multicast_loop` on Unix-domain sockets.
The driver's `multicast_if` query explicitly rejects that address family with
`{error, einval}`. A Unix-domain *listener* reads its own descriptor, so
`broadcast`, `dontroute`, and the negotiated
`recbuf`/`sndbuf` sizes are live values rather than defaults.

`{netns, Path}` is a creation-time option, so it is applied at `socket(2)`:
the descriptor is created on a short-lived thread that has entered the named
network namespace, which keeps the scheduler thread out of it entirely.
Entering a namespace needs `CAP_SYS_ADMIN`, so an ordinary process gets the
host's `eperm`, and a path that names no namespace file gets `enoent`. Those
are the reasons OTP reports, because both reach the same two syscalls. `getopts`
answers nothing for `netns`, as OTP does.

TCP framing supports raw packets; 1-, 2-, and 4-byte length prefixes; line
mode; HTTP and HTTP header parsing; ASN.1; CDR; FCGI; TPKT; and Sun RPC. Binary
and list delivery, header splitting, custom line delimiters, passive buffering,
active budgets, and `packet_size` limits share the same framing implementation.
Known HTTP header names are matched case-insensitively against their borrowed
wire bytes. Canonical owned name bytes are allocated only for unknown headers,
where the returned `{http_header, 0, Name, ...}` value requires them.
An `{active, false}` `setopts` stops the socket consuming data on the owner's
behalf: for a datagram socket the reader parks and leaves everything in the
kernel receive queue, which is where the next `gen_udp:recv/2,3` reads it from,
and a re-arm resumes with the arrival order across the passive window intact.

An oversized framed TCP packet records its terminal state before waking the
owner or releasing a socket half. With the default `{exit_on_close, true}`, a
passive receive returns `{error, emsgsize}` and later reads and writes return
`{error, enotconn}`. With `{exit_on_close, false}`, the current receive still
returns `{error, emsgsize}`, later receives remain pending until their own
timeout, and the write side remains live. Active delivery sends `tcp_error`
before `tcp_closed`. This matches the pinned OTP inet driver's `tcp_remain` to
`tcp_recv_error(EMSGSIZE)` path and its `tcp_recv_error` close policy. DREAM
checks a non-zero limit from the framing header before it allocates or waits
for the declared body. As in OTP, `packet_size` is not a UDP open option;
setting the common option later does not limit whole datagrams.

A framed packet whose complete header can never become valid (a TPKT version
other than 3, a CDR header without `GIOP`, an FCGI version other than 1, or an
ASN.1 length-of-length over 4) fails like an oversized one with
`{error, emsgsize}` rather than waiting for more bytes, as the pinned OTP
`packet_parser` takes its error branch. `gen_tcp:recv/2,3` lengths wrap as a
signed 32-bit integer matching OTP's `prim_inet` `?int32` macro and `inet_drv.c`
`get_int32`. Non-negative lengths with bit 31 set wrap to negative signed values,
which behave as 0 (read any available bytes) in raw mode and return `{error, einval}`
in framed packet mode. Wrapped positive lengths over OTP's 64 MiB
`TCP_MAX_PACKET_SIZE` answer `{error, enomem}`, and bytes an exact-length receive
had already read when its timeout fired stay buffered for the next receive.

Classic UDP sends make one non-blocking attempt, as OTP's inet driver does: a
full send buffer answers `{error, eagain}` and nothing parks on writability,
so a close or a killed caller has no send wait to end. A TCP send parked on a
full buffer is ended by a close with `{error, closed}`.

On Linux, classic UDP supports per-datagram IP control values. `recvtos`,
`recvttl`, and `recvtclass` enable `recvmsg` collection for passive and active
sockets. A datagram with control values uses OTP's
`{IP, Port, Ancillary, Data}` passive result or
`{udp, Socket, IP, Port, Ancillary, Data}` active message. `gen_udp:send/5`
applies `tos`, `ttl`, and `tclass` through `sendmsg` without changing the
socket defaults. In the selected path its proper ancillary list and iodata
are validated under lexical roots before the worker retains plain host values.
The pinned-OTP differential covers IPv4 passive and active
delivery, live option changes, IPv6 traffic class, and validation errors.
Other targets reject enabled ancillary receive options and non-empty
`gen_udp:send/5` control lists with `{error, einval}`; they do not accept an
option whose receive path cannot deliver the requested values.

Classic UDP multicast membership reaches the live descriptor for both address
families. IPv4 uses `{GroupAddress, InterfaceAddress}`; IPv6 uses
`{GroupAddress, InterfaceIndex}`, as `prim_inet` specifies. IPv6
`multicast_if` likewise accepts an integer interface index and rejects the
IPv4 address form. The pinned inet driver byte-swaps that IPv6 index before
the host call and does not propagate a rejected write. DREAM preserves this
observable behavior: a well-shaped set returns `ok`, while raw descriptor
readback can remain at interface `0` on little-endian hosts. Membership host
errors are suppressed by the classic driver as well; malformed values and
socket-family mismatches still return `{error, einval}`.
The byte order and error-propagation problem is
[noted for upstream](../process/upstream-issues.md#otp-inet-ipv6-multicast-if-write).

`gen_udp:connect/3` connects the host datagram socket as well as recording the
default peer for `send/2`. The host therefore discards datagrams from other
peers in both passive and active modes, as OTP specifies. On Linux, reconnecting
an already-connected IP socket first dissolves the old association with an
`AF_UNSPEC` connect, allowing the kernel to select a source address for the new
route. A failed connect returns its original errno and leaves the socket
unconnected rather than restoring the old peer; address resolution that fails
before the syscall leaves the association unchanged. `send/2` without a peer
returns `einval`, while `inet:peername/1` returns `enotconn`.
`inet:sockname/1` reads the live descriptor, so wildcard-bound sockets expose
the route-selected source address after connect while retaining the cached bind
address only as a fallback if `getsockname(2)` fails. UDP receive lengths
do not truncate datagrams, but the inet-driver argument boundary still accepts
only its unsigned 32-bit length field. `recv/2` retains its public integer
guard; `recv/3` reports invalid lengths and timeouts as `{error, einval}`. A
connected receive also preserves asynchronous host errors such as
`econnrefused` instead of replacing them with the receive deadline's `timeout`.
Unconnected sockets use the ancillary `recvmsg` path only while an IP control
value is enabled; live option changes wake an active reader before its next
datagram. Like OTP's inet driver, a connected socket uses its ordinary receive
path and the recorded peer instead.

The commonly used inet option surface is implemented with live host behavior
where an equivalent host option exists. Raw `{raw, Protocol, Option, Bytes}`
options pass through to `setsockopt(2)` and `getsockopt(2)`. On Linux,
`priority` changes the live `SO_PRIORITY` value for TCP connections, listeners,
accepted connections, and UDP sockets. Host-rejected values return
`{error, einval}` without changing the prior value, and later `tos` changes
retain the selected priority as they do in OTP's inet driver. `{reuseport, _}`
reaches `SO_REUSEPORT` on supported Unix hosts: `setopts` writes it to the live
descriptor, and `gen_tcp:listen` / `gen_udp:open` set it on the socket before
`bind`, so two listeners or datagram sockets can share a port exactly as under
OTP. The default no-`reuseport` open keeps the plain `bind` fast path.
`getopts([multicast_ttl | multicast_loop])` reads the live `IP_MULTICAST_TTL` /
`IP_MULTICAST_LOOP` values for both transports. As in OTP's inet driver (which
reads these at `IPPROTO_IP` with no socket-type or family branch), the read
succeeds on TCP and IPv6 descriptors too, returning the IPv4 defaults (TTL 1,
loop on) rather than `{error, einval}`.

Classic TCP applies its modeled kernel options from a connect option list to
the descriptor before `connect(2)`, including `SO_LINGER`. The last occurrence
of each named option wins at its final source position, while every raw option
tuple remains in source order. An abortive `{linger, {true, 0}}` close
suppresses Tokio's implicit write-half shutdown so the peer receives a reset
rather than an orderly FIN. Positive linger retains the ordinary close path
and already-written data remains readable first.

Reset handling is one serialized descriptor transition shared by reads and
writes. The peer observes the terminal result as `closed` by default;
`{show_econnreset, true}` reports `econnreset`. A passive send-side reset leaves
one matching delayed receive result before later operations report `enotconn`.
An active reset publishes exactly one `tcp_error` followed by `tcp_closed`
sequence when visible, or one `tcp_closed` when hidden. A read-side transition
respects `exit_on_close`: false keeps the write direction available. An
immediate successful `shutdown(write)` leaves a later `EPIPE` behind the same
`show_econnreset` gate, matching OTP 29.0.5. OTP exempts `EPIPE` only after its
queued asynchronous shutdown completion sets `TCP_ADDF_SHUTDOWN_WR_DONE`;
DREAM's immediate syscall API has no corresponding queued completion event, so
it does not invent that state.

Orderly peer EOF uses the same serialized directional state for active, raw,
exact-length, framed, and HTTP reads. With `exit_on_close` enabled, the first
receive observes `closed`, later operations observe `enotconn`, and the first
opposite send retains OTP's delayed `closed`. With it disabled, later receives
continue to observe `closed` while the write direction remains available. An
active reader publishes one close only while it has delivery credit; exhausted
`active, once` and `active, N` readers retain the close for the next passive
receive.
The active reader commits each finite framing credit before its channel
publication. A recipient may immediately rearm after receiving that frame;
completing the prior framing pass cannot overwrite the new credit. Raw,
ordinary framed and parsed HTTP deliveries share this ordering. A changed
credit stops the old framed pass with remaining bytes held raw. This preserves
the inet driver's serialized `tcp_reply_data` and
`INET_CHECK_ACTIVE_TO_PASSIVE` boundary across DREAM's separate reader and
scheduler threads; it does not make a count into packet-option generation
tracking.

A directional read-shutdown wake keeps the original active reader alive until
its host read observes EOF. Only explicit close or an already prepared terminal
can end that reader directly from the shared shutdown notification. The
ordinary EOF transition then publishes the original close event to the TLS
transport and other active consumers.

The connected socket captures its original VM allocation context at admission.
The same active reader enters that System context for each poll and for
cancellation destruction, restoring the previous thread context before Pending
or unwind. New read and framed payload buffers allocate in Binary; imported
backing is never recharged. These scopes preserve the existing reader, framing
credit, I/O counters and delivery order, and do not certify complete accounting.

Read-side resets follow the same active-credit boundary. With
`exit_on_close` disabled, a visible reset is reported as `econnreset` once and
later receives report `closed`; a hidden reset reports `closed` throughout.
The write direction remains available in either case. Orderly EOF and hidden
reset retain a dormant opposite `closed`, but an open write does not consume
it: the send reaches the kernel, and only a later terminal write exposes that
delayed result before `enotconn`.

### Classic `gen_sctp`

`gen_sctp` is hosted natively over `IPPROTO_SCTP` descriptors that live in the
same per-VM datagram registry as `gen_udp`, so registry lookup, `inet:close/1`,
`inet:port/1`, `inet:sockname/1`, `inet:getstat/1,2`, `inet:info/1`, and
owner-exit cleanup are the machinery the datagram host already provides. The
interpreter admits
`gen_sctp:controlling_process/2` through the shared UDP resource transaction;
its mailbox grammar forwards queued
`{sctp, Socket, Address, Port, Payload}` values under the original owner.
`open/0,1,2` binds a `seqpacket` (one-to-many,
the default) or `stream` (one-to-one) socket, applying OTP's `#sctp_opts{}`
defaults: binary mode, passive delivery, a 65536-byte `buffer`, and the default
`sctp_events` subscription. `listen/2` takes OTP's boolean or backlog argument.
The selected runtime prepares `open/0,1,2` without a process term on the host
worker, publishes the descriptor only after its return installs, and uses the
shared datagram close authority for `close/1`. Its `listen/2` closes a
successfully listening descriptor if the return cannot be installed, since a
kernel listen cannot be reversed. The selected `recv/1,2` retains the typed
socket through a bounded trap, races close and caller cancellation, and builds
data and event tuples only under the destination owner. Its open path arms
active delivery before registry publication, so a concurrent close always
sees the delivery ID. The remaining direct SCTP operations still need selected
providers for complete parity.
The selected `send/3,4`, `eof/2`, and `abort/2` paths project payload and
association fields before a cancellable host send trap. Their outer guards
match OTP's distinct record-or-integer send and record-only EOF/abort forms.
Invalid send-record fields follow `prim_inet:type_value_record` checks and
return its nested `{type,{record,set,Types,Values,N}}` reason, retaining the
original record only as a selected destination root.
The selected `connect/3,4,5` and `connect_init/3,4,5` paths detach address
and ordered options before host DNS and association wait. Each wait owns its
receipt, so cancellation retires only that wait, and the resumed association
record is built under the destination owner.
Its sockaddr projection applies OTP's inet and inet6 defaults, validates
visible host names, and checks timeout and address family before host work.
Service-name lookup uses the host resolver with the SCTP protocol key.
Connect options carrying `{active,N}` apply the signed delta to the current
delivery mode, including zero's passive notification.
The selected SCTP reader consumes active credit when an association event is
intercepted by a pending connect, and parks a concurrent in-flight message if
delivery turned passive before it could publish that message.
`connect/3,4,5` blocks until the association's `comm_up`
`#sctp_assoc_change{}` arrives and returns that record, `connect_init/3,4,5`
returns as soon as the INIT is on its way, and `send/3,4`, `recv/1,2`,
`eof/2`, `abort/2`, `close/1`, and `error_string/1` complete the shared
surface. `peeloff/2` has no native body in this crate, and its observable has not been
probed against the pinned OTP. Pending association notifications use distinct waiter receipts,
so a cancelled or completed connect can retire only its own wait and concurrent
connects cannot replace each other. Selected `error_string/1`
classifies small and large integers without retaining a raw term, then builds
the fixed cause text as a destination-owned charlist. The pinned SCTP
differential covers its known and unknown cause codes.

Every message carries its association: sends attach an `SCTP_SNDRCV` control
message naming the association and stream, and receives report the
`#sctp_sndrcvinfo{}` they arrive with. DREAM keeps no association table of its
own. The kernel's identifiers *are* the identifiers, published through
notifications and echoed back on send, so an association the kernel forgets
cannot linger in a DREAM-side registry. Notifications are decoded from
`MSG_NOTIFICATION` receives into the `inet_sctp.hrl` records:
`#sctp_assoc_change{}`, `#sctp_paddr_change{}`, `#sctp_shutdown_event{}`,
`#sctp_adaptation_event{}`, `#sctp_pdapi_event{}`, `#sctp_send_failed{}`, and
`#sctp_remote_error{}` with its parsed error causes. A passive `recv` returns
them as its `Data` element; the three error notifications instead produce
OTP's `{error, {AddressBytes, AncData, Event}}`. Active delivery uses
`{sctp, Socket, FromIP, FromPort, {AncData, Data}}`, with `sctp_error` in place
of `sctp` for those same three.

`connect` on an active socket cannot read its own notification, because the
reader task owns the descriptor. It parks a pending connect that the reader
hands the matching `#sctp_assoc_change{}` to instead of delivering it, which is
what OTP does as well: `inet_sctp:connect_get_assoc/5` `receive`s the message
out of the caller's mailbox.

`inet:setopts/2` and `inet:getopts/2` host the `sctp_*` family
(`sctp_events`, `sctp_initmsg`, `sctp_rtoinfo`, `sctp_associnfo`,
`sctp_nodelay`, `sctp_autoclose`, `sctp_disable_fragments`,
`sctp_i_want_mapped_v4_addr`, `sctp_maxseg`, `sctp_adaptation_layer`,
`sctp_default_send_param`, and `sctp_delayed_ack_time`) alongside the generic
inet options an SCTP descriptor shares with the other classic sockets.

### Name, address, and interface operations

The crate implements the `inet` address parsers and formatter, forward lookup,
common reverse lookup, hostname lookup, service lookup, and host-interface
enumeration. `prim_net` supplies the corresponding modern `net` operations,
including `getaddrinfo`, interface name/index conversion, and service lookup.
`net:info/0` uses the original `prim_net` load-result metadata and reports the
native backend as loaded. Its `debug` and `netns` capabilities are false:
the backend has no OTP debug tracing or namespace-switching implementation.
`dream_socket_module_diff::dream_net_info_reports_native_capabilities_like_otp`
compares the public capability shape and hostname availability with pinned OTP.
The selected address BIFs inspect the resident charlist or tuple through a
lexical term reference and build their result in one destination transaction.
The `prim_net` host keeps only detached POSIX data between lookup and result
publication; it has no private owning-term result encoder.
They retain the distinct `function_clause` and `{error,einval}` outcomes of
OTP's entry clauses for non-list, improper-list, and invalid proper-list input.
The selected `inet:gethostname/0,1` provider uses the OS hostname and builds
its charlist in the result owner. The zero-argument form returns the short
host label. The socket form returns the full name for a live classic socket;
an unrecognized argument follows OTP's `function_clause` socket guard.
`prim_net:gethostname/0`, the entry used by `net:gethostname/0`, retains the
full OS hostname and reports POSIX failure as `{error, Reason}`. Its selected
result build also owns the complete charlist before publication.
The selected `prim_net:if_name2index/1` and `if_index2name/1` entries validate
the public `prim_net` list and integer guards before calling the host lookup.
They build the index or interface-name charlist under one destination owner;
bad string data remains `{error,einval}`, and an unknown index is
`{error,enxio}` as in OTP.
`prim_net:if_names/0` copies the host interface array into owned index and
name bytes, releases the array, then builds the result list in host enumeration
order under the selected destination owner.
`inet:getifaddrs/0` groups copied host interface addresses by name in first
appearance order, keeps hardware addresses after the IP options, releases the
libc list, and builds the exact classic option tuples under one selected
destination owner. Its interface name is copied as raw bytes before the
charlist build, preserving the host's byte spelling.
`prim_net:getifaddrs/1` requires an Extra map, copies each libc interface node
in kernel order without grouping, and releases the libc list before building
the modern address maps in the destination owner. The copied snapshot retains
interface flags, IPv4 and IPv6 sockaddrs, packet-family metadata, and the
broadcast or point-to-point peer address. Unsupported sockaddr families omit
their corresponding map field, following OTP's `undefined` handling.
The selected `prim_net:getservbyname/2` and `getservbyport/2` entries check
the public list and integer guards before accepting bounded Latin-1 service
strings. Their POSIX lookup copies the service name while holding the
non-reentrant resolver lock; only detached bytes enter the result builder.
`getservbyport/2` preserves the NIF's unsigned integer acceptance and
16-bit port truncation.

The non-strict IPv4 parser implements OTP's whole `inet_aton(3)` grammar, not
just the dotted-quad. A trailing field expands to fill every octet the leading
fields did not claim, so `"10.12345"` is `{10,0,48,57}` and a bare
`"2130706433"` is `{127,0,0,1}`. Each field's base follows C: `0x` is hex, a
bare leading `0` is octal, anything else decimal, so `"010.0.0.1"` is
`{8,0,0,1}` and `"09.0.0.1"` has no valid octal reading and is
`{error, einval}`. The strict parsers keep the canonical dotted-decimal and
RFC 5952 grammars.

`prim_net:getaddrinfo/2` rejects a bad argument shape through the clause guard
rather than as a value. A non-list `Host` or `Service`, and the case where both
are `undefined`, raise `error:function_clause`; a term that is a list passes
the guard and its contents are rejected with `error:badarg`.
Resolver failures preserve OTP's separate atoms: libc `EAI_ADDRFAMILY` maps to
`eaddrfamily`, while `EAI_FAMILY` maps to `efamily`.
`prim_net:getservbyport/2` accepts every port that fits libc's unsigned integer
extractor and then truncates through the 16-bit `htons` boundary; for example,
`65616` resolves as port `80`. Negative or out-of-`u32` integers return
`{error, einval}`, while a non-integer port or non-list protocol fails the
public clause with `prim_net:getservbyport/2` at the top of the trace.
Fixed-size hostname and interface-name syscall buffers stay on the stack, and
their returned bytes are encoded directly as Erlang charlists.
Classic reverse lookup rereads `/etc/hosts` for every call so host-file edits
remain visible without a stale cache. That read and the loopback hostname
fallback run off the scheduler; the resumed process constructs the `hostent`
term. The exported `inet:gethostbyaddr_tm/2` projects the address while the
caller owns its roots, then carries only the IP address through the blocking
worker and builds the result in the resumed process. Its timer stays opaque for
this local lookup. Public `inet:gethostbyaddr/1,2` use the same selected
transaction; the arity-2 form checks the timeout as `inet:start_timer/1` does,
accepting `infinity` or a nonnegative integer whose relative deadline stays
within OTP's monotonic timer range before address validation.

`resolver_identity` reports the hostname and resolver domain that
`inet_db:gethostname/0` and `inet_db:res_option(domain)` will answer once the
kernel application has started. It is the crate's one pre-boot surface: a
launcher has to name a node before `inet_db` exists, and
`net_kernel:create_hostpart/2` builds the host part from exactly that pair. The
derivation follows `inet_config:init/0` in order: the OS hostname split at the
first dot, then a `domain` line in `resolv.conf`, then the Linux canonical-name
recovery for a host whose FQDN lives only in the hosts file. A `search` line
supplies nothing: it feeds `res_search` through a different `inet_db` request
and `create_hostpart/2` never reads it. `ERL_INET_ETC_DIR` is honoured because
`inet_config` honours it, so the pre-boot answer and the in-VM one come from one
file.

### Modern `socket`

Descriptor-local set/get routes cover debug and counter-wrap flags, receive
and control buffer sizes, controller, metadata, descriptor identity, domain,
and one-way registry activation. A closed `use_registry` read uses its frozen
snapshot. Encoded read-only or unknown numeric options raise OTP's
`otp_socket_option` exception envelope.

Where the code lives, under `src/socket_nif/` (`src/socket_nif.rs` holds the
module doc, the shared imports and the module index):

- `registry.rs`: slots, socket states, counters and the per-VM registry.
- `endpoint.rs`: socket endpoints and sockaddr encoding and decoding.
- `capability.rs`: `supports`, `is_supported`, `info` and `use_registry`.
- `option_tables.rs`: the declarative option tables and option-name lookup.
- `options.rs`: option level and value parsing, plain and structured get and
  set.
- `select.rs`: select registration, operation queues and readiness arming.
- `errno.rs`: `errno` names, I/O reasons and the message-flag table.
- `transfer.rs`: non-blocking reads and writes, send, sendv, sendto, sendmsg,
  recv and cancel.
- `ioctl.rs`: the `ioctl/2,3,4` wrappers over `crate::socket_ioctl`.
- `lifecycle.rs`: open, close, listen, accept, connect, bind, shutdown,
  sockname and peername.
- `socket_meta_selected.rs`: process-rooted socket metadata ownership and
  final publication.
- `socket_options_selected.rs`: descriptor-local OTP socket options and their
  result publication.
- `socket_recvfrom_selected.rs`: one-message receive with retained host facts
  and the socket's read FIFO.
- `socket_sendfile_selected.rs`: sendfile leaves sharing the socket's sole
  writer FIFO.
- `socket_sendmmsg_selected.rs`: `prim_socket:nif_sendmmsg/4` over the
  retained message-list root.
- `socket_setopt_host_selected.rs`: one-shot host socket options admitted
  before the descriptor syscall.
- `socket_exit_perf.rs`: the `socket-exit-bench` component qualification.
- `tests.rs`: the module's unit tests.

Socket OTP metadata accepts an unrestricted value under the current
controller and open-descriptor check. Its yielding setter retains one
argument root and detaches that exact graph once under the complete running
inventory; result admission precedes replacement. The getter imports the
retained same-VM graph as `{ok, Value}`; unset metadata is `undefined`.
Replacement, close, owner exit, cancelled continuations, failed descriptor
conversions, and final slot retirement release metadata outside socket locks
with destructor panic containment.

- A failed descriptor conversion leaves the slot `Closed`. The
  message-oriented `SockState::Raw` arm takes the socket out of the slot with
  `mem::replace(.., SockState::Closed)` before `ModernDatagram::from_socket`,
  and every failure path returns with `Closed` left behind, so a descriptor OTP
  leaves usable is destroyed. The same shape was fixed once on the stream
  `listen` path. Before restoring state, establish whether the conversion can
  fail non-destructively: if the raw socket is moved in and dropped on error the
  descriptor really is gone, and the honest fix is a different error rather than
  a restore that names nothing.
The native `prim_socket` host supports IPv4 and IPv6 stream and datagram
sockets, plus Unix-domain streams and datagrams: open, bind, connect, listen,
accept, send, receive, sendto, recvfrom, sendmsg, recvmsg, shutdown, close,
endpoint queries, live-socket metadata, and common host-backed options. A
datagram socket of either family can be connected: `connect` records the
default peer without turning the descriptor into a stream, after which
`peername` reports it, `send` and `recv` address it, and `socket:info/1`
reports the `connected` write state.

All four POSIX socket types can be named, and the host owns the
domain/type/protocol matrix: DREAM passes the request to `socket(2)` and
reports its POSIX result rather than deciding in advance which combinations
exist. SCTP works in both shapes. A one-to-one (`stream`) SCTP socket binds,
listens, connects, and accepts like a TCP socket, and its accepted descriptor
reports `sctp` because an accepted socket inherits its listener's identity. A
one-to-many (`seqpacket`) SCTP socket stays message-oriented: `listen` opens it
to inbound associations without producing anything to accept, `accept` answers
`enotsup` as it does on a datagram socket, and peers are addressed per message
through `sendto` / `recvfrom` / `sendmsg` / `recvmsg`. A `raw` socket is
likewise passed through, so an unprivileged open returns the host's `eperm`.
`socket:supports(sctp)` follows a one-time kernel probe rather than a
compile-time decision. The separate `supports(protocols)` query enumerates
known protocol numbers and aliases; it does not promise that every protocol
can open with the current kernel, domain, type or process privileges.

The selected `prim_socket:supports/0,1,2` and `is_supported/1,2` entries read
the same protocol, option, flag, and ioctl tables as the host operations.
They inspect lexical atoms and option pairs through resident term references
and construct capability lists and booleans under one selected destination
owner, without retaining an old `Term` result.
The private selected `prim_socket:nif_supports/1` entry also serves the five
raw tables consumed by OTP's `prim_socket:init/0` during boot. It returns
numeric request, flag, protocol, message-flag, and option values under the
calling process's destination owner. `prim_socket.erl` folds those lists into
its `persistent_term` tables; the selected host does not store a second copy.
The raw protocol rows retain OTP's prepend order for host entries, aliases and
defaults, including duplicate numeric entries. The loaded wrapper appends their
name lists and selects the first name for `info/1`; protocol zero therefore
retains its default `ip` name ahead of a host `hopopt` alias. Public name
queries deduplicate those names without changing the raw merge inputs.

The selected private `prim_socket:nif_open/4` prepares a host descriptor and
canonical local reference, then publishes the descriptor only after its
return terminal installs. The selected `nif_close/1` likewise installs its
terminal before retiring the registry slot, descriptor, and pending selects.
`nif_finalize_close/1` completes the synchronous close path. These private
entries follow the ordinary OTP wrappers. Modern socket operations without
a canonical provider retain the compatibility gaps recorded below.
The selected `nif_listen/2` applies the signed C backlog to the live host
descriptor, preserves a retryable socket when the host refuses the call, and
promotes a successful listener into reactor-owned typed state.
The selected private `nif_connect/3` projects the encoded sockaddr and select
reference without retaining a resident word. A nonblocking stream connect
keeps its descriptor and notification registration in the socket owner until
the loaded `socket.erl` wrapper retries through `nif_connect/1`; that leaf
checks `SO_ERROR` and publishes the final result. An early same-owner `/3`
retry uses the same finalization path, while another caller receives
`{error,already}`. Valid sockaddr lists follow the pinned host's unsupported
`sctp_connectx` path and raise `notsup` after lexical list validation.
The private `nif_setopt/5` and `nif_getopt/3` leaves used by the TCP
differential serve `{otp,rcvbuf}` through descriptor-local state. The setter
accepts OTP's bare size, `default`, or `{Reads, Size}` form and commits only
after its return terminal installs; the getter builds the bare or paired
value under the caller's destination owner. An accepted socket reads the
listener's copied setting through the same getter.
The same private leaves store and read `{otp,select_read}` as OTP's boolean
option 1011. A completed stream receive with a select handle keeps that
reader at the head of the receive FIFO, returns `{select_read, Data}` through
the loaded `socket.erl` wrapper, and arms its next readiness notification.
The poll-only `zero` handle continues to return ordinary `{ok, Data}`.
The selected private `nif_accept/2` attempts one nonblocking accept from that
listener. A would-block result retains the caller's select reference in the
bounded listener FIFO and arms a non-consuming readiness notification. A
successful accept keeps the new descriptor private until `{ok, Ref}` installs;
only then does it publish the socket registry entry and add notification.
Rejected terminal construction drops the accepted descriptor and retires the
select admission before another caller advances. A second queued request from
the same process raises OTP's `{invalid, state}` error. A hard host accept
error aborts queued followers with that reason; a call without a process or
select reference fails before it can install an unwakeable wait. The accepted
descriptor inherits the listener's OTP receive and control buffer sizes,
receive-use count, debug flag, and wrap-notice flag before publication.
The selected private `nif_send/4` takes the wrapper's encoded flags and
detached binary, issues one nonblocking stream send, and retains a blocked
writer in the existing per-socket FIFO. A partial result reports only the
written byte count; the loaded `prim_socket.erl` wrapper retains the unsent
binary and retries after the readiness notification.
The selected private `nif_sendto/5` validates the reference, binary, encoded
flags, and destination in OTP's order, then issues one nonblocking host send.
Inet, inet6, local, unspec, and native integer sockaddr families follow the
pinned decoder's capacity and transmitted-length rules. Raw, datagram, stream,
and nonowning descriptors share the existing write FIFO and select lifecycle.
Only the registration survives a blocked call; the loaded wrapper retains the
unsent binary and original destination. Cancellation, close, and owner exit
retire that same registration. A hard send error aborts queued writers with
the host reason, while a duplicate queued request from one PID raises invalid
state. The host may implicitly bind a fresh datagram without publishing the
explicit-bound flag.
The selected private `{otp, controlling_process}` setter accepts option 1003
after checking the current controller and a local target PID. It installs
`ok` before moving descriptor ownership under the registry lock used by
owner-exit reclamation. Reader and writer select requests keep their own
requestor PIDs through that move. A malformed target yields the wrapper's
`{error, {invalid, {socket_option, Option, Value}}}`; a different caller gets
`{error, {invalid, not_owner}}`. A VM-bound liveness view is read under the
socket registry lock before the return terminal and owner publication. An
already dead target receives `ok` while the exact descriptor is removed and
closed, retaining the same closed identity used by explicit close. Process-close
observation uses the same registry lock: if the target begins closing after
the liveness read, it closes the published controller's descriptor. Pending
reader and writer requests retain their original requestor PIDs and follow
the ordinary controller-exit cancellation order.
The selected send and sendv leaves treat an interrupted write like a
temporarily unavailable descriptor, preserving the writer's FIFO slot and
arming the same readiness retry as the pinned OTP send path.
The private `nif_shutdown/2` leaf serves `socket:shutdown/2` and the TLS
transport's directional close. It validates the resource and `How` in OTP's
order, applies the nonblocking host shutdown to the live descriptor, and
returns the host errno or `closed` through a destination-owned terminal.
An invalid `How` retains the exact lexical value in OTP's
`error:{invalid,{how,How}}` exception.
The private `nif_recv/4` path accepts OTP's select reference or poll-only
`zero` marker, reads the connected stream without blocking, and builds its
binary or partial/error terminal under the caller's destination owner. Its
result and bounded syscall scratch buffers are reserved before reader queue
admission or socket consumption; reservation failure returns
`{error, system_limit}` without registering a select or consuming bytes. Its
select wait uses the existing reader FIFO and a duplicate fd, so a waiting
successor never holds the active reader's read-half mutex. A duplication or
reactor registration failure sends a typed abort through the same select
registration. Private `nif_cancel/3` removes an
exact owner/reference registration for accept, connect, send, sendv, or recv and
stops the readiness watcher; queue promotion and `select_sent` follow the
socket's existing cancellation protocol.
The selected `nif_sockname/1` and `nif_peername/1` query the live descriptor
and build IPv4, IPv6, or local sockaddr maps under the destination owner.
The selected `nif_bind/2` projects the already encoded sockaddr map into a
detached host endpoint, binds the live descriptor, and promotes a bound
datagram socket into reactor-owned typed state. Structured invalid-sockaddr
exceptions for malformed wrapper inputs still need a selected exception
builder.

The selected `inet:ip/1` entry keeps OTP's IPv4 tuple short circuit and
resolves name inputs through the asynchronous host lookup. Lexical inspection
copies only the name, and the immediate or resumed result is built under the
destination process owner. Immediate address and reverse-host results now use
the selected native destination builder directly; resumed results use the same
tuple shapes through the resume builder. The existing inet address differential
covers its tuple, literal, and error cases.

The selected `inet:gethostbyname_tm/3` entry projects the name and family
lexically, keeps DNS results as host addresses across its trap, and builds
the `hostent` record after destination admission. Its literal-address route
uses OTP's relaxed IPv4 grammar and family-specific IPv6 grammar. The pinned
resolver differential covers its literal hostent and timer entry.

Unix-domain pathname addresses accept
raw binary paths or proper chardata lists and endpoint queries return binary
paths. Lists are capped at 255 top-level elements before native-name encoding,
encoded iteratively so deep nesting cannot exhaust the Rust stack.

Every `sockaddr()` map is validated the way `prim_socket.erl` validates it,
before the address reaches the host: a non-map raises, a map with no `family`
key is refused, and a map may carry only the keys that family's defaults
define (`family`, `port`, and `addr` for `inet`, those plus `flowinfo` and
`scope_id` for `inet6`, `family` and `path` for `local`, and `family` and
`addr` for `unspec` and for an integer native family). The key check runs ahead
of the address, so a map that is wrong in both ways reports the key error, and
`local` runs it after its path is encoded so the error names the binary path.
The two failure classes are reported the way OTP reports them: an encoder
rejection is answered verbatim by every entry point, and the host's own refusal
of an encoded address is `{sockaddr, Map}` for `bind`, `connect`, and `sendto`
but `{msg, addr, _}` for `sendmsg`. `sendmmsg` lets the encoder throw reach the
caller, because its `catch` guards only the flag encoding. On Linux,
an address binary beginning with NUL selects the abstract namespace; an
unbound endpoint is reported as `<<>>`, matching OTP. `socket:info/0` reports
OTP's host-information shape and a consistent
per-VM snapshot of live sockets by domain, type, and protocol. Its selected
`prim_socket:info/0` result is built under the destination owner from host
counters and configuration scalars, with no retained raw term. It names Tokio
as the I/O backend and reports the host's I/O-vector limit; implementation
toggles for debugging, extended-error payloads, and separate esock I/O workers
stay false because DREAM does not load the esock NIF. The `use_registry` toggle
reports the current per-VM default. Native sockets send OTP's add/delete
protocol to that VM's real `socket_registry` process, so
`socket:which_sockets/0,1`, arbitrary function filters, `socket:monitor/1`, and
`socket:cancel_monitor/1` retain their standard Erlang implementation.
`socket:info/1` reports the socket's identity, owner, lifecycle state,
creation type, and successful I/O counters. Its private `nif_info/1` leaf
captures host metadata from the VM's live slot or retained closed snapshot,
then builds the result in the destination owner. The public OTP wrapper maps
the numeric protocol to its protocol name. Readiness selection history stays
on the same slot and survives cancellation and close for state reporting.
`prim_socket:use_registry/1` changes only this VM's default for subsequent
opens after installing `ok`; malformed data retains the lexical value for
OTP's `{invalid, {data, Value}}` exception. `ctype` distinguishes the three
ways a descriptor can exist: `normal` for one the runtime created (including an
accepted one, whose listener's origin it does not inherit), `{fromfd, FD}` for
an adoption that duplicated the caller's descriptor, and a bare `fromfd` for
one using the caller's descriptor directly. Closing clears none of that, so a
closed adopted socket still reports its origin. `socket:supports/0,1,2` and
`socket:is_supported/1,2` use OTP's public shapes while reporting DREAM's
actual smaller host surface: IPv6, Unix-domain streams, IP/TCP/UDP and SCTP
where the kernel provides it, sendfile, socket metadata, the Linux
message-flag table, and the option surface below.

Kernel options live in a declarative table, one row per option naming its
`setsockopt(2)` level and number and one of four value shapes: boolean,
integer, unsigned integer, and NUL-padded string. That mirrors OTP's own
`optLevel*` tables and their `bool_opt` / `int_opt` / `uint_opt` / `str_opt`
codecs, and it is also what the capability queries read, so an option cannot be
hosted without being reported or reported without being hosted (a unit test
asserts both directions). The `socket`, `ip`, `ipv6`, `tcp`, and `udp` levels
all have rows. A row can be marked absent on a target that lacks the option, as
OTP's `#ifdef`-guarded entries are, and separately marked unadvertised:
`{socket, peek_off}` is served but reported unsupported, exactly as
`prim_socket.erl` reports it, because a peek receive can loop forever while a
peek offset is set.

Options whose value has more structure keep a handler of their own and are
listed beside the table: `{socket, linger}`, the `{socket, domain | protocol |
type}` metadata reads, `{ip, tos}` in its native, legacy-map, and DSCP-atom
forms, the IPv6 hop limits (whose setter also takes `default`),
`{ipv6, mtu_discover}`, `{ipv6, addrform}`, the IPv6 memberships, and the ten
structured IPv4 options described below.

The structured `{ip, _}` group carries multicast group state rather than a
scalar. `add_membership` and `drop_membership` take `#{multiaddr, interface}`
and `add_source_membership`, `drop_source_membership`, `block_source`, and
`unblock_source` take that plus `sourceaddr`; each address decodes from a
4-tuple or the atoms `any`, `loopback`, and `broadcast`, so `#{interface =>
any}` is a valid request and `broadcast` decodes and then fails at the syscall.
`msfilter` takes the atom `null` or `#{multiaddr, interface, mode, slist}`,
whose source count sizes the request; the kernel refuses every filter with
`EINVAL` until the socket has joined the group. `multicast_if` takes one
address. `mtu_discover` takes a named mode or any integer, at `ip` and at
`ipv6` alike, and reads back as an atom only for the modes the runtime names,
so a host-set `IP_PMTUDISC_INTERFACE` reads back as `4`. The five memberships
and `msfilter` are set-only and `pktoptions` is read-only, each answering
OTP's `invalid` socket-option error, carrying no value, in the direction it
does not serve.

`{ip, pktoptions}` reports the ancillary data a stream socket's `ip` receive
options asked for, in the `#{level, type, data, value}` shape `recvmsg` uses,
sized by the `{otp, rcvctrlbuf}` buffer. A datagram socket answers
`{error, enoprotoopt}`. Its control-message *level* is the raw protocol number
rather than the atom `ip`, because OTP encodes it through `esock_encode_level`,
which names only `SOL_SOCKET`, and does not run the result through the
`decode_control_messages/1` pass that maps a `recvmsg` result's levels to
atoms. Control-message values follow OTP's `cmsgLevelIP` table for `tos`,
`ttl`, `recvttl`, `pktinfo`, and `origdstaddr`; a type the table does not carry
keeps its raw number and gets no `value` key, as `esock_encode_cmsg` does for
`IP_RECVOPTS`, `IP_RETOPTS`, and `IP_CHECKSUM`. `IP_RECVERR` is deliberately
not in that table: its value is a `sock_extended_err` with OTP's ICMP type and
code names, and the error queue reaches a process through
`recvmsg(2)`/`MSG_ERRQUEUE`, never through `getsockopt(IP_PKTOPTIONS)`. That
was measured against the pinned OTP on a socket with `{ip, recverr}` set and a
real ICMP port-unreachable pending, which still reported only `pktinfo`.

The `otp` option level is hosted separately from the kernel levels, because it
is not a kernel level: OTP keeps `debug`, `iow`, `select_read`, `meta`,
`controlling_process`, `rcvbuf`, `rcvctrlbuf`, `sndctrlbuf`, `use_registry`,
`fd`, and `domain` on the descriptor and answers from there, which is why they
work on a socket the kernel knows nothing about and why they never appear in
`socket:supports(options)`. `controlling_process` moves ownership, so the
descriptor dies with whoever holds it now rather than with the process that
opened it, and only the current holder may hand it on or write `meta`.
`rcvbuf` sizes a `Length = 0` receive: 8192 bytes by default, and in its
`{Reads, Size}` form up to `Reads` buffers from a *stream*, which is the only
shape OTP's `recv_check_full_maybe_done` continues. `rcvctrlbuf` sizes the
control buffer `recvmsg` offers the kernel. `domain` and `fd` are read-only
internal options: a write raises rather than returning an error, carrying the
numeric option `enc_sockopt` substituted for the name. A closed descriptor
answers `{error, closed}` for every one of them except `use_registry`, whose
reader is the one in that switch with no open check.

Setters and getters operate on the live descriptor, so buffer reads include
host normalization, `reuseport` and `v6only` change real bind behavior, and
accepted sockets inherit their listener's host options. Unsupported or
read-only setters return OTP's structured `invalid` error instead of reporting
a no-effect success. `shutdown` applies `read`, `write`, and `read_write`
half-closes synchronously to the live descriptor. Abortive
`{socket, linger}` closes suppress the split write half's implicit graceful
shutdown, so `{true, 0}` resets a connected peer. `accept`, `connect`, `send`,
`sendto`, `recv`, `recvfrom`, and datagram `recvmsg` / `recvmmsg` / `sendmsg`
implement the select-handle protocol needed by blocking, deadline, and `nowait`
calls in `socket.erl`. `recvmsg` returns OTP's `#{iov, ctrl, addr, flags}`
message map with each control message decoded to `#{level, type, data, value}`;
`recvmmsg` returns a list of those maps, one per datagram drained in the single
call. Enabling the
IPv6 receive-ancillary options makes the live datagram's traffic class, hop
limit, and packet info arrive in the `ctrl` list exactly as the pinned OTP host
delivers them, rather than being accepted and silently dropped. `sendmsg` is the
symmetric send path: it encodes the outbound `ctrl` list (IPv6 traffic class,
hop limit, and packet info, from either the `value` or `data` form) into cmsg on
the `sendmsg(2)` call, so a datagram carries its ancillary values on the wire.
An unknown atom protocol level returns `{invalid, {protocol, Level}}` and a
control message DREAM cannot encode returns `{invalid, {msg, ctrl, ...}}`,
matching OTP's two send-side validation shapes. Stream sends preserve
the unsent binary after a partial write and retry only after writability;
cancellation does not write abandoned data. Datagram sends remain atomic and
use the opaque continuation shape expected by `prim_socket:sendto/4`. A first
`sendto` on a fresh datagram socket lets the host choose its local address and
port without a separate bind, including OTP's distinction between that host
state and the descriptor's explicit `bound` state. Partial stream receives
preserve the bytes already read in the public result, and cancellation does not
consume later data. Accept readiness does not dequeue a connection before the
caller retries. Connect readiness leaves result verification to the caller's
`connect/1` finalizer. Accept, connect, stream and datagram send, stream receive,
and `recvfrom` registrations can be canceled without leaving a select
notification for the caller, while closing the socket sends the standard
`{Handle, closed}` abort. Owner exit retires the same readiness tasks silently.
Stream readers, stream writers, and listener acceptors, including Unix-domain
streams, use OTP's one-current
plus FIFO-waiters discipline. A queued operation cannot touch the descriptor or
deliver an already-observed readiness edge until the head completes, cancels,
or exits; promotion then wakes exactly one successor. Each class is bounded at
65,536 waiters and rejects further admission with `system_limit`. `socket:info/1`
counts the current operation plus its waiters, and close aborts every retained
handle without leaking registrations.
DREAM's Unix host produces select notifications; completion notifications are
the Windows IOCP contract and are not produced.

`socket:open/1,2` adopts a descriptor the caller already owns. The domain,
type, and protocol come from the descriptor itself, with the options map as the
fallback for a host that cannot report one; a domain or type neither source
supplies is `{error, {invalid, {options, domain | type, Opts}}}`, reported
before the descriptor is touched so a bad fd whose options name neither is
still an options error rather than `ebadf`. The default duplicates the descriptor
and owns only that duplicate. `#{dup => false}` retains a nonowning descriptor
ordinal in the same Slot authority. Retirement cancels its registrations without
closing the caller's descriptor. Each host syscall validates that ordinal;
closing the original makes subsequent I/O report `ebadf` rather than continuing
through a hidden duplicate. `{otp, fd}` reports the primary I/O descriptor,
including across owned stream state transitions, rather than a control-plane
duplicate. Closed metadata retains the adoption origin.
`{socket, domain}` and `{socket, acceptconn}`
complete the metadata triple alongside `{socket, type}` and
`{socket, protocol}`; both are read-only, and a write to `acceptconn` reaches
`setsockopt(2)` and reports its `enoprotoopt` exactly as OTP does.
On a local-domain descriptor, `{socket, protocol}` returns `{ok, default}`
when the host reports `SO_PROTOCOL` as zero. Pinned OTP
`prim_socket_nif.c::esock_getopt_sock_protocol` makes this distinction before
the Erlang protocol-name lookup; `socket:info/1` retains the descriptor's
numeric protocol field.

The IPv4 receive-ancillary controls (`recvtos`, `recvttl`, `pktinfo`,
`recvorigdstaddr`, `recvopts`, `retopts`) are enabled on the live descriptor,
so the traffic class, time to live, packet info, and original destination
address arrive in `recvmsg`'s `ctrl` list decoded to OTP's shapes: `tos` as its
service-class and DSCP map, `pktinfo` as `#{addr, ifindex, spec_dst}`, and
`origdstaddr` as a `sockaddr()`. `sendmsg` encodes the symmetric IPv4 side, so
a datagram can carry a per-message `tos`, `ttl`, or packet info without
changing the socket defaults; the outbound `tos` cmsg is the single byte
`IP_TOS` expects, not the option's `int`.

The IPv6 protocol toggles (`authhdr`, `dstopts`, `hopopts`, `recverr`,
`rthdr`, `router_alert`, `mtu`, `mtu_discover`, `addrform`) apply to the live
descriptor. Several are refused by an ordinary socket, and the refusal is the
host's: `dstopts` and `hopopts` need `CAP_NET_RAW` and report `eperm`,
`authhdr` and `router_alert` report `enoprotoopt`, `rthdr` reports `einval`,
and reading `mtu` on an unconnected socket reports `enotconn`, each matching
OTP on the same kernel. `mtu_discover` uses OTP's `want` / `dont` / `do` /
`probe` names, and `addrform` is write-only, as it is under OTP.

Native and structured `nif_setopt/5` values are parsed into source-free host
payloads before a yielding setter is admitted. The setter invokes the kernel
once under the live descriptor lock and retains its exact `ok` or errno reply
across destination allocation and root-inventory retries. OTP-local scalar,
controller, and registry options stage their result before changing the
descriptor; arbitrary metadata retains its separate rooted continuation.

`sendv`, `sendmmsg`, and the stream halves of `sendmsg` / `recvmsg` complete
the send and receive surface. `sendv` gathers an `erlang:iovec()` into one
send and reports the unsent tail as an I/O vector. `sendmmsg` checks the full
outer message list before projecting the first 1024 maps for one nonblocking
host call. A flat binary I/O vector is inspected only through the host element
limit. The private result is `ok` when every updated message is full, even if
the kernel accepts fewer messages than requested; short messages are returned
as `{ok, [{Index, Written}]}` for the OTP wrapper to slice. The admitted writer
and exact host result survive destination retries without another send.
Each resume validates at most 64 outer cells or projects one message. The
reused address, control, and binary projectors still perform synchronous work
proportional to that individual field, as on selected `sendmsg`.
On a connected stream `sendmsg` is a gather write that
also carries ancillary data, and a short write reports the byte tail exactly as
`send/4` does; `recvmsg` returns `#{iov, ctrl, flags}` with no `addr`, because a
stream's peer is fixed, and reports end of stream as `{error, closed}`. Both
share the stream's own send and receive queues, so a queued `send` and a queued
`sendmsg` cannot interleave on one descriptor. Malformed input raises what OTP
raises: a bad I/O vector is `error:{case_clause, {invalid, iov}}`, a
non-map `sendmmsg` address is `error:{invalid, {sockaddr, Addr}}`, an address
map with no `family` is `throw:{invalid, {sockaddr, family, Map}}`, and an
address map the host cannot use is `error:{case_clause, {invalid, addr}}`.

`socket:ioctl/2,3,4` is hosted natively. `gifconf` lists the host's interfaces,
`nread` reports readable bytes, `atmark` reports the out-of-band mark, and the
`gif*` requests read one interface's index, name, flags, addresses, MTU,
hardware address, device map, and transmit queue length. The `sif*` set
requests reach the kernel, so an unprivileged caller sees the host's `eperm`
rather than a fabricated success. `socket:supports(ioctl_requests)` and
`socket:supports(ioctl_flags)` report exactly the requests and interface flags
this platform implements, so a name the capability query reports has a working
call behind it; `sifnetmask` and `sifhwaddr` are absent because OTP's own NIF
never registers them either. A `sifflags` map naming an unknown flag, or giving
one a non-boolean value, returns `{error, {invalid, {ioctl_flag, _}}}`. That is
the error OTP's `enc_ioctl_flags` builds and then forwards to the NIF as if it
were a flag map, which segfaults OTP 29.0.5; DREAM returns that exact encoded
argument from the selected NIF without calling the flag-setting syscall.
Other malformed private arguments keep their ordinary rejection.

Host errors carry their own POSIX name. The errno-to-atom mapping is the full
platform table rather than a curated subset, matching `erl_errno_id`, so
`socket:ioctl(S, gifmtu, "nosuchif0")` reports `enodev` and `atmark` on a
datagram socket reports `enotty` instead of both collapsing onto `einval`.
Selected `prim_socket:nif_ioctl/2,3,4` reads numeric request codes from
OTP's public wrapper and its boot-time capability table. They retain only the
socket slot and copied host results, then build the reply in the caller. The
superseded selected public request parser and raw term encoders are removed.
The write arity reads bounded Flat or Hybrid maps under the lexical process
owner and sends only copied scalar and sockaddr bytes to the host. For
`sifflags`, it reads the current interface flags before validating the map,
matching OTP's host-error precedence. The old public `ioctl/4` callback and
its raw-term set path are deleted.

On Linux, the public message-flag list is encoded before every hosted stream
and datagram send or receive syscall. Named flags follow the live host mask,
nonnegative integer masks use OTP's escape hatch, unknown names return the
structured `invalid` result, and malformed lists raise the wrapper error. The
capability queries advertise those applied masks. The SCTP-only `notification`
flag reports false: the modern host opens SCTP descriptors through plain
`socket(2)` and never subscribes to association notifications, so it never has
one to report. (The classic `gen_sctp` host does subscribe, but it reads
`MSG_NOTIFICATION` off its own `recvmsg(2)` rather than through
`prim_socket`'s flag table.)

## Compatibility gaps

These are known differences from a standard build of the `mise.toml`-pinned
OTP. They are bugs to close under DREAM's standing compatibility bar, not
claims that the behavior is permanently out of scope.

### Classic inet behavior

- Ordinary classic TCP and UDP births return canonical Port handles accepted
  by OTP's `is_port/1` guards and `inet_db`. Their loaded wrappers and raw
  socket callbacks use the original scheduler for driver effects. Native Rust
  Resource adapters remain a separate typed boundary. This supported birth
  path does not complete direct `prim_inet:open/3,4`: the linked `tcp_inet`
  and `udp_inet` route now reuses the original descriptor for setup, connected
  commands, receives and options. Initial FDOPEN attaches an external TCP or
  UDP descriptor without acquiring ownership of it. Wrapper close, owner exit
  and automatic I/O termination leave the donor open and do not implicitly
  shut it down; explicit shutdown still affects the shared descriptor.
  Unconnected attachments retain OPEN until actual bind/connect/listen.
  Selected listen retains its opened Socket2 through the original option,
  bind and listen sequence before constructing the native listener view.
  Connected stream halves lend one descriptor/selection source. Its current
  owned or prebound disposition controls close and terminal I/O policy.
  Owned sources lend one direct reactor registration; prebound donors use
  independent event queues because their original owner may already have a
  reactor registration. Replacement prepares the donor selection before
  releasing the overwritten owned descriptor without closing it, as the
  pinned driver does. Endpoint queries inspect that current source.
  Each passive permit retains
  its admitted read selection and clears it before releasing the original
  receive slot, including refusal, cancellation and timeout.
  Connected TCP FDOPEN replacement preserves the original pending receive,
  timeout and event selection before reading the replacement; later receives
  use the current donor directly. IGNOREFD gates active and passive receive,
  and unignore wakes the same parked operation. Accepted replacement retains
  its supplied family/type for GETTYPE, including the unbound header form.
  The same SocketInner owns its current Open or connected input role, shared
  with the actual read half. Synchronous input and replacement take role
  before descriptor selection; SETOPTS may already hold option_callback,
  which neither path acquires after role. No guard crosses suspension.
  An Open replacement parks the original read wait without a syscall;
  restoring a connected role wakes only an already admitted wait after
  releasing its guards. Current status and fresh receive/shutdown admission
  consult that role rather than inferring it from the original allocation.
  Linked stream backing preparation selects its original driver's current
  role before constructing the Resource. The same socket stores either
  unregistered active intent or a registered delivery-row ID; registered
  mode remains owned by that row. OPEN/listener promotion and role-aware
  option/input completion consumers are not yet switched to that backing.
  The current-role input lender retains the original read-half loan and
  selected readiness across ready input, while leaving token selection,
  deadlines and delivery in the original Port operation bank. Its first
  descriptor attempt follows the original read-half handoff; preparation
  alone does not admit input. The operation-bank consumer remains unfinished.
  Post-timeout old-event buffering and accounting remain a separate
  compatibility obligation. Open, listener and datagram replacement
  transitions remain incomplete,
  together with UNRECV, address aliases, legacy interface/service controls,
  UDP disconnect and remaining variable option records. These must close through the original
  descriptor protocol, rather than a Resource-returning replacement.
- `gen_sctp` is hosted natively (see the supported surface above). The default
  selected composition has no direct `gen_sctp:controlling_process/2` provider row;
  the interpreter admits the current route through its shared UDP ownership transaction.
  The address-bearing options `sctp_primary_addr`, `sctp_set_peer_primary_addr`,
  `sctp_peer_addr_params`, `sctp_status`, and `sctp_get_peer_addr_info` match
  kernel and OTP binary layouts, and `connectx_init/3,4,5` provides multi-homed
  INIT via kernel `sctp_connectx`.
- `sctp_delayed_ack_time` is a capability difference in the additive direction.
  OTP compiles the option in only when its configure run finds
  `SCTP_DELAYED_ACK_TIME` declared in `<netinet/sctp.h>`; on a host whose
  lksctp headers omit it the pinned installation answers `{error, einval}` even
  though the running kernel supports the option. DREAM asks the kernel, so it
  answers. The `gen_sctp` differential compares the option whenever the oracle
  hosts it and records the build gap otherwise.
- `inet:info/1` omits OTP fields that describe the C port rather than the
  socket: port-allocation memory and the port command queues (`memory`,
  `input`, and `output`). DREAM does not invent resource equivalents for those
  figures.
- Pinned OTP's shared classic IPv4/IPv6 `inet:getopts(Socket, [multicast_if])`
  path returns bytes from an uninitialized output slot and is nondeterministic.
  DREAM does not fabricate that value or claim an exact differential for the
  named getter. Its canonical control reply uses the decoder's value word
  followed by the family word, within the original reply bound. Raw
  `IP_MULTICAST_IF` and `IPV6_MULTICAST_IF` reads are deterministic and cover
  actual descriptor state. The driver buffer defect is
  [noted for upstream](../process/upstream-issues.md#otp-inet-ipv6-multicast-if-read).
- Store-only option audit (classic inet `SoftOpts`). The kernel-backed options
  (`nodelay`, `keepalive`, `reuseaddr`, `linger`, `tos`/`ttl`/`tclass`,
  `keepcnt`/`keepidle`/`keepintvl`, `user_timeout`, `sndbuf`/`recbuf`,
  `priority`, `dontroute`, `broadcast`, `reuseport`, `ipv6_v6only`,
  `recvtos`/`recvttl`/`recvtclass`) reach the live descriptor through
  `inet_apply_kernel_opt`; the framing/delivery options (`mode`, `packet`,
  `packet_size`, `header`, `line_delimiter`, `deliver`) drive real behavior.
  `{deliver, port}` switches TCP data to `{S,{data,Payload}}`, bypasses HTTP
  term parsing as OTP does, and preserves the normal close/error/passive tags.
  UDP port delivery carries OTP's raw family/port/address prefix and applies
  the live `mode` and `header` payload shape. Open-time values and later
  `setopts` changes both take effect. The remaining
  accepted options are stored and round-tripped by `getopts` but have no effect,
  classified:
  - `buffer` (*faithful, not a gap*): OTP's `buffer` is the inet driver's
    userspace read-buffer size with no kernel syscall; DREAM reads into Tokio's
    buffers and round-trips the value, matching OTP's observable behavior.
  - `delay_send`: a driver-local send-batching hint; no kernel syscall in OTP
    either and no correctness divergence. Faithful application against a Tokio
    stream has no clean equivalent (sub-follow-on, low value).
  - `high_watermark` / `low_watermark`: the values round-trip through
    `getopts`, are inherited by accepted sockets, and drive classic busy-port
    send-queue backpressure. When pending send bytes reach `high_watermark`,
    the driver enters busy state, setting `INET_F_BUSY` (`0x0080`) in
    `prim_inet:getstatus/1` and delaying subsequent synchronous writes until
    drained back to `low_watermark`. Birth-option and `setopts` watermarks are
    clamped to maintain `low_watermark <= high_watermark`.
  Every other classic `setopts` name round-trips through `getopts`, including
  the driver-local `low_msgq_watermark`, `high_msgq_watermark`, `read_packets`,
  `read_ahead`, `user_timeout`, `debug`, and `nopush`.
  `getopts` answers a different *set* of names per descriptor kind, matching the
  driver: the send-queue watermarks, `send_timeout`, `send_timeout_close`,
  `delay_send`, `show_econnreset`, `read_ahead`, `user_timeout`, and `nopush`
  are omitted on a datagram descriptor, and `read_packets` on a stream one.
  `non_block_send` always reads back `false` whatever was set, which is OTP's
  own behaviour on the classic driver.
  The modern `socket` host is already apply-or-reject (unsupported setopts return
  OTP's structured `invalid`).

### Resolution and host integration

- The classic forward resolver uses `tokio::net::lookup_host`, which can
  collapse duplicate addresses that OTP returns once per socket type.
- The exported `inet:getaddrs_tm/3` validates address tuples and visible
  string names under the selected call root. Its timer is opaque to the
  resolver host, which returns ordered IP identities; the resumed process
  builds `{ok, [ip_address()]}` under its term owner.
- Exported `inet:getaddr_tm/3` shares that lexical and resolver owner, then
  returns the first address in host order as `{ok, ip_address()}`. It carries
  the same opaque timer and error distinctions as the list form.
- Public `inet:getaddr/2` and `inet:getaddrs/2` call the same selected lexical
  and resolver transaction with the implicit infinite timeout.
- Classic reverse lookup covers hosts-file entries and the loopback self-entry,
  in that order, but does not perform a general PTR query. Hosts-file reads are
  deliberately uncached for per-call freshness and run on the bounded blocking
  trap pool. A valid address with only a remote PTR record can therefore return
  `nxdomain` on DREAM.
- Timer-bearing classic resolution calls do not apply the supplied BEAM
  deadline to the host lookup. The selected direct public
  `inet:gethostbyaddr/2` entry also does not arm and stop the timer that OTP's
  public wrapper uses; that wrapper still depends on an unavailable selected
  `erlang:start_timer/3` producer.
- `net:getifaddrs(Extra)` ignores the Linux network-namespace selector accepted
  by OTP. The native interface and service implementations are POSIX-oriented.
  A FreeBSD cross-check currently stops in `getifaddrs` and `prim_net` because
  those modules use Linux errno accessors, `AF_PACKET` address layouts, and
  Linux interface flags. Android reaches the same modules but lacks the glibc
  errno accessor and several packet-class constants. Those hosts need
  target-specific implementations before the crate as a whole is portable
  beyond Linux.

### Modern `socket`

- `socket:info/0` has OTP's map and counter shapes, the host I/O-vector limit,
  and exact per-VM counts for DREAM's supported domains, types, and protocols.
  Pinned OTP 29.0.5 mistakenly accounts AF_LOCAL descriptors under
  `num_dinet6` while leaving `num_dlocal` unchanged; DREAM preserves that
  observable placement and records the upstream issue rather than silently
  correcting it.
  The `debug`, `socket_debug`, `eei`, and `iow` fields remain false: these are
  the emulator-wide esock toggles, and DREAM emits no esock trace and sends no
  inform-on-wrap counter messages. Their per-socket namesakes at the `otp`
  option level are stored and read back faithfully; they simply drive nothing,
  which is the same additive shape. `use_registry` reports the
  per-VM default changed by `socket:use_registry/1`. The public
  `load_nif_result` remains `{error, {load, not_supported}}`, truthfully
  describing DREAM's native host instead of pretending that OTP's C NIF was
  loaded. `socket:info/1` works for live DREAM sockets, including successful
  byte, packet, and accept counters. `socket:info/1` on a *closed* handle also
  returns OTP's closed-state map (`owner => undefined`, read/write states ending
  in `[closing, closed]`, the frozen counters): close retains a lightweight
  snapshot held out of the live registry, so every other operation still sees the
  handle as closed and the `socket:info/0` live-descriptor counts are unaffected.
  OTP keeps that metadata until the `{'$socket', Ref}` term is garbage-collected;
  DREAM's ref-keyed registry has no term-GC hook, so the snapshot is retained
  until the VM registry is dropped. Controller exit also retains this identity,
  because another process may still hold the reference and observe `closed`.
  These snapshots retain scalar metadata and counters, not descriptors or
  resource metadata. The missing reference-GC hook prolongs internal retention.
  Selected-state flags
  and failure/partial-I/O counter details are not yet claimed to match under
  concurrent operations.
- `prim_socket:open/4` validates the requested protocol through the host socket
  call, including named, numeric, and default protocols. Its option map is
  partially applied: `use_registry` selects registry participation and is
  inherited by accepted sockets, while `debug` is recorded on the descriptor
  and read back by `getopt(S, {otp, debug})` without producing any trace.
- `setopt` and `getopt` host every option in the kernel option table plus the
  structured handlers listed beside it, and capability queries are derived from
  the same two lists rather than restated. Capability queries follow that
  target-specific availability. Packet-lifetime
  options use the live descriptor, including the IPv6 `default` value and
  OTP's validation boundary. Modern IPv4 TOS preserves the pinned socket
  codec's five-bit precedence shift and DSCP-based named constants, including
  numeric precedence readback when no named constant matches. IPv4 TOS accepts
  OTP's native integer, legacy map/atom, and DSCP atom forms; reads return
  the live value's native, legacy,
  and DSCP views. As in OTP, Windows excludes only the top-level atom shorthand;
  native integers and structured legacy maps remain valid there. IPv6 `tclass`
  is an integer written and read on the live descriptor; despite `socket.erl`'s
  type doc naming a boolean, the NIF encodes it through `esock_setopt_int_opt`
  ([noted for upstream](../process/upstream-issues.md#otp-socket-ipv6-tclass-doc-type)).
  IPv6 multicast hops and interface reads return the live value; membership
  joins reach `IPV6_ADD_MEMBERSHIP` / `IPV6_DROP_MEMBERSHIP`, and the set-only
  membership options report OTP's `invalid` socket-option error on a `getopt`.
  The IPv6 receive-ancillary enables (`recvtclass`, `recvhoplimit`, `hoplimit`,
  `recvpktinfo`, `flowinfo`) are live boolean setopts backed by a real delivery
  path: `recvmsg` returns their control messages in OTP's `#{level, type, data,
  value}` shape (see below). As in OTP, a host that rejects an enable surfaces
  its errno unchanged (`hoplimit` is not settable on Linux and returns
  `{error, enoprotoopt}`), and a non-atom value is `{invalid, value}`. Option
  dispatch borrows level and name atoms from the input term, so
  ordinary `setopt` and `getopt` calls do not allocate temporary Rust strings.
  An option OTP knows and DREAM does not returns the structured `invalid`
  socket-option error, and the capability queries say so.
  A binary value for a string option truncates at the first NUL inside the
  binary's own bytes; the pinned OTP scans past the binary instead, so its
  answer for the same value is not stable, which is recorded in the
  [upstream issue register](../process/upstream-issues.md#otp-esock-setopt-str-opt-binary-overread).
  The selected IPv4 `multicast_if` producer projects `any`, `loopback`,
  `broadcast`, or a four-byte address tuple into the kernel's `in_addr`
  payload. Its getter builds the returned address tuple in the destination
  heap. Both syscalls use the same Slot primary descriptor under its state
  lock, including nonowning adopted descriptors.
  On Linux, selected IPv4 membership and source-membership setters project
  the required `multiaddr`, `interface`, and (for source operations)
  `sourceaddr` fields through the same source-free address shapes. Extra map
  fields remain accepted. The audited raw option seam constructs the host
  `ip_mreq` or `ip_mreq_source` payload; getters retain OTP's set-only refusal.
  The selected `msfilter` setter accepts OTP's `null` request or the required
  address, mode, and proper source-list map. The list is visited through the
  exact lexical map owner, and only validated address bytes are retained.
  Fallible scratch construction produces the initialized Linux variable-size
  filter ABI; `null` reaches the syscall as a null pointer with zero length.
  The selected Linux `pktoptions` getter reads the Slot's primary descriptor
  using its configured receive-control buffer size. Checked byte decoding
  follows host control-message order and retains each raw payload. Known
  ancillary types add OTP's decoded value, including TOS, packet information,
  destination addresses, timestamps, and extended errors; unknown types retain
  their numeric identity and raw data. Result maps and binaries are built only
  in the destination heap after releasing the Slot state lock. The option
  remains read-only, and host failures retain their errno.
- Stream receive failures now report OTP's specific reason: an orderly peer
  shutdown is `{error, closed}`, while a read error carries the mapped errno
  (`econnreset`, `etimedout`, ...), and a `Length > 0` receive that got some
  bytes before the terminal condition reports the partial-data shape
  `{error, {Reason, Data}}` (`try_read_now` / `recv_terminal`, mirroring
  `unix_socket_syncio.c` `recv_check_result` / `socket.erl` `recv_error/2`).
  Two residuals remain: a `Length > 0` receive that reads a partial chunk,
  would-blocks, then reads more bytes and hits an errno in a *single*
  subsequent NIF call can report the errno for that call's own bytes but wrap
  the earlier would-block chunk one level deeper than OTP: a bounded edge of
  an already-pathological interleaving.
  The IPv4 memberships and source filters reach `IP_ADD_MEMBERSHIP`,
  `IP_DROP_MEMBERSHIP`, `IP_ADD_SOURCE_MEMBERSHIP`,
  `IP_DROP_SOURCE_MEMBERSHIP`, `IP_BLOCK_SOURCE`, `IP_UNBLOCK_SOURCE`,
  `IP_MSFILTER`, and `IP_MULTICAST_IF` on the live descriptor, so a request
  the host refuses reports its errno rather than a structured error, and a
  value that does not decode reports the structured error before any syscall.
  The modern `{sctp, ...}` option level is hosted with table-driven plain options
  (`nodelay`, `autoclose`, `disable_fragments`, `i_want_mapped_v4_addr`, `maxseg`)
  and structured option codecs (`initmsg`, `events`, `adaptation_layer`,
  `default_send_param`, `associnfo`, `status`, `get_assoc_stats`,
  `get_peer_addr_info`, `primary_addr`, `set_peer_primary_addr`), matching OTP
  29.0.5 behavior across live SCTP, closed, and non-SCTP descriptors.
  `socket:supports(options, sctp)` advertises the complete 32-option set with
  exact parity, matching OTP's 16 supported and 16 unsupported options (accounting
  for the `rtoinfo` numeric-0 collision and deduplicating `peer_addr_params`).
  `socket:supports(options)` also omits the names the pinned OTP itself reports as
  unsupported, so its list is shorter than OTP's while agreeing exactly on the set
  both report as supported.
- A well-formed `sockaddr()` naming `unspec` or an integer native family
  reaches the host as a raw `struct sockaddr` on OTP, which then reports the
  syscall's result. DREAM models neither family and answers
  `{error, {invalid, {sockaddr, Map}}}` where the pinned OTP answers
  `{error, einval}`. Their *key* validation matches, because that runs first.
  `socket:connect/2,3` on a map whose address value is malformed is the
  mirror-image case: DREAM reports the structured error and OTP reports
  `einval`, there because `nif_connect` connects with the address a failed
  decode left behind. That one is an upstream defect DREAM deliberately does
  not reproduce, recorded in the
  [upstream issue register](../process/upstream-issues.md#otp-nif-connect-sockaddr-decode-fallthrough)
  and [footguns](../process/upstream-footguns.md).
- `prim_socket:setopt_native/3` and `getopt_native/3` use the selected private
  option producers and the same Slot primary descriptor as ordinary options.
  Setters accept a binary, C integer, or boolean. Getters accept an integer
  buffer size, a seeded binary, or the `integer` and `boolean` codecs. Input
  bytes are copied through the lexical projection; returned bytes move into
  destination-owned binary construction after the host syscall. Buffer
  reservation is fallible, and native invalid-value results retain OTP's
  distinct setter and getter shapes.
- `prim_socket:bind/3`, `peeloff/2`, `socknames/2`, and `peernames/2` (and their
  private NIF counterparts `nif_bind/3`, `nif_peeloff/2`, `nif_socknames/2`, and
  `nif_peernames/2`) are intercepted and implemented directly over platform SCTP
  socket options (`SCTP_SOCKOPT_BINDX_ADD`/`REM`, `SCTP_SOCKOPT_PEELOFF`,
  `SCTP_GET_LOCAL_ADDRS`, and `SCTP_GET_PEER_ADDRS`). With OTP's SCTP provider
  compiled in, they match its contract, parameter validation, and error shapes
  across live SCTP, closed, and non-SCTP descriptors:
  `{error, enoprotoopt}` for `bind/3` on TCP/UDP, `error:badarg` for
  `peeloff/2` on non-SCTP descriptors, `{error, closed}` on closed SCTP sockets,
  `{error, enotsup}` for multihoming name queries on non-SCTP sockets, and
  `{error, ebadf}` on closed sockets. Without that provider, OTP compiles these
  NIF bodies into `notsup` stubs even on TCP and closed descriptors. Their TCP
  helper differential visibly excludes only a missing compiled provider; it
  still runs if the kernel cannot open SCTP. Native socket options and malformed
  arguments rejected by the Erlang wrapper or address encoder always compare.
- `recvmsg`, `recvmmsg`, and `sendmsg` are implemented for datagram sockets,
  including the IPv6 ancillary-control delivery and encoding above, the `#{iov,
  ctrl, addr, flags}` message map, and the same select-handle protocol as
  `recvfrom` / `sendto`. `recvmmsg/6` collects up to `VLen` ready datagrams in
  one call and returns OTP's list of per-message maps, each carrying its own
  decoded ancillary and truncation flags. One actual nonblocking kernel
  `recvmmsg(2)` vector preserves flag semantics such as `peek`; the same
  selected read FIFO and `recvmsg` readability registration retain the batch
  through result admission. `sendmsg` encodes the IPv6 `ctrl` subset (traffic
  class, hop limit, packet info); IP-level send ancillary is a separate lane, so
  a `ctrl` entry DREAM cannot encode returns the `{invalid, {msg, ctrl, ...}}`
  error rather than reaching the wire. A control buffer too small for the
  ancillary data is a truncated success carrying the `ctrunc` flag, as it is on
  OTP, and not `{error, enobufs}`; `received_control_header` walks the raw
  `cmsghdr` prefix and recovers the control messages that fit before the cut,
  matching OTP.
  The selected `prim_socket:nif_sendmsg/5` producer checks the exact socket
  resource, reference, message-map shape, and C-integer flags before the
  descriptor state and writer FIFO. Address, binary IOV prefix, and control
  messages are projected only for the active writer. Control DATA accepts
  iodata, C integers, and booleans; typed VALUE follows the linked OTP send
  decoders rather than reversing receive-only ancillary codecs. Initialized
  control storage is checked against the socket's configured write capacity.
  Stream IOV tails return `{iov, Written}` to OTP for immediate continuation;
  partial writes and backpressure retain only the existing readiness reference.
  Payload, message maps, and retry data remain with the OTP wrapper. Numeric
  ancillary identities reach the kernel without a fabricated symbolic codec.
  Selected stream `socket:sendv` reaches OTP's private `nif_sendv/3` leaf.
  Each invocation inspects at most the host IOV limit, writes that prefix
  through `writev(2)`, and returns OTP's `ok`, `select`, `{select, Written}`,
  or `{iov, Written}` result to the OTP wrapper. Its writer reference shares
  the existing FIFO, cancellation, and close retirement with `nif_send/4`.
  `socket:sendfile/5` is implemented and advertised for both deadline and
  `nowait` callers. Backpressure returns OTP's `{select, BytesSent}` result,
  retains the duplicated input descriptor for `prim_socket:sendfile/4`, and
  uses the shared write-readiness registry for continuation, cancellation,
  close, and owner-exit cleanup. Start retains the actual file resource and
  reserves the existing socket writer before the scheduler submits duplication
  to the bounded dirty-I/O pool. Completion validates the exact current
  registration and select key before retaining the duplicate on the socket.
  Late worker results retire their descriptor without reviving a cancelled
  writer. Completed byte counts remain in a destination-owned resume recipe
  across terminal capacity retries; the file range is not sent again.
  The same descriptor path supports connected
  IP and Unix-domain streams. These operations succeed in applicable
  configurations of standard OTP.

## Default-off candidates

Private features, neither forwarded through the facade, retain unresolved
measurement work:

- `getopts-requested-kernel` limits `inet:getopts` kernel snapshots to requested
  options. Semantic tests and raw/all-field controls remain required.
- `socket-exit-bench` enables the owning socket-exit component workload.
  The [lookup experiment](../perf/experiments/inet-socket-exit-associations-2026-10-15.md)
  owns the related candidate.

Neither candidate has an accepted stop condition. Qualification must settle
that decision before selecting a production policy.

## Unsafe code

The workspace denies unsafe code by default. This crate grants
module-scoped exceptions in these files:

- `raw_sockopt.rs` for arbitrary-payload `setsockopt(2)` and `getsockopt(2)`,
  encoded `sendto(2)` destinations, initialized `sendmsg(2)` headers, and
  one bounded `sendfile(2)` syscall using the locked socket's descriptor
  ordinal and the admitted file duplicate. The output ordinal is never
  converted into a borrowed descriptor or a new descriptor owner.
  The message seam accepts only source-free byte vectors, encoded address
  storage, and scalar control identities. It uses the platform control-header
  length and alignment, checks the configured write-control capacity, and
  initializes padding independently of Rust structure padding.
  Borrowed-descriptor entry points and nonowning ordinal overloads share the
  syscall implementation; the kernel validates ordinals without a fabricated
  Rust descriptor lifetime;
- `socket_descriptor.rs` for descriptor adoption, original-ordinal metadata,
  nonowning descriptor syscalls, and owned epoll/kqueue readiness registrations.
  Safe descriptor wrappers require an ownership or borrow lifetime that an
  Erlang integer does not provide. Only fresh duplicate, accepted, and event
  queue descriptors become Rust owners; a nodup Slot never owns the caller fd;
- `getifaddrs.rs` for walking the host `getifaddrs(3)` list;
- `net_nif.rs` for the POSIX resolver, service, and interface APIs required by
  `prim_net`;
- `socket_ioctl.rs` for `ioctl(2)` device control and the `struct ifreq` /
  `struct ifconf` layouts `socket:ioctl/2,3,4` reads and writes. Borrowed and
  nonowning ordinal entry points share the same audited syscall implementation;
- `sctp_sys.rs` for the `sendmsg(2)` / `recvmsg(2)` control-message traffic and
  the `IPPROTO_SCTP` option structures `gen_sctp` runs on, which neither
  `socket2` nor `nix` models.

Each module documents its pointer and lifetime contract. Keep additions inside
these audited seams and follow ADR 0021's necessary-FFI rules.

## Dependencies

- `dreamvm-term` and `erly-symbols` provide BEAM values and identities.
- `dreamvm-error`, `dreamvm-bif-macro`, and `dreamvm-bif-traits` provide native
  dispatch and error contracts.
- `dreamvm-resources` provides typed resources, owner attribution, active
  socket delivery, and trap cancellation guards.
- Tokio drives asynchronous socket work; `socket2` exposes host socket options;
  `libc` is confined to the necessary FFI modules above.

No foundation crate depends on this crate. Scheduler and interpreter code may
consume its registries, delivery predicates, and trap helpers at higher layers.

## Verification

Use affected crate tests for socket behavior and the repository gate for an
integrated candidate:

```bash
cargo test -p dreamvm-bif-inet
just gate
```

Behavior that must match OTP needs a real differential through the CLI test
suite. Current coverage includes address parsing, DNS codecs and resolver
configuration, hostname lookup, socket options and statistics, packet framing,
HTTP active mode, controlling-process mailbox transfer, modern `socket`
operations and live metadata, pathname and Linux abstract Unix-domain streams
and datagrams, the classic active-mode ladder, the full classic option sweep,
modern select/nowait behavior, and `net`
operations. The controlling-process evidence pins the pre-cutoff buffered
prefix, unrelated-message retention, the post-cutoff suffix and future owner,
active `true`, `once`, and counted modes, TCP closed latching, queued SCTP tuple
forwarding under UDP grammar, cross-protocol calls, dead-target partial
effects, and wrapper-owned error frames. Relevant test files live under
`crates/dreamvm-cli/tests/` with
`dream_inet_*`,
`dream_socket_*`, and `dream_net_*` names.

These are direct pinned-OTP oracles even though they do not live in a
crate-local `tests/oracles/` directory. Each differential runs the same BEAM
driver through OTP and DREAM on the same host and compares the observable
result. That placement is deliberate: socket descriptors, selected ports,
interface tables, kernel option normalization, and readiness transitions
cannot be represented honestly by one portable frozen output. Deterministic
sub-surfaces also pin stable OTP baseline values inside their differential
tests. `just preflight` requires the pinned OTP installation before running
the normal, non-ignored CLI test binaries, so required coverage does not
silently shrink when the reference runtime is absent.

When adding an operation:

1. Check the pinned OTP source and confirm the public and internal call path.
2. Add a failing differential that exercises a real OTP success or error
   shape.
3. Put wait-bearing work behind trap/resume or the select protocol.
4. Verify owner attribution, VM isolation, close behavior, and off-slot tests.
5. Update this document if the supported boundary or a known gap changes.

The private `nif_recvfrom/4` leaf receives one message and source address
through the ordinary read FIFO. It shares `pending_recv`, cancellation, and
readiness with `nif_recv/4`, rather than retaining a second receive registry.
Length zero uses the descriptor receive-buffer size and ignores its stream
read-count setting. Host bytes and initialized address facts survive
destination-build retries in a yielding result holder, so a consumed message
is never read again. Poll requests cannot overtake another reader; selected
requests and `select_read` retain only the canonical readiness reference.

The private `nif_recvmsg/5` leaf and message-oriented `nif_recv/4` use that
same receive engine, read reservation, and consumed-result holder. Message
results retain initialized ancillary bytes and returned flags, omit `addr`
when the kernel reports no source address, and build a singleton binary IOV.
The Linux ancillary value codec is shared with packet-option replies.
Received SCM_RIGHTS descriptors remain move-only host owners while a result
is retried or canceled. They transfer as the descriptors encoded in control
DATA only after the destination result is accepted; abandoning the holder
closes them. All receive scratch and descriptor tracking capacity is reserved
before the consuming syscall.

## Classic file transfer writer

The file provider qualifies classic inet resources through the current VM's
registries. Live listeners and datagram sockets retain their typed owner
checks before refusing transfer, and closed allocations retain their own
typed provenance. Canonical listeners share SocketState with connected Ports,
so sendfile admission checks the actual current role after owner and range
validation. A listener returns `enotconn` without parking on its disabled
writer. The connected capability uses the existing socket state and write-half
mutex. It introduces no descriptor registry or writer queue.
The transfer bypasses packet framing, applies the existing send timeout and
`send_timeout_close`, and uses the ordinary write terminal. Canonical socket closure wakes every
writer and worker wait. Classic sendfile keeps its reply byte prefix separate
from ordinary send statistics, matching `inet_drv` native sendfile accounting.
File reads use the caller's retained canonical blocking accounting and credit;
socket writes use the original Tokio half's readiness implementation.

Classic Unix-domain datagram `inet:setopts/2` preserves the driver's IP-level
error propagation: `tos`, `ttl`, `recvtos` and `recvttl` return `einval`.
Multicast TTL and loop writes remain accepted without a Unix IP state change,
as the pinned driver suppresses their kernel failures. Multicast interface
and membership retain their existing family validation.

Selected TCP command accounting retains the original unframed payload length
through host-trap admission. On first accepted execution it adds the pinned
OTP local-reference command envelope before waiting for the writer, so later
host errors and timeout cancellation do not replay or erase the accepted
command. Network packet prefixes and successful wire-byte statistics are
separate quantities. Active `deliver=port` readers count the emitted packet
body before mailbox enqueue; term delivery adds no driver input bytes, matching
OTP `io.c` and `inet_drv.c`. Passive TCP port delivery counts only a completed
body, including a body recovered from the existing receive buffer. Active UDP
port delivery includes its actual peer-address prefix; passive term replies
add no driver input bytes. A valid listener send counts its accepted command
before the driver returns `enotconn`. Cancellation before first poll counts
nothing. UDP accepted-command accounting remains incomplete for generally
encodable options rejected by the ancillary driver, so ordinary classic birth
activation still requires that command boundary.

Canonical classic info snapshots read current ownership, the same activity
source's callback counters and the full-width TCP output remainder. They do
not substitute getstat's reply-width counters. Listener and UDP output paths
have no driver enqueue, so their queue value is structurally zero. Pending
table seats never supply public info.

### Canonical classic operand projection

Classic provider inputs retain their original Port or Resource identity through
qualification. The current VM's derived weak locator resolves only the same
canonical backing. Resource aliases to a classic backing also require that
current locator and exact allocation identity; an activity source alone does
not authorize a foreign VM's resource. A weak miss consults the original
canonical live index. An absent port selects the called wrapper's closed
result, while an unfamiliar live linked port keeps its genuine backend.

Controlling-process quiescence and pause retain the original delivery identity
and registry domain. Mailbox Port matching qualifies that domain before wire
equality. Resource matching keeps its allocation identity. Active rearming and
passive notices obtain the original Port from the same immutable activity
source. Lower close providers decline Port inputs; the original scheduler
request owns canonical table close and its result publication.

### Canonical UDP byte command

Canonical Port sends use the loaded `gen_udp` and family wrappers, so
`prim_inet` retains the socket-option encoder and the original reference
protocol. The lower dormant callback owns the one original command byte
vector and the same datagram resource. It borrows reference bytes for the
upper VM-qualified ETF decoder; it creates no alternate identity parser.

Driver payload preparation preserves that vector on storage refusal. Unknown
encoded ancillary tags and excess controls remain accepted driver errors.
The first admitted callback counts the complete original byte vector once,
including its actual encoded reference. Host errors do not undo this count.
Malformed caller encoding selects canonical port failure, while ordinary
results retain the exact reference for the original caller's admitted
`inet_reply` notice. Native Resource providers retain their existing path.

The lower source is inactive until canonical table command admission,
original-caller notice admission, port-data registration, and fatal-close
settlement join. Its Linux ancillary syscall reuses the current safe host
control surface; other hosts retain the existing unsupported-control boundary.

The safe IPv4 ancillary adapter checks the original signed TOS value before
converting it to the host API's byte. Values outside the byte range return
`einval` rather than wrapping into another successful datagram. Pinned OTP's
`inet_drv.c::compile_ancillary_data` supplies the full original integer to
`sendmsg`; the original admitted command accounting and reply remain unchanged.

Output-empty subscriptions are preadmitted associations in the existing
SocketStats history. The snapshot and duplicate insertion share its scalar
lock; zero transfers original notices out before queue publication and wake
callbacks. Accepted ordinary output and cancellation use the same exact
remainder transition; native sendfile stays outside that quantity. The first
subscriber stays first and later subscribers retain the driver's insertion
order. Zero-snapshot unused credits leave the loan for cancellation.

Classic birth backend metadata is derived from the same resource's immutable
local address family. TCP and UDP select their genuine inet, inet6, or local
wrapper module before publication loans. This value initializes the canonical
port-data slot used by `inet_db`; it is not a separate provider membership or
a cached override of subsequent `port_set_data` writes.

Canonical classic INET_REQ_SUBSCRIBE uses the loaded prim_inet encoder and
the original direct-port request. Reply and duplicate association capacity
precede trap admission. The one-shot completion captures queue quantity and
subscriber insertion together; its saved byte reply survives destination
refusal without replay. Queue-zero notices retain the original caller and
Port in the existing socket notice queue. Native sendfile is not ordinary
queued output.

Raw UDP caller framing follows inet_drv init_caller: an unsigned 16-bit tag
length may be zero; a truncated prefix fails the driver. The tag is arbitrary
ETF, retained as the original selected recipe in the existing reply notice.
Invalid ETF suppresses the reply after the accepted callback rather than
failing the port. This dormant callback still awaits its upper command and
Port-home fatal-close join.

The direct prim_inet:getopts query uses the same rooted option snapshot as
inet:getopts. Its Port guard retains the primitive function-clause origin,
and closed Ports validate option syntax before returning driver einval.
This supplies the loaded close wrapper's linger query; its subscription
control uses the separate original one-shot completion described above.

Canonical classic raw TCP commands retain the original caller envelope and
same-resource packet and timeout inputs before callback admission. The shared
caller-tag decoder and notice route serve both TCP and UDP. The existing TCP
writer accounts the original command envelope and framed payload separately;
response build refusal never repeats an accepted write. Send timeout closure
retains OTP's distinction between descriptor close and active port exit, with
closed delivery ordered before canonical port retirement.

Raw classic GETOPTS, GETSTAT, NAME and PEER preparation reads the exact
canonical Live row's backing through its original Home. Query replies retain
their wire bytes and original callback activity through destination refusal;
activity publication and retirement occur after table loans end. GETOPTS
reuses the typed socket snapshot, including active mode, packet encoding,
linger and host options, rather than the unopened driver placeholder state.

Classic raw SETOPTS retains parsed wire records and callback activity on the
same Home operation. Numeric-active records preadmit their passive notices
before mutation; execution reuses the original reader and resource option
paths. Connected TCP, listener and datagram Home callbacks retain the exact
canonical typed allocation through preparation and execution, including
after controlling-process transfer. Stream kernel, soft, active and
multicast records consume that same typed backing. Active-mode observation,
arming, reader wakeup and notices use the same captured delivery registry as
original Home preparation. They do not repeat executing-provider TLS lookup.
Resource-facing setters still perform their original route qualification. A
malformed suffix preserves the accepted prefix and its driver reply.
Canonical wrapper activation requires complete wire-value representation and
host option coverage at this consumer boundary.

The original mode, delivery, active and packet sources retain raw driver
words. Typed option producers keep their ordinary encodings. Readers derive
their behavior from those same words, and raw GETOPTS preserves their bits.
An unrecognized packet word rejects the first nonempty frame through the
existing packet-error path; it does not become unframed input. Active-multi
query counts use the driver's signed two-byte encoding.

Raw local option updates preserve the driver's signed clamps and socket-family
rules. TCP watermarks normalize their paired field; message-queue watermarks
use native driver width and clamp query output to INT_MAX. UDP ignores stream
fields and bounds its implicit receive buffer at the theoretical MTU. Stream
multicast options use the original descriptor and existing audited option
helpers, with the driver's family validation and host-error disposition.

Raw classic SHUTDOWN preparation qualifies the original canonical connected
resource before request-length validation, admits callback reply and profile
activity before the host syscall, and preserves the immediate driver WR flag
law on syscall error. Pending ordinary output retains one original weak socket
source and preadmitted failure notice in the same scalar history. The zero
transition withdraws that source before releasing the history loan, executes
output-empty notices before its deferred syscall, and preserves Write precedence
across repeated pending shutdown requests. Driver failures use their immutable
Port Home even after controlling-process death. Active error and closed notices
precede canonical driver exit; passive descriptor-only failure retains its
canonical Live seat and first-operation delayed errors. Accepted writer replies
are preserved. Native sendfile does not contribute to this ordinary queue.
This follows OTP inet_drv.c's TCP_REQ_SHUTDOWN, tcp_shutdown_async and
tcp_shutdown_error paths; the deferred path does not remap EPIPE to reset.

Canonical TCP command admission now moves the original owned command through
its existing dormant worker latch. The Home callback admits the original
writer-mutex position and at most one nonblocking write, retaining the same
payload, pending-send identity and mutex receipt for continuation. An empty
driver queue can acknowledge acceptance before physical drain. A later busy
reply can leave the same worker at the low watermark without releasing its
serialization position. Native Resource sends retain physical-completion
semantics. Deferred empty-output effects retire independently of selected
waker destruction under the existing first-incident containment discipline.

Classic Port busy admission now reads the original send-history state before
flattening command data. Its drain future arms the same output-cohort and
close notifications before checking the durable busy state. Queue admission
samples the original shared high watermark; actual drain samples its current
low watermark. A high-watermark append with zero send timeout returns timeout
without setting busy or attempting a physical write. Native Resource sends
continue to wait for physical completion.

The original output-reply control now qualifies immediate empty-queue
acknowledgement, explicit zero-timeout reply, busy-before-malformed-nosuspend
refusal and ordered retained tails. Ordinary command controls retain a
separately admitted busy reply while a fourth command is suspended; trapped
exit recovery revisits the same call instruction, and caller kill retires
that unsent command. The separate original CONNECT differential now matches
both readiness arms and its full donor cleanup. Its current-role callback
can report logical ok while peername still reports enotconn, as OTP does.

FDOPEN's distinction between driver state BUSY and the Port busy flag remains
unqualified by these real-socket admission laws. The original full
role/token/timer/output boundary remains open.

Ordinary output cancellation can revoke the current cohort under the same
SocketStats history that admits its pending-byte total. A prepared clear
retains the exact original cohort and refuses a later replacement before
mutating totals, selection or notices. Each original send
retains that cohort, and its synchronous write attempt takes the history loan
before the current role and selection loans. Revocation therefore fences
already-ready I/O, clears the original total, and wakes both readiness and
writer-mutex waiters without closing or taking the reusable half. Stale write
completion and Drop cannot debit a replacement cohort or retire its selection
and notices. Post-mutex preflight uses that same loan, so an old waiter cannot
consume the replacement cohort's delayed terminal error. Empty-output notices retire once; a deferred shutdown remains in
its original history, as tcp_clear_output does not execute tcp_shutdown_async.
The original CONNECT completion retains this disposition through its existing
result FIFO. Callback-time withdrawal affects the then-current event; the
parked writer returns only when original publication settles and contained
retirement applies its disposition. The original old-output-ready CONNECT
differential now qualifies this callback and cleanup boundary, while shared
alarm interactions and the complete timeout/current-role protocol remain open.

Successful raw TCP SETOPTS returns its original final callback trigger to the
Home owner. Buffered delivery and a physical input attempt remain distinct;
the same Port operation bank retains their progress before exposing the
control reply. Both use the original input lender and framing publication,
including a pending active publication's buffer custody. Packet-only changes
do not read the descriptor merely to drain complete retained frames. Passive
to Once settles buffered delivery and budget exhaustion before its reply.
The rejected option loop keeps its prefix but authors no successful trigger.
This qualifies that callback boundary, not Connecting or the remaining
FDOPEN role transitions.

Raw classic option callbacks retain the original signed driver words for
mode, delivery, active, packet, exit-on-close and send-timeout-close in
the existing socket sources. Reader and writer policies derive boolean
receipts without normalizing the raw GETOPTS reply. Message-queue limits
use the native driver size width and the pinned getter's INT_MAX clamp.

Canonical inet:gethostname/1 follows the loaded wrapper and original Port Home
control callback. INET_REQ_GETHOSTNAME validates its empty request and returns
the full bounded OS hostname or the syscall error, as in pinned inet_drv.c.
It shares the existing prim_net syscall substrate without a fallback hostname.

### Connected modern datagrams

A successful modern message-oriented connect retains the original datagram
resource and its kernel peer association. Ordinary send and recv use that same
descriptor through the existing selected writer/read lifecycle, including
queue admission, readiness, cancellation, and counters. Connected write-state
observation reads the same descriptor's peer association; no stream-only state
projection or separate connection owner replaces it. The local and inet
datagram differential exercises connected send, receive, peername, and info.

### Modern IPv6 membership options

The selected membership setter reads the original lexical map and requires
`multiaddr` plus `interface`, accepting additional fields. The address follows
OTP's any, loopback, or eight unsigned 16-bit segment codec; the interface is
an unsigned 32-bit index. Linux syscall payloads use network-order address
bytes and the native interface index through the existing raw socket-option
authority. Codec refusal returns native invalid/value so the shipped wrapper
retains the original option and value graph in its error. Kernel refusal keeps
its actual errno. Existing IPv6 option differential evidence covers this path.

Canonical classic GETSTATUS queries borrow the original admitted listener,
connected TCP or UDP allocation and its durable close state. The raw reply
uses the pinned four-byte descriptor grammar and existing admitted control
activity/result carrier. INET_F_ACTIVE denotes connection establishment,
independent of active delivery credit. No placeholder linked driver supplies
classic metadata. This query covers completed descriptor births and pending
accepts through the original listener membership described below.
Transient connecting and driver busy state remain unrepresented by the
existing classic backend and require their original operation joins.

Canonical classic GETOPTS rejects `line_delimiter` with `einval`, as pinned
OTP `inet_fill_opts` does. Its accepted SETOPTS value still controls the
original line framing source; setter support does not imply query support.

GETSTATUS accepting state belongs to the original shared listener descriptor.
An accept which first polls pending admits an RAII membership; concurrent
accepts retain multi-accept mode until the cohort empties, as inet_drv's
ACCEPT and tcp_inet_input paths do. Completion, timeout and cancellation
withdraw that same membership. Close still empties the original descriptor
and wakes its waiters; closed status takes precedence over retained accepts.
Driver BUSY remains outside this join.

Selected recvmmsg owns one kernel vector in the original socket read FIFO and
yielding result source. Buffer, header and received-rights capacity precedes
the syscall; terminal build refusal retains those exact consumed messages.
The existing select handle, cancellation and select_read continuation own the
whole batch. VLen follows pinned prim_socket range checks and the 1024 cap.
The raw_sockopt necessary-FFI seam preserves opaque address and ancillary
bytes: nix MultiHeaders exposes decoded controls and hides the raw ABI buffers,
while its infallible preallocation cannot express original admission refusal.
Unsupported host platforms retain a typed unsupported syscall result.

Canonical raw TCP output now retains its current caller notice in the same
callback owner as the original driver alarm. Valid caller replacement and
queue/busy admission share the existing history loan. Immediate replies are
captured there and published after the Home loans end; old notices retire
without fabricating a reply. Uncontended nonblocking full writes and immediate
preflight or write errors acquire the writer guard directly without boxing a
waiter future and complete inline without spawning a continuation worker.
Contended, partial, queued, or busy writes register their FIFO waiter position
and hand off to the asynchronous continuation worker, where low-water and error
callbacks finish the current notice while revoked output workers cannot settle
a replacement cohort. A publication incident does not abandon already admitted
output.
The focused socket law qualifies stale reply/Drop across clear and replacement
with exact new byte order and recipient. Busy callbacks now move their finite
deadline into that same original multi-timer list. Preparation retains a real
storage reservation until callback admission, so intervening request insertion
cannot consume its slot. Low water removes the original send timer; its worker
no longer owns an independent timeout. The bank pops one original entry before
invoking its current-role callback, with current caller and timeout-close
options. The original inherited-alarm differential qualifies a finite busy
alarm reaching the same pending CONNECT after FDOPEN and infinity, with its
exact original reference, pending old send reply, empty wrapper queue and
complete donor cleanup. The passive borrowed timeout-close control below
qualifies cohort revocation. Other alarm/role combinations,
FORCE, sendfile and other owned-timeout transitions remain open.
Unused timer preparation retires at the original offloan publication frontier,
without retaining capacity or notice credits behind blocked payload IO.

The canonical send-timeout callback now preadmits replacement output-cohort
storage without retaining its socket. The original lender borrows its current
input buffer without clearing it; only an actually selected closing Send clears
that buffer and initialized scratch. Current history, role and selection commit
queue revocation and current interest withdrawal together. PREBOUND retains its
original descriptor, Connected role and halves; native Resource close is
unchanged. The bank marks its retained input discarded before the callback's
original buffer unlock, notices and wakes retire under independent containment.
The original passive and active borrowed timeout-close differentials qualify
reply ordering, empty queue, retained descriptor and status, same-Port send
reuse, physical prefix without discarded tail, and donor survival. The original
callback owns the lifetime-sticky closed-notice claim shared by timeout,
shutdown error and input terminal publication. Active timeout-close emits that
notice once across repeated callbacks. With exit-on-close enabled, the original
prepared close unlinks the connected owner while preserving its monitor DOWN
and the normal exit to independently linked observers. Native terminal neighbors
retain their original EOF and error behavior. The original scheduler close
accepts its connected owner and surviving graph before publishing Closed, so
an independently admitted controlling-process grant cannot retarget the
accepted terminal. Descriptor-only closure keeps the original Live graph.
The original passive owned timeout-close differential now qualifies physical
fd release after the exact accepted prefix, followed by same-Port FDOPEN,
bidirectional reuse and donor survival. Owned, borrowed and absent sources
live in the original SocketSelection; Resource terminal closure is separate.
A taken shared readiness backend deregisters before the owned fd drops, even
when an old operation retains its Arc. Registration of an unregistered owned
source preserves that same Arc. An absent source admits no read/write event.
FDOPEN prepares new borrowed readiness before installing the replacement.

Synchronous host callbacks lend their ordinal under the same selection loan
as physical input/output. A retired original readiness source cannot target a
later reopened descriptor, while live FDOPEN still preserves old-event input.
Native sendfile and passive/connect retirement retain that original source
capability, so stale completion or Drop cannot withdraw a new selection.
The retirement receipt empties all custody before independently containing
registration drop, fd close and the original waiter wakes. Its Drop settles
abandoned custody too. The async descriptor future arms its source-retirement
notification before polling the backend; no readiness loan crosses await.
CLOSE_SENT remains lifetime-sticky across FDOPEN. Lazy SETOPTS activation
uses the same actual Port-versus-Resource identity as birth activation:
canonical Ports retain their original delivery channel in SocketState for the
bank lender, while native Resources retain their spawned reader. A native
reader cannot take the canonical half and retire it after owned absence.
The owned-active control qualifies both exit settings, physical prefix/EOF,
normal owner unlink and observer exit, same-Port borrowed reuse and a second
timeout without another Closed notice. Other pending-role and active/exit
combinations remain unqualified.

Original `kill` overrides ordinary canonical flushing through the same output
history-fenced cohort clear. The close callback borrows that original cause
separately from the rewritten visible `killed` reason; socket-monitor delivery
retains the visible reason. A literal `killed` therefore keeps normal flushing.
The original owned queued-output control requires exact physical-prefix EOF
for `kill` and full accepted-output EOF for literal `killed`, with the same
visible link and monitor reasons. Closing visibility and other kill/state or
sendfile interactions remain separate current obligations.

The canonical Closing callback keeps the same SocketState value while its
accepted ordinary output remains. SocketInner is already closed and the Port
graph is withdrawn; the retained value serves original metadata and queue
queries, not new IO admission. Final retirement explicitly closes that value
even if ResourceRef aliases survive. If its mutex is poisoned, the original
Resource close take transfers the value offguard so existing cohort revocation
and state destruction can complete independently. Native Resource close and
canonical immediate no-output close keep their existing boundaries.

### Linked driver legacy interface and service queries

Linked `tcp_inet` and `udp_inet` port drivers process legacy control queries
prior to or following host socket creation. Opcodes `INET_REQ_GETHOSTNAME` (12),
`INET_REQ_GETSERVBYNAME` (17), `INET_REQ_GETSERVBYPORT` (18), and `INET_REQ_GETSTAT` (11)
function on unpromoted driver descriptors as well as open sockets; `GETSTAT`
returns zeroed counters for unopened ports without error. Interface queries
`INET_REQ_GETIFLIST` (21), `INET_REQ_IFGET` (22), `INET_REQ_IFSET` (23), and
`INET_REQ_GETIFADDRS` (25) reject unopened ports with `exbadport` and query host
interfaces via `ioctl` and `getifaddrs` on open sockets. `INET_REQ_GETLADDRS` (29)
and `INET_REQ_GETPADDRS` (30) query the host socket's true local and peer endpoints
without consulting `SETNAME` or `SETPEER` overrides, rejecting unopened ports with
`exbadport` and unconnected peers with `enotconn`. `TCP_REQ_UNRECV` (43) prepends
bytes into the stream receive buffer, rejecting UDP ports with `exbadport` and
unconnected TCP with `enotconn`.

