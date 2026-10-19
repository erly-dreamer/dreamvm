//! Custom `epmd_module` callback dispatch across the native-callback-into-BEAM
//! boundary.
//!
//! When a node is configured with a custom distribution `epmd_module`
//! (`-epmd_module Mod` / `-kernel epmd_module Mod`; `net_kernel:epmd_module/0`),
//! OTP's `inet_tcp_dist` routes distribution registration and peer discovery
//! through that module's BEAM callbacks instead of contacting an `epmd` daemon.
//! The coordinator ([`crate::node::DreamNode`]) mirrors that: at `listen` it
//! applies `Mod:register_node/3`, at `connect` it applies `Mod:address_please/3`
//! and `Mod:port_please/2`. Each apply rides the
//! [`NativeCallbackHandle`](dreamvm_sched::NativeCallbackHandle) primitive: the
//! MFA runs on the VM, under `catch`, and the coordinator resumes with the ETF
//! result off the scheduler thread.
//!
//! This module holds the pure argument builders and result decoders (unit-
//! testable without a VM); [`crate::node`] holds the orchestration (bind the
//! listener, thread the results into the pool).
//!
//! # OTP callback contract (verified against `lib/kernel/src/inet_tcp_dist.erl`)
//!
//! - `fam_listen/4`: `call_epmd_function(Mod, listen_port_please, [Name, Host])`
//!   (OPTIONAL -- falls back to `erl_epmd:listen_port_please/2 -> {ok, 0}` when
//!   the module does not export it), bind the socket, then
//!   `Mod:register_node(Name, Port, Family) -> {ok, Creation} | {error, _}`
//!   (REQUIRED -- called directly on the module).
//! - `fam_setup/4`: `call_epmd_function(Mod, address_please, [Name, Host, Family])`
//!   (OPTIONAL -- falls back to `erl_epmd:address_please/3`, i.e.
//!   `inet:getaddr(Host, Family)`) yielding `{ok, Ip}` or the optimised
//!   `{ok, Ip, Port, Version}`; when only an IP came back,
//!   `Mod:port_please(Name, Ip) -> {port, Port, Version} | noport` (REQUIRED --
//!   called directly on the module).
//!
//! `Name` is an ATOM on the listen path -- at `listen_port_please` as well as
//! `register_node` -- because `net_kernel:start_protos_listen/3` does
//! `list_to_atom/1` once before `Mod:listen(Name, Host)` and
//! `inet_tcp_dist:fam_listen/4` forwards that value unchanged into
//! `call_epmd_function/3`. It is a STRING at `address_please` / `port_please`
//! on the setup path (`inet_tcp_dist:splitnode/3` returns list-form
//! `Name`/`Host`).
//! `Family` is the atom `inet` (`inet_tcp:family/0`). This module reproduces
//! those exact shapes so a third-party `epmd_module` written against OTP sees
//! identical arguments.

use std::fmt::Write;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

use erly_etf::Term;
use erly_symbols::Atom;

/// The distribution address family DREAM's TCP transport reports
/// (`inet_tcp:family/0`).
pub(crate) const INET_FAMILY: &str = "inet";
/// The IPv6 distribution address family (`inet6_tcp:family/0`).
pub(crate) const INET6_FAMILY: &str = "inet6";

/// The family atom corresponding to the IP version.
pub(crate) fn family_atom(is_ipv6: bool) -> &'static str {
    if is_ipv6 { INET6_FAMILY } else { INET_FAMILY }
}

/// Build an ETF atom term. Callback argument atoms (`inet`, the module name) are
/// short, valid atoms, so a parse failure is a construction bug, not a runtime
/// input condition.
fn atom_term(name: &str) -> Term {
    Term::Atom(name.parse::<Atom>().expect("valid callback atom"))
}

/// Build an ETF integer term from a port number. Ports exceed the
/// `SmallInteger` (`u8`) range, so they always encode as `INTEGER_EXT`.
fn int_term(value: u16) -> Term {
    Term::Integer(i32::from(value))
}

/// Build an OTP string (charlist) term: a proper list of byte-valued
/// integers, matching how `inet_tcp_dist:splitnode/3` hands `Name` / `Host` to
/// the callbacks. Node names and hostnames are ASCII/latin1, so one list
/// element per byte reproduces the input exactly.
fn charlist_term(s: &str) -> Term {
    Term::List {
        elements: s.bytes().map(Term::SmallInteger).collect(),
        tail: Box::new(Term::Nil),
    }
}

/// Build an inet address tuple term (`{A, B, C, D}` for v4, eight-element for
/// v6), the shape `port_please/2` receives as its `Ip` argument.
fn ip_tuple_term(ip: IpAddr) -> Term {
    match ip {
        IpAddr::V4(v4) => Term::Tuple(v4.octets().iter().map(|o| Term::SmallInteger(*o)).collect()),
        IpAddr::V6(v6) => Term::Tuple(
            v6.segments()
                .iter()
                .map(|seg| Term::Integer(i32::from(*seg)))
                .collect(),
        ),
    }
}

/// Arguments for `Mod:register_node(Name, Port, Family)`: `Name` as an atom,
/// `Port` as an integer, `Family` as the `inet` or `inet6` atom.
pub(crate) fn register_node_args(name: &str, port: u16, is_ipv6: bool) -> Vec<Term> {
    vec![
        atom_term(name),
        int_term(port),
        atom_term(family_atom(is_ipv6)),
    ]
}

/// Arguments for `Mod:listen_port_please(Name, Host)`: `Name` as an atom,
/// `Host` as a charlist.
///
/// The listen path shares `net_kernel`'s `list_to_atom(Name)` with
/// `register_node`: `start_protos_listen/3` converts the name once, calls
/// `Mod:listen(Name, Host)`, and `inet_tcp_dist:fam_listen/4` forwards both
/// values unchanged to `call_epmd_function(EpmdMod, listen_port_please, [Name,
/// Host])`. Only the *setup* path (`address_please` / `port_please`) sees a
/// list-form name, from `inet_tcp_dist:splitnode/3`.
pub(crate) fn listen_port_please_args(name: &str, host: &str) -> Vec<Term> {
    vec![atom_term(name), charlist_term(host)]
}

/// Arguments for `Mod:address_please(Name, Host, Family)`: `Name`/`Host` as
/// charlists, `Family` as the `inet` or `inet6` atom.
pub(crate) fn address_please_args(name: &str, host: &str, is_ipv6: bool) -> Vec<Term> {
    vec![
        charlist_term(name),
        charlist_term(host),
        atom_term(family_atom(is_ipv6)),
    ]
}

/// Arguments for `Mod:port_please(Name, Ip)`: `Name` as a charlist, `Ip` as an
/// inet address tuple.
pub(crate) fn port_please_args(name: &str, ip: IpAddr) -> Vec<Term> {
    vec![charlist_term(name), ip_tuple_term(ip)]
}

/// Read a non-negative integer term (`SmallInteger` / `INTEGER_EXT`) as `u32`.
fn term_as_u32(t: &Term) -> Option<u32> {
    match t {
        Term::SmallInteger(n) => Some(u32::from(*n)),
        Term::Integer(n) if *n >= 0 => Some(*n as u32),
        _ => None,
    }
}

/// Read a term as a `u16` port, rejecting out-of-range values.
fn term_as_port(t: &Term) -> Option<u16> {
    term_as_u32(t).and_then(|n| u16::try_from(n).ok())
}

/// True when `t` is `{'EXIT', undef}` -- the native-callback outcome for a
/// target the VM could not resolve (function not exported). For the OPTIONAL
/// callbacks (`listen_port_please`, `address_please`) this is the signal to fall
/// back to the `erl_epmd` default, exactly as `inet_tcp_dist:call_epmd_function/3`
/// falls back when `function_exported/3` is false.
fn is_exit_undef(t: &Term) -> bool {
    matches!(
        t,
        Term::Tuple(elems)
            if elems.len() == 2
            && matches!(&elems[0], Term::Atom(a) if a.as_str() == "EXIT")
            && matches!(&elems[1], Term::Atom(a) if a.as_str() == "undef")
    )
}

/// Decode an inet address tuple term into an [`IpAddr`].
fn decode_ip_tuple(t: &Term) -> Option<IpAddr> {
    let Term::Tuple(elems) = t else { return None };
    match elems.len() {
        4 => {
            let mut octets = [0u8; 4];
            for (slot, e) in octets.iter_mut().zip(elems) {
                *slot = u8::try_from(term_as_u32(e)?).ok()?;
            }
            Some(IpAddr::V4(Ipv4Addr::from(octets)))
        }
        8 => {
            let mut segs = [0u16; 8];
            for (slot, e) in segs.iter_mut().zip(elems) {
                *slot = u16::try_from(term_as_u32(e)?).ok()?;
            }
            Some(IpAddr::V6(Ipv6Addr::from(segs)))
        }
        _ => None,
    }
}

/// The outcome of applying `Mod:start_link/0` (the `net_sup` child start).
pub(crate) enum StartLinkOutcome {
    /// `{ok, Pid}` (a supervised process) or the atom `ignore` (no process);
    /// OTP's `erl_distribution` supervisor accepts both.
    Started,
    /// The module raised, returned `{error, Reason}`, or a shape OTP would treat
    /// as a failed child start. Carries a human-readable rendering of the term.
    Failed(String),
}

/// Decode `catch Mod:start_link()`. Accepts `{ok, _Pid}`, the bare atom
/// `ignore`, and `{error, {already_started, _Pid}}` (an idempotent re-listen
/// finding the child already supervised); everything else (including other
/// `{error, _}` and `{'EXIT', _}`) is a failed start.
pub(crate) fn decode_start_link(t: &Term) -> StartLinkOutcome {
    match t {
        Term::Atom(a) if a.as_str() == "ignore" => StartLinkOutcome::Started,
        Term::Tuple(elems)
            if elems.len() == 2 && matches!(&elems[0], Term::Atom(a) if a.as_str() == "ok") =>
        {
            StartLinkOutcome::Started
        }
        // {error, {already_started, _Pid}}: the module is a registered singleton
        // already running (a prior listen started it). OTP's supervisor treats a
        // running child as started, so DREAM does too.
        Term::Tuple(elems)
            if elems.len() == 2
                && matches!(&elems[0], Term::Atom(a) if a.as_str() == "error")
                && matches!(&elems[1], Term::Tuple(inner)
                    if !inner.is_empty()
                    && matches!(&inner[0], Term::Atom(a) if a.as_str() == "already_started")) =>
        {
            StartLinkOutcome::Started
        }
        other => StartLinkOutcome::Failed(render_term(other)),
    }
}

/// A `listen_port_please/2` result.
pub(crate) enum ListenPort {
    /// Bind this exact port (`{ok, PortNum}` with `PortNum > 0`).
    Fixed(u16),
    /// Bind an OS-assigned ephemeral port: `{ok, 0}`, or the module does not
    /// export the OPTIONAL callback (`{'EXIT', undef}`), matching the
    /// `erl_epmd:listen_port_please/2 -> {ok, 0}` default.
    Ephemeral,
}

/// Decode `catch Mod:listen_port_please(Name, Host)`.
pub(crate) fn decode_listen_port(t: &Term) -> Result<ListenPort, String> {
    if is_exit_undef(t) {
        return Ok(ListenPort::Ephemeral);
    }
    match t {
        Term::Tuple(elems)
            if elems.len() == 2 && matches!(&elems[0], Term::Atom(a) if a.as_str() == "ok") =>
        {
            match term_as_port(&elems[1]) {
                Some(0) => Ok(ListenPort::Ephemeral),
                Some(p) => Ok(ListenPort::Fixed(p)),
                None => Err(render_term(t)),
            }
        }
        other => Err(render_term(other)),
    }
}

/// Decode `catch Mod:register_node(Name, Port, Family)` into the assigned
/// creation. `{ok, Creation}` succeeds; `{error, _}` / `{'EXIT', _}` / any other
/// shape is a hard failure (OTP's `fam_listen` `maybe` chain aborts the listen).
pub(crate) fn decode_register_node(t: &Term) -> Result<u32, String> {
    match t {
        Term::Tuple(elems)
            if elems.len() == 2 && matches!(&elems[0], Term::Atom(a) if a.as_str() == "ok") =>
        {
            term_as_u32(&elems[1]).ok_or_else(|| render_term(t))
        }
        other => Err(render_term(other)),
    }
}

/// The resolution an `address_please/3` result carries.
pub(crate) enum AddressResolution {
    /// `{ok, Ip}` -- the IP is known but the port still needs `port_please/2`.
    IpOnly(IpAddr),
    /// `{ok, Ip, Port, _Version}` -- the optimised full resolution; `port_please`
    /// is skipped (`inet_tcp_dist:fam_setup/4`).
    Full(IpAddr, u16),
    /// The module does not export the OPTIONAL callback (`{'EXIT', undef}`); the
    /// caller falls back to the `erl_epmd:address_please/3` default (resolve
    /// `Host` with the OS resolver).
    Fallback,
}

/// Decode `catch Mod:address_please(Name, Host, Family)`.
pub(crate) fn decode_address_please(t: &Term) -> Result<AddressResolution, String> {
    if is_exit_undef(t) {
        return Ok(AddressResolution::Fallback);
    }
    match t {
        // {ok, Ip, Port, Version}
        Term::Tuple(elems)
            if elems.len() == 4 && matches!(&elems[0], Term::Atom(a) if a.as_str() == "ok") =>
        {
            let ip = decode_ip_tuple(&elems[1]).ok_or_else(|| render_term(t))?;
            let port = term_as_port(&elems[2]).ok_or_else(|| render_term(t))?;
            Ok(AddressResolution::Full(ip, port))
        }
        // {ok, Ip}
        Term::Tuple(elems)
            if elems.len() == 2 && matches!(&elems[0], Term::Atom(a) if a.as_str() == "ok") =>
        {
            let ip = decode_ip_tuple(&elems[1]).ok_or_else(|| render_term(t))?;
            Ok(AddressResolution::IpOnly(ip))
        }
        other => Err(render_term(other)),
    }
}

/// Decode `catch Mod:port_please(Name, Ip)`. `{port, Port, _Version}` yields the
/// port; the atom `noport` means "no such node" (`Ok(None)` -- the caller
/// surfaces a clean connect failure, mirroring OTP's `?shutdown(Node)`); any
/// other shape (including `{'EXIT', _}` for a module missing the REQUIRED
/// callback) is a hard error.
pub(crate) fn decode_port_please(t: &Term) -> Result<Option<u16>, String> {
    match t {
        Term::Atom(a) if a.as_str() == "noport" => Ok(None),
        Term::Tuple(elems)
            if elems.len() == 3 && matches!(&elems[0], Term::Atom(a) if a.as_str() == "port") =>
        {
            term_as_port(&elems[1])
                .map(Some)
                .ok_or_else(|| render_term(t))
        }
        other => Err(render_term(other)),
    }
}

fn write_term(out: &mut String, t: &Term) {
    match t {
        Term::Atom(a) => out.push_str(a.as_str()),
        Term::SmallInteger(n) => {
            let _ = write!(out, "{n}");
        }
        Term::Integer(n) => {
            let _ = write!(out, "{n}");
        }
        Term::Tuple(elems) => {
            out.push('{');
            for (i, elem) in elems.iter().enumerate() {
                if i > 0 {
                    out.push_str(", ");
                }
                write_term(out, elem);
            }
            out.push('}');
        }
        Term::Nil => out.push_str("[]"),
        Term::List { .. } => out.push_str("[..]"),
        other => {
            let _ = write!(out, "{other:?}");
        }
    }
}

/// A compact, human-readable rendering of an ETF term for error messages. Not a
/// full pretty-printer -- just enough to name the shape a callback returned when
/// it violated the contract.
fn render_term(t: &Term) -> String {
    let mut out = String::new();
    write_term(&mut out, t);
    out
}

// `AddressResolution` needs Debug only for the tests' panic formatting.
#[cfg(test)]
impl std::fmt::Debug for AddressResolution {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            AddressResolution::IpOnly(ip) => write!(f, "IpOnly({ip})"),
            AddressResolution::Full(ip, port) => write!(f, "Full({ip}, {port})"),
            AddressResolution::Fallback => write!(f, "Fallback"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn a(s: &str) -> Term {
        Term::Atom(s.parse::<Atom>().unwrap())
    }

    #[test]
    fn register_node_args_match_otp_shape() {
        // Name atom, Port integer, Family inet atom.
        let args = register_node_args("mynode", 47811, false);
        assert_eq!(args.len(), 3);
        assert!(matches!(&args[0], Term::Atom(at) if at.as_str() == "mynode"));
        assert!(matches!(&args[1], Term::Integer(47811)));
        assert!(matches!(&args[2], Term::Atom(at) if at.as_str() == "inet"));

        // IPv6 passes inet6 atom.
        let args_v6 = register_node_args("mynode", 47811, true);
        assert_eq!(args_v6.len(), 3);
        assert!(matches!(&args_v6[2], Term::Atom(at) if at.as_str() == "inet6"));
    }

    #[test]
    fn address_please_args_match_otp_shape() {
        let args_v4 = address_please_args("peer", "example.com", false);
        assert_eq!(args_v4.len(), 3);
        assert!(matches!(&args_v4[2], Term::Atom(at) if at.as_str() == "inet"));

        let args_v6 = address_please_args("peer", "example.com", true);
        assert_eq!(args_v6.len(), 3);
        assert!(matches!(&args_v6[2], Term::Atom(at) if at.as_str() == "inet6"));
    }

    /// The listen path shares `net_kernel`'s single `list_to_atom(Name)` with
    /// `register_node`, so `listen_port_please/2` receives an atom name and a
    /// list host. A module written against OTP pattern-matches on that shape.
    #[test]
    fn listen_port_please_args_match_otp_shape() {
        let args = listen_port_please_args("mynode", "host.example.com");
        assert_eq!(args.len(), 2);
        assert!(
            matches!(&args[0], Term::Atom(at) if at.as_str() == "mynode"),
            "Name reaches listen_port_please/2 as an atom, got {:?}",
            args[0]
        );
        match &args[1] {
            Term::List { elements, tail } => {
                assert_eq!(elements.len(), "host.example.com".len());
                assert!(matches!(**tail, Term::Nil));
            }
            other => panic!("Host should be a charlist, got {other:?}"),
        }
    }

    #[test]
    fn port_please_args_carry_name_charlist_and_ip_tuple() {
        let args = port_please_args("peer", IpAddr::V4(Ipv4Addr::new(127, 0, 0, 1)));
        assert_eq!(args.len(), 2);
        match &args[0] {
            Term::List { elements, tail } => {
                assert_eq!(elements.len(), 4); // "peer"
                assert!(matches!(**tail, Term::Nil));
            }
            other => panic!("Name should be a charlist, got {other:?}"),
        }
        match &args[1] {
            Term::Tuple(octets) if octets.len() == 4 => {
                assert!(matches!(octets[0], Term::SmallInteger(127)));
                assert!(matches!(octets[3], Term::SmallInteger(1)));
            }
            other => panic!("Ip should be a 4-tuple, got {other:?}"),
        }
    }

    #[test]
    fn register_node_decodes_ok_creation() {
        let ok = Term::Tuple(vec![a("ok"), Term::Integer(42)]);
        assert_eq!(decode_register_node(&ok).unwrap(), 42);
    }

    #[test]
    fn register_node_error_and_undef_are_hard_failures() {
        let err = Term::Tuple(vec![a("error"), a("already_registered")]);
        assert!(decode_register_node(&err).is_err());
        let undef = Term::Tuple(vec![a("EXIT"), a("undef")]);
        assert!(
            decode_register_node(&undef).is_err(),
            "register_node is REQUIRED; a missing callback must fail loud"
        );
    }

    #[test]
    fn listen_port_undef_falls_back_to_ephemeral() {
        let undef = Term::Tuple(vec![a("EXIT"), a("undef")]);
        assert!(matches!(
            decode_listen_port(&undef).unwrap(),
            ListenPort::Ephemeral
        ));
        let zero = Term::Tuple(vec![a("ok"), Term::SmallInteger(0)]);
        assert!(matches!(
            decode_listen_port(&zero).unwrap(),
            ListenPort::Ephemeral
        ));
        let fixed = Term::Tuple(vec![a("ok"), Term::Integer(47811)]);
        assert!(matches!(
            decode_listen_port(&fixed).unwrap(),
            ListenPort::Fixed(47811)
        ));
    }

    #[test]
    fn address_please_variants() {
        let ip_only = Term::Tuple(vec![
            a("ok"),
            Term::Tuple(vec![
                Term::SmallInteger(127),
                Term::SmallInteger(0),
                Term::SmallInteger(0),
                Term::SmallInteger(1),
            ]),
        ]);
        assert!(matches!(
            decode_address_please(&ip_only).unwrap(),
            AddressResolution::IpOnly(IpAddr::V4(_))
        ));

        let full = Term::Tuple(vec![
            a("ok"),
            Term::Tuple(vec![
                Term::SmallInteger(10),
                Term::SmallInteger(0),
                Term::SmallInteger(0),
                Term::SmallInteger(5),
            ]),
            Term::Integer(9100),
            Term::SmallInteger(6),
        ]);
        match decode_address_please(&full).unwrap() {
            AddressResolution::Full(IpAddr::V4(ip), 9100) => {
                assert_eq!(ip, Ipv4Addr::new(10, 0, 0, 5));
            }
            other => panic!("expected Full(10.0.0.5, 9100), got a different arm: {other:?}"),
        }

        let undef = Term::Tuple(vec![a("EXIT"), a("undef")]);
        assert!(matches!(
            decode_address_please(&undef).unwrap(),
            AddressResolution::Fallback
        ));
    }

    #[test]
    fn port_please_port_noport_and_error() {
        let port = Term::Tuple(vec![a("port"), Term::Integer(47811), Term::SmallInteger(6)]);
        assert_eq!(decode_port_please(&port).unwrap(), Some(47811));
        assert_eq!(decode_port_please(&a("noport")).unwrap(), None);
        let undef = Term::Tuple(vec![a("EXIT"), a("undef")]);
        assert!(
            decode_port_please(&undef).is_err(),
            "port_please is REQUIRED; a missing callback must fail loud"
        );
    }

    #[test]
    fn start_link_accepts_ok_and_ignore() {
        assert!(matches!(
            decode_start_link(&a("ignore")),
            StartLinkOutcome::Started
        ));
        let ok = Term::Tuple(vec![a("ok"), Term::SmallInteger(0)]);
        assert!(matches!(decode_start_link(&ok), StartLinkOutcome::Started));
        let err = Term::Tuple(vec![a("error"), a("boom")]);
        assert!(matches!(
            decode_start_link(&err),
            StartLinkOutcome::Failed(_)
        ));
    }

    #[test]
    fn render_term_nested_tuples_and_leaves() {
        let term = Term::Tuple(vec![
            a("error"),
            Term::Tuple(vec![
                a("nested"),
                Term::SmallInteger(42),
                Term::Nil,
                Term::List {
                    elements: vec![Term::SmallInteger(1)],
                    tail: Box::new(Term::Nil),
                },
            ]),
        ]);
        assert_eq!(render_term(&term), "{error, {nested, 42, [], [..]}}");
    }
}
