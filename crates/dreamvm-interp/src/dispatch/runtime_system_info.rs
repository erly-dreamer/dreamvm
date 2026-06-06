//! `erlang:system_info/1`, `erlang:memory/0`, and `erlang:memory/1` handlers.
//!
//! Groups the system-introspection BIFs that read VM-wide state: process counts,
//! scheduler configuration, memory accounting, and time-related metadata.
//!
//! `memory_bytes` and `MEMORY_CATEGORIES` are also called from `system_info_value`
//! (the `memory` key). Both live here so the two are co-located.

use dreamvm_error::Exception;
use dreamvm_term::{Repr, Term};

use crate::ProcessBifCtx;

// ---------------------------------------------------------------------------
// Memory categories (shared by memory/0, memory/1, and system_info(memory))
// ---------------------------------------------------------------------------

/// Recognised `erlang:memory/1` category atoms.
///
/// OTP source: `erts/preloaded/src/erlang.erl`, type `memory_type()`.
pub(crate) const MEMORY_CATEGORIES: &[&str] = &[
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

/// Compute the byte estimate for a single `erlang:memory/1` category.
///
/// Design: honest best-effort. Where the substrate does not yet track a number
/// precisely, return 0 and emit a one-time `tracing::debug!` so a developer
/// running with `RUST_LOG=debug` can see the gap. Never fabricate numbers.
///
/// Per-category sources:
/// - `processes` / `processes_used`: walk `ProcessTable`, sum
///   `heap.young_len() + heap.old_len()` per process and multiply by the
///   host word size. `processes` = capacity; `processes_used` = same (DREAM
///   does not yet track the used/capacity split inside each generation).
/// - `atom` / `atom_used`: `AtomTable::len()` * average-atom-bytes estimate
///   (16 bytes: 8-byte header + ~8 chars average). `atom_used` == `atom`.
/// - `binary`: substrate absent at v0.6 (no refc binary allocator); returns 0.
/// - `code`: `module_table.len()` * module-size estimate (4 KiB).
/// - `ets`: `EtsRegistry::table_count()` * per-table estimate (4 KiB metadata).
///   This is a floor; actual table data lives on the Rust heap and is not
///   tracked by DREAM's allocator.
/// - `total`: sum of processes + system.
/// - `system`: total - processes.
///
/// OTP source: `erts/preloaded/src/erlang.erl::memory/0` + `au_mem_data` +
/// `aa_mem_data`.
pub(crate) fn memory_bytes(category: &str, ctx: &ProcessBifCtx<'_>) -> u64 {
    let word_size = (usize::BITS / 8) as u64;

    // Processes: sum young_len + old_len across all live processes.
    let process_bytes = || -> u64 {
        ctx.table
            .iter_pids()
            .filter_map(|pid| ctx.table.get(&pid))
            .map(|p| ((p.heap.young_len() + p.heap.old_len()) as u64) * word_size)
            .sum()
    };

    // Atom bytes: AtomTable::len() * 16-byte estimate per atom.
    // OTP tracks this precisely via the allocator; DREAM uses a heuristic.
    let atom_bytes = || -> u64 { (ctx.atom_table.len() as u64) * 16 };

    // Code bytes: module table entry count * 4 KiB estimate.
    let code_bytes = || -> u64 {
        ctx.module_table
            .as_ref()
            .map(|mt| (mt.len() as u64) * 4096)
            .unwrap_or(0)
    };

    // ETS bytes: table count * 4 KiB metadata estimate (table data untracked).
    let ets_bytes = || -> u64 {
        ctx.ets_registry
            .as_ref()
            .map(|r| (r.table_count() as u64) * 4096)
            .unwrap_or(0)
    };

    match category {
        "processes" | "processes_used" => process_bytes(),
        "atom" | "atom_used" => atom_bytes(),
        "binary" => {
            // No refc binary allocator at v0.6; binaries live directly in Term
            // Repr::Binary (inline clone semantics). Tracking their total size
            // requires walking every live term -- too expensive per call.
            tracing::debug!(
                "erlang:memory(binary): substrate absent; returning 0. \
                 Track refc binary total when a dedicated allocator lands."
            );
            0
        }
        "code" => code_bytes(),
        "ets" => ets_bytes(),
        "system" => {
            let procs = process_bytes();
            let total = procs + atom_bytes() + code_bytes() + ets_bytes();
            total.saturating_sub(procs)
        }
        "total" => process_bytes() + atom_bytes() + code_bytes() + ets_bytes(),
        _ => 0,
    }
}

// ---------------------------------------------------------------------------
// erlang:memory/{0,1} dispatch arms
// ---------------------------------------------------------------------------

/// Dispatch `erlang:memory/0` -> `[{Type, Bytes}]`.
///
/// OTP: `erts/preloaded/src/erlang.erl::memory/0`.
pub(crate) fn dispatch_memory_0(ctx: &mut ProcessBifCtx<'_>) -> Option<Result<Term, Exception>> {
    let atom = |s: &str| Term::atom(erly_symbols::Atom::from_utf8(s.as_bytes()).expect("atom"));
    let mut pairs: Vec<Term> = MEMORY_CATEGORIES
        .iter()
        .map(|cat| {
            let bytes = memory_bytes(cat, ctx);
            Term(Repr::Tuple(vec![atom(cat), Term::from(bytes as i64)]))
        })
        .collect();
    // Build proplist in reverse so cons-building preserves order.
    let mut list = Term(Repr::Nil);
    for pair in pairs.drain(..).rev() {
        list = Term(Repr::Cons(Box::new((pair, list))));
    }
    Some(Ok(list))
}

/// Dispatch `erlang:memory/1` -> `non_neg_integer() | [{Type, Bytes}]`.
///
/// OTP: `erts/preloaded/src/erlang.erl::memory/1`. Accepts a single category
/// atom (returns an integer) or a list of category atoms (returns a proplist).
/// Unrecognised categories raise `badarg`.
pub(crate) fn dispatch_memory_1(
    args: &[Term],
    ctx: &mut ProcessBifCtx<'_>,
) -> Option<Result<Term, Exception>> {
    match &args[0].0 {
        Repr::Atom(a) => {
            let cat = a.atom().as_str().to_string();
            match MEMORY_CATEGORIES.iter().find(|&&c| c == cat.as_str()) {
                Some(_) => {
                    let bytes = memory_bytes(&cat, ctx);
                    Some(Ok(Term::from(bytes as i64)))
                }
                None => Some(Err(Exception::badarg_no_interner())),
            }
        }
        Repr::Nil => Some(Ok(Term(Repr::Nil))),
        Repr::Cons(_) => {
            // List of category atoms -> [{Category, Bytes}]
            let mut cur = args[0].clone();
            let mut pairs: Vec<Term> = Vec::new();
            loop {
                match cur.into_repr() {
                    Repr::Nil => break,
                    Repr::Cons(cell) => {
                        let (head, tail) = *cell;
                        let cat = match &head.0 {
                            Repr::Atom(a) => a.atom().as_str().to_string(),
                            _ => return Some(Err(Exception::badarg_no_interner())),
                        };
                        if !MEMORY_CATEGORIES.contains(&cat.as_str()) {
                            return Some(Err(Exception::badarg_no_interner()));
                        }
                        let bytes = memory_bytes(&cat, ctx);
                        pairs.push(Term(Repr::Tuple(vec![
                            Term::atom(
                                erly_symbols::Atom::from_utf8(cat.as_bytes()).expect("atom"),
                            ),
                            Term::from(bytes as i64),
                        ])));
                        cur = tail;
                    }
                    _ => return Some(Err(Exception::badarg_no_interner())),
                }
            }
            let mut list = Term(Repr::Nil);
            for pair in pairs.into_iter().rev() {
                list = Term(Repr::Cons(Box::new((pair, list))));
            }
            Some(Ok(list))
        }
        _ => Some(Err(Exception::badarg_no_interner())),
    }
}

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
            Some(tuple(vec![atom("min_heap_size"), Term::from(d.min_heap_size as i64)]))
        }
        "fullsweep_after" => {
            let d = dreamvm_process::SpawnDefaults::get();
            Some(tuple(vec![atom("fullsweep_after"), Term::from(d.fullsweep_after as i64)]))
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

        // Unrecognised key -> `None`, caller raises `badarg` (BEAM-compat:
        // OTP `system_info_1` ends with `BIF_ERROR(BIF_P, BADARG)`; the
        // empirical Phase 3 loop will surface specific keys to add.)
        _ => None,
    }
}
