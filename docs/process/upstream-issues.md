# Upstream issues

This register collects findings that DREAM should report to an upstream
project. Keep an entry after it is filed so maintainers can find the public
discussion and the compatibility behavior DREAM carries. Remove it only after
the fix ships in a release DREAM supports and no compatibility work remains.

Each entry has one of these statuses:

- `noted`: reduced and worth reporting, but no public issue is linked yet;
- `filed: URL`: reported upstream; or
- `fixed: release`: fixed in a released upstream version.

Surprising behavior that downstream code must account for, including behavior
that is not an upstream bug, belongs in
[Upstream footguns](upstream-footguns.md). Some findings belong in both files.

## Rustler

### `ResourceArc::make_binary` does not enforce its claimed selector lifetime

- **Project / module:** `rusterlium/rustler`,
  `src/resource/arc.rs::ResourceArc::make_binary`
- **Found while:** implementing safe resource-backed binaries in DREAM's
  Rustler 0.37.4 compatibility shim.
- **Status:** noted
- **Reference release:** Rustler 0.37.4

The safe method uses `F: FnOnce(&'a T) -> &'a [u8]`, where `'a` is selected for
the individual call. A closure can ignore the resource and return an unrelated
captured local slice by choosing a sufficiently short `'a`. ERTS then retains
that pointer behind the resource binary even though the resource does not own
the pointed-to storage.

A higher-ranked bound,
`F: for<'a> FnOnce(&'a T) -> &'a [u8]`, enforces the documented relationship:
the result must be valid for every borrow lifetime of `T`. DREAM uses that
stronger safe signature and compile-checks rejection of the captured-local
case. The unchecked helper remains outside DREAM's safe shim. Report this
upstream with the reduced compile example and proposed higher-ranked signature.

## rustix

### `SocketAddrUnix` conversion panics on a path that fills `sun_path`

- **Project / module:** `bytecodealliance/rustix`,
  `src/backend/linux_raw/net/read_sockaddr.rs::read_sockaddr_unix`
- **Found while:** reading peer names in DREAM's classic inet driver.
- **Status:** noted
- **Reference release:** rustix 1.1.4; still present in 1.1.6

Linux lets `bind(2)` take a filesystem path of all 108 `sun_path` bytes with
no NUL. `getsockname(2)` and `getpeername(2)` then report an address length of
111, one past `sockaddr_un`, because the kernel stores the NUL it adds after
`sun_path`. `SocketAddrUnix::try_from(SocketAddrAny)` assumes the NUL lies
inside `sun_path`: it indexes `sun_path[108]` and panics in safe code on a
valid kernel-reported address. A `SocketAddrUnix::new` of the same 108-byte
path, which rustix accepts, also panics when converted to `SocketAddrAny` and
back, at the `assert_eq!` on the byte before the reported end. Reduced
reproduction: bind a datagram socket to a 108-byte path built with
`SocketAddrUnix::new`, then convert `rustix::net::getsockname`'s result with
`SocketAddrUnix::try_from`. Reading the path up to the first NUL within
`min(len - offsetof(sun_path), sizeof(sun_path))` bytes, as `inet_drv.c`
does, would fix both. DREAM reads these addresses itself; see
[Upstream footguns](upstream-footguns.md).

## Erlang/OTP

### Converting `-2^59` as a float yields a non-canonical bignum

- **Project / module:** `erlang/otp`, `erts/emulator/beam/erl_bif_guard.c`
  (`double_to_integer`)
- **Found while:** aligning DREAM's small-integer range with OTP's 60 bits.
- **Status:** noted
- **Reference release:** OTP 29.0.5

`double_to_integer` keeps a float as a small only when
`x > (double) (MIN_SMALL - 1)`. `MIN_SMALL - 1` is not representable and rounds
to `-2^59`, which is `MIN_SMALL` itself, so `-576460752303423488.0` fails the
strict test and becomes a one-limb bignum:

```erlang
R = round(-576460752303423488.0), S = -576460752303423488,
{R =:= S, R == S, erts_debug:flat_size(R), R + 0 =:= S}.
%% {false,false,2,false}, while term_to_binary(R) =:= term_to_binary(S)
```

`round/1`, `trunc/1`, `floor/1` and `ceil/1` share it. The value is numerically
`MIN_SMALL` but compares unequal to it. DREAM returns the canonical small, so
these comparisons answer `true` there; this is a deliberate divergence from a
term OTP itself never builds from integer arithmetic.

### `erlang:match_spec_test/3` crashes the emulator on two trace-dialect inputs

- **Project / module:** `erlang/otp`, `erts/emulator/beam/erl_db_util.c`
- **Found while:** running DREAM's `match_spec_test/3` differential.
- **Status:** noted
- **Reference release:** OTP 29.0.5

Both inputs lint clean and then crash ERTS while the spec runs:

```erlang
erlang:match_spec_test([], [{[], [], [{message, '$_'}]}], trace).
%% aborts: "size_object: bad tag for 0x100"
erlang:match_spec_test([a, 1.5, <<"b">>], [{['$1', '$2', '$3'], [], [{trace, a, b}]}], trace).
%% SIGSEGV; {trace, a, b, c} does the same
```

`match_spec_test` passes `arr = NULL, n = 0` for an empty argument list, and
the suspected fault is `'$_'` building the argument list from that array.
The trace dialect compiles without a trace session, and `matchTrace2` and
`matchTrace3` call `get_proc_tracer(c_p, prog->trace_session)` without one,
which is the suspected cause of the second crash. Both are suspected
mechanisms from reading the source, not confirmed under a debugger. DREAM's
differential skips these rows because they have no oracle.

### Use-after-free and NULL dereference in `trace_send_session` / `trace_receive_session` when match specification clears the last trace flag

- **Project / module:** `erlang/otp`, `erts/emulator/beam/erl_trace.c`
- **Found while:** qualifying message match-spec association removal during event evaluation.
- **Status:** noted
- **Reference release:** OTP 29.0.5

When a match specification action such as `{disable_trace, Flag}` or `{disable_trace, [all]}` clears the last active trace flag for a tracee during message send or receive event evaluation, `erl_trace.c::clear_tracer_ref` and `delete_tracer_ref(&t_p->common, ref)` unlink and free the tracer reference, setting `ref->session = NULL`.

If the match specification returns `{message, false}`, `pam_result == am_false`, so `trace_send_session` returns early and avoids dereferencing `ref`. However, if `{message, false}` is omitted (or the action does not return `am_false`), execution proceeds to check `is_tracer_ref_enabled(tracer_flags, ref, tracer_ref_type)` at `erl_trace.c:834` (or `erl_trace.c:908` in `trace_receive_session`). At `erl_trace.c:3330`:

```c
erts_is_trace_session_alive(ref->session)
```

Because `ref->session` was set to `NULL` (and `ref` was deleted/freed), this performs a NULL pointer dereference (and use-after-free if the memory was unmapped or reallocated), causing ERTS to crash immediately with `SIGSEGV` (exit status 139).

DREAM avoids this crash: when match-spec actions clear the last trace flag for a tracee during event evaluation, removing its association from `selected_tracees`, DREAM cleans up the association and cleanly drops event emission for that session without crashing, treating the missing association as a semantic failure, or raising `error:system_limit`.


### Out-of-bounds stack read and wrong callback arity in `erts_call_trace` when custom NIF tracer exports `trace_call/5`

- **Project / module:** `erlang/otp`, `erts/emulator/beam/erl_trace.c:1234`
- **Found while:** qualifying custom meta callback ABI and differential call tracing.
- **Status:** noted
- **Reference release:** OTP 29.0.5

In `erts/emulator/beam/erl_trace.c::erts_call_trace` (lines 1226-1240):

```c
    if (meta_tracer_flags) {
        Eterm tracer = meta_tracer;
        Eterm tag = am_call;
        int flags = 0;
        Eterm argv[] = {tag, ERTS_TRACER_STATE(tracer), t_p_id};

        if (call_enabled_tracer(t_p, &tracer, TRACE_FUN_T_CALL, argv, 3)) {
            ...
        }
    }
```

`call_enabled_tracer` is called with `TRACE_FUN_T_CALL` (`trace_call`, arity 5) instead of `TRACE_FUN_E_CALL` (`enabled_call`, arity 3) alongside a 3-element stack array `argv[3]`. Inside `call_enabled_tracer` (`erl_trace.c:3280-3303`), after probing `TRACE_FUN_ENABLED` (`enabled/3`) for `trace_status`, it invokes:

```c
argv[0] = am_trace;
res = erts_tracer_nif(&t, c_p, tracer_p, fun, argv, argc);
```

Because `fun` is `TRACE_FUN_T_CALL`:
1. If the custom NIF tracer module exports `trace_call/5`, `erts_tracer_nif` resolves the arity-5 callback and executes it with `argc = 5` over `argv`, reading two uninitialized stack words past the end of `argv[3]`.
2. If the module does not export `trace_call/5`, `erts_tracer_nif` falls back to `TRACE_FUN_ENABLED` (`enabled/3`), meaning `enabled_call/3` is never invoked by OTP for meta call tracing.

A related defect exists in `erl_trace.c:3405` (`erts_is_tracer_ref_proc_enabled_send`), where `TRACE_FUN_T_SEND` (`trace_send`, arity 5) is passed to `erts_tracer_nif` instead of `TRACE_FUN_E_SEND` (`enabled_send`, arity 3).

DREAM avoids the out-of-bounds stack read and maintains memory safety: the enable check invokes `enabled_call/3` (falling back to `enabled/3`), and event delivery invokes `trace_call/5` (falling back to `trace/5`) with the full 5 arguments.


### Sensitive saved-call documentation promises events the runtime suppresses

- **Project / module:** Erlang/OTP, `erts/preloaded/src/erlang.erl`,
  `process_flag(sensitive, Boolean)` documentation.
- **Status:** noted
- **Reference release:** OTP 29.0.5

The documentation says sensitivity suppresses saved MFA calls but continues to
append send, receive and timeout events. `erl_trace.c::save_calls` instead
guards the entire append with `!ERTS_IS_PROC_SENSITIVE`, and the existing
`sensitive_SUITE:save_calls` expects frozen history. The committed
`process_flag_selected:save_calls_sensitive/0` control enables a parked target
remotely, then sets sensitivity, sends and consumes a message and executes a
timeout. Its exact stock result remains
`{last_calls,['receive',{erlang,process_flag,2}]}`: the initial receive and
flag-setting call survive, while subsequent events do not append. DREAM follows
the runtime and test contract, preserving the buffer rather than clearing it.


<a id="otp-prim-socket-local-domain-counter"></a>

### `prim_socket` counts AF_LOCAL descriptors as IPv6 instead of local

- **Project / module:** `erlang/otp`,
  `erts/emulator/nifs/common/prim_socket_nif.c`
- **Found while:** implementing modern Unix-domain stream parity.
- **Status:** noted
- **Reference release:** OTP 29.0.1

`esock_inc_socket` and `esock_dec_socket` both select
`data.numDomainInet6` in their `domain == AF_LOCAL` branch. Consequently,
opening one `socket:open(local, stream, default)` descriptor increases
`socket:info()`'s `num_dinet6` by one while `num_dlocal` remains unchanged;
closing it reverses the IPv6 delta. The global-info renderer itself maps the
two fields correctly, and `data.numDomainLocal` is initialized, so the local
counter is never reached by this lifecycle path.

The two AF_LOCAL branches should increment and decrement
`data.numDomainLocal`. DREAM deliberately reproduces the pinned observable
counter placement until the supported OTP release carries an upstream fix;
the differential pins both the open and close deltas.

<a id="otp-internal-identity-ordered-collections"></a>

### Distribution start can leave pid-keyed flat maps and `ordered_set` tables inconsistent with current term order

- **Project / module:** `erlang/otp`, ERTS term comparison, maps, and ETS
- **Found while:** designing explicit internal/external identity provenance.
- **Status:** noted
- **Reference release:** OTP 29.0.1

Internal pids resolve their node through mutable `erts_this_node`. Their order
relative to a retained external pid can therefore reverse across
`net_kernel:start/1`. The following reduced probe first retains an external
`mnode` pid, constructs collections while the internal pid is at
`nonode@nohost`, and then starts as `anode`:

```erlang
P = spawn(fun () -> receive after infinity -> ok end end),
{ok, _} = net_kernel:start([mnode, shortnames]),
B = term_to_binary(P),
ok = net_kernel:stop(),
E = binary_to_term(B),
M = #{P => internal, E => external},
T = ets:new(t, [ordered_set]),
true = ets:insert(T, [{P, internal}, {E, external}]),
{ok, _} = net_kernel:start([anode, shortnames]),
{P < E,
 maps:find(P, M), maps:find(E, M),
 M =:= maps:from_list(maps:to_list(M)),
 ets:lookup(T, P), ets:lookup(T, E), ets:tab2list(T)}.
```

Pinned OTP reports that `P < E` is now `true`; both map lookups succeed, but
rebuilding the same pairs yields a non-identical map. ETS still enumerates
both rows in its old order, while lookup of `E` returns `[]`. The node names
are chosen only to reverse atom order; the same issue is about any internal
identity whose resolved node moves across an External key.

The adjacent public consumers have different boundaries. `global` accepts
arbitrary-term names but stores them in an ETS `set`; the retained names remain
usable, and its unspecified enumeration is not ordered evidence. A disc-less
Mnesia RAM `ordered_set` does use an ETS ordered table, but it retains
`nonode@nohost` as the table's `where_to_read` location. Public Mnesia
reads and traversal abort as `no_exists` while the node is active under another
name, while writes and deletes remain in stale-node routing past the probe's
operation bound. Access recovers after stop and becomes unavailable again
after restart. Reaching into the named ETS table would not characterize
Mnesia's public behavior.

This needs upstream classification before proposing a fix: preserving tree
invariants might itself change observable compatibility. DREAM pins the map,
ETS, registry, and Mnesia results against the supported OTP before selecting a
collection policy, and will not silently normalize them under a parity claim.

<a id="otp-zstd-boolean-parameter-readback"></a>

### `zstd:get_parameter/2` always reports `false` for boolean compression parameters

- **Project / module:** `erlang/otp`,
  `erts/emulator/nifs/common/zstd_nif.c`
- **Found while:** implementing the OTP 29 zstd NIF surface.
- **Status:** noted
- **Reference release:** OTP 29.0.1

`get_compress_parameter_nif` passes an output pointer named `value` to
`ZSTD_CCtx_getParameter`. After checking for an error, its boolean-parameter
branches return `res ? true : false`. A successful libzstd call returns zero in
`res`, so `checksumFlag`, `contentSizeFlag`, `dictIDFlag`, and
`enableLongDistanceMatching` all read back as `false`, including immediately
after being set to `true`.

The boolean branches should test `value`, as the integer and strategy branches
already do. A small reproducer is:

```erlang
{ok, C0} = zstd:context(compress),
ok = zstd:set_parameter(C0, checksumFlag, true),
false = zstd:get_parameter(C0, checksumFlag).
```

DREAM matches the pinned behavior because ordinary OTP bytecode can observe
it. The compatibility implementation is documented in the
[`dreamvm-bif-crypto` scope](../crates/dreamvm-bif-crypto.md#zstd-zstd-feature-and-get_parameter2-fidelity).

No public issue URL was found when this register was created. The earlier
compatibility-matrix claim that it had been filed was therefore removed.

<a id="otp-crypto-hash-xof-uninitialized-tail"></a>

### Crypto XOF finalization exposes uninitialized fixed-digest tails

- **Project / module:** `erlang/otp`, `lib/crypto/c_src/hash.c`
- **Found while:** auditing DREAM's one-shot and streaming XOF paths against
  the pinned OTP.
- **Status:** noted
- **Reference release:** OTP 29.0.1

Both `hash_xof_nif` and the streaming `hash_final_xof_nif` can reach
`EVP_DigestFinalXOF` with a fixed-length digest context. The one-shot path
resolves its algorithm through the same `get_digest_type` table that
`crypto:hash/2` uses, while the streaming path receives the context from
`crypto:hash_init/1`. Each allocates the requested output before finalizing.
OpenSSL writes only the digest's own length and reports success, so every byte
past that length is whatever the freshly allocated binary happened to contain.

The result differs between runs and contains what look like stack and heap
addresses:

```erlang
1> crypto:hash_xof(sha256, <<"abc">>, 512).
<<186,120,...,21,173,255,2,0,0,0,0,0,0,9,104,63,246,68,127,0,0,...>>
2> crypto:hash_xof(sha256, <<"abc">>, 512).
<<186,120,...,21,173,192,0,0,0,0,0,0,0,203,166,2,0,0,0,0,0,...>>
```

The first 32 bytes are `crypto:hash(sha256, <<"abc">>)` in both. The remainder
is not.

Three lengths behave differently for the same atom, only one of them
deliberately: below the digest length the call fails with
`error:{error, #{...}, "Low-level call EVP_DigestFinalXOF failed"}`; at exactly
the digest length it returns the digest; above it, this leak. A length check
against `EVP_MD_size` before the allocation would turn the third case into the
`"Bad digest type"` badarg the unknown-atom case already raises.

DREAM matches OTP at exactly the digest length, because a program can really
call it that way, and refuses the over-length form rather than hand
uninitialized memory to a BEAM program. The streaming private-NIF path uses
the same structured low-level failure that pinned OTP reports below the digest
length as its safe over-length refusal. See
[`hash_xof_accepts_a_fixed_length_digest_at_its_own_length`](../../crates/dreamvm-bif-crypto/src/streaming.rs)
and the `hash_xof_sha256_abc_256bits` oracle entry.

No public issue URL was found when this entry was written.

<a id="otp-inet-ipv6-multicast-if-write"></a>

### Classic `inet_drv` byte-swaps IPv6 `multicast_if` and hides a rejected write

- **Project / module:** `erlang/otp`,
  `erts/emulator/drivers/common/inet_drv.c`
- **Found while:** adding classic IPv6 UDP multicast support.
- **Status:** noted
- **Reference release:** OTP 29.0.1 on little-endian Linux

The `UDP_OPT_MULTICAST_IF` branch of `inet_set_opts` applies `sock_htonl` to
the interface index for both IPv4 and IPv6. IPv4 uses a network-order address;
`IPV6_MULTICAST_IF` expects an unsigned interface index in host byte order.
On a little-endian host, a valid index such as loopback's `1` becomes
`0x01000000`, and the kernel rejects it.

This option keeps the driver's default `propagate = 0`, so the rejected
`setsockopt` does not make `inet:setopts/2` fail. The call returns `ok` while a
raw `IPV6_MULTICAST_IF` read remains unchanged:

```erlang
{ok, Index} = net:if_name2index("lo"),
{ok, Socket} = gen_udp:open(0, [inet6, {active, false}]),
ok = inet:setopts(Socket, [{multicast_if, Index}]),
{ok, [{raw, 41, 17, <<0,0,0,0>>}]} =
    inet:getopts(Socket, [{raw, 41, 17, 4}]).
```

The source fix should leave the IPv6 index in host order and propagate a
failed write. DREAM currently preserves the pinned public result and raw
descriptor state. The behavior is pinned by the
[classic IPv6 multicast differential](../../crates/dreamvm-cli/tests/cli_net_crypto_diff/dream_inet_udp_ipv6_multicast_diff.rs).

<a id="otp-inet-ipv6-multicast-if-read"></a>

### Classic `inet_drv` writes the IPv4/IPv6 `multicast_if` getter result outside its returned slot

- **Project / module:** `erlang/otp`,
  `erts/emulator/drivers/common/inet_drv.c`
- **Found while:** adding classic IPv6 UDP multicast support.
- **Status:** noted
- **Reference release:** OTP 29.0.1; shared IPv4/IPv6 branch rechecked against OTP 29.0.5

`inet_fill_opts` initially reserves the normal five-byte option result. The
special `UDP_OPT_MULTICAST_IF` branch needs nine bytes: the option tag, a
four-byte address-family value, and a four-byte interface value. It calls
`PLACE_FOR(4, ptr)` before writing the family. That macro moves `ptr` to the
newly appended space, so the original four-byte value slot is left untouched.
The branch then writes the interface value beyond `dest_used` and returns
without advancing the cursor.

The result contains untouched bytes where `prim_inet:dec_value(mif, ...)`
expects the interface value, followed by the family word. It omits the
interface bytes written past the returned range. The same branch serves both
IPv4 and IPv6, so neither named getter reliably describes its socket:

```erlang
{ok, Socket} = gen_udp:open(0, [inet6, {active, false}]),
inet:getopts(Socket, [multicast_if]).
```

The decoder requires the interface value in the original four-byte slot and
its family in the additional four bytes. The driver must write both inside
that returned range. DREAM uses that deterministic shape and does not
synthesize the corrupted result. Its compatibility differential
uses the raw socket option for deterministic descriptor evidence and documents
the named-getter limitation in the
[`dreamvm-bif-io` scope](../crates/dreamvm-bif-io.md#architecture-and-compatibility-notes).

<a id="otp-gen-udp-socket-getstat-unknown"></a>

### `gen_udp_socket` crashes its socket on an unknown `inet:getstat/2` name

- **Project / module:** `erlang/otp`, `lib/kernel/src/gen_udp_socket.erl`
  (`getstat_what/3`)
- **Found while:** comparing `inet:getstat/2` across the classic and `socket`
  UDP backends.
- **Status:** noted
- **Reference release:** OTP 29.0.5

`getstat_what/3` has no clause for a name outside `inet:stats()`, so the
socket's `gen_statem` exits with `{case_clause, Name}`. The caller gets an
exit, and the socket is gone: later calls answer `{error, closed}`. The classic
backend answers `{error, einval}` and keeps the socket.

```erlang
{ok, S} = gen_udp:open(0, [{inet_backend, socket}]),
{'EXIT', {{{case_clause, not_a_stat}, _}, _}} =
    catch inet:getstat(S, [not_a_stat]),
{error, closed} = inet:getstat(S).
```

DREAM runs the pinned `gen_udp_socket` unchanged and reproduces the crash.

<a id="otp-socket-ipv6-tclass-doc-type"></a>

### Modern `socket` documents `{ipv6, tclass}` as a boolean, but the NIF encodes an integer

- **Project / module:** `erlang/otp`, `lib/kernel/src/socket.erl`
- **Found while:** adding modern `socket` IPv6 traffic-class support.
- **Status:** noted
- **Reference release:** OTP 29.0.1

The `socket:setopt/3` option reference lists `{ipv6, tclass}` with
`Value = boolean()`. The NIF option table registers `IPV6_TCLASS` with
`esock_setopt_int_opt` / `esock_getopt_int_opt`
(`erts/emulator/nifs/common/prim_socket_nif.c`), so the value is an integer
(the IPv6 traffic class, `0..255`), read back as an integer. A boolean value is
rejected as an invalid socket-option value. The sibling `{ip, tos}` entry, which
shares the same C encoder path, is correctly documented as an integer/atom
form. The likely fix is a documentation correction naming the integer type,
matching the neighboring `{ip, tos}` and `{ipv6, tclass}` runtime behavior.
DREAM follows the runtime contract: IPv6 `tclass` accepts and returns an
integer on the live descriptor.

### `ssl:update_keys/2` crashes the caller on a TLS-1.2 connection

- **Project / module:** `erlang/otp`, `lib/ssl/src/ssl.erl` / `tls_gen_connection`
- **Found while:** implementing the TLS post-handshake control substrate
  (`export_key_materials`/`update_keys`/`prf`).
- **Status:** noted
- **Reference release:** OTP 29.0.1

`ssl:update_keys/2` is documented "TLS-1.3 Only", but calling it on an
established TLS-1.2 connection has no version guard: it drives a KeyUpdate path
that is invalid for TLS-1.2 and crashes the calling process via a `gen_statem`
exit rather than returning an error. A documented-unsupported operation should
fail with a typed error, not take down the caller. The likely fix is an early
version guard returning `{error, not_supported}` (or similar) for TLS-1.2
sockets. DREAM runs OTP's `ssl` application and crashes the caller the same
way; it does not deviate. Pinned by the differential
`ssl_update_keys_diff::update_keys_tls12_crashes_the_caller_like_otp`.

### `socket:ioctl/4` with an unencodable `sifflags` map segfaults the emulator

- **Project / module:** `erlang/otp`, `erts/preloaded/src/prim_socket.erl` /
  `erts/emulator/nifs/unix/unix_socket_syncio.c`
- **Found while:** hosting `socket:ioctl/2,3,4` on the modern socket backend.
- **Status:** noted
- **Reference release:** OTP 29.0.5

`prim_socket:ioctl/4` encodes a `sifflags` argument with `enc_ioctl_flags/1`,
which answers `{error, {invalid, {ioctl_flag, _}}}` for an unknown flag name or
a non-boolean flag value. That result is not checked: it is passed straight on
as the flags argument of `nif_ioctl/4`, which decodes it as a flag map and
crashes the emulator. Both `socket:ioctl(S, sifflags, "lo", #{no_such_flag =>
true})` and `socket:ioctl(S, sifflags, "lo", #{up => yes})` segfault a
stock OTP 29.0.5 build. The likely fix is to return the `enc_ioctl_flags`
error instead of forwarding it. DREAM deviates deliberately (resilience over
bug-for-bug): it returns the same `{error, {invalid, {ioctl_flag, _}}}` value
`enc_ioctl_flags` built, and stays up. Pinned by
`dream_socket_modern_ops_diff::dream_rejects_unencodable_sifflags_where_otp_crashes`.

### `trace_pattern` `pause`/`restart` arm an absent profile class when the function has any other breakpoint

- **Project / module:** `erlang/otp`, `erts/emulator/beam/beam_bp.c` /
  `erl_bif_trace.c`
- **Found while:** modeling call-profile breakpoint state for
  `erlang:trace_pattern/3` cross-class `pause` and `restart`.
- **Status:** noted
- **Reference release:** OTP 29.0.5

The documentation describes `pause` and `restart` as operations on an existing
`call_count`/`call_time`/`call_memory` breakpoint, and on a function with no
breakpoint they are no-ops beyond the match count. But `set_function_break`
returns early ("Do not insert a new breakpoint") only when the function has NO
`GenericBp` for the session at all. When the function already carries any
other class (local trace, meta, or another profile class), the same call
falls through to fresh initialization and ORs in the flags
`erts_set_count_break`/`erts_set_time_break`/`erts_set_memory_break` always
pass, which include the ACTIVE bit. So `trace_pattern(MFA, true,
[call_count])` followed by `trace_pattern(MFA, pause, [call_time])` leaves the
function with an ACTIVE zeroed `call_time` breakpoint: `trace_info(MFA,
call_time)` reads `[]` instead of `false`, and a call-traced caller starts
accumulating samples that a "pause" nominally should not have started. The
same holds for every ordered class pair and for `restart`, and per matched
function under wildcards. Probably surprising rather than intended, since a
pause that arms an active breakpoint reads like a fallthrough artifact, but it
is stable, observable behavior profilers could depend on.
DREAM reproduces it exactly; pinned by the `shared_breakpoint_*` rows of
`dream_trace_pattern_profile_diff` against pinned OTP.

<a id="otp-cmp-term-map-order"></a>

### `erts_internal:cmp_term/2` returns an intern-order-dependent sign for maps

- **Project / module:** `erlang/otp`, `erts/emulator/beam/utils.c`
- **Found while:** fixing DREAM's map term ordering against OTP.
- **Status:** noted
- **Reference release:** OTP 29.0.5

`cmp_term/2` is `CMP_TERM`, i.e. `erts_cmp(A, B, 1, 0)`. In that exact mode
`erts_cmp_compound`'s flat-map arm takes a shortcut its own comment justifies
as equality-only ("We only care about equality so we can compare the maps as
two term arrays") and compares the stored key tuple and stored value array
positionally. Flat maps store their atom key run sorted by atom-table index, so
the returned sign depends on the order the two atoms were interned in. Building
`#{A => 1, Z => 9}` and `#{A => 2, Z => 1}` from two fresh atoms whose names
are `aaa...` and `zzz...`, with `Z` interned first, gives
`erts_internal:cmp_term(M1, M2) =:= 1` while `M1 < M2` is `true` and
`lists:sort/1`, `ordsets`, `gb_trees`, and ETS `ordered_set` all place `M1`
first; interning in the other order flips `cmp_term/2` to `-1` and leaves every
other surface unchanged. The arithmetic path the operators use never leaks the
index, because `compare_flatmap_atom_keys` resolves the index-sorted runs back
to `erts_cmp_atoms` name order.

`erts_internal:cmp_term/2` is documented as a total ordering and is used as a
sort key by `maps:iterator(Map, ordered)`, `beam_types`, and
`beam_core_to_ssa`, so the divergence is reachable from ordinary code whose map
keys are themselves maps. The likely fix is to route the exact mode through the
same order-faithful arm the arithmetic mode uses, or to restrict the shortcut to
`eq_only` callers. DREAM uses one order-faithful map walk for both modes, so its
`cmp_term/2` agrees with `<` on every pair; see
[upstream footguns](upstream-footguns.md).

<a id="otp-nif-connect-sockaddr-decode-fallthrough"></a>

### `nif_connect` connects with an undecoded address instead of returning `{invalid, sockaddr}`

- **Project / module:** `erlang/otp`,
  `erts/emulator/nifs/common/prim_socket_nif.c`
- **Found while:** implementing modern `socket` address validation in DREAM.
- **Status:** noted
- **Reference release:** OTP 29.0.5

`nif_connect`'s single-address branch sets
`res = esock_make_invalid(env, esock_atom_sockaddr);` when
`esock_decode_sockaddr` fails, then falls through with no `else` and no early
return and overwrites `res` with
`ESOCK_IO_CONNECT(env, descP, sockRef, connRef, &addr, addrLen)`. The `addr`
and `addrLen` handed to `connect(2)` are the ones the failed decode left
behind, so the syscall's errno replaces the structured error. Observably,
`socket:connect(S, #{family => inet, addr => not_an_addr, port => 9})` answers
`{error, einval}`; the multi-address `connectx` branch beside it, which does
guard its call with an `else`, answers `{error, {invalid, {sockaddr, _}}}` for
the same malformed member.

`prim_socket:do_connect/4`'s `{invalid, Reason}` clause is written to render
exactly that error and is therefore unreachable for a single address, which is
what makes this look like a missing early return rather than an intended
result. DREAM returns `{error, {invalid, {sockaddr, SockAddr}}}`, the shape
`do_connect/4` names and the shape `bind/2` and `sendto/4` already produce for
the same address. This is a deliberate deviation from the pinned OTP on a
malformed input; see [upstream footguns](upstream-footguns.md).

<a id="otp-esock-setopt-str-opt-binary-overread"></a>

### `esock_setopt_str_opt` reads past a binary option value

- **Project / module:** `erlang/otp`,
  `erts/emulator/nifs/common/prim_socket_nif.c`
- **Found while:** hosting the modern socket's string-valued kernel options in
  DREAM.
- **Status:** noted
- **Reference release:** OTP 29.0.5

The binary branch of `esock_setopt_str_opt` measures the value with
`optLen = esock_strnlen((char*) bin.data, max - 1);` and never consults
`bin.size`. `esock_strnlen` scans forward for a NUL, and an `ErlNifBinary` is
not NUL-terminated, so a value shorter than `max - 1` is measured against
whatever bytes follow it, and that many bytes are then copied into the option
buffer and handed to `setsockopt(2)`. The two options that reach this branch
are `{socket, bindtodevice}` (`max` = `IFNAMSIZ`, 16) and `{tcp, congestion}`
(`max` = `TCP_CA_NAME_MAX + 1`, 17).

The effect is visible without any instrumentation:
`socket:setopt(S, {socket, bindtodevice}, <<"lo">>)` answers `ok` on one run
and `{error, enodev}` on another, and
`socket:setopt(S, {socket, bindtodevice}, <<"">>)` answers `{error, enodev}`
where the equivalent `""` answers `ok`, because the kernel's
`sock_setbindtodevice` sees a name assembled from bytes past the binary. The
charlist branch above it is correct: `enif_get_string` bounds itself and the
code drops the NUL it wrote.

The fix is to bound the scan by the binary's own length, e.g.
`optLen = esock_strnlen((char*) bin.data, MIN(bin.size, max - 1));`. DREAM
truncates at the first NUL *within the binary's own bytes* and at `max - 1`,
which is what the charlist branch already does, so its answer for a given
binary is deterministic. Because OTP's is not, a binary-valued string option is
excluded from DREAM's option-table differential rather than locked to an
unstable oracle; see [upstream footguns](upstream-footguns.md).

<a id="otp-ip-pktoptions-type-and-level"></a>

### `{ip, pktoptions}` is supported but absent from `socket_option()`, and its control messages report a numeric level

- **Project / module:** `erlang/otp`, `lib/kernel/src/socket.erl`,
  `erts/emulator/nifs/common/prim_socket_nif.c`
- **Found while:** hosting the modern socket's structured IPv4 options in
  DREAM.
- **Status:** noted
- **Reference release:** OTP 29.0.5

Two mismatches between what `{ip, pktoptions}` does and what `socket.erl`
declares.

The `socket_option()` type names `pktoptions` under `{Level :: ipv6, ...}` and
not under `{Level :: ip, ...}`, yet the IPv4 one is the one that works:
`optLevelIP` gives it `esock_getopt_pktoptions`,
`socket:is_supported(options, {ip, pktoptions})` answers `true`, and
`socket:getopt(S, {ip, pktoptions})` returns a list on a connected stream
socket. The IPv6 one is the reverse: it is named in the type,
`is_supported(options, {ipv6, pktoptions})` answers `false`, and a read is
`{error, {invalid, {socket_option, {ipv6, pktoptions}}}}`. So the type names
the unsupported spelling and omits the supported one, and a Dialyzer run
rejects the call that works.

The returned control messages also do not match `cmsg_recv()`, which declares
`level := ip` for every IP-level entry. `esock_getopt_pktoptions` encodes the
level with `esock_encode_level`, which names only `SOL_SOCKET` and returns the
raw number for everything else, and the result is returned to the caller
without the `prim_socket:decode_control_messages/1` pass that maps a `recvmsg`
result's numeric levels back to atoms. The observable difference on one socket:

```erlang
{ok, #{ctrl := [#{level := ip} | _]}} = socket:recvmsg(S),
{ok, [#{level := 0} | _]}             = socket:getopt(S, {ip, pktoptions}).
```

Either running the getopt result through `dec_cmsgs/2` as well, or having
`esock_encode_level` name the protocol levels, would make the two agree.
DREAM reproduces the numeric level, because that is the observable behaviour,
and records the divergence from the declared type here.

### `encode_sctp_send_recv_info_flags` returns `BOOLEAN_T` instead of `ERL_NIF_TERM` in `prim_socket_nif.c`

- **Project / module:** `erlang/otp`, `erts/emulator/nifs/common/prim_socket_nif.c`
- **Found while:** hosting modern SCTP socket options in DREAM.
- **Status:** noted
- **Reference release:** OTP 29.0.5

In `erts/emulator/nifs/common/prim_socket_nif.c`, the helper function `encode_sctp_send_recv_info_flags` builds an Erlang term (a list of atom flags) using `enif_make_list` and `enif_make_atom`, and returns that term. However, its C function declaration specifies:

```c
static BOOLEAN_T encode_sctp_send_recv_info_flags(ErlNifEnv* env,
                                                  uint16_t   flags,
                                                  ERL_NIF_TERM* flagsTerm);
```

While other flag encoders return `BOOLEAN_T` indicating success and write to an out-parameter, or return `ERL_NIF_TERM` directly, this helper returns the term directly in its return value while its return type is typed `BOOLEAN_T` (which is `int` or narrower). On platforms or toolchains with 64-bit `ERL_NIF_TERM` and 32-bit (or narrower) `BOOLEAN_T`, the return value truncates the high bits of the term pointer, resulting in heap pointer corruption or crashes when retrieving `default_send_param`.

DREAM's native implementation uses strongly-typed Rust builders and produces the flag list safely without pointer truncation.

### `optLevelSCTP` entry collisions and duplicate `peer_addr_params` in `prim_socket_nif.c`

- **Project / module:** `erlang/otp`, `erts/emulator/nifs/common/prim_socket_nif.c`
- **Found while:** implementing modern `{sctp, ...}` socket options in DREAM.
- **Status:** noted
- **Reference release:** OTP 29.0.5

Two table layout defects exist in `optLevelSCTP`:

1. `SCTP_RTOINFO` has numeric value `0` on Linux, colliding with `reset_streams` which is given option number `0` in the option table. Because binary search (`bsearch`) on the option table resolves to `reset_streams` (which has NULL `get`/`set` callbacks), attempts to get or set `rtoinfo` fail with `{error, {invalid, {socket_option, rtoinfo}}}` rather than invoking the RTO parameter handler.
2. `peer_addr_params` appears twice in `optLevelSCTP`, creating duplicate entries in the option table. In `supports(options, sctp)`, this causes duplicate or conflicting support entries.

DREAM maps these options faithfully to match OTP 29.0.5 observable behavior: `rtoinfo` is refused as an invalid socket option matching OTP's collision behavior, and `peer_addr_params` is deduplicated and marked unsupported in modern socket option capabilities.


### Final LOCAL hash can be abandoned at a sizing trap

- **Project / module:** `erlang/otp`, `erts/emulator/beam/external.c`
- **Found while:** qualifying selected ETF decoding and actual caller budgets.
- **Status:** noted, not yet reported
- **Reference release:** OTP 29.0.5

`decoded_size` sets its local reduction counter to zero when
`erts_block_hash` returns partial progress. Its common post-tag decrement then
crosses zero, but saves the pending hash only when wire terms remain. At the
final wire term it selects `B2TDecodeInit` instead. The next trapped invocation
starts decoding and never resumes or verifies that hash. The threshold depends
on actual caller reductions and twelve-byte block rounding, not a fixed input
size. A nested LOCAL wrapper also replaces the earlier pending hash.

In a fresh pinned VM, encode `{self(), binary:copy(<<7>>, 1048576)}` with
`term_to_binary(Value, [local])`, flip one bit of its four-byte LOCAL hash,
and decode the result. The existing real-BEAM fixture's
`local_wrapper_edges/1` reproduces acceptance of the original value at that
size, while its small corrupt inputs raise `badarg`. The test
`local_wrapper_hash_selection_and_following_identity_match_pinned_otp` checks
both engines with each VM's own seed. DREAM preserves the pinned behavior;
LOCAL bytes do not establish a hostile-input security boundary.

The source authority is `decoded_size`'s LOCAL completion and trap branches,
`binary_to_term_trap`'s DecodeInit transition, and `erts_block_hash` in
`erl_term_hashing.c`. Any upstream change needs a deliberate pinned-version
update and renewed behavioral qualification.

### A debug breakpoint without a loaded `breakpoint/3` handler crashes the JIT emulator

- **Project / module:** `erlang/otp`,
  `erts/emulator/beam/jit/x86/instr_trace.cpp` (`emit_debug_bp`)
- **Found while:** writing DREAM's `erts_debug:breakpoint/2` differential.
- **Status:** noted
- **Reference release:** OTP 29.0.5 (x86-64 JIT)

A call into a function that `erts_debug:breakpoint/2` marked segfaults the
emulator when the calling process's error handler module is not loaded or does
not export `breakpoint/3`:

```erlang
code:ensure_loaded(m),                     % m:f/1 is any ordinary function
1 = erts_debug:breakpoint({m, f, 1}, true),
process_flag(error_handler, no_such_module),
m:f(1).
%% SIGSEGV
```

The same happens when the handler module is loadable but not yet loaded,
because `call_error_handler` (`beam_common.c`) looks the handler up with
`erts_find_function`, which does not load it. `call_error_handler` returns
`NULL` after setting `p->current` and `EXC_UNDEF`. The emulator loop's
`i_debug_breakpoint` (`emu/trace_instrs.tab`) then raises `undef` for the marked
function. The JIT's `emit_debug_bp` jumps to `raise_exception` with the
breakpoint trampoline's saved return address. The suspected fault is that this
address, and the return addresses the trampoline has already discarded, are
not the state `raise_exception` expects. That is read from the source, not
confirmed under a debugger. DREAM raises the emulator loop's `undef`, and its
differential checks that case against DREAM's own expectation because OTP
offers no oracle (`dream_erts_debug_breakpoint_diff`).

### `DOP_UNLINK_ID` tests the source where it means the target for an old incarnation

- **Project / module:** `erlang/otp`, `erts/emulator/beam/dist.c::erts_net_message`
  (`DOP_UNLINK_ID` and `DOP_UNLINK_ID_ACK`)
- **Found while:** matching DREAM's handling of identities from a node's
  previous incarnation against OTP's receiver.
- **Status:** noted
- **Reference release:** OTP 29.0.5

`DOP_LINK`, `DOP_MONITOR_P`, `DOP_DEMONITOR_P` and `DOP_EXIT2` treat a target
pid of this node's name with another creation as an old incarnation and answer
`noproc` or drop the signal. The unlink cases instead test
`is_external_pid(to) && erts_this_dist_entry == external_pid_dist_entry(from)`.
`from` has just been checked to belong to the carrying connection, so this
condition never holds. An unlink of an old-incarnation pid then falls through
to `is_not_internal_pid(to)` and is reported as an invalid distribution
message, which ends the connection. The condition presumably meant `to`.

DREAM follows the released behavior and ends the connection in both cases.
