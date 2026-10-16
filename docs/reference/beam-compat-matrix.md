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
| `erlang` | partial/faithful | ~100 BIFs implemented natively (arithmetic, comparison, type tests, list/tuple/map ops, atom/binary/integer conversion, process ops, binary ops, and float math). `iolist_size/1` uses a rooted yielding walk with bounded slices and OTP visit charges; deep nesting and late invalid elements retain their original error behavior. An unconnected `erlang:send/3` with `[noconnect]` returns before distribution publication, ordinary tracing, or sequential-token advancement. Textual identity parsing, EEP-54 errors, partial-bit extraction, remote-monitor failure, seq-trace serials, dirty-scheduler state, process lifecycle validation, external-port exit classification, and timer options are covered. Explicit suspension preserves the remaining duration of receive deadlines and direct-PID recipient BIF timers until the final hold is released, including suspender exit. Name-addressed timers keep fire-time lookup. Paused BIF references answer `false` to read/cancel, while a wrapped timeout retains its public reference. Saved-call history retains chronological MFA, send, matched-receive and timeout entries under one bounded depth; sensitivity freezes that history. Self activation follows the original heavy/light-BIF, selected function-entry and receive scheduling boundaries, while remote activation records the target's subsequent accepted execution. Static loader-translated apply/yield instructions and dynamic named exports retain their distinct histories; traced and retained callback entry records once. Ports accept `exit/3` and `exit_signal/3`; both validate options before the target, ignore `priority` for Port delivery, and retain OTP close-reason semantics. After explicit OTP bring-up, local-fun `fun_info(_, pid)` and ETF encoding report the original init identity, including pre-boot closures and name unregistration. External funs retain `undefined` for the PID item. Native spawn and hibernate entries add no internal caller to exception traces; genuine failing-BIF frames and BEAM callback frames remain intact. `system_info(start_time)` and `system_info(end_time)` return the supported monotonic timer interval in native units, including the boxed positive endpoint. The selected composition routes `process_flag/2` through its process-owned BIF table, including physical `scheduler` binding to configured homes. Cross-home binding with parked Rust ancestry returns `system_limit` without changing the binding; real-BEAM external and tail calls are differential-tested, and constructed fixed-`Bif2` tests cover arbitrary operands, guard failure, `NO_FAIL`, replay, and boxed prior-map publication across post-holder owner replacement. Selected real-fixture coverage also proves on-heap mailbox-flood kill, off-heap mailbox-flood survival, semantic reservation independent of the uniform physical RegionSet storage, and exclusive shared-binary exclusion under `include_shared_binaries`. Selected `Send` and `erlang:send/2,3` cover local, registered, tuple, port, alias, external-reference, MagicRef, malformed, trace, sequential-trace, and priority destinations against pinned OTP. These process-flag and send paths use the ordinary runtime authority. For local PIDs, `unlink/1` immediately hides the caller's relationship from `process_info(_, links)`; the target half follows ordered signal delivery. For local PID targets, `group_leader/2` returns after the target owner applies the change, including across scheduler homes and while user execution is suspended; a dead target raises `badarg`. `ports/0` lists committed live port identities across all scheduler homes. Selected `link/1` accepts local Ports, including repeated and non-owner links. Port and process link readback share the same graph; linked exits fan out to its endpoints, and an unlinked controlling owner's exit leaves the Port live. If an existing linked Port closes while a link call waits, its original EXIT reason is delivered once, without an additional `noproc` notification. Port `link/2` accepts `[priority]` for caller-side priority EXIT reception; plain linking and unlinking reset that option. `process_info(_, priority_messages)` reports live priority alias, link and monitor owners independently of unread messages. Other local-PID `current_stacktrace` snapshots honor the configured VM-wide `backtrace_depth`, including zero. |
| `dreamvm_native_errors` | unimplemented | Not an OTP module. The former `format_error/2` callback for application BIF argument details is absent from the current runtime. Runtime OTP BIFs retain their OTP formatter modules. |
| `dreamvm_user_io` | DREAM-internal | The no-TTY BEAM I/O server retains the ordinary `io_request` protocol and encoding path. Its private native `host_write/2` sink writes the resulting whole-byte binary to host stdout or stderr through a yielding terminal. |
| `lists` | faithful | `seq/2,3` preserves arbitrary integer endpoints and increments, including bignums within i64 and actual generated endpoints across immediate boundaries. Native list primitives support real OTP wrappers such as `reverse/1` and `suffix/2`, while list-iteration functions such as `map/2`, `filter/2`, and `foldl/3` run from OTP's real `lists.beam`. Native higher-order operations use DREAM's resumable callback path. Callbacks can receive, yield, and resume without blocking the scheduler. |
| `maps` | faithful | The standard map operations use native implementations or OTP's real `maps.beam`. Higher-order iterator functions run as ordinary BEAM code; native combiners use DREAM's resumable callback path. Callbacks can receive, yield, and resume without blocking the scheduler. |
| `binary` | faithful | Part, compile_pattern, match, matches, longest_common_prefix, split, copy, decode_packet, bin_to_list, list_to_binary, at, part. Standard binary module surface. |
| `string` | partial | `string:list_to_float/1` implemented natively (strtod-style prefix parse, returns `{Float,Rest}` or `{error,no_float}`). Remainder auto-loaded from OTP `.beam`. Bit-syntax ops on non-byte-aligned binaries are faithful (`bs_get_integer2` materialises `Repr::BitBinary`). |
| `unicode` | partial | `characters_to_binary/2`, `characters_to_list/2` implemented natively (erlang module dispatch). Full `unicode` module surface auto-loaded from OTP. |
| `math` | faithful | All standard math BIFs: sin, cos, tan, asin, acos, atan, atan2, sinh, cosh, tanh, asinh, acosh, atanh, exp, log, log2, log10, pow, sqrt, erf, erfc, ceil, floor, fmod. |
| `records` | partial | OTP 29's native-record accessors. The five read-side entry points are native: `get_module/1`, `get_name/1`, `get_field_names/1` (declaration order), `is_exported/1`, and `get/2`. They answer from the record term itself, and match OTP on both `badarg` edges — a non-record argument raises `badarg` rather than `{badrecord, T}`, and an absent field key raises rather than answering `undefined`. `io_lib:write_record/4` calls the first three, so these are what make `~p`, `~w` and Elixir's `inspect/1` render a native record. ETF-decoded records preserve repeated field names and distinct values through encoding, diagnostic printing and `phash2` hashing. Missing: `create/4`, `update/4` and `get_definition/2`, which need a module's record definitions rather than an instance's contents. |

### OTP process / application infrastructure

| Module | Status | Notes |
| ------ | ------ | ----- |
| `application` | auto-loaded | Real OTP `application.beam` auto-loaded. The underlying `application_controller` gen_server runs as the real OTP process (DREAM runs OTP's real application controller), making `application:ensure_all_started/1`, `start/1`, `stop/1`, `get_env/2,3`, `set_env/3,4`, `which_applications/0`, and `loaded_applications/0` work via standard OTP delegation. The acceptance suite boots a full Phoenix application tree through this path. |
| `application_controller` | partial | Real OTP `application_controller.beam` auto-loaded for most paths. DREAM intercepts `get_env/2,3` to return safe defaults (`undefined` / `Default`) when `ac_tab` does not exist (probes that call CT or OTP modules without a full AC boot). All other `application_controller:*` calls delegate through the standard OTP gen_server process started at boot. DREAM's native application controller was retired. |
| `dreamvm_on_load_coordinator` | DREAM-internal | VM-private synthetic bytecode runs each staged module's `-on_load` function and routes its result through the intercepted `finish/2` terminal. It is retained only by the scheduler environment and remains absent from public module and code queries. |
| `gen_server` | auto-loaded | DREAM auto-loads the real OTP `gen_server.beam`. Standard callbacks and higher-order closures that park on receive have end-to-end coverage. |
| `supervisor` | auto-loaded | Real OTP `supervisor.beam` auto-loaded. Standard child specifications, callback functions, and restart paths have end-to-end coverage. |
| `gen_statem` | auto-loaded | Real OTP `gen_statem.beam` auto-loaded. Standard state-machine callbacks and transitions have end-to-end coverage. |
| `gen_event` | auto-loaded | Real OTP `gen_event.beam`. |
| `common_test` | auto-loaded | Real OTP Common Test bytecode runs on DREAM. Maintained differentials cover trivial/deep/discovery suites, hooks, nested parallel groups, `save_config`, skip behavior, cover, and the `event_handler` `#event{}` stream (names, counts, `tc_done` payloads, `test_stats`). The distributed conventions are covered too: `?CT_PEER()` and `ct_master:run/1` are differential-locked by `dream_ct_peer_diff` and `dream_ct_master_diff`, after the `erlang:monitor_node/{2,3}` defect underneath them was fixed. `ct:run_test/1` also runs on a self-contained executable: `ct_logs` copies four `priv` assets into the log directory before starting, and `file:copy/2` now resolves an embedded-archive source. |
| `eldap` | auto-loaded | Real OTP `eldap.beam` runs over DREAM's classic TCP substrate. Live differentials cover open, bind, search with returned entries, and close against the same LDAP server, ruling out the former boot-eval wedge hypothesis. |
| `proc_lib` | auto-loaded | Real OTP `proc_lib.beam`. Used by gen_server/supervisor start paths. |
| `sys` | auto-loaded | Real OTP `sys.beam`. |
| `release_handler` | partial | Real OTP `release_handler.beam` and `release_handler_1.beam` auto-load unchanged. Same-ERTS relups can replace code and migrate a live supervised process through `sys`; registry queries, transition formatting, and restart boundaries have focused coverage. DREAM rejects a target with a different `erts_vsn` as `{error, no_erts_upgrade_path}`. `restart_emulator` performs an orderly halt for an external supervisor to restart, not C BEAM's reboot-and-continue path. Full release-tar unpack/fallback and multi-node relup acceptance remain open; see [release handling and distributed applications](../design/distribution/release-handling-and-dist-applications.md). |
| `heart` | supported (Unix) | `-heart` reaches `init_args`, so the real `heart.beam` starts and drives DREAM's own watchdog program over the standard `{packet, 2}` protocol. If the beats stop, the watchdog kills what is left of the VM and runs `HEART_COMMAND`. `init:stop/0,1` completes application shutdown, then hands the watchdog `SHUT_DOWN` before the final halt, so a deliberate stop does not reboot, while `halt/0`, `init:reboot/0`, a killed VM, and a wedged VM all do. `set_cmd/1`, `get_cmd/0`, and `clear_cmd/0` address that running process. Off Unix the flag is withheld with a warning and OTP takes its unconfigured path; a node with no heart keeps the interpreter's no-op answers for those three calls, which is what `release_handler.erl` needs on the way to both restart flavours. |

### I/O, file, and OS

| Module | Status | Notes |
| ------ | ------ | ----- |
| `io` | partial/faithful | Formatting and device requests run the real OTP `io` module and group-leader protocol. Default and explicit devices reject the calling process as an I/O device with `calling_self`. `dreamvm erl` and `dreamvm iex` run OTP's `user_drv`/`group` stack; line input, editing, completion, Ctrl-C, resize, and job control are covered by PTY differentials. The `~tc` path preserves raw integer chardata through `io_lib`, rejects negative, surrogate, and above-U+10FFFF values at the device boundary without partial output, and retains OTP's `badarg` frame, arguments, and EEP-54 device cause. |
| `io_lib` | auto-loaded | Real OTP `io_lib.beam` auto-loaded. Used for formatting; works for the OTP logger path. |
| `file` | partial | Top-level `file:*` code auto-loads from OTP over native `prim_file` operations. Read, write, copy, compressed-file, archive, and classic-socket sendfile paths have end-to-end coverage; the complete OTP file surface is not yet claimed. |
| `prim_file` | partial/faithful | Native handle and whole-file operations plus `ipread_s32bu_p32bu/3` back OTP bytecode. Mode-list and `copy/3` wrapper edges match OTP, and raw descriptors enforce the opening process as controller across I/O, metadata, sendfile extraction, and close. On Unix, `list_dir/1` matches pinned OTP for `+fnuw`, `+fnui`, and `+fnue`, including invalid-name order and warning metadata. Directory completion samples the current logger and group leader at atomic warning-and-return settlement, retries without filesystem replay, and drops warnings safely for absent or dying loggers. `get_cwd/0` calls `std::env::current_dir()` directly (no sandbox). |
| `dets` | auto-loaded | No native dets BIFs; auto-loaded from OTP `.beam` files, backed by DREAM's `prim_file` substrate (including the newly added `prim_file:ipread_s32bu_p32bu/3` BIF). Core ops work: `open_file/1,2`, `close/1`, `insert/2`, `lookup/2`, `member/2`, `info/1,2`, `sync/1`, `first/1`, `next/2`, `delete/2`, `delete_all_objects/1`, `safe_fixtable/2`. Scan-based ops (`foldl/3`, `foldr/3`, `traverse/2`, `select/*`, `select_delete/2`, `match/*`) are byte-identical to OTP 29.0.5, locked by the `dream_dets_advanced_diff` differential. |
| `prim_buffer` | faithful | Mutable byte-buffer NIF surface: `new/0`, `size/1`, `copying_read/2`, `write/2`, `skip/2`, `wipe/1`, `find_byte_index/2`. Backed by a Rust `Arc<Mutex<Vec<u8>>>` resource; semantics match the OTP NIF surface (`prim_buffer_nif.c`). Used by `prim_file` streaming I/O path. |
| `prim_tty` | faithful (interactive CLI path) | Native NIF bindings back OTP's real `prim_tty.beam`, including terminal setup, read/write readiness, geometry, character widths, and terminfo expansion. `dreamvm erl` and IEx exercise this stack over real PTYs; non-interactive CLI modes use `dreamvm_user_io` instead. |
| `standard_error` | partial | Non-interactive modes register a `dreamvm_user_io` I/O server as `standard_error` and route writes to host stderr. Compiler, logger, locale/encoding, and formatting differentials exercise this path; the complete OTP internal surface is not yet claimed. |
| `os` | partial/faithful | `os:system_time/0,1`, `os:perf_counter/0,1`, and the environment surface are native. On Unix, `os:cmd/{1,2}` matches OTP for synchronous validation, bounded reads, ordered merged output, EOT completion with inherited background writers, exception status, scheduler progress, and caller/child lifecycle. Other exports are not claimed as a complete module surface. |
| `erl_prim_loader` | stubbed | All `erl_prim_loader:*` calls are intercepted; `get_file/1` delegates to `prim_file`, `list_dir/1` delegates to `prim_file:list_dir`. Used by `code:load_file` internals. |

### Networking and distribution

| Module | Status | Notes |
| ------ | ------ | ----- |
| `gen_tcp` | partial | Listen, connect and accept return canonical Port handles backed by native TCP sockets. Loaded OTP wrappers and the socket's original scheduler preserve command, control, close and ownership ordering across scheduler threads. Active/passive delivery, packet framing, socket monitoring and statistics retain their native substrate. Direct linked-driver protocol, C-port-only metadata and the remaining option semantics are not fully covered. |
| `inet` | partial | Address parsing, resolution and interface enumeration remain native. Canonical TCP/UDP handles are Ports accepted by OTP guards and `inet_db`; loaded option, statistic, close and ownership wrappers use the original socket scheduler for driver effects. Existing listener/TCP/UDP lifecycle, owner, monitor and wire-counter metadata coverage does not establish full C-port memory or queue metadata. Classic reverse DNS, resolver deadlines and the remaining options are incomplete. |
| `prim_inet` | partial | Loaded OTP codecs operate on canonical classic Ports. Their native socket callbacks serve raw SETOPTS/GETOPTS, NAME/PEER, GETSTAT, SUBSCRIBE and TCP SHUTDOWN through the original socket scheduler. This does not complete direct `prim_inet:open/3,4`: the separate linked `tcp_inet`/`udp_inet` descriptor protocol has OPEN, local option and state controls, but its complete lifecycle and command protocol remain incomplete. |
| `prim_socket` | partial/faithful | The native host covers IPv4/IPv6 streams/datagrams, SCTP one-to-one and one-to-many sockets, raw sockets, and Unix-domain streams; endpoint/registry/monitor metadata; blocking and nowait sendfile over IP and Unix streams; Linux message flags; abortive linger; common live options with accepted-socket inheritance; and one-current-plus-FIFO stream reader/writer/acceptor queues. Capability queries are host-relative: `sctp` follows whether this kernel can create an SCTP socket. `socket:info()` reports `load_nif_result => ok`: DREAM serves the `prim_socket` NIF surface with native kernels rather than loading `prim_socket.so`, and the field is what callers read to decide whether an esock backend exists at all. Remaining gaps are the libsctp helper entry points (`bindx`, `connectx`, `peeloff`, the address-list accessors), modern local datagram sockets, several bulk/message operations, and the option/ancillary tail named in the parity register. Pinned OTP's AF_LOCAL counter misclassification is reproduced and tracked upstream, not treated as a DREAM gap. |
| `prim_net` | partial | Native address, hostname, interface, interface-index, and service lookup, including OTP's 16-bit service-port conversion and resolver error mapping. `net:info/0` reports `load_nif_result => ok` for the native backend, with `debug` and `netns` set to `false`. The accepted Linux network-namespace selector is ignored, and platform-specific layouts still limit portability. |
| `gen_udp` | partial | Open returns a canonical Port backed by the native datagram socket. Loaded send, close and ownership wrappers use the original socket scheduler for raw driver callbacks. Active/passive delivery, statistics, multicast, Linux ancillary I/O and `{deliver,port}` payloads retain their native substrate. Unix-domain datagrams carry bind, endpoint queries, peer-path send/receive and the `INET_AF_LOCAL` prefix. Busy-port watermark semantics and the complete option surface remain open. |
| `inet_udp` | partial | `inet_udp:open/1,2` uses the same canonical Port birth as `gen_udp:open`, including `inet_config:set_hostname/0`'s boot probe. Canonical close and ownership calls execute the loaded OTP wrappers over the original socket scheduler; native Resource APIs retain their own provider. Direct linked-driver protocol parity is not implied by this backend alias. |
| `gen_sctp` | partial | Native `IPPROTO_SCTP` host over descriptors that share the datagram registry with `gen_udp`: `open/0,1,2`, `listen/2`, blocking `connect/3,4,5` on the `comm_up` `#sctp_assoc_change{}`, `connect_init/3,4,5`, `send/3,4`, `recv/1,2`, `eof/2`, `abort/2`, `peeloff/2`, `close/1`, and `error_string/1`, with `MSG_NOTIFICATION` decoding into the `inet_sctp.hrl` records, the `{sctp, S, IP, Port, {AncData, Data}}` active message (`sctp_error` for the error events), and the scalar and fixed-layout `sctp_*` option family over `inet:setopts/getopts`. The default composition also hosts direct `controlling_process/2`; selected UDP transfer recognizes queued SCTP tuples but has no direct selected `gen_sctp` ownership route. Differential-tested against a live association. The five address-bearing options (`sctp_primary_addr`, `sctp_set_peer_primary_addr`, `sctp_peer_addr_params`, `sctp_status`, `sctp_get_peer_addr_info`) answer `{error, einval}` and `connectx_init/3,4,5` answers `{error, enotsup}`; both refuse loudly rather than guessing. |
| `net_kernel` | partial/faithful | On-demand default-registrar startup runs the real OTP environment validation and supervision path, returns the actual `net_sup` supervisor, and retires its native child and transport before stop completes. Custom on-demand registrar transport callbacks fail explicitly. Node lifecycle, monitor-nodes, connect/disconnect, visible identity and longname mode, and live `set_net_ticktime` transition behavior are native and differential-tested. `nodes(known)` includes the bootstrap node after naming and the former local node after stopping, subject to node-entry retention and collection. The surrogate supports the common authentication/connect calls, while less-common control calls remain limited. |
| `net_adm` | auto-loaded | Real OTP `net_adm.beam` (no native `net_adm:*` BIFs). `net_adm:ping/1` returns `pong`/`pang` from inside the VM: the `gen:call({net_kernel, Node}, ...)` it issues auto-connects: monitoring the remote registered name enqueues the dial (the monitor BIF's auto-connect hook) and the `[noconnect]` send buffers onto the pending connection, and the peer's `net_kernel` surrogate answers `is_auth`. An unreachable node is `pang` (no hang). `dreamvm cluster ping` remains for out-of-VM probing. |
| `dreamvm_internal` | DREAM-internal | Not an OTP module (also carries `emit_log_event/1`). `dreamvm_internal:connect_node/1` is the BEAM-triggered outbound-connect primitive the `net_kernel` surrogate routes `net_kernel:connect_node/1` through (enqueue dial + trap until resolved). |

Classic passive receives allow one outstanding operation per descriptor. A
concurrent caller receives `{error, ealready}`. If the waiting caller exits,
the accepted receive still completes and its reply is discarded. Data,
timeout, or socket close releases the slot; controlling-owner exit closes
the descriptor. Multiple `gen_tcp:accept` waiters use the listener's separate
accept queue.

### Security and crypto

| Module | Status | Notes |
| ------ | ------ | ----- |
| `crypto` | partial/faithful | The broad safe-Rust surface covers hashes, MACs, PBKDF2, ciphers/AEAD, common key agreement/signatures, ML-KEM/ML-DSA, X448, random values, OTP wrapper error taxonomy, signed key integers, and advertised metadata. Ed448, brainpool/binary curves, DSS, SRP, and RSA-X9.31 work only under the default-off `c-openssl` feature; stock CLI builds do not enable it. SLH-DSA remains backend-deferred. |
| `ssl` | auto-loaded (verify) | The selected runtime executes OTP's `ssl.beam` over native inet, socket, and crypto primitives. Existing TLS evidence does not establish selected-runtime parity. Re-run the listener, handshake, callback, close, and Phoenix HTTPS differentials against pinned OTP before assigning a faithful status. |

| `public_key` | auto-loaded | Real OTP `public_key` bytecode runs over selected private crypto NIF leaves. Supported algorithms and certificate operations are bounded by the crypto matrix; there is no native `public_key` shadow. |

### OTP process groups and PubSub

| Module | Status | Notes |
| ------ | ------ | ----- |
| `pg` | faithful | Real OTP `pg.beam` remains auto-loaded and owns its convenience wrappers. The selected distributed runtime overrides the host arities through one identity-bound local PG service; standalone selected VMs fall through to bytecode before argument access. Join, leave, reads, monitoring, demonitor flush, process-exit cleanup, and cross-node synchronization are covered by host, source-law, OTP differential, and Phoenix.PubSub evidence. |
| `global` | auto-loaded | Real OTP `global.beam` auto-loaded. Used by `global_group`. Cross-node `register_name`/`sync`/`whereis_name`/`registered_names` converge on a multi-node cluster and match C BEAM on the name-conflict path (first register wins, a racing register is rejected, the registry settles to one owner). Covered by the `global_converge` and `global_conflict_diff` acceptance differentials. The cluster-wide lock protocol behind `set_lock/1,2,3`, `del_lock/1,2`, and `trans/2,3,4` works across nodes: a granted lock replicates to every node named in the call, a different `LockRequesterId` is refused while it is held, the holder's own requester id is granted, and a lock whose holder's node dies is released on the survivors. Verified against a real C BEAM node in the same cluster by the `global_trans_lock_diff` differential, in both directions. |
| `global_group` | auto-loaded | Real OTP `global_group.beam`. |

### Data structures and utilities

| Module | Status | Notes |
| ------ | ------ | ----- |
| `ets` | faithful | Compiled match-spec `round/1`, `ceil/1`, `floor/1`, and `trunc/1` preserve exact integer results across positive and negative 2^63, including neighboring representable floats and halfway rounding. `first_lookup/1`, `last_lookup/1`, `next_lookup/2` and `prev_lookup/2` return the stored endpoint or neighbor key and complete object list from one immutable navigation version. Empty endpoint lookups return `$end_of_table`; ordinary read access and bag multiplicity are preserved. Loaded ETS folds retain callback return and exception behavior through spawn and hibernate entries. Ordered sets use strict numeric ordering; hash tables preserve fixed-anchor traversal and accept the terminal marker as an actual hash key. `give_away/3` preserves table identity, contents and heir settings while transferring ownership to a live local process and delivering the arbitrary gift in its `ETS-TRANSFER` message. `match/2` returns bindings in numeric variable order, checks repeated variables exactly, and preserves map-subset patterns and canonical nested values. Patterns without variables return an empty list per matching object. The standard surface, atomic defaulted updates, creation validation, snapshots, errors, hash traversal including fixed delete-while-walking, `info(stats|binary)`, and internal request/deletion protocols are differential-tested. Numeric hash slots, opaque continuation tuples, exact hash statistics (the current sixteen head slots, including retained fixation seats), and per-scheduler reply placement reflect DREAM's private backend; their documented public traversal, cardinality, union, and round-trip contracts match OTP. |
| `persistent_term` | faithful | OTP's seven-function surface (`put/2`, `put_new/2`, `get/0,1,2`, `erase/1`, and `info/0`) is implemented over a per-VM table. Used by Phoenix routing and telemetry. Table diagnostics accept native resource-bearing values such as raw-file descriptors without closing their handles. `info/0` memory is an estimate of DREAM term storage and retained handles; opaque native resource payload allocations are excluded. |
| `re` | partial | `re:run/2,3`, `re:compile/1,2`, and `re:split/2,3` are native. Compiled patterns honor match-time anchoring and offsets, `notbol`, and `noteol`; conflicting newline or BSR conventions and compile-only options raise `badarg`. The safe default is differential-locked for accepted syntax; PCRE2-only constructs require the default-off `c-pcre2` feature. (`re:match/2,3` is not an OTP export.) |
| `rand` | auto-loaded | Pinned OTP bytecode owns seeding, state transitions, and output. Its `rand_seed` state uses the ordinary process dictionary; no native random-state mirror is retained. The real-bytecode differential covers list seeds, exact wide-range draws and exported state, dictionary erasure, and explicit and implicit jumps for the ring algorithms. Handler maps accept user funs for `next`, `uniform`, `uniform_n`, `jump`, and `bytes`, with OTP's next-based fallbacks. Callbacks run in the original process and retain caller roots across GC and caught errors. |
| `zlib` | faithful | Bulk (`compress/1`, `uncompress/1`, `zip/1`, `unzip/1`, `gzip/1`, `gunzip/1`) and streaming/port-based interface (`open/0`, `deflateInit/1,2,6`, `deflate/2,3`, `deflateEnd/1`, `inflateInit/1,2,3`, `inflate/2,3`, `safeInflate/2`, `inflateReset/1`, `inflateEnd/1`, `deflateSetDictionary/2`) implemented natively (canonical zlib via `libz-sys`; byte-identical to C BEAM at the differential oracle boundary). Public deflate results retain their iolist shape. Corrupt uncompress/unzip input raises `data_error`, repeated inflate initialization raises `already_initialized`, and gunzip consumes concatenated members. Drives the transparent-gzip `file:open([compressed])` path through OTP's `raw_file_io_inflate`/`deflate`. |
| `zstd` | faithful | The real `zstd.beam` bytecode drives DREAM's native low-level `-nifs` leaves (`*_stream_nif`, `init_*`, `*_dict_nif`, `get_frame_header_nif`, ...) over the C `zstd` crate (libzstd, OTP's own backing lib, so compute is byte-identical). The one-shot MFA interception was retired, so `compress/1,2` returns OTP's iolist and honours `#{dictionary => _}` + every `compress_parameter`. Covered: one-shot + streaming/context (`context`/`stream`/`flush`/`finish`/`reset`/`close`), dictionaries (`dict/2,3`, cdict/ddict, `get_dict_id`), advanced params, `get_frame_header`. Differential: frame round-trips interop with OTP 29 and the `zstd` CLI. DREAM matches an OTP 29 `get_parameter` bug (boolean flags read back `false` because OTP returns the success code, not the value); the finding is [noted for upstream](../process/upstream-issues.md#otp-zstd-boolean-parameter-readback). Deferred: `term_to_binary(T,[{compressed,zstd}])` (a separate erts surface). |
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
| `os_mon` | faithful | The application runs through OTP machinery. Native `init/1` preserves OTP's `[]` clause and returns the supervisor flags with registered native workers; public service calls have end-to-end coverage. |

### Code management

| Module | Status | Notes |
| ------ | ------ | ----- |
| `code` | partial (faithful for load/ensure path) | `code:ensure_loaded/1`, `code:load_file/1`, `code:load_binary/3`, `code:which/1`, `code:get_path/0`, `code:add_path/1`, `code:add_patha/1`, `code:add_pathz/1`, `code:lib_dir/1`, `code:priv_dir/1`, `code:is_loaded/1`, `code:pre_loaded/0`, `code:all_loaded/0`, `code:purge/1`, `code:delete/1` intercepted as native BIFs over DREAM's code registry. Modules auto-load on demand, module-level hot reload is implemented, and `load_binary` preserves atom or proper integer-list filenames for code reflection. Executable loading selects final recognized chunks, honors extended Code headers and preserves raw compile metadata independently of source filenames. Empty optional tables and unused absent string tables are accepted. Local record creation requires its named definition before loading; missing definitions refuse replacement without changing the loaded module. `code:module_md5/1` validates executable structure, including debug records, without decoding instructions or compile metadata ETF; its public wrapper accepts gzip while the raw internal query requires IFF bytes. |
| `code_server` | partial | `is_loaded/1` is intercepted through the same loaded-module query as `code:is_loaded/1`, returning `{file, Filename}` or `false`. Unlike the public `code` wrapper, this private OTP lookup also accepts non-atom keys and returns `false`, matching the module database lookup in `code_server.erl`. Other exports are not covered by this intercept claim. |
| `init` | stubbed | `init:get_argument/1,2`, `init:get_arguments/0`, `init:get_plain_arguments/0` intercepted and answered from the scheduler's `InitArgs` table (populated from `--vm-args` / `-- erl_flags`). |

### BIFs not covered above (selected gaps)

| Module | Status | Notes |
| ------ | ------ | ----- |
| `asn1rt_nif` | partial | `decode_ber_tlv`, `encode_ber_tlv`, `encode_per_complete` implemented natively; used by Phoenix HTTPS certificate path |
| `jiffy` | partial | `jiffy:decode/1,2`, `jiffy:encode/1,2` implemented natively; used by JSON paths |
| `counters` | faithful | `counters:new/2`, `get/2`, `add/3`, `sub/3`, `put/3`, `info/1` implemented natively. Both `atomics` and `write_concurrency` backends are backed by atomic integer arrays. |
| `atomics` | faithful | `atomics:new/2` (via `erts_internal:atomics_new/2`), `get/2`, `put/3`, `add/3`, `add_get/3`, `exchange/3`, `compare_exchange/4`, `info/1` all implemented natively. The `atomics.erl` wrapper auto-loads and routes to DREAM's native BIFs. |
| `dreamvm` | native (DREAM-only) | First-party observability namespace, not an OTP module; purely additive (pure-BEAM code never calls `dreamvm:*`). `dreamvm:resource_info/0,1` reports the registered NIF resource labels and their host-process-wide live-allocation counts. No differential oracle applies (no OTP counterpart). |
| `dreamvm_native` | native (DREAM-only) | Additive native-process helpers. `get_state/1,2` use the standard `sys` system-message transport, return an inspectable service state directly, soften timeout to `'$busy'`, and return `undefined` when the target exits. Reply aliases are removed on every completion so late replies do not leak into the mailbox. The selected composition also retires the monitor, timer, retained reply root, and recipe atomically across completion, cancellation, and caller exit. Calling the current process exits with `{calling_self, {dreamvm_native, get_state, Args}}` and preserves the original arguments. No OTP module exposes this wrapper, so its oracle is the default DREAM behavior plus the pinned OTP `sys` protocol. |
| `dreamvm_liveview` | native (application-linked, DREAM-only) | Applications link the LiveView SDK to run typed Rust view callbacks through the shipped Phoenix adapter. The [Tokenboard counter](../../examples/tokenboard/) covers mount, flat escaped rendering, tracked diffs, enum events and server-origin updates over real HTTP and WebSocket. This does not advertise a complete loaded native BEAM module. |
| `dreamvm_test` | native (DREAM-only, capability-gated) | Additive BEAM-facing test veneer, not an OTP module, and absent on a production VM: it is present only when the VM is constructed with the matching test capability, so `function_exported(dreamvm_test, _, _)` is `false` and `ensure_loaded` reports `nofile` on production. `freeze/0`, `advance/1`, `unfreeze/0`, `compress/0` drive the VM's virtual clock (`clock` capability); `rust/2` calls a user-registered Rust double (`doubles` capability). No differential oracle applies (no OTP counterpart; the surface is test-only and capability-gated). |
| `inet_db` | auto-loaded | Real OTP bytecode owns the socket registry. Canonical classic TCP/UDP births return Port handles that satisfy its guards. The former native `register_socket/2` shadow for Resource handles remains absent. |
| `erl_debugger` | partial | Core attach + line-breakpoint auto-hit/suspend/resume, `breakpoints/1,3` enumeration, and `breakpoint/3`'s `{badkey, Module}` / `{badkey, Line}` / `{unsupported, Line}` taxonomy native, off the retained `+beam_debug_info` `debug_line` markers. Substrate-blocked: suspended-process stack/frame-slot inspection (`stack_frames/2`, `peek_stack_frame_slot/4`, `xregs_count/1`, `peek_xreg/3`). Not modelled: `{unsupported, Module}`, which needs OTP's load-time instrumentation-flag snapshot (`+D` / `toggle_instrumentations`). |
| `peer` | auto-loaded | Real OTP `peer.beam` runs on DREAM. Standard-I/O child nodes, default-distribution child boot, remote calls, clean stop, and the socket alternative have end-to-end or differential coverage. The complete `peer` option matrix is not yet claimed. |
| `ssh` | auto-loaded | Real OTP `ssh.beam` (+ `ssh_transport`, `ssh_connection`, `ssh_auth`, `ssh_file`) auto-loaded, backed by native `crypto` / `public_key` / `gen_tcp` BIFs. Differential-tested DREAM<->DREAM vs OTP 29.0.5 (`dreamvm-cli` `dream_ssh_pubkey_auth_diff`, `dream_ssh_tunnel_hostkey_diff`, `dream_pubkey_ssh_csr_diff`): kex `mlkem768x25519-sha256` (PQ-hybrid, offer byte-identical to OTP, pinned by `dream_ssh_client_offers_pq_hybrid_kex`) + curve25519 fallback; rsa-sha2-512 host key; userauth password + publickey (ssh-ed25519, ssh-rsa, ecdsa-sha2-nistp256); session `exec` channel; direct-tcpip forwarding + host-key verification. The maintained `dream_ssh_client_otp_daemon` integration test also covers a DREAM client against a foreign OTP daemon under CPU saturation; it is not ignored. |
| `ssh_sftp` / `ssh_sftpd` / `ssh_xfer` | auto-loaded | Real OTP `.beam` auto-loaded over the `ssh` channel above. Full SFTP surface differential-tested DREAM<->DREAM vs OTP 29.0.5 (`dreamvm-cli` `dream_sftp_differential`): `write_file`/`read_file`, `read_file_info` (`#file_info{}` over SFTP), `make_dir`/`list_dir`, handle `open`/`write`/`read`/`position`/`close`, `pread`/`pwrite`, `position(eof)`+append, `opendir`/`readdir`, `make_symlink`/`read_link`, `rename`/`delete`/`del_dir`, error cases, 256 KiB multi-packet transfer. |

---

## Phoenix / Elixir stack expectations

What a Phoenix-shaped program needs, and its current status.

| Requirement | Status | Evidence |
| ----------- | ------ | -------- |
| ETS for PubSub routing tables | faithful | Acceptance: pg broadcast via ETS shim is the tested path |
| `pg` host-side scope + cross-node sync | faithful | Acceptance: 3-node pg mesh converges |
| `ssl` TLS listener (Bandit) | verify | The HTTPS acceptance path needs a fresh run with OTP `ssl.beam` over the selected transport substrate. |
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
