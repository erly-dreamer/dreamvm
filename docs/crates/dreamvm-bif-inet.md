# `dreamvm-bif-inet`

Layer: 6 (see `crates/xtask/src/check_layers.rs`)

## Responsibilities

`dreamvm-bif-inet` implements DREAM's native networking host for OTP 29's
`prim_socket`, `prim_net`, `inet`, `gen_tcp`, and `gen_udp` surfaces on
`dreamvm-core-bif` (`src/core_inet.rs`):

- Create, bind, connect, listen, accept, send, receive, configure, and close
  TCP, UDP, and Unix-domain sockets via `CoreSocketRegistry`.
- Back OTP 29's `prim_socket` reference-handle, option table, and
  `{$socket, SockRef, select, SelectHandle}` / `abort` protocol so loaded
  `socket.beam`, `gen_tcp_socket.beam`, `gen_tcp.beam`, `gen_udp.beam`, and
  `ssl.beam` run unmodified.
- Implement `prim_net` host, service, and network interface enumeration, and
  the DNS resolver configuration `inet_config` reads. OTP's own `inet.erl`
  serves `inet`'s lookups through the classic driver in `dreamvm-port`.
- Encode the classic `tcp_inet` and `udp_inet` drivers' service and interface
  replies (`inet_drv_ctl`: `getservbyname`, `getservbyport`, `getiflist`,
  `ifget`, `ifset`, `getifaddrs`) so `dreamvm-port` needs no FFI of its own.
- Confine raw POSIX socket option and resolver FFI to two small audited modules
  (`src/raw_sockopt.rs` and `src/net_nif.rs`) while keeping `src/core_inet.rs`
  at `#![forbid(unsafe_code)]`.

TLS runs as OTP's `ssl.beam` bytecode over this crate's sockets and
[`dreamvm-bif-crypto`](dreamvm-bif-crypto.md). Erlang distribution wire framing
lives in `dreamvm-distribution`. VM composition roots attach a per-VM
`CoreSocketRegistry` onto `BifCtx::socket_subsystem`
(`CoreBifEnv::socket_subsystem`, resolved per VM without process-global custom
registry locks), give it a process liveness query
(`set_process_liveness`, so control passed to a dead process closes the socket
as in OTP) and a sendfile source lookup (`set_sendfile_source_lookup`, for
`socket:sendfile` over both host descriptors and immutable bundled archive
bytes; see [Embedded asset sendfile](../design/embedded-asset-sendfile.md)),
query host resolver configuration via `resolver_identity()`
(`ResolverIdentity`), and retain static BIF registrations via
`dreamvm_bif_inet::core_bif_link_anchor()`.

## Architecture and module layout

- **`src/core_inet.rs` (`#![forbid(unsafe_code)]`)**: owns `CoreSocketRegistry`,
  two-state `ColdRef`-custodied socket slots inside `SharedColdResourceTable`
  (closing the OS descriptor immediately on `socket:close/1` or controller exit
  while retaining compact `ClosedCoreSocketInfo` only until GC sweeps the last
  BEAM `$socket` handle), per-isolate network capability policies
  (`CoreNetPolicy`: `Disabled`, `VirtualChannels`, and `EgressAllowlist` over
  `IpCidr` prefix and port ranges denying `bind`/`listen`/raw descriptors unless
  permitted), non-blocking poll/select readiness integration with `CoreBifEnv`,
  thread-local scratch single-shot `recv`/`recvfrom`/`recvmsg` fast paths and
  direct-`Young` contiguous charlist construction,
  packet framing (`raw`, `1`, `2`, `4`, `line`, `asn1`, `cdr`,
  `sunrm`, `fcgi`, `tpkt`, `http`, `http_bin`, `httph`, `httph_bin`), active
  (`false`, `true`, `once`, `N`) and passive delivery, controlling-process
  transfer and owner-exit cleanup, and all `prim_socket:*`, `prim_net:*`, and
  `inet:*` `CoreBifRegistration` entries.
- **`src/core_inet/ancillary.rs`**: encodes received control messages and
  message flags as OTP's `msg_recv()` `ctrl` and `flags` terms, and encodes
  `sendmsg`/`sendmmsg` `ctrl` lists as host control bytes.
- **`src/core_inet/requests.rs`**: OTP's per-socket request queues. Each
  socket has one current reader, writer, and acceptor; a process that calls
  during another's turn waits in arrival order and is answered `select`
  without touching the descriptor. The turn passes on when the current
  operation finishes without re-arming, is cancelled, or its process dies,
  and a failure aborts the waiting requestors with its reason. The poll
  reactor only watches the selects these queues arm.
- **`src/inet_drv_ctl.rs`**: the `inet_drv.c` reply bytes for
  `INET_REQ_GETSERVBYNAME`, `GETSERVBYPORT`, `GETIFLIST`, `IFGET`, `IFSET`,
  and `GETIFADDRS`, as safe Rust over `raw_sockopt`'s `ioctl` calls and
  `net_nif`'s `servent` and `getifaddrs(3)` queries.
- **`src/resolve.rs`**: parses `/etc/resolv.conf`, `/etc/hosts`, and environment
  overrides into `ResolverIdentity` snapshots mirroring OTP's `inet_config`.
- **`src/socket_nif/` (`capability.rs`, `errno.rs`, `option_tables.rs`)**: owns
  `socket:supports/0,1,2` capability tables, POSIX `errno` atom mapping, and
  `prim_socket` compact `(level, opt)` protocol/option tables.
- **`src/socket_ioctl.rs` and `src/sctp_sys.rs`**: safe `ioctl` request and flag
  tables (`IOCTL_REQUESTS`, `IOCTL_FLAGS`) with the interface request logic
  over `raw_sockopt`'s syscalls, and `IPPROTO_SCTP` option numbers.
- **`src/core_inet/ioctl.rs`**: `prim_socket:nif_ioctl/2,3,4`, decoding
  interface names, addresses, and flag maps and encoding OTP's results.
- **`src/raw_sockopt.rs` and `src/net_nif.rs`**: narrow ADR 0021 FFI seams for
  raw `setsockopt`/`getsockopt` byte buffers, `getsockname`/`getpeername`
  address bytes, `recvmsg`/`recvmmsg`/`sendmsg`/
  `sendmmsg` with control-message headers, interface `ioctl` requests, and
  POSIX `getnameinfo`,
  `getservbyname`, `getservbyport`, and `getifaddrs` queries.
  `raw_sockopt::in_network_namespace` also runs a closure on the calling thread
  inside a network namespace file and moves the thread back, through rustix's
  safe `setns(2)` wrapper, for the classic driver's `{netns, Path}` option.

## Compatibility notes

### Classic inet behavior

Classic `gen_tcp`, `gen_udp`, and `inet` operations preserve OTP 29 observable
semantics:

- Controlling-process transfer (`controlling_process/2`) validates caller
  ownership (`{error, not_owner}`), migrates queued active messages in order,
  and rebinds owner-exit cleanup to the recipient PID.
- Active `once` delivers a single packet or datagram before transitioning back
  to `passive`; counted active `N` decrements to zero and emits
  `{tcp_passive | udp_passive, Socket}`.
- Packet framing enforces `packet_size` and `line_length` bounds before payload
  allocation, returning `{error, emsgsize}` on oversize frames.
- `socket:open(FD, Opts)` adopts a caller descriptor: by default a fresh
  duplicate the socket owns, or with `dup => false` the caller's own
  descriptor, which closing the socket leaves open. Domain, type, and protocol
  come from the descriptor, falling back to `Opts`.

## Unsafe code

`Cargo.toml` sets `unsafe_code = "deny"` and permits `#![allow(unsafe_code)]`
only in two necessary-FFI modules (ADR 0021):

- `src/raw_sockopt.rs`: arbitrary-payload `setsockopt(2)` and `getsockopt(2)`
  calls using `BorrowedFd` ordinals and bounded byte slices, `getsockname(2)`
  and `getpeername(2)` into zeroed `sockaddr_storage` (rustix's safe wrappers
  hand back a `SocketAddrAny` whose Unix-domain conversion panics on a path
  that fills `sun_path`, and socket2 exposes the bytes only through a raw
  pointer), and the
  `recvmsg(2)`, `recvmmsg(2)`, `sendmsg(2)`, and `sendmmsg(2)` calls with their
  `cmsghdr` layout, `ioctl(2)` with `struct ifreq`, `int`, and
  `struct ifconf` arguments, and the `dup` and non-owning wrap of a
  caller-supplied descriptor number for `socket:open/2`. Descriptors received with `SCM_RIGHTS` stay open
  and appear only as integers in `ctrl` data, as in OTP;
- `src/net_nif.rs`: POSIX `getnameinfo(3)`, `getservbyname(3)`,
  `getservbyport(3)`, `if_nameindex(3)`, and `getifaddrs(3)` calls behind safe
  owned Rust return values.

`src/core_inet.rs` and `tests/core_inet_otp29.rs` carry `#![forbid(unsafe_code)]`.

## Dependencies

- `dreamvm-core-word` (layer 4), `dreamvm-core-heap` (layer 5), and
  `dreamvm-core-bif` (layer 5): term words, region builders, cold handles, and
  `CoreBifRegistration`.
- `erly-symbols`, `socket2`, `rustix`, `nix`, `libc`, and `inventory`.

## Verification

- `tests/core_inet_otp29.rs` exercises TCP, UDP, Unix-domain sockets,
  `prim_socket` select/abort workflows, socket options, interface queries, and
  name/service lookups against pinned OTP 29.0.5.
- Unit tests in `address.rs`, `resolve.rs`, `net_nif.rs`, and
  `socket_nif/capability.rs` test parser and capability edge cases.
- CLI differentials (`dream_inet_*`, `dream_socket_*`, `dream_net_*`) verify
  end-to-end OTP `gen_tcp`, `gen_udp`, `socket`, and `ssl` stacks.

```bash
mise exec -- cargo nextest run -p dreamvm-bif-inet
```
