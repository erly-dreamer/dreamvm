//! Scheduler counts, async threads, atom table and the `+S/+A/+t` VM flags.

use super::*;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct SchedulerCounts {
    pub(super) total: usize,
    pub(super) online: usize,
}

/// Resolve the effective BEAM scheduler counts (`+S N:M`) for the
/// non-distributed daemon.
///
/// Precedence (highest wins):
/// 1. An explicit `+S` value on the command line.
/// 2. The `DREAM_SCHEDULERS` environment variable (an integer).
/// 3. The production default: `std::thread::available_parallelism()` (CPU
///    cores), matching C BEAM. If the OS cannot report parallelism, fall
///    back to 1.
///
/// A zero half selects its host default and a negative half subtracts from that
/// default. The resolved values must be in `1..=1024`, with online <= total;
/// invalid topology is a startup usage error rather than a silent clamp.
///
/// ## Test-build pin (fork-bomb guard)
///
/// At the production default (cores), a full `cargo test --workspace` would
/// boot ~90 daemon-spawn test binaries CONCURRENTLY, each a cores-thread VM ->
/// thousands of threads -> the test host SIGKILLs them (exit 144, OOM/CPU cap).
/// The cross-scheduler correctness paths only need N>1, not N=cores, so for a
/// DEBUG build (which is what `cargo test` spawns -- production daemons are
/// release builds) with neither `+S` nor `DREAM_SCHEDULERS` set, the default is
/// pinned to a MODEST `DEBUG_TEST_PIN` (2). This still exercises the
/// cross-scheduler routing the K-A 5/5b/5c/5d fixes target, without the
/// fork-bomb. It does NOT change the production (release) default, which stays
/// N=cores.
///
/// The reporting guard test needs to observe the real cores default, so
/// it sets `DREAM_SCHEDULERS_NO_TEST_PIN=1` to opt OUT of the debug pin (the
/// pin is the ONLY thing that env disables; the explicit-`+S` and
/// `DREAM_SCHEDULERS` precedence is unaffected).
#[cfg(test)]
pub(super) fn resolve_scheduler_counts(
    scheduler_count: Option<i32>,
    scheduler_online_count: Option<i32>,
) -> Result<SchedulerCounts, DaemonError> {
    resolve_scheduler_counts_with_percentages(scheduler_count, scheduler_online_count, None)
}

pub(super) fn resolve_scheduler_counts_with_percentages(
    scheduler_count: Option<i32>,
    scheduler_online_count: Option<i32>,
    percentages: Option<(u32, u32)>,
) -> Result<SchedulerCounts, DaemonError> {
    /// Modest N>1 default for unconfigured DEBUG (test) builds: enough to
    /// exercise the cross-scheduler paths, small enough to not fork-bomb a
    /// concurrent `cargo test --workspace`.
    const DEBUG_TEST_PIN: usize = 2;

    let env_count = std::env::var("DREAM_SCHEDULERS")
        .ok()
        .and_then(|v| v.trim().parse::<i32>().ok());
    // Debug builds (cargo test) pin to a modest N>1 unless the caller opts out
    // -- the guard test sets DREAM_SCHEDULERS_NO_TEST_PIN to see the real
    // cores default. Release (production) builds always use cores.
    let no_test_pin = std::env::var_os("DREAM_SCHEDULERS_NO_TEST_PIN").is_some();
    let host_default = if cfg!(debug_assertions)
        && !no_test_pin
        && scheduler_count.is_none()
        && scheduler_online_count.is_none()
        && env_count.is_none()
    {
        DEBUG_TEST_PIN
    } else {
        std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(1)
            .max(1)
    };

    let total_spec = scheduler_count.or(env_count);
    let resolve_half = |label: &str, spec: Option<i32>| -> Result<usize, DaemonError> {
        let resolved = match spec {
            None | Some(0) => host_default as i64,
            Some(n) if n > 0 => n as i64,
            Some(n) => host_default as i64 + n as i64,
        };
        if !(1..=1024).contains(&resolved) {
            return Err(DaemonError::usage(format!(
                "+S: resolved {label} count must be between 1 and 1024, got {resolved}"
            )));
        }
        Ok(resolved as usize)
    };

    let mut total = resolve_half("scheduler", total_spec)?;
    // OTP's bare `+S N` keeps the current/default online count, capped by the
    // new total. An explicit M (including zero or a negative offset) resolves
    // independently against the host's default online count.
    let mut online = match scheduler_online_count {
        Some(spec) => resolve_half("online scheduler", Some(spec))?,
        None => host_default.min(total),
    };

    if let Some((p_tot, p_onln)) = percentages {
        total = (total * p_tot as usize / 100).max(1);
        online = (online * p_onln as usize / 100).max(1);
        if total > 1024 {
            return Err(DaemonError::usage(format!(
                "+SP: resolved scheduler count ({total}) cannot exceed 1024"
            )));
        }
    }

    if online > total {
        return Err(DaemonError::usage(format!(
            "+S: online scheduler count ({online}) cannot exceed total schedulers ({total})"
        )));
    }

    Ok(SchedulerCounts { total, online })
}

pub(super) fn resolve_dirty_cpu_scheduler_counts(
    normal_total: usize,
    normal_online: usize,
    dirty_cpu: Option<i32>,
    dirty_cpu_online: Option<i32>,
    percentages: Option<(u32, u32)>,
) -> Result<(usize, usize), DaemonError> {
    let mut total = match dirty_cpu {
        None | Some(0) => normal_total,
        Some(n) if n > 0 => n as usize,
        Some(n) => {
            let offset = normal_total as i64 + n as i64;
            if offset < 1 {
                return Err(DaemonError::usage(format!(
                    "+SDcpu: dirty CPU scheduler count ({offset}) must be at least 1"
                )));
            }
            offset as usize
        }
    };
    if !(1..=1024).contains(&total) {
        return Err(DaemonError::usage(format!(
            "+SDcpu: dirty CPU scheduler count ({total}) must be between 1 and 1024"
        )));
    }
    let mut online = match dirty_cpu_online {
        Some(0) => normal_online,
        Some(n) if n > 0 => n as usize,
        Some(n) => {
            let offset = normal_online as i64 + n as i64;
            if offset < 1 {
                return Err(DaemonError::usage(format!(
                    "+SDcpu: dirty CPU scheduler online count ({offset}) must be at least 1"
                )));
            }
            offset as usize
        }
        None if dirty_cpu.is_some() => total.min(normal_online),
        None => normal_online,
    };
    if !(1..=1024).contains(&online) {
        return Err(DaemonError::usage(format!(
            "+SDcpu: dirty CPU scheduler online count ({online}) must be between 1 and 1024"
        )));
    }
    if online > total {
        return Err(DaemonError::usage(format!(
            "+SDcpu: dirty CPU scheduler online count ({online}) cannot exceed total dirty CPU schedulers ({total})"
        )));
    }

    if let Some((p_tot, p_onln)) = percentages {
        total = (total * p_tot as usize / 100).max(1);
        online = (online * p_onln as usize / 100).max(1);
        if online > total {
            return Err(DaemonError::usage(format!(
                "+SDPcpu: dirty CPU scheduler online count ({online}) cannot exceed total dirty CPU schedulers ({total})"
            )));
        }
    }

    // OTP erl_init.c:1188-1201 clamps dirty CPU schedulers to normal schedulers.
    total = total.min(normal_total).max(1);
    online = online.min(normal_online).min(total).max(1);

    Ok((total, online))
}

/// Apply cgroup v2 memory-limit-aware default caps for max_processes.
///
/// Only takes effect when the operator has NOT explicitly supplied `+P` in
/// `vm.args` or the inline erl_flags -- an explicit flag wins (highest
/// precedence). When the cgroup limit is absent or cannot be read, this is a
/// no-op (the scheduler keeps its built-in OTP defaults).
///
/// These thresholds are DREAM-specific advisories. OTP uses its fixed default
/// process limit unless `+P` explicitly changes it.
pub(super) fn apply_cgroup_advisory_defaults(
    scheduler: &mut Scheduler,
    args: &DaemonArgs,
    effective_vm_args: Option<&Path>,
    memory_limit: Option<dreamvm_config::MemoryLimit>,
) -> Result<(), DaemonError> {
    use dreamvm_config::{advisory_max_processes, parse_vm_flags};

    // Check whether an explicit +P was supplied. Atom selection has already
    // happened before scheduler construction.
    let mut collected_flags: Vec<erly_config::VmFlag> = Vec::new();
    if let Some(path) = effective_vm_args
        && let Ok(parsed) = read_vm_args(path)
    {
        collected_flags.extend(parsed.flags);
    }
    if !args.erl_flags.is_empty() {
        collected_flags.extend(erl_flags_to_vm_args(&args.erl_flags).flags);
    }
    let synthetic = erly_config::VmArgs {
        flags: collected_flags,
    };
    let (vm_flags, _) = parse_vm_flags(&synthetic);
    // Explicit +P already applied in configure_vm_flags; skip advisory.
    if vm_flags.max_processes.is_some() {
        return Ok(());
    }

    // Log what we found so operators can see the limit at startup.
    match memory_limit {
        Some(dreamvm_config::MemoryLimit::Bytes(b)) => {
            tracing::info!(
                memory_max_bytes = b,
                "cgroup v2 memory limit detected; applying advisory resource defaults"
            );
        }
        Some(dreamvm_config::MemoryLimit::Unlimited) => {
            tracing::debug!("cgroup v2 memory.max = max (no limit); using OTP defaults");
        }
        None => {
            tracing::debug!(
                "cgroup v2 memory limit not available (non-Linux, no cgroup v2, or read denied); \
                 using OTP defaults"
            );
        }
    }

    // Apply the advisory max_processes cap when the limit warrants it.
    let advisory = advisory_max_processes(memory_limit);
    if advisory < 1_048_576 {
        scheduler.set_max_processes(advisory);
        tracing::info!(
            max_processes = advisory,
            "cgroup advisory: max_processes capped for container memory limit"
        );
    }

    Ok(())
}

/// Extract the `+A N` async-thread count from the daemon args before the tokio
/// runtime is constructed.
///
/// This must run before `tokio::runtime::Builder::build()` because
/// `worker_threads` is a constructor argument, not a runtime-reconfiguration
/// API. The full VmFlags application (including logging and scheduler wiring)
/// happens later in `configure_vm_flags` once the scheduler is live; this
/// function only extracts the single value needed at runtime-construction time.
///
/// Returns `None` when `+A` is absent (tokio picks its own default).
pub(super) fn extract_async_threads(
    args: &DaemonArgs,
    effective_vm_args: Option<&Path>,
) -> Option<u32> {
    use dreamvm_config::parse_vm_flags;

    let mut collected_flags: Vec<erly_config::VmFlag> = Vec::new();

    if let Some(loaded) = &args.loaded_vm_args {
        collected_flags.extend(loaded.flags.clone());
    } else if let Some(path) = effective_vm_args
        && let Ok(parsed) = read_vm_args(path)
    {
        collected_flags.extend(parsed.flags);
    }
    if let Some(parsed) = &args.parsed_erl_flags {
        collected_flags.extend(parsed.flags.clone());
    } else if !args.erl_flags.is_empty() {
        collected_flags.extend(erl_flags_to_vm_args(&args.erl_flags).flags);
    }

    let synthetic = erly_config::VmArgs {
        flags: collected_flags,
    };
    let (vm_flags, _) = parse_vm_flags(&synthetic);
    vm_flags.async_threads
}

/// Resolve the runtime's actual async-worker count before construction.
///
/// OTP's `erl_init.c` takes the inherited `ERL_THREAD_POOL_SIZE`, then applies
/// an explicit `+A` override. The environment value uses C `atoi` prefix
/// parsing and is clamped after flag processing; an explicit out-of-range +A
/// is a launch error. The VM environment overlay also contains erlexec `-env`
/// assignments and takes precedence over the inherited host environment.
pub(super) fn resolved_async_threads(
    args: &DaemonArgs,
    effective_vm_args: Option<&Path>,
) -> Result<usize, DaemonError> {
    if let Some(requested) = extract_async_threads(args, effective_vm_args) {
        if !(1..=1024).contains(&requested) {
            return Err(DaemonError::usage(format!(
                "bad number of async threads {requested} (+A accepts 1..1024)"
            )));
        }
        return Ok(requested as usize);
    }
    let overlay = args.beam_env_set.iter().rev().find_map(|entry| {
        entry
            .split_once('=')
            .and_then(|(key, value)| (key == "ERL_THREAD_POOL_SIZE").then_some(value))
    });
    let inherited = if args.beam_env == BeamEnvMode::Inherit {
        std::env::var("ERL_THREAD_POOL_SIZE").ok()
    } else {
        None
    };
    let configured = overlay.or(inherited.as_deref());
    Ok(configured.map_or(1, otp_async_threads_from_env))
}

/// Match the part of `atoi` relevant to OTP's clamped async-thread setting.
pub(super) fn otp_async_threads_from_env(value: &str) -> usize {
    let mut bytes = value.trim_ascii_start().bytes();
    let first = bytes.next();
    let negative = first == Some(b'-');
    let digits = match first {
        Some(b'-' | b'+') => bytes,
        Some(_) => value.trim_ascii_start().bytes(),
        None => return 1,
    };
    let mut count = 0usize;
    let mut saw_digit = false;
    for digit in digits.take_while(u8::is_ascii_digit) {
        saw_digit = true;
        count = count
            .saturating_mul(10)
            .saturating_add(usize::from(digit - b'0'));
    }
    if negative || !saw_digit {
        1
    } else {
        count.clamp(1, 1024)
    }
}

/// Extract the `+t N` atom-table size from the daemon args before the scheduler
/// is constructed.
///
/// `+t` must be parsed pre-boot so [`configured_atom_table`] can receive the
/// operator-supplied cap. OTP's `erl_init.c::process_runtime_flags` sets
/// `atom_table_size` before `erts_atom_table_init` is called; DREAM mirrors this
/// by extracting `+t` before scheduler construction.
///
/// Returns `None` when `+t` is absent (use `AtomTable::default()`).
pub(super) fn extract_atom_table_size(
    args: &DaemonArgs,
    effective_vm_args: Option<&Path>,
) -> Option<u64> {
    use dreamvm_config::parse_vm_flags;

    let mut collected_flags: Vec<erly_config::VmFlag> = Vec::new();

    if let Some(loaded) = &args.loaded_vm_args {
        collected_flags.extend(loaded.flags.clone());
    } else if let Some(path) = effective_vm_args
        && let Ok(parsed) = read_vm_args(path)
    {
        collected_flags.extend(parsed.flags);
    }
    if let Some(parsed) = &args.parsed_erl_flags {
        collected_flags.extend(parsed.flags.clone());
    } else if !args.erl_flags.is_empty() {
        collected_flags.extend(erl_flags_to_vm_args(&args.erl_flags).flags);
    }

    let synthetic = erly_config::VmArgs {
        flags: collected_flags,
    };
    let (vm_flags, _) = parse_vm_flags(&synthetic);
    vm_flags.atom_table_size
}

/// Immutable resource decisions made before the VM and scheduler are built.
pub(super) struct VmResourceSnapshot {
    pub(super) atom_table: AtomTable,
    pub(super) memory_limit: Option<dreamvm_config::MemoryLimit>,
    pub(super) memory_accounting: dreamvm_alloc::VmAccounting,
}

/// Builds the VM atom table from an explicit `+t` value or the cgroup advisory.
///
/// OTP rejects values below `MIN_ATOM_TABLE_SIZE` instead of silently changing
/// them. DREAM follows that startup contract and additionally rejects values
/// which do not fit its 24-bit immediate atom representation.
pub(super) fn configured_atom_table(
    requested: Option<u64>,
    memory_limit: Option<dreamvm_config::MemoryLimit>,
) -> Result<AtomTable, DaemonError> {
    let requested =
        requested.unwrap_or_else(|| dreamvm_config::advisory_atom_table_size(memory_limit));
    let capacity = u32::try_from(requested).map_err(|_| invalid_atom_table_size(requested))?;
    let limit = AtomLimit::new(capacity).map_err(|_| invalid_atom_table_size(requested))?;
    Ok(AtomTable::with_limit(limit))
}

pub(super) fn invalid_atom_table_size(requested: u64) -> DaemonError {
    DaemonError::usage(format!(
        "bad atom table size {requested}; expected {}..={}",
        AtomLimit::MIN,
        AtomLimit::MAX,
    ))
}

/// Parse `+`-prefixed VM-capacity flags from the `--vm-args` file and inline
/// erl_flags tokens, then apply what the scheduler honours today.
///
/// Design: warn-and-continue on unrecognised `+` flags. An operator typo in
/// `vm.args` (`+PP` instead of `+P`) must not kill a running node; it must be
/// visible. `tracing::warn!` emits a structured log line at the level most
/// operators monitor, and the node keeps starting.
///
/// Subsystem wiring status per flag:
///
/// | Flag       | Wired today?                                               |
/// |------------|------------------------------------------------------------|
/// | `+P`       | Yes. Wires into the shared ProcessState admission limit.  |
/// | `+Q`       | Yes. Wires into `PortTable::set_max_ports`.                |
/// | `+S`       | Yes. Selects the runtime BEAM scheduler count.             |
/// | `+t`       | Yes. Wired at scheduler construction via `extract_atom_table_size`. |
/// | `+A`       | Yes. Wired at runtime construction in `run_inner`.         |
/// | `+zdbbl`   | Yes. Wires into `set_dist_buf_busy_limit`.                 |
/// | `+D`       | Yes. Enables this VM's selected debugger capability.       |
/// | `+JPcover` | Yes. Sets the VM-wide coverage mode.                       |
/// | `+Bd/i/c`  | No. Logged; Ctrl-C handler shape fixed at v0.5.            |
/// | `+W`       | Yes. Sets the legacy `error_logger` warning map.           |
pub(super) fn configure_vm_flags(
    scheduler: &mut Scheduler,
    args: &DaemonArgs,
    effective_vm_args: Option<&Path>,
) -> Result<(), DaemonError> {
    use dreamvm_config::{parse_vm_flags_checked, report_unrecognized_vm_flags};

    let mut collected_flags: Vec<erly_config::VmFlag> = Vec::new();

    if let Some(loaded) = &args.loaded_vm_args {
        collected_flags.extend(loaded.flags.clone());
    } else if let Some(path) = effective_vm_args {
        // Expand nested -args_file chains so all +flags from the full tree are
        // visible to parse_vm_flags (same expansion every other vm.args reader
        // uses above).
        let parsed = read_vm_args(path)?;
        collected_flags.extend(parsed.flags);
    }
    if !args.erl_flags.is_empty() {
        collected_flags.extend(inline_runtime_vm_flags(&args.erl_flags));
    }

    let synthetic = erly_config::VmArgs {
        flags: collected_flags,
    };
    let (vm_flags, unknown) = parse_vm_flags_checked(&synthetic)
        .map_err(|error| DaemonError::usage(error.to_string()))?;
    let settings = scheduler.vm_settings();

    // Warn (or fail in strict mode) on unrecognised `+` flags before applying.
    // In normal mode each unknown flag is logged at WARN and the node keeps
    // starting; with DREAM_STRICT_VM_FLAGS=1 the first unknown flag is a hard
    // error so operator typos are caught before the node starts.
    report_unrecognized_vm_flags(&unknown).map_err(|e| DaemonError::usage(e.to_string()))?;

    // OTP's exact +D bit is installed before the first BEAM dispatch slot.
    scheduler
        .vm_registries()
        .set_debugger_enabled(vm_flags.debugger_enabled);
    if let Some(line_breakpoints) = vm_flags.debugger_line_breakpoints {
        scheduler
            .vm_registries()
            .set_debugger_line_breakpoints(line_breakpoints);
    }
    scheduler.refresh_activated_debugger_instrumentation();
    if let Some(mode) = vm_flags.coverage_mode {
        let term_mode = match mode {
            dreamvm_config::VmCoverageMode::None => dreamvm_term::CoverageMode::None,
            dreamvm_config::VmCoverageMode::Function => dreamvm_term::CoverageMode::Function,
            dreamvm_config::VmCoverageMode::FunctionCounters => {
                dreamvm_term::CoverageMode::FunctionCounters
            }
            dreamvm_config::VmCoverageMode::Line => dreamvm_term::CoverageMode::Line,
            dreamvm_config::VmCoverageMode::LineCounters => {
                dreamvm_term::CoverageMode::LineCounters
            }
        };
        scheduler.vm_registries().set_coverage_mode(term_mode);
        scheduler.refresh_activated_coverage_mode();
    }

    // `+S`: scheduler count wins over `dream.toml [scheduler] schedulers` when
    // supplied on the command line (the highest-precedence source). It flows into
    // `config.scheduler.scheduler_count` (see `vm_config.rs`), which the
    // non-distributed serve path turns into an N-thread `SchedulerSet`
    // (`drive_scheduler_until_signal`). Logged here at the parse point for
    // operator visibility; the actual N-thread spawn happens later.
    if let Some(n) = vm_flags.schedulers {
        tracing::info!(
            schedulers = n,
            schedulers_online = ?vm_flags.schedulers_online,
            "+S: BEAM scheduler startup counts set"
        );
    } else if let Some(n) = vm_flags.schedulers_online {
        tracing::info!(
            schedulers_online = n,
            "+S: initial online scheduler count set"
        );
    }

    // +P: wire into the ProcessState admission limit.
    // OTP source: `erl_process.c::create_process` checks `erts_max_processes`.
    if let Some(n) = vm_flags.max_processes {
        let limit = n.min(u32::MAX as u64) as u32;
        scheduler.set_max_processes(limit);
        tracing::info!(max_processes = limit, "+P: process limit set");
    }
    if let Some(binding) = vm_flags.scheduler_bind_type.as_ref() {
        use dreamvm_config::SchedulerBindType as Binding;
        let policy = match binding {
            Binding::Unbound => "unbound",
            Binding::DefaultBind => "default_bind",
            Binding::Spread => "spread",
            Binding::ProcessorSpread => "processor_spread",
            Binding::ThreadSpread => "thread_spread",
            Binding::ThreadNoNodeProcessorSpread => "thread_no_node_processor_spread",
            Binding::NoNodeProcessorSpread => "no_node_processor_spread",
            Binding::NoNodeThreadSpread => "no_node_thread_spread",
            Binding::NoSpread => "no_spread",
        };
        let strict = synthetic
            .flags
            .iter()
            .rev()
            .find_map(|flag| {
                if flag.name.starts_with("+stbt") {
                    Some(false)
                } else if flag.name.starts_with("+sbt") {
                    Some(true)
                } else {
                    None
                }
            })
            .unwrap_or(true);
        dreamvm_sched::affinity::configure_boot_binding(&scheduler.vm_registries(), policy, strict)
            .map_err(|error| {
                DaemonError::usage(format!("scheduler CPU binding is unavailable: {error:?}"))
            })?;
    }
    // +Q: wire into the PortTable limit.
    // OTP source: `io.c::erts_init_io` sets `port_tab_size` from the +Q value.
    if let Some(n) = vm_flags.max_ports {
        let limit = n.min(u32::MAX as u64) as u32;
        scheduler.port_table_mut().set_max_ports(limit);
        tracing::info!(max_ports = limit, "+Q: port-table limit set");
    }
    // +t: the atom-table cap is wired at scheduler-construction time in
    // `run_node` via `extract_atom_table_size` (before scheduler construction).
    // Log here to confirm the value was received; the actual cap was already
    // applied at boot.
    if let Some(n) = vm_flags.atom_table_size {
        tracing::debug!(
            atom_table_size = n,
            "+t: atom table cap was applied at scheduler construction (extract_atom_table_size)"
        );
    }
    // +A: the tokio worker thread count is wired at runtime-construction time
    // in `run_inner` (before `block_on`); log here to confirm the value was
    // received and applied.
    if let Some(n) = vm_flags.async_threads {
        let clamped = n.clamp(1, 1024);
        tracing::info!(
            async_threads = clamped,
            "+A: tokio worker thread count (applied at runtime construction)"
        );
    }
    // +e: wire into the ETS registry limit.
    if let Some(n) = vm_flags.max_tables {
        scheduler.set_max_ets_tables(n);
        tracing::info!(max_tables = n, "+e: ETS table limit set");
    }

    if let Some(delay) = vm_flags.node_table_gc_delay {
        let seconds = match delay {
            dreamvm_config::NodeTableGcDelay::Seconds(seconds) => Some(seconds),
            dreamvm_config::NodeTableGcDelay::Infinity => None,
        };
        scheduler.vm_registries().set_node_table_gc_delay(seconds);
    }

    // +zdbbl: stored in bytes in VmFlags (parse_vm_flags multiplied by 1024).
    // Threaded into the scheduler's SchedulerInfo so system_info returns it.
    if let Some(n) = vm_flags.dist_buf_busy_limit {
        scheduler.set_dist_buf_busy_limit(n);
        tracing::info!(
            dist_buf_busy_limit_bytes = n,
            "+zdbbl: dist buffer busy limit set"
        );
    }
    if let Some(mode) = vm_flags.break_mode {
        tracing::info!(
            mode = ?mode,
            "+Bd/+Bi/+Bc flag accepted; Ctrl-C handler shape is fixed at v0.5"
        );
    }
    // +W w|i|e: the `error_logger` warning-map mode, read back by
    // `error_logger:warning_map/0` (and consulted by
    // `error_logger:maybe_map_warnings/3` to remap warning reports to
    // error/info). OTP source: `erl_init.c::erl_start` `case 'W'` ->
    // `erts_error_logger_warnings`; `erl_bif_info.c::error_logger_warning_map_0`.
    if let Some(w) = vm_flags.warning_map {
        use dreamvm_config::WarningMap;
        let mode = match w {
            WarningMap::Warning => dreamvm_resources::vm_settings::WarningMapMode::Warning,
            WarningMap::Info => dreamvm_resources::vm_settings::WarningMapMode::Info,
            WarningMap::Error => dreamvm_resources::vm_settings::WarningMapMode::Error,
        };
        settings.set_warning_map(mode);
        tracing::info!(warning_map = ?w, "+W: error_logger warning-map mode set");
    }

    // +fnl / +fnu[wie] / +fna[wie]: install the filename encoding the
    // boot path resolved, so `file:native_name_encoding/0` reports it.
    //
    // OTP resolves the request to a concrete encoding in
    // `erts_init_sys_common_misc`: `l` -> latin1, `u` -> utf8, `a` ->
    // a locale probe (utf8 on a UTF-8 locale, else latin1). On macOS, Windows,
    // and Android, the no-flag default is UTF-8 without probing locale.
    // DREAM installs the concrete value for `+fnl`/`+fnu` (and no-flag on
    // macOS/Windows/Android), and leaves the override unset for `+fna`
    // (and no-flag on other platforms), so the BIF's locale probe runs --
    // byte-identical to OTP's `ERL_FILENAME_UNKNOWN` auto path.
    match vm_flags.filename_encoding {
        Some(dreamvm_config::FilenameEncoding::Latin1) => {
            settings.set_native_name_encoding(Some(
                dreamvm_resources::vm_settings::NativeNameEncoding::Latin1,
            ));
            tracing::info!("+fnl: filename encoding set to latin1");
        }
        Some(dreamvm_config::FilenameEncoding::Utf8) => {
            settings.set_native_name_encoding(Some(
                dreamvm_resources::vm_settings::NativeNameEncoding::Utf8,
            ));
            tracing::info!("+fnu: filename encoding set to utf8");
        }
        Some(dreamvm_config::FilenameEncoding::Auto) => {
            // Leave the override unset: native_name_encoding/0 falls back to the
            // locale probe, OTP's ERL_FILENAME_UNKNOWN auto resolution.
            settings.set_native_name_encoding(None);
            tracing::info!("+fna: filename encoding auto (locale-detected)");
        }
        None => {
            #[cfg(any(target_os = "macos", target_os = "windows", target_os = "android"))]
            {
                settings.set_native_name_encoding(Some(
                    dreamvm_resources::vm_settings::NativeNameEncoding::Utf8,
                ));
            }
        }
    }

    // The `w|i|e` warning-mode suffix on `+fnu`/`+fna` governs how a filename
    // that cannot be decoded under the active encoding is surfaced by
    // `file:list_dir/1`: `w`/`i` skip the entry (the OTP default), `e` fails the
    // whole call with `{error, {no_translation, RawName}}`. OTP bakes it into an
    // ERTS static at boot (`erl_init.c` `warning_type`); DREAM installs it into
    // `dreamvm-bif-file`, where `list_dir` rendering reads it. `+fnl` and the
    // no-flag case carry no mode (None) -> the warn-and-skip default is
    // unchanged.
    match vm_flags.filename_warning_mode {
        Some(dreamvm_config::FilenameWarningMode::Warning) => {
            settings.set_filename_warning_mode(Some(
                dreamvm_resources::vm_settings::FilenameWarningMode::Warning,
            ));
            tracing::info!("+fn.w: filename warning mode set to warning (skip)");
        }
        Some(dreamvm_config::FilenameWarningMode::Ignore) => {
            settings.set_filename_warning_mode(Some(
                dreamvm_resources::vm_settings::FilenameWarningMode::Ignore,
            ));
            tracing::info!("+fn.i: filename warning mode set to ignore (silent skip)");
        }
        Some(dreamvm_config::FilenameWarningMode::Error) => {
            settings.set_filename_warning_mode(Some(
                dreamvm_resources::vm_settings::FilenameWarningMode::Error,
            ));
            tracing::info!("+fn.e: filename warning mode set to error (no_translation)");
        }
        None => {}
    }

    // +pc latin1|unicode: install the node-wide printable-character range so
    // `io:printable_range/0` reports it and the `~tp`/`~tP` string-vs-list
    // heuristic honours it. OTP fixes this once at boot (`erl_init.c`) and
    // defaults to latin1; with no `+pc` flag the global stays latin1, so plain
    // `~p` output (logs, crash reports) is byte-for-byte OTP-faithful.
    match vm_flags.printable_range {
        Some(dreamvm_config::PrintableRange::Unicode) => {
            settings.set_printable_range(dreamvm_resources::vm_settings::PrintableRange::Unicode);
            tracing::info!("+pc unicode: printable range set to unicode");
        }
        Some(dreamvm_config::PrintableRange::Latin1) => {
            settings.set_printable_range(dreamvm_resources::vm_settings::PrintableRange::Latin1);
            tracing::info!("+pc latin1: printable range set to latin1");
        }
        None => {}
    }

    // +C is consumed by the original clock constructor before scheduler
    // construction. Runtime flag application does not mutate clock policy.

    // standard_io / standard_error default encoding: OTP 29 defaults the device
    // to `unicode` when the host's *installed* LC_CTYPE locale has a UTF-8
    // codeset, else `latin1` (`prim_tty:unicode/1` -> setlocale + nl_langinfo).
    // This is independent of `+fnl`/`+fnu` (the filename-encoding flag above);
    // it keys purely off the live locale codeset. Probe it once at boot and
    // install the resolved default so `io:getopts(standard_io)` and the
    // `~ts`/`io:put_chars` down-coding path match C BEAM. The probe is safe (it
    // shells `locale charmap`, which drives the same glibc setlocale path);
    // when the probe is unavailable the default stays `latin1` (the OTP value
    // for the POSIX / no-locale case).
    let stdio_unicode = host_locale_codeset_is_utf8();
    // (1) Rust BIF-intercept fast path (io:format/1,2 to a self-GL, getopts
    //     defaults computed Rust-side).
    let stdio_encoding = if stdio_unicode {
        dreamvm_resources::vm_settings::StdioEncoding::Unicode
    } else {
        dreamvm_resources::vm_settings::StdioEncoding::Latin1
    };
    settings.set_stdio_encoding(stdio_encoding);
    scheduler
        .set_stdio_default_encoding_key(stdio_encoding)
        .map_err(|error| DaemonError::load(error.to_string()))?;
    // (2) The no-TTY `dreamvm_user_io` server (the `-noshell` standard_io /
    //     standard_error / user server) reads its default encoding from this
    //     persistent_term at start -- the same Rust->Erlang boot seam the loader
    //     config uses (`dreamvm_sched::ensure_prim_loader_config`).
    //     `latin1`/`unicode` atoms.
    tracing::info!(
        unicode = stdio_unicode,
        "standard_io/standard_error default encoding resolved from host locale codeset"
    );

    // v0.6 backlog: remaining VmFlags fields not yet fully wired:
    //   +Q -> port-table max-capacity constructor arg
    //   +S -> scheduler thread count (pool construction)
    //   +Bd/i/c -> SIGINT handler installation at daemon startup
    //   +W -> port warning mode on PortTable
    // (NOTE: +t is wired -- applied pre-boot by extract_atom_table_size)
    Ok(())
}

/// Return the inline flags that belong to the VM runtime itself.
///
/// The launcher rewrites terminal `-S` to `++S` so later erlexec-compatible
/// passes can distinguish it from the scheduler-count `+S` flag. Its module
/// and arguments are init actions, not VM settings, so do not feed that
/// private marker to the generic `+`-flag validator. Flags read from an actual
/// `vm.args` file are intentionally left alone: a literal `++S` there remains
/// an operator-visible unknown flag.
pub(super) fn inline_runtime_vm_flags(tokens: &[String]) -> Vec<erly_config::VmFlag> {
    erl_flags_to_vm_args(tokens)
        .flags
        .into_iter()
        .filter(|flag| flag.name != "++S")
        .collect()
}

/// Probe whether the host's active locale codeset is UTF-8, mirroring OTP's
/// `prim_tty:unicode/1` gate (`setlocale(LC_CTYPE, "") + nl_langinfo(CODESET)`).
///
/// `dreamvm-cli` is `#![forbid(unsafe_code)]`, so it cannot call libc directly.
/// Instead it shells the POSIX `locale charmap` utility, which performs exactly
/// that glibc query: it returns the codeset of the *installed* locale resolved
/// from `LC_ALL`/`LC_CTYPE`/`LANG`. The installed check is what distinguishes a
/// valid `C.UTF-8` (-> `UTF-8`) from a named-but-uninstalled `en_US.UTF-8`
/// (-> the C codeset `ANSI_X3.4-1968`, with a warning on stderr) -- matching
/// OTP, which keys off `setlocale` succeeding rather than the `LANG` string.
///
/// Returns `false` (latin1 default) when `locale` is absent or the codeset is
/// not UTF-8 -- the conservative OTP value for the POSIX / no-locale case.
pub(super) fn host_locale_codeset_is_utf8() -> bool {
    let Ok(out) = std::process::Command::new("locale").arg("charmap").output() else {
        // `locale` not on PATH (e.g. a minimal musl container): default latin1.
        return false;
    };
    let codeset = String::from_utf8_lossy(&out.stdout);
    let codeset = codeset.trim().to_ascii_uppercase();
    // glibc reports `UTF-8`; be lenient about the hyphen for other libcs.
    codeset == "UTF-8" || codeset == "UTF8"
}
