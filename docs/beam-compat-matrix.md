# BEAM compatibility matrix

Coverage status for OTP stdlib modules and the Phoenix/Elixir stack.

Ground-truth methodology:

- **BIF presence**: `grep -rln "#\[bif\]|BIF_REGISTRY" crates/` -- each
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

- **faithful** -- DREAM's behaviour on real `.beam` inputs matches
  C BEAM at the documented acceptance or differential-test boundary.
- **partial** -- some functions are implemented natively; others are
  auto-loaded from OTP `.beam` files or raise undef.
- **stubbed** -- the module is intercepted in the VM dispatch loop
  and returns a no-op or synthetic result instead of running the real
  OTP code.
- **auto-loaded** -- no native BIFs; DREAM auto-loads the real OTP
  `.beam` file from the code path. Faithfulness depends on which
  opcodes that module uses; any unsupported opcode raises
  `UnsupportedInstruction`.
- **unimplemented** -- no native BIFs and not auto-loaded by any
  current acceptance path. Calling any export raises undef.
- **(verify)** -- coverage is uncertain and should be verified by
  running the acceptance harness or a targeted differential test.

---

## Stdlib modules

### Core language / runtime

| Module | Status | Notes |
| ------ | ------ | ----- |
| `erlang` | partial/faithful | ~100 BIFs implemented natively (arithmetic, comparison, type tests, list/tuple/map ops, atom/binary/integer conversion, process ops: spawn, send, exit, link, monitor, node, nodes, process_flag, process_info; binary ops; float math). See detail table below. Missing: `erlang:error/3` EEP-54 stacktrace enrichment, `bs_get_integer2` non-byte-aligned binary, remote-process stacktrace. |
| `lists` | faithful | All standard `lists:*` BIFs implemented: append, concat, delete, droplast, duplicate, flatten, key*/keysort, last, max, member, merge, min, nth, nthtail, prefix, reverse, seq, sort, subtract, suffix, sum, umerge, unzip, unzip3, usort, zip, zip3. HO BIFs (foldl/foldr/map/foreach/filter) cannot park on closure-side receive (see backlog `apply_fun` item). |
| `maps` | faithful | All standard `maps:*` BIFs: find, from_keys, from_list, get, is_key, keys, map_next, merge, new, put, remove, size, take, to_list, update, update_with, values, with, without. HO BIFs (fold, map, filter) have same apply_fun limitation as `lists`. |
| `binary` | faithful | Part, compile_pattern, match, matches, longest_common_prefix, split, copy, decode_packet, bin_to_list, list_to_binary, at, part. Standard binary module surface. |
| `string` | partial | `string:list_to_float/1` implemented natively (strtod-style prefix parse, returns `{Float,Rest}` or `{error,no_float}`). Remainder auto-loaded from OTP `.beam`. Ops that use bit-syntax may hit the `bs_get_integer2` unaligned deferral. |
| `unicode` | partial | `characters_to_binary/2`, `characters_to_list/2` implemented natively (erlang module dispatch). Full `unicode` module surface auto-loaded from OTP. |
| `math` | faithful | All standard math BIFs: sin, cos, tan, asin, acos, atan, atan2, sinh, cosh, tanh, asinh, acosh, atanh, exp, log, log2, log10, pow, sqrt, erf, erfc, ceil, floor, fmod. |

### OTP process / application infrastructure

| Module | Status | Notes |
| ------ | ------ | ----- |
| `application` | auto-loaded | Real OTP `application.beam` auto-loaded. The underlying `application_controller` gen_server runs as the real OTP process (Rust AC retired by ADR 0012), making `application:ensure_all_started/1`, `start/1`, `stop/1`, `get_env/2,3`, `set_env/3,4`, `which_applications/0`, and `loaded_applications/0` work via standard OTP delegation. The acceptance suite boots a full Phoenix application tree through this path. |
| `application_controller` | partial | Real OTP `application_controller.beam` auto-loaded for most paths. DREAM intercepts `get_env/2,3` to return safe defaults (`undefined` / `Default`) when `ac_tab` does not exist (probes that call CT or OTP modules without a full AC boot). All other `application_controller:*` calls delegate through the standard OTP gen_server process started at boot. The Rust AC was retired by ADR 0012. |
| `gen_server` | auto-loaded | DREAM auto-loads the real OTP `gen_server.beam`. Works for typical gen_server usage. Limitation: closures inside gen_server callbacks cannot park on receive (apply_fun trap+resume not yet implemented). |
| `supervisor` | auto-loaded | Real OTP `supervisor.beam` auto-loaded. Accepts standard child specs; restarts work. Limitation: same apply_fun restriction for supervisors using `check_startspec` with funs. |
| `gen_statem` | auto-loaded | Real OTP `gen_statem.beam`. Works for standard state-machine usage; apply_fun limitation applies to closure-bearing callback maps. |
| `gen_event` | auto-loaded | Real OTP `gen_event.beam`. |
| `proc_lib` | auto-loaded | Real OTP `proc_lib.beam`. Used by gen_server/supervisor start paths. |
| `sys` | auto-loaded | Real OTP `sys.beam`. |
| `release_handler` | partial | Real OTP `release_handler.beam`/`release_handler_1.beam` auto-loaded and run unmodified for the whole relup surface (R1-R7: code-swap BIFs, the `sys`-chain, `install_release`, the RELEASES lifecycle) -- see `docs/design/release-handling-and-dist-applications.md`. DREAM intercepts `install_release/1,2` up front to fail loud with `{error, no_erts_upgrade_path}` when the target release's `erts_vsn` differs from DREAM's own (no in-process ERTS swap is possible); a same-ERTS relup runs the real `.beam` end to end. `restart_emulator` is a clean halt (delegated to systemd/Docker/k8s), not C BEAM's in-process reboot-and-continue. See `docs/design/cluster-atomic-load.md` §3. |
| `heart` | stubbed | DREAM withholds `-heart` from `init_args` (no external watchdog process to hand a command to), so the real `heart.beam` process never starts. `heart:set_cmd/1`, `get_cmd/0`, `clear_cmd/0` are intercepted as harmless no-ops (`ok` / `{ok, ""}`) rather than raising `badarg` against the unregistered `heart` name -- this is what real `release_handler.erl` calls on the way to both restart flavours. |

### I/O, file, and OS

| Module | Status | Notes |
| ------ | ------ | ----- |
| `io` | partial | Native formatting fast paths coexist with the real OTP `io` module and group-leader protocol. `dreamvm erl` and `dreamvm iex` run OTP's `user_drv`/`group` stack; line input, editing, completion, Ctrl-C, resize, and job control are covered by PTY differential tests. The row remains partial because this matrix does not claim every `io:*` request form. |
| `io_lib` | auto-loaded | Real OTP `io_lib.beam` auto-loaded. Used for formatting; works for the OTP logger path. |
| `file` | partial | Top-level `file:*` code auto-loads from OTP over native `prim_file` operations. Read, write, copy, compressed-file, and archive paths have end-to-end coverage; the complete OTP file surface is not yet claimed. |
| `prim_file` | partial | BIFs listed above under `file`, plus `ipread_s32bu_p32bu/3` (dets slot-lookup indexed pread). `get_cwd/0` calls `std::env::current_dir()` directly (no sandbox). |
| `dets` | auto-loaded | No native dets BIFs; auto-loaded from OTP `.beam` files, backed by DREAM's `prim_file` substrate (including the newly added `prim_file:ipread_s32bu_p32bu/3` BIF). Core ops work: `open_file/1,2`, `close/1`, `insert/2`, `lookup/2`, `member/2`, `info/1,2`, `sync/1`, `first/1`, `next/2`, `delete/2`, `delete_all_objects/1`, `safe_fixtable/2`. Scan-based ops (`foldl/3`, `traverse/2`, `select/*`, `match/*`) fail with bad_object from the freelist scan path; under investigation. |
| `prim_buffer` | faithful | Mutable byte-buffer NIF surface: `new/0`, `size/1`, `copying_read/2`, `write/2`, `skip/2`, `wipe/1`, `find_byte_index/2`. Backed by a Rust `Arc<Mutex<Vec<u8>>>` resource; semantics match the OTP NIF surface (`prim_buffer_nif.c`). Used by `prim_file` streaming I/O path. |
| `prim_tty` | faithful (interactive CLI path) | Native NIF bindings back OTP's real `prim_tty.beam`, including terminal setup, read/write readiness, geometry, character widths, and terminfo expansion. `dreamvm erl` and IEx exercise this stack over real PTYs; non-interactive CLI modes use `dreamvm_user_io` instead. |
| `standard_error` | partial | Non-interactive modes register a `dreamvm_user_io` I/O server as `standard_error` and route writes to host stderr. Compiler, logger, locale/encoding, and formatting differentials exercise this path; the complete OTP internal surface is not yet claimed. |
| `os` | partial | `os:system_time/0,1`, `os:perf_counter/0,1`, `os:getenv/1,2` implemented natively. |
| `erl_prim_loader` | stubbed | All `erl_prim_loader:*` calls are intercepted; `get_file/1` delegates to `prim_file`, `list_dir/1` delegates to `prim_file:list_dir`. Used by `code:load_file` internals. |

### Networking and distribution

| Module | Status | Notes |
| ------ | ------ | ----- |
| `gen_tcp` | faithful | `gen_tcp:listen/2`, `accept/1,2`, `connect/3,4`, `send/2`, `recv/2,3`, `close/1`, `controlling_process/2`, `setopts/2`, `getopts/2`, `sockname/1`, `peername/1`, `port/1` implemented natively over Tokio + `std::net`. Trap-and-resume for recv/send/accept. A `connect` with no explicit `{active, _}` defaults to `{active, true}` (OTP `inet:connect_options/2`) and arms the active-mode reader at trap-resume, so the connecting process receives `{tcp, S, Data}` without any `setopts`/`controlling_process` hop (the `erl_epmd:names/1` NAMES round-trip path). |
| `inet` | faithful | `inet:setopts/2`, `getopts/2`, `sockname/1`, `peername/1`, `close/1`, `controlling_process/2` implemented natively. |
| `prim_inet` | partial | Some functions delegated from `inet` and `gen_tcp` internals. (verify: full prim_inet surface) |
| `prim_socket` | faithful | Native `prim_socket` host (`dreamvm-bif-inet/src/socket_nif.rs`) intercepting the `prim_socket` public API so the modern `socket:*` module works: open/bind/connect/listen/accept/send/recv/sendto/recvfrom/close/shutdown/setopt/getopt/sockname/peername over `socket2`/Tokio, handles as real `reference()`s, trap-and-resume for wait-bearing ops (no scheduler block). Differential: `dream_socket_module_diff`. Deferred loud `notsup`: `recvmsg`/`sendmsg`/`sendfile`/sctp/ancillary data, the `select`/`nowait` async mode, per-op timeout fidelity, `socket:info`/`supports`. |
| `prim_net` | faithful | Native `prim_net` host (`dreamvm-bif-inet/src/net_nif.rs`, ADR 0021 necessary-FFI) for the modern `net:*` module: `getaddrinfo/1,2`, `gethostname/0`, `getifaddrs/0,1`, `if_names/0`, `if_name2index/1`, `if_index2name/1`, `getservbyname`/`getservbyport`. Nothing `notsup` on Linux (matches OTP 29 esock). Differential: `dream_net_module_diff`. |
| `gen_udp` | partial | `gen_udp:open/1,2`, `close/1`, `send/3,4`, `recv/2,3`, `controlling_process/2` implemented natively in `dreamvm-bif-inet`. End-to-end TFTP and socket differentials exercise sustained UDP traffic; the complete OTP option surface is not yet claimed. |
| `inet_udp` | partial | `inet_udp:open/1,2` and `close/1` intercepted to route to DREAM's native UDP socket. The only non-`gen_udp` caller is `inet_config:set_hostname/0`'s boot probe (`inet_udp:open(0, [])`); the intercept lets it succeed so the resolver domain default is OTP-correct (`[]` on a dotless hostname, not `"nodomain"`). The `gen_udp` backend path (`inet.erl` -> `inet_udp:open`) is shadowed wholesale by DREAM's `gen_udp:open` BIF, so this intercept fires only for the boot probe. |
| `net_kernel` | partial | `monitor_nodes/1,2`, `connect_node/1`, `disconnect_node/1`, `node/0`, `nodes/0` implemented (via erlang module BIFs + dist substrate). `connect_node/1` DIALS a peer from inside the VM: the `dreamvm_net_kernel` surrogate's `{connect, _, Node}` handle_call routes to `dreamvm_dist:connect_node/1`, which enqueues the dial for the daemon serve loop (`DreamNode::connect`) and traps until it resolves `true`/`false`. The OTP `net_kernel` gen_server is not hosted (the surrogate answers `is_auth` + `connect`); other connection-control calls reply `{error, unsupported}`. The native `net_kernel` host (the non-distributed / `net_kernel:start`-brought-up path) still replies `{error, not_supported}` to `{connect, _}` -- a residual second front door. |
| `net_adm` | auto-loaded | Real OTP `net_adm.beam` (no native `net_adm:*` BIFs). `net_adm:ping/1` returns `pong`/`pang` from inside the VM: the `gen:call({net_kernel, Node}, ...)` it issues AUTO-CONNECTS -- monitoring the remote registered name enqueues the dial (the monitor BIF's auto-connect hook) and the `[noconnect]` send buffers onto the pending connection, and the peer's `net_kernel` surrogate answers `is_auth`. An unreachable node is `pang` (no hang). `dreamvm cluster ping` remains for out-of-VM probing. |
| `dreamvm_dist` | DREAM-internal | Not an OTP module. `dreamvm_dist:connect_node/1` is the BEAM-triggered outbound-connect primitive the `net_kernel` surrogate routes `net_kernel:connect_node/1` through (enqueue dial + trap until resolved). See `dreamvm-bif-erlang::lifecycle`. |

### Security and crypto

| Module | Status | Notes |
| ------ | ------ | ----- |
| `crypto` | partial/faithful | Broad native surface (RustCrypto-family backing). Hashes: `hash`/`hash_init`/`hash_update`/`hash_final`/`hash_xof`/`hash_final_xof`; MAC: `mac`; KDF: `pbkdf2_hmac`. Ciphers: streaming `crypto_init`/`crypto_update`/`crypto_final` + one-shot `crypto_one_time` **including AEAD `crypto_one_time_aead`** -- the streaming context is `Resource<T>`-backed (`CipherStateResource` + typed downcast). Public-key: `generate_key`/`compute_key` (ecdh/dh/rsa), `sign`/`verify` (ECDSA/EdDSA), RSA `public_encrypt`/`private_decrypt`/`public_decrypt`/`private_encrypt`, `mod_pow`. **PQC KEM: `encapsulate_key`/`decapsulate_key`** (ML-KEM). **PQC signature: `sign`/`verify`/`generate_key` for ML-DSA (`mldsa44`/`mldsa65`/`mldsa87`, FIPS 204, RustCrypto `ml-dsa` -- OTP-cross-verified).** Plus `strong_rand_bytes`/`strong_rand_range`, `hash_equals`, `cipher_info`/`hash_info`, `supports`, `info_fips`. Some exotic curves/params raise `notsup` -- the residual signature tail (SLH-DSA, ed448, brainpool/binary EC, DSS) awaits a mature pure-Rust crate or the #95 C backend (see the crate for the exact covered set + `## Security primitives` in backlog for residuals). **(Row corrected 2026-07-03: the prior "AEAD / keygen / ECDSA not implemented" note was stale -- all three have been implemented.)** |
| `ssl` | faithful (Phoenix path) | `ssl:listen/2`, `ssl:transport_accept/1,2`, `ssl:handshake/1,2`, `ssl:send/2`, `ssl:recv/2,3`, `ssl:close/1`, `ssl:peername/1`, `ssl:sockname/1`, `ssl:setopts/2`, `ssl:getopts/2`, `ssl:controlling_process/2`, `ssl:negotiated_protocol/1`, `ssl:peercert/1` implemented natively over rustls. Covers the Bandit TLS listener + Phoenix HTTPS path. Not implemented: client-side mutual TLS verify in app code (distinct from dist TLS which works). |
| `public_key` | partial | Real OTP `public_key` bytecode runs over native crypto and PKI support. PEM/DER, RSA and EC signing/verification, PKIX, key generation, CSR, JWT/JOSE, SSH host-key, and certificate paths have differential coverage. Exotic algorithms remain bounded by the crypto matrix. |

### OTP process groups and PubSub

| Module | Status | Notes |
| ------ | ------ | ----- |
| `pg` | auto-loaded | Real OTP `pg.beam` auto-loaded. No native `pg:*` BIFs; the host-side scope process runs as a DREAM BEAM process executing the OTP code directly. `pg:join/3`, `pg:leave/3`, `pg:get_members/2`, `pg:get_local_members/2`, `pg:which_groups/1`, `pg:monitor/2`, and `pg:demonitor/2` work, including cross-node synchronization exercised by Phoenix.PubSub acceptance. |
| `global` | auto-loaded | Real OTP `global.beam` auto-loaded. Used by `global_group`; works at the module-load level. (verify: full global registration surface under multi-node) |
| `global_group` | auto-loaded | Real OTP `global_group.beam`. |

### Data structures and utilities

| Module | Status | Notes |
| ------ | ------ | ----- |
| `ets` | faithful | All standard ETS BIFs: new, insert, insert_new, lookup, lookup_element, delete, delete_object, match, match_object, match_delete, select, select_delete, foldl, foldr, tab2list, update_counter, update_element, first, last, next, prev, member, give_away, info, whereis, all. ETS is an in-memory Rust-backed store; used extensively by Phoenix and pg. The `{const, V}` match-spec op is implemented. |
| `persistent_term` | faithful | `persistent_term:put/2`, `get/1,2`, `erase/1`, `info/0,1` implemented natively. Used by Phoenix router and telemetry. |
| `re` | partial | `re:run/2,3`, `re:compile/1,2`, `re:match/2,3`, `re:split/2,3` implemented natively (regex crate backing). Not all OTP regex options are mapped. |
| `rand` | partial | `rand:seed/1,2`, `uniform/0,1`, `seed_s/1,2`, `uniform_s/1,2` implemented natively in `dreamvm-bif-erlang::rand_mod` (Xoshiro256++ PRNG). `rand.beam` uses opcode `bs_get_float2` (unimplemented), so native BIFs are required to bypass the Erlang body. Note: DREAM's generator does not produce bit-identical sequences to OTP's `exsss` default; see crate doc for contract details. |
| `zlib` | yes | Bulk (`compress/1`, `uncompress/1`, `zip/1`, `unzip/1`, `gzip/1`, `gunzip/1`) and streaming/port-based interface (`open/0`, `deflateInit/1,2,6`, `deflate/2,3`, `deflateEnd/1`, `inflateInit/1,2,3`, `inflate/2,3`, `safeInflate/2`, `inflateReset/1`, `inflateEnd/1`, `deflateSetDictionary/2`) implemented natively in `dreamvm-bif-erlang::zlib_mod` (canonical zlib via `libz-sys`; byte-identical to C BEAM). Drives the transparent-gzip `file:open([compressed])` path through OTP's `raw_file_io_inflate`/`deflate`. |
| `zstd` | faithful | The real `zstd.beam` bytecode drives DREAM's native low-level `-nifs` leaves (`*_stream_nif`, `init_*`, `*_dict_nif`, `get_frame_header_nif`, ...) in `dreamvm-bif-zstd` over the C `zstd` crate (libzstd, ADR 0021 necessary-FFI; OTP's own backing lib, so compute is byte-identical). The one-shot MFA interception was retired, so `compress/1,2` returns OTP's iolist and honours `#{dictionary => _}` + every `compress_parameter`. Covered: one-shot + streaming/context (`context`/`stream`/`flush`/`finish`/`reset`/`close`), dictionaries (`dict/2,3`, cdict/ddict, `get_dict_id`), advanced params, `get_frame_header`. Differential (ADR 0008): frame round-trips interop with OTP 29 and the `zstd` CLI. DREAM matches an OTP 29 `get_parameter` bug (boolean flags read back `false` -- OTP returns the success code, not the value; filed upstream). Deferred: `term_to_binary(T,[{compressed,zstd}])` (a separate `dreamvm-etf` erts surface). |
| `timer` | auto-loaded | Real OTP `timer.beam`. Uses `erlang:send_after` internals which are wired. |
| `calendar` | auto-loaded | Real OTP `calendar.beam`. |
| `proplists` | auto-loaded | Real OTP `proplists.beam`. |

### Logging and telemetry

| Module | Status | Notes |
| ------ | ------ | ----- |
| `logger` | auto-loaded | Real OTP `logger.beam` auto-loaded. No native `logger:*` BIFs; the logging pipeline runs via OTP code. The underlying `dreamvm_internal` BIFs (`emit_log_event`, `get_format_depth`, `limit_term`) in `dreamvm-logging` are the native plumbing that `logger_server` routes through. The Elixir `Logger` frontend works (Phoenix log output visible). |
| `error_logger` | partial | `error_logger:get_format_depth/0`, `limit_term/1` implemented natively in `dreamvm-logging`. Real OTP `error_logger.beam` auto-loads for the remaining surface; non-interactive CLI modes route output through `dreamvm_user_io`. |
| `telemetry` | auto-loaded | Real `telemetry` bytecode exercises attach, attach-many, execute, detach, and handler delivery end to end. Dedicated probes and a Mix-project differential establish faithful behavior for that surface. |

### Observability / OS metrics (os_mon)

| Module | Status | Notes |
| ------ | ------ | ----- |
| `cpu_sup` | partial | `cpu_sup:avg1/0`, `avg5/0`, `avg15/0`, `nprocs/0` intercepted as native BIFs (`dreamvm-bif-os-mon`) that read `/proc/loadavg` directly: `avgN = round(LoadN * 256)` (`cpu_sup.erl::sunify/1`), `nprocs = ` the loadavg `/`-denominator. DREAM ships no os_mon port executable, so the gen_server's port path is bypassed; the values match what the gen_server would have returned on Linux. `cpu_sup:util/0,1` is intercepted too: a delta over `/proc/stat` per-CPU jiffy counters (`cpu_util_diff`/`cpu_util_rel` port) returning `{Cpus, Busy, NonBusy, []}` and the `detailed`/`per_cpu` variants. The previous-sample state is globally keyed (a single process-wide snapshot) rather than per-caller pid, since a `#[bif]` body carries no caller pid and DREAM is single-tenant -- benign for the fixed-interval polling workload. |
| `memsup` | partial | `memsup:get_system_memory_data/0` (the `[{atom(), bytes}]` proplist over `/proc/meminfo` per `?EXT_MEM_MAP`), `memsup:get_memory_data/0` (`{Total, Allocated, undefined}`; system-only shape), and `memsup:get_os_wordsize/0` intercepted as native BIFs (`dreamvm-bif-os-mon`). Sizes in bytes (kB * 1024, matching `memsup.c`'s procfs `pagesize = 1024`). `cached_memory` folds `Cached + SReclaimable`. `get_memory_data/0`'s `Worst` is always `undefined` (the largest-process scan is not wired; the LiveDashboard memory page does not use it). This is the LiveDashboard / PromEx memory unblock. |
| `disksup` | partial | `disksup:get_disk_data/0` (`[{Id, KiBTotal, Capacity}]`), `get_disk_info/0,1` (OTP 26+, `[{Id, KiBTotal, KiBAvailable, Capacity}]`), `get_check_interval/0` (default `1_800_000` ms) and `get_almost_full_threshold/0` (default `80`) intercepted as native BIFs (`dreamvm-bif-os-mon`). Mounts from `/proc/mounts`, sizes from `statvfs(2)` via `rustix` (safe, no `unsafe`). Sizes are KiB (1024-byte blocks, contrast memsup's bytes); `Capacity` is the GNU-`df` percent `ceil(100*used/(used+avail))`. Network FS types are skipped (hung-mount safety / `df -l`); `tmpfs`/`overlay`/`devtmpfs` are kept (real `df -l` lists them) and zero-block pseudo mounts drop out via the `KiBTotal > 0` filter -- verified against `df -lk -x squashfs`. The `{disk_almost_full, _}` alarm_handler alarm is not replicated (the dashboard read path does not depend on alarms). |
| `os_mon` | partial | The `:os_mon` *application* runs as real `os_mon.beam` EXCEPT `os_mon:init/1` (the supervisor callback `os_mon:start/2` invokes via `supervisor:start_link({local, os_mon_sup}, os_mon, [])`), which is intercepted (`dreamvm-bif-os-mon`) to return `{ok, {{one_for_one, 4, 3600}, []}}` -- the OTP unix `SupFlags` (`os_mon.erl::init/1`) with an EMPTY child list. Unmodified, `init/1` returns child specs for the `cpu_sup`/`memsup`/`disksup` gen_servers, each of which opens an os_mon C port in `init/1` (`disksup` does `open_port({spawn, "sh -s disksup 2>&1"}, ...)`); DREAM ships no such ports, so a real child start crashes (`{shutdown, {failed_to_start_child, disksup, badarg}}`) and `application:ensure_all_started(os_mon)` fails. The empty-children no-op makes the app start cleanly so dependents (Phoenix LiveDashboard, PromEx) boot; the gen_servers' public API is served by the native cpu_sup/memsup/disksup intercepts above. `os_mon:call/3`, `get_env/2`, `open_port/2` are NOT intercepted and run as real beam (unreachable for the intercepted public API). Proven end-to-end by `crates/dreamvm/tests/os_mon_callback_probe.rs` (app start + the LiveDashboard `os_mon_callback/0` MFA sequence). |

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
| `counters` | faithful | `counters:new/2`, `get/2`, `add/3`, `sub/3`, `put/3`, `info/1` implemented natively in `dreamvm-bif-erlang::counters`. Both `atomics` and `write_concurrency` backends backed by `Arc<Vec<AtomicI64>>`. |
| `atomics` | faithful | `atomics:new/2` (via `erts_internal:atomics_new/2`), `get/2`, `put/3`, `add/3`, `add_get/3`, `exchange/3`, `compare_exchange/4`, `info/1` all implemented natively in `dreamvm-bif-erlang::erts_internal`. The `atomics.erl` wrapper auto-loads and routes to DREAM's native BIFs. |
| `dreamvm` | native (DREAM-only) | First-party observability namespace, NOT an OTP module -- purely additive (pure-BEAM code never calls `dreamvm:*`). `dreamvm:resource_info/0,1` (v0.7 NIF-3) reports the live NIF resource types registered via `#[resource]` and their live-instance counts, from `dreamvm-bif-erlang::dreamvm_mod`. No differential oracle applies (no OTP counterpart). |
| `dreamvm_native` | native (DREAM-only) | Additive native-process helpers. `get_state/1,2` use the standard `sys` system-message transport, return an inspectable service state directly, soften timeout to `'$busy'`, and return `undefined` when the target exits. Reply aliases are removed on every completion path so late replies do not leak into the caller mailbox. No differential oracle applies because OTP has no corresponding module. |
| `inet_db` | partial | `register_socket/2` shadowed natively (`dreamvm-bif-inet`) to accept a DREAM socket `Resource`; OTP's `is_port`-guarded clause `function_clause`s on it. Unblocks `peer.erl`'s socket-alternative accept path (`peer:start_link(#{connection => Port})`). Rest of `inet_db` runs as bytecode. |
| `erl_debugger` | partial | Core attach + line-breakpoint auto-hit/suspend/resume + `breakpoint/3` badkey taxonomy native (`erl_debugger.rs`). Substrate-blocked: suspended-process stack/frame-slot inspection (`stack_frames/2`, `peek_stack_frame_slot/4`, `xregs_count/1`, `peek_xreg/3`) and `breakpoints/1,3` executable-line discrimination (need `+beam_debug_info` debugger_flags + executable-line table DREAM drops). |
| `peer` | unimplemented | |
| `ssh` | auto-loaded | Real OTP `ssh.beam` (+ `ssh_transport`, `ssh_connection`, `ssh_auth`, `ssh_file`) auto-loaded, backed by native `crypto` / `public_key` / `gen_tcp` BIFs. Differential-tested DREAM<->DREAM vs OTP 29.0.1 (`dreamvm-cli` `dream_ssh_pubkey_auth_diff`, `dream_ssh_tunnel_hostkey_diff`, `dream_pubkey_ssh_csr_diff`): kex `mlkem768x25519-sha256` (PQ-hybrid, offer byte-identical to OTP -- pinned by `dream_ssh_client_offers_pq_hybrid_kex`) + curve25519 fallback; rsa-sha2-512 host key; userauth password + publickey (ssh-ed25519, ssh-rsa, ecdsa-sha2-nistp256); session `exec` channel; direct-tcpip forwarding + host-key verification. Residual: a DREAM ssh *client* against a *foreign* (OTP/OpenSSH) daemon can time out `ssh:connect` under load -- single-scheduler gen_tcp reader-starvation (dispatch-cliff / sched-R6 perf class, NOT crypto/framing; `dream_ssh_client_otp_daemon` stays `#[ignore]`d). |
| `ssh_sftp` / `ssh_sftpd` / `ssh_xfer` | auto-loaded | Real OTP `.beam` auto-loaded over the `ssh` channel above. Full SFTP surface differential-tested DREAM<->DREAM vs OTP 29.0.1 (`dreamvm-cli` `dream_sftp_differential`): `write_file`/`read_file`, `read_file_info` (`#file_info{}` over SFTP), `make_dir`/`list_dir`, handle `open`/`write`/`read`/`position`/`close`, `pread`/`pwrite`, `position(eof)`+append, `opendir`/`readdir`, `make_symlink`/`read_link`, `rename`/`delete`/`del_dir`, error cases, 256 KiB multi-packet transfer. |

---

## Phoenix / Elixir stack expectations

What a Phoenix-shaped program needs, and its current verified status.

| Requirement | Status | Evidence |
| ----------- | ------ | -------- |
| ETS for PubSub routing tables | faithful | G1b acceptance: pg broadcast via ETS shim is the tested path |
| `pg` host-side scope + cross-node sync | faithful | G1b acceptance: 3-node pg mesh converges |
| `ssl` TLS listener (Bandit) | faithful | G1b acceptance: HTTPS endpoint binds and accepts connections |
| `crypto` HMAC + strong_rand (Phoenix session tokens) | faithful | Phoenix.Token uses `crypto:mac` which is implemented |
| `gen_tcp` for Bandit plain-HTTP listener | faithful | G1a acceptance: plain HTTP endpoint |
| `application:ensure_all_started` (Phoenix boot tree) | faithful | G1a/G1b acceptance: full Phoenix + Bandit + Phoenix.PubSub + Phoenix.Presence boot |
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

This matrix records verified surfaces, not a blanket claim for every OTP
option. Rows marked partial identify the remaining boundaries; deployment
requirements beyond the acceptance and differential coverage need a targeted
oracle rather than an inference from module presence.

For a complete picture of what is deferred and why, see
`docs/process/backlog.md` *BEAM-compat bugs* sections.
