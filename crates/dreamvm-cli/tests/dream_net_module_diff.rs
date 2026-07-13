//! Differential probe for the modern `net` module (the `prim_net` native-host
//! surface: name / interface / service resolution), against OTP 29.0.1.
//!
//! ## What this guards
//!
//! OTP 29 ships `esock` (the modern `socket`/`net` NIF surface) enabled by
//! default, so `net:getaddrinfo/1,2`, `net:gethostname/0`, `net:getifaddrs/0`,
//! `net:if_names/0`, `net:if_name2index/1`, `net:if_index2name/1`, and
//! `net:getservbyname/1,2` / `net:getservbyport/1,2` must work in DREAM to meet
//! the v0.7 no-surprises bar. DREAM does NOT implement the C `erl_nif` ABI (ADR
//! 0025); instead it provides a native Rust host for the `prim_net` public API
//! in `dreamvm-bif-inet::net_nif`, driving the corresponding POSIX syscalls
//! (`getaddrinfo(3)`, `getifaddrs(3)`, `getservby*(3)`, `if_name*(3)`,
//! `gethostname(2)`).
//!
//! `net.erl` calls the `prim_net` public functions cross-module (`call_ext`),
//! which the merged BIF table dispatches; those functions locally call `nif_*`
//! (a local call bypasses BIF dispatch). So DREAM intercepts the public API and
//! the raw Erlang `net.beam` bytecode drives the veneer.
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
//! term-printer divergence in the shared `dreamvm-term`/`io` layer -- NOT in the
//! `prim_net` host under test, and out of this crate's scope. The two maps are
//! semantically equal. To validate the `net` surface (keys, values, and list
//! order/content) without tripping over that orthogonal printer difference, the
//! probe runs each result through a `norm/1` that canonicalises map key order
//! (recursively) before printing. A real key/value/order divergence still fails.

use std::path::{Path, PathBuf};
use std::process::Command;

/// The `mise`-pinned OTP install root. `None` when not installed.
fn mise_otp_root() -> Option<PathBuf> {
    let home = std::env::var_os("HOME")?;
    let root = Path::new(&home).join(".local/share/mise/installs/erlang/29.0.1");
    root.is_dir().then_some(root)
}

fn otp_bin(otp_root: &Path, name: &str) -> PathBuf {
    otp_root.join("bin").join(name)
}

fn dream_bin() -> PathBuf {
    let bin = PathBuf::from(env!("CARGO_BIN_EXE_dreamvm"));
    assert!(bin.exists(), "CARGO_BIN_EXE_dreamvm missing: {bin:?}");
    bin
}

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
    p("getservbyport_22", catch net:getservbyport(22)),
    p("getservbyport_64999", catch net:getservbyport(64999)),
    p("getifaddrs", catch net:getifaddrs()),
    halt(0).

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

fn write_probe(name: &str, body: &str) -> PathBuf {
    let mut p = std::env::temp_dir();
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    p.push(format!("{name}-{}-{nanos}.escript", std::process::id()));
    std::fs::write(&p, body).expect("write probe escript");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mut perm = std::fs::metadata(&p).expect("stat probe").permissions();
        perm.set_mode(0o755);
        std::fs::set_permissions(&p, perm).expect("chmod probe");
    }
    p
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
    let out = Command::new(dream_bin())
        .arg("escript")
        .arg(script)
        .env("RUST_LOG", "off")
        .output()
        .expect("spawn dreamvm escript");
    collect_lines(&String::from_utf8_lossy(&out.stdout))
}

fn otp_lines(otp_root: &Path, script: &Path) -> std::collections::HashMap<String, String> {
    let out = Command::new(otp_bin(otp_root, "escript"))
        .arg(script)
        .output()
        .expect("spawn OTP escript");
    collect_lines(&String::from_utf8_lossy(&out.stdout))
}

/// Every `net:*` result on DREAM must byte-match OTP 29.0.1 on the same host.
#[test]
fn dream_net_module_matches_otp() {
    let Some(otp_root) = mise_otp_root() else {
        eprintln!("skip: requires mise OTP 29.0.1");
        return;
    };
    let script = write_probe("dream-net-module", NET_PROBE);
    let otp = otp_lines(&otp_root, &script);
    let dream = dream_lines(&script);
    let _ = std::fs::remove_file(&script);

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
        "getservbyport_22",
        "getservbyport_64999",
        "getifaddrs",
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
            "OTP 29.0.1 baseline for {tag} is unexpectedly unsupported: {o}"
        );
    }

    // The differential: DREAM must agree with OTP byte-for-byte on every tag.
    for tag in tags {
        assert_eq!(
            dream.get(tag),
            otp.get(tag),
            "net:{tag} diverged from OTP 29.0.1:\n  dream={:?}\n  otp={:?}",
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
        otp.get("if_index2name_9999").map(String::as_str),
        Some("{error,enxio}"),
        "OTP if_index2name/1 miss baseline changed"
    );
}
