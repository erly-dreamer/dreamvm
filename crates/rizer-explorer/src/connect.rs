//! Connection helpers: resolve cookie, EPMD options, local node name,
//! and build a `DistConnection` + `Session`.
//!
//! Resolution order (cookie): --cookie flag -> RIZER_COOKIE env -> default
//! via `rizer_cookie::read_default()`. Missing cookie is exit 2.
//!
//! EPMD address: parsed from `--epmd HOST[:PORT]`, defaulting to
//! 127.0.0.1:4369.
//!
//! Local node name: `rizer-explorer-<PID>@127.0.0.1` by default, or the
//! caller-supplied `--name` value.

use std::io::Write;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::time::Duration;

use rizer_cluster::Session;
use rizer_erldist::{DFlags, HandshakeIdentity, HandshakeRole};
use rizer_erldist_blocking::{AddressFamily, ConnectOptions, DistConnection, connect};
use rizer_rpc::{LocalCaller, Rpc};
use rizer_symbols::NodeName;

use crate::args::ConnectionArgs;
use crate::error::CliError;
use crate::parse::parse_node_name;

// ---------------------------------------------------------------------------
// Cookie resolution
// ---------------------------------------------------------------------------

/// Resolve the Erlang distribution cookie.
///
/// Resolution order: `--cookie` flag -> `RIZER_COOKIE` env ->
/// `rizer_cookie::read_default()`. Returns `Err` (exit 2) if none is found.
pub fn resolve_cookie(flag: Option<&str>) -> Result<String, CliError> {
    // 1. --cookie flag
    if let Some(c) = flag {
        return Ok(c.to_owned());
    }

    // 2. RIZER_COOKIE env
    if let Ok(c) = std::env::var("RIZER_COOKIE")
        && !c.is_empty()
    {
        return Ok(c);
    }

    // 3. ~/.erlang.cookie via rizer-cookie
    match rizer_cookie::read_default() {
        Ok(cookie) => Ok(cookie.as_atom().as_str().to_owned()),
        Err(rizer_cookie::CookieError::NotFound) => Err(CliError::usage(
            "no cookie found. Supply one via --cookie, the RIZER_COOKIE \
             environment variable, or ~/.erlang.cookie."
                .to_owned(),
        )),
        // Permissions problems are environment errors, not CLI usage errors:
        // the operator needs to fix the file, not the command line.
        Err(rizer_cookie::CookieError::BadPermissions { mode }) => Err(CliError::io(format!(
            "~/.erlang.cookie has mode {mode:#o} (group or other access bits set). \
             OTP requires owner-only permissions. Fix with: chmod 0400 ~/.erlang.cookie"
        ))),
        Err(rizer_cookie::CookieError::NotRegularFile { kind }) => Err(CliError::io(format!(
            "~/.erlang.cookie is not a regular file ({kind:?}). \
             The cookie path must point to a regular file."
        ))),
        Err(rizer_cookie::CookieError::Io { source })
            if source.kind() == std::io::ErrorKind::PermissionDenied =>
        {
            Err(CliError::io(
                "permission denied reading ~/.erlang.cookie. \
                 Check file ownership and permissions."
                    .to_owned(),
            ))
        }
        Err(e) => Err(CliError::usage(format!(
            "could not read ~/.erlang.cookie: {e}"
        ))),
    }
}

// ---------------------------------------------------------------------------
// EPMD address parsing
// ---------------------------------------------------------------------------

/// Parse `HOST[:PORT]` into a `(host, port)` pair.
///
/// - `127.0.0.1:4369` -> `("127.0.0.1", 4369)`
/// - `127.0.0.1`      -> `("127.0.0.1", 4369)`
/// - `:4369`          -> `("127.0.0.1", 4369)`
pub fn parse_epmd_addr(s: &str) -> Result<(String, u16), CliError> {
    const DEFAULT_HOST: &str = "127.0.0.1";
    const DEFAULT_PORT: u16 = 4369;

    if s.is_empty() {
        return Ok((DEFAULT_HOST.to_owned(), DEFAULT_PORT));
    }

    // Check if it's just a port (starts with ':')
    if let Some(port_str) = s.strip_prefix(':') {
        let port = port_str.parse::<u16>().map_err(|_| {
            CliError::usage(format!(
                "invalid EPMD address {s:?}: port is not a valid u16"
            ))
        })?;
        return Ok((DEFAULT_HOST.to_owned(), port));
    }

    // IPv6 bracket form: [::1]:4369 or [::1] (default port).
    if let Some(rest) = s.strip_prefix('[') {
        if let Some((host, after)) = rest.split_once(']') {
            let port = if let Some(port_str) = after.strip_prefix(':') {
                port_str.parse::<u16>().map_err(|_| {
                    CliError::usage(format!(
                        "invalid EPMD address {s:?}: port portion after ']' is not a valid u16"
                    ))
                })?
            } else if after.is_empty() {
                DEFAULT_PORT
            } else {
                return Err(CliError::usage(format!(
                    "invalid EPMD address {s:?}: unexpected characters after ']'"
                )));
            };
            return Ok((host.to_owned(), port));
        }
        return Err(CliError::usage(format!(
            "invalid EPMD address {s:?}: '[' opened but ']' not found"
        )));
    }

    // Split on last ':' to separate host from port. This handles IPv4 and
    // hostnames.
    if let Some(colon_pos) = s.rfind(':') {
        let host = &s[..colon_pos];
        let port_str = &s[colon_pos + 1..];
        let port = port_str.parse::<u16>().map_err(|_| {
            CliError::usage(format!(
                "invalid EPMD address {s:?}: port portion is not a valid u16"
            ))
        })?;
        Ok((host.to_owned(), port))
    } else {
        // No colon: treat the whole string as a host.
        Ok((s.to_owned(), DEFAULT_PORT))
    }
}

// ---------------------------------------------------------------------------
// Local node name
// ---------------------------------------------------------------------------

/// Produce the local node name to use for the distribution handshake.
///
/// If `--name` is supplied, parse and use it. Otherwise synthesise
/// `rizer-explorer-<PID>@127.0.0.1` so concurrent invocations don't clash
/// on the local distribution name.
pub fn local_node_name(name_flag: Option<&str>) -> Result<NodeName, CliError> {
    if let Some(name) = name_flag {
        return parse_node_name(name);
    }
    let pid = std::process::id();
    let generated = format!("rizer-explorer-{pid}@127.0.0.1");
    NodeName::parse(&generated)
        .map_err(|e| CliError::usage(format!("could not construct local node name: {e}")))
}

// ---------------------------------------------------------------------------
// Build ConnectOptions
// ---------------------------------------------------------------------------

fn address_family(ipv6: bool) -> AddressFamily {
    if ipv6 {
        AddressFamily::V6
    } else {
        AddressFamily::V4
    }
}

fn loopback(ipv6: bool) -> IpAddr {
    if ipv6 {
        IpAddr::V6(Ipv6Addr::LOCALHOST)
    } else {
        IpAddr::V4(Ipv4Addr::LOCALHOST)
    }
}

/// Build `ConnectOptions` from the connection args and cookie.
fn build_connect_options(
    conn: &ConnectionArgs,
    _epmd_host: &str,
    epmd_port: u16,
) -> ConnectOptions {
    let af = address_family(conn.ipv6);
    let connect_timeout = Duration::from_secs(conn.connect_timeout);

    ConnectOptions {
        epmd: rizer_epmd_blocking::ConnectOptions {
            port: epmd_port,
            address: Some(loopback(conn.ipv6)),
            address_family: af,
            connect_timeout,
            read_timeout: connect_timeout,
            write_timeout: connect_timeout,
        },
        address: Some(loopback(conn.ipv6)),
        address_family: af,
        connect_timeout,
        ..Default::default()
    }
}

// ---------------------------------------------------------------------------
// Public: establish a connection
// ---------------------------------------------------------------------------

/// Resolve connection parameters and open a `DistConnection`.
///
/// Returns the connection, the RPC state machine, and the RPC timeout.
pub fn open(conn: &ConnectionArgs) -> Result<(DistConnection, Rpc, Duration), CliError> {
    let cookie = resolve_cookie(conn.cookie.as_deref())?;
    let (epmd_host, epmd_port) = parse_epmd_addr(&conn.epmd)?;
    let local_name = local_node_name(conn.name.as_deref())?;
    let peer = parse_node_name(&conn.node)?;

    let opts = build_connect_options(conn, &epmd_host, epmd_port);

    let local = HandshakeIdentity::new(
        local_name.clone(),
        1,
        HandshakeRole::Initiator,
        DFlags::default(),
    );

    let dist_conn =
        connect(&local, &peer, &cookie, &opts).map_err(|e| CliError::io(format!("{e}")))?;

    let caller = LocalCaller::try_from_raw(local_name, 1).expect("nonzero literal");
    let rpc = Rpc::new(caller, false);

    let rpc_timeout = Duration::from_secs(conn.rpc_timeout);
    Ok((dist_conn, rpc, rpc_timeout))
}

// ---------------------------------------------------------------------------
// Session lifecycle helper
// ---------------------------------------------------------------------------

/// Open a connection, build a `Session`, run a closure, and translate the
/// `CliError` result into an exit code.
///
/// All four connection-using subcommand modules (`process`, `app`, `ets`,
/// `system`) share this shape verbatim -- it lives here to keep the copies
/// from drifting.
pub fn with_session<F>(conn: &ConnectionArgs, stderr: &mut dyn Write, f: F) -> u8
where
    F: FnOnce(&mut Session<DistConnection>, u32, Duration) -> Result<u8, CliError>,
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

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_epmd_host_only() {
        let (h, p) = parse_epmd_addr("myhost").expect("host only");
        assert_eq!(h, "myhost");
        assert_eq!(p, 4369);
    }

    #[test]
    fn parse_epmd_host_port() {
        let (h, p) = parse_epmd_addr("myhost:5555").expect("host:port");
        assert_eq!(h, "myhost");
        assert_eq!(p, 5555);
    }

    #[test]
    fn parse_epmd_port_only() {
        let (h, p) = parse_epmd_addr(":5555").expect("port only");
        assert_eq!(h, "127.0.0.1");
        assert_eq!(p, 5555);
    }

    #[test]
    fn parse_epmd_empty_string() {
        let (h, p) = parse_epmd_addr("").expect("empty");
        assert_eq!(h, "127.0.0.1");
        assert_eq!(p, 4369);
    }

    #[test]
    fn parse_epmd_ip_port() {
        let (h, p) = parse_epmd_addr("127.0.0.1:4369").expect("ip:port");
        assert_eq!(h, "127.0.0.1");
        assert_eq!(p, 4369);
    }

    #[test]
    fn parse_epmd_ipv6_bracket_with_port() {
        let (h, p) = parse_epmd_addr("[::1]:4369").expect("[::1]:4369");
        assert_eq!(h, "::1");
        assert_eq!(p, 4369);
    }

    #[test]
    fn parse_epmd_ipv6_bracket_default_port() {
        let (h, p) = parse_epmd_addr("[::1]").expect("[::1]");
        assert_eq!(h, "::1");
        assert_eq!(p, 4369);
    }

    #[test]
    fn parse_epmd_ipv6_bracket_custom_port() {
        let (h, p) = parse_epmd_addr("[fe80::1]:5555").expect("[fe80::1]:5555");
        assert_eq!(h, "fe80::1");
        assert_eq!(p, 5555);
    }

    #[test]
    fn resolve_cookie_flag_wins() {
        // When a flag is given, it wins regardless of environment.
        let c = resolve_cookie(Some("flag_value")).expect("flag wins");
        assert_eq!(c, "flag_value");
    }

    #[test]
    fn local_node_name_synthesised() {
        let nn = local_node_name(None).expect("synthesised");
        assert!(nn.as_str().starts_with("rizer-explorer-"));
        assert!(nn.as_str().contains('@'));
    }

    #[test]
    fn local_node_name_from_flag() {
        let nn = local_node_name(Some("mynode@127.0.0.1")).expect("from flag");
        assert_eq!(nn.as_str(), "mynode@127.0.0.1");
    }
}
