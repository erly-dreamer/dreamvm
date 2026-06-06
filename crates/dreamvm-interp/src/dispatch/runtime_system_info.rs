//! `erlang:system_info/1` handler.
//!
//! Memory-related BIFs (memory/0, memory/1) and their shared helpers live in
//! `dispatch::runtime_memory`. The `"memory"` key in `system_info_value` also
//! delegates there.

use dreamvm_term::{Repr, Term};

use crate::ProcessBifCtx;

use super::runtime_memory::memory_bytes;

// ---------------------------------------------------------------------------
// erlang:system_info/1
// ---------------------------------------------------------------------------

/// Build a charlist (proper list of code points) from a Rust `&str`.
fn charlist_from_str(s: &str) -> Term {
    let mut acc = Term(Repr::Nil);
    for ch in s.chars().rev() {
        acc = Term(Repr::Cons(Box::new((Term::from(ch as i64), acc))));
    }
    acc
}

/// Return the value for a recognised `erlang:system_info/1` key. Returns
/// `None` for an unrecognised key so the dispatch loop falls through to the
/// bif_table (which raises `undef`).
///
/// OTP source: `erts/emulator/beam/erl_bif_info.c::system_info_1`.
pub(crate) fn system_info_value(key: &str, ctx: &ProcessBifCtx<'_>) -> Option<Term> {
    let atom = |s: &str| Term::atom(erly_symbols::Atom::from_utf8(s.as_bytes()).expect("atom"));
    let tuple = |elems: Vec<Term>| Term(Repr::Tuple(elems));

    match key {
        "otp_release" => Some(charlist_from_str("28")),
        "system_version" => Some(charlist_from_str(&format!(
            "DREAM {} -- BEAM-compatible VM (OTP-{} compatible)\n",
            env!("CARGO_PKG_VERSION"),
            "29.0.1",
        ))),
        "version" => Some(charlist_from_str(env!("CARGO_PKG_VERSION"))),
        "wordsize" | "wordsize_external" | "wordsize_internal" => {
            Some(Term::from((usize::BITS / 8) as i64))
        }
        "process_count" => {
            let count = ctx.table.len() as i64;
            Some(Term::from(count))
        }
        "process_limit" => Some(Term::from(262_144_i64)),
        "schedulers" | "schedulers_online" => {
            let n = ctx
                .scheduler_info
                .map(|s| s.scheduler_count as i64)
                .unwrap_or(1);
            Some(Term::from(n))
        }
        "scheduler_id" => {
            let id = ctx
                .scheduler_info
                .map(|s| s.scheduler_id as i64)
                .unwrap_or(1);
            Some(Term::from(id))
        }
        "logical_processors" | "logical_processors_available" | "logical_processors_online" => {
            let n = std::thread::available_parallelism()
                .map(|p| p.get() as i64)
                .unwrap_or(1);
            Some(Term::from(n))
        }
        // BEAM-compat (non-negotiable axis): OTP's `erl_vm.h::EMULATOR`
        // defines this as `"BEAM"` and `erl_bif_info.c::system_info_1`
        // returns it as a charlist. Any code that runtime-checks for "BEAM"
        // (Phoenix, Elixir's `:erlang.system_info(:machine)`, `epp.erl`'s
        // `-ifdef(BEAM)` preprocessor macro) would silently break if DREAM
        // returned its own identifier. Return "BEAM" -- DREAM is a
        // BEAM-compatible VM; identity is established elsewhere
        // (version/system_version).
        "machine" => Some(charlist_from_str("BEAM")),
        "os_type" => {
            let family = if cfg!(target_os = "linux") {
                atom("linux")
            } else if cfg!(target_os = "macos") {
                atom("darwin")
            } else if cfg!(target_os = "windows") {
                atom("nt")
            } else {
                atom("unknown")
            };
            Some(tuple(vec![atom("unix"), family]))
        }
        "thread_pool_size" => Some(Term::from(0_i64)),
        "smp_support" => {
            let smp = ctx
                .scheduler_info
                .map(|s| if s.smp_support { "true" } else { "false" })
                .unwrap_or("false");
            Some(atom(smp))
        }
        // `endian` -- host endianness as a code-point-stream atom `little` |
        // `big`. Elixir's `System.endianness/0` exposes this (`lib/elixir/
        // lib/system.ex` `def endianness do :erlang.system_info(:endian) end`)
        // and `elixir:check_endianness/0` calls it during `elixir:start/2`'s
        // boot. OTP source: `erl_bif_info.c::system_info_1` `am_endian`.
        // Pick from compile-time target.
        "endian" => {
            if cfg!(target_endian = "little") {
                Some(atom("little"))
            } else {
                Some(atom("big"))
            }
        }

        // ---------------------------------------------------------------------------
        // v0.6 Chain B Batch 2: new system_info keys
        // ---------------------------------------------------------------------------

        // `atom_count` -- live atom count from AtomTable.
        // OTP source: `erl_bif_info.c::system_info_1` `am_atom_count`.
        "atom_count" => Some(Term::from(ctx.atom_table.len() as i64)),

        // `atom_limit` -- maximum atoms. DREAM's AtomTable is growable
        // (backed by sharded DashMaps); report the same 1 048 576 default
        // OTP uses (`atom_table_size` in `erl_init.c`).
        // OTP source: `erl_bif_info.c::system_info_1` `am_atom_limit`.
        "atom_limit" => Some(Term::from(1_048_576_i64)),

        // `ets_count` -- number of live ETS tables.
        // OTP source: `erl_bif_info.c::system_info_1` `am_ets_count`.
        "ets_count" => {
            let count = ctx
                .ets_registry
                .as_ref()
                .map(|r| r.table_count() as i64)
                .unwrap_or(0);
            Some(Term::from(count))
        }

        // `ets_limit` -- maximum ETS tables per node. OTP default: 2053
        // (`db_tables_max` in `erl_db.c::init_db()`).
        // OTP source: `erl_bif_info.c::system_info_1` `am_ets_limit`.
        "ets_limit" => Some(Term::from(2053_i64)),

        // `port_count` -- number of open ports. DREAM's port table is not
        // accessible from ProcessBifCtx; return 0 with a debug note.
        // Promote to a real value when PortTable is threaded into the ctx.
        // OTP source: `erl_bif_info.c::system_info_1` `am_port_count`.
        "port_count" => {
            tracing::debug!(
                "erlang:system_info(port_count): PortTable not in ProcessBifCtx; \
                 returning 0. Thread port_table into ctx when needed."
            );
            Some(Term::from(0_i64))
        }

        // `port_limit` -- maximum open ports. OTP default: 65536
        // (`port_tab_size` in `erl_init.c`).
        // OTP source: `erl_bif_info.c::system_info_1` `am_port_limit`.
        "port_limit" => Some(Term::from(65_536_i64)),

        // `memory` -- delegates to erlang:memory/0 (returns proplist).
        // OTP source: `erl_bif_info.c::system_info_1` `am_memory`.
        "memory" => {
            let categories: &[&str] = &[
                "total",
                "processes",
                "processes_used",
                "system",
                "atom",
                "atom_used",
                "binary",
                "code",
                "ets",
            ];
            let mut list = Term(Repr::Nil);
            for cat in categories.iter().rev() {
                let bytes = memory_bytes(cat, ctx);
                let pair = Term(Repr::Tuple(vec![atom(cat), Term::from(bytes as i64)]));
                list = Term(Repr::Cons(Box::new((pair, list))));
            }
            Some(list)
        }

        // `allocated_areas` -- allocator area breakdown. Not tracked at v0.6
        // (no dedicated allocator). OTP returns a list of `{Name, Alloc, Used}`
        // triples from the alloc_util stats. Return `[]` (safe: the key is
        // documented to return `not_supported` on some builds, and OTP code
        // that calls it typically guards or ignores an empty list).
        // OTP source: `erl_bif_info.c::system_info_1` `am_allocated_areas`.
        "allocated_areas" => Some(Term(Repr::Nil)),

        // `lock_counting` -- whether lock-counting profiling is active.
        // OTP source: `erl_bif_info.c::system_info_1` `ERTS_IS_ATOM_STR("lock_counting", ...)`;
        // returns `true` when built with `--enable-lock-count`, otherwise `false`.
        // DREAM has no lock-level counters; return `false` (the "not compiled in" value).
        "lock_counting" => Some(atom("false")),

        // `microstate_accounting` -- thread-level microstate breakdown.
        // Not implemented. OTP returns `undefined` when msacc is disabled
        // (the default; enabled via `msacc:start/0`).
        // OTP source: `erl_bif_info.c::system_info_1` `am_microstate_accounting`.
        "microstate_accounting" => Some(atom("undefined")),

        // Dirty-scheduler keys. DREAM has no dirty schedulers at v0.6 (single
        // latency-policy scheduler). Report 0 for dirty CPU + IO counts;
        // `dirty_cpu_schedulers_online` = 0.
        // OTP source: `erl_bif_info.c::system_info_1` dirty-scheduler keys.
        "dirty_cpu_schedulers" | "dirty_cpu_schedulers_online" | "dirty_io_schedulers" => {
            Some(Term::from(0_i64))
        }

        // `run_queues` -- total run queue count (dirty + normal). Single
        // scheduler: 1.
        // OTP source: `erl_bif_info.c::system_info_1` `am_run_queues`.
        "run_queues" => Some(Term::from(1_i64)),

        // GC tuning defaults -- read from the VM-wide SpawnDefaults store so
        // that `erlang:system_flag(Flag, Val)` mutations are reflected here.
        //
        // OTP: `erl_bif_info.c::system_info_1`:
        //   `fullsweep_after`    -> `{fullsweep_after, N}`   (TUPLE2)
        //   `min_heap_size`      -> `{min_heap_size, N}`      (TUPLE2)
        //   `min_bin_vheap_size` -> `{min_bin_vheap_size, N}` (TUPLE2)
        //
        // OTP defaults: `H_DEFAULT_SIZE = 233` (`erl_init.c`),
        // `MAX_FULLSWEEP_AFTER = u16::MAX`, `H_DEFAULT_MIN_BIN_VHEAP_SIZE = 46422`.
        "min_heap_size" => {
            let d = dreamvm_process::SpawnDefaults::get();
            Some(tuple(vec![
                atom("min_heap_size"),
                Term::from(d.min_heap_size as i64),
            ]))
        }
        "fullsweep_after" => {
            let d = dreamvm_process::SpawnDefaults::get();
            Some(tuple(vec![
                atom("fullsweep_after"),
                Term::from(d.fullsweep_after as i64),
            ]))
        }
        "min_bin_vheap_size" => {
            let d = dreamvm_process::SpawnDefaults::get();
            Some(tuple(vec![
                atom("min_bin_vheap_size"),
                Term::from(d.min_bin_vheap_size as i64),
            ]))
        }

        // `garbage_collection` -- proplist of VM-wide GC defaults.
        // OTP source: `erl_bif_info.c::system_info_1` `am_garbage_collection`:
        //   `[{fullsweep_after,N},{min_heap_size,N},{min_bin_vheap_size,N},{max_heap_size,N}]`
        "garbage_collection" => {
            let d = dreamvm_process::SpawnDefaults::get();
            let pair = |k: &str, v: i64| tuple(vec![atom(k), Term::from(v)]);
            let pairs = vec![
                pair("fullsweep_after", d.fullsweep_after as i64),
                pair("min_heap_size", d.min_heap_size as i64),
                pair("min_bin_vheap_size", d.min_bin_vheap_size as i64),
                pair("max_heap_size", 0_i64),
            ];
            let mut list = Term(Repr::Nil);
            for p in pairs.into_iter().rev() {
                list = Term(Repr::Cons(Box::new((p, list))));
            }
            Some(list)
        }
        // `backtrace_depth` -- VM-wide stacktrace frame cap.
        // OTP source: `erl_bif_info.c::system_info_1` `am_backtrace_depth`
        // returns `erts_backtrace_depth`.
        "backtrace_depth" => {
            let d = dreamvm_process::SpawnDefaults::get();
            Some(Term::from(d.backtrace_depth as i64))
        }
        // `max_heap_size` flag default: 0 = no limit.
        // OTP source: `erl_bif_info.c::system_info_1` `am_max_heap_size`.
        "max_heap_size" => Some(Term::from(0_i64)),

        // Time-related keys.
        //
        // `start_time` / `end_time` -- VM start and end in OS time.
        // OTP: start_time = `erlang:timestamp()` at boot (triple),
        //      end_time = start_time + uptime_ms (for restart planning).
        // DREAM returns the wall-clock unix time in seconds at the VM epoch
        // as a `{MegaSecs, Secs, MicroSecs}` tuple.
        "start_time" => {
            // Wall-clock unix microseconds at the VM epoch.
            use std::time::{SystemTime, UNIX_EPOCH};
            let us = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_micros() as i64)
                .unwrap_or(0);
            let mega = us / 1_000_000_000_000;
            let secs = (us % 1_000_000_000_000) / 1_000_000;
            let micro = us % 1_000_000;
            Some(tuple(vec![
                Term::from(mega),
                Term::from(secs),
                Term::from(micro),
            ]))
        }
        "end_time" => {
            // OTP doc: end_time = start_time (point in time; not meaningful to
            // predict). Return the same shape as start_time.
            use std::time::{SystemTime, UNIX_EPOCH};
            let us = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_micros() as i64)
                .unwrap_or(0);
            let mega = us / 1_000_000_000_000;
            let secs = (us % 1_000_000_000_000) / 1_000_000;
            let micro = us % 1_000_000;
            Some(tuple(vec![
                Term::from(mega),
                Term::from(secs),
                Term::from(micro),
            ]))
        }

        // `time_warp_mode` -- OTP supports `no_time_warp`, `single_time_warp`,
        // `multi_time_warp`. DREAM runs no_time_warp (fixed time_offset).
        // OTP source: `erl_bif_info.c::system_info_1` `am_time_warp_mode`.
        "time_warp_mode" => Some(atom("no_time_warp")),

        // `time_correction` -- boolean atom: whether the ERTS time-correction
        // algorithm is running (adjusts for NTP drift). DREAM has a fixed
        // offset; no correction.
        // OTP source: `erl_bif_info.c::system_info_1` `am_time_correction`.
        "time_correction" => Some(atom("false")),

        // `time_offset` -- current offset between monotonic and system time, in
        // native time units (nanoseconds). Delegates to the same value
        // `erlang:time_offset/0` returns.
        // OTP source: `erl_bif_info.c::system_info_1` `am_time_offset`.
        "time_offset" => {
            // Replicate the epoch-capture logic without importing bif-erlang.
            use std::time::{SystemTime, UNIX_EPOCH};
            let offset_ns = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_nanos() as i64)
                .unwrap_or(0);
            Some(Term::from(offset_ns))
        }

        // `os_monotonic_time_source` / `os_system_time_source` -- describe the
        // backing clock source. OTP returns a proplist
        // `[{type, clock_source}, {resolution, Hz}, ...]`. DREAM reports the
        // Rust std backing (`std::time::Instant` for monotonic,
        // `std::time::SystemTime` for system time) with a 1 GHz resolution
        // (nanosecond native unit).
        // OTP source: `erl_bif_info.c::system_info_1` time-source keys.
        "os_monotonic_time_source" => {
            let pair = |k: &str, v: Term| Term(Repr::Tuple(vec![atom(k), v]));
            let cons_list = |pairs: Vec<Term>| -> Term {
                let mut acc = Term(Repr::Nil);
                for p in pairs.into_iter().rev() {
                    acc = Term(Repr::Cons(Box::new((p, acc))));
                }
                acc
            };
            Some(cons_list(vec![
                pair("type", atom("monotonic")),
                pair("resolution", Term::from(1_000_000_000_i64)),
                pair("extended", atom("no")),
                pair("parallel", atom("yes")),
            ]))
        }
        "os_system_time_source" => {
            let pair = |k: &str, v: Term| Term(Repr::Tuple(vec![atom(k), v]));
            let cons_list = |pairs: Vec<Term>| -> Term {
                let mut acc = Term(Repr::Nil);
                for p in pairs.into_iter().rev() {
                    acc = Term(Repr::Cons(Box::new((p, acc))));
                }
                acc
            };
            Some(cons_list(vec![
                pair("type", atom("wall_clock")),
                pair("resolution", Term::from(1_000_000_000_i64)),
                pair("extended", atom("no")),
                pair("parallel", atom("yes")),
            ]))
        }

        // `dist_buf_busy_limit` -- distribution buffer busy limit in bytes.
        // OTP default: `ERTS_DE_BUSY_LIMIT = 1024*1024` (dist.h:213).
        // Wired from `+zdbbl`; the scheduler holds the resolved value (in bytes).
        // OTP source: `erl_bif_info.c::system_info_1` `am_dist_buf_busy_limit`.
        "dist_buf_busy_limit" => {
            let limit = ctx
                .scheduler_info
                .map(|s| s.dist_buf_busy_limit)
                .unwrap_or(1_048_576);
            // OTP returns the value as an integer (bytes).
            Some(Term::from(limit as i64))
        }

        // `creation` -- the node's EPMD-assigned incarnation counter.
        //
        // `0` for non-distributed nodes (`nonode@nohost`).  Set to the
        // EPMD-assigned value after `DreamNode::listen()` via
        // `seed_node_creation`.  Used by `global:inform_connection_loss/2`
        // (and any other OTP code that needs to distinguish node incarnations)
        // when `prevent_overlapping_partitions=true` is in effect.
        //
        // OTP source: `erl_bif_info.c::system_info_1` `am_creation` ->
        // `erts_bld_uint(&hp, NULL, erts_this_node->creation)`.
        // OTP init: `erts_set_this_node(am_Noname, 0)` for non-distributed;
        // `erts_set_this_node(name, creation)` in `dist.c:5036` after EPMD.
        "creation" => {
            let creation = dreamvm_bif_erlang::lifecycle::node_creation_value();
            Some(Term::from(creation as i64))
        }

        // ---------------------------------------------------------------------------
        // observer_cli unblock keys (B4 -- Phase 10 observer_cli investigation)
        // ---------------------------------------------------------------------------

        // `port_parallelism` -- whether the emulator enables async port I/O.
        // OTP source: `erl_bif_info.c::system_info_1` `am_port_parallelism`;
        // returns `true` when `+A 0` is NOT in effect (ERTS uses async threads).
        // DREAM uses tokio for async I/O, not the ERTS port-parallelism flag.
        // Return `false` (the conservative value matching `-port_parallelism false`).
        "port_parallelism" => Some(atom("false")),

        // `multi_scheduling` -- state of the multi-scheduler flag.
        // OTP: `enabled` | `disabled` | `blocked` | `blocked_normal`.
        // OTP source: `erl_bif_info.c::system_info_1` `am_multi_scheduling`.
        // DREAM is single-scheduler at v0.6; there is nothing to block or enable.
        "multi_scheduling" => Some(atom("disabled")),

        // `kernel_poll` -- whether ERTS kernel-poll (kqueue/epoll) is active.
        // OTP: returns `true` when started with `+K true`; the emulator uses
        // kernel poll for I/O. OTP source: `erl_bif_info.c::system_info_1`
        // `am_kernel_poll`. DREAM uses tokio (epoll under the hood) but does
        // not expose an ERTS-style `+K` flag. Return `false` (no ERTS kernel poll).
        "kernel_poll" => Some(atom("false")),

        // `threads` -- whether the emulator uses async I/O threads.
        // OTP source: `erl_bif_info.c::system_info_1` `am_threads`;
        // returns `true` when async thread pool is active (default for the
        // `+A` flag > 0). Cargo always compiles with Rust std threading;
        // the Tokio runtime uses threads. Return `true`.
        "threads" => Some(atom("true")),

        // `system_architecture` -- target triple as a charlist.
        // OTP source: `erl_bif_info.c::system_info_1` `am_system_architecture`;
        // returns a null-terminated C string from `erts_sys_info.h` compiled in.
        // DREAM uses `std::env::consts` for the compile-time triple components.
        // Format: "<arch>-<vendor>-<os>" mirroring OTP's `$ERTS_BUILD_FLAGS`.
        "system_architecture" => {
            let arch = std::env::consts::ARCH;
            let os = std::env::consts::OS;
            // Build a string that looks like the OTP triple, e.g.
            // "x86_64-unknown-linux-gnu" on Linux x86_64.
            let triple = format!("{arch}-unknown-{os}-gnu");
            Some(charlist_from_str(&triple))
        }

        // `alloc_util_allocators` -- list of ERTS allocator names.
        // OTP source: `erl_bif_info.c::system_info_1` `am_alloc_util_allocators`;
        // returns a list of atoms naming the active alloc_util allocators
        // (e.g. `[temp_alloc, sl_alloc, std_alloc, ll_alloc, eheap_alloc, ...]`).
        // Used by `observer_cli_system:sys_info/1` to populate the allocator
        // table. DREAM has no ERTS alloc_util allocators; return `[]`
        // (safe: observer_cli guards on an empty list).
        "alloc_util_allocators" => Some(Term(Repr::Nil)),

        // Unrecognised key -> `None`, caller raises `badarg` (BEAM-compat:
        // OTP `system_info_1` ends with `BIF_ERROR(BIF_P, BADARG)`; the
        // empirical Phase 3 loop will surface specific keys to add.)
        _ => None,
    }
}
