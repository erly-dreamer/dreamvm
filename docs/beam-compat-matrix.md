# BEAM compatibility matrix

Coverage status for OTP stdlib modules and the Phoenix/Elixir stack.

Ground-truth methodology:

- **BIF presence**: `grep -rln "#\[bif\]|BIF_REGISTRY" crates/`; each
  crate's dispatch table is the authoritative inventory of what is
  implemented natively in Rust.
- **Intercept-vs-auto-load**: the `try_intercept_*` functions in
  `crates/dreamvm-interp/src/lib.rs` each represent a "stubbed" entry
  at the VM layer. Absent = the module is either auto-loaded from a
  real `.beam` file on the code path, or unimplemented.
- **Acceptance evidence**: the maintained acceptance and differential suites
  exercise a 3-node Phoenix LiveView + PubSub + Presence cluster as well as
  focused OTP surfaces. Modules are marked faithful only at the level those
  tests prove.

Status key:

- **faithful**: DREAM's behaviour on real `.beam` inputs matches
  C BEAM at the documented acceptance or differential-test boundary.
- **partial**: some functions are implemented natively; others are
  auto-loaded from OTP `.beam` files or raise undef.
- **stubbed**: the module is intercepted in the VM dispatch loop
  and returns a no-op or synthetic result instead of running the real
  OTP code.
- **auto-loaded**: no native BIFs; DREAM auto-loads the real OTP
  `.beam` file from the code path. Faithfulness depends on which
  opcodes that module uses; any unsupported opcode raises
  `UnsupportedInstruction`.
- **unimplemented**: no native BIFs and not auto-loaded by any
  current acceptance path. Calling any export raises undef.
- **(verify)**: coverage is uncertain and should be confirmed by
  running the acceptance harness or a targeted differential test.

---

## Stdlib modules

### Core language / runtime

| Module | Status | Notes |
| ------ | ------ | ----- |
| `erlang` | partial/faithful | ~100 BIFs implemented natively (arithmetic, comparison, type tests, list/tuple/map ops, atom/binary/integer conversion, process ops: spawn, send, exit, link, monitor, node, nodes, process_flag, process_info; binary ops; float math). See detail table below. `list_to_pid/1`, `list_to_port/1`, and `list_to_ref/1` accept only OTP's bounded proper byte-list input; a non-local channel must name a currently connected peer and the result carries that peer's exact creation. Local `list_to_ref/1` matches OTP's strict three-or-five-word shape, numeric and fixed-scheduler bounds, and pid/magic precedence; remote references retain their one-through-five-word range. `erlang:error/3` EEP-54 stacktrace enrichment and `bs_get_integer2` on non-byte-aligned binaries (which materialise a bit binary) are implemented natively. Missing: remote-process stacktrace. |
| `dreamvm_native_errors` | DREAM-internal | Not an OTP module. Its `format_error/2` callback lets OTP's real `erl_error` render EEP-54 argument details for application BIFs authored through `dreamvm-native`; the exception remains `error:badarg`. Runtime OTP BIFs keep their OTP formatter modules, and Rustler-authored NIFs keep Rustler's conversion semantics. |
| `lists` | faithful | The standard pure operations use native implementations, while list-iteration functions such as `map/2`, `filter/2`, and `foldl/3` run from OTP's real `lists.beam`. Native higher-order operations use DREAM's resumable callback path. Callbacks can receive, yield, and resume without blocking the scheduler. |
| `maps` | faithful | The standard map operations use native implementations or OTP's real `maps.beam`. Higher-order iterator functions run as ordinary BEAM code; native combiners use DREAM's resumable callback path. Callbacks can receive, yield, and resume without blocking the scheduler. |
| `binary` | faithful | Part, compile_pattern, match, matches, longest_common_prefix, split, copy, decode_packet, bin_to_list, list_to_binary, at, part. Standard binary module surface. |
| `string` | partial | `string:list_to_float/1` implemented natively (strtod-style prefix parse, returns `{Float,Rest}` or `{error,no_float}`). Remainder auto-loaded from OTP `.beam`. Bit-syntax ops on non-byte-aligned binaries are faithful (`bs_get_integer2` materialises `Repr::BitBinary`). |
| `unicode` | partial | `characters_to_binary/2`, `characters_to_list/2` implemented natively (erlang module dispatch). Full `unicode` module surface auto-loaded from OTP. |
| `math` | faithful | All standard math BIFs: sin, cos, tan, asin, acos, atan, atan2, sinh, cosh, tanh, asinh, acosh, atanh, exp, log, log2, log10, pow, sqrt, erf, erfc, ceil, floor, fmod. |

### OTP process / application infrastructure

| Module | Status | Notes |
| ------ | ------ | ----- |
| `application` | auto-loaded | Real OTP `application.beam` auto-loaded. The underlying `application_controller` gen_server runs as the real OTP process (DREAM runs OTP's real application controller), making `application:ensure_all_started/1`, `start/1`, `stop/1`, `get_env/2,3`, `set_env/3,4`, `which_applications/0`, and `loaded_applications/0` work via standard OTP delegation. The acceptance suite boots a full Phoenix application tree through this path. |
| `application_controller` | partial | Real OTP `application_controller.beam` auto-loaded for most paths. DREAM intercepts `get_env/2,3` to return safe defaults (`undefined` / `Default`) when `ac_tab` does not exist (probes that call CT or OTP modules without a full AC boot). All other `application_controller:*` calls delegate through the standard OTP gen_server process started at boot. DREAM's native application controller was retired. |
| `gen_server` | auto-loaded | DREAM auto-loads the real OTP `gen_server.beam`. Standard callbacks and higher-order closures that park on receive have end-to-end coverage. |
| `supervisor` | auto-loaded | Real OTP `supervisor.beam` auto-loaded. Standard child specifications, callback functions, and restart paths have end-to-end coverage. |
| `gen_statem` | auto-loaded | Real OTP `gen_statem.beam` auto-loaded. Standard state-machine callbacks and transitions have end-to-end coverage. |
| `gen_event` | auto-loaded | Real OTP `gen_event.beam`. |
| `proc_lib` | auto-loaded | Real OTP `proc_lib.beam`. Used by gen_server/supervisor start paths. |
| `sys` | auto-loaded | Real OTP `sys.beam`. |
| `release_handler` | partial | Real OTP `release_handler.beam` and `release_handler_1.beam` auto-load unchanged. Same-ERTS relups can replace code and migrate a live supervised process through `sys`; registry queries, transition formatting, and restart boundaries have focused coverage. DREAM rejects a target with a different `erts_vsn` as `{error, no_erts_upgrade_path}`. `restart_emulator` performs an orderly halt for an external supervisor to restart, not C BEAM's reboot-and-continue path. Full release-tar unpack/fallback and multi-node relup acceptance remain open; see [release handling and distributed applications](design/release-handling-and-dist-applications.md). |
| `heart` | stubbed | DREAM withholds `-heart` from `init_args` (no external watchdog process to hand a command to), so the real `heart.beam` process never starts. `heart:set_cmd/1`, `get_cmd/0`, `clear_cmd/0` are intercepted as harmless no-ops (`ok` / `{ok, ""}`) rather than raising `badarg` against the unregistered `heart` name; this is what real `release_handler.erl` calls on the way to both restart flavours. |

### I/O, file, and OS

| Module | Status | Notes |
| ------ | ------ | ----- |
| `io` | partial | Native formatting fast paths coexist with the real OTP `io` module and group-leader protocol. `dreamvm erl` and `dreamvm iex` run OTP's `user_drv`/`group` stack; line input, editing, completion, Ctrl-C, resize, and job control are covered by PTY differential tests. The row remains partial because this matrix does not claim every `io:*` request form. |
| `io_lib` | auto-loaded | Real OTP `io_lib.beam` auto-loaded. Used for formatting; works for the OTP logger path. |
| `file` | partial | Top-level `file:*` code auto-loads from OTP over native `prim_file` operations. Read, write, copy, compressed-file, and archive paths have end-to-end coverage; the complete OTP file surface is not yet claimed. |
| `prim_file` | partial | BIFs listed above under `file`, plus `ipread_s32bu_p32bu/3` (dets slot-lookup indexed pread). `get_cwd/0` calls `std::env::current_dir()` directly (no sandbox). |
| `dets` | auto-loaded | No native dets BIFs; auto-loaded from OTP `.beam` files, backed by DREAM's `prim_file` substrate (including the newly added `prim_file:ipread_s32bu_p32bu/3` BIF). Core ops work: `open_file/1,2`, `close/1`, `insert/2`, `lookup/2`, `member/2`, `info/1,2`, `sync/1`, `first/1`, `next/2`, `delete/2`, `delete_all_objects/1`, `safe_fixtable/2`. Scan-based ops (`foldl/3`, `foldr/3`, `traverse/2`, `select/*`, `select_delete/2`, `match/*`) are byte-identical to OTP 29.0.1, locked by the `dream_dets_advanced_diff` differential. |
| `prim_buffer` | faithful | Mutable byte-buffer NIF surface: `new/0`, `size/1`, `copying_read/2`, `write/2`, `skip/2`, `wipe/1`, `find_byte_index/2`. Backed by a Rust `Arc<Mutex<Vec<u8>>>` resource; semantics match the OTP NIF surface (`prim_buffer_nif.c`). Used by `prim_file` streaming I/O path. |
| `prim_tty` | faithful (interactive CLI path) | Native NIF bindings back OTP's real `prim_tty.beam`, including terminal setup, read/write readiness, geometry, character widths, and terminfo expansion. `dreamvm erl` and IEx exercise this stack over real PTYs; non-interactive CLI modes use `dreamvm_user_io` instead. |
| `standard_error` | partial | Non-interactive modes register a `dreamvm_user_io` I/O server as `standard_error` and route writes to host stderr. Compiler, logger, locale/encoding, and formatting differentials exercise this path; the complete OTP internal surface is not yet claimed. |
| `os` | partial | `os:system_time/0,1`, `os:perf_counter/0,1`, `os:getenv/1,2` implemented natively. |
| `erl_prim_loader` | stubbed | All `erl_prim_loader:*` calls are intercepted; `get_file/1` delegates to `prim_file`, `list_dir/1` delegates to `prim_file:list_dir`. Used by `code:load_file` internals. |

### Networking and distribution

| Module | Status | Notes |
| ------ | ------ | ----- |
| `gen_tcp` | partial | The ordinary TCP lifecycle, active/passive delivery, packet framing, ownership transfer, socket monitoring, mailbox flush, `inet:getstat`, and `inet:info` lifecycle/owner/monitor/wire-counter metadata are native and covered by differentials. Remaining differences include the resource handle where OTP exposes a port, C-port-only metadata, a missing synchronous passive notification when an active count is set directly to zero, and accepted-but-unmodeled options. |
| `inet` | partial | Address parsing, resolution, interface enumeration, options, TCP/UDP statistics, endpoint queries, close, ownership transfer, classic socket monitoring, and truthful listener/TCP/UDP info metadata are native. Closed classic handles retain type-safe inet provenance and OTP's state-only info shape without accepting foreign NIF resources; live info preserves OTP's distinction between outgoing `monitors` and incoming socket watchers. Classic reverse DNS, resolver deadline fidelity, C-port memory/queue fields, and several options remain incomplete. |
| `prim_inet` | partial | High-level classic operations are shadowed by native hosts and `async_accept/2` is implemented. `prim_inet:open/3,4` still return `{error,eafnosupport}` because OTP returns a linked driver port consumed by local `is_port/1`-guarded bytecode; a resource-returning shim would not produce a usable handle. |
| `prim_socket` | partial | The native host covers IPv4/IPv6 stream and datagram open, bind, connect, listen, accept, send/receive, sendto/recvfrom, datagram `recvmsg`/`recvmmsg`/`sendmsg` (including IPv6 ancillary-control delivery and encoding and multi-message receive), close, shutdown, endpoint queries, per-VM global host/live-socket information, live `socket:info/1` identity/state/success counters, truthful capability queries, and common host-backed boolean, listener-topology, buffer-size, and linger options. Open validates named, numeric, and default protocols through the host socket call. The first datagram `sendto` supports the host's implicit bind, and the wait-bearing operations have differential select/nowait coverage. Registry-backed monitor/enumeration, closed-handle and concurrent-waiter metadata, global esock controls, open-option behavior, most socket options, stream ancillary I/O and the `sendmmsg`/`sendv` scatter-send paths, several nowait paths, and local/raw/SCTP sockets remain incomplete. |
| `prim_net` | partial | Native `prim_net` host for address, hostname, interface, interface-index, and service lookup. The Linux network-namespace selector accepted by `net:getifaddrs(Extra)` is currently ignored. The interface host uses Linux-specific layouts and constants, so FreeBSD and Android builds do not yet compile. Differential: `dream_net_module_diff`. |
| `gen_udp` | partial | The ordinary datagram lifecycle, active/passive delivery, ownership transfer, mailbox flush, per-socket `inet:getstat`/`inet:info` counters, IPv4/IPv6 multicast membership and interface selection, and Linux ancillary send/receive are native. Several accepted inet options remain store-only. End-to-end TFTP and socket differentials exercise sustained UDP traffic. |
| `inet_udp` | partial | `inet_udp:open/1,2` and `close/1` intercepted to route to DREAM's native UDP socket. The only non-`gen_udp` caller is `inet_config:set_hostname/0`'s boot probe (`inet_udp:open(0, [])`); the intercept lets it succeed so the resolver domain default is OTP-correct (`[]` on a dotless hostname, not `"nodomain"`). The `gen_udp` backend path (`inet.erl` -> `inet_udp:open`) is shadowed wholesale by DREAM's `gen_udp:open` BIF, so this intercept fires only for the boot probe. |
| `net_kernel` | partial | `monitor_nodes/1,2`, `connect_node/1`, `disconnect_node/1`, `node/0`, and `nodes/0` are implemented through the Erlang-module BIFs and distribution substrate. In an unnamed CLI VM, `net_kernel:start/1,2` creates the native owner and `net_kernel:stop/0` closes ingress, reports peer node-down events, resets visible identity and per-incarnation scheduler/connection state, releases EPMD, and leaves that owner restartable under the same name. Dormant and statically named launches return OTP's `{error,not_found}` and `{error,not_allowed}` respectively. `connect_node/1` dials a peer from inside the VM: the `dreamvm_net_kernel` surrogate's `{connect, _, Node}` handle_call routes to `dreamvm_internal:connect_node/1`, which enqueues the dial for the daemon serve loop and traps until it resolves `true`/`false`. The OTP `net_kernel` gen_server is not hosted (the surrogate answers `is_auth` + `connect`); other connection-control calls reply `{error, unsupported}`. The native `net_kernel` host still replies `{error, not_supported}` to `{connect, _}`, a residual second front door. |
| `net_adm` | auto-loaded | Real OTP `net_adm.beam` (no native `net_adm:*` BIFs). `net_adm:ping/1` returns `pong`/`pang` from inside the VM: the `gen:call({net_kernel, Node}, ...)` it issues auto-connects: monitoring the remote registered name enqueues the dial (the monitor BIF's auto-connect hook) and the `[noconnect]` send buffers onto the pending connection, and the peer's `net_kernel` surrogate answers `is_auth`. An unreachable node is `pang` (no hang). `dreamvm cluster ping` remains for out-of-VM probing. |
| `dreamvm_internal` | DREAM-internal | Not an OTP module (also carries `emit_log_event/1`). `dreamvm_internal:connect_node/1` is the BEAM-triggered outbound-connect primitive the `net_kernel` surrogate routes `net_kernel:connect_node/1` through (enqueue dial + trap until resolved). |

### Security and crypto

| Module | Status | Notes |
| ------ | ------ | ----- |
| `crypto` | partial/faithful | The broad native surface covers hashes, MACs, PBKDF2, streaming and one-shot ciphers, AEAD, ECDH, DH, Edwards-curve DH (`eddh` over x25519), X448 key agreement (safe-Rust `x448` crate, default build), RSA, ECDSA, EdDSA, ML-KEM, ML-DSA, secure random values, and the standard information queries. Streaming cipher state uses typed DREAM resources. Some exotic algorithms and parameters still return `notsup`: SLH-DSA, brainpool and binary-field EC curves, and DSS. Ed448 is served by the default-on `c-openssl` backend in the shipped binary; the pure-Rust `--no-default-features` build returns `notsup` until a stable safe RFC8032 Ed448 backend ships. See the crypto crate documentation and the security-primitives backlog for the exact algorithm matrix. |
| `ssl` | partial (Phoenix path faithful) | Native rustls support covers TLS 1.2/1.3 listeners and clients, client and server certificates, SNI, ALPN, active delivery, socket options, automatic session reuse, server-side staged ClientHello handshakes, post-handshake key updates and exporters, and the Bandit/Phoenix and inets/httpd HTTPS paths. Confirmed gaps: DTLS, client-side ClientHello pauses, TLS 1.2 renegotiation, manual ticket export/replay, 0-RTT, the `session_id` entry of `connection_information/1,2`, and the rustls-specific control edges maintained in the crate scope. `update_keys/2` on TLS 1.2 is a deliberate deviation: a typed error where OTP crashes the caller. |

| `public_key` | partial | Real OTP `public_key` bytecode runs over native crypto and PKI support. PEM/DER, RSA and EC signing/verification, PKIX, key generation, CSR, JWT/JOSE, SSH host-key, and certificate paths have differential coverage. Exotic algorithms remain bounded by the crypto matrix. |

### OTP process groups and PubSub

| Module | Status | Notes |
| ------ | ------ | ----- |
| `pg` | auto-loaded | Real OTP `pg.beam` auto-loaded. No native `pg:*` BIFs; the host-side scope process runs as a DREAM BEAM process executing the OTP code directly. `pg:join/3`, `pg:leave/3`, `pg:get_members/2`, `pg:get_local_members/2`, `pg:which_groups/1`, `pg:monitor/2`, and `pg:demonitor/2` work, including cross-node synchronization exercised by Phoenix.PubSub acceptance. |
| `global` | auto-loaded | Real OTP `global.beam` auto-loaded. Used by `global_group`. Cross-node `register_name`/`sync`/`whereis_name`/`registered_names` converge on a multi-node cluster and match C BEAM on the name-conflict path (first register wins, a racing register is rejected, the registry settles to one owner). Covered by the `global_converge` and `global_conflict_diff` acceptance differentials. |
| `global_group` | auto-loaded | Real OTP `global_group.beam`. |

### Data structures and utilities

| Module | Status | Notes |
| ------ | ------ | ----- |
| `ets` | faithful | All standard ETS BIFs: new, insert, insert_new, lookup, lookup_element, delete, delete_object, match, match_object, match_delete, select, select_delete, foldl, foldr, tab2list, update_counter, update_element, first, last, next, prev, member, give_away, info, whereis, all. ETS is an in-memory Rust-backed store; used extensively by Phoenix and pg. The `{const, V}` match-spec op is implemented. |
| `persistent_term` | faithful | OTP's seven-function surface (`put/2`, `put_new/2`, `get/0,1,2`, `erase/1`, and `info/0`) is implemented over a per-VM table. Used by Phoenix routing and telemetry. |
| `re` | partial | `re:run/2,3`, `re:compile/1,2`, `re:match/2,3`, `re:split/2,3` implemented natively (regex crate backing). Not all OTP regex options are mapped. |
| `rand` | partial | `rand:seed/1,2`, `uniform/0,1`, `seed_s/1,2`, and `uniform_s/1,2` are implemented natively with Xoshiro256++. DREAM's generator does not produce bit-identical sequences to OTP's default `exsss` generator; see the crate documentation for the compatibility contract. |
| `zlib` | faithful | Bulk (`compress/1`, `uncompress/1`, `zip/1`, `unzip/1`, `gzip/1`, `gunzip/1`) and streaming/port-based interface (`open/0`, `deflateInit/1,2,6`, `deflate/2,3`, `deflateEnd/1`, `inflateInit/1,2,3`, `inflate/2,3`, `safeInflate/2`, `inflateReset/1`, `inflateEnd/1`, `deflateSetDictionary/2`) implemented natively (canonical zlib via `libz-sys`; byte-identical to C BEAM at the differential oracle boundary). Drives the transparent-gzip `file:open([compressed])` path through OTP's `raw_file_io_inflate`/`deflate`. |
| `zstd` | faithful | The real `zstd.beam` bytecode drives DREAM's native low-level `-nifs` leaves (`*_stream_nif`, `init_*`, `*_dict_nif`, `get_frame_header_nif`, ...) over the C `zstd` crate (libzstd, OTP's own backing lib, so compute is byte-identical). The one-shot MFA interception was retired, so `compress/1,2` returns OTP's iolist and honours `#{dictionary => _}` + every `compress_parameter`. Covered: one-shot + streaming/context (`context`/`stream`/`flush`/`finish`/`reset`/`close`), dictionaries (`dict/2,3`, cdict/ddict, `get_dict_id`), advanced params, `get_frame_header`. Differential: frame round-trips interop with OTP 29 and the `zstd` CLI. DREAM matches an OTP 29 `get_parameter` bug (boolean flags read back `false` because OTP returns the success code, not the value); the finding is [noted for upstream](upstream-issues.md#otp-zstd-boolean-parameter-readback). Deferred: `term_to_binary(T,[{compressed,zstd}])` (a separate erts surface). |
| `timer` | auto-loaded | Real OTP `timer.beam`. Uses `erlang:send_after` internals which are wired. |
| `calendar` | auto-loaded | Real OTP `calendar.beam`. |
| `proplists` | auto-loaded | Real OTP `proplists.beam`. |

### Logging and telemetry

| Module | Status | Notes |
| ------ | ------ | ----- |
| `logger` | auto-loaded | Real OTP `logger.beam` auto-loaded. No native `logger:*` BIFs; the logging pipeline runs via OTP code. The underlying `dreamvm_internal` BIFs (`emit_log_event`, `get_format_depth`, `limit_term`) are the native plumbing that `logger_server` routes through. The Elixir `Logger` frontend works (Phoenix log output visible). |
| `error_logger` | partial | `error_logger:get_format_depth/0`, `limit_term/1` implemented natively. Real OTP `error_logger.beam` auto-loads for the remaining surface; non-interactive CLI modes route output through `dreamvm_user_io`. |
| `telemetry` | auto-loaded | Real `telemetry` bytecode exercises attach, attach-many, execute, detach, and handler delivery end to end. Dedicated probes and a Mix-project differential establish faithful behavior for that surface. |

### Observability / OS metrics (os_mon)

| Module | Status | Notes |
| ------ | ------ | ----- |
| `cpu_sup` | auto-loaded (native service backend) | OTP's public module calls a registered native worker. Load values come from `/proc/loadavg`; utilization deltas come from `/proc/stat` and support `detailed` and `per_cpu`. The worker keeps one baseline per monitored caller and removes it on process exit. |
| `memsup` | auto-loaded (native service backend) | OTP's public module calls a registered native worker that caches `/proc/meminfo` samples, configuration, and alarms. Sizes are bytes and `cached_memory` folds `Cached + SReclaimable`. `Worst` is the largest process on the worker's scheduler, or `undefined` for `memsup_system_only`; VM-wide selection across multiple schedulers remains open. |
| `disksup` | auto-loaded (native service backend) | OTP's public module calls a registered native worker with cached samples, configuration, timers, and `{disk_almost_full, _}` alarms. Mounts come from `/proc/mounts`, sizes from safe `statvfs(2)`, and values retain OTP's KiB and capacity shapes. Known network filesystems are skipped. |
| `os_mon` | partial | The application runs through OTP machinery. Native `init/1` returns OTP's supervisor flags with registered native `cpu_sup`, `memsup`, and `disksup` child specs; `stop/1` clears native running state. Other functions remain ordinary OTP bytecode. `os_mon_callback_probe` covers lifecycle and public service calls end to end. |

### Code management

| Module | Status | Notes |
| ------ | ------ | ----- |
| `code` | partial (faithful for load/ensure path) | `code:ensure_loaded/1`, `code:load_file/1`, `code:which/1`, `code:get_path/0`, `code:add_path/1`, `code:add_patha/1`, `code:add_pathz/1`, `code:lib_dir/1`, `code:priv_dir/1`, `code:is_loaded/1`, `code:pre_loaded/0`, `code:all_loaded/0`, `code:purge/1`, `code:delete/1` intercepted as native BIFs over DREAM's code registry. Modules auto-load on demand, and module-level hot reload is implemented. |
| `init` | stubbed | `init:get_argument/1,2`, `init:get_arguments/0`, `init:get_plain_arguments/0` intercepted and answered from the scheduler's `InitArgs` table (populated from `--vm-args` / `-- erl_flags`). |

### BIFs not covered above (selected gaps)

| Module | Status | Notes |
| ------ | ------ | ----- |
| `asn1rt_nif` | partial | `decode_ber_tlv`, `encode_ber_tlv`, `encode_per_complete` implemented natively; used by Phoenix HTTPS certificate path |
| `jiffy` | partial | `jiffy:decode/1,2`, `jiffy:encode/1,2` implemented natively; used by JSON paths |
| `counters` | faithful | `counters:new/2`, `get/2`, `add/3`, `sub/3`, `put/3`, `info/1` implemented natively. Both `atomics` and `write_concurrency` backends are backed by atomic integer arrays. |
| `atomics` | faithful | `atomics:new/2` (via `erts_internal:atomics_new/2`), `get/2`, `put/3`, `add/3`, `add_get/3`, `exchange/3`, `compare_exchange/4`, `info/1` all implemented natively. The `atomics.erl` wrapper auto-loads and routes to DREAM's native BIFs. |
| `dreamvm` | native (DREAM-only) | First-party observability namespace, not an OTP module; purely additive (pure-BEAM code never calls `dreamvm:*`). `dreamvm:resource_info/0,1` reports the registered NIF resource labels and their host-process-wide live-allocation counts. No differential oracle applies (no OTP counterpart). |
| `dreamvm_native` | native (DREAM-only) | Additive native-process helpers. `get_state/1,2` use the standard `sys` system-message transport, return an inspectable service state directly, soften timeout to `'$busy'`, and return `undefined` when the target exits. Reply aliases are removed on every completion path so late replies do not leak into the caller mailbox. No differential oracle applies because OTP has no corresponding module. |
| `dreamvm_liveview` | native (DREAM-only) | Additive Rust LiveView dispatch surface, NOT an OTP module (pure-BEAM code never calls it). `template/1`, `mount/3`, `render_dynamics/3`, `handle_event/4`, and `handle_info/3` proxy the LiveView behaviour callbacks from the DREAM-shipped `DreamVM.LiveView.Adapter` module to registered Rust views. The term shapes it produces follow the phoenix_live_view wire contract (see `docs/design/rust-liveview.md`); conformance is exercised against real Phoenix by the acceptance tier, not an OTP differential (no OTP counterpart exists). |
| `dreamvm_test` | native (DREAM-only, capability-gated) | Additive BEAM-facing test veneer, not an OTP module, and absent on a production VM: it is present only when the VM is constructed with the matching test capability, so `function_exported(dreamvm_test, _, _)` is `false` and `ensure_loaded` reports `nofile` on production. `freeze/0`, `advance/1`, `unfreeze/0`, `compress/0` drive the VM's virtual clock (`clock` capability); `rust/2` calls a user-registered Rust double (`doubles` capability). No differential oracle applies (no OTP counterpart; the surface is test-only and capability-gated). |
| `inet_db` | partial | `register_socket/2` shadowed natively to accept a DREAM socket `Resource`; OTP's `is_port`-guarded clause `function_clause`s on it. Unblocks `peer.erl`'s socket-alternative accept path (`peer:start_link(#{connection => Port})`). The child launcher preserves `-origin` address lists, including mixed IPv4 and IPv6, as init arguments rather than application environment. Rest of `inet_db` runs as bytecode. |
| `erl_debugger` | partial | Core attach + line-breakpoint auto-hit/suspend/resume + `breakpoint/3` badkey taxonomy native. Substrate-blocked: suspended-process stack/frame-slot inspection (`stack_frames/2`, `peek_stack_frame_slot/4`, `xregs_count/1`, `peek_xreg/3`) and `breakpoints/1,3` executable-line discrimination (need `+beam_debug_info` debugger_flags + executable-line table DREAM drops). |
| `peer` | auto-loaded | Real OTP `peer.beam` runs on DREAM. Standard-I/O child nodes, default-distribution child boot, remote calls, clean stop, and the socket alternative have end-to-end or differential coverage. The complete `peer` option matrix is not yet claimed. |
| `ssh` | auto-loaded | Real OTP `ssh.beam` (+ `ssh_transport`, `ssh_connection`, `ssh_auth`, `ssh_file`) auto-loaded, backed by native `crypto` / `public_key` / `gen_tcp` BIFs. Differential-tested DREAM<->DREAM vs OTP 29.0.1 (`dreamvm-cli` `dream_ssh_pubkey_auth_diff`, `dream_ssh_tunnel_hostkey_diff`, `dream_pubkey_ssh_csr_diff`): kex `mlkem768x25519-sha256` (PQ-hybrid, offer byte-identical to OTP, pinned by `dream_ssh_client_offers_pq_hybrid_kex`) + curve25519 fallback; rsa-sha2-512 host key; userauth password + publickey (ssh-ed25519, ssh-rsa, ecdsa-sha2-nistp256); session `exec` channel; direct-tcpip forwarding + host-key verification. The maintained `dream_ssh_client_otp_daemon` integration test also covers a DREAM client against a foreign OTP daemon under CPU saturation; it is not ignored. |
| `ssh_sftp` / `ssh_sftpd` / `ssh_xfer` | auto-loaded | Real OTP `.beam` auto-loaded over the `ssh` channel above. Full SFTP surface differential-tested DREAM<->DREAM vs OTP 29.0.1 (`dreamvm-cli` `dream_sftp_differential`): `write_file`/`read_file`, `read_file_info` (`#file_info{}` over SFTP), `make_dir`/`list_dir`, handle `open`/`write`/`read`/`position`/`close`, `pread`/`pwrite`, `position(eof)`+append, `opendir`/`readdir`, `make_symlink`/`read_link`, `rename`/`delete`/`del_dir`, error cases, 256 KiB multi-packet transfer. |

---

## Phoenix / Elixir stack expectations

What a Phoenix-shaped program needs, and its current status.

| Requirement | Status | Evidence |
| ----------- | ------ | -------- |
| ETS for PubSub routing tables | faithful | Acceptance: pg broadcast via ETS shim is the tested path |
| `pg` host-side scope + cross-node sync | faithful | Acceptance: 3-node pg mesh converges |
| `ssl` TLS listener (Bandit) | faithful | Acceptance: HTTPS endpoint binds and accepts connections |
| `crypto` HMAC + strong_rand (Phoenix session tokens) | faithful | Phoenix.Token uses `crypto:mac` which is implemented |
| `gen_tcp` for Bandit plain-HTTP listener | faithful | Acceptance: plain HTTP endpoint |
| `application:ensure_all_started` (Phoenix boot tree) | faithful | Acceptance: full Phoenix + Bandit + Phoenix.PubSub + Phoenix.Presence boot |
| `persistent_term` (Phoenix router table) | faithful | Used on every request; acceptance passes |
| On-demand code loading (hundreds of modules) | faithful | The runtime auto-loads modules lazily |
| Hot code reload | faithful | `code:purge/1` and `code:load_file/1` are exercised by acceptance tests |
| `telemetry` events (Phoenix metrics, request logging) | faithful | Attach, attach-many, execute, detach, and handler delivery run end to end in telemetry probes and a Mix-project differential |
| `file` write ops (Phoenix access log, static file cache) | partial | Common write, copy, compressed-file, and archive paths run over OTP `file` code backed by DREAM's native substrate; the complete option surface is not yet claimed |
| `io` interactive / group-leader (IEx, mix tasks) | faithful | Real `user_drv`/`group`/`prim_tty` path with PTY differential coverage for Erlang and IEx shells. Non-interactive launch modes select `dreamvm_user_io`, which carries ordinary `io_request` output and reads piped standard input with Erlang and Elixir differential coverage. |
| `public_key` / X.509 parsing (custom cert handling) | partial | OTP `public_key` code runs over native crypto support; PEM/DER, signing, verification, PKIX, CSR, JWT/JOSE, and SSH certificate paths have differential coverage, while exotic algorithms remain bounded by the crypto matrix |
| `gen_udp` (UDP application traffic) | partial | Native open, send, receive, close, and controlling-process paths carry end-to-end TFTP and socket differentials; the complete OTP option surface is not yet claimed |

---

## Summary

DREAM is a faithful execution environment for the Phoenix LiveView
/ PubSub / Presence stack in a 3-node cluster over TLS distribution.
The maintained acceptance suite is the documented cluster-level evidence.

This matrix records tested surfaces, not a blanket claim for every OTP
option. Rows marked partial identify the remaining boundaries; deployment
requirements beyond the acceptance and differential coverage need a targeted
oracle rather than an inference from module presence.

For a complete picture of what is deferred and why, see
`docs/process/backlog.md` *BEAM-compat bugs* sections.
