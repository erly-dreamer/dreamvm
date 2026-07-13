# dreamvm-bif-inet

Status: ready
Milestone: v0.4 (A6); post-v0.4 audit (iodata send, atom/tuple addresses,
  service-name port atoms, live peername/sockname, recv drain); v0.5 A6
  follow-ups (controlling_process/2, read/write half split, drop-on-drop close,
  async DNS); v0.5 K1 (blocking BIFs trap instead of block_on; shared `trap_io`;
  shared TCP/socket resource tables); per-VM UDP resource ownership
Layer: 6 (see `crates/xtask/src/main.rs::layer_map`)

## What this crate is

Provides the TCP listener and socket BIFs consumed by OTP's `:gen_tcp`,
`:inet`, and `:socket` modules. At v0.4 the target surface is the
subset needed for inbound HTTP/HTTPS connections as exercised by
Phoenix's HTTP transport (Cowboy or Bandit listener loop).

## erly-consumption decision (resolved at A6)

Scanned `~/projects/erly/crates/` -- no `erly-tcp-tokio` or
`erly-inet-tokio` crate exists. A6 uses `tokio::net` directly.
If an erly adapter emerges at v0.5, `tcp.rs` is the only file that
changes.

## Scope (v0.4 deliverable)

Per plan.md A6: `gen_tcp`, `inet`, `socket` BIFs for HTTP/HTTPS
transport.

### v0.4 deliverable

BIF list:
- `gen_tcp:listen/2` -- create a listening TCP socket.
- `gen_tcp:accept/1,2` -- accept an inbound connection.
- `gen_tcp:connect/3,4` -- outbound TCP connect.
- `gen_tcp:send/2` -- send bytes on a connected socket. Under `{packet, 1|2|4}`
  the payload is framed with an N-byte big-endian length header (matching OTP's
  `inet_drv` `tcp_send`); the named modes (`line`, `sunrm`, ...) and raw send
  unframed. Over-width payloads truncate the length to the header width rather
  than erroring (OTP `300 & 0xFF` for `{packet, 1}`).
- `gen_tcp:recv/2,3` -- receive bytes from a connected socket.
- `gen_tcp:shutdown/2`, half-close read, write, or both directions.
- `gen_tcp:close/1` -- close a socket.
- `gen_tcp:controlling_process/2` -- transfer the controlling process (records
  the new owner pid on the socket; see the A6 follow-up section).
- `inet:setopts/2` -- set socket options. A bad `{active, BadVal}` value returns
  `{error, einval}` as a VALUE (not a raised `badarg`, not a silent drop),
  matching OTP `prim_inet:setopts` (`enc_opt_val` -> `throw(einval)` ->
  `{error, einval}`). The ssl sibling aligns (A7 hygiene: it wraps the same
  einval in `{options, {socket_options, Entry, einval}}`). An **unrecognised
  option name** likewise returns `{error, einval}` (OTP's `type_opt(set, _)` ->
  `undefined` -> `enc_opt_val` `throw(einval)`); the accept/reject boundary
  mirrors OTP's full `prim_inet:type_opt` name set (`otp_known_set_opt`), so
  genuinely-invalid names (`backlog` via setopts, typos) reject while
  valid-but-unmodelled ones (`tos`, `ipv6_v6only`, `tclass`, `ttl`, ...) still
  pass. `{recbuf, N}` / `{sndbuf, N}` / `{nodelay, _}` / `{keepalive, _}` /
  `{reuseaddr, _}` / `{linger, _}` / `{tos, _}` are applied live to the kernel
  fd (`setsockopt` via `socket2::SockRef`) on connected, listen, AND UDP
  sockets; `{priority, N}` is store-modeled (socket2 0.5 has no `SO_PRIORITY`).
  A `setopts` on the LISTEN socket applies to the listener fd, so each later
  `accept(2)` inherits the change.
- `inet:getopts/2` -- get socket options. The kernel options (`recbuf`/`sndbuf`/
  `nodelay`/`keepalive`/`reuseaddr`/`linger`/`tos`) are read LIVE via a single
  `getsockopt` snapshot off the socket's own fd -- connected, listen, and UDP
  alike -- so the OS-negotiated buffer sizes (Linux doubles `SO_RCVBUF`/
  `SO_SNDBUF`) round-trip exactly as OTP reports them, not a cached default.
  `{buffer, N}` follows the inet driver: default 9216, and a `{recbuf, N}` set
  bumps it to `N` when `buffer` was not set explicitly (`inet_drv.c:7325`).
  `{priority, N}` round-trips the store-modeled value. Differential-locked
  against OTP 29.0.1 in `dreamvm-cli/tests/dream_inet_socket_opts_diff.rs`.
- `inet:getstat/1,2` -- live per-socket byte/packet counters (`recv_oct`,
  `recv_cnt`, `recv_max`, `send_oct`, `send_cnt`, `send_max`; `recv_avg`/
  `send_avg` derived; `recv_dvi`/`send_pend` reported as `0`). Intercepted as a
  BIF because OTP's `inet:getstat` delegates to `prim_inet:getstat`, guarded
  `when is_port(S)` -- DREAM sockets are resources (`is_port/1` is `false`), so
  the prim_inet clause never matches and the call would otherwise crash with
  `function_clause`. A listen socket reports all-zero (never transfers); a
  closed socket or unknown stat name yields `{error, einval}`.
- `inet:getifaddrs/0` -- host interface enumeration. Intercepted for the same
  `is_port`-guard reason as `getstat`: the default `inet` backend delegates to
  `prim_inet:getifaddrs(Socket)` (guarded `when is_port(S)`, `prim_inet.erl:1108`)
  and DREAM sockets are resources, so the clause never matches and the call
  `function_clause`s -- and `inet:getifaddrs/0` was broken standalone too. The
  native BIF (`getifaddrs.rs`) walks the host's `getifaddrs(3)` and returns the
  OTP `{ok, [{Ifname, Ifopts}]}` shape (per interface `{flags, [_]}` then each
  address's `{addr,_}`/`{netmask,_}`/`{broadaddr|dstaddr,_}`, `{hwaddr,[_]}`
  last). The flag list + ordering follow OTP's `IFGET_FLAGS`/`bitenumlist`
  (`running` is IFF_UP-emulated, not the OS IFF_RUNNING). Carries the crate's
  only other module-scoped `#[allow(unsafe_code)]` for the FFI walk (ADR 0021).
  Byte-matches OTP 29.0.1 on the same host in
  `dreamvm-cli/tests/dream_port_exit_getifaddrs_diff.rs`. Unblocks
  `peer:maybe_listen/1` (peer alt-connection / default-dist listen path).
- `inet:peername/1`, `inet:sockname/1` -- address info.

Open-time soft options (`{mode, _}`, `{packet, _}`, `{header, _}`, ...) passed
to `connect/3,4` and `listen/2` are applied to the descriptor before any data
flows (OTP `inet:con_opt/tcp_opt`). The listen socket records its full open-time
soft-option set on `ListenerState`, and every `accept`ed socket inherits it --
so a `{packet, line}` / `{packet, 2}` listener hands each accepted connection a
correctly-framed socket without a later `setopts`, matching OTP's
accepted-descriptor option inheritance (ranch/cowboy and inets httpd rely on
this). The open-time option list is folded into an owned `SoftOpts` on the
scheduler thread (the caller's `opts` term must not be walked from the
off-thread connect/accept trap task).

This covers the surface exercised by Cowboy/Bandit HTTP accept loops
and Phoenix Channels WebSocket upgrades.

### Deferred from v0.4 scope

- **SCTP (`gen_sctp:`).** Out of domain.

## v0.6 gen_udp + multicast + inet:gethostbyname (landed)

### gen_udp BIF surface

All implementation lives in `crates/dreamvm-bif-inet/src/udp.rs`.

- `gen_udp:open/1` -- bind UDP socket to port (0 = OS-assigned).
- `gen_udp:open/2` -- bind with options: `{ip, IpAddr}`, `{active, Mode}`,
  `{mode, binary | list}` (+ bare `binary` / `list` aliases),
  `{recbuf, N}` (open-time accept; not yet applied to the fd -- see backlog),
  `{sndbuf, N}`, `{broadcast, Bool}`, `inet6`. Post-open `inet:setopts` applies
  `recbuf`/`sndbuf`/`tos` live to the UDP fd and `getopts` reads them back via
  `getsockopt`. **Default `{active, true}`** when no
  `{active, _}` is given (OTP `udp_opts` defaults to `[{active, true}]`,
  `inet_int.hrl`); **default mode `list`** (OTP `gen_udp` default).
- `gen_udp:close/1` -- close socket, deregister active-mode delivery, `ok`.
- `gen_udp:send/2` -- `(Socket, Data)` -- connected send (see `connect/3`).
  On an unconnected socket returns `{error, enotconn}`.
- `gen_udp:send/3` -- `(Socket, {Host, Port}, Data)` -- sends datagram via
  trap. `Host` accepts IP literals and DNS hostnames; `Port` accepts an
  integer or service-name atom (OTP resolves both via `getaddr`/`getserv`).
- `gen_udp:send/4` -- `(Socket, Host, Port, Data)` -- sends datagram via trap.
  Same `Host`/`Port` resolution as `send/3`.
- `gen_udp:send/5` -- `(Socket, Host, Port, AncData, Data)` -- empty `AncData`
  (`[]`) equals `send/4` (OTP equates the two); a **non-empty** `AncData` is a
  bounded `{error, einval}` (TOS/TTL/TCLASS are not threaded to `sendmsg`); a
  non-list `AncData` raises `badarg` (OTP's `is_list/1` guard).
- `gen_udp:connect/3` -- `(Socket, Address, Port)` -- fix a default peer via
  `UdpSocket::connect`; enables `send/2`. Resolves the full `connect`
  address space (literals + hostnames + service-name port atoms).
- `gen_udp:recv/2` -- `(Socket, Length)` -- blocking recv via trap, returns
  `{ok, {IP, Port, Data}}` or `{error, Reason}`. `Data` is a binary in
  `{mode, binary}` and a **charlist** in `{mode, list}`, matching OTP. A recv
  on a socket in any **active** mode returns `{error, einval}` (OTP refuses).
- `gen_udp:recv/3` -- `(Socket, Length, Timeout)` -- recv with timeout. Same
  mode + active-socket-einval semantics as `recv/2`.
- `gen_udp:controlling_process/2` -- transfer ownership, re-target active-mode
  delivery.

`inet:setopts/2` on a UDP socket honours `{mode, binary | list}` (and the bare
`binary` / `list` aliases) live: the flag is shared with the active-mode reader
via an `AtomicBool` on `UdpInner`, so a mid-stream `setopts({mode, _})` is
applied on the next datagram. `inet:getopts(S, [mode])` reports the live mode.

Active mode: `inet:setopts({active, once|true|N})` on a UDP socket arms a
tokio reader task that delivers `{udp, Socket, IP, Port, Data}` /
`{udp_closed, S}` / `{udp_error, S, Reason}` / `{udp_passive, S}` to the
controlling process. The 5-tuple's IP is an address **tuple**
(`{127,0,0,1}`), not a string; the port is an integer; `Data` follows the
socket's `{mode, _}` (binary or charlist), built in
`socket_delivery::message_term`. The `SocketKind::Udp` variant in
`dreamvm-resources::socket_delivery` handles the UDP atom family.

Each VM owns an `Arc<UdpRegistry>`. The scheduler installs that typed registry
while it runs BIFs, and the process-exit sweep receives the same handle
explicitly. Independent VMs therefore cannot resolve or close each other's UDP
resources even when their local `nonode@nohost` pids have identical values.
Sibling schedulers share their VM's registry. Dropping and recreating a VM
starts with an empty registry.

**Ancillary 6-tuple (bounded gap).** With `{recvtos, true}` / `{recvttl, true}`
/ `{recvtclass, true}`, OTP delivers a **6-tuple**
`{udp, S, IP, Port, AncData, Data}` (e.g. `AncData = [{ttl,64},{tos,0}]`) and
`getopts` reports the option. DREAM does not arm `IP_RECVTOS` / `IP_RECVTTL`
recvmsg-side cmsg collection, so it accept-and-ignores those options and always
delivers the **5-tuple**. This is a bounded recvmsg-ancillary gap, not a silent
shape divergence on the common path: pure-BEAM code that does not request
ancillary data observes the exact OTP 5-tuple. Probed against OTP 29.0.1.

### inet multicast options (via `inet:setopts/2` on UDP sockets)

`bif_setopts_2` now delegates to `udp::try_udp_setopts` when the socket is a
UDP resource:

- `{add_membership, {GroupIP, IfaceIP}}` -- `join_multicast_v4`.
- `{drop_membership, {GroupIP, IfaceIP}}` -- `leave_multicast_v4`.
- `{multicast_ttl, N}` -- `set_multicast_ttl_v4`.
- `{multicast_loop, Bool}` -- `set_multicast_loop_v4`.
- `{multicast_if, IfaceIP}` -- accepted-and-ignored (tokio 1.x does not expose
  `IP_MULTICAST_IF`; tracked as a v0.6 gap below).

### inet:gethostbyname/1,2,3

Resolves via `tokio::net::lookup_host` (OS `getaddrinfo`). Returns
`{ok, {hostent, Name, [], AddrType, AddrLen, AddrList}}` on success,
`{error, nxdomain}` on resolution failure. `Name` is the original
caller-supplied hostname as a `string()` (char list), matching OTP's
`make_hostent/4` (`lib/kernel/src/inet.erl:3876-3881`) -- not an atom.

`gethostbyname/3` (the *exported* arity-3 form, `inet.erl:2582`) is a thin
wrapper that starts a timer and tail-calls the internal `gethostbyname_tm/3`,
so it behaves identically -- including a bad family (`any`, a non-atom)
answering `{error,einval}` as a VALUE, not a raised `badarg`. It must be
intercepted as its own BIF: `gethostbyname/3`'s body makes a *local* call to
`gethostbyname_tm/3`, which does NOT hit the BIF dispatch (only a cross-module
`call_ext` does), so the `gethostbyname_tm/3` intercept alone left the public
arity-3 path crashing `{could_not_start_server,inet_gethost_native}` under the
default `[native]` lookup. `net_adm:names/0` -> `erl_epmd:getepmdbyname/2`
(`erl_epmd.erl:152`) reaches `gethostbyname/3` via a `call_ext`, so this
intercept closes that crash. The `Timeout` is dropped (literal/loopback are
synchronous, the name path traps -- same stance as the `_tm` variants).

### inet name/address resolution (`resolve.rs`, v0.6)

The surface OTP routes through the `inet_gethost_native` port program
(forward/reverse name lookups) or `prim_inet:gethostname` -- neither of which
DREAM runs. Before these intercepts, the string/hostname/reverse paths crashed
with `{could_not_start_server,inet_gethost_native}` and `gethostname/0` returned
the `"nohost.nodomain"` fallback (confirmed differentially against OTP 29.0.1).

- `inet:getaddr/2`, `inet:getaddrs/2` -- resolve a host to one / all addresses
  in a family. The IP-tuple path is pure validation matching OTP's
  `getaddrs_tm/3` (`lib/kernel/src/inet.erl:3702-3737`): a valid tuple in the
  matching family returns verbatim; a recognised tuple in the wrong family
  (incl. `any`) is `{error,eafnosupport}`; an out-of-range tuple is
  `{error,einval}`; a non-`visible_string()` argument is `{error,einval}`.
  Name / IP-literal strings resolve via `tokio::net::lookup_host` (OS
  `getaddrinfo`); a resolver miss or family-filtered-empty is `{error,nxdomain}`.
- `inet:gethostbyaddr/1,2` -- reverse lookup. This is the `inet_gethost_native`
  path the httpd lane flagged. DREAM resolves it in pure Rust over the hosts
  file (`/etc/hosts`, consulted by `nss-files` for exactly these addresses) plus
  OTP's loopback self-entry special case (`inet.erl:3912-3915`). The hosts file
  takes precedence over the self-entry, matching the `native` resolver
  (`getnameinfo`): `{127,0,0,1}` -> `"localhost"`. A miss is `{error,nxdomain}`;
  a malformed Address is `{error,einval}`. Wide-area PTR queries are out of
  scope (no embedded resolver); the common hermetic cases match C BEAM.
- `inet:gethostname/0` -- reads the OS hostname (`/proc/sys/kernel/hostname`),
  shortened to the part before the first `.` (OTP's `do_gethostname/1`), with
  the `"nohost.nodomain"` fallback only if the read fails.
- `inet:gethostname/1` -- the socket-arg form (`inet.erl:2460` ->
  `prim_inet:gethostname/1`). Ignores the socket and returns the *full*
  (un-shortened) OS hostname. `inet_config:set_hostname/0`
  (`inet_config.erl:224`) calls it at boot; without the intercept it raised
  `function_clause` on a DREAM UDP resource. The prior hop
  `inet_udp:open(0,[])` is now also intercepted (routing the boot probe to a
  real in-VM UDP socket), so `set_hostname/0` reaches this BIF and the resolver
  domain default is OTP-correct (`[]` on a dotless hostname, not `"nodomain"`)
  -- see the two CLOSED residuals under `inet_gethost_native resolver port`
  below.

`is_ipv4_address/1`, `is_ipv6_address/1`, and `ipv4_mapped_ipv6_address/1` are
pure Erlang guards in `inet.erl` and run correctly as DREAM bytecode (verified
differentially incl. the `function_clause` raise on a bad
`ipv4_mapped_ipv6_address` arg) -- no BIF intercept needed.

**`inet_gethost_native` resolver port under `lookup=[native]` -- CLOSED**
(surfaced by the SFTP probe lane). DREAM intercepts the *result-producing*
resolver BIFs above, and now also the *timer-bearing internal* entry points the
result-producers are NOT enough to cover. The root cause was specific: OTP's
exported `getaddr/2` / `gethostbyname/1,2` short-circuit a literal IP via
`gethostbyname_string/2`, but `gen_tcp:connect1/4` resolves through
`inet_tcp:getaddrs/2` -> `inet:getaddrs_tm/3`, and the `_tm` body only prepends
the `string` resolver when `lookup` contains NEITHER `native` nor `string`
(`inet.erl:2589-2603`). Under the default `[native]` lookup `string` is NOT
prepended, so even a literal IP string fell straight through to
`gethostbyname_tm_native` -> `inet_gethost_native:do_open_port/2` and crashed
`{could_not_start_server,inet_gethost_native}`. That is why `ssh:connect`
(and any `gen_tcp:connect`) to a literal IP crashed despite the exported BIF
short-circuit. Fix: intercept the four exported `_tm` entry points and route
them through the same pure-Rust resolution as their non-`_tm` siblings (the
`Timer` arg is dropped -- the literal/loopback/hosts-file cases are synchronous
and the name case traps, neither honouring a BEAM-level deadline):

- `inet:getaddr_tm/3`, `inet:getaddrs_tm/3` (`resolve.rs`, -> `resolve_addrs`).
- `inet:gethostbyaddr_tm/2` (`resolve.rs`, -> `gethostbyaddr_impl`).
- `inet:gethostbyname_tm/3` (`udp.rs`, -> `bif_gethostbyname_impl`). Unlike the
  exported `gethostbyname/2`, the `_tm` path answers a bad family (`any`, ...)
  with `{error,einval}` rather than raising, matching OTP 29.0.1.

`ssh:connect("127.0.0.1", ...)` under the default `[native]` lookup now reaches
TCP and returns `{error,econnrefused}` with nothing listening, byte-identical to
OTP. The `dream_sftp_differential` test's `inet_db:set_lookup([file])` workaround
is no longer required for correctness (left in place; harmless). End-to-end
guard: `dreamvm-cli`'s `dream_inet_gethost_tm_diff.rs` drives the real bytecode
dispatch path and byte-compares all four `_tm` results + the ssh literal-IP
connect against OTP 29.0.1; unit guards in `resolve.rs` / `udp.rs`.

Scope note: this closes the literal-IP / loopback / hosts-file native-resolver
crash -- the path real consumers (`ssh`, `gen_tcp`) hit. A genuine wide-area
`inet_gethost_native` port driver (PTR over a configured nameserver) remains out
of scope; DREAM resolves forward via OS `getaddrinfo` and reverse via the hosts
file + loopback self-entry, which covers the hermetic cases C BEAM resolves.

**`net_adm:names/0` native-resolver crash -- CLOSED** (the `global`/`net_kernel`
sweep flagged it). `net_adm:names/0` -> `net_adm:localhost/0` ->
`erl_epmd:names/1` -> `getepmdbyname/2` -> `inet:gethostbyname(Host, Family,
Timeout)` (`erl_epmd.erl:152`). That last hop is the *exported arity-3*
`gethostbyname/3`, which DREAM did not intercept. Its body makes a *local* call
to `gethostbyname_tm/3` (`inet.erl:2583`); a local call bypasses the BIF
dispatch (only a cross-module `call_ext` fires it), so even though
`gethostbyname_tm/3` was intercepted, the public `gethostbyname/3` path ran the
real bytecode and crashed `{could_not_start_server,inet_gethost_native}` under
the default `[native]` lookup. Fix: intercept the public `inet:gethostbyname/3`
BIF directly (mirrors `gethostbyname_tm/3`); also intercept `inet:gethostname/1`
(was `function_clause`-raising on a DREAM UDP resource). After the fix
`net_adm:names/0` no longer crashes the resolver port. Guard:
`dreamvm-cli`'s `dream_net_adm_names_diff.rs` (byte-compares `gethostbyname/3`
against OTP 29.0.1 and asserts `names/0` does NOT crash
`inet_gethost_native`); unit guards in `udp.rs` / `resolve.rs`.

Both of the prior residuals are now CLOSED (root-caused + fixed against OTP
29.0.1; both were tractable in-VM, neither needed the port-driver host):

1. **Resolver domain default `"nodomain"` -- CLOSED via an `inet_udp:open` boot
   intercept.** At boot `inet_config:set_hostname/0` (`inet_config.erl:224`)
   opens a probe UDP socket via `inet_udp:open(0,[])`, reads the OS hostname, and
   -- on a dotless hostname -- leaves the resolver domain `[]`
   (`set_search_dom([])` is a no-op). Previously the probe fell through the
   permanent `prim_inet:open` stub and failed, so DREAM took the
   `_ -> set_hostname({ok,[]})` fallback -> `set_search_dom("nodomain")`, leaving
   `inet_db:res_option(domain)` as `"nodomain"` (OTP: `[]`) and
   `net_adm:localhost/0` appending a spurious `.nodomain`. Fix:
   `inet_udp:open/1,2` + `inet_udp:close/1` are now intercepted (`udp.rs`) and
   route the boot probe to DREAM's real in-VM UDP resource (the same path
   `gen_udp:open` uses), so the boot takes the OTP-correct `{ok, U}` clause,
   `inet:gethostname(U)` (already intercepted) reads the real OS hostname, and a
   dotless hostname keeps `Domain = []`. The intercept is safe and narrow: the
   ONLY OTP callers of `inet_udp:open`/`close` are `inet.erl` (the `gen_udp`
   backend, which DREAM shadows wholesale via its `gen_udp:open` BIF, so this is
   never reached for normal UDP) and this boot probe. **No-runtime degradation:**
   `inet_udp:open` always returns `{ok, _} | {error, _}` as a VALUE (OTP never
   raises here, and the `set_hostname/0` fallback depends on a value), so the
   intercept (`boot_probe_udp_open`) catches the in-process-boot `no_runtime`
   case -- the kernel-boot fixture / unit harness with no tokio runtime -- and
   returns `{error, eafnosupport}` (the same value the old `prim_inet:open` stub
   surfaced), falling through to the OTP `{ok, []}` fallback exactly as before;
   it succeeds only when a runtime is present (the daemon / `dream escript`). OTP
   source: `lib/kernel/src/inet_udp.erl` `open/1,2` / `close/1`;
   `inet_config.erl:224` `set_hostname/0`.
2. **`gen_tcp:connect` default-`{active, true}` delivery never armed -- CLOSED.**
   The prior note framed this as a generic "connect to a listening port hangs"
   defect; the actual root cause is narrower and is NOT a connect-resume bug
   (the connect trap resumes correctly with `{ok, Socket}` -- the gen-tcp
   lifecycle sweep, Phoenix/Bandit accept, and ssh connect all prove that).
   OTP's `inet:connect_options/2` (`inet.erl`) seeds a connected socket with
   `[{active, true}]` when the caller passes no explicit `{active, _}`, so a
   `gen_tcp:connect(_, _, [binary])` socket delivers `{tcp, S, Data}` /
   `{tcp_closed, S}` to the connecting process WITHOUT any `setopts` /
   `controlling_process` hop. DREAM recorded the owner at connect but never armed
   the active-mode reader, so a `receive {tcp, S, _}` on the connecting process
   blocked forever -- which is exactly what wedged `erl_epmd:names/1`'s NAMES
   round-trip (it connects to epmd with the default active mode and `receive`s
   the reply). Fix: `gen_tcp:connect/3,4` now parses the effective active mode
   (`active_mode_from_connect_opts`, an explicit `{active, _}` overrides the
   `true` default) and, because the connect trap future runs on a tokio worker
   thread where the per-VM `socket_delivery` registry is not installed, it PARKS
   the desired mode on the `SocketState` (`set_pending_active`). The scheduler
   arms the reader on-slot in `resume_completed_traps` -- which now installs this
   VM's `socket_delivery` registry around the trap-completion poll and calls
   `dreamvm_bif_inet::arm_pending_connect_active` on each `{ok, Socket}` result
   (`dreamvm-sched/src/run_loop/{mod,drain}.rs`). A passive connect / accept /
   recv result carries no parked mode, so the arm is a cheap no-op. OTP source:
   `lib/kernel/src/inet.erl` `connect_options/2`; `erl_epmd.erl` `names/1` ->
   `get_names/1`.

Guard: `dreamvm-cli`'s `dream_inet_connect_active_boot_diff.rs` drives the real
bytecode dispatch path and byte-compares both residuals against OTP 29.0.1 --
`connect_default_active_delivers_like_otp` (a same-VM loopback round-trip:
`connect` with no explicit `{active,_}` must deliver `{tcp,S,<<1,2,3,4>>}`,
where a regression prints `no_active_data`) and `boot_udp_probe_sets_otp_correct_domain`
(`inet_udp:open(0,[])` succeeds + `inet_db:res_option(domain)` is `[]`, not
`"nodomain"`). The `gen_tcp:connect` change is regression-guarded by the full
TCP active-mode probe family (`tcp_active_*`, `tcp_client_active_probe`,
`tcp_two_active_sockets_probe`) and the httpc/inets/ssh/sftp + phase6_3 LiveView
fixtures, all of which ride the connect/accept trap path.

**Forward-resolution duplicate nuance**: tokio requests a single socktype, so
it collapses the per-socktype duplicates OTP's hint-less `getaddrinfo`
enumeration returns -- `getaddrs("localhost", inet)` yields `[{127,0,0,1}]` here
vs OTP's `[{127,0,0,1},{127,0,0,1}]`. The resolved address *set* is identical;
only OTP's incidental multiplicity differs. Consistent with the pre-existing
`gethostbyname/1,2` BIF.

### `inet_res` / `inet_dns` DNS codec + resolver (verified differentially)

DREAM ships **no** native intercept for `inet_dns` (the DNS wire codec) or
`inet_res` (the DNS resolver) -- it loads the real OTP `.beam` bytecode and runs
it on its own interpreter. The DNS message codec (`inet_dns:encode/1` +
`decode/1`) is therefore a byte-comparable, fully deterministic surface and was
swept against OTP 29.0.1: encode of A / MX / AAAA queries (incl. two-question
name compression), an A-record answer, and the EDNS0 OPT pseudo-record produce
byte-identical wire output; decode of every RR type DREAM's consumers see (a /
aaaa / cname / mx / ns / soa / txt / srv / ptr / caa / naptr / ds / dnskey /
rrsig / uri / loc), name-compression pointer following (incl.
pointer-to-pointer and a self-referential loop -> `{error, formerr}`), the EDNS0
OPT additional record, the mDNS unicast/cache-flush class bit (`decode/2`
Mdns true strips it + parses, false preserves the raw `class` integer),
multi-string + empty TXT, and malformed inputs (truncated RDATA / empty buffer)
all parse to OTP-identical shapes -- including OTP's quirk of returning the
RDATA verbatim binary (with a numeric `type`) for DS/DNSKEY/RRSIG, which OTP's
`inet_dns` does *not* structure-parse. Round-trip (decode then re-encode) is
byte-stable. Guard: `dreamvm-cli`'s `dream_inet_dns_codec_diff.rs`
(`dns_codec_matches_otp`, 39 records).

**`gen_udp:open(-1, _)` bind sentinel -- CLOSED** (surfaced by this sweep).
`inet_res:udp_connect_fam/4` (`inet_res.erl:1147`) opens its query socket via
`gen_udp:open(-1, [{active,false},binary,Fam])`. Port `-1` is OTP's internal
sentinel for a bound port with stronger source-port randomization than a plain
ephemeral bind -- a kernel-side hardening detail with no BEAM-observable
difference. DREAM's `gen_udp:open` BIF rejected `-1` with `badarg`, so *every*
`inet_res:resolve` / `lookup` crashed `{caught, error, badarg}` in
`udp_connect_fam/4` before sending a single packet (OTP returns
`{error, econnrefused}` / `[]` against a dead server). Fix: a dedicated
`parse_bind_port` (`udp.rs`) accepts `-1` and maps it onto port `0` (OS-assigned
ephemeral) at the four open entry points (`gen_udp:open/1,2`,
`inet_udp:open/1,2`); the strict `parse_port` used by `send`/`connect`/dest-tuple
parsing is unchanged (`-1` still `badarg` there). After the fix
`inet_res:resolve` reaches the wire and a live in-process canned-answer round-trip
decodes the A record byte-identically to OTP. Guard:
`dream_inet_dns_codec_diff.rs` (`resolver_query_path_matches_otp`) +
`udp.rs` unit tests (`udp_open_bind_sentinel_minus_one_returns_socket`,
`parse_bind_port_only_relaxes_minus_one`). OTP source:
`lib/kernel/src/inet_res.erl:1141-1147`.

### inet IP-address parsers (`address.rs`, v0.6)

Pure value transforms (no socket, no I/O) -- OTP's `inet_parse` family:

- `inet:parse_ipv4strict_address/1`, `inet:parse_ipv6strict_address/1`,
  `inet:parse_strict_address/1` -- canonical-form only. Backed by Rust's
  `std::net::Ipv4Addr` / `Ipv6Addr` `FromStr`, which match OTP's strict
  grammar exactly (rejects leading zeros, short forms, out-of-range,
  surrounding whitespace; accepts `::ffff:1.2.3.4`). Cross-checked case-by-case
  against OTP 29.0.1.
- `inet:parse_ipv4_address/1`, `inet:parse_ipv6_address/1`,
  `inet:parse_address/1` -- the non-strict forms. IPv4 adds OTP's abbreviated
  grammar (`a.b.c` -> `{a,b,0,c}`, `a` -> `{0,0,0,a}`, leading zeros allowed).
  `parse_ipv6_address/1` is NOT a pass-through to the strict v6 parser: OTP's
  `inet_parse:ipv6_address/1` (`inet_parse.erl:608`) tries the **relaxed IPv4**
  grammar FIRST and, on a hit, returns the IPv4-mapped IPv6 address
  `{0,0,0,0,0,16#ffff,(D1<<8)|D2,(D3<<8)|D4}` -- including the abbreviated forms
  (`"1.2.3"` -> `{0,0,0,0,0,16#ffff,258,3}`). Only on an IPv4 miss does it fall
  through to the strict v6 grammar. (A prior implementation delegated straight
  to Rust's strict `Ipv6Addr` parser and answered `{error,einval}` for a bare
  IPv4 string -- fixed via `parse_ipv4_relaxed` + `Ipv4Addr::to_ipv6_mapped`.)
- `inet:ntoa/1` -- the inverse (4-/8-tuple -> canonical RFC 5952 string).
  Returns `{error, einval}` (does NOT raise) on a malformed tuple, matching OTP.
- `inet:ip/1` -- a valid IPv4 4-tuple short-circuits to `{ok, Tuple}`; every
  other shape (string / atom / IPv6 8-tuple) routes through `gethostbyname/1`
  and yields the first resolved address (`inet.erl:2722`). Intercepted as a
  whole BIF for the same reason `gethostbyname/3` is: OTP's `ip(Name)` reaches
  `gethostbyname/1` via a *local* call that bypasses BIF dispatch, so the real
  `ip/1` bytecode crashed `{could_not_start_server,inet_gethost_native}` on
  every string/atom Name under the default `[native]` lookup.

**Motivation**: `uri_string`'s host classification
(`validate_ipv4_address/1` / `validate_ipv6_address/1` ->
`inet:parse_ipv*strict_address/1`) needs these. Without them
`uri_string:recompose/1` / `normalize/1,2` / `parse/1` raised `undef` the
moment a host component was present -- a live BEAM-compat divergence (C BEAM
produced the URI; DREAM crashed). Closed via the `uri_string_differential`
interp oracle fixture. OTP source: `lib/kernel/src/inet_parse.erl`.

**Non-address argument contract** (fixed in the SFTP probe lane). OTP accepts
only a `string()` (a charlist) here -- a **binary is NOT accepted**, it is
rejected like a tuple/atom/integer. For any non-address argument the outcome is
determined by the argument's **shape** and is **not uniform** across the six
BIFs (full 6 x 9 matrix verified against live OTP 29.0.1):

```
shape \ BIF      strict  addr  v6strict  v4    v6    v4strict
non-list*        einval  einval einval   func  func  func
improper list    func    func   einval   func  func  func
proper-bad-list  einval  einval einval   einval einval einval
```

(* non-list = binary / tuple / atom / integer.) The split traces to
`inet_parse`: `strict_address/1` and `address/1` have a catch-all
`f(_) -> {error,einval}` (non-list -> einval) but their list recursion raises
`function_clause` on an improper tail; `ipv6strict_address/1` wraps in
`try ... catch error:badarg -> {error,einval}` and its `binary:split` tolerates
the improper tail, so it is einval for every non-string shape; the bare
`ipv4_address/1` / `ipv6_address/1` / `ipv4strict_address/1` have no catch-all
(non-list / improper -> `function_clause`) but a proper list runs the grammar and
fails to `{error,einval}` via the inner `error:badarg` catch.

Previously all six raised `error:badarg` for every non-string shape AND wrongly
*accepted* binaries. The `badarg` broke `ssh:daemon_info/1`: it calls
`inet:parse_strict_address(Addr)` with `Addr` the daemon listen-address *tuple*
`{0,0,0,0}` from the `#address{}`, expecting `{error,einval}` (so the surrounding
`case` keeps the tuple); DREAM's `badarg` propagated out and crashed
`daemon_info`, blocking the SFTP daemon path. Closed in `address.rs` (a
`classify_arg` shape classifier feeds `catchall_reject` / `bare_reject`; each BIF
maps its rejected shapes to the OTP-correct outcome) with the
`non_address_argument_matches_otp_per_function_and_shape` differential unit test
(the full matrix). OTP source: `inet_parse:strict_address/1` / `address/1` /
`ipv4_address/1` / `ipv6_address/1` / `ipv4strict_address/1` /
`ipv6strict_address/1`.

### Deferred / known gaps

- **IPv6 multicast**: `join_multicast_v6` / `leave_multicast_v6` require
  an interface index (not available from the 2-tuple address form OTP uses).
  Returns `{error, einval}` on IPv6 membership attempts.

- **`{tcp_passive, S}` on a `setopts`-forced active->0 transition**: OTP emits
  `{tcp_passive, S}` *synchronously* from `setopts` when an `{active, N}` delta
  drives the count to 0 from a previously-active state (e.g. `{active, true}`
  then `{active, 0}`, or `{active, 2}` then `{active, -2}`) -- the
  `packet_passive_message` call in `inet_drv.c:6972`. DREAM transitions the
  socket to passive (the `getopts` state is correct: `{active, false}`) but does
  not emit the `{tcp_passive, S}` mailbox message in this `setopts`-driven case.
  The *natural* `{tcp_passive, S}` -- the counter reaching 0 through active
  delivery -- works correctly (the scheduler's `drain` sets `emit_passive` when
  `Multi(n)` decrements to 0). The `setopts`-forced emission needs the option
  BIF (layer 6) to inject a passive notification into the owner's mailbox, which
  is a scheduler-layer (layer 7) concern -- the `socket_delivery` channel carries
  only `Data`/`Closed`/`Error`/`Framed`/`Datagram`, with no standalone passive
  marker. A cross-crate item, not fixable in `dreamvm-bif-inet` alone. Narrow
  edge: requires deliberately zeroing the active counter via `setopts` (vs the
  common natural decrement). Probed against OTP 29.0.1.

- **`{packet, asn1 | cdr | sunrm | fcgi | tpkt}` framing**:
  `sunrm`, `fcgi`, `cdr`, and `tpkt` are framed on both the passive `recv` and
  the active-mode delivery paths (`asn1` shares `sunrm`'s 4-byte-length framing);
  `{packet, line}`, `{packet, 1 | 2 | 4}` (length-prefix), and
  `{packet, http | http_bin}` are likewise framed on both paths. The active-mode
  reader (`drain_active_frames`) mirrors the passive `recv` framing exactly. See
  the resolved-gaps entries below.

- **`inet:getopts/2` + `inet:setopts/2` unknown-option strictness -- CLOSED**:
  OTP 29.0.1 returns `{error, einval}` from `getopts`/`setopts` when a queried
  name is not one `prim_inet` recognises (a single unknown name fails the whole
  call), but returns a VALUE for a recognised name it does not otherwise model
  and silently OMITS a recognised name whose kernel read is not applicable to
  the socket's family. DREAM now matches all three cases:
  - `setopts` rejects a truly-unknown `{Key, Val}` or non-`binary`/`list` bare
    atom with `{error, einval}` (`SetoptsEntry::Reject` via `otp_known_set_opt`);
    names OTP recognises but DREAM does not act on (`tos`, `ttl`, `ipv6_v6only`,
    ...) stay accepted.
  - `getopts` returns `{error, einval}` ONLY for a truly-unknown name
    (`GetoptOutcome::Unknown`). A recognised-but-unmodelled name is read live off
    the fd and returned as its OTP value (`ttl`, `reuseport`, `dontroute`,
    `broadcast`, `recvtos`, `recvttl`, `keepidle`, `keepintvl`, `keepcnt`;
    `pktoptions` -> `[]`), extending `KernelOptSnapshot`. A name whose read is
    not applicable to this socket family (`tclass` / `ipv6_v6only` / `recvtclass`
    on an IPv4 socket) is OMITTED (`GetoptOutcome::Omit` -> OTP's `{ok, []}`).
  Both VMs read the same kernel, so the live values byte-match OTP (the same
  shared-kernel argument as `recbuf`/`sndbuf`/`tos`). This closes the earlier
  deferral, which was correct that a strict getopts gate WITHOUT the known-option
  reads would einval where OTP returns a value -- the fix adds the reads rather
  than reverting the gate. Guards: `setopts_unknown_option_returns_einval`,
  `getopts_unknown_key_returns_einval`,
  `getopts_recognised_unmodelled_names_return_values_not_einval`. Probed against
  OTP 29.0.1 (`getopts(C,[ttl])` -> `{ok,[{ttl,64}]}`, `[tclass]` -> `{ok,[]}`,
  `[totally_unknown]` -> `{error,einval}`).

### Resolved gaps (v0.6 agent session)

- **`inet:monitor/1`, `inet:cancel_monitor/1`, `inet:info/1` on a DREAM socket
  resource** -- CLOSED (SNMP-agent sweep). OTP's `inet.erl` `monitor/1`,
  `cancel_monitor/1`, and `info/1` branch on `is_port(Socket)` (or the
  `{'$inet', _}` socket-module tuple); a DREAM socket is a `Resource`, so OTP's
  Erlang `inet.erl` falls through to `badarg` (`monitor`) /
  `function_clause` (`info`). The SNMP agent's UDP transport
  (`snmpa_net_if.erl:303`/`:308`) calls `inet:monitor(Socket)` and
  `inet:info(Socket)` at boot, so without these shadows the agent net_if
  process crashes at init and the whole agent fails to start. DREAM now shadows
  all three (`tcp.rs`, registered in `dispatch.rs`): `inet:monitor/1` returns a
  fresh reference for any DREAM socket resource (live TCP socket / listener /
  UDP socket, or a once-live closed handle), `badarg` for a non-resource;
  `inet:cancel_monitor/1` returns `false` for a reference (DREAM does not track
  these monitors, which is OTP's "monitor not found / already cancelled"
  answer), `badarg` for a non-reference; `inet:info/1` returns the OTP-shaped
  info map (`#{states, owner, links, monitors, memory, input, output,
  counters}`) with `states => [open]` / `[closed]` and the controlling pid.
  **Bounded gap:** `inet:monitor/1` returns a valid reference but does not yet
  deliver the `{'DOWN', MRef, port, Socket, Reason}` message on socket close
  (DREAM's `socket_delivery` carries active-mode datagrams, not arbitrary
  monitor DOWNs); the inet-driver I/O counters in `inet:info/1`
  (`input`/`output`/`counters`) are reported as zero since DREAM does not keep
  the C driver's byte/packet statistics. Both are purely informational for the
  SNMP agent (it `~p`-logs the info map and learns of a dead socket via its
  recv loop). With these the full live agent runtime works -- see the
  agent-runtime differential test. Tests: `inet_monitor_*`,
  `inet_cancel_monitor_*`, `inet_info_*` (unit), plus the cli
  `dream_snmp_agent_runtime_diff` integration test.

- **`{active, N}` positive-delta accumulation** -- CLOSED. OTP treats *every*
  `{active, N}` integer as a delta added onto the current active count, not an
  absolute set: `prim_inet:enc_opt_val` encodes any N in `[-32768, 32767]` as
  `INET_MULTI` and `inet_drv.c:6959` does `active_count += nval`. So
  `{active, 1}` followed by `{active, 2}` yields a count of **3**, not 2.
  DREAM previously routed non-negative N through an absolute set, so the
  accumulation was lost (`{active,1}` then `{active,2}` gave 2). Fixed: all
  integer values go through the delta path (`ParsedActiveOpt::Delta`); the
  negative-delta and clamp-to-passive behaviour is unchanged. Verified against
  OTP 29.0.1: set 1 -> `{active,1}`; set 2 -> `{active,3}`; set -1 ->
  `{active,2}`; `{active,true}` then `{active,2}` -> `{active,2}` (true resets
  the count to 0 first). Test: `setopts_active_positive_delta_accumulates`.

- **`{header, N}` option (get/set/recv/active)** -- CLOSED. Previously
  unrecognised: `setopts({header, N})` was accept-and-ignored and `getopts`
  omitted it. DREAM now stores `header` on `SoftOpts` (default 0), round-trips it
  via `getopts`, and applies it on the payload-building path. In *binary* mode
  the leading `N` bytes of each de-framed payload become a byte-integer list
  prefix: `[B0, .. | <<Rest>>]` when `len > N`, a full prefix with a `<<>>` tail
  when `len == N` (OTP `hsz <= len`), and a *proper* list when `len < N` (OTP's
  `hsz > len` short-circuit). A no-op in list mode (the whole payload is already
  a list) and when `N == 0`. Applied identically on the passive `recv` path
  (`recv_payload_term`) and the active-mode reader (`drain_active_frames` ->
  `binary_payload_with_header`), and to the de-framed payload under
  `{packet, 1 | 2 | 4 | line | ...}`. Differential against OTP 29.0.1 loopback
  (`gen_tcp:recv` + active delivery, len `>`/`==`/`<` N, list-mode no-op). OTP
  source: `INET_LOPT_HEADER` (`inet_drv.c:896`); the split in
  `tcp_reply_binary_data` / `inet_async_binary_data` (`inet_drv.c:2774`, `3182`).

- **`{deliver, port | term}`, `{high_watermark, N}`, `{low_watermark, N}`
  getopts round-trip** -- CLOSED. Previously omitted by `getopts` (OTP recognises
  and reports all three: defaults `{deliver, term}`, `{high_watermark, 8192}`,
  `{low_watermark, 4096}`). DREAM now stores them on `SoftOpts` and round-trips
  them via `getopts`. Store-only: DREAM models only the `term` delivery shape on
  its active-mode path and does not implement the driver's busy-port flow
  control, so `port` delivery and the watermark thresholds are not acted on (no
  DREAM consumer sets them). Differential against OTP 29.0.1 loopback.

- **Active-mode `list` / `binary` payload shape + `{packet, _}` active framing**
  -- already correct (verified this session). `{active, _}` delivery honours
  `{mode, list | binary}` (a charlist payload in list mode, a binary in binary
  mode) and reframes `{packet, 1 | 2 | 4 | line | http* | sunrm | fcgi | cdr |
  tpkt}` on the reader path exactly like passive `recv`. The earlier scope-doc
  claim that active delivery was "still raw for all packet modes" was stale.
  Differential against OTP 29.0.1 loopback (`{tcp, S, "hello"}` list payload,
  `{tcp, S, "hi"}` from a `{packet, 2}` list-mode frame).

- **`{packet, line}` and `{packet, 1 | 2 | 4}` passive-recv framing** -- CLOSED.
  Previously every `{packet, _}` mode was store-only: `getopts` round-tripped the
  value but `recv` always returned raw bytes, diverging from OTP, which reframes
  the `recv` return. `socket_recv_framed` (`resource.rs`) now carries a per-socket
  leftover buffer (`SocketInner::recv_buf`) and, for `{packet, line}`, splits on
  `\n` (delimiter included); for `{packet, 1 | 2 | 4}`, strips the N-byte
  big-endian length prefix and returns the payload. A positive `recv` length in a
  framed mode returns `{error, einval}` (OTP `prim_inet:recv0`); a partial frame
  left when the peer closes is discarded with `{error, closed}`. Differential
  against OTP 29.0.1 loopback.

- **`{packet, http | http_bin}` passive-recv framing** -- CLOSED. The HTTP
  token modes now parse ONE HTTP line per `recv` and return the OTP-shaped
  tuple instead of raw bytes: a request line -> `{http_request, Method, Uri,
  Version}` (Method an atom for a known method, a string otherwise; Uri one of
  `{abs_path,_}` / `{absoluteURI,Scheme,Host,Port,Path}` / `'*'` / `{scheme,_,_}`
  / a bare string); a status line -> `{http_response, Version, Status, Phrase}`;
  a header -> `{http_header, FieldNum, Field, Reserved, Value}` (Field a
  known-header atom with its 1-based bit14 `FieldNum`, or a string with
  `FieldNum 0`; Reserved the original-case name); the blank line -> `http_eoh`;
  a malformed line -> `{http_error, Line}` (original bytes incl. CRLF). `http`
  renders string fields as charlists, `http_bin` as binaries. The known-method
  and known-header atom tables are ported verbatim from OTP's
  `packet_parser.c` (`http_meth_strings[]` / `http_hdr_strings[]`); the parser
  lives in `http_parser.rs` and the per-socket parse state in
  `SocketInner::http_state` (mirroring OTP's `statep`). `http_eoh` resets the
  state to start-line -- there is NO implicit switch to raw, matching OTP 29.0.1
  (a consumer reads the body by setting `{packet, raw}` itself). A positive
  `recv` length is rejected with `{error, einval}` like the other framed modes.
  Differential against OTP 29.0.1 loopback (request line, all five URI forms,
  status line, known/unknown headers, http_eoh, http_error). The active-mode
  delivery path is framed identically: `{packet, http | http_bin}` under
  `{active, _}` delivers the parsed `{http, Socket, HttpPacket}` tuple (the
  `http` message tag, not `tcp`), sharing the same `http_parser.rs` parse as the
  passive `recv` (`SocketMessage::Framed { http: true, .. }`). Guard:
  `active_http_delivers_parsed_tuples`.

- **`multicast_if` (`IP_MULTICAST_IF`)** -- CLOSED. Implemented via
  `socket2::SockRef::set_multicast_if_v4` in `apply_udp_setopts_opt`. IPv4
  outbound interface is set via the kernel `setsockopt`; IPv6 still returns
  `{error, einval}` (no interface index from the 2-tuple form).
- **UDP `inet:getopts/2`** -- CLOSED. `bif_getopts_2` in `tcp.rs` now falls
  through to `udp::try_udp_active_mode` when the socket is not in `SOCKET_TABLE`,
  returning the live `{active, _}` state for UDP sockets.
- **`inet:port/1` / `inet:sockname/1` for UDP** -- CLOSED. Both BIFs now check
  `udp::try_udp_local_addr` as a final fallback after the TCP/listener paths,
  returning the bound address captured at `gen_udp:open` time.
- **Owner-EOL UDP sweep** -- CLOSED. `close_owned_udp_for_owner` is now called
  from `close_owned_ports` in `dreamvm-sched/src/lib.rs` alongside the TCP
  counterpart. A process that exits without calling `gen_udp:close/1` now
  releases its UDP sockets on exit.
- **`gen_tcp` / `gen_udp:controlling_process/2` -- owner gate (CLOSED) +
  mailbox flush (deferred)**: ownership transfer (`SocketState::set_owner`)
  and active-mode re-target (`socket_delivery::set_owner`) are done, and the
  OTP owner gate is now enforced: a transfer attempted by a process that is
  not the current owner returns `{error, not_owner}`
  (`inet.erl:4584,4623`). The caller pid is read from
  `async_bif::owning_pid_attribution()` on the scheduler slot; when either the
  current owner or the caller pid is unknown (off-slot unit tests, a socket
  whose owner was never recorded) the gate is skipped, matching the lenient
  caller-pid-absent stance used elsewhere. Still deferred: the
  `tcp_sync_input` / `udp_sync_input` flush of already-queued
  `{tcp,S,...}` / `{udp,...}` messages from the old owner's mailbox to the new
  owner -- that needs cross-process mailbox access, which lives in the
  scheduler above this crate's layer (a cross-crate item, not fixable in
  `dreamvm-bif-inet` alone). The acceptance path (`accept` ->
  `controlling_process/2` before `setopts({active, once})`) works correctly.
- **`inet:setopts/2` and `inet:getopts/2` on a closed socket (CLOSED)** --
  both BIFs now return `{error, einval}` when called on a closed TCP listener,
  closed TCP connected socket, or closed UDP socket, matching OTP 29.0.1
  behavior (probed directly). Previously DREAM returned `ok` / `{ok, [...]}`.
  The closed-socket guard checks all three live tables (TCP socket, TCP
  listener, UDP socket) explicitly. Backlog item: inet-option-strictness
  part (a). Parts (b) and (c) remain deferred.
- **Closed-handle + unconnected-handle error contract on the inspection /
  data-path BIFs (CLOSED)** -- `inet:sockname/1`, `inet:peername/1`,
  `inet:port/1`, `gen_tcp:recv/2,3`, `gen_tcp:send/2`, `gen_tcp:accept/1,2`,
  `gen_tcp:controlling_process/2`, and the `gen_udp:send/3,4` / `gen_udp:recv/2,3`
  counterparts now return an OTP-faithful **error value** instead of raising
  `badarg` when handed a handle that DREAM created and has since closed.
  Probed against OTP 29.0.1 (a closed handle is still `is_port/1`-true there, so
  the `gen_tcp`/`inet`/`prim_inet` wrappers take their normal clause and surface
  an error value, not a raised exception):

  | BIF (closed handle)        | OTP / DREAM result | OTP source |
  |----------------------------|--------------------|------------|
  | `sockname` / `peername` / `port` | `{error, einval}` | `prim_inet:ctl_cmd/3` `catch error:_ -> {error,einval}` |
  | `recv` / `send` / `accept` | `{error, closed}` | `gen_tcp.erl` `inet_db:lookup_socket/1` miss |
  | `controlling_process`      | `{error, closed}` | `gen_tcp.erl:1031` lookup miss |

  Unconnected-but-live handles also match OTP now: `peername` on a live TCP
  listener or a live (never-connected) UDP socket -> `{error, enotconn}`;
  `send`/`recv` on a live listener -> `{error, enotconn}`;
  `controlling_process` on a live listener -> `ok` (the prior code wrongly
  returned `{error, einval}` here -- never differentially confirmed; OTP returns
  `ok`). A resource that was *never* one of DREAM's sockets still raises
  (`badarg`); OTP `function_clause`s on a non-port, so both are in-family raised
  exceptions.

  Mechanism: the close paths flip the resource allocation's own closed bit
  (`ResourceRef::close`); the query BIFs consult `ResourceRef::is_closed` to tell
  "was a socket, now closed" from "never a socket". This rides the resource
  framework's per-allocation flag rather than a global key set -- no
  pointer-reuse hazard and no leak (the bit lives in the term's own `Arc`, freed
  when the GC collects the last reference). OTP sources:
  `erts/preloaded/src/prim_inet.erl` `ctl_cmd/3`; `lib/kernel/src/gen_tcp.erl`
  `send/2`, `recv/2`, `accept/1`, `controlling_process/2`.

### `prim_inet:open/{3,4}` -- permanent stub rationale

`prim_inet:open` in OTP calls `erlang:open_port({spawn_driver, Driver}, _)` --
the port-driver primitive that DREAM does not implement. All actual socket
creation in DREAM bypasses `prim_inet:open` via native BIFs (`gen_tcp:listen`,
`gen_tcp:connect`, `gen_udp:open`). No DREAM consumer reaches `prim_inet:open`
on the happy path: the one boot caller, `inet_config:set_hostname/0`'s
`inet_udp:open(0,[])` probe, is now intercepted upstream (routing to a real
in-VM UDP socket so the resolver domain default is OTP-correct -- see the
`inet_udp:open` boot intercept above), so it no longer falls through to this
stub when a runtime is present. The `{error, eafnosupport}` stub remains the
last-resort value (and the no-runtime boot fallback the `inet_udp:open`
intercept itself returns), keeping `set_hostname/0` from crashing if the probe
ever does fail. A real implementation would require the full port-driver host
-- a distinct, multi-crate infrastructure piece with no incremental version.

OTP source: `erts/preloaded/src/prim_inet.erl` `open/6:99-123`.

## The modern `socket` module (`socket` / `prim_socket`) -- native host (v0.7)

OTP 29 ships `esock` (the modern `socket` / `net` NIF surface, distinct from
`gen_tcp`/`gen_udp`/`inet`) **enabled by default**, so `socket:open/bind/
connect/listen/accept/send/recv/...` must work in DREAM to meet the v0.7
no-surprises bar. OTP backs this with `prim_socket` + `socket_registry`
(preloaded in ERTS) over the `prim_socket_nif.c` C NIF (~30k lines). Per ADR
0025 DREAM does **not** implement the C `erl_nif` ABI; instead `socket_nif.rs`
provides a **native Rust host** for the surface.

### Why intercept the `prim_socket` *public* API, not `nif_*`

`socket.erl` calls the `prim_socket` public functions (`prim_socket:open/4`,
`bind/2`, `connect/3`, `accept/2`, `send/4`, `recv/4`, ...) **cross-module**
(`call_ext`), which is exactly what DREAM's merged BIF table dispatches. Those
public functions then locally call `nif_*` -- and a *local* call bypasses BIF
dispatch (only a cross-module `call_ext` fires it, the same wrinkle the
`inet:gethostbyname_tm` intercepts documented above). So intercepting the
public functions is both what actually fires AND lets DREAM skip
`prim_socket.erl`'s `persistent_term`-backed encode tables (`enc_protocol`,
`enc_sockopt`, `enc_sockaddr`) entirely -- the native host parses the raw
Erlang arguments directly. The `nif_*` bodies stay `nif_error(notsup)`; they
are never reached on the intercepted path.

### Async stance (no `block_on` on a scheduler thread)

The wait-bearing ops -- `accept`, `connect`, `send`, `recv`, `sendto`,
`recvfrom`, and `shutdown` (write-side) -- return `NativeOutcome::Trap(future)`
via `trap_io`: the I/O future is driven on a tokio worker thread while the
scheduler parks the caller and resumes it with the final result. This composes
with `socket.erl` without DREAM delivering `{'$socket', _, select, _}`
messages: `socket.erl`'s driver clauses (`accept_deadline`, `connect_deadline`,
`recv_deadline`, `send_common_deadline_result`) accept a **direct**
`ok` / `{ok, _}` / `{error, _}` from the first NIF call -- the `select` /
`completion` async-message protocol is only entered when the NIF returns the
bare `select` / `completion` atom, which the native host never does.
Non-waiting ops (`open`, `bind`, `listen`, `close`, `setopt`, `getopt`,
`sockname`, `peername`) stay synchronous.

### Socket handle + table

`socket.erl` represents a socket as `{'$socket', SockRef}` and guards
`is_reference(SockRef)`, so the handle must be a real `reference()` (not a
`Resource` like the `gen_tcp` path). `open`/`accept` mint a fresh node-local
reference (the same `dreamvm_term::next_ref_counter` global counter as
`erlang:make_ref/0`) and key a process-global `HashMap` on the reference's id
words. Each slot holds a `socket2::Socket` (fresh/bound), a
`tokio::net::TcpListener` (after `listen`), split TCP read/write halves (after
`accept`/`connect`, so a parked `recv` never blocks a concurrent `send`), or a
`tokio::net::UdpSocket` (dgram, promoted at `bind`).

### Implemented surface (byte-verified against OTP 29.0.1)

- **TCP**: `open(inet|inet6, stream, tcp)`, `bind` (4-tuple addr + the `any` /
  `loopback` / `broadcast` atoms), `listen`, `accept`, `connect`, `send`,
  `recv` (`Length == 0` = "available", `Length > 0` = exactly-N), `close` +
  `finalize_close`, `shutdown`, `sockname`, `peername`.
- **UDP**: `open(inet, dgram, udp)`, `bind`, `sendto`, `recvfrom`, `close`,
  `sockname`.
- **Options**: `setopt({socket, reuseaddr}, _)` (applied to the raw socket
  pre-bind); `getopt({otp, domain})` (used by `socket:bind` for the `any` /
  `loopback` short forms), `getopt({socket, type | protocol})`. Other
  recognised options are accepted leniently; truly-invalid option shapes
  reject with `{error, {invalid, {socket_option, _}}}`.
- `cancel/3` -> `ok` (nothing to cancel; the native host completes ops via
  traps, never returning `select`).

Guard: `dreamvm-cli`'s `dream_socket_module_diff.rs` byte-compares a loopback
`socket:*` **TCP round-trip** (open/bind/listen/connect/accept/send/recv/close)
and a **UDP round-trip** (open/bind/sendto/recvfrom) against OTP 29.0.1, plus
the `gen_tcp {inet_backend, socket}` round-trip. Unit guards for the sockaddr
map encode/decode and reference keying live in `socket_nif.rs`.

### Remaining `notsup` (bounded gaps, honest degradation)

- `socket:info/0,1`, `socket:supports/0,1`, `socket:is_supported/_` -- still
  reach `nif_info` / `nif_supports` (local calls DREAM does not intercept), so
  they raise `error:notsup` / report the honest un-loaded state. The native
  host does not populate the `persistent_term` supports tables (it bypasses
  them).
- `socket:which_sockets/0,1` -- the native sockets are not registered with
  `socket_registry` (the C NIF's callback), so they are not listed.
- `socket:monitor/1` delivers no `{'DOWN', ...}` on native-socket close
  (`socket.erl`'s pure-guard argument validation is unaffected).
- `recvmsg`/`sendmsg`/`sendfile`/`ioctl`/`peeloff`/`sctp`, ancillary data,
  `nowait` / `Handle` (`select`) async mode, per-op `Timeout` fidelity (a
  trapped op blocks until completion, ignoring the BEAM-level deadline), and
  IPv6/local-domain beyond the tested paths -- not yet implemented.
- `net:*` (host/service name lookups via `prim_net`) -- not yet ported to a
  native `prim_net` host; `inet:*` name resolution (see `resolve.rs`) covers
  the equivalent lookups DREAM's consumers use today.

**`gen_tcp` / `gen_udp` `{inet_backend, socket}` -- works** independently:
DREAM's `gen_tcp:*` / `gen_udp:*` BIFs shadow the whole module, so the
`{inet_backend, socket}` option is a no-op and the round-trip rides the native
inet path (byte-identical to OTP). OTP source: `lib/kernel/src/socket.erl`,
`erts/preloaded/src/prim_socket.erl` (the public API + `nif_*` stubs).

## The modern `net` module (`net` / `prim_net`) -- native host (v0.7)

OTP 29's `esock` also ships the `net` module -- the protocol-independent
name / interface / service resolution surface (distinct from `inet`'s
`gethostbyname` path), a thin `net.erl` veneer over `prim_net.erl` and the
`prim_net_nif.c` C NIF. Enabled by default, so `net:*` must work in DREAM to meet
the v0.7 no-surprises bar. Per ADR 0025 DREAM does not implement the C `erl_nif`
ABI; `net_nif.rs` provides a native Rust host over the corresponding POSIX
syscalls, intercepting the `prim_net` **public** API (the cross-module
`call_ext` targets from `net.erl`; the local `nif_*` calls bypass BIF dispatch --
the same wrinkle as the `prim_socket` and `inet:gethostbyname_tm` intercepts).

### Implemented surface (byte-verified against OTP 29.0.1)

All entry points register `prim_net:*` BIFs; `net.erl` drives the veneer (arg
normalisation, the `getifaddrs` filter, the Windows fallbacks). Verified with
`dreamvm-cli/tests/dream_net_module_diff.rs`, which runs the whole surface on
both DREAM and OTP 29.0.1 on the same host and byte-compares (see the map-order
note below).

- `net:gethostname/0` -> `{ok, string()}` -- the raw (unshortened) OS hostname
  via `gethostname(2)`. (`inet:gethostname/0` truncates at the first dot; this
  one does not, matching `prim_net`.)
- `net:getaddrinfo/1,2` -> `{ok, [address_info()]} | {error, Reason}` --
  `getaddrinfo(3)` with **NULL hints**, exactly as `enet_getaddrinfo`, so the
  full per-socktype enumeration (`stream/tcp`, `dgram/udp`, `raw/ip`, and the
  `sctp` `stream`/`seqpacket` entries when a service is supplied) matches OTP
  verbatim, inet6-then-inet order and all. Each `address_info()` is
  `#{family, socktype, protocol, addr}`; `protocol` is emitted as the atom
  (`tcp`/`udp`/`sctp`/`ip`) directly -- `prim_net.erl` maps the NIF's integer via
  `prim_socket:p_get(protocols)`, which intercepting the public function
  bypasses. `EAI_*` codes map to OTP's error atoms (`enoname`, `eagain`,
  `esystem`, ...; default `einval`). **Traps**: `getaddrinfo` performs DNS and
  can block, so it offloads onto a tokio blocking thread via `trap_io`; a
  no-runtime (escript) caller resolves inline (no scheduler to starve).
- `net:getifaddrs/0,1` -> `{ok, [ifaddrs()]}` -- one map per `getifaddrs(3)`
  node (NOT grouped by name, unlike `inet:getifaddrs/0`):
  `#{name, flags, addr => sockaddr(), netmask => sockaddr(),
     broadaddr | dstaddr => sockaddr()}`, keys omitted when the kernel supplies
  no sockaddr (OTP `make_ifaddrs` drops `undefined`). `flags` uses the *real*
  `IFF_RUNNING` (not the `IFF_UP` emulation `inet:getifaddrs` uses), in OTP's
  `encode_ifaddrs_flags` order. An `AF_PACKET` node encodes the link-layer map
  (`family => packet`, `protocol`, `ifindex`, `hatype`, `pkttype`, `addr` binary)
  per `socket_util.c esock_encode_sockaddr_ll` (`hatype`/`pkttype` named for the
  types OTP names on Linux, integer otherwise). The `net:getifaddrs/1` family /
  flags filtering runs in `net.erl` over the raw list we return; `Extra`'s
  `netns` is ignored (no Linux netns support -- no DREAM consumer needs it).
- `net:if_names/0` -> `{ok, [{Index, Name}]}` via `if_nameindex(3)`;
  `net:if_name2index/1` via `if_nametoindex(3)` (an unknown name is
  `{error, enodev}` from `errno`); `net:if_index2name/1` via `if_indextoname(3)`
  (a miss is `{error, enxio}`).
- `net:getservbyname/1,2` / `net:getservbyport/1,2` -> `{ok, PortNumber}` /
  `{ok, Name}` via `getservbyname(3)` / `getservbyport(3)` (`/etc/services`);
  `Protocol == any` maps to a NULL protocol; a miss is `{error, einval}`. The
  non-reentrant calls are serialised under a module `Mutex` (glibc ships the
  `_r` forms but the `libc` crate does not expose them) so concurrent scheduler
  threads cannot race the shared static `servent` buffer.

The intercept stops at `prim_net`; the `net` module stays real bytecode
(guarded by `prim_inet_nif_shapes.rs`).

**Necessary FFI (ADR 0021).** `net_nif.rs` carries a module-scoped
`#[allow(unsafe_code)]` for the `getaddrinfo` / `getifaddrs` / `getservby*` /
`if_name*` / `gethostname` syscalls -- no safe Rust wrapper exposes their full
result shape (`tokio::net::lookup_host` collapses the per-socktype enumeration;
socket2 / rustix expose only typed socket options, not the interface / service
tables). Same audited, module-isolated pattern as `getifaddrs.rs` and
`raw_sockopt.rs`.

**Map key print-order (orthogonal term-printer gap, NOT in this crate).** DREAM's
`~p` prints small-map keys in term-sorted order; OTP prints them in its internal
flatmap order (e.g. a `sockaddr` map is `#{port,addr,family}` in OTP but
`#{addr,family,port}` in DREAM). The maps are semantically equal; the difference
is a pre-existing, systemic divergence in the shared `dreamvm-term` / `io`
printer, exposed for the first time by `net`'s map-returning surface. It is out
of `dreamvm-bif-inet`'s scope to fix; the differential test normalises map key
order (recursively) before comparing so it validates the `net` surface (keys,
values, list order/content) without tripping over the printer. **Flagged for the
term/io layer** -- any user who `~p`-prints a map whose OTP flatmap order is not
term-sorted sees a (cosmetic) key-order surprise.

OTP source: `lib/kernel/src/net.erl`, `erts/preloaded/src/prim_net.erl`,
`erts/emulator/nifs/common/prim_net_nif.c`,
`erts/emulator/nifs/common/socket_util.c`.

## Out of scope

### Out of domain

- TLS. Lives in `dreamvm-bif-ssl` (C2).
- Port driver mechanisms. Lives in `dreamvm-port`.

## Test strategy

- Integration tests: bind a local port; connect / send / recv / close over a
  real socket; verify the full round-trip. The UDP suite adds open / send /
  recv, hostname + service-name resolution, active-mode delivery, and
  multicast options. Argument-validation invariants (option shapes, bad
  `{active, _}` values, port ranges) are exercised with constructed inputs.
- **No differential oracle, and none is deferred.** Socket I/O is not
  deterministically reproducible against a live OTP node (kernel-assigned
  ports, non-deterministic accept/connect timing, OS resolver state), so the
  ADR 0008 oracle discipline does not apply here. The xtask oracle tooling
  intentionally has no `inet` generator. Behaviour that *is* fixed -- BIF
  return shapes, posix error atoms, `hostent` field types, option validation
  -- is pinned by the inline tests and cross-checked against OTP source
  citations in the code (`gen_tcp.erl`, `gen_udp.erl`, `inet.erl`,
  `prim_inet.erl`).

## Performance budget

- **Per-BIF call overhead**: O(1) dispatch via the hand-rolled `BifTable`
  (mirrors the rest of the BIF surface); MFA lookup is a `HashMap` hit at VM
  startup, then a function-pointer call per invocation.
- **Wait-bearing BIFs trap, they do not block.** `accept`, `connect`, `recv`,
  `send`, and the UDP send/recv + `gethostbyname` paths return
  `BifReturn::Trap(future)`: the I/O future is driven on a tokio worker thread
  while the scheduler parks the caller, so a parked socket op never occupies a
  scheduler slot. Non-waiting ops (`listen`, `close`, `peername`, `sockname`,
  `port`, bind) stay synchronous and use `std::net` types directly -- no
  `block_on` on a scheduler thread.
- **Reduction costs are fixed baselines, not proportional to payload size.**
  Each BIF charges a flat cost from `dispatch.rs`; precise per-byte accounting
  against the C `inet_drv` is a perf-bar item, not meaningful until measured
  against a realistic-N workload.
- **No DNS cache.** `gethostbyname` resolves fresh on every call via
  `getaddrinfo`, matching OTP, which deliberately does not cache hostnames in
  this path (`inet.erl:2416-2422`: caching breaks plug-and-play / DHCP
  scenarios). A positive cache would be a BEAM-visible divergence (stale
  answers after a resolver-state change), so DREAM does not add one.
- **Benchmarks**: no inet-specific criterion harness yet; the residual is a
  perf-bar item shared with the rest of the BIF surface.

## Runtime stance

I/O-bearing. TCP and UDP sockets require async I/O. Per ADR 0002, the BIF
surface is sans-io (terms in, terms out) but the backing implementation
uses `tokio::net` directly.

## Dependencies

- `dreamvm-term` (workspace dep). `Term`, `Repr`.
- `dreamvm-error` (workspace dep). `Exception`, `BifReturn`.
- `dreamvm-bif-macro` (workspace dep). The `#[bif]` registration macro.
- `dreamvm-bif-traits` (workspace dep). BIF surface traits.
- `dreamvm-resources` (workspace dep). `Resource<T>`, `ResourceRef`,
  `async_bif`, `socket_delivery`.
- `erly-symbols` (workspace dep). `Atom`.
- `inventory` (workspace dep). BIF registration collection (used by `#[bif]`).
- `tracing` (workspace dep). Trap / delivery diagnostics.
- `tokio` (workspace dep). `TcpListener`, `TcpStream`, `UdpSocket`,
  `lookup_host`.
- `socket2` (workspace dep). Multicast `setsockopt` operations not exposed by
  `std`/`tokio` (`IP_MULTICAST_IF`, membership).

## Implementation notes (A6)

- **Blocking stance (v0.5 K1: now trap, not block_on).** The wait-for-peer
  BIFs -- `accept/1,2`, `recv/2,3`, `send/2`, `connect/3` -- now **trap** via
  `trap::trap_io` (re-exported as `dreamvm_bif_inet::trap_io`, shared with
  `dreamvm-bif-ssl`): the BIF spawns a tokio driver task for its I/O future,
  registers the result channel in `dreamvm_resources::async_bif`, flags the
  trap, and returns a placeholder. The scheduler parks the caller and resumes it
  with the result. The non-waiting BIFs (`listen`, `close`, `peername`,
  `sockname`, `port`) stay synchronous `block_on` -- they do not wait on a peer.
  Off a scheduler slot (`async_bif::current_pid` is `None`: unit tests / HO-BIF
  re-entry) `trap_io` falls back to `block_on`. Convention:
  `docs/design/03-concurrency-run-loop.md`.
- **Arc-clone bridging.** `Resource<T>::with_value` gives `&T` inside a
  closure. Futures borrowing `&T` cannot escape. `ListenerState` and
  `SocketState` expose `clone_inner()` which clones the inner
  `Arc<Mutex<...>>`, allowing async I/O to be driven outside the closure (now
  inside the trap driver task).
- **Shared TCP resource tables.** `LISTENER_TABLE` and
  `SOCKET_TABLE` are now `OnceLock<Mutex<HashMap<usize, Resource<T>>>>` (were
  `thread_local!`). The trap driver task runs on a tokio worker thread, not the
  scheduler thread, and must register the accepted/connected socket + build the
  `{ok, Socket}` result itself; a thread-local table is invisible to it. This is
  the `Arc<Mutex<...>>` migration the prior note anticipated for multi-threaded
  scheduling. UDP resources use the per-VM `UdpRegistry`; the TCP and `socket`
  tables remain process-wide and are separate migration seams.
- **BIF dispatch.** `BIF_REGISTRY: &[BifEntry]` + `BifTable` +
  `BifResolver` trait in `dispatch.rs`. One macro-generated shim per BIF;
  the registry now covers the `gen_tcp:*` / `inet:*` TCP surface plus the
  v0.6 `gen_udp:*`, `inet:gethostbyname/{1,2}`, and `prim_inet:*` stub
  entries (~30 entries; the registry is the source of truth for the count).

## Definition of done (v0.4 A6) -- complete

- `gen_tcp` + `inet` BIF list implemented. The v0.4 surface (listen, accept,
  connect, send, recv, close, controlling_process, setopts, getopts, peername,
  sockname, port) shipped; v0.5/v0.6 added the trap stance, `gen_udp:*`,
  `inet:gethostbyname/{1,2}`, multicast options, and the `prim_inet:*` stubs.
  `dispatch.rs::BIF_REGISTRY` is the authoritative list (~30 entries).
- Integration tests exercising listen/accept/connect/send/recv/close,
  peername/sockname, setopts/getopts, port query, the UDP round-trip, and
  hostname/service-name resolution. The inline suites in `tcp.rs` and `udp.rs`
  are the authoritative count (`cargo test -p dreamvm-bif-inet`).
- Layer 6 confirmed; check-layers green.
- Scope doc at `Status: ready`.
- All five preflight gates green.

## A6 v0.5 follow-ups -- landed

These were the v0.4 limitations the A6 follow-up chunk resolved.

- **Read/write half split (done).** `SocketState` now splits the `TcpStream`
  into an `OwnedReadHalf` and an `OwnedWriteHalf` (`TcpStream::into_split`),
  each behind its own `Arc<Mutex<...>>`. `socket_recv` locks only the read
  half and `socket_send` locks only the write half, so a parked `recv` no
  longer blocks a concurrent `send`. Covered by
  `send_proceeds_while_recv_is_blocked`.

- **Drop-on-drop close (done).** Closing a socket is driven by dropping its
  owned halves: when the last `Arc` clone of a half drops, the OS fd closes.
  `gen_tcp:close/1` takes the halves explicitly for a deterministic close; a
  process that exits without `close/1` still releases the fd once the last
  clone drops. `ListenerInner` carries an explicit `Drop` for a deterministic
  listener close. Covered by `dropping_socket_resource_closes_the_fd`. (The
  thread-local table still pins a clone until `close/1` removes it -- see the
  `ResourceTable` deferral below.)

- **Async DNS hostnames (done).** `gen_tcp:connect/3` now resolves string/atom
  hostnames (`"localhost"`, `"db.example.com"`) via `tokio::net::lookup_host`
  (no new dependency -- tokio's `net` feature). IP literals and `{A,B,C,D}` /
  `{A..H}` tuples still resolve with no DNS. An unresolvable name returns
  `{error, nxdomain}` (OTP `inet:format_error(nxdomain)`). Covered by
  `connect_resolves_localhost_hostname` and
  `connect_unresolvable_hostname_returns_nxdomain`.

- **`gen_tcp:controlling_process/2` (owner re-target + owner gate done).**
  The BIF records the new controlling process pid on the socket resource
  (`SocketState::set_owner`), validates `(socket, pid)` / unknown-handle
  (`{error, einval}`), and enforces the OTP owner gate
  (`{error, not_owner}` when the caller is not the current owner) using the
  caller pid from `async_bif::owning_pid_attribution()`, per OTP
  `inet.erl:4584` (`tcp_controlling_process/2`). Covered by
  `controlling_process_records_new_owner`,
  `controlling_process_by_non_owner_returns_not_owner`,
  `controlling_process_by_owner_succeeds`, and the bad-arg / unknown-socket
  tests. The remaining `tcp_sync_input` mailbox flush is a cross-crate
  scheduler item (see below).

## v0.5 -- active-mode socket-message delivery (A7, done)

`inet:setopts({active, once | true | N})` now arms active-mode delivery.
`setopts` spawns a tokio reader task over the socket's read half (A6's
`OwnedReadHalf`); the task pushes `SocketMessage::{Data, Closed, Error}` onto a
`std::sync::mpsc` channel held in the process-global
`dreamvm_resources::socket_delivery` registry (layer 5 -- the lowest crate the
producer here at L6 and the scheduler at L7 both depend on; see that module's
docs for the layer justification, and why the registry could not sit beside
`PortTable` in `dreamvm-port` at L7). The scheduler's `run_one`
(`dreamvm-sched`) drains the registry each slot, applies the active-mode state
machine (`once` -> 1, `N` -> N then `{tcp_passive, S}`, `true` -> continuous;
matching `inet_drv.c:1554` `INET_CHECK_ACTIVE_TO_PASSIVE`), converts each to
`{tcp, Socket, Data}` / `{tcp_closed, Socket}` / `{tcp_error, Socket, Reason}`,
delivers it to the controlling process's mailbox, and unparks a parked owner.
`getopts` now reports the live `active` state. `gen_tcp:close/1` deregisters the
socket (and signals the reader to stop via a shutdown `Notify`, so a close
issued while the reader is parked in `read().await` does not deadlock on the
read-half lock).

Arming requires a recorded owner. The owner is set by `controlling_process/2`
(the accept -> handler handoff Bandit / Thousand Island performs before
`setopts({active, once})`), which the acceptance path uses.

### Still deferred (cross-crate scheduler integration)

- **`controlling_process/2` `tcp_sync_input` flush.** The OTP owner gate
  (`{error, not_owner}`) is now enforced -- the caller pid is available on the
  scheduler slot via `async_bif::owning_pid_attribution()`, so no `BifFn`
  signature change was needed. What remains deferred is the flush of
  already-queued `{tcp, Socket, _}` / `{udp, ...}` messages from the old
  owner's mailbox to the new owner (`inet:tcp_sync_input/3` /
  `udp_sync_input/2`): that needs cross-process mailbox access, which lives in
  the scheduler (`dreamvm-sched`) above this crate's layer. It cannot be fixed
  in `dreamvm-bif-inet` alone and is a cross-crate item for the scheduler.
  Recording the owner + the owner gate + arming active mode covers the
  acceptance path; the flush is additive hardening.

- **Active mode armed with no recorded owner.** If `setopts({active, _})` is
  issued before any `controlling_process/2` (a process that accepts and goes
  active without a handoff), no owner is known, so the option is accepted but no
  reader is armed -- same caller-pid gap. The handoff path the acceptance test
  uses always records the owner first.

- **Resource tables keyed by `ResourceRef::as_ptr()`.**
  `LISTENER_TABLE` and `SOCKET_TABLE` in `tcp.rs` are `OnceLock<Mutex<HashMap>>`
  so trap driver tasks can register accepted sockets. UDP uses a per-VM typed
  registry. The TCP tables still need equivalent VM ownership.

## Owner-EOL sweep -- `close_owned_sockets_for_owner` (task #63)

`pub fn close_owned_sockets_for_owner(owner: &dreamvm_term::Pid, handle: &tokio::runtime::Handle) -> usize`
(in `crates/dreamvm-bif-inet/src/tcp.rs`, re-exported from `crates/dreamvm-bif-inet/src/lib.rs`)
is called by the scheduler's `close_owned_ports` on process exit. It
scans `SOCKET_TABLE` and `LISTENER_TABLE` and, for every entry whose
recorded owner pid matches the dying process:

1. Deregisters active-mode delivery (`socket_delivery::deregister(id)`)
   so the reader task stops on its next send.
2. Closes the OS fd via `socket_close` / `listener_close` on the inner
   `Arc<Mutex<...>>` handles (the same path as `gen_tcp:close/1`).
3. Removes the table entry, dropping the table's `Resource<T>` clone.

Once the table entry is removed the GC's last-reference gate in
`ForceCloseResourceDropHook` can fire when the final user-space term is
collected, freeing the `ResourceInner` allocation.

This is the socket counterpart of `PortTable::close_ports_for_owner` --
the `erts_do_exit_process` socket-release that ports already have. A
process that crashes or is killed while holding a socket without calling
`gen_tcp:close/1` now releases the fd on exit rather than leaking it
forever (the resource table's clone would otherwise keep `strong_count
>= 2` indefinitely, blocking the GC hook from ever closing it).

**`controlling_process/2` safety**: sockets handed off via
`gen_tcp:controlling_process/2` have their owner re-targeted to the new
pid (`SocketState::set_owner`). The sweep compares against the dying
pid, so a handed-off socket is not closed when the original acceptor
exits -- only when the new owner exits. This is the Bandit /
Thousand-Island handoff contract: the acceptor exiting does not tear
down a live connection.

**No double-close**: a socket already closed via `gen_tcp:close/1` is
no longer in the table. `socket_close` / `listener_close` are idempotent
regardless.

**Performance**: O(n) scan per process exit (n = total live sockets +
listeners); the tables are keyed by `Arc`-pointer, not by owner pid.
Fine for v0.5 connection counts; a future owner->keys index is the perf
follow-up if exit-time scans appear in profiles.

## Post-v0.4 audit additions

- **iodata accepted in `gen_tcp:send/2`**: send now accepts iodata (nested
  binary/list) in addition to a flat binary; matches OTP's `gen_tcp:send/2`
  which calls `erlang:iolist_to_binary` before the OS write.
- **Atom and tuple addresses in `connect/3,4`**: the host argument now accepts
  `'localhost'` atom and `{byte,byte,byte,byte}` tuple IPv4 forms in addition
  to dotted-string binary; matches OTP's `inet_parse:address` shape set.
- **Service-name port atoms**: port arguments that are atoms (e.g., `http`,
  `https`) are resolved to their numeric port via `getservbyname`; matches OTP
  `inet:getservbyname/2`. Updated (v0.6 Task B): resolution now parses
  `/etc/services` on first call (cached in `OnceLock<HashMap<String, u16>>`),
  falling back to a built-in table. Case-insensitive. Covers all names in the
  standard `/etc/services` file rather than the previous 10-name static list.
- **Live `peername`/`sockname`**: `inet:peername/1` and `inet:sockname/1` now
  query the kernel address from the live socket handle; the v0.4 stubs
  returned placeholder tuples.
- **`recv(_,0)` drains buffered data**: `gen_tcp:recv(Socket, 0)` drains all
  available bytes (OTP semantics); the v0.4 stub raised badarg on a zero
  length argument.

## NIF-surface shape sweep (v0.6)

A systematic sweep of all 30 registered BIFs compared against OTP 29.0.1
`erts/preloaded/src/prim_inet.erl`, `lib/kernel/src/gen_tcp.erl`,
`lib/kernel/src/inet.erl`, and live OTP probes.

### `prim_inet:async_accept/2` -- shape bug fixed + per-listener ref counter

**Bug**: DREAM returned `{ok, ErlangRef}` (a 3-word Erlang reference) where OTP
returns `{ok, Integer}` (a u16 counter).

**Root cause**: `mint_async_ref()` created a full `erly_symbols::Ref` term.

**Fix**: replaced with a u16 counter. The return is now
`Term::from(async_ref as i64)`. The `{inet_async, LSock, Ref, Result}` completion
message uses the same integer as the correlation id -- matching OTP's
`prim_inet.erl:async_accept/2` wire decode: `{ok, [R1,R0]} -> {ok, ?u16(R1,R0)}`.

**Why peer.erl was silent**: `peer.erl` uses `{inet_async, LSock, _Ref, {ok, Socket}}`
with a wildcard `_Ref`, so the shape mismatch did not break anything at runtime,
but violated the OTP contract.

#### Per-listener async-ref counter

The async-ref counter is **per listen socket**, not process-global. It lives on
`ListenerState` (`ListenerState::next_async_ref`), an `AtomicU16` initialised to
0 per listener; each `async_accept/2` on a given listener mints the next value
from *that listener's* counter (post-increment, wrapping at `u16::MAX`).

OTP keeps the counter per descriptor: `desc->op_ref`, minted via
`#define NEW_ASYNC_ID(desc) ((desc)->op_ref++ & 0xffff)`
(`erts/emulator/drivers/common/inet_drv.c`; `op_ref` is `int`, init `0` in
`inet_start`, post-increment masked to a u16 wire value). So two distinct
listen sockets have **independent** ref sequences -- both start at 0 -- and the
refs in `{inet_async, L1, N, _}` and `{inet_async, L2, N, _}` for different
listeners never collide by sharing a global counter. The uniqueness contract is
*within a single listen socket's outstanding async ops*.

An earlier DREAM implementation used one process-global `AtomicU16` shared across
all listeners, which let two listeners draw values from the same sequence. That
is fixed: the counter moved from a `static AtomicU16` in `tcp.rs` to a field on
the listener resource.

**OTP 29.0.1 probe**:
```
{ok,A}=gen_tcp:listen(0,[]), {ok,B}=gen_tcp:listen(0,[]),
prim_inet:async_accept(A,0) -> {ok,0}   % A's own sequence
prim_inet:async_accept(A,0) -> {ok,1}   % increments per call on A
prim_inet:async_accept(B,0) -> {ok,0}   % B's OWN sequence (not 2)
```

Tests: `async_accept_mints_distinct_refs` (per-listener increment),
`async_accept_per_listener_refs_are_independent` (two listeners' sequences are
independent, both start at 0), and `async_accept_delivery_carries_per_listener_ref`
(each delivered `{inet_async, L, Ref, _}` echoes its own listener's ref).

### Verified-correct BIFs (no divergence found)

| BIF | OTP return shape | DREAM return shape | Status |
|-----|------------------|--------------------|--------|
| `gen_tcp:listen/2` | `{ok, #Port}` | `{ok, Resource}` | Resource instead of Port (intentional; see `prim_inet:open` rationale above) |
| `gen_tcp:accept/1,2` | `{ok, #Port} \| {error, Reason}` | `{ok, Resource} \| {error, Reason}` | correct |
| `gen_tcp:connect/3,4` | `{ok, #Port} \| {error, Reason}` | `{ok, Resource} \| {error, Reason}` | correct |
| `gen_tcp:send/2` | `ok` (bare atom) | `ok` | correct |
| `gen_tcp:recv/2,3` | `{ok, Binary} \| {error, Reason}` | `{ok, Binary} \| {error, Reason}` | correct |
| `gen_tcp:shutdown/2` | `ok \| {error, Reason}` | `ok \| {error, Reason}` | correct |
| `gen_tcp:close/1` | `ok` (bare atom) | `ok` | correct |
| `inet:setopts/2` | `ok \| {error, einval}` | `ok \| {error, einval}` | correct |
| `inet:getopts/2` | `{ok, [{Name,Val},...]} \| {error, Reason}` | same | correct |
| `inet:peername/1` | `{ok, {{A,B,C,D}, Port}}` | same | correct |
| `inet:sockname/1` | `{ok, {{A,B,C,D}, Port}}` | same | correct |
| `prim_inet:async_accept/2` | `{ok, Integer}` | `{ok, Integer}` | **fixed** (was `{ok, Ref}`) |

Shape-pinning tests added for all priority BIFs in `tcp.rs`
(`shape_listen_returns_ok_resource`, `shape_close_returns_bare_ok_atom`,
`shape_send_returns_bare_ok_atom`, `shape_recv_returns_ok_binary`,
`shape_peername_returns_ok_addr_port_tuple`,
`shape_sockname_returns_ok_addr_port_tuple`,
`shape_async_accept_returns_ok_integer_not_ref`).

## Active-mode owner-check (v0.6 Task D -- landed in dreamvm-sched)

`deliver_async_io_messages` in `dreamvm-sched/src/lib.rs` now checks that the
socket owner is still alive before delivering active-mode messages. A delivery
to a dead owner is silently dropped (matching OTP's behavior and what the port
message loop already does). The socket itself is closed by the
`close_owned_sockets_for_owner` call on the process-exit path; the delivery
guard prevents spurious mailbox writes after the process has exited.

## VM-owned `statistics(io)` accounting

TCP listeners capture the active VM's `IoAccounting` handle and pass it to
accepted sockets. TCP connect and UDP open capture the handle before any future
or reader task is spawned. Passive and active receive paths and every send path
therefore update the originating VM even when completion runs on a worker
thread. `inet:getstat` remains per socket; the VM handle backs only the
node-wide `statistics(io)` aggregate.
