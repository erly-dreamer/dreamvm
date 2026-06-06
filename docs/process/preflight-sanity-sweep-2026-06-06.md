# Preflight sanity sweep -- 2026-06-06

Triggered after ~50 commits this session (dets, file_io_server, observer_cli,
decode_packet, crypto:exor, opcodes, supervisor probes, etc.).

## Summary

| Metric | Value |
|--------|-------|
| Tests run | 4667 |
| Passed | 4649 |
| Failed (before fix) | 1 |
| Failed (after fix) | 0 |
| Ignored | 18 |
| fmt | ok |
| clippy | ok |
| check-layers | ok |

Final preflight: **all gates green**.

## Failure found and fixed

### `file_open_returns_pid_and_io_get_line_reads_content`

**Test file:** `crates/dreamvm/tests/file_io_server_probe.rs`

**Failure:** `{badmatch, false}` at probe line 35 (`true = is_pid(Fd)`).

**Root cause (real regression):** Two intercepts that the B3 commit
(`interp+bif: B3 -- file:open/2 routes through file_server_2, Pid-based IoDevice`)
described retiring were never actually removed from `dispatch_file_bif` in
`crates/dreamvm-interp/src/lib.rs`.  Specifically:

1. `("open", 2) => delegate(bif_table, "open", args)` -- still delegated to
   `prim_file:open/2`, returning a `#file_descriptor{}` Resource.  The probe
   asserts `is_pid(Fd)` which evaluates to `false` -> `{badmatch, false}`.

2. `net_kernel:dflag_unicode_io/1` -- described in the B3 commit message as
   intercepted to return `true`, but the `dispatch_net_kernel` function only
   handled `("longnames", 0)`.  After fixing (1), the next failure was
   `undef` at `net_kernel:dflag_unicode_io/1` called from `io.erl:bc_req/3`.

**Blame:** Both gaps were introduced in the B3 commit itself (the same commit
that added the test).  The commit message accurately describes the intended
state; the implementation of `lib.rs` was not updated to match.  The
`file:write/2` and `file:close/1` intercepts in `dispatch_file_bif` were also
never removed (same issue), though they did not cause an immediate test failure
since the probe exits after `file:read/2`.

**Fix applied:** Two edits to `crates/dreamvm-interp/src/lib.rs`:

1. Removed `("open", 2)`, `("write", 2)`, `("close", 1)` match arms from
   `dispatch_file_bif`.  These now fall through to `file.beam`, which routes
   through `file_server_2` -> `file_io_server` (Pid-based IoDevice).  The
   remaining arms (read_file, write_file, stat, delete, rename, etc.) are
   stateless whole-file operations safe to handle via prim_file regardless of
   file_server_2 state.

2. Added `("dflag_unicode_io", 1) => Some(Term::atom("true"))` to
   `dispatch_net_kernel`.  Local file_io_server processes always run in the
   same VM and always support Unicode I/O.

Updated docstrings for both `dispatch_file_bif` and `try_intercept_net_kernel`
to reflect the post-B3 state.

**Verification:** `cargo test -p dreamvm --test file_io_server_probe` green
after both edits.

## Ignored tests (18 total -- all pre-existing, documented blockers)

| Test | Blocker |
|------|---------|
| `compile_forms_produces_loadable_beam_binary` | bs_put_binary/bs_init_writable + HAMT map BIFs + 57-module compiler chain |
| `dbg_tracer_tpl_and_traced_call` | process_info(Pid, [{dictionary,Key}]) 2-tuple form not implemented |
| `dets_open_insert_lookup_close` | dets write_cache path (B10); see dets-readiness-investigation.md |
| `dump_ip_in_function` | diagnostic instrument; manual run only |
| `mnesia_smoke_start_create_write_read` | diagnostic instrument; manual run only |
| `net_adm_host_file_returns_host_list` | file:path_consult/2 -> gen_server:call(file_server_2,...) not in test sched |
| `phase4_regex_split_diag` | Phase 4 Logger.Formatter divergence diagnostic |
| `recon_trace_calls_delivers_trace_messages` | {tracer,Pid} delivery gap + rebar3/network dependency |
| `redbug_trace_delivers_trace_messages` | same {tracer,Pid} delivery gap |
| `term_to_binary::tests::round_trip_port` | Port ETF encoding (V4_PORT_EXT) not yet in dreamvm-etf |
| `rolling_upgrade_live_cluster` | G1 driver gap -- DreamNode code-server-cluster receiver not wired |
| `major_gc_empty_heap_charges_one_reduction` | K3: GC reduction charging not implemented |
| `major_gc_fifty_live_terms_charges_five_reductions` | K3: GC reduction charging not implemented |
| `minor_gc_empty_heap_charges_one_reduction` | K3: GC reduction charging not implemented |
| `minor_gc_hundred_live_terms_charges_ten_reductions` | K3: GC reduction charging not implemented |
| `minor_gc_ten_live_terms_charges_one_reduction` | K3: GC reduction charging not implemented |
| `subscriber::tests::second_init_is_a_no_op` | global tracing subscriber; run in isolation |
| `xmerl_smoke` | file:get_cwd/0 needs file_server_2 (Chain F not in test sched) |

All 18 were ignored before this session.  No new ignores were introduced.

## Conclusion

One real regression found: the B3 commit added the `file_io_server_probe` test
and documented two implementation changes in `lib.rs` (removing the `("open",
2)` intercept; adding `dflag_unicode_io/1` to net_kernel dispatch) but did not
apply them.  Both are now applied and the test passes.

Preflight is clean.  No deferred work items added by this sweep.
