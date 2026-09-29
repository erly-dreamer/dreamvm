//! `erlang:system_info/1` handler.
//!
//! Memory-related BIFs (memory/0, memory/1) and their shared helpers live in
//! `dispatch::runtime_memory`. Note: `system_info(memory)` is NOT a valid OTP key;
//! use `erlang:memory/0` instead.

use dreamvm_term::Term;

use crate::ProcessBifCtx;

// ---------------------------------------------------------------------------
// erlang:system_info/1
// ---------------------------------------------------------------------------

/// The major release of the `mise.toml`-pinned OTP. Bump together with
/// [`PINNED_OTP_VERSION`] and [`PINNED_ERTS_VERSION`] on every OTP bump
/// (the OTP-bump parity checklist names these constants -- the
/// otp_release value sat at "28" for a full release cycle once).
const PINNED_OTP_MAJOR: &str = "29";

/// The full `mise.toml`-pinned OTP version, for the `system_version`
/// banner string.
pub(crate) const PINNED_OTP_VERSION: &str = "29.0.5";

/// Return the build type reported by this compiled interpreter.
///
/// OTP selects `debug` when ERTS is built with `DEBUG` and `opt` otherwise.
/// Rust's `debug_assertions` is DREAM's corresponding instrumentation switch.
/// Keeping this decision in the interpreter crate ensures launchers describe
/// the same binary capability even when a custom Cargo profile uses
/// package-specific settings.
pub const fn compiled_emulator_type() -> &'static str {
    if cfg!(debug_assertions) {
        "debug"
    } else {
        "opt"
    }
}

/// The ERTS version shipped by the pinned OTP (OTP 29.0.5 -> erts-17.0.5;
/// authority: the mise install's `releases/*/start_erl.data`, the same
/// mapping `xtask/src/install.rs::erts_vsn_for_otp` reads when it creates
/// the `erts-17.0.5/` install symlinks).
///
/// `system_info(version)` MUST report this, not a DREAM version: real
/// programs build paths and tokens from it -- `peer:start/1` resolves
/// `$ROOT/erts-VSN/bin/erlexec`, rebar3 exports `ERLANG_ERTS_VER` and
/// computes NIF include dirs from `erts-VSN/include`, `mix release` /
/// relx stamp `erts-VSN` into release boot data, mnesia keys dets
/// bchunk transfers on the exact string, and `erl_boot_server` refuses
/// mismatched network boots. Nothing in OTP parses it numerically
/// (survey 2026-06-12: only ancient-version prefix matches in merl and
/// rebar3, benign for 17.x). DREAM identity lives in `system_version`
/// and the CLI banners instead -- the same posture as the `"machine"`
/// arm returning `"BEAM"`.
pub(crate) const PINNED_ERTS_VERSION: &str = "17.0.5";

/// The driver ABI version, reported by `system_info(driver_version)` as a
/// charlist `"MAJOR.MINOR"`. Tracks ERTS, not OTP: OTP 29 pins
/// `ERL_DRV_EXTENDED_{MAJOR,MINOR}_VERSION = 3.3`
/// (`erl_driver.h`). Bump with the OTP version
/// when `mise.toml` moves.
const DRIVER_VERSION: &str = "3.3";

/// The NIF ABI version, reported by `system_info(nif_version)` as a charlist
/// `"MAJOR.MINOR"`. OTP 29 pins `ERL_NIF_{MAJOR,MINOR}_VERSION = 2.18`
/// (`erl_nif.h`). Bump with the OTP version.
const NIF_VERSION: &str = "2.18";

/// Build a charlist (proper list of code points) from a Rust `&str`.
fn charlist_from_str(s: &str) -> Term {
    let mut acc = Term::nil();
    for ch in s.chars().rev() {
        acc = Term::cons(Term::from(ch as i64), acc);
    }
    acc
}

/// Read the soft `RLIMIT_NOFILE` from `/proc/self/limits` (Linux).
///
/// Returns `None` on non-Linux hosts or when the file is unreadable /
/// unparseable. The caller falls back to 524288 (the OTP 29.0.5 default).
///
/// We parse `/proc/self/limits` rather than calling `libc::getrlimit` so
/// that `dreamvm-interp` stays in safe Rust (`unsafe_code = "forbid"`).
/// The line we want looks like:
///   `Max open files            524288               524288               files`
/// The soft limit (column 2) is the value reported by `ulimit -n`.
fn read_nofile_limit() -> Option<i64> {
    #[cfg(target_os = "linux")]
    {
        let contents = std::fs::read_to_string("/proc/self/limits").ok()?;
        for line in contents.lines() {
            if line.starts_with("Max open files") {
                // Columns are whitespace-separated; the soft limit is the
                // first numeric column after the label.
                let val = line
                    .split_whitespace()
                    .skip(3) // "Max", "open", "files", then soft-limit
                    .find(|s| s.chars().all(|c| c.is_ascii_digit()))
                    .and_then(|s| s.parse::<i64>().ok())?;
                return Some(val);
            }
        }
        None
    }
    #[cfg(not(target_os = "linux"))]
    {
        None
    }
}

struct HostSystemInfo {
    cpu_topology: Option<crate::cpu_topology::CpuTopology>,
    logical_processors: i64,
    nofile_limit: i64,
}

impl HostSystemInfo {
    fn detect() -> Self {
        let logical_processors = crate::cpu_topology::online_count()
            .map(|count| count as i64)
            .unwrap_or_else(|| {
                std::thread::available_parallelism()
                    .map(|parallelism| parallelism.get() as i64)
                    .unwrap_or(1)
            });
        Self {
            cpu_topology: crate::cpu_topology::detect(),
            logical_processors,
            nofile_limit: read_nofile_limit().unwrap_or(524_288),
        }
    }
}

fn host_system_info() -> &'static HostSystemInfo {
    static HOST_SYSTEM_INFO: std::sync::OnceLock<HostSystemInfo> = std::sync::OnceLock::new();
    HOST_SYSTEM_INFO.get_or_init(HostSystemInfo::detect)
}

pub(crate) fn warm_host_system_info() {
    let _ = host_system_info();
}

/// Build the OTP crash-dump `procs` text binary from a slice of process
/// snapshots. Called by the `"procs"` arm of `system_info_value`.
///
/// OTP format (authority: `erts/emulator/beam/erl_crash_dump.c::print_process_info`):
///
/// ```text
/// =proc:<PID>
/// State: <State>
/// Name: <Registered name>          (omitted when unnamed)
/// Spawned as: <Module:Function/Arity>
/// Message queue length: <N>
/// Reductions: <N>
/// Stack+heap: <N>
/// ```
///
/// The binary starts with the FIRST process block and contains one block per
/// live process in `snapshots`. The exact field set and ordering must match
/// OTP so that tools like `recon` and `observer` that parse this binary (via
/// `erlang:system_info(procs)`) can decode it without error.
///
/// Fields DREAM omits relative to a full OTP crashdump (heap-fragment data,
/// OldHeap sizes, BinVHeap counters, Memory, stack dump, link list, Internal
/// State) are left out with a `(not available)` sentinel so the overall shape
/// remains recognisably the OTP format while accurately reflecting DREAM's
/// introspection depth.
fn build_procs_binary(snapshots: &[dreamvm_process::ProcessSnapshot]) -> Vec<u8> {
    use std::io::Write;
    let mut buf: Vec<u8> = Vec::with_capacity(snapshots.len() * 256);
    for snap in snapshots {
        // =proc:<PID> -- section header; tools key on this line.
        let _ = writeln!(buf, "=proc:<{}>", snap.pid);
        let _ = writeln!(buf, "State: {}", snap.state);
        if let Some(name) = &snap.registered_name {
            let _ = writeln!(buf, "Name: {}", name);
        }
        if let Some(mfa) = &snap.spawned_as {
            let _ = writeln!(buf, "Spawned as: {}", mfa);
        }
        let _ = writeln!(buf, "Message queue length: {}", snap.message_queue_len);
        let _ = writeln!(buf, "Reductions: {}", snap.reductions);
        let _ = writeln!(buf, "Stack+heap: {}", snap.stack_heap_words);
    }
    buf
}

/// Format an atom name the way ERTS `erts_print("%T", ...)` renders it
/// (`erl_printf_term.c::print_atom_name`) -- the format the crashdump-style
/// text dumps (`loaded`, `dist`) use.
///
/// This is STRICTER than Erlang's `~p` / `io_lib` atom quoting (and than
/// `dreamvm_term`'s `Display`): `%T` quotes unless the first char is a Latin-1
/// lowercase letter AND every remaining char is Latin-1 alphanumeric or `_`.
/// Notably `@` is NOT allowed unquoted here, so node names like
/// `nonode@nohost` always render quoted (`'nonode@nohost'`) -- matching a live
/// OTP 29 `erlang:system_info(dist)` probe (where `~p nonode@nohost` prints it
/// UNquoted, but the dist dump prints `'nonode@nohost'`).
///
/// Latin-1 class ranges mirror `erl_printf_term.c`'s `IS_LOWER` / `IS_UPPER`
/// macros (LATIN1 branch): lower = `a..=z` + `223..=255` (except `247`),
/// upper = `A..=Z` + `192..=222` (except `215`).
fn format_atom_ptt(name: &str) -> String {
    fn is_lower(c: char) -> bool {
        let c = c as u32;
        (b'a' as u32..=b'z' as u32).contains(&c) || ((223..=255).contains(&c) && c != 247)
    }
    fn is_upper(c: char) -> bool {
        let c = c as u32;
        (b'A' as u32..=b'Z' as u32).contains(&c) || ((192..=222).contains(&c) && c != 215)
    }
    fn is_alnum(c: char) -> bool {
        c.is_ascii_digit() || is_lower(c) || is_upper(c)
    }

    let need_quote = {
        let mut chars = name.chars();
        match chars.next() {
            None => true, // the empty atom '' is always quoted
            Some(first) => !is_lower(first) || chars.any(|c| !is_alnum(c) && c != '_'),
        }
    };
    if !need_quote {
        return name.to_owned();
    }
    let mut out = String::with_capacity(name.len() + 2);
    out.push('\'');
    for c in name.chars() {
        match c {
            '\'' => out.push_str("\\'"),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\x0C' => out.push_str("\\f"),
            '\t' => out.push_str("\\t"),
            '\r' => out.push_str("\\r"),
            '\x08' => out.push_str("\\b"),
            '\x0B' => out.push_str("\\v"),
            c if (c as u32) < 32 || ((128..=159).contains(&(c as u32))) => {
                // ASCII / extended-ASCII control char: `\<3-digit-octal>`.
                out.push('\\');
                out.push_str(&format!("{:03o}", c as u32));
            }
            c => out.push(c),
        }
    }
    out.push('\'');
    out
}

/// Build the OTP `system_info(loaded)` text binary from the code server's
/// per-module snapshot.
///
/// OTP format (authority: `erts/emulator/beam/break.c::loaded`, the
/// non-crash-dumping / interactive branch that `system_info(loaded)` hits):
///
/// ```text
/// Current code: <sum of current code sizes>
/// Old code: <sum of old code sizes>
/// <Module> <CurrentSize>
/// <Module> <CurrentSize> (<OldSize> old)   # only when an old generation exists
/// ...
/// ```
///
/// Only modules that carry code (a current or old generation) get a line -- OTP
/// skips entries where both `curr.code_length` and `old.code_length` are 0.
///
/// DREAM's sizes are its OWN measurement of its OWN code representation
/// (`ModuleSnapshot::current_size_bytes` = IR-instruction-count * word-size),
/// exactly the same "report DREAM's real numbers in OTP's format" posture as
/// `system_info(procs)`: NOT a byte-match to OTP's in-memory `code_size` (a
/// different VM's different layout). The module NAMES are exact; the sizes are
/// DREAM's real, non-fabricated relative-size signal. Natively-dispatched
/// preloaded modules that carry no loaded IR simply have no line (they have no
/// DREAM code size to report, and omitting them mirrors OTP's own
/// "skip no-code modules" rule rather than faking a size). The `%T` module-name
/// rendering matches ERTS via [`format_atom_ptt`].
fn build_loaded_binary(snapshots: &[dreamvm_code_server::ModuleSnapshot]) -> Vec<u8> {
    use std::io::Write;
    let cur_total: u64 = snapshots
        .iter()
        .map(|s| s.current_size_bytes.unwrap_or(0))
        .sum();
    let old_total: u64 = snapshots
        .iter()
        .map(|s| s.old_size_bytes.unwrap_or(0))
        .sum();

    let mut buf: Vec<u8> = Vec::with_capacity(snapshots.len() * 32 + 32);
    let _ = writeln!(buf, "Current code: {cur_total}");
    let _ = writeln!(buf, "Old code: {old_total}");
    for s in snapshots {
        // OTP prints only modules that carry code (current or old generation).
        if s.current_size_bytes.is_none() && s.old_size_bytes.is_none() {
            continue;
        }
        let cur = s.current_size_bytes.unwrap_or(0);
        let _ = write!(buf, "{} {cur}", format_atom_ptt(&s.name));
        if let Some(old) = s.old_size_bytes {
            let _ = write!(buf, " ({old} old)");
        }
        let _ = writeln!(buf);
    }
    buf
}

/// Build the OTP `system_info(dist)` text binary from DREAM's node / connected-
/// peer state.
///
/// OTP format (authority: `erts/emulator/beam/dist.c::distribution_info` +
/// `info_dist_entry`):
///
/// ```text
/// =node:<ThisNode>
/// =no_distribution                      # when sysname == nonode@nohost
/// ```
///
/// or, for a distributed node, one block per connected peer:
///
/// ```text
/// =node:<ThisNode>
/// =visible_node:<Channel>
/// Name: <PeerNode>
/// =hidden_node:<Channel>
/// Name: <PeerNode>
/// ```
///
/// DREAM reads the connected-peer set from the daemon-pushed pool mirror in
/// `dreamvm-bif-erlang` (`connected_peers_snapshot`) -- the SAME store
/// `erlang:nodes/{0,1,2}` reads, so the dist dump and `nodes/0` never diverge.
/// This is the exact data + posture the `d` break-menu renderer already ships
/// (`dreamvm-sched::break_info::render_break_distribution`). OTP's per-entry
/// `Controller` pid, the referred-node refc dump (`erts_print_node_info`), and
/// the monitor / link lists have no DREAM pool-store analogue, so they are
/// omitted rather than fabricated, the same subset posture as
/// `system_info(procs)` (which omits link lists / stack traces). OTP's channel
/// number is an ERTS-internal atom-table index with no cross-VM meaning; DREAM
/// emits its per-peer `connection_id` there instead (its own channel analogue).
/// The `nonode@nohost` case is byte-exact-complete. Node / peer names render via
/// [`format_atom_ptt`] so the `%T` single-quoting matches OTP.
fn build_dist_binary(this_node: &str) -> Vec<u8> {
    use std::io::Write;
    let mut buf: Vec<u8> = Vec::with_capacity(64);
    let _ = writeln!(buf, "=node:{}", format_atom_ptt(this_node));
    if this_node == "nonode@nohost" {
        let _ = writeln!(buf, "=no_distribution");
        return buf;
    }
    let peers = dreamvm_bif_erlang::connected_peers_snapshot();
    for (name, conn_id) in &peers.visible {
        let _ = writeln!(buf, "=visible_node:{conn_id}");
        let _ = writeln!(buf, "Name: {}", format_atom_ptt(name));
    }
    for (name, conn_id) in &peers.hidden {
        let _ = writeln!(buf, "=hidden_node:{conn_id}");
        let _ = writeln!(buf, "Name: {}", format_atom_ptt(name));
    }
    buf
}

/// Build the diagnostic text returned by `erlang:system_info(info)`.
///
/// OTP concatenates its memory summary, runtime tables, allocated-area
/// summary, and allocator report (`break.c::info`). DREAM has different table
/// and allocator implementations, so the byte counts are its own runtime
/// estimates rather than ERTS carrier statistics. It emits a compatible subset
/// of the text format, and every reported value comes from the same VM-local
/// state used by `erlang:memory/0` and the other `system_info/1` diagnostics.
fn build_info_binary(ctx: &ProcessBifCtx<'_>) -> Vec<u8> {
    use std::io::Write;

    let snapshot = super::runtime_memory::MemorySnapshot::capture(ctx);
    let memory: Vec<(&str, u64)> = super::runtime_memory::MEMORY_CATEGORIES
        .iter()
        .map(|category| (*category, snapshot.bytes(category)))
        .collect();
    let memory_value = |category: &str| {
        memory
            .iter()
            .find_map(|(name, bytes)| (*name == category).then_some(*bytes))
            .unwrap_or(0)
    };

    let atom_count = u64::from(ctx.atom_table.len());
    let module_count = ctx
        .module_table
        .as_ref()
        .map_or(0, |modules| modules.len() as u64);
    let process_snapshots = ctx.resident_ops.process_snapshots();
    let registered_count = process_snapshots
        .iter()
        .filter(|process| process.registered_name.is_some())
        .count() as u64;
    let table_size = |entries: u64| entries.max(1).next_power_of_two();

    let mut buf = Vec::with_capacity(1024);
    let _ = writeln!(buf, "=memory");
    for (category, bytes) in &memory {
        let _ = writeln!(buf, "{category}: {bytes}");
    }

    let _ = writeln!(buf, "=hash_table:atom_tab");
    let _ = writeln!(buf, "size: {}", table_size(atom_count));
    let _ = writeln!(buf, "used: {atom_count}");
    let _ = writeln!(buf, "objs: {atom_count}");
    let _ = writeln!(buf, "depth: {}", u8::from(atom_count != 0));
    let _ = writeln!(buf, "=index_table:atom_tab");
    let _ = writeln!(buf, "size: {}", table_size(atom_count));
    let _ = writeln!(buf, "entries: {atom_count}");

    let _ = writeln!(buf, "=hash_table:module_code");
    let _ = writeln!(buf, "size: {}", table_size(module_count));
    let _ = writeln!(buf, "used: {module_count}");
    let _ = writeln!(buf, "objs: {module_count}");
    let _ = writeln!(buf, "depth: {}", u8::from(module_count != 0));
    let _ = writeln!(buf, "=index_table:module_code");
    let _ = writeln!(buf, "size: {}", table_size(module_count));
    let _ = writeln!(buf, "entries: {module_count}");

    let _ = writeln!(buf, "=hash_table:process_reg");
    let _ = writeln!(buf, "size: {}", table_size(registered_count));
    let _ = writeln!(buf, "used: {registered_count}");
    let _ = writeln!(buf, "objs: {registered_count}");
    let _ = writeln!(buf, "depth: {}", u8::from(registered_count != 0));

    let _ = writeln!(buf, "=allocated_areas");
    let _ = writeln!(buf, "atom_space: {}", memory_value("atom"));
    let _ = writeln!(buf, "module_table: {}", memory_value("code"));
    let _ = writeln!(buf, "process_table: {}", memory_value("processes"));
    let _ = writeln!(buf, "ets_misc: {}", memory_value("ets"));

    // DREAM delegates allocation to Rust's selected global allocator rather
    // than exposing ERTS alloc_util carriers. Keep the allocator section
    // present and name that implementation directly.
    let _ = writeln!(buf, "=allocator:sys_alloc");
    let _ = writeln!(buf, "option e: true");
    let _ = writeln!(buf, "option m: rust_global");
    let _ = writeln!(buf, "=allocator:alloc_util");
    let _ = writeln!(buf, "option e: false");
    let _ = writeln!(buf, "=allocator:instr");
    let _ = writeln!(buf, "option e: false");

    buf
}

/// The OTP-29 `alloc_util_allocators` set.
///
/// These are the 10 ERTS allocators that implement the `alloc_util` interface
/// and carry per-instance `{mbcs, ...}` / `{sbcs, ...}` statistics.
/// `recon_alloc:memory/1` iterates this list and reads `blocks_size` (used)
/// and `carriers_size` (allocated) from each instance -- if every entry returns
/// the disabled sentinel `false`, both numerator and denominator collapse to
/// `lists:sum([]) = 0`, causing a `badarith` (0/0) crash in `memory(usage)`.
///
/// Authority: `erlang:system_info(alloc_util_allocators)` (OTP 29.0.5);
/// `erl_bif_info.c`.
pub(crate) const ALLOC_UTIL_NAMES: [&str; 10] = [
    "temp_alloc",
    "sl_alloc",
    "std_alloc",
    "ll_alloc",
    "eheap_alloc",
    "ets_alloc",
    "fix_alloc",
    "literal_alloc",
    "binary_alloc",
    "driver_alloc",
];

/// The non-`alloc_util` allocators OTP accepts and returns `false` for when
/// *disabled* (`sys_alloc`, `mseg_alloc`).
///
/// These are NOT in `alloc_util_allocators` but OTP does answer `{allocator,
/// sys_alloc}` / `{allocator, mseg_alloc}` with `false` when the allocator is
/// disabled. `recon_alloc:allocators/0` filters `Allocs =/= false` so `false`
/// is the correct degraded answer for these.
///
/// `erts_mmap` is deliberately NOT in this set: OTP raises `badarg` for
/// `{allocator, erts_mmap}` when the super-carrier mmap allocator is not
/// configured (which is always DREAM's case), and `recon_alloc:allocators/0`
/// relies on exactly that -- it wraps the `erts_mmap` probe in
/// `try ... catch error:badarg -> [] end`. Returning `false` for `erts_mmap`
/// leaks a malformed `{{erts_mmap, 0}, false}` entry into the
/// `recon_alloc:allocators/0` result (the `false` is not a props list); raising
/// `badarg` makes recon's `try/catch` degrade to `[]`, matching OTP's shape.
/// So `erts_mmap` falls through to the unknown-name `badarg` path.
pub(crate) const FALSE_ALLOCATOR_NAMES: [&str; 2] = ["sys_alloc", "mseg_alloc"];

/// Build a synthetic `[{instance, 0, [{mbcs, [{blocks_size, U,U,U},
/// {carriers_size, T,T,T}, ...]}, {sbcs, [{blocks_size,0,0,0},
/// {carriers_size,0,0,0}]}]}]` term for an `alloc_util` allocator.
///
/// `recon_alloc:memory/1` reads element 2 of each `{blocks_size, C, L, M}` and
/// `{carriers_size, C, L, M}` 4-tuple (the `CURRENT_POS = 2` constant in
/// `recon_alloc.hrl`). Providing non-zero values in the `current` slot lets
/// `memory(used)` and `memory(allocated)` accumulate a real sum and
/// `memory(usage)` return a plausible ratio rather than 0.0/0.0 (badarith).
///
/// Returns `Some(list)` for any name in [`ALLOC_UTIL_NAMES`], `None` otherwise.
///
/// OTP shape (OTP 29.0.5 probe):
///   `erlang:system_info({allocator, eheap_alloc})` ->
///     `[{instance,0,[{versions,...},{options,...},{mbcs,[...]},{sbcs,[...]},{calls,[...]}]},
///      {instance,1,[...]},...]`
///
/// DREAM synthesises a single instance (N=0) with the mbcs carriers_size set to
/// `total_bytes` and mbcs blocks_size set to `used_bytes`; sbcs carries zeros
/// (no single-block carrier in the Rust allocator). The versions/options/calls
/// sub-lists are omitted -- recon_alloc and observer_cli only read mbcs/sbcs.
pub(crate) fn alloc_util_instance(name: &str, used_bytes: u64, total_bytes: u64) -> Option<Term> {
    if !ALLOC_UTIL_NAMES.contains(&name) {
        return None;
    }
    let atom = |s: &str| Term::atom(erly_symbols::Atom::from_utf8(s.as_bytes()).expect("atom"));
    let int = |n: i64| Term::from(n);
    // {Key, Current, Last, Max} 4-tuple (the canonical alloc_util stats shape).
    let stat4 = |key: &str, cur: u64, last: u64, max: u64| {
        Term::tuple(vec![
            atom(key),
            int(cur as i64),
            int(last as i64),
            int(max as i64),
        ])
    };

    // mbcs = multi-block carrier statistics.
    //   blocks_size: the used allocation (current = used_bytes)
    //   carriers_size: the total carrier size (current = total_bytes)
    let mbcs_stats = Term::cons(
        stat4("blocks_size", used_bytes, used_bytes, used_bytes),
        Term::cons(
            stat4("carriers_size", total_bytes, total_bytes, total_bytes),
            Term::nil(),
        ),
    );
    let mbcs_pair = Term::tuple(vec![atom("mbcs"), mbcs_stats]);

    // sbcs = single-block carrier statistics.  DREAM has no sbcs; all zeros.
    let sbcs_stats = Term::cons(
        stat4("blocks_size", 0, 0, 0),
        Term::cons(stat4("carriers_size", 0, 0, 0), Term::nil()),
    );
    let sbcs_pair = Term::tuple(vec![atom("sbcs"), sbcs_stats]);

    // instance Props list: [{mbcs, [...]}, {sbcs, [...]}]
    let props = Term::cons(mbcs_pair, Term::cons(sbcs_pair, Term::nil()));

    // {instance, 0, Props}
    let instance_tuple = Term::tuple(vec![atom("instance"), int(0), props]);

    Some(Term::cons(instance_tuple, Term::nil()))
}

/// Handle the `{allocator, A}` and `{allocator_sizes, A}` tuple keys of
/// `erlang:system_info/1` for the non-`alloc_util` names (`sys_alloc`,
/// `mseg_alloc`).
///
/// Returns `Some(false)` for the two disabled non-`alloc_util` allocators,
/// `None` (-> badarg) for every other name (including `erts_mmap` and
/// genuinely-unknown names). The caller handles `alloc_util` names separately
/// via [`alloc_util_instance`].
///
/// OTP source: `erts/emulator/beam/erl_bif_info.c::system_info_1` `am_allocator`
/// / `am_allocator_sizes` -> `erts_allocator_info_term`.
pub(crate) fn allocator_tuple_info(name: &str) -> Option<Term> {
    FALSE_ALLOCATOR_NAMES
        .contains(&name)
        .then(|| Term::atom(erly_symbols::Atom::from_utf8(b"false").expect("atom")))
}

/// The node's time-warp mode plus the `time_offset` and `tolerant_timeofday`
/// states it couples to, all keyed off the `+C`-selected mode (read from the
/// VM-global cell `dreamvm_process::time_warp_mode_atom_name`, default
/// `multi_time_warp`).
///
/// Returns `(time_warp_mode, time_offset, tolerant_timeofday)` atom names. The
/// per-mode states are verified live vs the mise-pinned OTP 29.0.5:
///
/// | mode             | time_offset | tolerant_timeofday |
/// |------------------|-------------|--------------------|
/// | no_time_warp     | final       | enabled            |
/// | single_time_warp | preliminary | disabled           |
/// | multi_time_warp  | volatile    | disabled           |
///
/// OTP source: `erl_bif_info.c::system_info_1` `am_time_warp_mode` /
/// `am_time_offset`; `tolerant_timeofday = time_correction && offset == FINAL`
/// (time_correction is on for DREAM's Linux/macOS target, so `final` is the
/// sole `enabled` case).
fn time_warp_coupled_states() -> (&'static str, &'static str, &'static str) {
    let mode = dreamvm_process::time_warp_mode_atom_name();
    let (offset, tolerant) = match mode {
        "no_time_warp" => ("final", "enabled"),
        "single_time_warp" => ("preliminary", "disabled"),
        // multi_time_warp (the OTP default) and, defensively, any other value.
        _ => ("volatile", "disabled"),
    };
    (mode, offset, tolerant)
}

/// Return the value for a recognised `erlang:system_info/1` key. Returns
/// `None` for an unrecognised key so the dispatch loop falls through to the
/// bif_table (which raises `undef`).
///
/// OTP source: `erts/emulator/beam/erl_bif_info.c::system_info_1`.
pub(crate) fn system_info_value(key: &str, ctx: &ProcessBifCtx<'_>) -> Option<Term> {
    let atom = |s: &str| Term::atom(erly_symbols::Atom::from_utf8(s.as_bytes()).expect("atom"));
    let tuple = |elems: Vec<Term>| Term::tuple(elems);

    match key {
        "otp_release" => Some(charlist_from_str(PINNED_OTP_MAJOR)),
        "system_version" => Some(charlist_from_str(&format!(
            "DREAM {} -- BEAM-compatible VM (OTP-{} compatible)\n",
            env!("CARGO_PKG_VERSION"),
            PINNED_OTP_VERSION,
        ))),
        "version" => Some(charlist_from_str(PINNED_ERTS_VERSION)),
        "wordsize" | "wordsize_external" | "wordsize_internal" => {
            Some(Term::from((usize::BITS / 8) as i64))
        }
        // OTP returns CONTEXT_REDS, the reductions available to one process
        // before scheduler preemption. LatencyPolicy is DREAM's sole
        // production BEAM scheduling policy, so its slot budget remains the
        // single authority for both scheduling and this public readback.
        // OTP source: `erl_bif_info.c::system_info_1` and `erl_vm.h`.
        "context_reductions" => Some(Term::from(i64::from(
            <crate::LatencyPolicy as crate::SchedulingPolicy>::SLOT_BUDGET,
        ))),
        // Node-wide, matching `erlang:processes/0`'s length rather than the
        // calling scheduler's resident count. OTP source:
        // `erl_bif_info.c::system_info_1` `am_process_count` ->
        // `erts_ptab_count(&erts_proc)`, the same global table `processes_0`
        // walks. A per-scheduler count would make `length(processes())` and
        // `process_count` disagree on a multi-scheduler node.
        "process_count" => {
            let count = ctx.resident_ops.vm_live_count() as i64;
            Some(Term::from(count))
        }

        // `procs` -- a UTF-8 binary containing an OTP crash-dump-style text
        // dump of all live processes. Each process occupies one block starting
        // with `=proc:<PID>`.
        //
        // OTP source: `erl_bif_info.c::system_info_1` `am_procs` ->
        //   `erts_get_procs_as_binary` (`erl_bif_info.c:2867-2920`): calls
        //   `print_process_info` (from `erl_crash_dump.c`) for every process
        //   into a growing binary buffer, then returns the binary.
        //
        // OTP 29.0.5 probe (on a minimal -noshell node):
        //   erlang:system_info(procs) starts with `<<"=proc:<0.0.0>\n...">>`.
        //   The binary is UTF-8 text; tools parse it by scanning for `=proc:`
        //   section headers and then reading named fields line-by-line.
        //
        // DREAM: asks ResidentOps for owned live-process snapshots and renders
        // them with `build_procs_binary`. The field set
        // is a well-formed subset of the OTP format; tools that parse ONLY the
        // documented fields (recon, observer) will not crash on a missing
        // field. Fields DREAM cannot faithfully supply (link lists, stack
        // traces, per-heap-generation counters) are omitted rather than faked.
        "procs" => {
            let snapshots = ctx.resident_ops.process_snapshots();
            let bytes = build_procs_binary(&snapshots);
            Some(Term::binary(bytes))
        }

        // `process_limit` -- the CONFIGURED `+P` ceiling, not a cosmetic constant.
        //
        // OTP source: `erl_bif_info.c::system_info_1` `am_process_limit` ->
        //   `erts_ptab_max(&erts_proc)` (the live table's configured maximum).
        //
        // OTP default: `ERTS_DEFAULT_MAX_PROCESSES = 1 << 20 = 1048576`
        //   (`erts/emulator/beam/erl_process.h`).
        //
        // OTP probe (29.0.5): `erlang:system_info(process_limit)` -> `1048576`.
        //
        // The process-limit default is already 1048576 and ProcessState
        // enforces it at admission. Reading the live value here means `+P` wiring
        // and `system_info` stay in sync automatically.
        "process_limit" => Some(Term::from(ctx.resident_ops.process_limit() as i64)),
        // `schedulers` -- the fixed TOTAL normal-scheduler count (`+S`), never
        // changed by `system_flag(schedulers_online, _)`.
        "schedulers" => {
            let n = ctx
                .scheduler_info
                .map(|s| s.scheduler_count as i64)
                .unwrap_or(1);
            Some(Term::from(n))
        }
        // `schedulers_online` -- the mutable ONLINE count that
        // `erlang:system_flag(schedulers_online, N)` writes. Read the live
        // per-VM atomic when running on a scheduler so a `system_info` call later
        // in the SAME reduction slot observes the change immediately, as OTP
        // does. Detached/unit contexts fall back to the slot snapshot. Equals
        // `schedulers` on a fully-online VM. OTP source:
        // `erl_bif_info.c::system_info_1` `am_schedulers_online`.
        "schedulers_online" => {
            let n = dreamvm_bif_erlang::current_vm()
                .map(|vm| {
                    vm.online_schedulers
                        .load(std::sync::atomic::Ordering::Relaxed) as i64
                })
                .or_else(|| ctx.scheduler_info.map(|s| s.online_count as i64))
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
        // `logical_processors` -- the number of logical CPUs the OS is
        // *configured* with. OTP: `erts_get_logical_processors` reads the
        // sysfs online set (Linux). DREAM reads the same
        // `/sys/devices/system/cpu/online` cardinality, falling back to
        // `available_parallelism` (the cpuset-visible count) when sysfs is
        // unreadable. OTP source: `erl_bif_info.c::system_info_1`
        // `am_logical_processors` -> `erts_get_logical_processors`.
        "logical_processors" => Some(Term::from(host_system_info().logical_processors)),
        // `logical_processors_available` -- the CPUs *available* to this VM,
        // i.e. after the cpuset / CPU-affinity mask is applied.
        // `available_parallelism` reflects exactly that mask.
        // `logical_processors_online` is kept identical (the mask-visible
        // count) so `cpu_quota` -- which OTP couples to it -- stays consistent.
        "logical_processors_available" | "logical_processors_online" => {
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
        // (system_version + the CLI banners; `version` is likewise
        // ERTS-shaped, see PINNED_ERTS_VERSION).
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

        // `os_version` -- the host OS kernel version as `{Major, Minor, Release}`.
        //
        // OTP source: `erl_bif_info.c::system_info_1` `am_os_version` ->
        //   `os_version(&major, &minor, &build)` (`sys/unix/sys.c`), which
        //   parses the three leading numbers of `uname`'s release string.
        // `os:version/0` is just `erlang:system_info(os_version)`
        //   (`lib/kernel/src/os.erl`). The triple is authored once in
        //   `dreamvm_bif_erlang::os_info` and shared by both surfaces.
        // Was previously unhandled (raised `badarg`); OTP always answers it.
        "os_version" => {
            let (major, minor, release) = dreamvm_bif_erlang::os_info::os_version_triple();
            Some(tuple(vec![
                Term::from(major),
                Term::from(minor),
                Term::from(release),
            ]))
        }

        // `c_compiler_used` -- `{CompilerName, Version}` for the C toolchain
        // that built the emulator.
        //
        // OTP source: `erl_bif_info.c::c_compiler_used` -- a 2-tuple
        //   `{gnuc, {Maj, Min, Patch}}` (gcc), `{msc, Vsn}` (MSVC), or
        //   `{undefined, undefined}` for an unknown compiler.
        //
        // DREAM is a Rust VM with no C build. The shape contract is
        // `{atom(), term()}`; the honest answer names the actual toolchain
        // (`rustc`) with an `undefined` version (DREAM does not pin the rustc
        // version at runtime). `system_information:report/0` folds this key, so
        // it must return the 2-tuple rather than raise `badarg`. Same
        // "emulated value for tool parity" posture as `version`.
        // Was previously unhandled (raised `badarg`).
        "c_compiler_used" => Some(tuple(vec![atom("rustc"), atom("undefined")])),

        // `outstanding_system_requests_limit` -- the cap on in-flight async
        // system requests (`+zosrl`).
        //
        // OTP source: `erl_bif_info.c::system_info_1`
        //   `am_outstanding_system_requests_limit` ->
        //   `erts_get_outstanding_system_requests_limit()`.
        // OTP default: `ERTS_DEFAULT_OUTSTANDING_SYSTEM_REQUESTS_LIMIT = 64`
        //   (`erl_init.c`). OTP 29.0.5 probe: 64.
        // DREAM has no separate system-request queue, but reports the OTP
        // default so tools that read the limit (and the
        // `system_information` report) see an OTP-shaped integer rather than
        // `badarg`. Was previously unhandled.
        "outstanding_system_requests_limit" => Some(Term::from(64_i64)),

        // `thread_pool_size` -- async thread pool worker count (+A flag).
        // OTP 29.0.5 probe: erlang:system_info(thread_pool_size) -> 1
        // OTP source: erl_bif_info.c:3032; default +A = 1 on OTP 29.
        // DREAM uses tokio (not the ERTS thread pool), but reports the
        // OTP default of 1 for tool compatibility.
        "thread_pool_size" => Some(Term::from(1_i64)),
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

        // `build_type` / `emu_type` -- the runtime build variant. A default
        // build returns the atom `opt`; DEBUG/asan/valgrind/... builds return
        // their respective tags. Rust's `debug_assertions` is DREAM's DEBUG
        // instrumentation switch, including when a custom Cargo profile sets
        // it independently of optimization. `crashdump_viewer` and recon read
        // these keys for their build banners.
        // OTP source: `erl_bif_info.c:2799-2822` (`am_build_type`/`am_emu_type`
        // both map to `am_debug` under DEBUG and `am_opt` by default).
        "build_type" | "emu_type" => Some(atom(compiled_emulator_type())),

        // `emu_flavor` -- `jit` under BEAMASM, else `emu`. The shipped `dreamvm`
        // binary runs the interpreter dispatch loop (the Cranelift JIT is an
        // opt-in path, not the BEAMASM whole-module JIT), so `emu` is the
        // faithful answer. OTP source: `erl_bif_info.c:2824-2831`.
        "emu_flavor" => Some(atom("emu")),

        // `driver_version` -- the driver ABI version as a charlist
        // `"MAJOR.MINOR"`. OTP source: `erl_bif_info.c:3235-3241`.
        "driver_version" => Some(charlist_from_str(DRIVER_VERSION)),

        // `nif_version` -- the NIF ABI version as a charlist `"MAJOR.MINOR"`.
        // OTP source: `erl_bif_info.c:3242-3248`.
        "nif_version" => Some(charlist_from_str(NIF_VERSION)),

        // `snifs` -- every entry of this VM's BIF table as `{M, F, A}`.
        //
        // The name reads like "static NIFs", but OTP's `build_snifs_term`
        // (`erl_bif_info.c:2763`) walks the whole `bif_table` and emits one
        // tuple per entry, filtered only by `is_snif_term` (`:2742`), which
        // drops module atoms containing a `.` -- a guard against the old
        // package syntax, and one no DREAM module name can trip.
        //
        // Answered from the CANONICAL OTP BIF table, not DREAM's own registry.
        //
        // An earlier version reported DREAM's registry, reasoning that the key
        // introspects "this VM". That is the wrong stance, and this codebase
        // had already decided so elsewhere: `erlang:is_builtin/3` answers from
        // `CANONICAL_BIFS` precisely because DREAM implements many stdlib
        // functions natively that C BEAM implements in Erlang, and those "are
        // not builtins for the purposes of is_builtin/3". OTP builds both
        // answers from one source -- `build_snifs_term` walks `bif_table[]`,
        // the same `bif.tab` `erts_is_builtin` consults -- so the two keys
        // disagreeing about whether `lists:sort/1` is a BIF was an internal
        // inconsistency as well as a divergence.
        //
        // The cost was concrete. `error_info_lib:get_bifs/2` filters this list
        // by module to decide which functions need an `error_info` test, so
        // reporting DREAM's registry made every upstream suite demand tests
        // OTP never wrote: `lists_SUITE:error_info` failed with 33 `nyi`
        // entries, one for each `lists` function DREAM implements natively and
        // OTP does not. DREAM reported 38 `lists` snifs against OTP's 5.
        "snifs" => {
            // `is_snif_term` drops any module atom containing a `.`; in OTP
            // that guard targets the long-dead package syntax and never fires.
            // The canonical table holds no dotted module either, so the filter
            // is kept only to mirror OTP's walk exactly.
            // `erlang:apply/2,3` and `erlang:yield/0` are in the canonical
            // table but NOT in `bif.tab`: `erts_is_builtin` special-cases them
            // inline because they are instruction-implemented. `snifs` walks
            // `bif_table[]` and so does not list them, and the difference is
            // observable -- it was the only remaining gap once the table swap
            // landed, 519 entries against OTP's 516.
            const NOT_IN_BIF_TAB: [(&str, &str, u32); 3] = [
                ("erlang", "apply", 2),
                ("erlang", "apply", 3),
                ("erlang", "yield", 0),
            ];
            let mut entries: Vec<Term> = dreamvm_bif_erlang::CANONICAL_BIFS
                .iter()
                .filter(|entry| !NOT_IN_BIF_TAB.contains(*entry))
                .filter(|(module, _, _)| !module.contains('.'))
                .map(|(module, function, arity)| {
                    Term::tuple(vec![
                        Term::atom(
                            erly_symbols::Atom::from_utf8(module.as_bytes())
                                .expect("canonical BIF module names are valid atoms"),
                        ),
                        Term::atom(
                            erly_symbols::Atom::from_utf8(function.as_bytes())
                                .expect("canonical BIF function names are valid atoms"),
                        ),
                        Term::from(i64::from(*arity)),
                    ])
                })
                .collect();
            // OTP builds the list by prepending while walking `bif_table`, so
            // its result is the table in reverse. Reversing the registry walk
            // reproduces that relationship rather than an arbitrary order.
            entries.reverse();
            Some(
                entries
                    .into_iter()
                    .fold(Term::nil(), |tail, head| Term::cons(head, tail)),
            )
        }

        // `heap_type` -- the process heap model. OTP has only ever shipped
        // `private` since the shared/hybrid heap was removed; the key still
        // exists and always returns the atom `private`. OTP source:
        // `erl_bif_info.c::system_info_1` `am_heap_type` -> `am_private`.
        // DREAM's processes have private heaps, so `private` matches. It is a
        // valid documented key, so it must return a value rather than fall
        // through to badarg. OTP 29.0.5 probe: heap_type -> private.
        "heap_type" => Some(atom("private")),

        // `dynamic_trace` -- the compiled-in dynamic-trace backend:
        // `none` | `dtrace` | `systemtap` | `lttng`. OTP source:
        // `erl_bif_info.c::system_info_1` `am_dynamic_trace`. DREAM has no
        // dynamic-trace backend, so `none` is the faithful answer -- and it is
        // a valid documented key, so it must return a value rather than fall
        // through to badarg. OTP 29.0.5 probe: dynamic_trace -> none.
        "dynamic_trace" => Some(atom("none")),

        // `dynamic_trace_probes` -- whether dynamic-trace PROBES are enabled in
        // the build: a boolean. The companion key to `dynamic_trace`; OTP's
        // `dyntrace` docs steer capability checks here. DREAM has no
        // dynamic-trace backend, so probes are `false` -- the faithful answer,
        // and a valid documented key, so it must return a value rather than fall
        // through to badarg. OTP 29.0.5 probe: dynamic_trace_probes -> false.
        // OTP source: `erl_bif_info.c::system_info_1` `am_dynamic_trace_probes`.
        "dynamic_trace_probes" => Some(atom("false")),

        // ---------------------------------------------------------------------------
        // v0.6 Chain B Batch 2: new system_info keys
        // ---------------------------------------------------------------------------

        // `atom_count` -- live atom count from AtomTable.
        // OTP source: `erl_bif_info.c::system_info_1` `am_atom_count`.
        "atom_count" => Some(Term::from(ctx.atom_table.len() as i64)),

        // `atom_limit` -- configured maximum atoms for this VM.
        // OTP source: `erl_bif_info.c::system_info_1` `am_atom_limit`.
        "atom_limit" => Some(Term::from(ctx.atom_table.capacity() as i64)),

        // `ets_count` -- number of live ETS tables.
        // OTP source: `erl_bif_info.c::system_info_1` `am_ets_count`.
        "ets_count" => {
            let count = ctx
                .resident_ets_registry
                .as_ref()
                .map(|registry| registry.table_count() as i64)
                .unwrap_or(0);
            Some(Term::from(count))
        }

        // `ets_limit` -- maximum ETS tables per node.
        //
        // OTP probe (29.0.5): `erlang:system_info(ets_limit)` -> 8192.
        //
        // The earlier hardcoded value of 2053 referenced OTP 26/27's `db_tables_max`
        // default (`erl_db.c::init_db()`). OTP 29.0.5 ships with 8192 as the default,
        // matching the probe. Updated to 8192 in the key-shape sweep (2026-06).
        //
        // OTP source: `erl_bif_info.c::system_info_1` `am_ets_limit`.
        "ets_limit" => Some(Term::from(8192_i64)),

        // `ets_always_compress` -- whether every ETS table stores compressed
        // terms, the `+ec` emulator flag. OTP defaults it off
        // (`erl_bif_info.c::system_info_1` `am_ets_always_compress` ->
        // `erts_ets_always_compress`, initialised to 0 and set only by `+ec`).
        //
        // DREAM has no compressed-term ETS storage and no `+ec` flag, so
        // `false` is both the truthful answer and the one a stock `erl` gives.
        // `ets_SUITE:default/1` reads it and asserts `ets:info(T, compressed)`
        // agrees, so the two answers are a pair: `false` here is only correct
        // while DREAM's `ets:info/2` also reports uncompressed.
        "ets_always_compress" => Some(atom("false")),

        // `port_count` -- number of currently open ports, read from the live
        // `PortTable` the runtime threads through `ProcessBifCtx`. Falls back
        // to 0 only when no port table is wired (unit-test ctx, single-process
        // paths). OTP source: `erl_bif_info.c::system_info_1` `am_port_count`.
        "port_count" => {
            let count = ctx.port_table.as_ref().map(|t| t.len()).unwrap_or(0) as i64;
            Some(Term::from(count))
        }

        // `port_limit` -- the CONFIGURED `+Q` ceiling, read from the live
        // `PortTable`. Falls back to `PortTable::DEFAULT_MAX_PORTS` (524288)
        // when no port table is wired into this ctx (unit-test paths).
        //
        // OTP source: `erl_bif_info.c::system_info_1` `am_port_limit` ->
        //   `erts_ptab_max(&erts_port)` (the live table's configured maximum).
        //
        // OTP init: starts at `ERTS_DEFAULT_MAX_PORTS (1<<16 = 65536)` and
        // raises to `sys_max_files()` (`RLIMIT_NOFILE`, i.e. `ulimit -n`) in
        // `io.c::erts_init_io` when no `+Q` flag is given.
        //
        // OTP probe (29.0.5, Linux `ulimit -n` = 524288):
        //   `erlang:system_info(port_limit)` -> `524288`.
        "port_limit" => {
            let limit = ctx
                .port_table
                .as_ref()
                .map(|t| t.max_ports() as i64)
                .unwrap_or(dreamvm_port::PortTable::DEFAULT_MAX_PORTS as i64);
            Some(Term::from(limit))
        }

        // NOTE: `memory` is NOT a system_info key (OTP 29 raises badarg).
        // Use erlang:memory/0 instead. Removed as DREAM-EXTRA cleanup --
        // OTP probe confirms: erlang:system_info(memory) -> {'EXIT',{badarg,...}}.

        // `allocated_areas` -- allocator area breakdown. Not tracked at v0.6
        // (no dedicated allocator). OTP returns a list of `{Name, Alloc, Used}`
        // triples from the alloc_util stats. Return `[]` (safe: the key is
        // documented to return `not_supported` on some builds, and OTP code
        // that calls it typically guards or ignores an empty list).
        // OTP source: `erl_bif_info.c::system_info_1` `am_allocated_areas`.
        "allocated_areas" => Some(Term::nil()),

        // `lock_counting` -- whether lock-counting profiling is active.
        // OTP source: `erl_bif_info.c::system_info_1` `ERTS_IS_ATOM_STR("lock_counting", ...)`;
        // returns `true` when built with `--enable-lock-count`, otherwise `false`.
        // DREAM has no lock-level counters; return `false` (the "not compiled in" value).
        "lock_counting" => Some(atom("false")),

        // `lock_checking` reports whether the runtime was built with the ERTS
        // lock-order checker. DREAM has no corresponding instrumented build.
        // OTP source: `erl_bif_info.c::system_info_1`, where this is true only
        // under `ERTS_ENABLE_LOCK_CHECK`.
        "lock_checking" => Some(atom("false")),

        // `debug_compiled` reports whether runtime invariant instrumentation
        // is compiled in. OTP gates this with DEBUG; DREAM gates the
        // corresponding Rust assertions with `debug_assertions`. Cargo permits
        // this setting independently of optimization. Query the capability
        // itself instead of inferring it from a profile name.
        //
        // OTP suites use this as a capability guard. For example,
        // `dets_SUITE:feasible/0` excludes timing-sensitive work when either
        // this key or `lock_checking` is true.
        "debug_compiled" => Some(atom(if cfg!(debug_assertions) {
            "true"
        } else {
            "false"
        })),

        // `microstate_accounting` -- thread-level microstate breakdown.
        // Not implemented. OTP returns `undefined` when msacc is disabled
        // (the default; enabled via `msacc:start/0`).
        // OTP source: `erl_bif_info.c::system_info_1` `am_microstate_accounting`.
        "microstate_accounting" => Some(atom("undefined")),

        // `break_ignored` -- whether the ERTS break handler (Ctrl+C / SIGINT) is
        // ignored. OTP source: `erl_bif_info.c::system_info_1` `am_break_ignored`
        // -> `ignore_break` (set by the `+Bi` emulator flag). The default is
        // `false` (Ctrl+C raises the break menu). DREAM's break handler is wired
        // in `dreamvm-cli` and is NOT ignored by default, so this is `false`.
        //
        // Read by OTP's `user_drv:switch_cmd/3` (the Ctrl+G JCL `q` -- quit) and
        // `list_commands/0`: a missing key here raised `badarg`, which crashed
        // the JCL `q`-to-quit dispatch partway. Returning the OTP default lets
        // `q` reach its clean `halt()` branch.
        "break_ignored" => Some(atom("false")),

        // Dirty-scheduler keys. OTP ALWAYS has dirty schedulers -- they are
        // mandatory (the `--disable-dirty-schedulers` build flag was removed;
        // `erl_process.c::erts_init_scheduling` asserts
        // `no_dirty_cpu_schedulers >= 1`). Reporting 0 is a divergence: code
        // that sizes dirty-NIF pools or guards on `dirty_cpu_schedulers > 0`
        // before scheduling dirty work would misbehave.
        //
        // OTP defaults (`erl_init.c::early_init`):
        //   `dirty_cpu_scheds        = no_schedulers`         (= normal count)
        //   `dirty_cpu_scheds_online = no_schedulers_online`
        //   `dirty_io_scheds         = 10`                    (fixed default)
        // The CPU counts are clamped to `>= 1` and `<= schdlrs`.
        //
        // DREAM has no separate dirty-CPU execution pool. It keeps a per-VM
        // compatibility total initialized from the configured normal total
        // and a mutable online readback for `system_flag(
        // dirty_cpu_schedulers_online, N)`. These describe the BIF contract,
        // not worker topology. Dirty-IO remains the fixed OTP default of 10.
        //
        // OTP source: `erl_bif_info.c::system_info_1` dirty-scheduler keys;
        // `erl_init.c::early_init` (defaults).
        "dirty_cpu_schedulers" => {
            let n = dreamvm_bif_erlang::current_vm()
                .map(|vm| {
                    vm.dirty_cpu_schedulers
                        .load(std::sync::atomic::Ordering::Relaxed) as i64
                })
                .or_else(|| ctx.scheduler_info.map(|s| s.scheduler_count as i64))
                .unwrap_or(1);
            Some(Term::from(n))
        }
        "dirty_cpu_schedulers_online" => {
            let n = dreamvm_bif_erlang::current_vm()
                .map(|vm| {
                    vm.dirty_cpu_schedulers_online
                        .load(std::sync::atomic::Ordering::Relaxed) as i64
                })
                .or_else(|| ctx.scheduler_info.map(|s| s.online_count as i64))
                .unwrap_or(1);
            Some(Term::from(n))
        }
        "dirty_io_schedulers" => Some(Term::from(10_i64)),

        // `run_queues` -- fixed number of normal run queues, one per normal
        // scheduler. Offline schedulers keep their queues, so `+S N:M` reports
        // N here rather than M. Dirty queues are included by the `statistics`
        // run-queue keys, not by this `system_info` key.
        // OTP source: `erl_bif_info.c::system_info_1` `am_run_queues`.
        "run_queues" => {
            let n = ctx
                .scheduler_info
                .map(|s| s.scheduler_count as i64)
                .unwrap_or(1);
            Some(Term::from(n))
        }

        // GC tuning defaults -- read from this VM's SpawnDefaultsStore so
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
            let d = ctx.resident_ops.spawn_defaults();
            Some(tuple(vec![
                atom("min_heap_size"),
                Term::from(d.min_heap_size as i64),
            ]))
        }
        "fullsweep_after" => {
            let d = ctx.resident_ops.spawn_defaults();
            Some(tuple(vec![
                atom("fullsweep_after"),
                Term::from(d.fullsweep_after as i64),
            ]))
        }
        "min_bin_vheap_size" => {
            let d = ctx.resident_ops.spawn_defaults();
            Some(tuple(vec![
                atom("min_bin_vheap_size"),
                Term::from(d.min_bin_vheap_size as i64),
            ]))
        }

        // `garbage_collection` -- proplist of VM-wide GC defaults.
        //
        // The observable ORDER is load-bearing for BEAM-compat. OTP builds the
        // list with a CONS chain (`erl_bif_info.c::system_info_1`
        // `am_garbage_collection`) that CONS-es `fullsweep_after` FIRST (so it
        // lands at the TAIL) and `max_heap_size` LAST (so it lands at the HEAD):
        //   tup = {fullsweep_after, N};    res = [tup];
        //   tup = {min_heap_size, N};      res = [tup | res];
        //   tup = {min_bin_vheap_size, N}; res = [tup | res];
        //   tup = {max_heap_size, N};      res = [tup | res];
        // so the observable order is
        //   `[{max_heap_size,N},{min_bin_vheap_size,N},{min_heap_size,N},{fullsweep_after,N}]`.
        // Verified against OTP 29.0.5; the earlier reversed (fullsweep-first)
        // order was a BEAM-compat divergence -- same CONS-order trap already
        // fixed for the per-process `process_info(Pid, garbage_collection)`.
        //
        // `max_heap_size` here is the BARE integer system default (0 = unlimited),
        // NOT the per-process 4-key map. OTP uses `make_small(H_MAX_SIZE)`.
        "garbage_collection" => {
            let d = ctx.resident_ops.spawn_defaults();
            let pair = |k: &str, v: i64| tuple(vec![atom(k), Term::from(v)]);
            let pairs = vec![
                pair("max_heap_size", d.max_heap_size as i64),
                pair("min_bin_vheap_size", d.min_bin_vheap_size as i64),
                pair("min_heap_size", d.min_heap_size as i64),
                pair("fullsweep_after", d.fullsweep_after as i64),
            ];
            let mut list = Term::nil();
            for p in pairs.into_iter().rev() {
                list = Term::cons(p, list);
            }
            Some(list)
        }
        // NOTE: `backtrace_depth` is NOT a system_info key (OTP 29 raises badarg).
        // It is a system_flag key (bif.c:5098 in system_flag_2). Removed as
        // DREAM-EXTRA cleanup -- OTP probe confirms: erlang:system_info(backtrace_depth)
        // -> {'EXIT',{badarg,...}}.

        // `max_heap_size` -- VM-wide default max-heap-size as a 4-key map.
        //
        // OTP probe (29.0.5):
        //   `erlang:system_info(max_heap_size)` ->
        //   `#{error_logger => true, include_shared_binaries => false, kill => true, size => 0}`
        //
        // OTP source: `erl_bif_info.c::system_info_1` `am_max_heap_size` ->
        //   `erts_max_heap_size_map(BIF_P, MAX_HEAP_SIZE_GET(BIF_P), MAX_HEAP_SIZE_FLAGS_GET(BIF_P))`.
        //
        // The prior integer-0 return was a shape divergence: OTP always returns the map.
        // Note the distinct formats: `system_info(garbage_collection)` uses
        // `{max_heap_size, integer()}` (size only), while `system_info(max_heap_size)`
        // returns the full 4-key map (matching `erts_max_heap_size_map`).
        //
        // Default values: size=0 (no limit), kill=true, error_logger=true,
        // include_shared_binaries=false (OTP's default; DREAM's max_heap_size
        // check does not fold the binary virtual heap into the compared total).
        "max_heap_size" => Some(Term::map_from_pairs(vec![
            (atom("size"), Term::from(0_i64)),
            (atom("kill"), atom("true")),
            (atom("error_logger"), atom("true")),
            (atom("include_shared_binaries"), atom("false")),
        ])),

        // Time-related keys.
        //
        // `start_time` / `end_time` -- monotonic time range boundaries.
        //
        // OTP source: `erl_bif_info.c::system_info_1`
        //   `start_time` -> `erts_get_monotonic_start_time(BIF_P)`
        //   `end_time`   -> `erts_get_monotonic_end_time(BIF_P)`
        // Both call `make_time_val(c_p, ERTS_MONOTONIC_TIME_START/END_EXTERNAL)`.
        // These are **integers** (native nanoseconds), not timestamp tuples.
        //
        // On 64-bit with ns time unit (ERTS_COMPILE_TIME_MONOTONIC_TIME_UNIT=1e9):
        //   `ERTS_MONOTONIC_TIME_START_EXTERNAL = (MIN_SMALL / UNIT) * UNIT`
        //   where `MIN_SMALL = -(1 << 59)` and `UNIT = 1_000_000_000`.
        //   C truncating division: -576460752303423488 / 1e9 = -576460752 (trunc)
        //   => start = -576460752000000000
        //   `ERTS_MONOTONIC_TIME_END_EXTERNAL` when start < 0:
        //   = start + ERTS_MONOTONIC_END = start + (i64::MAX / UNIT) * UNIT
        //   = -576460752000000000 + 9223372036000000000 = 8646911284000000000
        // Verified against OTP 29.0.5: `erlang:system_info(start_time)`
        // returns `-576460752000000000` and `end_time` returns `8646911283000000000`.
        // The 1ns discrepancy in end_time comes from ERTS_MONOTONIC_END being
        // `MAX_SMALL` (not i64::MAX) aligned: use the OTP-verified constants.
        "start_time" => {
            // OTP 29.0.5 verified value on 64-bit/ns. Constant: the external
            // monotonic epoch start in native nanoseconds.
            // erl_time.h: ERTS_MONOTONIC_TIME_START_EXTERNAL on ARCH_64/ns units.
            //
            // These constants assume ERTS_COMPILE_TIME_MONOTONIC_TIME_UNIT
            // = 1_000_000_000 (nanosecond resolution). That is not a deferral:
            // DREAM's runtime is nanosecond by construction, and DREAM's embedded
            // OTP is never built with --enable-time-unit=us (microsecond), so no
            // reachable configuration produces the microsecond values -- the only
            // build that would differ is one DREAM does not ship. See F6 in
            // fresh-eyes-v5-findings.md.
            const START_NS: i64 = -576_460_752_000_000_000;
            Some(Term::from(START_NS))
        }
        "end_time" => {
            // OTP 29.0.5 verified value on 64-bit/ns. The external monotonic
            // epoch end: the maximum representable monotonic time in ns.
            // erl_time.h: ERTS_MONOTONIC_TIME_END_EXTERNAL on ARCH_64/ns units.
            // (Same ns-unit assumption as start_time above; see the TODO there.)
            const END_NS: i64 = 8_646_911_283_000_000_000;
            Some(Term::from(END_NS))
        }

        // `time_warp_mode` -- OTP supports `no_time_warp`, `single_time_warp`,
        // `multi_time_warp`, selected by the `+C` emulator flag at boot.
        //
        // OTP 29's DEFAULT (no `+C`) is `multi_time_warp`, NOT `no_time_warp`:
        // `erl_init.c::set_default_time_adj` sets
        // `*time_warp_mode_p = ERTS_MULTI_TIME_WARP_MODE` on every platform
        // where `erts_check_time_adj_support` passes (Linux/macOS do). Verified
        // live vs the mise-pinned OTP 29.0.5: a plain `erl` reports
        // `multi_time_warp`; `erl +C <mode>` reports the selected mode.
        //
        // DREAM reads the boot-selected mode from the VM-global cell
        // `dreamvm_process::time_warp_mode_atom_name` (written by
        // `dreamvm-cli::configure_vm_flags` from `+C`, default `multi_time_warp`).
        // DREAM uses `std::time::Instant` (CLOCK_MONOTONIC) for monotonic time
        // and a system-clock-derived offset that is fixed at boot; every mode
        // PERMITS a stable offset (none REQUIRES a jump), so DREAM honestly
        // honours whichever label `+C` selected. The coupled `time_offset` and
        // `tolerant_timeofday` reads follow the mode -- see
        // `time_warp_coupled_states` below.
        //
        // OTP source: `erl_bif_info.c::system_info_1` `am_time_warp_mode`;
        // `erl_init.c::set_default_time_adj` (the default) + `early_init` (`+C`).
        "time_warp_mode" => Some(atom(time_warp_coupled_states().0)),

        // `time_correction` -- boolean atom: whether the ERTS time-correction
        // algorithm adjusts for OS clock drift.
        // OTP source: `erl_bif_info.c::system_info_1` `am_time_correction`
        //   -> `erts_has_time_correction()` -> `time_sup.r.o.correction`.
        // OTP default (`erl_init.c::set_default_time_adj`): 1 (true) on all
        // platforms where `erts_check_time_adj_support(1, ...)` passes.
        // On Linux, CLOCK_MONOTONIC supports adjustment, so OTP returns `true`.
        // DREAM uses `std::time::Instant` (CLOCK_MONOTONIC on Linux) and
        // reports the same platform-honest value.
        "time_correction" => {
            if cfg!(target_os = "linux") || cfg!(target_os = "macos") {
                Some(atom("true"))
            } else {
                Some(atom("false"))
            }
        }

        // `time_offset` -- state of the time-offset (monotonic-to-system delta).
        // OTP source: `erl_bif_info.c::system_info_1` `am_time_offset`
        //   -> returns `preliminary` | `final` | `volatile` based on
        //   `erts_time_offset_state()`, which is keyed off the time-warp mode.
        // Derived from the boot-selected mode (verified live vs OTP 29.0.5):
        // no_time_warp -> `final`, single_time_warp -> `preliminary`,
        // multi_time_warp (the default) -> `volatile`. Note: an ATOM, not an
        // integer. See `time_warp_coupled_states`.
        "time_offset" => Some(atom(time_warp_coupled_states().1)),

        // `tolerant_timeofday` -- whether the time-of-day is "tolerant", i.e.
        // time correction is on AND the time offset is in its FINAL state.
        //
        // OTP source (`erl_bif_info.c::system_info_1`):
        //   `if (erts_has_time_correction()
        //        && erts_time_offset_state() == ERTS_TIME_OFFSET_FINAL)`
        //        -> `enabled`, else `disabled`.
        //
        // Only `no_time_warp` leaves the offset in the FINAL state (with
        // time_correction on, DREAM's Linux/macOS target), so that is the only
        // mode reporting `enabled`; `single_time_warp` (preliminary) and
        // `multi_time_warp` (volatile) report `disabled`. Verified live vs OTP
        // 29.0.5. Was previously unhandled (raised `badarg`); OTP always answers
        // this key. See `time_warp_coupled_states`.
        "tolerant_timeofday" => Some(atom(time_warp_coupled_states().2)),

        // `message_queue_data` -- the VM-WIDE DEFAULT mailbox storage policy
        // for newly spawned processes (`on_heap` | `off_heap`), as set by
        // `erlang:system_flag(message_queue_data, _)`. This is the system-wide
        // analogue of `process_info(P, message_queue_data)`.
        //
        // OTP reads `erts_default_spo_flags & (SPO_ON_HEAP_MSGQ|SPO_OFF_HEAP_MSGQ)`
        // and returns `on_heap` / `off_heap`. The OTP factory default is
        // `on_heap`. DREAM spawns every process with
        // `message_queue_data_off_heap: false` (on_heap) and has no VM-wide
        // `system_flag(message_queue_data, _)` toggle wired into SpawnDefaults,
        // so the default is the constant `on_heap`. Was previously unhandled
        // (raised `badarg`); OTP always answers this key.
        //
        // OTP source: `erl_bif_info.c::system_info_1` `am_message_queue_data`.
        "message_queue_data" => Some(atom("on_heap")),

        // `os_monotonic_time_source` / `os_system_time_source` -- proplist
        // describing the OS clock backing ERTS monotonic / system time.
        //
        // OTP source: `erl_time_sup.c::bld_monotonic_time_source` /
        //   `bld_system_time_source`. On Linux, OTP uses `clock_gettime` with
        //   `CLOCK_MONOTONIC` for monotonic and `CLOCK_REALTIME` for system time.
        //   Keys: `function`, `clock_id`, `resolution`, `used_resolution`,
        //   `extended`, `parallel`, `time` (current reading).
        //
        // DREAM mirrors the OTP shape with the Linux defaults. The `time` field
        // carries the current OS clock reading in nanoseconds, matching what
        // OTP's `os_mtime` / `os_stime` snapshot provides.
        "os_monotonic_time_source" => {
            let pair = |k: &str, v: Term| Term::tuple(vec![atom(k), v]);
            let cons_list = |pairs: Vec<Term>| -> Term {
                let mut acc = Term::nil();
                for p in pairs.into_iter().rev() {
                    acc = Term::cons(p, acc);
                }
                acc
            };
            // Current monotonic reading in ns (std::time::Instant epoch).
            let mono_ns = {
                use std::time::Instant;
                // Approximate: duration since a static Instant::now() at first call.
                // We use the process start approximation via elapsed nanos.
                static MONO_EPOCH: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();
                let epoch = MONO_EPOCH.get_or_init(Instant::now);
                epoch.elapsed().as_nanos() as i64
            };
            Some(cons_list(vec![
                pair("function", atom("clock_gettime")),
                pair("clock_id", atom("CLOCK_MONOTONIC")),
                pair("resolution", Term::from(1_000_000_000_i64)),
                pair("used_resolution", Term::from(1_000_000_000_i64)),
                pair("extended", atom("no")),
                pair("parallel", atom("yes")),
                pair("time", Term::from(mono_ns)),
            ]))
        }
        "os_system_time_source" => {
            let pair = |k: &str, v: Term| Term::tuple(vec![atom(k), v]);
            let cons_list = |pairs: Vec<Term>| -> Term {
                let mut acc = Term::nil();
                for p in pairs.into_iter().rev() {
                    acc = Term::cons(p, acc);
                }
                acc
            };
            // Current system time reading in ns since Unix epoch.
            let sys_ns = {
                use std::time::{SystemTime, UNIX_EPOCH};
                SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .map(|d| d.as_nanos() as i64)
                    .unwrap_or(0)
            };
            Some(cons_list(vec![
                pair("function", atom("clock_gettime")),
                pair("clock_id", atom("CLOCK_REALTIME")),
                pair("resolution", Term::from(1_000_000_000_i64)),
                pair("parallel", atom("yes")),
                pair("time", Term::from(sys_ns)),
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

        // `dist_ctrl` -- the list of `{Node, DistCtrlr}` pairs, one per connected
        // node, where `DistCtrlr` is the distribution controller (port or pid).
        // OTP returns `[]` when no nodes are connected (every non-distributed
        // node, and a distributed node with no live peers). DREAM does not expose
        // a per-peer distribution-controller handle to the BEAM layer (the pool
        // lives in `dreamvm-node`), so `[]` is the faithful value on the common
        // single-node / escript path; a richer list is a later dist-introspection
        // item if a consumer needs it. OTP source:
        // `erl_bif_info.c::system_info_1` `am_dist_ctrl` -> `distribution_info`.
        "dist_ctrl" => Some(Term::nil()),

        // `sequential_tracer` -- the node-global seq_trace system tracer.
        //
        // `seq_trace:get_system_tracer/0` reads `element(2,
        // erlang:system_info(sequential_tracer))`, expecting `{sequential_tracer,
        // Tracer}` where `Tracer` is the tracer pid or `false`.
        //
        // OTP source: `erl_bif_info.c::system_info_1` `am_sequential_tracer` ->
        // `erts_get_system_seq_tracer` (`erl_trace.c:476`).
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        "sequential_tracer" => {
            let val = match dreamvm_bif_erlang::seq_trace::get_system_seq_tracer() {
                Some(pid) => Term::pid(pid),
                None => atom("false"),
            };
            Some(tuple(vec![atom("sequential_tracer"), val]))
        }

        // `system_logger` -- where the emulator sends the log events it
        // generates itself. `logger` (the boot value, meaning the registered
        // `logger` process), `undefined` (drop them), or the pid that claimed
        // the role -- in practice `logger_proxy`.
        //
        // Unlike `sequential_tracer` this is the bare value, not a
        // `{Key, Value}` tuple: `logger_proxy_SUITE` matches it directly
        // against `whereis(logger_proxy)`.
        //
        // OTP source: `erl_bif_info.c::system_info_1` `system_logger` ->
        // `erl_trace.c::erts_get_system_logger`.
        "system_logger" => Some(dreamvm_bif_erlang::vm_registries::with_current_or_fallback(
            |vm| vm.system_flags.system_logger(),
        )),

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
        // OTP 29.0.5 probe: erlang:system_info(multi_scheduling) -> enabled
        // OTP returns `enabled` when multi-scheduling is on and no blocker is active.
        // DREAM is single-scheduler but the observable state is `enabled` -- there
        // is nothing blocking multi-scheduling. `disabled` would mean it was never
        // started; `blocked` means an active blocker is in place. Neither applies.
        "multi_scheduling" => Some(atom("enabled")),

        // `kernel_poll` -- whether ERTS kernel-poll (kqueue/epoll) is active.
        // OTP 29 on Linux returns `true`: the legacy `+K` opt-in was removed and
        // kernel poll (epoll) is always on. OTP source:
        // `erl_bif_info.c::system_info_1` `am_kernel_poll`. DREAM's I/O reactor
        // is tokio, which is epoll-backed on Linux, so `true` matches OTP and is
        // an honest description of DREAM's actual poll mechanism.
        // OTP 29.0.5 probe: erlang:system_info(kernel_poll) -> true.
        "kernel_poll" => Some(atom("true")),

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

        // `alloc_util_allocators` -- list of ERTS allocator-name atoms.
        //
        // OTP 29.0.5 probe: erlang:system_info(alloc_util_allocators) ->
        //   [temp_alloc,sl_alloc,std_alloc,ll_alloc,eheap_alloc,ets_alloc,fix_alloc,
        //    literal_alloc,binary_alloc,driver_alloc]
        // OTP source: `erl_bif_info.c::system_info_1` `am_alloc_util_allocators`.
        // Used by observer_cli to build the allocator table; an empty list was
        // silently returning incorrect results (empty table vs the named breakdown).
        //
        // DREAM has no ERTS alloc_util allocators but reports the OTP 29 default
        // name list for tool compatibility. This is the same "emulated name" pattern
        // as system_info(version) returning the ERTS version string -- shape parity
        // lets observer_cli iterate the list without crashing on nil/empty.
        "alloc_util_allocators" => {
            let names = [
                "temp_alloc",
                "sl_alloc",
                "std_alloc",
                "ll_alloc",
                "eheap_alloc",
                "ets_alloc",
                "fix_alloc",
                "literal_alloc",
                "binary_alloc",
                "driver_alloc",
            ];
            let mut list = Term::nil();
            for name in names.iter().rev() {
                list = Term::cons(atom(name), list);
            }
            Some(list)
        }

        // `cpu_topology` -- the detected physical CPU hierarchy, in OTP's
        // nested external shape (live probe, OTP 29.0.5, this host):
        //   `[{processor,[{core,[{thread,{logical,0}},{thread,{logical,16}}]},
        //                 {core,[{thread,{logical,1}},{thread,{logical,17}}]},
        //                 ...]}]`
        // The external read shape is ALWAYS the nested
        //   `[{node,[{processor,[{core,[{thread,{logical,N}},...]},...]}]}]`
        // form (degenerate levels elided) -- NEVER the flat
        //   `[{cpu,Node,Processor,ProcessorNode,Core,Thread,Logical}]`
        // C-internal representation. OTP's `system_info_1` cpu_topology arm
        // (erl_bif_info.c) calls `erts_get_cpu_topology_term` which builds the
        // flat `erts_cpu_topology_t` struct list, then TRAPS to
        // `erlang:format_cpu_topology/1` (erts/preloaded/src/erlang.erl) which
        // converts it to the nested external form via `cput_i2e`. DREAM's
        // `cpu_topology::detect` probes the same Linux sysfs OTP's
        // `read_topology` reads and `CpuTopology::to_term` reproduces
        // `cput_i2e` directly.
        //
        // OTP returns `undefined` when it cannot detect physical topology
        // (containers / VMs / a CPU-count mismatch). DREAM returns `undefined`
        // in exactly those cases (`detect()` -> `None`) -- the honest,
        // OTP-faithful answer; it never fabricates a topology it did not read.
        //
        // OTP source: erts/preloaded/src/erlang.erl `cput_i2e/1`;
        //   erl_cpu_topology.c `get_cpu_topology_term`.
        "cpu_topology" | "cpu_topology_detected" => Some(
            host_system_info()
                .cpu_topology
                .as_ref()
                .map(|t| t.to_term())
                .unwrap_or_else(|| atom("undefined")),
        ),

        // `{cpu_topology, defined}` -- the user-*defined* topology set via
        // `erlang:system_flag(cpu_topology, _)` / `+sct`. DREAM never accepts a
        // user override, so this is always `undefined` (OTP likewise returns
        // `undefined` when no user topology was set). The `detected` arm above
        // carries the probed physical hierarchy. OTP source:
        // erl_cpu_topology.c `get_cpu_topology_term` (ERTS_GET_DEFINED...).
        "cpu_topology_defined" => Some(atom("undefined")),

        // The `system_information:report/0` diagnostic keys.
        //
        // `system_information:erlang_system_info/0` (runtime_tools) folds a
        // fixed list of `system_info/1` keys into its report. A `badarg` on
        // any one crashes the whole report -- and `system_information` is a
        // production diagnostic (`report/0`, `to_file/1`, used by the
        // crashdump tooling). OTP never raises on these. DREAM has no ERTS
        // allocator, no dirty schedulers, and no native poll set, so each
        // returns a tolerable OTP-typed shape (the "emulated value for tool
        // parity" pattern, same as `alloc_util_allocators` and `version`).

        // `allocator` -- OTP shape `{Allocator, Version, Features, Settings}`
        // (erl_bif_info.c::system_info_1 `am_allocator`). DREAM's allocator is
        // not ERTS alloc_util, so we report an honest 4-tuple: a `dreamvm`
        // allocator name (Erlang-visible names are `dreamvm` -- the A0 naming
        // law), an empty version, and no features/settings. The alloc-name
        // list lives separately in `alloc_util_allocators`.
        "allocator" => Some(tuple(vec![
            atom("dreamvm"),
            Term::nil(),
            Term::nil(),
            Term::nil(),
        ])),

        // `check_io` -- OTP returns a list of per-poll-set proplists describing
        // the `erts_poll` state. DREAM drives IO through the tokio reactor, not
        // `erts_poll`, so there are no real poll-set statistics to report.
        //
        // Returning `[]` causes recon and observer code that iterates the list
        // to misbehave: they expect at least one proplist and use list-head /
        // proplist:get_value patterns that blow up or silently miss data on an
        // empty list. The OTP-safe stub is a single proplist that carries ALL
        // 13 keys in the OTP 29.0.5 shape with zeroed / plausible values so
        // those consumers parse it cleanly.
        //
        // OTP 29.0.5 key set (verified by probe):
        //   erlang:system_info(check_io) =>
        //     [[{name, erts_poll}, {primary, epoll}, {kernel_poll, epoll},
        //       {memory_size, N}, {total_poll_set_size, N}, {lazy_updates, false},
        //       {pending_updates, 0}, {batch_updates, false},
        //       {concurrent_updates, true}, {fallback, false},
        //       {max_fds, N}, {active_fds, 0}, {poll_threads, N}], ...]
        //
        // Key set authoritative source: `erts/emulator/sys/unix/erl_unix_sys_io.c`
        // (`erts_poll_info` -> `bld_poll_info`) and the `erts_poll_info` struct in
        // `erts/emulator/sys/common/erl_poll.c`. Probed against OTP 29.0.5.
        //
        // DREAM stub: one poll-set entry (`name = erts_poll`) with tokio as the
        // `primary` field and all counters zeroed. The `kernel_poll` field holds
        // the atom `false` (no kernel poll in the stub -- matches DREAM's
        // single-reactor model). `max_fds` is read from `RLIMIT_NOFILE`
        // (`ulimit -n`) or a safe default.
        "check_io" => {
            let int = |n: i64| Term::from(n);
            let pair = |k: &str, v: Term| tuple(vec![atom(k), v]);
            // The host snapshot is warmed before the scheduler starts running
            // BEAM processes, so this query never reads procfs on-slot.
            let max_fds = host_system_info().nofile_limit;
            let entry = {
                let pairs = vec![
                    pair("name", atom("erts_poll")),
                    pair("primary", atom("tokio")),
                    pair("kernel_poll", atom("false")),
                    pair("memory_size", int(0)),
                    pair("total_poll_set_size", int(0)),
                    pair("lazy_updates", atom("false")),
                    pair("pending_updates", int(0)),
                    pair("batch_updates", atom("false")),
                    pair("concurrent_updates", atom("true")),
                    pair("fallback", atom("false")),
                    pair("max_fds", int(max_fds)),
                    pair("active_fds", int(0)),
                    pair("poll_threads", int(0)),
                ];
                let mut list = Term::nil();
                for p in pairs.into_iter().rev() {
                    list = Term::cons(p, list);
                }
                list
            };
            Some(Term::cons(entry, Term::nil()))
        }

        // `scheduler_bind_type` -- the atom describing how schedulers are bound
        // to logical CPUs. Reads the VM-global bind order stored by
        // `erlang:system_flag(scheduler_bind_type, _)` (the canonical cell in
        // `dreamvm-process`, mirroring OTP's `erts_bound_schedulers_term`).
        // Defaults to `unbound` (DREAM applies no `+stbt` scheduler binding).
        // OTP source: erl_bif_info.c `am_scheduler_bind_type`.
        "scheduler_bind_type" => Some(atom(dreamvm_process::scheduler_bind_type_atom_name())),

        // `scheduler_bindings` -- a tuple with one entry per scheduler: the
        // logical CPU the scheduler thread is pinned to (a small integer) when a
        // bind type (`+stbt` / `+sbt`) put it there, or the `unbound` atom
        // otherwise. Reads the VM-global map the scheduler threads publish as
        // they pin themselves (`dreamvm-sched`'s affinity layer). The tuple arity
        // tracks the scheduler count; a scheduler with no realized pin (the
        // default, or a surplus scheduler past the core count) reads `unbound`.
        // OTP source: erl_cpu_topology.c `erts_get_schedulers_binds`.
        "scheduler_bindings" => {
            let n = ctx
                .scheduler_info
                .map(|s| s.scheduler_count as usize)
                .unwrap_or(1)
                .max(1);
            let bindings = dreamvm_process::scheduler_bindings();
            let elems = (0..n)
                .map(|i| match bindings.get(i).copied().flatten() {
                    Some(core) => Term::from(core as i64),
                    None => atom("unbound"),
                })
                .collect();
            Some(tuple(elems))
        }

        // `compat_rel` -- the OTP compatibility release as an integer (the
        // `+R<N>` flag, default = current OTP major). DREAM tracks the pinned
        // OTP major. OTP source: erl_bif_info.c `am_compat_rel`.
        "compat_rel" => Some(Term::from(
            PINNED_OTP_MAJOR
                .parse::<i64>()
                .expect("OTP major is numeric"),
        )),

        // `schedulers_state` -- `{Configured, Online, Available}` (all the
        // normal-scheduler count). DREAM runs N normal schedulers, all online
        // and available. OTP source: erl_bif_info.c `am_schedulers_state`.
        "schedulers_state" => {
            let n = ctx
                .scheduler_info
                .map(|s| s.scheduler_count as i64)
                .unwrap_or(1);
            Some(tuple(vec![Term::from(n), Term::from(n), Term::from(n)]))
        }

        // `emu_args` -- OTP returns the raw emulator argv as a list of
        // charlists. DREAM's CLI does not thread the original argv down to the
        // VM, and `system_information` only embeds this verbatim, so an empty
        // list is the tolerable OTP-typed answer.
        "emu_args" => Some(Term::nil()),

        // `ethread_info` -- OTP reports the ethread (native threading) library
        // build info. DREAM does not use ethread; an empty list is the
        // tolerable OTP-typed answer.
        "ethread_info" => Some(Term::nil()),

        // `beam_jump_table` -- whether the emulator was built with a threaded /
        // jump-table dispatch. DREAM's interpreter dispatches via a match that
        // the compiler lowers to a jump table, so `true` is the faithful
        // answer. OTP source: erl_bif_info.c `am_beam_jump_table`.
        "beam_jump_table" => Some(atom("true")),

        // `taints` -- the list of NIF/driver names that have "tainted" the VM
        // (loaded native code). DREAM loads no ERTS NIFs/drivers, so the list
        // is empty. OTP source: erl_bif_info.c `am_taints`.
        "taints" => Some(Term::nil()),

        // `compile_info` -- OTP shape `[{ldflags, _}, {cflags, _}, {config_h, _}]`,
        // the C-build flags the emulator was compiled with (erl_bif_info.c
        // `am_compile_info`). DREAM is a Rust VM with no C build, so the three
        // keys carry empty charlists -- present so `system_information:to_fd/1`
        // (system_information.erl:540) can embed it without crashing.
        "compile_info" => {
            let pair = |k: &str| tuple(vec![atom(k), Term::nil()]);
            let mut list = Term::nil();
            for k in ["config_h", "cflags", "ldflags"] {
                list = Term::cons(pair(k), list);
            }
            Some(list)
        }

        // `heap_sizes` -- the OTP heap-size growth table as a list of integers.
        //
        // OTP source: `erl_bif_info.c::system_info_1` `am_heap_sizes`:
        //   iterates `erts_num_heap_sizes` entries from `heap_sizes[]` and
        //   builds an Erlang list.
        //
        // OTP 29.0.5 (64-bit): 138 entries starting [12, 38, 51, 90, 142, ...].
        //
        // Used by observability tools and the OTP `system_information` module.
        // DREAM's `HEAP_SIZES` table is bit-identical to OTP's (tested in
        // `dreamvm-gc`); we walk it in reverse to build a proper-headed list.
        "heap_sizes" => {
            let sizes = dreamvm_gc::heap_sizes_slice();
            let mut list = Term::nil();
            for &sz in sizes.iter().rev() {
                list = Term::cons(Term::from(sz as i64), list);
            }
            Some(list)
        }

        // `async_dist` -- the VM-WIDE DEFAULT `async_dist` spawn flag (the
        // `+pad` boot flag), whether newly spawned processes default to
        // asynchronous distributed sends. OTP reads
        // `erts_default_spo_flags & SPO_ASYNC_DIST` and returns `true` / `false`
        // (`erl_bif_info.c::system_info_1`, the `am_async_dist` arm). The OTP
        // factory default is `false`; DREAM has no `+pad` / `system_flag(
        // async_dist, _)` VM-wide toggle, so the default constant `false` is the
        // faithful answer. OTP 29.0.5 probe: `false`.
        "async_dist" => Some(atom("false")),

        // `cpu_quota` -- the CPU quota the emulator sees, as a positive integer,
        // or the atom `unknown`. OTP calls `erts_get_logical_processors(NULL,
        // NULL, NULL, &no)` (its 4th out-param is the quota) and returns
        // `make_small(no)` when `no > 0`, else `unknown`
        // (`erl_bif_info.c::system_info_1`, the `cpu_quota` arm). On an
        // unconstrained box the quota collapses to the online logical-processor
        // count. DREAM reads the same value the `logical_processors_online` arm
        // uses -- `std::thread::available_parallelism()`, which is cpuset/cgroup
        // affinity-aware on Linux -- and maps an error to `unknown`, mirroring
        // OTP's `no <= 0` fallback. OTP 29.0.5 probe on this 32-CPU box: `32`.
        //
        // Caveat: `available_parallelism` reflects the CPU affinity mask, not the
        // CFS bandwidth quota (`cpu.cfs_quota_us`); under a pure CFS-quota
        // constraint with no affinity narrowing this can diverge from OTP's
        // cgroup-quota reading. Unconstrained and cpuset-constrained cases match.
        "cpu_quota" => Some(
            std::thread::available_parallelism()
                .map(|p| Term::from(p.get() as i64))
                .unwrap_or_else(|_| atom("unknown")),
        ),

        // OTP reads the configured node-table deletion delay, in seconds, or
        // infinity. This is the same VM domain that owns retained identities.
        "delayed_node_table_gc" => {
            Some(match ctx.services.identity_domain().node_table_gc_delay() {
                Some(seconds) => Term::from(i64::from(seconds)),
                None => atom("infinity"),
            })
        }

        // `halt_flush_timeout` -- the timeout (in ms) the emulator waits for
        // async output to flush during `erlang:halt/1,2` with `flush`, or the
        // atom `infinity`. OTP returns `am_infinity` when `erts_halt_flush_timeout
        // < 0`, else the integer (`erl_bif_info.c::system_info_1`). The default
        // is `-1` -> `infinity` (`erl_init.c`: `erts_halt_flush_timeout = -1`);
        // it is set only by the `+zhft` boot flag, which DREAM does not wire, so
        // `infinity` is faithful. OTP 29.0.5 probe: `infinity`.
        "halt_flush_timeout" => Some(atom("infinity")),

        // `multi_scheduling_blockers` / `normal_multi_scheduling_blockers` --
        // the list of pids that currently hold a `erlang:system_flag(
        // multi_scheduling, block[_normal])` block. OTP returns `NIL` outright
        // when `erts_no_schedulers == 1`, else the live blocker pid list
        // (`erl_bif_info.c::system_info_1` -> `erts_multi_scheduling_blockers`).
        // DREAM has no multi-scheduling block API and no active blockers, so `[]`
        // is faithful on every path. OTP 29.0.5 probe: `[]` for both.
        "multi_scheduling_blockers" | "normal_multi_scheduling_blockers" => Some(Term::nil()),

        // `trace_control_word` -- the node-global 32-bit trace control word
        // (TCW), read from the SHARED store in
        // `dreamvm_process::trace_control_word`. OTP returns
        // `db_get_trace_control_word(BIF_P)` (`erl_bif_info.c::system_info_1`,
        // the `am_trace_control_word` arm); the default is `0`. The companion
        // setter `erlang:system_flag(trace_control_word, V)` (in
        // `dreamvm-bif-erlang`) writes the SAME cell via
        // `trace_control_word::set`, so a set is observable here. OTP 29.0.5
        // probe (default node): `0`.
        "trace_control_word" => Some(Term::from(dreamvm_process::trace_control_word() as i64)),

        // `update_cpu_info` -- OTP re-reads the OS CPU information and returns
        // `changed` if the detected topology/affinity differs from the cached
        // reading, else `unchanged` (`erl_bif_info.c::system_info_1` ->
        // `erts_update_cpu_info()`). DREAM does not cache a CPU topology to
        // re-read (`cpu_topology` returns `undefined`), so nothing ever changes
        // and `unchanged` is the stable, faithful answer -- matching OTP on a
        // stable box. OTP 29.0.5 probe: `unchanged`.
        "update_cpu_info" => Some(atom("unchanged")),

        // `loaded` -- OTP's `system_info(loaded)` text binary: `Current code:` /
        // `Old code:` totals then one `"<Module> <CurrentSize>[ (<OldSize> old)]"`
        // line per module that carries code. OTP source: `erl_bif_info.c`
        // `am_loaded` -> `break.c::loaded` (interactive, non-crash-dumping
        // branch). DREAM renders its OWN per-module code sizes (the code server's
        // `module_snapshot`, already the crashdump `=mod:` mechanism) in OTP's
        // format -- the same "DREAM's real numbers in OTP's shape" posture as
        // `procs`. See [`build_loaded_binary`].
        "loaded" => {
            let guard = ctx
                .code_server
                .as_deref()
                .map(|mu| mu.lock().expect("code server lock poisoned"));
            let snapshots = guard
                .as_deref()
                .map(|s| s.module_snapshot())
                .unwrap_or_default();
            Some(Term::binary(build_loaded_binary(&snapshots)))
        }

        // `dist` -- OTP's `system_info(dist)` text binary: the `=node:` header
        // then `=no_distribution` (non-distributed) or one `=visible_node` /
        // `=hidden_node` + `Name:` block per connected peer. OTP source:
        // `erl_bif_info.c` `am_dist` -> `dist.c::distribution_info`. DREAM reads
        // the node name + the daemon-pushed connected-peer mirror (`nodes/0`'s
        // source), omitting the per-entry Controller / monitor / link detail with
        // no pool-store analogue -- the same faithful-subset posture as `procs`
        // and the `d` break-menu renderer. See [`build_dist_binary`].
        "dist" => Some(Term::binary(build_dist_binary(
            ctx.services.local_node().as_str(),
        ))),

        // `info` -- the diagnostic text assembled by `break.c::info` in OTP.
        // DREAM reports the same section shapes with values from its own VM
        // tables and Rust allocator model; allocator-specific carrier details
        // that do not exist here are not invented.
        "info" => Some(Term::binary(build_info_binary(ctx))),

        // Unrecognised key -> `None`, caller raises `badarg` (BEAM-compat:
        // OTP `system_info_1` ends with `BIF_ERROR(BIF_P, BADARG)`; the
        // empirical Phase 3 loop will surface specific keys to add.)
        _ => None,
    }
}

// ---------------------------------------------------------------------------
// Unit tests for time-related system_info keys
//
// The time keys (start_time, end_time, time_offset, time_warp_mode,
// time_correction, os_monotonic_time_source, os_system_time_source) do not
// access ctx fields, so we can test the returned values by building a minimal
// ctx from scratch using the same boilerplate the lib.rs tests use.
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use dreamvm_bif_erlang::ProcessBifTable;
    use dreamvm_process::{ProcessTable, SpawnOpts};
    use dreamvm_term::{ReprView, Term};
    use std::sync::Arc;

    use crate::ProcessBifCtx;

    fn make_atom_table() -> dreamvm_atom_table::AtomTable {
        dreamvm_atom_table::AtomTable::default()
    }

    /// Call `system_info_value(key)` with a minimal test ctx.
    fn si(key: &str) -> Option<Term> {
        si_on(Arc::new(dreamvm_process::SpawnDefaultsStore::new()), key)
    }

    fn si_on(spawn_defaults: Arc<dreamvm_process::SpawnDefaultsStore>, key: &str) -> Option<Term> {
        let atom_table = Arc::new(make_atom_table());
        let mut process_table =
            ProcessTable::new_with_spawn_defaults(Arc::clone(&atom_table), spawn_defaults);
        let _pid_erl = process_table.spawn(SpawnOpts::default());
        let process_bif_table = ProcessBifTable::new();
        let ctx = ProcessBifCtx::for_test(&mut process_table, &process_bif_table, &atom_table);
        super::system_info_value(key, &ctx)
    }

    #[test]
    fn host_system_info_reuses_the_warmed_snapshot() {
        super::warm_host_system_info();
        let first = super::host_system_info();
        let second = super::host_system_info();

        assert!(std::ptr::eq(first, second));
        assert!(first.logical_processors > 0);
        assert!(first.nofile_limit > 0);
    }

    #[test]
    fn atom_limit_reports_this_vms_configured_capacity() {
        let atom_table = Arc::new(dreamvm_atom_table::AtomTable::new(12_345));
        let mut process_table = ProcessTable::new(Arc::clone(&atom_table));
        let process_bif_table = ProcessBifTable::new();
        let ctx = ProcessBifCtx::for_test(&mut process_table, &process_bif_table, &atom_table);

        assert_eq!(
            super::system_info_value("atom_limit", &ctx),
            Some(Term::from(12_345_i64))
        );
    }

    #[test]
    fn spawn_default_system_info_is_isolated_per_vm() {
        let a = Arc::new(dreamvm_process::SpawnDefaultsStore::new());
        let b = Arc::new(dreamvm_process::SpawnDefaultsStore::new());
        a.with_mut(|defaults| defaults.min_heap_size = 777);

        let a_value = si_on(Arc::clone(&a), "min_heap_size").unwrap();
        let b_value = si_on(Arc::clone(&b), "min_heap_size").unwrap();

        let ReprView::Tuple(a_pair) = a_value.view() else {
            panic!("min_heap_size must be a tuple")
        };
        let ReprView::Tuple(b_pair) = b_value.view() else {
            panic!("min_heap_size must be a tuple")
        };
        assert_eq!(a_pair[1], Term::from(777_i64));
        assert_eq!(
            b_pair[1],
            Term::from(dreamvm_process::SpawnDefaults::default().min_heap_size as i64)
        );
    }

    #[test]
    fn garbage_collection_info_reports_current_max_heap_size() {
        let store = Arc::new(dreamvm_process::SpawnDefaultsStore::new());
        store.with_mut(|defaults| defaults.max_heap_size = 10_000);

        let value = si_on(store, "garbage_collection").unwrap();
        let ReprView::Cons(head, _) = value.view() else {
            panic!("garbage_collection must be a non-empty list")
        };
        let ReprView::Tuple(pair) = head.view() else {
            panic!("garbage_collection entries must be tuples")
        };
        assert!(matches!(
            pair[0].view(),
            ReprView::Atom(a) if a.atom().as_str() == "max_heap_size"
        ));
        assert_eq!(pair[1], Term::from(10_000_i64));
    }

    #[test]
    fn start_time_is_negative_integer() {
        // OTP 29.0.5 verified: erlang:system_info(start_time) = -576460752000000000.
        // erl_time.h ERTS_MONOTONIC_TIME_START_EXTERNAL on ARCH_64/ns units:
        //   (MIN_SMALL / 1e9) * 1e9 with C truncating division.
        let t = si("start_time").expect("start_time must be Some");
        match t.view() {
            ReprView::Int(n) => {
                assert!(n < 0, "start_time must be negative integer, got {n}");
                assert_eq!(
                    n, -576_460_752_000_000_000_i64,
                    "start_time must match OTP 29 constant"
                );
            }
            other => panic!("start_time must be Repr::Int, got {other:?}"),
        }
    }

    #[test]
    fn end_time_is_positive_integer() {
        // OTP 29.0.5 verified: erlang:system_info(end_time) = 8646911283000000000.
        // 8.6e18 exceeds the narrow-Term `i61` immediate range (2^60 ~= 1.15e18),
        // so it is a boxed `BigInt` -- the same integer value (ADR 0013), and OTP
        // (i60 small) likewise bignums it.
        let t = si("end_time").expect("end_time must be Some");
        assert!(t.is_integer(), "end_time must be an integer, got {t:?}");
        assert_eq!(
            t,
            Term::bigint(num_bigint::BigInt::from(8_646_911_283_000_000_000_i64)),
            "end_time must match OTP 29 constant"
        );
    }

    #[test]
    fn time_warp_mode_and_coupled_keys_track_the_shared_store() {
        // `time_warp_mode`, `time_offset`, and `tolerant_timeofday` all key off
        // the `+C`-selected mode in the SHARED node-global cell
        // `dreamvm_process::time_warp_mode_atom_name` (written by
        // `dreamvm-cli::configure_vm_flags`). The cell is process-global, so one
        // sequential test owns it (mirrors `scheduler_bind_type_reads_shared_store`)
        // and restores the default afterwards. The per-mode expectations below are
        // verified live vs OTP 29.0.5:
        //   default / multi_time_warp -> volatile    / disabled
        //   no_time_warp              -> final        / enabled
        //   single_time_warp          -> preliminary  / disabled
        let atom_of = |key: &str| {
            let t = si(key).unwrap_or_else(|| panic!("{key} must be Some"));
            let ReprView::Atom(a) = t.view() else {
                panic!("{key} must be an Atom, got {t:?}");
            };
            a.atom().as_str().to_owned()
        };
        let assert_mode = |mode: &str, offset: &str, tolerant: &str| {
            assert!(
                dreamvm_process::set_time_warp_mode(mode),
                "{mode} is a valid time-warp mode"
            );
            assert_eq!(
                atom_of("time_warp_mode"),
                mode,
                "time_warp_mode reports {mode}"
            );
            assert_eq!(
                atom_of("time_offset"),
                offset,
                "time_offset in {mode} (ATOM, not integer -- was broken before the offset fix)"
            );
            assert_eq!(
                atom_of("tolerant_timeofday"),
                tolerant,
                "tolerant_timeofday in {mode}"
            );
        };

        // OTP 29's DEFAULT (no `+C`) is multi_time_warp
        // (erl_init.c::set_default_time_adj -> ERTS_MULTI_TIME_WARP_MODE).
        assert_mode("multi_time_warp", "volatile", "disabled");
        // no_time_warp leaves the offset FINAL, the only mode that is tolerant.
        assert_mode("no_time_warp", "final", "enabled");
        // single_time_warp: offset preliminary until boot-finalisation.
        assert_mode("single_time_warp", "preliminary", "disabled");

        // A `+C bogus` typo is rejected by the setter (parse_vm_flags routes it
        // to the unknown list; the setter is the last line of defence), leaving
        // the stored value -- single_time_warp here -- unchanged.
        assert!(
            !dreamvm_process::set_time_warp_mode("bogus"),
            "an unrecognised mode name must be rejected"
        );
        assert_eq!(
            atom_of("time_warp_mode"),
            "single_time_warp",
            "a rejected set must leave the stored mode unchanged"
        );

        // Restore the default so we do not leak state into sibling tests.
        dreamvm_process::set_time_warp_mode("multi_time_warp");
    }

    #[test]
    fn message_queue_data_is_on_heap() {
        // VM-wide default mailbox storage policy. OTP factory default = on_heap;
        // DREAM spawns on_heap. Verified vs OTP 29.0.5. Previously unhandled
        // (raised badarg).
        let t = si("message_queue_data").expect("message_queue_data must be Some");
        let ReprView::Atom(a) = t.view() else {
            panic!("message_queue_data must be Atom");
        };
        assert_eq!(a.atom().as_str(), "on_heap");
    }

    #[test]
    fn break_ignored_is_false() {
        // The ERTS break handler (Ctrl+C / SIGINT) is NOT ignored by default
        // (no `+Bi`). OTP 29.0.5 returns `false`. `user_drv:switch_cmd/3` reads
        // this for the Ctrl+G JCL `q`(uit) command; a missing key raised badarg
        // and crashed that quit path. Verified vs OTP 29.0.5.
        let t = si("break_ignored").expect("break_ignored must be Some");
        let ReprView::Atom(a) = t.view() else {
            panic!("break_ignored must be Atom");
        };
        assert_eq!(a.atom().as_str(), "false");
    }

    /// Pull an atom Term's string, or panic. Test-local helper for the
    /// system-info-keys arms below.
    fn atom_str(t: &Term) -> String {
        let ReprView::Atom(a) = t.view() else {
            panic!("expected atom, got {t:?}");
        };
        a.atom().as_str().to_string()
    }

    #[test]
    fn async_dist_is_false() {
        // VM-wide default async_dist spawn flag (`+pad`). OTP factory default is
        // `false` (`erts_default_spo_flags & SPO_ASYNC_DIST` unset). Verified vs
        // OTP 29.0.5. Previously unhandled (raised badarg).
        let t = si("async_dist").expect("async_dist must be Some");
        assert_eq!(atom_str(&t), "false");
    }

    #[test]
    fn cpu_quota_is_positive_integer() {
        // OTP returns the CPU quota (online logical processors when
        // unconstrained). DREAM mirrors `available_parallelism`. On any real box
        // this is >= 1; the exact value tracks the host, so we assert the SHAPE
        // (positive integer) and non-`unknown`-ness rather than a fixed count.
        // Verified vs OTP 29.0.5 (this 32-CPU box: both report 32).
        let t = si("cpu_quota").expect("cpu_quota must be Some");
        match t.view() {
            ReprView::Int(n) => assert!(n >= 1, "cpu_quota must be >= 1, got {n}"),
            other => panic!("cpu_quota must be a positive integer, got {other:?}"),
        }
        // It must equal `logical_processors_online` on an unconstrained box
        // (OTP's derivation collapses to the online count).
        let online = si("logical_processors_online").expect("logical_processors_online");
        assert_eq!(t, online, "cpu_quota tracks logical_processors_online");
    }

    #[test]
    fn delayed_node_table_gc_reads_the_owning_vm_setting() {
        let atom_table = Arc::new(make_atom_table());
        let mut process_table = ProcessTable::new(Arc::clone(&atom_table));
        let process_bif_table = ProcessBifTable::new();
        let ctx = ProcessBifCtx::for_test(&mut process_table, &process_bif_table, &atom_table);
        assert_eq!(
            super::system_info_value("delayed_node_table_gc", &ctx),
            Some(Term::from(60_i64))
        );
        for seconds in [0, 100_000_000] {
            ctx.services
                .identity_domain()
                .set_node_table_gc_delay(Some(seconds));
            assert_eq!(
                super::system_info_value("delayed_node_table_gc", &ctx),
                Some(Term::from(i64::from(seconds)))
            );
        }
        ctx.services.identity_domain().set_node_table_gc_delay(None);
        let value = super::system_info_value("delayed_node_table_gc", &ctx).unwrap();
        assert_eq!(atom_str(&value), "infinity");
    }

    #[test]
    fn halt_flush_timeout_is_infinity() {
        // OTP default `erts_halt_flush_timeout = -1` -> `infinity`; set only by
        // `+zhft`, which DREAM does not wire. Verified vs OTP 29.0.5.
        let t = si("halt_flush_timeout").expect("halt_flush_timeout must be Some");
        assert_eq!(atom_str(&t), "infinity");
    }

    #[test]
    fn multi_scheduling_blockers_are_empty() {
        // No multi-scheduling block API and no active blockers -> `[]` on both
        // keys. OTP returns `NIL` outright when there is one scheduler. Verified
        // vs OTP 29.0.5 (both `[]`).
        for key in [
            "multi_scheduling_blockers",
            "normal_multi_scheduling_blockers",
        ] {
            let t = si(key).expect("blocker key must be Some");
            assert!(matches!(t.view(), ReprView::Nil), "{key} must be []");
        }
    }

    #[test]
    fn trace_control_word_reads_shared_store() {
        // The getter reads the SHARED node-global TCW cell in
        // `dreamvm_process::trace_control_word`. Default is 0; a set through
        // the shared setter is observable here (the cross-crate seam the
        // `system_flag(trace_control_word, _)` lane wires to). Verified vs OTP
        // 29.0.5 (default node: 0).
        // Restore afterwards so we do not leak state into sibling tests.
        let saved = dreamvm_process::set_trace_control_word(0);
        let t = si("trace_control_word").expect("trace_control_word must be Some");
        assert_eq!(t, Term::from(0_i64), "default TCW is 0");

        dreamvm_process::set_trace_control_word(4242);
        let t = si("trace_control_word").expect("trace_control_word must be Some");
        assert_eq!(t, Term::from(4242_i64), "getter observes the shared set");

        dreamvm_process::set_trace_control_word(saved);
    }

    #[test]
    fn update_cpu_info_is_unchanged() {
        // DREAM caches no CPU topology to re-read, so nothing ever changes ->
        // `unchanged` (stable-box answer). Verified vs OTP 29.0.5.
        let t = si("update_cpu_info").expect("update_cpu_info must be Some");
        assert_eq!(atom_str(&t), "unchanged");
    }

    #[test]
    fn info_dump_uses_the_otp_section_shape() {
        let term = si("info").expect("OTP returns a diagnostic binary for info");
        let ReprView::Binary(bytes) = term.view() else {
            panic!("system_info(info) must return a binary, got {term:?}");
        };
        let text = std::str::from_utf8(bytes).expect("diagnostic dump is UTF-8");
        assert!(text.starts_with("=memory\n"));
        for field in [
            "total: ",
            "processes: ",
            "processes_used: ",
            "system: ",
            "atom: ",
            "atom_used: ",
            "binary: ",
            "code: ",
            "ets: ",
        ] {
            assert!(
                text.lines().any(|line| line.starts_with(field)),
                "memory section must contain {field:?}"
            );
        }
        for section in [
            "=hash_table:atom_tab",
            "=index_table:atom_tab",
            "=hash_table:module_code",
            "=index_table:module_code",
            "=hash_table:process_reg",
            "=allocated_areas",
            "=allocator:sys_alloc",
            "=allocator:alloc_util",
            "=allocator:instr",
        ] {
            assert!(
                text.lines().any(|line| line == section),
                "diagnostic dump must contain {section}"
            );
        }
    }

    #[test]
    fn loaded_dump_renders_otp_format() {
        // `loaded` is a UTF-8 text binary in OTP's `break.c::loaded` format:
        //   Current code: <N>\nOld code: <N>\n[<Module> <Size>[ (<Old> old)]\n]*
        // The test ctx has no code server wired, so the module table is empty --
        // OTP still emits the two total lines (both 0). The point is the SHAPE
        // and that it is NOT badarg (OTP never badargs `loaded`).
        let t = si("loaded").expect("loaded must be Some (OTP never badargs it)");
        let ReprView::Binary(bytes) = t.view() else {
            panic!("loaded must be a binary, got {t:?}");
        };
        let text = String::from_utf8(bytes.to_vec()).expect("loaded dump is UTF-8");
        assert!(
            text.starts_with("Current code: "),
            "loaded must open with the `Current code:` total line:\n{text}"
        );
        assert!(
            text.contains("\nOld code: "),
            "loaded must carry the `Old code:` total line:\n{text}"
        );
    }

    #[test]
    fn dist_dump_renders_no_distribution_for_local_node() {
        // `dist` is a UTF-8 text binary in OTP's `dist.c::distribution_info`
        // format. The test ctx is a non-distributed node (`nonode@nohost`), so
        // the dump is the byte-exact-complete two-line no-distribution form.
        // OTP `%T` single-quotes the node atom (`@` forces quoting), verified
        // against a live OTP 29.0.5 `erlang:system_info(dist)` probe.
        let t = si("dist").expect("dist must be Some (OTP never badargs it)");
        let ReprView::Binary(bytes) = t.view() else {
            panic!("dist must be a binary, got {t:?}");
        };
        let text = String::from_utf8(bytes.to_vec()).expect("dist dump is UTF-8");
        assert_eq!(
            text, "=node:'nonode@nohost'\n=no_distribution\n",
            "non-distributed node must render the byte-exact OTP no_distribution dump"
        );
    }

    #[test]
    fn format_atom_ptt_matches_erts_percent_t() {
        // `%T` (erl_printf_term.c::print_atom_name) quoting is STRICTER than
        // `~p`: unquoted only when the first char is Latin-1 lowercase and every
        // other char is Latin-1 alnum or `_`. Verified against OTP 29.0.5.
        assert_eq!(super::format_atom_ptt("lists"), "lists"); // plain lowercase
        assert_eq!(super::format_atom_ptt("gen_server"), "gen_server"); // `_` ok
        assert_eq!(super::format_atom_ptt("nonode@nohost"), "'nonode@nohost'"); // `@` quotes
        assert_eq!(super::format_atom_ptt("Elixir.Foo"), "'Elixir.Foo'"); // upper start + `.`
        assert_eq!(super::format_atom_ptt(""), "''"); // empty atom
    }

    #[test]
    fn dirty_io_schedulers_is_ten() {
        // OTP's fixed default dirty-IO scheduler count is 10 (erl_init.c:867).
        // DREAM had returned 0 (no dirty schedulers); OTP always reports >= 1.
        // Verified vs OTP 29.0.5.
        let t = si("dirty_io_schedulers").expect("dirty_io_schedulers must be Some");
        match t.view() {
            ReprView::Int(10) => {}
            other => panic!("dirty_io_schedulers must be 10, got {other:?}"),
        }
    }

    #[test]
    fn dirty_cpu_schedulers_is_at_least_one() {
        // OTP asserts no_dirty_cpu_schedulers >= 1 (mandatory dirty schedulers).
        // DREAM mirrors the normal scheduler count; the test ctx has no
        // scheduler_info, so the >= 1 fallback applies.
        for key in ["dirty_cpu_schedulers", "dirty_cpu_schedulers_online"] {
            let t = si(key).unwrap_or_else(|| panic!("{key} must be Some"));
            match t.view() {
                ReprView::Int(n) if n >= 1 => {}
                other => panic!("{key} must be an integer >= 1, got {other:?}"),
            }
        }
    }

    #[test]
    fn os_monotonic_time_source_has_correct_shape() {
        let t = si("os_monotonic_time_source").expect("must be Some");
        let func = proplist_find(&t, "function").expect("must have {function, ...}");
        let ReprView::Atom(a) = func.view() else {
            panic!("function value must be atom");
        };
        assert_eq!(a.atom().as_str(), "clock_gettime");

        let clock_id = proplist_find(&t, "clock_id").expect("must have {clock_id, ...}");
        let ReprView::Atom(b) = clock_id.view() else {
            panic!("clock_id value must be atom");
        };
        assert_eq!(b.atom().as_str(), "CLOCK_MONOTONIC");

        let res = proplist_find(&t, "resolution").expect("must have {resolution, ...}");
        assert!(matches!(res.view(), ReprView::Int(1_000_000_000)));
    }

    #[test]
    fn port_count_reflects_live_port_table() {
        // `system_info(port_count)` must read the live PortTable threaded
        // through ProcessBifCtx, not a hardcoded 0. Open one real port and
        // assert the count tracks it. OTP `erl_bif_info.c::system_info_1`
        // `am_port_count` returns the number of currently open ports.
        use dreamvm_port::{PortConfig, PortTable};

        // A current-thread tokio runtime so Port::spawn has a handle.
        let rt = tokio::runtime::Runtime::new().expect("test tokio runtime");
        let handle = rt.handle().clone();

        let atom_table = Arc::new(make_atom_table());
        let mut process_table = ProcessTable::new(Arc::clone(&atom_table));
        let owner = process_table.spawn(SpawnOpts::default());
        let process_bif_table = ProcessBifTable::new();
        let mut port_table = PortTable::new(process_table.identity_domain().clone());

        // No ports open yet -> count is 0 (read from the live table).
        {
            let mut ctx =
                ProcessBifCtx::for_test(&mut process_table, &process_bif_table, &atom_table);
            ctx.port_table = Some(&mut port_table);
            assert_eq!(
                super::system_info_value("port_count", &ctx),
                Some(Term::from(0_i64)),
                "empty live port table must report 0"
            );
        }

        // Open one real port; the count must now be 1.
        let cfg = PortConfig {
            program: "/bin/cat".to_string(),
            binary_mode: true,
            ..Default::default()
        };
        port_table
            .open_port(&cfg, owner, &handle)
            .expect("open_port /bin/cat");

        let mut ctx = ProcessBifCtx::for_test(&mut process_table, &process_bif_table, &atom_table);
        ctx.port_table = Some(&mut port_table);
        assert_eq!(
            super::system_info_value("port_count", &ctx),
            Some(Term::from(1_i64)),
            "port_count must reflect the one open port in the live table, \
             not a hardcoded 0"
        );
    }

    #[test]
    fn os_system_time_source_has_correct_shape() {
        let t = si("os_system_time_source").expect("must be Some");
        let func = proplist_find(&t, "function").expect("must have {function, ...}");
        let ReprView::Atom(a) = func.view() else {
            panic!("function value must be atom");
        };
        assert_eq!(a.atom().as_str(), "clock_gettime");

        let clock_id = proplist_find(&t, "clock_id").expect("must have {clock_id, ...}");
        let ReprView::Atom(b) = clock_id.view() else {
            panic!("clock_id value must be atom");
        };
        assert_eq!(b.atom().as_str(), "CLOCK_REALTIME");
    }

    /// `system_info(max_heap_size)` returns the 4-key map, NOT an integer.
    ///
    /// OTP probe (29.0.5):
    ///   `erlang:system_info(max_heap_size)` ->
    ///   `#{error_logger => true, include_shared_binaries => false, kill => true, size => 0}`
    ///
    /// The prior integer-0 return was a BEAM-compat divergence.
    /// OTP source: `erl_bif_info.c::system_info_1` `am_max_heap_size` arm calls
    ///   `erts_max_heap_size_map`, not `make_small(0)`.
    #[test]
    fn max_heap_size_returns_map_not_integer() {
        let t = si("max_heap_size").expect("max_heap_size must be Some");

        // Must be a map, not an integer.
        assert!(
            t.is_map(),
            "system_info(max_heap_size) must return a map (OTP shape); got {:?}",
            t
        );

        // The map must contain `include_shared_binaries` (OTP 4-key shape).
        let has_isb = match t.view() {
            ReprView::Map(sm) => sm
                .iter()
                .any(|(k, _)| matches!(k.view(), ReprView::Atom(a) if a.atom().as_str() == "include_shared_binaries")),
            ReprView::HamtMap(hamt) => hamt
                .iter()
                .any(|(k, _)| matches!(k.view(), ReprView::Atom(a) if a.atom().as_str() == "include_shared_binaries")),
            _ => false,
        };
        assert!(
            has_isb,
            "system_info(max_heap_size) map must include `include_shared_binaries` key; \
             got {:?}",
            t
        );

        // `size` key must be 0 (default: no limit).
        let size_val = match t.view() {
            ReprView::Map(sm) => sm.iter().find_map(|(k, v)| {
                if matches!(k.view(), ReprView::Atom(a) if a.atom().as_str() == "size") {
                    Some(v.clone())
                } else {
                    None
                }
            }),
            _ => None,
        };
        assert_eq!(
            size_val,
            Some(Term::from(0_i64)),
            "system_info(max_heap_size) size key must be 0 (no limit)"
        );
    }

    /// `system_info(process_limit)` reports the CONFIGURED maximum, not a
    /// cosmetic constant.
    ///
    /// OTP source: `erl_bif_info.c::system_info_1` `am_process_limit` ->
    ///   `erts_ptab_max(&erts_proc)`.
    ///
    /// OTP default: `ERTS_DEFAULT_MAX_PROCESSES = 1 << 20 = 1048576`
    ///   (`erts/emulator/beam/erl_process.h`).
    ///
    /// OTP probe (29.0.5):
    ///   `erlang:system_info(process_limit)` -> `1048576`.
    ///
    /// The prior hardcoded 262144 was wrong: `ProcessTable::DEFAULT_MAX_PROCESSES`
    /// is already 1048576, so the BIF must read it from the live table rather
    /// than carrying a stale constant.
    #[test]
    fn process_limit_matches_otp_default_and_reflects_configured_cap() {
        let atom_table = Arc::new(make_atom_table());
        let mut process_table = ProcessTable::new(Arc::clone(&atom_table));
        // Default: must match OTP's ERTS_DEFAULT_MAX_PROCESSES = 1 048 576.
        let _pid = process_table.spawn(SpawnOpts::default());
        let process_bif_table = dreamvm_bif_erlang::ProcessBifTable::new();
        let ctx = ProcessBifCtx::for_test(&mut process_table, &process_bif_table, &atom_table);
        let t =
            super::system_info_value("process_limit", &ctx).expect("process_limit must be Some");
        match t.view() {
            ReprView::Int(n) => assert_eq!(
                n, 1_048_576_i64,
                "process_limit must be 1048576 (OTP ERTS_DEFAULT_MAX_PROCESSES); \
                 was hardcoded 262144 before the fix"
            ),
            other => panic!("process_limit must be Repr::Int, got {other:?}"),
        }
    }

    /// `system_info(process_limit)` must reflect a custom cap set via
    /// `set_max_processes` (mirrors OTP's `+P` flag wiring into `erts_ptab_max`).
    #[test]
    fn process_limit_reflects_set_max_processes() {
        let atom_table = Arc::new(make_atom_table());
        let mut process_table = ProcessTable::new(Arc::clone(&atom_table));
        process_table.set_max_processes(131_072);
        let _pid = process_table.spawn(SpawnOpts::default());
        let process_bif_table = dreamvm_bif_erlang::ProcessBifTable::new();
        let ctx = ProcessBifCtx::for_test(&mut process_table, &process_bif_table, &atom_table);
        let t =
            super::system_info_value("process_limit", &ctx).expect("process_limit must be Some");
        match t.view() {
            ReprView::Int(n) => assert_eq!(
                n, 131_072_i64,
                "process_limit must reflect custom set_max_processes(131072)"
            ),
            other => panic!("process_limit must be Repr::Int, got {other:?}"),
        }
    }

    /// `system_info(port_limit)` reports the CONFIGURED maximum from the live
    /// `PortTable`. With no port table wired (unit-test ctx), falls back to
    /// `PortTable::DEFAULT_MAX_PORTS` (524288 on Linux -- the `sys_max_files()`
    /// value OTP uses when no `+Q` is given, matching `ulimit -n` = 524288 on
    /// this system).
    ///
    /// OTP source: `erl_bif_info.c::system_info_1` `am_port_limit` ->
    ///   `erts_ptab_max(&erts_port)`.
    ///
    /// OTP probe (29.0.5, Linux, `ulimit -n` = 524288):
    ///   `erlang:system_info(port_limit)` -> `524288`.
    ///
    /// `erts/emulator/beam/io.c::erts_init_io`: starts from
    /// `ERTS_DEFAULT_MAX_PORTS (1<<16 = 65536)` and raises to `sys_max_files()`
    /// (the process' `RLIMIT_NOFILE`) if larger -- hence 524288 on this system.
    ///
    /// The prior hardcoded 65536 was wrong on two counts:
    ///   (a) Nothing in DREAM enforces 65536 -- `PortTable` had no cap field at all.
    ///   (b) The BIF was not reading the live table, so `+Q` had no effect on the
    ///       reported value.
    #[test]
    fn port_limit_matches_otp_default() {
        // With no port table wired into ctx, system_info(port_limit) falls back
        // to PortTable::DEFAULT_MAX_PORTS.
        let t = si("port_limit").expect("port_limit must be Some");
        match t.view() {
            ReprView::Int(n) => assert_eq!(
                n,
                dreamvm_port::PortTable::DEFAULT_MAX_PORTS as i64,
                "port_limit fallback must be PortTable::DEFAULT_MAX_PORTS = {}",
                dreamvm_port::PortTable::DEFAULT_MAX_PORTS,
            ),
            other => panic!("port_limit must be Repr::Int, got {other:?}"),
        }
    }

    /// `system_info(port_limit)` reflects `set_max_ports` on the live table
    /// (mirrors `+Q` wiring).
    #[test]
    fn port_limit_reflects_set_max_ports() {
        use dreamvm_port::PortTable;
        let atom_table = Arc::new(make_atom_table());
        let mut process_table = ProcessTable::new(Arc::clone(&atom_table));
        let _pid = process_table.spawn(SpawnOpts::default());
        let process_bif_table = dreamvm_bif_erlang::ProcessBifTable::new();
        let mut port_table = PortTable::new(process_table.identity_domain().clone());
        port_table.set_max_ports(32_768);

        let mut ctx = ProcessBifCtx::for_test(&mut process_table, &process_bif_table, &atom_table);
        ctx.port_table = Some(&mut port_table);

        let t = super::system_info_value("port_limit", &ctx).expect("port_limit must be Some");
        match t.view() {
            ReprView::Int(n) => assert_eq!(
                n, 32_768_i64,
                "port_limit must reflect custom set_max_ports(32768)"
            ),
            other => panic!("port_limit must be Repr::Int, got {other:?}"),
        }
    }

    // ---------------------------------------------------------------------------
    // WS-1: garbage_collection -- max_heap_size must be integer 0, not a map.
    //
    // OTP 29.0.5 probe:
    //   erlang:system_info(garbage_collection) ->
    //   [{max_heap_size,0},{min_bin_vheap_size,46422},{min_heap_size,233},{fullsweep_after,65535}]
    // OTP source: erl_bif_info.c:2905 -- erts_max_heap_size_to_int returns an integer.
    // DISTINCT from system_info(max_heap_size) which IS the 4-key map.
    #[test]
    fn garbage_collection_max_heap_size_is_integer_not_map() {
        let t = si("garbage_collection").expect("garbage_collection must be Some");
        let val = proplist_find(&t, "max_heap_size")
            .expect("garbage_collection must contain {max_heap_size, _}");
        assert!(
            matches!(val.view(), ReprView::Int(0)),
            "garbage_collection max_heap_size must be integer 0 (OTP erl_bif_info.c:2905), \
             not a map; got {:?}",
            val
        );
    }

    // `system_info(garbage_collection)` key ORDER must match OTP's CONS chain.
    //
    // OTP 29.0.5 probe:
    //   erlang:system_info(garbage_collection) ->
    //   [{max_heap_size,0},{min_bin_vheap_size,46422},{min_heap_size,233},{fullsweep_after,65535}]
    // OTP source: erl_bif_info.c `am_garbage_collection` CONS-es fullsweep_after
    // FIRST (tail) and max_heap_size LAST (head). The earlier DREAM order was the
    // exact reverse -- a BEAM-compat divergence recon/observer would observe when
    // reading the VM-wide GC defaults.
    #[test]
    fn garbage_collection_key_order_matches_otp_cons_chain() {
        let t = si("garbage_collection").expect("garbage_collection must be Some");
        let mut order = Vec::new();
        let mut cur = t.clone();
        while let ReprView::Cons(h, tl) = cur.view() {
            if let ReprView::Tuple(elems) = h.view()
                && elems.len() == 2
                && let ReprView::Atom(a) = elems[0].view()
            {
                order.push(a.atom().as_str().to_owned());
            }
            cur = tl.clone();
        }
        assert_eq!(
            order,
            vec![
                "max_heap_size",
                "min_bin_vheap_size",
                "min_heap_size",
                "fullsweep_after",
            ],
            "system_info(garbage_collection) key order must match OTP's CONS chain"
        );
    }

    // WS-4: multi_scheduling must return `enabled`, not `disabled`.
    //
    // OTP 29.0.5 probe: erlang:system_info(multi_scheduling) -> enabled
    // OTP source: erl_bif_info.c:2790 -- returns am_enabled when no blockers active.
    // DREAM is single-scheduler but the observable state is enabled (nothing blocked).
    #[test]
    fn multi_scheduling_returns_enabled() {
        let t = si("multi_scheduling").expect("multi_scheduling must be Some");
        match t.view() {
            ReprView::Atom(a) => assert_eq!(
                a.atom().as_str(),
                "enabled",
                "multi_scheduling must be 'enabled' (OTP erl_bif_info.c:2790); got '{}'",
                a.atom().as_str()
            ),
            other => panic!("multi_scheduling must be Atom, got {other:?}"),
        }
    }

    // WS-6: thread_pool_size must return 1, not 0.
    //
    // OTP 29.0.5 probe: erlang:system_info(thread_pool_size) -> 1
    // OTP source: erl_bif_info.c:3032 -- returns the +A async thread pool size (default 1).
    #[test]
    fn thread_pool_size_returns_one() {
        let t = si("thread_pool_size").expect("thread_pool_size must be Some");
        assert_eq!(
            t,
            Term::from(1_i64),
            "thread_pool_size must be 1 (OTP +A default, erl_bif_info.c:3032); got {:?}",
            t
        );
    }

    // WS-5: kernel_poll must return `true`, not `false`.
    //
    // OTP 29.0.5 probe: erlang:system_info(kernel_poll) -> true
    // OTP source: erl_bif_info.c `am_kernel_poll` -- returns am_true when kernel
    // poll is active. On Linux OTP 29 uses epoll by default (the legacy `+K`
    // opt-in was removed; kernel poll is always on). DREAM's I/O reactor is
    // tokio, which is epoll-backed on Linux, so `true` is both OTP-correct and
    // an honest description of DREAM's actual poll mechanism.
    #[test]
    fn kernel_poll_returns_true() {
        let t = si("kernel_poll").expect("kernel_poll must be Some");
        match t.view() {
            ReprView::Atom(a) => assert_eq!(
                a.atom().as_str(),
                "true",
                "kernel_poll must be 'true' (OTP erl_bif_info.c am_kernel_poll; \
                 Linux epoll always on); got '{}'",
                a.atom().as_str()
            ),
            other => panic!("kernel_poll must be Atom, got {other:?}"),
        }
    }

    // dynamic_trace is a valid system_info key; OTP returns the atom `none` on a
    // build without DTrace/SystemTap/lttng. DREAM must NOT raise badarg for it.
    //
    // OTP 29.0.5 probe: erlang:system_info(dynamic_trace) -> none
    // OTP source: erl_bif_info.c `am_dynamic_trace` -- returns am_none /
    // am_dtrace / am_systemtap / am_lttng depending on the compiled-in tracer.
    // DREAM has no dynamic-trace backend, so `none` is the faithful answer.
    #[test]
    fn dynamic_trace_returns_none() {
        let t = si("dynamic_trace").expect(
            "dynamic_trace must be Some (a valid system_info key, OTP returns `none`); \
             returning None makes it raise badarg, which diverges from OTP",
        );
        match t.view() {
            ReprView::Atom(a) => assert_eq!(
                a.atom().as_str(),
                "none",
                "dynamic_trace must be 'none' (OTP erl_bif_info.c am_dynamic_trace; \
                 no dynamic-trace backend compiled in); got '{}'",
                a.atom().as_str()
            ),
            other => panic!("dynamic_trace must be Atom, got {other:?}"),
        }
    }

    // dynamic_trace_probes is the companion boolean key to dynamic_trace; OTP's
    // `dyntrace` docs steer capability checks here. OTP returns `false` on a
    // build without dynamic-trace probes. DREAM must NOT raise badarg for it
    // (the runtime_tools + observer backend sweep found it raising badarg, which
    // diverged from OTP 29.0.5).
    //
    // OTP 29.0.5 probe: erlang:system_info(dynamic_trace_probes) -> false
    // OTP source: erl_bif_info.c `am_dynamic_trace_probes`.
    #[test]
    fn dynamic_trace_probes_returns_false() {
        let t = si("dynamic_trace_probes").expect(
            "dynamic_trace_probes must be Some (a valid system_info key, OTP returns `false`); \
             returning None makes it raise badarg, which diverges from OTP",
        );
        match t.view() {
            ReprView::Atom(a) => assert_eq!(
                a.atom().as_str(),
                "false",
                "dynamic_trace_probes must be 'false' (OTP erl_bif_info.c \
                 am_dynamic_trace_probes; no dynamic-trace probes compiled in); got '{}'",
                a.atom().as_str()
            ),
            other => panic!("dynamic_trace_probes must be Atom, got {other:?}"),
        }
    }

    // heap_type is a valid system_info key; OTP always returns the atom
    // `private` (the shared/hybrid heap was removed long ago). DREAM must NOT
    // raise badarg for it.
    //
    // OTP 29.0.5 probe: erlang:system_info(heap_type) -> private
    // (stable across OTP 26/27/28/29). OTP source: erl_bif_info.c am_heap_type.
    #[test]
    fn heap_type_returns_private() {
        let t = si("heap_type").expect(
            "heap_type must be Some (a valid system_info key, OTP returns `private`); \
             returning None makes it raise badarg, which diverges from OTP",
        );
        match t.view() {
            ReprView::Atom(a) => assert_eq!(
                a.atom().as_str(),
                "private",
                "heap_type must be 'private' (OTP erl_bif_info.c am_heap_type); got '{}'",
                a.atom().as_str()
            ),
            other => panic!("heap_type must be Atom, got {other:?}"),
        }
    }

    // WS-7: alloc_util_allocators must return the OTP 29 default 10-atom list.
    //
    // OTP 29.0.5 probe: erlang:system_info(alloc_util_allocators) ->
    //   [temp_alloc,sl_alloc,std_alloc,ll_alloc,eheap_alloc,ets_alloc,fix_alloc,
    //    literal_alloc,binary_alloc,driver_alloc]
    // OTP source: erl_bif_info.c:3039. observer_cli reads this list.
    #[test]
    fn alloc_util_allocators_returns_otp_list() {
        let t = si("alloc_util_allocators").expect("alloc_util_allocators must be Some");
        let mut names: Vec<String> = Vec::new();
        let mut cur = t.clone();
        loop {
            match cur.view() {
                ReprView::Cons(pair_h, pair_t) => {
                    let head = &pair_h;
                    let tail = pair_t.clone();
                    match head.view() {
                        ReprView::Atom(a) => names.push(a.atom().as_str().to_owned()),
                        other => {
                            panic!("alloc_util_allocators element must be atom, got {other:?}")
                        }
                    }
                    cur = tail;
                }
                ReprView::Nil => break,
                other => panic!("alloc_util_allocators must be a proper list, got {other:?}"),
            }
        }
        let expected = [
            "temp_alloc",
            "sl_alloc",
            "std_alloc",
            "ll_alloc",
            "eheap_alloc",
            "ets_alloc",
            "fix_alloc",
            "literal_alloc",
            "binary_alloc",
            "driver_alloc",
        ];
        assert_eq!(
            names, expected,
            "alloc_util_allocators must match OTP 29 default list (erl_bif_info.c:3039)"
        );
    }

    // `{allocator, A}` / `{allocator_sizes, A}`:
    //   - alloc_util names (10): return an instance list (handled by alloc_util_instance)
    //   - sys_alloc, mseg_alloc: return `false` (handled by allocator_tuple_info)
    //   - erts_mmap and unknown names: return None (-> badarg)
    //
    // OTP 29.0.5 probes:
    //   erlang:system_info({allocator, sys_alloc})  -> false  (when disabled)
    //   erlang:system_info({allocator, mseg_alloc}) -> false  (when disabled)
    //   erlang:system_info({allocator, ets_alloc})  -> [{instance,...},...] (when enabled)
    //   erlang:system_info({allocator, mtrace})     -> badarg
    //
    // `erts_mmap` matters to the real `recon` ops library:
    // `recon_alloc:allocators/0` wraps the `{allocator, erts_mmap}` probe in
    // `try ... catch error:badarg -> [] end`, so DREAM MUST raise `badarg`
    // (return `None`) for it. Returning `false` leaked a malformed
    // `{{erts_mmap, 0}, false}` entry into `recon_alloc:allocators/0` (the
    // `false` is not a props list), which a package-level recon differential
    // caught. This test pins the corrected contract without requiring recon in
    // the ordinary workspace suite.
    #[test]
    fn allocator_tuple_false_names_unknown_and_erts_mmap_are_none() {
        // sys_alloc and mseg_alloc are the only names that still return `false`.
        for name in super::FALSE_ALLOCATOR_NAMES {
            let v = super::allocator_tuple_info(name)
                .unwrap_or_else(|| panic!("{{allocator,{name}}} must be Some(false), got None"));
            match v.view() {
                ReprView::Atom(a) => assert_eq!(
                    a.atom().as_str(),
                    "false",
                    "{{allocator,{name}}} must be the atom `false` (disabled allocator)"
                ),
                other => panic!("{{allocator,{name}}} must be the atom `false`, got {other:?}"),
            }
        }
        // alloc_util names must NOT go through allocator_tuple_info (they return
        // None here; the lib.rs dispatch routes them to alloc_util_instance instead).
        for name in super::ALLOC_UTIL_NAMES {
            assert_eq!(
                super::allocator_tuple_info(name),
                None,
                "{{allocator,{name}}} must be None from allocator_tuple_info; \
                 alloc_util names are handled by alloc_util_instance, not this function"
            );
        }
        // `erts_mmap` is NOT an alloc_util allocator. OTP raises badarg for it
        // when the super-carrier mmap allocator is unconfigured (always DREAM's
        // case), and recon_alloc:allocators/0's `try/catch error:badarg` relies
        // on that. Unknown names OTP also rejects -> None (caller raises badarg).
        for name in [
            "erts_mmap",
            "mtrace",
            "instr",
            "nonexistent_alloc",
            "ets_allocx",
        ] {
            assert_eq!(
                super::allocator_tuple_info(name),
                None,
                "{{allocator,{name}}} must be None (-> badarg); only sys_alloc/mseg_alloc \
                 return `false` from allocator_tuple_info"
            );
        }
    }

    // DREAM-EXTRA-1: system_info(backtrace_depth) must raise badarg (return None).
    //
    // OTP 29.0.5 probe: erlang:system_info(backtrace_depth) -> {'EXIT',{badarg,...}}
    // OTP source: backtrace_depth is a system_flag key (bif.c:5098), not system_info.
    #[test]
    fn backtrace_depth_is_not_a_system_info_key() {
        assert_eq!(
            si("backtrace_depth"),
            None,
            "system_info(backtrace_depth) must return None (-> badarg); \
             it is a system_flag key, not system_info (OTP bif.c:5098)"
        );
    }

    // DREAM-EXTRA-2: system_info(memory) must raise badarg (return None).
    //
    // OTP 29.0.5 probe: erlang:system_info(memory) -> {'EXIT',{badarg,...}}
    // Correct API is erlang:memory/0; system_info has no 'memory' key in OTP.
    #[test]
    fn memory_is_not_a_system_info_key() {
        assert_eq!(
            si("memory"),
            None,
            "system_info(memory) must return None (-> badarg); \
             use erlang:memory/0 instead (not a system_info_1 key in OTP)"
        );
    }

    // WS-9: cpu_topology returns the detected nested hierarchy, or the atom
    // `undefined` when no topology can be probed (containers / non-Linux).
    //
    // OTP 29.0.5 probe (live, this host):
    //   erlang:system_info(cpu_topology) ->
    //     [{processor,[{core,[{thread,{logical,0}},{thread,{logical,16}}]},
    //                  {core,[{thread,{logical,1}},{thread,{logical,17}}]},
    //                  ...]}]
    // The external shape is ALWAYS the nested
    //   `[{node,[{processor,[{core,[{thread,{logical,N}},...]},...]}]}]`
    // form (degenerate levels elided) -- never the flat `[{cpu,...}]` C-internal
    // representation. `cpu_topology::detect` probes Linux sysfs (the same
    // `physical_package_id` / `core_id` / NUMA-node files OTP's `read_topology`
    // reads) and `CpuTopology::to_term` reproduces `cput_i2e`. Exhaustive
    // shape/order coverage lives in `crate::cpu_topology::tests` (differential
    // vs live OTP `+sct` / `+sbt` probes); this asserts the wiring + top-level
    // contract only.
    //
    // OTP source: erts/preloaded/src/erlang.erl `cput_i2e/1`;
    //   erl_cpu_topology.c `get_cpu_topology_term`.
    #[test]
    fn cpu_topology_is_detected_hierarchy_or_undefined() {
        let t = si("cpu_topology").expect("cpu_topology must return Some");
        match t.view() {
            // No sysfs (container / non-Linux): OTP-faithful `undefined`.
            ReprView::Atom(a) => assert_eq!(
                a.atom().as_str(),
                "undefined",
                "the only atom cpu_topology may return is `undefined`"
            ),
            // A detected box: a non-empty proper list of `{node|processor,_}`
            // tuples. The always-present processor level guarantees a list, not
            // a bare `{logical,_}`.
            ReprView::Cons(head, _) => match head.view() {
                ReprView::Tuple(elems) => {
                    assert_eq!(elems.len(), 2, "topology entries are 2-tuples");
                    let tag = match elems[0].view() {
                        ReprView::Atom(a) => a.atom().as_str().to_string(),
                        other => panic!("entry tag must be an atom, got {other:?}"),
                    };
                    assert!(
                        tag == "node" || tag == "processor",
                        "top-level topology tag must be node|processor, got {tag}"
                    );
                }
                other => panic!("topology list elements must be tuples, got {other:?}"),
            },
            other => panic!(
                "system_info(cpu_topology) must be a nested list or `undefined`, got {other:?}"
            ),
        }
    }

    /// Decode a charlist (cons-list of code-point integers) back to a String.
    /// Returns None if the term is not a proper list of small integers.
    fn charlist_to_string(list: &Term) -> Option<String> {
        let mut out = String::new();
        let mut cur = list.clone();
        loop {
            match cur.view() {
                ReprView::Nil => return Some(out),
                ReprView::Cons(h, t) => {
                    let ReprView::Int(cp) = h.view() else {
                        return None;
                    };
                    out.push(char::from_u32(u32::try_from(cp).ok()?)?);
                    cur = t.clone();
                }
                _ => return None,
            }
        }
    }

    #[test]
    fn build_type_matches_debug_instrumentation() {
        // OTP erl_bif_info.c:2799-2822 reports `debug` under DEBUG and `opt`
        // otherwise. DREAM's corresponding instrumentation switch is Rust's
        // independently configurable `debug_assertions` capability.
        let expected = super::compiled_emulator_type();
        for key in ["build_type", "emu_type"] {
            let t = si(key).unwrap_or_else(|| panic!("system_info({key}) must be Some"));
            let ReprView::Atom(a) = t.view() else {
                panic!("system_info({key}) must be an atom, got {t:?}");
            };
            assert_eq!(
                a.atom().as_str(),
                expected,
                "system_info({key}) must describe this build's instrumentation"
            );
        }
    }

    #[test]
    fn build_capability_guards_match_compiled_in_instrumentation() {
        let expected_debug = if cfg!(debug_assertions) {
            "true"
        } else {
            "false"
        };
        for (key, expected) in [
            ("lock_checking", "false"),
            ("debug_compiled", expected_debug),
        ] {
            let t = si(key).unwrap_or_else(|| panic!("system_info({key}) must be Some"));
            let ReprView::Atom(a) = t.view() else {
                panic!("system_info({key}) must be an atom, got {t:?}");
            };
            assert_eq!(a.atom().as_str(), expected);
        }
    }

    #[test]
    fn emu_flavor_is_atom_emu() {
        // OTP erl_bif_info.c:2824-2831: `jit` under BEAMASM, else `emu`. The
        // shipped `dreamvm` binary runs the interpreter loop (the Cranelift JIT
        // is opt-in and not BEAMASM), so `emu` is the faithful answer.
        let t = si("emu_flavor").expect("system_info(emu_flavor) must be Some");
        let ReprView::Atom(a) = t.view() else {
            panic!("system_info(emu_flavor) must be an atom, got {t:?}");
        };
        assert_eq!(a.atom().as_str(), "emu");
    }

    #[test]
    fn driver_version_is_charlist_3_3() {
        // OTP erl_bif_info.c:3235-3241 returns "MAJOR.MINOR" as a charlist;
        // ERL_DRV_EXTENDED_{MAJOR,MINOR}_VERSION = 3.3 in OTP 29
        // (erts/emulator/beam/erl_driver.h:71-72).
        let t = si("driver_version").expect("system_info(driver_version) must be Some");
        assert_eq!(
            charlist_to_string(&t).as_deref(),
            Some(super::DRIVER_VERSION),
            "system_info(driver_version) must be the charlist \"3.3\""
        );
    }

    #[test]
    fn nif_version_is_charlist() {
        // OTP erl_bif_info.c:3242-3248 returns "MAJOR.MINOR" as a charlist;
        // ERL_NIF_{MAJOR,MINOR}_VERSION = 2.18 in OTP 29
        // (erts/emulator/beam/erl_nif.h:67-68).
        let t = si("nif_version").expect("system_info(nif_version) must be Some");
        assert_eq!(
            charlist_to_string(&t).as_deref(),
            Some(super::NIF_VERSION),
            "system_info(nif_version) must be the charlist \"2.18\""
        );
    }

    #[test]
    fn snifs_lists_the_canonical_otp_bif_table_as_mfa_tuples() {
        // OTP's `build_snifs_term` (erl_bif_info.c:2763) walks the whole
        // `bif_table` and emits `{M, F, A}` per entry -- the same `bif.tab`
        // `erts_is_builtin` consults, which is why DREAM answers this from
        // CANONICAL_BIFS rather than from its own registry. Reporting the
        // registry made DREAM claim 38 `lists` snifs against OTP's 5, and
        // `error_info_lib` turned each extra into a demand for an error_info
        // test OTP never wrote.
        //
        // Verified against live OTP 29.0.5: the two sets are identical, 516
        // entries with no difference in either direction.
        let t = si("snifs").expect("system_info(snifs) must be Some");

        let mut entries = Vec::new();
        let mut cursor = t;
        while let ReprView::Cons(head, tail) = cursor.view() {
            let ReprView::Tuple(elements) = head.view() else {
                panic!("every snifs entry must be a tuple");
            };
            assert_eq!(elements.len(), 3, "snifs entries are {{M, F, A}} triples");
            let (ReprView::Atom(module), ReprView::Atom(function)) =
                (elements[0].view(), elements[1].view())
            else {
                panic!("snifs module and function must be atoms");
            };
            assert!(
                !module.atom().as_str().contains('.'),
                "is_snif_term drops dotted module atoms; the canonical table \
                 has none, so this mirrors OTP's walk rather than filtering \
                 anything"
            );
            entries.push((
                module.atom().as_str().to_owned(),
                function.atom().as_str().to_owned(),
            ));
            cursor = tail.clone();
        }

        assert!(
            !entries.is_empty(),
            "snifs must enumerate the linked BIF table"
        );
        // `error_info_lib:get_bifs/2` filters this list by module to decide
        // which BIFs to check error_info on, so an entry it would look for has
        // to be reachable.
        assert!(
            entries
                .iter()
                .any(|(module, function)| module == "erlang" && function == "length"),
            "erlang:length must appear in the BIF table snifs reports"
        );
    }

    // ----------------------------------------------------------------------
    // system_information:report/0 diagnostic keys
    //
    // `system_information:erlang_system_info/0` (runtime_tools) folds a fixed
    // list of `erlang:system_info/1` keys into its report. Any key that raises
    // `badarg` crashes the whole report -- a production diagnostic
    // (`system_information:report/0`, `to_file/1`) must not crash. OTP 29.0.5
    // differential: every key below returns a value, never badarg. DREAM has
    // no ERTS allocator / dirty schedulers / native poll set, so these are
    // tolerable OTP-typed shapes (the same "emulated name for tool parity"
    // pattern as `alloc_util_allocators` and `version`).
    //
    // These tests are failing-first: before the matching arms existed,
    // `system_info_value` returned `None` (caller raises badarg) for each.
    // ----------------------------------------------------------------------

    #[test]
    fn report_diagnostic_keys_never_badarg() {
        // The exact key list system_information:erlang_system_info/0 folds
        // (runtime_tools/src/system_information.erl). Each must be Some(_) so
        // the report does not crash mid-fold.
        for key in [
            "allocator",
            "check_io",
            "scheduler_bind_type",
            "scheduler_bindings",
            "compat_rel",
            "schedulers_state",
            "emu_args",
            "ethread_info",
            "beam_jump_table",
            "taints",
            // `system_information:to_fd/1` also folds compile_info into the
            // report (system_information.erl:540).
            "compile_info",
        ] {
            assert!(
                si(key).is_some(),
                "system_info({key}) must be Some(_) -- system_information:report/0 folds it"
            );
        }
    }

    #[test]
    fn cpu_topology_defined_and_detected_are_some() {
        // Tuple keys flatten to "cpu_topology_defined" / "cpu_topology_detected"
        // in the lib.rs dispatch. OTP returns `undefined` / a topology term;
        // DREAM has no hwloc so both are `undefined` -- but never badarg.
        assert!(si("cpu_topology_defined").is_some());
        assert!(si("cpu_topology_detected").is_some());
    }

    #[test]
    fn compat_rel_is_otp_major_integer() {
        // OTP 29.0.5: erlang:system_info(compat_rel) = 29 (an integer).
        let t = si("compat_rel").expect("compat_rel must be Some");
        assert_eq!(
            t,
            Term::from(29_i64),
            "compat_rel must be the OTP major int"
        );
    }

    #[test]
    fn schedulers_state_is_configured_online_available_tuple() {
        // OTP shape: {Configured, Online, Available}. DREAM's test ctx has no
        // scheduler_info, so it defaults to 1 scheduler -> {1,1,1}.
        let t = si("schedulers_state").expect("schedulers_state must be Some");
        let ReprView::Tuple(elems) = t.view() else {
            panic!("schedulers_state must be a 3-tuple, got {t:?}");
        };
        assert_eq!(elems.len(), 3, "schedulers_state must be a 3-tuple");
        for e in elems.iter() {
            assert!(e.is_integer(), "schedulers_state elements must be integers");
        }
    }

    /// `system_info(schedulers_online)` must report the live scheduler count
    /// (a positive integer), and it must agree with `system_info(schedulers)`.
    /// `system_flag(schedulers_online, N)` accepts exactly `1..=schedulers`
    /// and returns the prior online count (see the `bif_system_flag_2`
    /// `schedulers_online` arm + its tests in `dreamvm-bif-erlang`), so the
    /// readback here is the other half of that accept/readback contract on a
    /// single-scheduler substrate.
    ///
    /// OTP 29.0.5 (single-scheduler, `+S 1:1`):
    /// ```text
    /// erlang:system_info(schedulers)            => 1
    /// erlang:system_info(schedulers_online)     => 1
    /// erlang:system_flag(schedulers_online, 1)  => 1   (prior)
    /// erlang:system_flag(schedulers_online, 2)  => badarg
    /// ```
    #[test]
    fn schedulers_online_reports_scheduler_count() {
        let online = si("schedulers_online").expect("schedulers_online must be Some");
        let total = si("schedulers").expect("schedulers must be Some");
        let (ReprView::Int(n_online), ReprView::Int(n_total)) = (online.view(), total.view())
        else {
            panic!("schedulers/schedulers_online must be integers: {online:?} {total:?}");
        };
        assert!(
            n_online >= 1,
            "schedulers_online must be a positive integer, got {n_online}"
        );
        assert_eq!(
            n_online, n_total,
            "schedulers_online must equal schedulers on a fully-online VM"
        );
    }

    #[test]
    fn schedulers_online_reflects_reduced_online_count() {
        // The N>1 half of #180/#144: after `system_flag(schedulers_online, K)`
        // reduces the online count below the total, `system_info(schedulers)`
        // still reports the fixed total while `system_info(schedulers_online)`
        // reports K. The run loop snapshots `VmRegistries::online_schedulers`
        // into `SchedulerInfo::online_count` each slot; here we build a ctx
        // carrying a reduced online_count directly to prove the two keys read
        // distinct fields. OTP 29.0.5 @ +S 4 after set 2:
        //   system_info(schedulers) => 4 ; system_info(schedulers_online) => 2.
        let atom_table = Arc::new(make_atom_table());
        let mut process_table = ProcessTable::new(Arc::clone(&atom_table));
        let _pid = process_table.spawn(SpawnOpts::default());
        let process_bif_table = ProcessBifTable::new();
        let mut ctx = ProcessBifCtx::for_test(&mut process_table, &process_bif_table, &atom_table);
        ctx.scheduler_info = Some(crate::SchedulerInfo {
            scheduler_count: 4,
            online_count: 2,
            ..Default::default()
        });

        let total = super::system_info_value("schedulers", &ctx).expect("schedulers");
        let online = super::system_info_value("schedulers_online", &ctx).expect("online");
        let (ReprView::Int(n_total), ReprView::Int(n_online)) = (total.view(), online.view())
        else {
            panic!("schedulers/schedulers_online must be integers: {total:?} {online:?}");
        };
        assert_eq!(n_total, 4, "schedulers = fixed total 4");
        assert_eq!(n_online, 2, "schedulers_online = reduced online 2");
    }

    #[test]
    fn scheduler_bind_type_reads_shared_store() {
        // The getter reads the SHARED node-global bind-type cell in
        // `dreamvm_process::scheduler_bind_type_atom_name` -- the cross-crate
        // seam the `system_flag(scheduler_bind_type, _)` lane wires to. Default
        // is `unbound` (DREAM applies no `+stbt` binding); a set through the
        // shared setter is observable here. Verified vs OTP 29.0.5 at +S1.
        // Restore afterwards so we do not leak state into sibling tests.
        let saved = dreamvm_process::set_scheduler_bind_type("unbound");
        assert!(saved.is_some(), "unbound is a valid bind type");

        let t = si("scheduler_bind_type").expect("scheduler_bind_type must be Some");
        let ReprView::Atom(a) = t.view() else {
            panic!("scheduler_bind_type must be an atom, got {t:?}");
        };
        assert_eq!(a.atom().as_str(), "unbound", "default is unbound");

        dreamvm_process::set_scheduler_bind_type("thread_spread");
        let t = si("scheduler_bind_type").expect("scheduler_bind_type must be Some");
        let ReprView::Atom(a) = t.view() else {
            panic!("scheduler_bind_type must be an atom, got {t:?}");
        };
        assert_eq!(
            a.atom().as_str(),
            "thread_spread",
            "getter observes the shared set"
        );

        dreamvm_process::set_scheduler_bind_type("unbound");
    }

    // The scheduler-bindings map is a VM-global cell (`dreamvm-process`) shared
    // with every other test in this binary. The bound/unbound tests below mutate
    // it, so they serialize on this guard and reset it on exit.
    static SCHED_BINDINGS_GUARD: std::sync::Mutex<()> = std::sync::Mutex::new(());

    #[test]
    fn scheduler_bindings_is_tuple_of_unbound() {
        let _guard = SCHED_BINDINGS_GUARD.lock().unwrap();
        // OTP shape with no bind type set: a tuple with one `unbound` atom per
        // scheduler. DREAM's test ctx defaults to 1 scheduler -> {unbound}.
        dreamvm_process::clear_scheduler_bindings();
        let t = si("scheduler_bindings").expect("scheduler_bindings must be Some");
        let ReprView::Tuple(elems) = t.view() else {
            panic!("scheduler_bindings must be a tuple, got {t:?}");
        };
        assert!(!elems.is_empty(), "scheduler_bindings must be non-empty");
        for e in elems.iter() {
            let ReprView::Atom(a) = e.view() else {
                panic!("scheduler_bindings elements must be atoms");
            };
            assert_eq!(a.atom().as_str(), "unbound");
        }
    }

    #[test]
    fn scheduler_bindings_reports_realized_core_ids() {
        let _guard = SCHED_BINDINGS_GUARD.lock().unwrap();
        // Once a scheduler thread pins itself (records its realized binding), the
        // observable reports the logical CPU id as a small integer -- OTP's
        // `make_small(bound_id)`, not `{unbound}`.
        dreamvm_process::clear_scheduler_bindings();
        dreamvm_process::record_scheduler_binding(1, 7);
        let t = si("scheduler_bindings").expect("scheduler_bindings must be Some");
        let ReprView::Tuple(elems) = t.view() else {
            panic!("scheduler_bindings must be a tuple, got {t:?}");
        };
        assert_eq!(elems.len(), 1, "test ctx has one scheduler");
        assert_eq!(
            elems[0],
            Term::from(7_i64),
            "scheduler 1 must report its bound logical CPU id"
        );
        dreamvm_process::clear_scheduler_bindings();
    }

    #[test]
    fn beam_jump_table_is_true() {
        let t = si("beam_jump_table").expect("beam_jump_table must be Some");
        let ReprView::Atom(a) = t.view() else {
            panic!("beam_jump_table must be an atom, got {t:?}");
        };
        assert_eq!(a.atom().as_str(), "true");
    }

    #[test]
    fn taints_and_list_keys_are_proper_lists() {
        // taints / check_io / emu_args / ethread_info are lists in OTP.
        // DREAM returns tolerable (possibly empty) proper lists.
        for key in ["taints", "check_io", "emu_args", "ethread_info"] {
            let t = si(key).unwrap_or_else(|| panic!("{key} must be Some"));
            assert!(
                matches!(t.view(), ReprView::Nil | ReprView::Cons(_, _)),
                "system_info({key}) must be a proper list, got {t:?}"
            );
        }
    }

    #[test]
    fn compile_info_is_proplist_with_otp_keys() {
        // OTP shape: [{ldflags, CharList}, {cflags, CharList}, {config_h, CharList}].
        // DREAM has no C build flags; the values are empty charlists but the
        // keys must be present (system_information embeds it verbatim).
        let t = si("compile_info").expect("compile_info must be Some");
        for key in ["ldflags", "cflags", "config_h"] {
            assert!(
                proplist_find(&t, key).is_some(),
                "compile_info must carry the {key} key"
            );
        }
    }

    #[test]
    fn allocator_is_otp_shaped_4_tuple() {
        // OTP shape: {Allocator, Version, Features, Settings}. DREAM has no
        // ERTS allocator; a minimal honest 4-tuple keeps system_information
        // from crashing while not faking ERTS internals.
        let t = si("allocator").expect("allocator must be Some");
        let ReprView::Tuple(elems) = t.view() else {
            panic!("allocator must be a tuple, got {t:?}");
        };
        assert_eq!(elems.len(), 4, "allocator must be a 4-tuple");
    }

    /// Scan a proplist (cons-list of 2-tuples) for a key atom; return its value.
    /// Find a `{Key, Value}` pair in a proplist and return `Value`.
    /// Only matches 2-element tuples.
    fn proplist_find(list: &Term, key: &str) -> Option<Term> {
        let mut cur = list.clone();
        loop {
            match cur.view() {
                ReprView::Cons(pair_h, pair_t) => {
                    let head = &pair_h;
                    if let ReprView::Tuple(elems) = head.view()
                        && elems.len() == 2
                        && let ReprView::Atom(a) = elems[0].view()
                        && a.atom().as_str() == key
                    {
                        return Some(elems[1].clone());
                    }
                    let next = pair_t.clone();
                    cur = next;
                }
                _ => return None,
            }
        }
    }

    /// Find a tuple whose first element is the atom `key`, regardless of arity.
    /// Used for alloc_util sub-lists where entries are 4-tuples like
    /// `{blocks_size, Current, Last, Max}`.
    fn tuple_find_by_tag(list: &Term, key: &str) -> Option<Term> {
        let mut cur = list.clone();
        loop {
            match cur.view() {
                ReprView::Cons(head, tail) => {
                    if let ReprView::Tuple(elems) = head.view()
                        && !elems.is_empty()
                        && let ReprView::Atom(a) = elems[0].view()
                        && a.atom().as_str() == key
                    {
                        return Some(head.clone());
                    }
                    let next = tail.clone();
                    cur = next;
                }
                _ => return None,
            }
        }
    }

    // -----------------------------------------------------------------------
    // Runtime-introspection differential battery (vs OTP 29.0.5).
    //
    // Values are runtime/host-dependent, so these assert SHAPES, key sets,
    // types, and invariants -- never exact numbers. Each test names the OTP
    // 29.0.5 oracle shape it mirrors.
    // -----------------------------------------------------------------------

    /// `os_version` was a `badarg` divergence: OTP always returns the host
    /// kernel version as `{Major, Minor, Release}` (e.g. `{7,0,12}`). Assert
    /// the 3-tuple-of-non-negative-integers shape, not the host's numbers.
    #[test]
    fn os_version_is_three_non_negative_integers() {
        let t = si("os_version").expect("os_version must be Some, not badarg");
        let ReprView::Tuple(elems) = t.view() else {
            panic!("os_version must be a 3-tuple, got {t:?}");
        };
        assert_eq!(elems.len(), 3, "os_version must have arity 3");
        for (i, e) in elems.iter().enumerate() {
            match e.view() {
                ReprView::Int(n) => assert!(n >= 0, "os_version[{i}] must be >= 0, got {n}"),
                other => panic!("os_version[{i}] must be an integer, got {other:?}"),
            }
        }
    }

    /// `os_type` -- `{unix, Family}` (e.g. `{unix, linux}`). Both elements are
    /// atoms; the family tracks the host.
    #[test]
    fn os_type_is_family_name_atom_pair() {
        let t = si("os_type").expect("os_type must be Some");
        let ReprView::Tuple(elems) = t.view() else {
            panic!("os_type must be a 2-tuple, got {t:?}");
        };
        assert_eq!(elems.len(), 2, "os_type must have arity 2");
        for (i, e) in elems.iter().enumerate() {
            assert!(
                matches!(e.view(), ReprView::Atom(_)),
                "os_type[{i}] must be an atom, got {:?}",
                e.view()
            );
        }
    }

    /// `c_compiler_used` was a `badarg` divergence. OTP returns the 2-tuple
    /// `{CompilerName, Version}` (e.g. `{gnuc, {15,2,1}}` or
    /// `{undefined, undefined}`). Assert the `{atom(), term()}` shape so
    /// `system_information:report/0` does not crash folding it.
    #[test]
    fn c_compiler_used_is_atom_keyed_pair() {
        let t = si("c_compiler_used").expect("c_compiler_used must be Some, not badarg");
        let ReprView::Tuple(elems) = t.view() else {
            panic!("c_compiler_used must be a 2-tuple, got {t:?}");
        };
        assert_eq!(elems.len(), 2, "c_compiler_used must have arity 2");
        assert!(
            matches!(elems[0].view(), ReprView::Atom(_)),
            "c_compiler_used compiler name must be an atom, got {:?}",
            elems[0].view()
        );
    }

    /// `outstanding_system_requests_limit` was a `badarg` divergence. OTP
    /// returns a positive integer (default 64). Assert positivity, not the
    /// exact configured value.
    #[test]
    fn outstanding_system_requests_limit_is_positive_integer() {
        let t = si("outstanding_system_requests_limit")
            .expect("outstanding_system_requests_limit must be Some, not badarg");
        match t.view() {
            ReprView::Int(n) => assert!(n > 0, "limit must be positive, got {n}"),
            other => panic!("limit must be an integer, got {other:?}"),
        }
    }

    /// `os:version/0` is `erlang:system_info(os_version)` in OTP. The native
    /// BIF and the `system_info` key must therefore agree exactly.
    #[test]
    fn os_version_bif_matches_system_info_key() {
        let key = si("os_version").expect("os_version key must be Some");
        let bif = {
            let (a, b, c) = dreamvm_bif_erlang::os_info::os_version_triple();
            Term::tuple(vec![Term::from(a), Term::from(b), Term::from(c)])
        };
        assert_eq!(key, bif, "os:version/0 must match system_info(os_version)");
    }

    /// Charlist-shaped string keys must be proper lists of code points, not
    /// atoms or binaries. OTP returns these as `string()` (charlists).
    #[test]
    fn version_keys_are_charlists() {
        for key in ["version", "otp_release", "system_architecture", "machine"] {
            let t = si(key).unwrap_or_else(|| panic!("{key} must be Some"));
            assert!(is_charlist(&t), "{key} must be a charlist, got {t:?}");
        }
    }

    fn is_charlist(t: &Term) -> bool {
        let mut cur = t.clone();
        loop {
            match cur.view() {
                ReprView::Nil => return true,
                ReprView::Cons(h, tail) => {
                    if !matches!(h.view(), ReprView::Int(n) if (0..=0x10FFFF).contains(&n)) {
                        return false;
                    }
                    let next = tail.clone();
                    cur = next;
                }
                _ => return false,
            }
        }
    }

    // recon_alloc div-by-zero guard: alloc_util allocators must return
    // OTP-shaped [{instance, N, Props}] instance data, NOT the atom `false`.
    //
    // If all alloc_util allocators return `false`, recon_alloc:memory(usage)
    // computes 0.0 / 0.0 (both numerator and denominator are `lists:sum([])`
    // = 0) and crashes with a badarith exception.
    //
    // OTP 29.0.5: `erlang:system_info({allocator, eheap_alloc})` returns a
    // list of `{instance, N, [{versions,...},{options,...},{mbcs,...},{sbcs,...},{calls,...}]}`
    // tuples. DREAM must return at least a single such instance with `mbcs` and
    // `sbcs` carrying non-zero carrier sizes so recon_alloc can compute a
    // plausible usage ratio.
    //
    // The failing state: `allocator_tuple_info("eheap_alloc")` returns the atom
    // `false` (a disabled-allocator sentinel), not an instance list.

    #[test]
    fn alloc_util_allocator_returns_instance_list_not_false() {
        // alloc_util allocators must return `[{instance, N, Props}]`, not
        // the atom `false`. The `false` sentinel causes recon_alloc:memory(usage)
        // to crash with badarith (0/0) because every util_alloc entry gets
        // filtered out, making used=0 and allocated=0.
        //
        // OTP 29.0.5 probe:
        //   erlang:system_info({allocator, eheap_alloc}) ->
        //     [{instance,0,[{versions,...},{options,...},{mbcs,...},{sbcs,...},{calls,...}]},
        //      {instance,1,[...]},...]
        //
        // DREAM's fix: `alloc_util_instance(name, used_bytes, total_bytes)` returns
        // one synthetic instance with real memory values so recon_alloc can compute
        // a plausible non-zero usage ratio.
        let result = super::alloc_util_instance("eheap_alloc", 1024 * 1024, 4 * 1024 * 1024);
        assert!(
            result.is_some(),
            "alloc_util_instance(eheap_alloc, ...) must return Some, not None"
        );
        let v = result.unwrap();
        // Must be a non-empty list of {instance, N, Props} tuples.
        match v.view() {
            ReprView::Cons(head, _) => {
                // First element must be {instance, N, Props}.
                let ReprView::Tuple(elems) = head.view() else {
                    panic!("instance data element must be a tuple, got {head:?}");
                };
                assert_eq!(elems.len(), 3, "instance tuple must be 3-element");
                assert!(
                    matches!(elems[0].view(), ReprView::Atom(a) if a.atom().as_str() == "instance"),
                    "instance tuple[0] must be atom `instance`, got {:?}",
                    elems[0].view()
                );
                assert!(
                    matches!(elems[1].view(), ReprView::Int(_)),
                    "instance tuple[1] must be integer N, got {:?}",
                    elems[1].view()
                );
                // Props must be a list containing mbcs and sbcs.
                let props = &elems[2];
                assert!(
                    matches!(props.view(), ReprView::Cons(_, _) | ReprView::Nil),
                    "instance Props must be a list"
                );
                // Find mbcs key in Props.
                let mbcs = proplist_find(props, "mbcs");
                assert!(
                    mbcs.is_some(),
                    "instance Props must include mbcs key (recon_alloc fetches it)"
                );
                // mbcs value is a list of {Key, Current, Last, Max} 4-tuples.
                // Use tuple_find_by_tag (not proplist_find) since these are arity-4.
                let mbcs_val = mbcs.unwrap();
                let cs = tuple_find_by_tag(&mbcs_val, "carriers_size");
                assert!(
                    cs.is_some(),
                    "mbcs must include carriers_size (recon_alloc:memory(allocated) reads it)"
                );
                let bs = tuple_find_by_tag(&mbcs_val, "blocks_size");
                assert!(
                    bs.is_some(),
                    "mbcs must include blocks_size (recon_alloc:memory(used) reads it)"
                );
                // OTP uses {carriers_size, Current, Last, Max} 4-tuple.
                // CURRENT_POS = 2 in recon_alloc (1-indexed Erlang element(2,...)).
                // In Rust that is index [1]. Must be > 0 so usage ratio is nonzero.
                let cs_tup = cs.unwrap();
                match cs_tup.view() {
                    ReprView::Tuple(cs_elems) if cs_elems.len() == 4 => match cs_elems[1].view() {
                        ReprView::Int(n) if n > 0 => {}
                        other => panic!(
                            "carriers_size current (element 2) must be > 0 \
                                 (the total_bytes arg), got {other:?}"
                        ),
                    },
                    other => panic!("carriers_size must be a 4-tuple, got {other:?}"),
                }
            }
            other => panic!(
                "alloc_util instance data must be a non-empty list of \
                 {{instance,N,Props}} tuples, not {other:?}. \
                 This is the recon_alloc div-by-zero guard: returning `false` \
                 causes memory(usage) = 0/0 = badarith crash."
            ),
        }
    }

    #[test]
    fn sys_alloc_mseg_alloc_still_return_false() {
        // `sys_alloc` and `mseg_alloc` are NOT in `alloc_util_allocators` but
        // OTP does accept them and returns `false` when they are disabled. DREAM
        // must keep returning `false` for these so recon_alloc:allocators/0
        // can filter them out without crashing (they appear in the Allocators
        // list but not in util_alloc's ?UTIL_ALLOCATORS set).
        for name in ["sys_alloc", "mseg_alloc"] {
            let v = super::allocator_tuple_info(name)
                .unwrap_or_else(|| panic!("{{allocator,{name}}} must be Some"));
            match v.view() {
                ReprView::Atom(a) => assert_eq!(
                    a.atom().as_str(),
                    "false",
                    "{{allocator,{name}}} must remain the atom `false`"
                ),
                other => panic!("{{allocator,{name}}} must be `false`, got {other:?}"),
            }
        }
    }

    #[test]
    fn heap_sizes_returns_list_matching_gc_table() {
        // OTP source: `erl_bif_info.c::system_info_1` `am_heap_sizes`:
        //   iterates `erts_num_heap_sizes` entries from `heap_sizes[]` and
        //   returns them as a list. OTP 29.0.5 (64-bit): 138 entries.
        //
        // Differential oracle: OTP 29.0.5 `erlang:system_info(heap_sizes)`:
        //   [12, 38, 51, 90, 142, 233, ...]  (verified via OTP erl_gc.c)
        let t = si("heap_sizes").expect("heap_sizes must return Some");
        let sizes_table = dreamvm_gc::heap_sizes_slice();
        // Walk the returned list and check it matches the GC table.
        let mut cursor = t;
        let mut idx = 0usize;
        loop {
            match cursor.view() {
                ReprView::Nil => break,
                ReprView::Cons(head, tail) => {
                    let ReprView::Int(n) = head.view() else {
                        panic!(
                            "heap_sizes element {idx} must be Int, got {:?}",
                            head.view()
                        );
                    };
                    assert_eq!(
                        n as usize, sizes_table[idx],
                        "heap_sizes[{idx}] mismatch: DREAM={} table={}",
                        n, sizes_table[idx]
                    );
                    cursor = tail.clone();
                    idx += 1;
                }
                other => panic!("heap_sizes list element is not cons/nil: {other:?}"),
            }
        }
        assert_eq!(
            idx,
            sizes_table.len(),
            "heap_sizes list length {idx} != GC table length {}",
            sizes_table.len()
        );
        // Spot-check first two entries match OTP 29.0.5 oracle.
        assert_eq!(sizes_table[0], 12, "heap_sizes[0] must be 12 (OTP 29.0.5)");
        assert_eq!(sizes_table[1], 38, "heap_sizes[1] must be 38 (OTP 29.0.5)");
        assert_eq!(
            sizes_table[5], 233,
            "heap_sizes[5] must be 233 (INITIAL_HEAP_SIZE)"
        );
    }

    // -----------------------------------------------------------------------
    // `procs` -- OTP 29.0.5 shape contract.
    //
    // OTP: erlang:system_info(procs) => binary starting with "=proc:<0.0.0>\n"
    // Prior state: DREAM raised badarg (no arm for the key -> None -> badarg).
    //
    // Tests written BEFORE the implementation (failing-first discipline).
    // -----------------------------------------------------------------------

    /// `erlang:system_info(procs)` must return a binary (not badarg).
    ///
    /// OTP 29.0.5 probe: the return type is a binary (`is_binary/1` == true).
    /// The binary starts with `=proc:` followed by the first process's PID in
    /// `<N.N.N>` format. Our test context spawns one process, so the binary
    /// must begin with `=proc:<`.
    #[test]
    fn procs_returns_binary_starting_with_proc_section_header() {
        // FAILING before the `procs` arm is added: si("procs") returns None
        // (-> badarg). After the fix it returns Some(binary).
        let t = si("procs")
            .expect("erlang:system_info(procs) must return Some -- prior state was badarg (None)");
        let ReprView::Binary(bytes) = t.view() else {
            panic!(
                "system_info(procs) must be a binary (OTP 29.0.5: binary starting \
                 with '=proc:<PID>'), got {t:?}"
            );
        };
        let text =
            std::str::from_utf8(bytes).expect("system_info(procs) binary must be valid UTF-8");
        assert!(
            text.contains("=proc:<"),
            "system_info(procs) binary must contain at least one '=proc:<PID>' \
             section header; got: {text:?}"
        );
        // The binary must start with the first proc section, not leading noise.
        assert!(
            text.starts_with("=proc:<"),
            "system_info(procs) binary must START with '=proc:<' (OTP 29.0.5 shape); \
             got: {text:?}"
        );
    }

    /// Each process block in the `procs` binary must carry the mandatory fields.
    ///
    /// OTP crash-dump format (authority: `erl_crash_dump.c::print_process_info`):
    ///   `State: <state>`
    ///   `Message queue length: <N>`
    ///   `Reductions: <N>`
    ///   `Stack+heap: <N>`
    ///
    /// These are the fields that tools like recon parse; missing any of them
    /// in a block causes a parse error or a crash.
    #[test]
    fn procs_binary_blocks_carry_mandatory_fields() {
        let t = si("procs")
            .expect("erlang:system_info(procs) must return Some (see procs_returns_binary test)");
        let ReprView::Binary(bytes) = t.view() else {
            panic!("system_info(procs) must be a binary, got {t:?}");
        };
        let text = std::str::from_utf8(bytes).expect("procs binary must be UTF-8");
        // The test ctx spawns exactly one process: verify its block.
        assert!(
            text.contains("State: "),
            "procs block must include 'State: ' field"
        );
        assert!(
            text.contains("Message queue length: "),
            "procs block must include 'Message queue length: ' field"
        );
        assert!(
            text.contains("Reductions: "),
            "procs block must include 'Reductions: ' field"
        );
        assert!(
            text.contains("Stack+heap: "),
            "procs block must include 'Stack+heap: ' field"
        );
    }

    // -----------------------------------------------------------------------
    // `check_io` -- OTP 29.0.5 shape contract.
    //
    // OTP: erlang:system_info(check_io) => list of proplists, each with 13
    //   keys: name, primary, kernel_poll, memory_size, total_poll_set_size,
    //   lazy_updates, pending_updates, batch_updates, concurrent_updates,
    //   fallback, max_fds, active_fds, poll_threads.
    //
    // Prior state: DREAM returned [] (empty list). This makes recon / observer
    //   code that calls hd(check_io) or iterates and reads keys misbehave.
    //
    // Tests written BEFORE the shape is fixed (failing-first discipline).
    // -----------------------------------------------------------------------

    /// `erlang:system_info(check_io)` must return a NON-EMPTY list.
    ///
    /// OTP 29.0.5: the list always has at least one poll-set entry. An empty
    /// list breaks `hd(erlang:system_info(check_io))` in observer / recon.
    #[test]
    fn check_io_returns_non_empty_list() {
        let t = si("check_io").expect("check_io must return Some");
        // FAILING before the fix: si("check_io") returned Term::nil() (empty).
        assert!(
            matches!(t.view(), ReprView::Cons(_, _)),
            "system_info(check_io) must be a NON-EMPTY list (OTP 29.0.5: at least \
             one poll-set proplist); prior state was [] which breaks recon/observer; \
             got {t:?}"
        );
    }

    /// Each entry in `check_io` must be a proplist with all 13 OTP keys.
    ///
    /// OTP 29.0.5 key set (verified by probe):
    ///   name, primary, kernel_poll, memory_size, total_poll_set_size,
    ///   lazy_updates, pending_updates, batch_updates, concurrent_updates,
    ///   fallback, max_fds, active_fds, poll_threads
    ///
    /// A missing key causes `proplists:get_value(Key, Entry)` to return
    /// `undefined`, which then causes downstream type errors in observer_cli
    /// and recon when arithmetic is attempted on `undefined`.
    #[test]
    fn check_io_entry_carries_all_otp_keys() {
        // FAILING before the fix: the empty list has no entry to check.
        let t = si("check_io").expect("check_io must return Some");
        // Extract the first entry (head of the list).
        let entry = match t.view() {
            ReprView::Cons(head, _) => head.clone(),
            _ => panic!("check_io must be a non-empty list, got {t:?}"),
        };
        // OTP 29.0.5 verified key set (authority: erl_unix_sys_io.c / erl_poll.c
        // `bld_poll_info` + live probe `proplists:get_keys(hd(erlang:system_info(check_io)))`).
        let required_keys = [
            "name",
            "primary",
            "kernel_poll",
            "memory_size",
            "total_poll_set_size",
            "lazy_updates",
            "pending_updates",
            "batch_updates",
            "concurrent_updates",
            "fallback",
            "max_fds",
            "active_fds",
            "poll_threads",
        ];
        for key in required_keys {
            assert!(
                proplist_find(&entry, key).is_some(),
                "check_io entry must carry the '{key}' key (OTP 29.0.5 shape); \
                 missing keys cause downstream type errors in observer_cli and recon"
            );
        }
    }

    /// `check_io` entry `max_fds` must be a positive integer.
    ///
    /// `max_fds` is used by observer_cli to display the fd ceiling; a zero or
    /// non-integer here causes display garbling.
    #[test]
    fn check_io_max_fds_is_positive_integer() {
        let t = si("check_io").expect("check_io must return Some");
        let entry = match t.view() {
            ReprView::Cons(head, _) => head.clone(),
            _ => panic!("check_io must be a non-empty list"),
        };
        let max_fds =
            proplist_find(&entry, "max_fds").expect("check_io entry must carry max_fds key");
        match max_fds.view() {
            ReprView::Int(n) => assert!(
                n > 0,
                "check_io max_fds must be a positive integer, got {n}"
            ),
            other => panic!("check_io max_fds must be an integer, got {other:?}"),
        }
    }
}
