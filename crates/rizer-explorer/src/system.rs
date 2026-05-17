//! `system` subcommand dispatch and renderers.
//!
//! Wraps `Session::{system_info_one, system_info, memory, statistics,
//! schedulers_online, nodes}`.

use std::io::Write;

use rizer_cluster::{
    Session,
    system::{MemorySnapshot, StatisticsKey, StatisticsValue, SystemInfoKey, SystemInfoValue},
};
use rizer_erldist_blocking::DistConnection;

use crate::args::{
    SystemInfoArgs, SystemMemoryArgs, SystemPeersArgs, SystemSchedulersArgs, SystemStatsArgs,
};
use crate::connect::open;
use crate::error::{CliError, EXIT_SUCCESS, session_error_to_cli};
use crate::render::{KeyValueTable, format_bytes};

// ---------------------------------------------------------------------------
// system info
// ---------------------------------------------------------------------------

/// Default curated keys for `system info` when no --key is given.
const DEFAULT_SYSTEM_INFO_KEYS: &[SystemInfoKey] = &[
    SystemInfoKey::SystemVersion,
    SystemInfoKey::OtpRelease,
    SystemInfoKey::ProcessCount,
    SystemInfoKey::Schedulers,
    SystemInfoKey::SchedulersOnline,
    SystemInfoKey::AtomCount,
];

/// Run `system info`.
pub fn run_info(args: &SystemInfoArgs, stdout: &mut dyn Write, stderr: &mut dyn Write) -> u8 {
    with_session(
        &args.conn,
        stderr,
        |session, _peer_creation, rpc_timeout| {
            if let Some(key_str) = &args.key {
                // Single-key mode.
                let key = parse_system_info_key(key_str)?;
                let value = session
                    .system_info_one(key, rpc_timeout)
                    .map_err(session_error_to_cli)?;
                writeln!(stdout, "{}", format_system_info_value(&value)).ok();
            } else {
                // Curated multi-key mode.
                let info = session
                    .system_info(DEFAULT_SYSTEM_INFO_KEYS, rpc_timeout)
                    .map_err(session_error_to_cli)?;
                let mut t = KeyValueTable::new();
                macro_rules! push_opt {
                    ($field:expr, $key:expr) => {
                        if let Some(v) = &$field {
                            t.push($key, v.to_string());
                        }
                    };
                }
                push_opt!(info.system_version, "system_version");
                push_opt!(info.otp_release, "otp_release");
                push_opt!(info.process_count, "process_count");
                push_opt!(info.schedulers, "schedulers");
                push_opt!(info.schedulers_online, "schedulers_online");
                push_opt!(info.atom_count, "atom_count");
                t.render(stdout).ok();
            }
            Ok(EXIT_SUCCESS)
        },
    )
}

fn parse_system_info_key(s: &str) -> Result<SystemInfoKey, CliError> {
    match s {
        "system_version" => Ok(SystemInfoKey::SystemVersion),
        "otp_release" => Ok(SystemInfoKey::OtpRelease),
        "process_count" => Ok(SystemInfoKey::ProcessCount),
        "process_limit" => Ok(SystemInfoKey::ProcessLimit),
        "port_count" => Ok(SystemInfoKey::PortCount),
        "port_limit" => Ok(SystemInfoKey::PortLimit),
        "schedulers" => Ok(SystemInfoKey::Schedulers),
        "schedulers_online" => Ok(SystemInfoKey::SchedulersOnline),
        "logical_processors" => Ok(SystemInfoKey::LogicalProcessors),
        "atom_count" => Ok(SystemInfoKey::AtomCount),
        "atom_limit" => Ok(SystemInfoKey::AtomLimit),
        _ => Err(CliError::usage(format!(
            "unknown system_info key {s:?}; valid keys: \
             system_version, otp_release, process_count, process_limit, \
             port_count, port_limit, schedulers, schedulers_online, \
             logical_processors, atom_count, atom_limit"
        ))),
    }
}

fn format_system_info_value(v: &SystemInfoValue) -> String {
    match v {
        SystemInfoValue::String(s) => s.clone(),
        SystemInfoValue::Integer(n) => n.to_string(),
        SystemInfoValue::UnsignedInteger(n) => n.to_string(),
        SystemInfoValue::Boolean(b) => b.to_string(),
        SystemInfoValue::EmuFlavor(f) => format!("{f:?}").to_lowercase(),
        SystemInfoValue::BuildKind(b) => format!("{b:?}").to_lowercase(),
        SystemInfoValue::LogicalProcessors(opt) => match opt {
            Some(n) => n.to_string(),
            None => "unknown".to_owned(),
        },
        SystemInfoValue::TimeOffset(t) => format!("{t:?}").to_lowercase(),
        SystemInfoValue::TimeWarpMode(t) => format!("{t:?}").to_lowercase(),
        SystemInfoValue::HeapSizes(sizes) => {
            let parts: Vec<String> = sizes.iter().map(|n| n.to_string()).collect();
            format!("[{}]", parts.join(", "))
        }
        SystemInfoValue::CpuQuota(opt) => match opt {
            Some(n) => n.to_string(),
            None => "unknown".to_owned(),
        },
        SystemInfoValue::DelayedNodeTableGc(opt) => match opt {
            Some(n) => n.to_string(),
            None => "infinity".to_owned(),
        },
        SystemInfoValue::DynamicTrace(dt) => format!("{dt:?}").to_lowercase(),
        SystemInfoValue::MultiScheduling(ms) => format!("{ms:?}").to_lowercase(),
        SystemInfoValue::TolerantTimeofday(b) => if *b { "enabled" } else { "disabled" }.to_owned(),
        SystemInfoValue::UpdateCpuInfo(b) => if *b { "changed" } else { "unchanged" }.to_owned(),
        SystemInfoValue::SystemLogger(sl) => format!("{sl:?}").to_lowercase(),
        SystemInfoValue::HaltFlushTimeout(opt) => match opt {
            Some(n) => n.to_string(),
            None => "infinity".to_owned(),
        },
        SystemInfoValue::OpaqueTerm(t) => format!("{t:?}"),
    }
}

// ---------------------------------------------------------------------------
// system memory
// ---------------------------------------------------------------------------

/// Run `system memory`.
pub fn run_memory(args: &SystemMemoryArgs, stdout: &mut dyn Write, stderr: &mut dyn Write) -> u8 {
    with_session(
        &args.conn,
        stderr,
        |session, _peer_creation, rpc_timeout| {
            let mem: MemorySnapshot = session.memory(rpc_timeout).map_err(session_error_to_cli)?;
            let mut t = KeyValueTable::new();

            macro_rules! push_bytes {
                ($field:expr, $key:expr) => {
                    if let Some(v) = $field {
                        t.push($key, format_bytes(v));
                    }
                };
            }

            push_bytes!(mem.total, "total");
            push_bytes!(mem.processes, "processes");
            push_bytes!(mem.processes_used, "processes_used");
            push_bytes!(mem.system, "system");
            push_bytes!(mem.atom, "atom");
            push_bytes!(mem.atom_used, "atom_used");
            push_bytes!(mem.binary, "binary");
            push_bytes!(mem.code, "code");
            push_bytes!(mem.ets, "ets");

            t.render(stdout).ok();
            Ok(EXIT_SUCCESS)
        },
    )
}

// ---------------------------------------------------------------------------
// system stats
// ---------------------------------------------------------------------------

/// Run `system stats`.
pub fn run_stats(args: &SystemStatsArgs, stdout: &mut dyn Write, stderr: &mut dyn Write) -> u8 {
    with_session(
        &args.conn,
        stderr,
        |session, _peer_creation, rpc_timeout| {
            let key = parse_statistics_key(&args.key)?;
            let value = session
                .statistics(key, rpc_timeout)
                .map_err(session_error_to_cli)?;
            render_statistics_value(&value, key, stdout);
            Ok(EXIT_SUCCESS)
        },
    )
}

fn parse_statistics_key(s: &str) -> Result<StatisticsKey, CliError> {
    match s {
        "run_queue" => Ok(StatisticsKey::RunQueue),
        "runtime" => Ok(StatisticsKey::Runtime),
        "wall_clock" => Ok(StatisticsKey::WallClock),
        "reductions" => Ok(StatisticsKey::Reductions),
        "scheduler_wall_time" => Ok(StatisticsKey::SchedulerWallTime),
        "garbage_collection" => Ok(StatisticsKey::GarbageCollection),
        "io" => Ok(StatisticsKey::Io),
        _ => Err(CliError::usage(format!(
            "unknown statistics key {s:?}; valid keys: \
             run_queue, runtime, wall_clock, reductions, \
             scheduler_wall_time, garbage_collection, io"
        ))),
    }
}

fn render_statistics_value(v: &StatisticsValue, key: StatisticsKey, out: &mut dyn Write) {
    match v {
        StatisticsValue::Integer(n) => {
            writeln!(out, "{}: {n}", key.atom_name()).ok();
        }
        StatisticsValue::Pair(total, since) => {
            let key_name = key.atom_name();
            writeln!(out, "{key_name}.total:      {total}").ok();
            writeln!(out, "{key_name}.since_last: {since}").ok();
        }
        StatisticsValue::GarbageCollection {
            number_gcs,
            words_reclaimed,
        } => {
            writeln!(out, "number_gcs:      {number_gcs}").ok();
            writeln!(out, "words_reclaimed: {words_reclaimed}").ok();
        }
        StatisticsValue::Io { input, output } => {
            writeln!(out, "input:  {}", format_bytes(*input)).ok();
            writeln!(out, "output: {}", format_bytes(*output)).ok();
        }
        StatisticsValue::SchedulerWallTime(opt) => match opt {
            Some(samples) => {
                for s in samples {
                    writeln!(out, "{s:?}").ok();
                }
            }
            None => {
                writeln!(out, "(scheduler wall-time tracking not enabled)").ok();
            }
        },
        StatisticsValue::IntegerList(ns) => {
            let parts: Vec<String> = ns.iter().map(|n| n.to_string()).collect();
            writeln!(out, "{}: [{}]", key.atom_name(), parts.join(", ")).ok();
        }
        StatisticsValue::MicrostateAccounting(opt) => match opt {
            Some(t) => {
                writeln!(out, "microstate_accounting: {t:?}").ok();
            }
            None => {
                writeln!(out, "microstate_accounting: (not enabled)").ok();
            }
        },
    }
}

// ---------------------------------------------------------------------------
// system schedulers
// ---------------------------------------------------------------------------

/// Run `system schedulers`.
pub fn run_schedulers(
    args: &SystemSchedulersArgs,
    stdout: &mut dyn Write,
    stderr: &mut dyn Write,
) -> u8 {
    with_session(
        &args.conn,
        stderr,
        |session, _peer_creation, rpc_timeout| {
            let n = session
                .schedulers_online(rpc_timeout)
                .map_err(session_error_to_cli)?;
            writeln!(stdout, "{n}").ok();
            Ok(EXIT_SUCCESS)
        },
    )
}

// ---------------------------------------------------------------------------
// system peers
// ---------------------------------------------------------------------------

/// Run `system peers`.
pub fn run_peers(args: &SystemPeersArgs, stdout: &mut dyn Write, stderr: &mut dyn Write) -> u8 {
    with_session(
        &args.conn,
        stderr,
        |session, _peer_creation, rpc_timeout| {
            let peers = session.nodes(rpc_timeout).map_err(session_error_to_cli)?;
            // Note: the result typically includes the rizer-explorer client itself
            // because by the time of this call it is a connected node.
            writeln!(
                stdout,
                "# Note: this list may include the rizer-explorer client node itself."
            )
            .ok();
            for peer in &peers {
                writeln!(stdout, "{}", peer.as_str()).ok();
            }
            Ok(EXIT_SUCCESS)
        },
    )
}

// ---------------------------------------------------------------------------
// Helper: open connection + session
// ---------------------------------------------------------------------------

fn with_session<F>(conn: &crate::args::ConnectionArgs, stderr: &mut dyn Write, f: F) -> u8
where
    F: FnOnce(&mut Session<DistConnection>, u32, std::time::Duration) -> Result<u8, CliError>,
{
    let (mut dist_conn, mut rpc, rpc_timeout) = match open(conn) {
        Ok(t) => t,
        Err(e) => {
            writeln!(stderr, "error: {e}").ok();
            return e.code;
        }
    };
    let peer_creation = dist_conn.peer().creation;
    let mut session = Session::new(&mut rpc, &mut dist_conn);
    match f(&mut session, peer_creation, rpc_timeout) {
        Ok(code) => code,
        Err(e) => {
            writeln!(stderr, "error: {e}").ok();
            e.code
        }
    }
}
