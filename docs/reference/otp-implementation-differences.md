# Intentional implementation-defined differences from OTP

DREAM targets observable semantic parity with the OTP version pinned in
`mise.toml` (currently OTP 29.1.2) while owning its internal data structures,
word tagging, hashing, heap layout, garbage collection, and scheduling costs in
safe Rust.

Where [OTP parity gaps](otp-parity-gaps.md) tracks missing features (`ADDRESS`),
optional capabilities (`FEATURE-FLAG`), external library limits (`DEFERRED`),
and crash-avoidance fixes, this page documents **intentional side-effect and
introspection differences** where OTP leaves a quantity unspecified or
implementation-dependent and DREAM deliberately uses its own design.

Use this page for two purposes:

1. **Application compatibility review:** verifying whether an Erlang, Elixir, or
   Gleam library relies on an undocumented ERTS side effect.
2. **Parity audits:** distinguishing an intentional, conforming design choice
   from an accidental semantic mismatch, especially around stacktraces,
   `error_info` maps, reduction counts, ordering, and memory introspection.

## Quick reference by surface

| Surface | ERTS (OTP 29.1.2) | DREAM | Real-world application impact |
| --- | --- | --- | --- |
| Immediate integer width | 60-bit signed (`[-2^59, 2^59 - 1]`) | 61-bit signed (`[-2^60, 2^60 - 1]`) | None for values, bitwise ops, `phash2`, or ETF wire bytes; `flat_size` is `0` and `erts_debug:same/2` is `true` across `[2^59, 2^60 - 1]` |
| Boot atom table and `+t` cap | ~6,928 pre-generated boot atoms; `+t` rounded to 1,024-entry pages; `erts_exit` abort on cap | Compact VM bootstrap atom set; exact `+t` limit; catchable `error:system_limit` on exhaustion | None for `<` comparison or `phash2`; `system_info(atom_count)` starts smaller and node survives dynamic atom exhaustion |
| Unordered map iteration | Atom-ID order up to 32 keys; 16-way internal-hash HAMT above 32 keys | Atom-ID order for all-atom flat maps (`<= 32`), term order for mixed flat maps (`<= 32`), 32-way `splitmix64` HAMT above 32 keys | Unordered `maps:to_list/1`, `keys/1`, `values/1`, `~p`, and plain `term_to_binary/1` order differs; `ordered`/`reversed` iterators, `=:=`, `phash2`, and `[deterministic]` ETF match OTP |
| Term order of funs and fun-keyed maps | Orders local funs by module, index and `old_uniq`, so decoded funs that differ only in their 16-byte `uniq` or arity tie in term order and under `==` while not `=:=`; flat maps keyed by such funs compare by stored key order; decoded funs that differ only in `old_uniq` are one fun | Term order and `==` tie only on `=:=` terms: such funs order by `uniq`, then arity, maps compare by contents, and `old_uniq` is part of a fun's identity | Only funs decoded from `NEW_FUN_EXT` with another module version's `uniq`, a forged arity or a forged `old_uniq` reach this; see [section 3](#3-map-representation-key-hashing-and-iteration-order) |
| Key identity in large maps and ETS | `=:=` remote references with different id counts can be separate keys, funs that tie in term order can replace each other, and an `ordered_set` merges such funs | Every map path and ETS table identifies keys by `=:=` | Only remote references decoded with padded ids and the funs above reach these cases; see [section 3](#3-map-representation-key-hashing-and-iteration-order) |
| Reduction counts | Per-instruction/per-BIF C macro deductions (`FCALLS`, `ERTS_BIF_PREP_YIELD2`, `gc_cost`) | `4,000`-reduction budget: `1` per call, `0` per intra-body scalar op, `O(1)` `work >> K` BIF scaling, pre-work chunked yielding | `process_info(Pid, reductions)` scales with `Theta(calls + work)` rather than matching ERTS integers; `+S 1` fairness and preemption hold |
| Yielding BIF `current_function` | Often exposes private `erts_internal:*_trap` or `erlang:bif_return_trap/2` frames | Reports the public BIF MFA being resumed; completes medium inputs inline without post-hoc parking | Profilers and `process_info` see real public MFAs instead of private ERTS trap helpers |
| Heap, GC, and object sizes | Fibonacci heap blocks, C struct word sizes, `copy_struct` tree unfolding | Generational `young` + `old` heap spaces, off-heap binary custody, DAG-preserving copy past threshold | `heap_size`, `flat_size`, `size_shared`, and GC counts report DREAM's physical storage; `max_heap_size` and reclamation contracts hold |
| Process dictionary storage | Per-process C linear hash table charged to process heap words | Rust hash map outside the BEAM young/old word arena until materialized as terms | `get/0`, `get_keys/0,1`, and `erase/0` order differs; `call_memory` charges `0` words for pure `put/2` updates |
| ETS `ordered_set` and continuations | C AVL tree with cached `static_stack`; opaque continuation tuples | Safe Rust B-tree; 8-tuple / 6-tuple continuations compatible with `ets:repair_continuation/2` | Exact BEAM arithmetic key order matches OTP; mutating private continuation elements via `setelement/3` is rejected |
| Native fast-path stdlib BIFs | Pure-Erlang loops in `lists.beam` / `counters.beam` | Selected hot functions (`lists:seq/2,3`, `lists:reverse/2`, `counters:{add,sub,get,put}`) run natively | Exceptions still raise with the public MFA and `error_info` cause, without internal Erlang loop frames underneath |
| `inet` drivers and `inet:getstat/1,2` | Classic `inet` port driver (`tcp_inet` / `udp_inet`) by default (`{inet_backend, socket}` selects `prim_socket`); `inet_drv.c` fixed-point average counters | Same `inet` default (`inet:inet_backend()` returns `inet`) backed by DREAM's native classic drivers, with `{inet_backend, socket}` routing to `prim_socket`; bounded running-average stats (`0 <= avg <= max`) | Standard `gen_tcp` / `gen_udp` / `ssl` APIs and backend defaults match; only `recv_avg`, `recv_dvi`, and `send_avg` smoothing formulas differ |
| `prim_file:file_desc_to_ref/2` | Adopts the caller's raw descriptor integer directly | Duplicates the descriptor into an independent handle sharing the open file description | Both descriptors share file offset and status flags, closing either leaves the other open, and `prim_file:get_handle/1` reports the duplicate descriptor |
| Headless `io:setopts/2` malformed requests | An improper or non-list `{setopts, Opts}` request crashes the non-tty `group` server (`standard_error` answers `{error, {request, {setopts, Opts}}}` on non-list and crashes on improper list) | The headless `user` server answers `{error, enotsup}` (and `standard_error` answers `{error, {request, {setopts, Opts}}}` on non-list or `{error, enotsup}` on improper list) and keeps serving | Per-device keys, shorthand expansions, value domains, duplicate-option precedence (`user` first-wins, `standard_error` last-wins), `standard_error` `{onlcr, true}` newline translation, atomic all-or-nothing validation, and every `ok`/`{error, enotsup}` reply match pinned OTP; only malformed non-list/improper-list requests degrade cleanly instead of crashing the server |
| `re` compile error text | C PCRE2's message string and pattern offset | DREAM's pure-Rust `erly-pcre2` engine reports PCRE2-compatible error shapes, diagnostic wording, and pattern offsets; a `unicode` pattern that is not valid UTF-8 is rejected at the first invalid byte | The error shapes (`re:compile/2`'s `{error, {Message, Position}}`, `report_errors`' `{error, {compile, {Message, Position}}}`) and the run-path `badarg` match; only code matching exact C PCRE2 diagnostic strings verbatim can observe minor wording differences |
| `open_port({fd, In, Out}, Opts)` | Sets or uses host descriptor flags directly on inherited streams | Preserves host `O_NONBLOCK` flags; admits already-`O_NONBLOCK` fds, sockets (`MSG_DONTWAIT`), regular files, and Linux `/proc/self/fd/<N>` private nonblocking reopens | Standard pipes, files, sockets, and PTY slaves work without mutating host flags; wrong-direction fds fail with `ebadf` and unsupported blocking streams (such as a blocking `/dev/ptmx` master fd) are rejected at admission with `einval` |
| `binary_to_term/1,2` of a large term | Decodes a term of any size the emulator can allocate | Decodes a term whose own encoding, or whose inflated compressed body, is at most 64 MiB, and raises `error:system_limit` for a larger one; bytes after the term do not count | A small term at the front of a longer binary decodes as on OTP, with `[used]` reporting its length. Only a single term over 64 MiB is refused |
| `socket:getopt_native/3` with a numeric size | Allocates and zero-fills the requested size before asking the kernel, so a negative size becomes a buffer of about 4 GiB | A negative size answers `{error, einval}` without allocating; a positive size reads into a buffer of at most 64 MiB | Results match pinned OTP: the kernel rejects a negative length with `einval`, and no socket option value comes near 64 MiB |
| Socket receives sized by `{otp, rcvbuf}` or `{otp, rcvctrlbuf}`, and large `recvmmsg` batches | Allocates the configured size for each `recv`, `recvfrom`, `recvmsg`, or `recvmmsg` that does not name a size, and one pool for a whole `recvmmsg` batch, and stops the emulator when an allocation fails | Each data and control buffer holds at most 64 MiB, and a zero-length stream `recv` gathers at most 64 MiB across its `{N, Size}` buffers. A `recvmmsg` batch whose data and control buffers together exceed 256 MiB answers `{error, enomem}` without receiving | A zero-length stream `recv` on a socket configured past 64 MiB can return less than OTP would; the rest stays queued for the next receive. No datagram or control message comes near 64 MiB, and a batch of 1024 maximum-size UDP datagrams fits under the batch cap |
| `socket:connect/2,3` with an address the NIF cannot decode | `nif_connect` notes the decode failure but carries on with the partly filled address (`erts/emulator/nifs/common/prim_socket_nif.c` lines 6122-6143 at OTP-29.1.2), so the kernel's answer comes back, typically `{error, einval}` | `{error, {invalid, {sockaddr, Addr}}}`, the result `socket:bind/2` already gives OTP for the same address | Only a map that passes `prim_socket`'s own checks but not the NIF's, such as a non-integer port, reaches this |
| `{tcp, congestion}` or `{socket, bindtodevice}` set to a binary without a NUL that is shorter than OTP's scan limit, one byte less than the option's buffer (`max - 1`) | `esock_setopt_str_opt` looks for the NUL past the end of the binary (`erts/emulator/nifs/common/prim_socket_nif.c` lines 11319-11327 at OTP-29.1.2), so the name can pick up stray bytes: `<<"reno">>` can answer `{error, enoent}` | The name ends where the binary ends, so `<<"reno">>` selects `reno` | Strings, binaries containing a NUL, and binaries at least as long as the scan limit behave the same on both |
| `socket:debug/1` and `socket:socket_debug/1` | Turn on esock trace output on standard error and report the flags in `socket:info/0` | Record and report the flags in `socket:info/0` (and `net:info/0` for `prim_net`'s `debug`); no esock trace output is written | Code that reads the flags sees OTP's values; nothing depends on the trace text |
| `net:getservbyname/1,2` for a service on a port above 32767 | `enet_getservbyname` stores the port in a signed `short` (`erts/emulator/nifs/common/prim_net_nif.c` lines 4130-4148 at OTP-29.1.2), so the port comes back negative: `mysqlx` (33060) is `{ok, -32476}` | `{ok, 33060}`, the port the service database lists | Only services registered above 32767 differ; code that passes the result to a socket call gets a valid port |
| Raw `multicast_if` reply of an IPv6 classic `inet` port | `inet_drv.c` leaves a 4-byte gap where the value belongs and puts the address family after it (lines 9497-9528 at OTP-29.1.2) | The gap holds the interface index the kernel reports | Only code that reads that option from the port sees the index; the reply keeps its length and layout |
| 64-bit ancillary integers (`tos`, `tclass`, `ttl`) of a classic `inet` port | `load_cmsg_int` loads the unsigned value as a signed integer, so one of `2^63` or more is negative (`inet_drv.c` lines 3206-3228 at OTP-29.1.2) | The value stays unsigned | Kernels send these controls in 8 or 32 bits, which read the same on both |
| Classic `inet` ports that share one descriptor | Any port's deselect clears the descriptor's select, including one another port or `socket` has taken over | A deselect clears only the directions the port still owns | Closing a port that lost the descriptor does not stop its new owner's reads or writes |
| `erlang:monitor(socket, Socket)` and `erlang:monitor(socket, Socket, Opts)` | `badarg`: only `socket:monitor/1` monitors a socket | Accepted as an extension. The `'DOWN'` message is `{Tag, Ref, socket, Socket, Reason}`, with the reason `noproc` for a socket that is closed already and `closed` for one that closes because its last reference is garbage collected. A handle that is not a socket is a `badarg`; the `tag` and `priority` options apply and `alias` is ignored | Use `socket:monitor/1` and `socket:cancel_monitor/1` in code that also runs on OTP; both work as they do there |
| `prim_tty:tputs/2` with more than nine parameters | The NIF writes past its nine-parameter buffer, which can abort the emulator | Raises `badarg` | None for the terminal capabilities `prim_tty` uses, which take at most nine parameters |
| NUL byte in `vm.args` or an `-args_file` | Ignores everything from the NUL on | Refuses the file and reports the byte offset | None for text files; a damaged file stops the launch instead of dropping its remaining flags |
| Cookie file that other users can access, for a node named at startup | `auth` refuses it and the node does not start | Logs a warning and passes the file's value to `auth` as `-setcookie`; `cookie_mode = "fail-if-missing"` refuses it | Make the file private (`chmod 0600`) for OTP's behavior; see [cookie modes](configuration.md#cookie-precedence) |
| `ERL_EPMD_ADDRESS` | Lists the addresses the `epmd` daemon listens on; nodes always reach EPMD on their own host | Also chooses the local EPMD a node registers with: the first IPv4 or IPv6 address in the list. A list without one is an error | Setting it to an address EPMD listens on works as on OTP; see [`node.epmd`](configuration.md#node-and-nodetls) |
| `list_to_integer/1` and strict IP address parsing of a non-ASCII digit | Narrows each list element to a byte before checking it, so an out-of-contract element such as `304` reads as `0`: `list_to_integer([304])` returns `0` | Checks the full element value and rejects one that is not an ASCII digit, as the documented contract requires | Only lists holding integers above 255, which the documented contract excludes, reach this |
| `string:list_to_integer/1` (the undocumented export `string:to_integer/1` calls) with an element above 255 | Reads the list through `erts_internal:list_to_integer/2`, which narrows each element to a byte, so `string:list_to_integer([304,$5,$x])` returns `{5,"x"}` | Checks the full element value and returns `{error, no_integer}` for one that is not an ASCII digit | Only a direct call with an integer above 255; `string:to_integer/1` keeps only the characters `+-0123456789` before it calls this, so it behaves the same |
| `float_to_binary/2` and `float_to_list/2` with `{decimals, N}` outside the precision range | Narrows `N` to a C `int` before the range check, so a huge `N` can wrap into an accepted value | Never narrows `N`: a negative or out-of-range `N` is checked on its full value (raising `badarg`) instead of wrapping | Only precisions far beyond the documented range, which cannot be meaningful digit counts, differ |
| Raw BEAM chunk IDs (`beam_lib` and the module loader) | Sign-extends stored `Sint32` chunk IDs on 64-bit targets before comparing | Compares the exact four ID bytes | Only a chunk ID with the high bit set can differ, and no standard chunk uses one |
| Crash dump write failure (for example a full disk) | `erlang:halt/1` ends `Crash dump is being written to: <path>...` with `done` even when writes fail | Ends the line with `failed: <error>` instead of `done` | None for programs; an operator sees that the dump file is incomplete |
| `cpu_sup` CPU utilization across a counter decrease | The Linux helper transmits 32-bit samples of the `/proc/stat` counters, and `cpu_sup` reads a multi-step decrease as a 32-bit wrap, adding `2^32` to the window | Keeps the full-width counters and subtracts with saturation, so any decrease contributes `0` jiffies | Only a counter that genuinely wraps at 32 bits differs; the busy and idle shares of a window still add up to 100% |
| `cpu_sup` load averages when `/proc/loadavg` cannot be opened on Linux | Falls back to `sysinfo(2)` through the `cpu_sup` port (`lib/os_mon/c_src/cpu_sup.c` `misc_measure`) | Reads `/proc/loadavg` directly and replies `{error, timeout}` if it cannot be opened or parsed | Only containers or sandboxes where `/proc/loadavg` is absent or unreadable while `sysinfo(2)` is permitted |
| `file:list_dir/1` when the directory read fails part way | Treats a failed directory read as the end of the directory and returns the names read so far as `{ok, Names}` | Answers `{error, Reason}` with the host's reason and returns no names | A listing that OTP would silently cut short is an error instead; programs that match `{error, _}` already handle it |
| `disksup_posix_only` application setting | Switches `disksup` from `df -lk -x squashfs` to `df -k -P` | Ignored: `disksup` reads local mounts with `statvfs(2)` and reports one row per device, whatever the setting | Only a host that relied on `-P` output to change which filesystems are listed; the tuple shapes and units are the same |
| `+fnu` warning mode (the default for `+fnu`) and an undecodable directory entry | `file:list_dir/1` skips the entry and sends a warning to the logger | Skips the entry and sends no logger event; `+fnue` still returns `{error, {no_translation, Name}}` | Only a log scraper that counts these warnings; the returned listing matches |
| A native `prim_file` NIF name with a NUL, such as `<<"a", 0, "b">>` | Its NUL check stops one byte short and never inspects the final byte, so a name ending in one or more NULs followed by a single non-NUL byte passes with no terminating NUL, and the system call sees `"a"`; it rejects `<<"a", 0, "b", 0>>` and `<<"a", 0, "bc">>` | `{error, einval}` for every one of these: a name needs a NUL terminator at the end and no NUL before it | None through `file` and `prim_file`, which append the terminator themselves; only a direct call to a `*_nif` with a hand-built name differs |
| `prim_file:ipread_s32bu_p32bu_nif/3` with a declared payload over 256 MiB | Reads the payload as declared: a `268435457`-byte claim at end of file answers `{ok, {268435457, 8, eof}}` (`erts/emulator/nifs/common/prim_file_nif.c` lines 948-975 at OTP-29.1.2) | `{error, enomem}` before any payload is read, so no buffer is sized from the claim | Only an index whose entry declares more than 256 MiB, the size limit of every other single `prim_file` read |
| `trace_file` port log wrapping by size | Keeps the bytes written to the current file in an `unsigned` (`lib/runtime_tools/c_src/trace_file_drv.c` lines 149-156 at OTP-29.1.2), so the count wraps at `2^32` | Counts in 64 bits (saturating), so a file rotates when it reaches its size limit however many bytes pass | Only a log that writes over 4 GiB between rotations, which OTP's counter would let grow past its size limit |
| `net:getifaddrs/0` for a link-layer address over 8 bytes (`AF_PACKET`, Linux) | Reports the whole address the kernel gives, as InfiniBand's 20 bytes (`erts/emulator/nifs/common/socket_util.c` lines 1561-1568 at OTP-29.1.2) | Reports the first 8 bytes: the `libc` `sockaddr_ll` type exposes only that many, and reading further needs `unsafe` pointer arithmetic past the struct | Only an interface whose hardware address is longer than 8 bytes, such as InfiniBand; Ethernet's 6 bytes are whole |
| Host part of a bare `-name` or `-sname` node name (one without `@host`) | `inet_config` sets the hostname, loads the system `resolv.conf` only for `-name`, then reads the `inetrc` file (`ERL_INETRC` or `-kernel inetrc`). On Linux, when the domain is still empty it looks the hostname up with the configured `lookup` order and, if that finds a name, takes the host part and domain from it | The launcher picks the host part before the VM boots from the OS hostname, the `domain` line of `resolv.conf` (under `ERL_INET_ETC_DIR`) and the host's native resolver; it does not read an `inetrc` file. The booted VM's own `inet_config` still applies `inetrc` to `inet_db` | A node whose `inetrc` changes the hostname lookup (its `lookup` order or `host` entries, say) or supplies the domain: the host part of a bare `-sname`, or the domain of a bare `-name`, can differ. Even without an `inetrc`, a `domain` line in the system `resolv.conf` can change the host part of a bare `-sname`, because the launcher reads that file for short names and OTP skips it. Give the full `name@host` to select it |

## Detailed behavioral contracts and audit boundaries

### 1. Immediate integers (`61`-bit smalls) vs. boxed bignums

DREAM uses a 3-bit low tag on 64-bit tagged words, giving signed immediate
integers 61 payload bits (`[-1_152_921_504_606_846_976, 1_152_921_504_606_846_975]`).
64-bit ERTS uses a 4-bit immediate tag (`[-576_460_752_303_423_488, 576_460_752_303_423_487]`).

- **Intentional side effects:** Integers in `[2^59, 2^60 - 1]` and
  `[-2^60, -2^59 - 1]` allocate `0` heap words on DREAM (`erts_debug:flat_size/1`
  returns `0`), never trigger garbage collection, compare identical under
  `erts_debug:same/2`, and take small-integer paths in `lists:keyfind/3`
  (tuple-position bounds and `f64` key comparison), match-spec
  `{current_stacktrace, Depth}` linting, `is_record/3` size, and spawn's `fullsweep_after`.
- **Must match OTP (audit check):**
  - Overflow past `SMALL_MIN..=SMALL_MAX` promotes automatically to heap `BigInt`,
    and results shrinking back into `SMALL_MIN..=SMALL_MAX` demote back to
    `TAG_SMALL` (no unnormalized small-range bignums).
  - `erts_debug:same/2` checks object identity while `=:=` compares values: two
    runtime `binary_to_integer/1` calls on `<<"1152921504606846976">>` (`2^60`)
    produce equal values with distinct boxed identities, whereas values in
    `[-2^60, 2^60 - 1]` are immediate and share identity.
  - `erlang:phash2/1,2` hashes integers by numeric value, producing identical
    hashes to OTP across `2^27`, `2^32`, `2^59`, `2^60`, and `2^64` boundaries.
  - External Term Format (`term_to_binary` / distribution) encodes `SMALL_INTEGER_EXT`
    (`0..=255`), `INTEGER_EXT` (`i32::MIN..=i32::MAX`), and `SMALL_BIG_EXT` /
    `LARGE_BIG_EXT` strictly by the wire specification, never leaking internal
    tag width onto the wire.

### 2. Atom table bootstrap, ordering, and `+t` exhaustion

DREAM initializes its `AtomTable` with only the 48 static atoms referenced
directly by the Rust VM core; OTP modules populate their atoms as `.beam` chunks
load.

- **Intentional side effects:**
  - `erlang:system_info(atom_count)` at boot reflects actually loaded atoms
    rather than ~6,928 pre-generated ERTS boot atoms.
  - Internal atom indices depend on load and interning order, which changes the
    iteration order of all-atom small maps (`<= 32` keys).
  - `erlang:system_info(atom_limit)` reports the exact configured `+t` capacity
    rather than rounding up to 1,024-entry `index.c` pages, and exceeding `+t`
    raises catchable `error:system_limit` instead of crashing the OS process
    (see [OTP parity gaps](otp-parity-gaps.md#intentional-deviations)).
- **Must match OTP (audit check):**
  - Term ordering (`Atom1 < Atom2`, `lists:sort/1`, `ordered_set` ETS keys,
    `maps:iterator(M, ordered)`) compares atom names lexicographically by
    Unicode codepoint, never by internal atom ID.
  - Atom length caps (`255` codepoints) and `latin1` / `utf8` encoding errors
    (`badarg`, `system_limit`) match OTP.

### 3. Map representation, key hashing, and iteration order

DREAM stores maps with `<= 32` entries as `FlatMap`s (sorted by atom ID when all
keys are atoms for SIMD scan, or by canonical BEAM exact term order when mixed)
and maps with `> 32` entries as 32-way `popcnt`-indexed HAMTs routed by a
64-bit value hash.

- **Intentional side effects:**
  - Unordered traversal (`maps:to_list/1`, `maps:keys/1`, `maps:values/1`,
    `maps:fold/3`, default `maps:iterator/1`, map comprehensions, formatted
    output, and plain `term_to_binary/1`) yields keys in DREAM's layout order.
    OTP explicitly documents map association order as arbitrary and varies its
    own atom-key order across VM restarts.
  - `erts_internal:map_next/3` cursor integers and `erts_debug:map_info/1`
    reflect DREAM's 32-way trie rather than ERTS's 16-way trie.
  - `maps:put/3` on received large maps (`HAMT`) preserves shared binary headers
    for unchanged values across collections, and `maps:merge/2` on nonempty flat
    maps reuses the right map when it already holds every left key or retains
    the left literal key tuple (`erts_internal:map_to_tuple_keys/1`). Equal
    large maps can report slightly different `erts_debug:flat_size/1` counts
    across runs because internal hash routing is representation-local.
- **Must match OTP (audit check):**
  - Within a single map value `M`, `maps:keys(M)`, `maps:values(M)`,
    `maps:to_list(M)`, `maps:fold/3`, and default `maps:iterator(M)` visit
    entries in the exact same consistent sequence.
  - `maps:iterator(M, ordered)`, `maps:iterator(M, reversed)`, and custom
    2-arity ordering functions produce the exact sequence OTP produces.
  - Exact key matching (`=:=`) vs. arithmetic key ordering (`==`): `0`, `0.0`,
    and `-0.0` are three distinct keys in a map on OTP 27+ (because `0.0 =/= -0.0`
    under `=:=`), so `+0.0` and `-0.0` must hash and lookup distinctly while
    compound keys containing equal values in different heaps (`Young`, `Old`,
    `Literal`) hash identically by value.
  - `erlang:phash2(M)` and `term_to_binary(M, [deterministic])` match OTP
    byte-for-byte.
- **Term order and key identity where pinned OTP disagrees with itself:** in
  DREAM, two terms tie in exact term order only when they are `=:=`, and `==`
  differs from `=:=` only on numbers, as the Erlang reference manual describes.
  Maps place keys by term order or hash and identify them by `=:=` on every
  path: literal maps, `Map#{K => V}`, `Map#{K := V}`, `maps:put/3`,
  `maps:remove/2`, `maps:get/2`, `maps:find/2`, `maps:merge/2`,
  `maps:from_list/1`, `maps:from_keys/2`, `binary_to_term/1` and NIF map
  builders. Pinned OTP 29.1.2 differs on three kinds of input:
  - Funs decoded from `NEW_FUN_EXT` whose 16-byte `uniq` or arity differs from
    another fun's while module, index, `old_uniq` and free variables agree, such
    as a fun sent by a node running another version of its module. OTP's fun
    entries key on module, index, arity and `uniq`
    (`erts/emulator/beam/erl_fun.c` lines 79-85 at OTP-29.1.2), so `=:=` tells
    them apart, but term order reads only module, index and `old_uniq`
    (`erts/emulator/beam/utils.c` lines 2149-2210 at OTP-29.1.2), so they tie
    under `<`, `==` and sorting. DREAM orders them by `uniq`, then arity: `==`
    is `false` for them, `lists:usort/1` keeps each, and a sort places them in a
    fixed order instead of their input order.
  - Maps keyed by such funs. OTP stores a flat map's keys in term order and
    compares flat maps key by key (`erts/emulator/beam/utils.c` lines 1436-1456
    at OTP-29.1.2), so `maps:from_list([{F1, 1}, {F2, 2}])` and the same pairs
    in reverse order are not `=:=` there. In large maps, OTP's insert replaces a
    key that ties in term order (`erts/emulator/beam/erl_map.c` lines 2598-2620
    at OTP-29.1.2), so `maps:put/3` and `maps:merge/2` can drop a distinct fun
    and a later `maps:get/2` raises `{badkey, Fun}`. DREAM's maps with the same
    associations are `=:=` and compare equal, and every distinct fun stays a
    key.
  - Remote references that are `=:=` but carry different id counts, such as one
    reference decoded once with ids `[17]` and once with `[17, 0, 0, 0, 0]`.
    OTP's large-map hash mixes the id count
    (`erts/emulator/beam/erl_term_hashing.c` lines 2148-2170 at OTP-29.1.2), so
    `maps:from_list/1` can keep both as separate keys. DREAM keeps one key.

  ETS keys follow the same identity. An `ordered_set` identifies keys by term
  order, so on OTP a fun decoded with another `uniq` replaces the fun it ties
  with, and DREAM keeps both. OTP's ETS hash also mixes a remote reference's id
  count, so on OTP a `set` or `bag` treats `=:=` references with different id
  counts as two keys, and DREAM treats them as one.

  DREAM's fun identity also holds `old_uniq`. OTP's fun entry does not
  (`erts/emulator/beam/erl_fun.c` lines 79-85 at OTP-29.1.2), and decoding a
  `NEW_FUN_EXT` reuses the entry with the same module, index, arity and `uniq`
  (`erts/emulator/beam/erl_fun.c` lines 299-309 at OTP-29.1.2), so on OTP two
  decoded funs that differ only in `old_uniq` are `=:=`, tie in term order and
  are one map key. DREAM keeps them apart and orders them by `old_uniq`.
  Compilers derive `old_uniq` from the module MD5, so only hand-built
  `NEW_FUN_EXT` bytes reach this case.

  `crates/dreamvm-test-support/sources/term_identity_probe.erl` prints each
  case on either VM; its rows on ordinary terms match pinned OTP.

### 4. Reduction model, preemption, and BIF yielding

DREAM schedules processes on a `4,000`-reduction budget per turn with four rules:
`1` reduction per BEAM or BIF call, `0` per intra-function scalar/move/return
instruction, `O(1)` inline work scaling (`work_items >> K`) on medium BIF
inputs, and pre-work resumable yielding continuations when input sizes cross
large chunk thresholds (`128 KiB` for ETF encode/decode, `64 KiB` for
`iolist_to_binary`, `md5`, `binary:split`, and `binary:matches`, `32,768`
elements for `unicode`, `16,384` for `lists:reverse` and `binary_to_list`, and
`512` pairs for bulk `maps` BIFs).

- **Intentional side effects:**
  - `process_info(Pid, reductions)` and `erlang:statistics(reductions)` do not
    equal ERTS's exact reduction counts, and DREAM applies no `save_calls`
    refund, `hbif` process-dictionary surcharge, or quarter-reduction signal
    deduction.
  - DREAM never parks an already-computed BIF return value in a synthetic trap
    (`erts_internal:term_to_binary_trap/1`, `erlang:bif_return_trap/2`) merely
    to force extra scheduler turns. When a genuinely large BIF yields between
    chunks, `current_function` and scheduler `out`/`in` traces report the public
    BIF MFA rather than a private ERTS trap helper. Scheduler yields inside
    multi-step map updates (such as `maps:remove/2`) resume without re-running
    or double-charging.
  - **Operation-specific billing details:**
    - Equality operators (`==`, `/=`, `=:=`, `=/=`) and their guards add `0`
      reductions for traversing compound values; lexical comparison and hash
      traversal can spend scheduling slices without incrementing the public
      `reductions` counter.
    - `erts_internal:term_to_string/1,2` and `erlang:display/1` pay call entry
      only and render the complete term in one call; `prim_tty:tty_init/2`
      option scanning spends scheduling work without incrementing public
      reductions.
    - `binary_to_term/1,2` charges codec work for decoded structure, unaligned
      copying, and compressed inflation bytes; private runtime slices do not
      add extra per-slice charges, and sizing errors omit charges for the
      aborted invocation.
    - Local sends charge for copying messages to the receiver, while ordinary
      on-heap self sends share the message instead (even under send tracing);
      trace work and message-copy work are accounted separately.
    - Self `process_info(self(), Items)` captures values before charging query
      work: each distinct atom key adds `1` reduction (repeated atom keys share
      one charge, an empty list adds `0`), each `{dictionary, Key}` tuple is
      charged separately, collection-valued items charge by returned entry
      count (omitted when `sensitive` hides messages or dictionary), and memory
      queries include mailbox inspection. Foreign `process_info/2` queries use
      a reference-tagged selective receive (resetting the BEAM save pointer on
      reply consumption, as in OTP) and build replies off-heap without mutating
      or triggering GC on the target.
- **Must match OTP (audit check):**
  - Every recursive loop and every `O(N)` BIF (`term_to_binary`,
    `binary_to_term`, `maps:from_list`, `maps:merge`, `lists:*`, `binary:*`,
    `re:run`, `ets:select`, `erlang:phash2` on deep graphs) charges work
    monotonically and yields cooperatively on large inputs so sibling processes
    make progress on `+S 1` and `exit(Pid, kill)` takes effect promptly.
  - `erlang:bump_reductions/1` advances the caller's turn cost and triggers
    yielding once the turn budget is exhausted, raising `badarg` on negative or
    non-integer inputs.

### 5. Heap geometry, garbage collection, and size introspection

Each BEAM actor owns a generational heap (`young` nursery, `old` mature space,
and an off-heap custody table for reference-counted binaries and resource
handles) plus causally ordered detached mailbox items.

- **Intentional side effects:**
  - `process_info` memory keys (`heap_size`, `total_heap_size`, `stack_size`,
    `memory`, `garbage_collection`, `garbage_collection_info`, `binary`),
    `erts_debug:flat_size/1`, `erts_debug:size_shared/1`, `ets:info(T, memory)`,
    `counters:info/1`, and `persistent_term:info/0` report DREAM's actual
    allocated words and bytes rather than ERTS C struct sizes or Fibonacci
    `heap_block_size` steps.
  - Unsorted introspection proplists (`garbage_collection_info`,
    `system_monitor` event info, `trace_info(Pid, flags)`) contain OTP's
    documented keys and atoms, though key/flag list order may differ.
  - Copying large DAGs across processes, ETS, or literals memoizes shared
    subgraphs past a small threshold so exponentially shared terms stay compact
    in memory (`erts_debug:size_shared/1` stays small while logical value and
    `flat_size` semantics remain intact). Independent term-graph copies (boxed
    integers, floats, refs, external PIDs/Ports, and Port monitor `DOWN`
    reasons) account for their full copied sizes, while internal PIDs and Ports
    remain zero-word immediate identities (`erts_debug:same/2`).
  - **GC, `call_memory`, and `erlang:memory/0,1` accounting:**
    - `recent_size` (in GC traces and `process_info(Pid, garbage_collection_info)`)
      tracks the mature young prefix; boxed integers and finite floats charge
      both header and payload words; installed message fragments appear in
      `mbuf_size` until collected into `heap_size`; and stack readings include
      saved continuation words.
    - `call_memory` profiles count newly allocated compound terms and boxed big
      integers; immediate small integers, reused terms, and GC relocations add
      `0` words.
    - `erlang:memory/0,1` reports `total = processes + system` without
      double-counting shared backing. Because DREAM keeps no separately
      reserved empty process or atom arenas, `processes_used` equals `processes`
      and `atom_used` equals `atom`. Embedded VMs without DREAM's global
      allocation tracker installed return `error:notsup` from
      `erlang:memory/0,1`. `erlang:system_info(allocated_areas)` reports
      `[{process_heap, Bytes}]` for published process heaps (including reserved
      space, excluding borrowed literals, external binaries, and temporary
      collection candidates).
- **Must match OTP (audit check):**
  - `max_heap_size` (`size`, `kill`, `error_logger`, `include_shared_binaries`)
    terminates processes that exceed their configured cap with reason `killed`.
    The limit is checked before copying on running and parked GCs (and before
    Minor-to-Full fallback), emitting start and `gc_max_heap_size` trace events
    without an end event, preserving remote-reply kill ordering, and excluding
    the aborted attempt from `erlang:statistics(garbage_collection)`. With
    `include_shared_binaries` enabled, heap limits include settled backing
    credit for `atomics`, `counters`, copied magic-reference shells, and unread
    off-heap message shells (other magic-reference payload and native-resource
    backing contracts remain incomplete).
  - Unreferenced heap data and refc binaries are reclaimed across minor/major
    GC and `erlang:hibernate/3` (`O(live)` steady-state retention).

### 6. Stacktraces, exceptions, and `error_info` diagnostics

Real-world Erlang and Elixir frameworks (`Elixir.Exception`, `ExUnit`,
`Phoenix`, `Plug`, `logger`, `recon`) inspect exception classes, primary
reasons, stacktrace tuples, and EEP-54 `error_info` maps closely. Audits must
apply strict scrutiny here.

- **Must match OTP (treat mismatches as bugs):**
  - Exception class (`error`, `exit`, `throw`) and primary reason shape
    (`badarg`, `badarith`, `{badmap, Term}`, `{badkey, Key}`,
    `{badmatch, Term}`, `function_clause`, `{case_clause, Term}`, `if_clause`,
    `{try_clause, Term}`, `undef`, `{badfun, Term}`, `{badarity, {Fun, Args}}`,
    `{badrecord, Term}`, `noproc`, `timeout_value`, `system_limit`).
  - Top stacktrace frame `{Module, Function, ArityOrArgs, Location}` including
    `{file, Filename}` and `{line, Line}` metadata from `.beam` `Line` chunks,
    and `error_info => #{module => ..., cause => ...}` entries consumed by
    `erl_stdlib_errors`, `erl_kernel_errors`, and Elixir's `Exception.blame/3`.
  - Tail-call frame replacement (`call_only` / `call_ext_only` / `apply_last`
    replace the caller frame rather than growing the stack).
- **Intentional slight differences:**
  - When DREAM accelerates a pure-Erlang stdlib helper natively (such as
    `lists:seq/2,3` or `lists:reverse/2`), invalid arguments still raise with
    the public `{lists, seq, [From, To], ...}` top frame and EEP-54 `error_info`
    cause, without private stdlib recursion frames (`lists:seq_loop/3`) below it
    or intermediate pure-Erlang GC cadence.
  - `backtrace_depth` defaults to `8` and truncates captured stacktraces as in
    OTP.
  - For an invalid pattern, `re:compile/2` returns OTP's
    `{error, {Message, Position}}` and `re:run/3` with `report_errors` returns
    `{error, {compile, {Message, Position}}}`. DREAM's pure-Rust `erly-pcre2`
    engine reports PCRE2-compatible diagnostic messages and pattern offsets,
    while rejecting invalid UTF-8 in `unicode` patterns at the first invalid
    byte.
  - Under `+D` suspended debugger inspection (`erl_debugger`), synchronous BIF
    slice boundaries yield at `pc + 1` in the caller with `x0` holding the BIF
    return value, and a process inspected at a tail-called BIF boundary has
    already popped its caller frame (noted in
    [Known limitations](known-limitations.md#deep-debugger-inspection)).

### 7. Process dictionary, ETS trees, and networking defaults

- **Process dictionary:** Stored in a Rust hash map per process rather than on
  the BEAM term heap. `get/0`, `get_keys/0,1`, and `erase/0` return keys in
  unspecified hash order, and `put/2` charges `0` heap words to `call_memory`
  profiling. All key/value semantics (`=:=` exact key identity) match OTP.
- **ETS `ordered_set` and continuations:** Backed by a safe Rust B-tree ordered
  by BEAM arithmetic term order (`==`, so `1` and `1.0` share one key slot in
  `ordered_set` while remaining distinct in `set`, `bag`, and `duplicate_bag`,
  matching OTP). `ets:select` and `ets:match` continuations preserve the
  8-tuple (`ordered_set`) and 6-tuple (`set`/`bag`/`duplicate_bag`) external
  format accepted by `ets:repair_continuation/2`, while rejecting synthetic
  `setelement/3` corruption of internal continuation fields with `badarg`.
- **`persistent_term` borrowing and retirement:** Point lookups (`get/1,2`)
  borrow stored literal values directly when the complete key and value graph
  consists of nonempty tuples, lists, maps, numbers, ordinary references, PIDs,
  Ports, binaries, and immediates; a native record, empty tuple, fun, resource,
  or magic reference anywhere in the binding selects owning copies for the
  complete graph. `get/0` copies list, pair, and key containers while sharing
  stored values. Replacing or erasing a value preserves active BEAM and Rust
  readers, and unread messages retain private copies of retired off-heap values
  while preserving module-literal aliases.
- **File descriptor adoption (`prim_file:file_desc_to_ref/2`):**
  Opening an existing host file descriptor produces a file handle that shares
  the underlying open file description (file offset, status flags, and pipe or
  file contents) with the caller's descriptor while keeping their close
  lifetimes independent: closing DREAM's file handle leaves the caller's
  original descriptor open, closing the caller's descriptor leaves DREAM's
  handle open until closed, and `prim_file:get_handle/1` reports the duplicate
  descriptor number. Negative or closed descriptors return `{error, ebadf}`.
  Internally, DREAM duplicates the descriptor with `fcntl(F_DUPFD_CLOEXEC, 0)`
  so `OwnedFd` holds exclusive close authority over its own descriptor.
- **Unowned socket descriptor adoption (`socket:open(Fd, #{dup => false})`):**
  With `dup => true` (the default), `socket:open/2` duplicates `Fd` with
  `fcntl(F_DUPFD_CLOEXEC, 0)` so the socket owns an independent descriptor.
  With `dup => false`, `socket:open/2` uses the caller's numeric descriptor
  directly without duplicating it and without closing it when the socket
  closes. Callers using `dup => false` must keep `Fd` open until
  `socket:close/1` completes; if `Fd` is closed early, cached metadata queries
  can still succeed while OS socket calls use the unowned descriptor number
  (failing with `{error, ebadf}` while unused, or acting on an unrelated
  resource if the caller reuses that descriptor number).
- **Inherited `{fd, In, Out}` ports (`open_port({fd, In, Out}, Opts)`):**
  DREAM never mutates `O_NONBLOCK` on an inherited host open file description.
  At `open_port({fd, ...})` admission, DREAM admits an inherited stream only
  when the port worker can perform genuinely nonblocking I/O without changing
  host flags: already-`O_NONBLOCK` descriptors, sockets (via `MSG_DONTWAIT`),
  regular files, or Linux `/proc/self/fd/<N>` private nonblocking reopens for
  pipes, FIFOs, and non-`/dev/ptmx` character devices (checking
  `fcntl(F_GETFL) & O_ACCMODE` first so wrong-direction descriptors fail with
  `ebadf`). Unsupported blocking streams (such as a blocking `/dev/ptmx` master
  descriptor without `O_NONBLOCK`) are rejected at admission with `einval`
  rather than falling back to blocking reads or writes.
- **Networking backend and `inet:getstat/1,2`:** Both DREAM and OTP 29.1.2
  default `inet:inet_backend()` to `inet` (backed in DREAM by native classic
  `tcp_inet` and `udp_inet` drivers), while passing `{inet_backend, socket}` or
  `-kernel inet_backend socket` selects `prim_socket`. Exact packet, byte, and
  max-packet counters (`recv_cnt`, `recv_oct`, `recv_max`, `send_cnt`,
  `send_oct`, `send_max`) match traffic counts; smoothed running-average fields
  (`recv_avg`, `recv_dvi`, `send_avg`) are bounded statistics
  (`0 <= avg <= max`) rather than bit-identical fixed-point shifts from
  `inet_drv.c`.

## Audit checklist when investigating a suspected OTP mismatch

When a differential probe or third-party application exhibits different behavior
between DREAM and `erl`, classify it in this order:

1. **Does a documented return value, exception class/reason, `error_info` map,
   top stacktrace MFA, wire encoding, or causal signal/message order differ?**
   Treat it as a real bug (`ADDRESS` in [OTP parity gaps](otp-parity-gaps.md)),
   reproduce it in a real `.beam` differential test, and fix DREAM.
2. **Does an unmodified `.beam` module in OTP, Elixir, or Hex pattern-match an
   `erts_internal` return shape or continuation tuple?**
   Match that boundary contract cleanly in Rust without importing ERTS's
   internal data structures.
3. **Does the difference exist only in an unspecified internal quantity listed
   above (map/atom/pdict order, `i61` immediate threshold, physical heap/object
   word counts, exact reduction count, private `*_trap` MFA, or GC cadence)?**
   Keep DREAM's native design, verify that the behavioral invariant (consistency,
   bounded memory, monotonic cost, cooperative preemption) holds, and record any
   newly discovered nuance on this page.
