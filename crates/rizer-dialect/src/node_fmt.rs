//! Pid, Port, and Ref rendering per dialect.

use std::fmt;

use rizer_symbols::{NodeName, Pid, Port, Ref};

use crate::Dialect;

/// Return `true` if `pid.node()` refers to the local node.
///
/// A pid is local when its node atom matches either:
/// - the full `name@host` atom of `local_node` (distributed pids carry the
///   full atom per `erts/emulator/beam/external.c:2967` and
///   `erl_node_tables.h:136`), or
/// - the literal `"nonode@nohost"` (OTP's standard non-distributed name).
fn pid_is_local(pid: &Pid, local_node: Option<&NodeName>) -> bool {
    if pid.node().as_str() == "nonode@nohost" {
        return true;
    }
    if let Some(n) = local_node {
        return pid.node().as_str() == n.as_str();
    }
    false
}

/// Render `pid` in `dialect` into `f`.
pub(crate) fn fmt_pid(
    f: &mut fmt::Formatter<'_>,
    dialect: Dialect,
    pid: &Pid,
    local_node: Option<&NodeName>,
) -> fmt::Result {
    let is_local = pid_is_local(pid, local_node);
    match dialect {
        Dialect::Erlang | Dialect::Gleam => {
            // Erlang shell form: `<0.id.serial>` for local, `<node.id.serial>`
            // for remote. Gleam uses Erlang-form fallback at v0.1 per ADR 0021.
            if is_local {
                write!(f, "<0.{}.{}>", pid.id(), pid.serial())
            } else {
                write!(f, "<{}.{}.{}>", pid.node(), pid.id(), pid.serial())
            }
        }
        Dialect::Elixir => {
            // Elixir iex form: `#PID<0.id.serial>` for local,
            // `#PID<node.id.serial>` for remote.
            if is_local {
                write!(f, "#PID<0.{}.{}>", pid.id(), pid.serial())
            } else {
                write!(f, "#PID<{}.{}.{}>", pid.node(), pid.id(), pid.serial())
            }
        }
    }
}

/// Render `port` in `dialect` into `f`.
///
/// All three dialects use `#Port<node.id>` at v0.1.
pub(crate) fn fmt_port(
    f: &mut fmt::Formatter<'_>,
    _dialect: Dialect,
    port: &Port,
    _local_node: Option<&NodeName>,
) -> fmt::Result {
    // Per ADR 0021 rendering matrix: Port is `#Port<node.id>` in all dialects.
    write!(f, "#Port<{}.{}>", port.node(), port.id())
}

/// Render `r` in `dialect` into `f`.
///
/// All three dialects use `#Ref<node.id0.id1...>` at v0.1.
pub(crate) fn fmt_ref(
    f: &mut fmt::Formatter<'_>,
    _dialect: Dialect,
    r: &Ref,
    _local_node: Option<&NodeName>,
) -> fmt::Result {
    // Per ADR 0021 rendering matrix: Ref is `#Ref<node.ids...>` in all dialects.
    // The Elixir iex shell uses `#Reference<node.id0.id1>` for references;
    // per ADR 0021 the matrix shows `#Ref<...>` uniformly. This matches the
    // rizer-symbols `Ref::Display` foundation format and the crashdump-engine
    // convention. If iex byte-equality is needed, the deferred differential
    // oracle will surface any divergence.
    write!(f, "#Ref<{}", r.node())?;
    for word in r.ids() {
        write!(f, ".{word}")?;
    }
    f.write_str(">")
}
