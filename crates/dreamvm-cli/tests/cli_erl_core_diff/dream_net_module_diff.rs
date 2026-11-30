//! Differential probe for the modern `net` module (the `prim_net` native-host
//! surface: name / interface / service resolution), against the pinned OTP.
//!
//! ## What this guards
//!
//! OTP 29 ships `esock` (the modern `socket`/`net` NIF surface) enabled by
//! default, so `net:getaddrinfo/1,2`, `net:gethostname/0`, `net:getifaddrs/0`,
//! `net:if_names/0`, `net:if_name2index/1`, `net:if_index2name/1`, and
//! `net:getservbyname/1,2` / `net:getservbyport/1,2` must work faithfully in
//! DREAM. DREAM does not load OTP's `prim_net` NIF library; it serves the
//! `prim_net:nif_*` functions natively in `dreamvm-bif-io`, over the same
//! POSIX calls (`getaddrinfo(3)`, `getifaddrs(3)`, `getservby*(3)`,
//! `if_name*(3)`, `gethostname(2)`). The unmodified `net` and `prim_net`
//! modules run on top, so their argument guards and result translation (such
//! as naming an address's protocol number) are OTP's own.
//!
//! A second probe calls `prim_net` directly with arguments the `net` guards
//! would refuse, to compare the natives' own decoding: which strings they
//! accept, and whether a bad one is an `{error, einval}` or a `badarg`.
//!
//! ## Why a direct DREAM-vs-OTP compare (no frozen baseline for host data)
//!
//! Both VMs run the SAME libc syscalls on the SAME host, so the results are
//! host-specific but must be byte-identical between DREAM and OTP. Each probe
//! therefore asserts `dream == otp` directly, plus a light sanity check that OTP
//! produced a supported (non-crash) result -- catching a DREAM divergence
//! without pinning brittle host-specific bytes.
//!
//! ## Map key-order normalisation (orthogonal DREAM term-printer gap)
//!
//! DREAM's `~p` prints small-map keys in term-sorted order; OTP prints them in
//! its internal flatmap order (e.g. a `sockaddr` map is `#{port,addr,family}` in
//! OTP but `#{addr,family,port}` in DREAM). That is a pre-existing, systemic
//! term-printer divergence in the shared `dreamvm-core-heap`/`io` layer -- NOT in the
//! `prim_net` host under test, and out of this crate's scope. The two maps are
//! semantically equal. To validate the `net` surface (keys, values, and list
//! order/content) without tripping over that orthogonal printer difference, the
//! probe runs each result through a `norm/1` that canonicalises map key order
//! (recursively) before printing. A real key/value/order divergence still fails.

#[allow(unused_imports)]
use crate::support;

use support::{TempFile, executable_tempfile};

use std::path::Path;
use std::process::Command;
use std::time::Duration;

/// A single escript that runs every `net:*` lookup and prints one prefixed line
/// per result, so a single VM boot covers the whole surface. Host-specific
/// values (hostname, interface table, addrinfo) are compared DREAM-vs-OTP, not
/// against frozen bytes.
const NET_PROBE: &str = r#"#!/usr/bin/env escript
%%! -noshell
main(_) ->
    p("gethostname", catch net:gethostname()),
    p("getaddrinfo_localhost", catch net:getaddrinfo("localhost")),
    p("getaddrinfo_localhost_http", catch net:getaddrinfo("localhost", "http")),
    p("getaddrinfo_ip", catch net:getaddrinfo("127.0.0.1")),
    p("getaddrinfo_nxdomain", catch net:getaddrinfo("no.such.host.invalid.example.")),
    p("if_names", catch net:if_names()),
    p("if_name2index_lo", catch net:if_name2index("lo")),
    p("if_name2index_bogus", catch net:if_name2index("nosuchif0")),
    p("if_index2name_1", catch net:if_index2name(1)),
    p("if_index2name_9999", catch net:if_index2name(9999)),
    p("getservbyname_http_tcp", catch net:getservbyname("http", tcp)),
    p("getservbyname_domain_udp", catch net:getservbyname("domain", udp)),
    p("getservbyname_bogus", catch net:getservbyname("nosuchsvc12345")),
    p("getservbyport_80_tcp", catch net:getservbyport(80, tcp)),
    p("getservbyport_65616_tcp", catch net:getservbyport(65616, tcp)),
    p("getservbyport_22", catch net:getservbyport(22)),
    p("getservbyport_64999", catch net:getservbyport(64999)),
    p("getifaddrs", catch net:getifaddrs()),
    p("getifaddrs_netns_missing", ifaddrs_in("/nonexistent/netns")),
    p("getifaddrs_netns_not_a_namespace", ifaddrs_in("/etc/passwd")),
    p("getifaddrs_netns_binary", ifaddrs_in(<<"/nonexistent/netns">>)),
    p("getifaddrs_netns_empty_c_string", ifaddrs_in([0])),
    p("getifaddrs_netns_own", ifaddrs_in("/proc/self/ns/net")),
    halt(0).

%% A namespace path reaches the NIF only through `prim_net:getifaddrs/1`.
ifaddrs_in(Ns) ->
    try prim_net:getifaddrs(#{netns => Ns}) catch C:R -> {caught, C, R} end.

p(Tag, Val) ->
    io:format("~s=~p~n", [Tag, norm(Val)]).

%% Canonicalise map key order (recursively) so a semantically-equal result
%% prints identically on DREAM and OTP despite their different flatmap print
%% order. List order and tuple shape are preserved (they carry real meaning:
%% the getaddrinfo / getifaddrs enumeration order).
norm(M) when is_map(M) ->
    {'$map', lists:sort([{K, norm(V)} || {K, V} <- maps:to_list(M)])};
norm(T) when is_tuple(T) ->
    list_to_tuple([norm(X) || X <- tuple_to_list(T)]);
norm(L) when is_list(L) ->
    [norm(X) || X <- L];
norm(X) ->
    X.
"#;

/// Calls straight into `prim_net` with strings the `net` guards would not
/// pass. OTP's natives read a string as a flat list of bytes and use it as the
/// C string it becomes, so it ends at its first NUL. A string they cannot read
/// is `{error, einval}` for the service lookups and `badarg` for
/// `getaddrinfo`. The Windows-only natives raise `notsup` on other systems.
///
/// `getaddrinfo` returns each address's protocol as a number, and the
/// `prim_net` wrapper names it from the socket protocol table, so renaming
/// TCP in that table renames it in the result.
const PRIM_NET_STRINGS_PROBE: &str = r#"#!/usr/bin/env escript
%%! -noshell
main(_) ->
    Long = lists:duplicate(256, $a),
    p("servbyname_deep", fun() -> prim_net:getservbyname(["ht", "tp"], "tcp") end),
    p("servbyname_wide", fun() -> prim_net:getservbyname([256], "tcp") end),
    p("servbyname_improper", fun() -> prim_net:getservbyname([$h | $t], "tcp") end),
    p("servbyname_long", fun() -> prim_net:getservbyname(Long, "tcp") end),
    p("servbyname_long_proto", fun() -> prim_net:getservbyname("http", Long) end),
    p("servbyname_nul", fun() -> prim_net:getservbyname("http\0x", "tcp") end),
    p("servbyport_deep", fun() -> prim_net:getservbyport(80, ["tc", "p"]) end),
    p("servbyport_wide", fun() -> prim_net:getservbyport(80, [256]) end),
    p("servbyport_long", fun() -> prim_net:getservbyport(80, Long) end),
    p("servbyport_nul", fun() -> prim_net:getservbyport(80, "tcp\0x") end),
    p("addrinfo_deep", fun() -> prim_net:getaddrinfo(["127", ".0.0.1"], undefined) end),
    p("addrinfo_nul", fun() -> prim_net:getaddrinfo("127.0.0.1\0x", undefined) end),
    p("addrinfo_wide", fun() -> prim_net:getaddrinfo([256], undefined) end),
    p("windows_only", fun() -> prim_net:get_adapters_addresses(#{}) end),
    Protocols = prim_socket:p_get(protocols),
    persistent_term:put({prim_socket, protocols}, Protocols#{6 => [dream_probe_tcp]}),
    p("addrinfo_protocol_table", fun() -> prim_net:getaddrinfo("127.0.0.1", undefined) end),
    persistent_term:put({prim_socket, protocols}, Protocols),
    halt(0).

p(Tag, F) ->
    R = try {value, F()} catch C:E -> {raised, C, E} end,
    io:format("~s=~0p~n", [Tag, norm(R)]).

norm(M) when is_map(M) ->
    {'$map', lists:sort([{K, norm(V)} || {K, V} <- maps:to_list(M)])};
norm(T) when is_tuple(T) ->
    list_to_tuple([norm(X) || X <- tuple_to_list(T)]);
norm(L) when is_list(L) ->
    [norm(X) || X <- L];
norm(X) ->
    X.
"#;

/// How long the pinned OTP's run of a probe may take. Each probe finishes in
/// well under a second there.
const OTP_LEG: Duration = Duration::from_secs(30);

/// How long DREAM's run of a probe may take before [`support::scaled`] adjusts
/// it for the build.
const DREAM_LEG_BASE: Duration = Duration::from_secs(6);

fn write_probe(name: &str, body: &str) -> TempFile {
    executable_tempfile(name, ".escript", body)
}

/// Collect every `Tag=...` line into a (tag -> value) map, keyed on the tag
/// before the first `=`.
fn collect_lines(stdout: &str) -> std::collections::HashMap<String, String> {
    stdout
        .lines()
        .filter_map(|l| l.split_once('='))
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect()
}

fn dream_lines(script: &Path) -> std::collections::HashMap<String, String> {
    let out = support::output_bounded(
        Command::new(support::dream_bin())
            .arg("escript")
            .arg(script)
            .env("RUST_LOG", "off"),
        support::scaled(DREAM_LEG_BASE),
    );
    collect_lines(&String::from_utf8_lossy(&out.stdout))
}

fn otp_lines(otp_root: &Path, script: &Path) -> std::collections::HashMap<String, String> {
    let out = support::output_bounded(
        Command::new(support::tool_bin(otp_root, "escript")).arg(script),
        OTP_LEG,
    );
    collect_lines(&String::from_utf8_lossy(&out.stdout))
}

/// Every `net:*` result on DREAM must byte-match the pinned OTP on the same host.
#[test]
fn dream_net_module_matches_otp() {
    let Some(otp_root) = support::otp_root() else {
        eprintln!("skip: requires mise-pinned OTP");
        return;
    };
    let script = write_probe("dream-net-module", NET_PROBE);
    let otp = otp_lines(&otp_root, &script);
    let dream = dream_lines(&script);

    // The tags the probe emits, in order.
    let tags = [
        "gethostname",
        "getaddrinfo_localhost",
        "getaddrinfo_localhost_http",
        "getaddrinfo_ip",
        "getaddrinfo_nxdomain",
        "if_names",
        "if_name2index_lo",
        "if_name2index_bogus",
        "if_index2name_1",
        "if_index2name_9999",
        "getservbyname_http_tcp",
        "getservbyname_domain_udp",
        "getservbyname_bogus",
        "getservbyport_80_tcp",
        "getservbyport_65616_tcp",
        "getservbyport_22",
        "getservbyport_64999",
        "getifaddrs",
        "getifaddrs_netns_missing",
        "getifaddrs_netns_not_a_namespace",
        "getifaddrs_netns_binary",
        "getifaddrs_netns_empty_c_string",
        "getifaddrs_netns_own",
    ];

    // Sanity: OTP must actually support these on this platform (no crash / no
    // `notsup`). If OTP itself lacks one, parity would mean matching that -- but
    // on Linux OTP 29 supports the whole surface, so a missing/crash line is a
    // harness fault worth surfacing.
    for tag in tags {
        let o = otp.get(tag);
        assert!(
            o.is_some(),
            "OTP produced no line for {tag} (harness/support fault); otp={otp:?}"
        );
        let o = o.unwrap();
        assert!(
            !o.contains("notsup") && !o.contains("EXIT") && !o.contains("undef"),
            "The pinned OTP baseline for {tag} is unexpectedly unsupported: {o}"
        );
    }

    // The differential: DREAM must agree with OTP byte-for-byte on every tag.
    for tag in tags {
        assert_eq!(
            dream.get(tag),
            otp.get(tag),
            "net:{tag} diverged from the pinned OTP:\n  dream={:?}\n  otp={:?}",
            dream.get(tag),
            otp.get(tag),
        );
    }

    // Spot-check a few stable, host-independent expectations so a silent
    // both-sides-wrong regression (e.g. both returning `{error, einval}`) can't
    // pass the pure diff.
    assert_eq!(
        otp.get("getservbyname_http_tcp").map(String::as_str),
        Some("{ok,80}"),
        "OTP http/tcp service baseline changed"
    );
    assert_eq!(
        otp.get("getservbyport_80_tcp").map(String::as_str),
        Some("{ok,\"http\"}"),
        "OTP port-80/tcp service baseline changed"
    );
    assert_eq!(
        otp.get("getservbyport_65616_tcp").map(String::as_str),
        Some("{ok,\"http\"}"),
        "OTP unsigned port truncation baseline changed"
    );
    assert_eq!(
        otp.get("getifaddrs_netns_missing").map(String::as_str),
        Some("{error,enoent}"),
        "OTP missing-namespace baseline changed"
    );
    assert_eq!(
        otp.get("if_index2name_9999").map(String::as_str),
        Some("{error,enxio}"),
        "OTP if_index2name/1 miss baseline changed"
    );
}

/// `prim_net`'s natives read string arguments as OTP's do, and answer the
/// strings they cannot read with the same error.
#[test]
fn dream_prim_net_string_arguments_match_otp() {
    let Some(otp_root) = support::otp_root() else {
        eprintln!("skip: requires mise-pinned OTP");
        return;
    };
    let script = write_probe("dream-prim-net-strings", PRIM_NET_STRINGS_PROBE);
    let otp = otp_lines(&otp_root, &script);
    let dream = dream_lines(&script);

    let tags = [
        "servbyname_deep",
        "servbyname_wide",
        "servbyname_improper",
        "servbyname_long",
        "servbyname_long_proto",
        "servbyname_nul",
        "servbyport_deep",
        "servbyport_wide",
        "servbyport_long",
        "servbyport_nul",
        "addrinfo_deep",
        "addrinfo_nul",
        "addrinfo_wide",
        "windows_only",
        "addrinfo_protocol_table",
    ];
    for tag in tags {
        assert!(
            otp.contains_key(tag),
            "OTP produced no line for {tag}; otp={otp:?}"
        );
        assert_eq!(
            dream.get(tag),
            otp.get(tag),
            "prim_net {tag} diverged from the pinned OTP"
        );
    }

    // Host-independent anchors, so both VMs agreeing on a wrong answer fails.
    for (tag, expected) in [
        ("servbyname_deep", "{value,{error,einval}}"),
        ("servbyname_nul", "{value,{ok,80}}"),
        ("servbyport_wide", "{value,{error,einval}}"),
        ("servbyport_nul", "{value,{ok,\"http\"}}"),
        ("addrinfo_deep", "{raised,error,badarg}"),
        ("windows_only", "{raised,error,notsup}"),
    ] {
        assert_eq!(
            otp.get(tag).map(String::as_str),
            Some(expected),
            "OTP {tag} baseline changed"
        );
    }
    assert!(
        otp.get("addrinfo_protocol_table")
            .is_some_and(|line| line.contains("dream_probe_tcp")),
        "OTP getaddrinfo no longer names protocols from the socket protocol table: {:?}",
        otp.get("addrinfo_protocol_table")
    );
}
