//! Differential sweep of the deterministic IP-address parse / format / classify
//! surface of `inet` and `inet_parse`, DREAM vs OTP 29.0.1.
//!
//! ## What this guards
//!
//! Every connect-by-hostname, distribution handshake, and HTTP client bottoms
//! out in `inet`'s address parsers and formatters. These are pure, fully
//! deterministic (no nameserver, no network): a string or tuple in, a tuple or
//! string out. The sweep covers:
//!
//! - `inet:parse_address/1`, `parse_strict_address/1`,
//!   `parse_ipv4_address/1`, `parse_ipv6_address/1` -- IPv4 (incl. the relaxed
//!   `d8/d4/d2/d1` abbreviations), IPv6 (`::` compression, `::ffff:a.b.c.d`
//!   embedded IPv4, uppercase), and the `{error,einval}` shapes.
//! - `inet:ntoa/1` + `inet_parse:ntoa/1` -- the canonical RFC 5952 IPv6
//!   zero-compression (longest-run rule, leading/trailing/middle runs,
//!   v4-mapped form) and IPv4 dotted-quad.
//! - `inet:is_ip_address/1`, `is_ipv4_address/1`, `is_ipv6_address/1`.
//! - `inet:ip/1` -- a valid IPv4 4-tuple short-circuits; a string / atom routes
//!   through `gethostbyname/1` and yields the first address (literal IPs and
//!   loopback are deterministic).
//! - `inet:format_error/1` -- the posix-atom -> string mapping.
//! - `inet_parse:address/1`, `ipv4_address/1`, `ipv6_address/1`, `domain/1`.
//!
//! All inputs are literals or loopback so the comparison is byte-exact on any
//! box; no `/etc/hosts` name or live DNS is touched.
//!
//! ## The bugs this caught (traced this sweep)
//!
//! 1. **`inet:parse_ipv6_address("1.2.3.4")`** (and the abbreviated v4 forms).
//!    OTP's `inet_parse:ipv6_address/1` (`inet_parse.erl:608`) tries the relaxed
//!    `ipv4_address/1` FIRST and, on a hit, returns the IPv4-mapped IPv6 address
//!    `{0,0,0,0,0,16#ffff,(D1<<8)|D2,(D3<<8)|D4}`. DREAM delegated straight to
//!    Rust's strict `Ipv6Addr` parser, so a bare IPv4 string answered
//!    `{error,einval}` instead of the mapped tuple. Fixed in `dreamvm-bif-inet`
//!    (`bif_parse_ipv6_address_1`: try `parse_ipv4_relaxed` first, then
//!    `to_ipv6_mapped`). The same path backs `inet_parse:ipv6_address/1`.
//!
//! 2. **`inet:ip("1.2.3.4")` / `inet:ip(atom)`**. OTP's `ip(Name)`
//!    (`inet.erl:2724`) falls through to `gethostbyname(Name)` via a *local*
//!    call, which does NOT hit DREAM's BIF dispatch (only a cross-module
//!    `call_ext` does). So the real `ip/1` bytecode reached the missing
//!    `inet_gethost_native` port and crashed
//!    `{could_not_start_server,inet_gethost_native}` for every string/atom Name.
//!    Fixed by intercepting `inet:ip/1` whole in `dreamvm-bif-inet`
//!    (`bif_ip_1`), the same stance `gethostbyname/3` already takes.
//!
//! Skips when the mise-pinned OTP 29.0.1 is not installed (CI without
//! `mise install`).

use std::path::{Path, PathBuf};
use std::process::Command;

/// The `mise`-pinned OTP install root. `None` when not installed.
fn mise_otp_root() -> Option<PathBuf> {
    let home = std::env::var_os("HOME")?;
    let root = Path::new(&home).join(".local/share/mise/installs/erlang/29.0.1");
    root.is_dir().then_some(root)
}

fn otp_escript(otp_root: &Path) -> PathBuf {
    otp_root.join("bin").join("escript")
}

fn dream_bin() -> PathBuf {
    let bin = PathBuf::from(env!("CARGO_BIN_EXE_dreamvm-cli"));
    assert!(bin.exists(), "CARGO_BIN_EXE_dreamvm-cli missing: {bin:?}");
    bin
}

/// The probe: every `Label=...` line is a deterministic parse / format /
/// classify result that must match byte-for-byte between DREAM and OTP.
const PROBE: &str = r#"#!/usr/bin/env escript
%%! -noshell
main(_) ->
    %% parse_address/1 -- relaxed IPv4 first, then IPv6.
    pa("pa_v4", "1.2.3.4"),
    pa("pa_v4_short", "1.2.3"),
    pa("pa_v4_oob", "256.1.1.1"),
    pa("pa_v4_lead0", "01.2.3.4"),
    pa("pa_v6_loop", "::1"),
    pa("pa_v6_any", "::"),
    pa("pa_v6_compress", "2001:db8::1"),
    pa("pa_v6_mapped", "::ffff:1.2.3.4"),
    pa("pa_v6_upper", "2001:DB8::1"),
    pa("pa_v6_bad", "2001:db8::g"),
    pa("pa_v6_2compress", "1::2::3"),
    pa("pa_garbage", "not an ip"),
    %% parse_ipv4_address/1 -- relaxed v4 only.
    pa4("p4_ok", "192.168.0.1"),
    pa4("p4_short", "1.2.3"),
    pa4("p4_v6", "::1"),
    %% parse_ipv6_address/1 -- v4-mapped first, then strict v6.
    pa6("p6_loop", "::1"),
    pa6("p6_v4_full", "1.2.3.4"),
    pa6("p6_v4_short", "1.2.3"),
    pa6("p6_v4_2", "1.2"),
    pa6("p6_v4_1", "1"),
    pa6("p6_v4_oob", "256.1.1.1"),
    pa6("p6_mapped", "::ffff:1.2.3.4"),
    %% parse_strict_address/1 -- strict v4 then strict v6.
    ps("strict_v4_short", "1.2.3"),
    ps("strict_v4", "1.2.3.4"),
    ps("strict_v6", "::1"),
    %% ntoa/1 -- RFC 5952 zero-compression.
    nt("nt_v4", {1,2,3,4}),
    nt("nt_v6_loop", {0,0,0,0,0,0,0,1}),
    nt("nt_v6_any", {0,0,0,0,0,0,0,0}),
    nt("nt_v6_compress", {16#2001,16#db8,0,0,0,0,0,1}),
    nt("nt_v6_midzero", {16#2001,0,0,16#db8,0,0,0,1}),
    nt("nt_v6_two_runs", {16#2001,0,0,1,0,0,0,2}),
    nt("nt_v6_single_zero", {1,0,2,3,4,5,6,7}),
    nt("nt_v6_mapped", {0,0,0,0,0,16#ffff,16#0102,16#0304}),
    nt("nt_v6_trailing", {16#fe80,0,0,0,0,0,0,0}),
    nt("nt_v6_full", {16#2001,16#db8,1,2,3,4,5,6}),
    nt("nt_bad", {1,2,3}),
    %% inet_parse:ntoa/1 -- same canonical form.
    ipnt("ipnt_compress", {16#2001,16#db8,0,0,0,0,0,1}),
    ipnt("ipnt_two_runs", {16#2001,0,0,1,0,0,0,2}),
    %% is_ip_address / is_ipv4_address / is_ipv6_address
    isip("is_v4", {1,2,3,4}),
    isip("is_v6", {0,0,0,0,0,0,0,1}),
    isip("is_bad", {1,2,3}),
    isip("is_oob", {256,1,1,1}),
    is4("is4_v4", {1,2,3,4}),
    is4("is4_v6", {0,0,0,0,0,0,0,1}),
    is6("is6_v6", {0,0,0,0,0,0,0,1}),
    is6("is6_v4", {1,2,3,4}),
    %% inet:ip/1 -- tuple short-circuit + literal/loopback resolution.
    ipf("ip_v4tup", {1,2,3,4}),
    ipf("ip_v4_oob", {256,1,1,1}),
    ipf("ip_v6tup", {0,0,0,0,0,0,0,1}),
    ipf("ip_str_lit", "1.2.3.4"),
    ipf("ip_str_loop", "127.0.0.1"),
    ipf("ip_num", 12345),
    %% inet_parse public parsers.
    ipa("ipa_v4", "1.2.3.4"),
    ipa("ipa_v6", "::1"),
    ipa("ipa_bad", "xyz"),
    ipp4("ipp4_ok", "1.2.3.4"),
    ipp6("ipp6_v6", "::1"),
    ipp6("ipp6_v4map", "1.2.3.4"),
    dom("dom_ok", "foo.example.com"),
    dom("dom_dash", "a-b.example"),
    dom("dom_lead_dash", "-bad.example"),
    dom("dom_empty", ""),
    %% inet:format_error/1
    fe("fe_nxdomain", nxdomain),
    fe("fe_econnrefused", econnrefused),
    fe("fe_eaddrinuse", eaddrinuse),
    fe("fe_etimedout", etimedout),
    fe("fe_unknown", some_random_atom),
    halt(0).

pa(L, S) -> o(L, inet:parse_address(S)).
pa4(L, S) -> o(L, inet:parse_ipv4_address(S)).
pa6(L, S) -> o(L, inet:parse_ipv6_address(S)).
ps(L, S) -> o(L, inet:parse_strict_address(S)).
nt(L, T) -> o(L, inet:ntoa(T)).
ipnt(L, T) -> o(L, inet_parse:ntoa(T)).
isip(L, T) -> o(L, inet:is_ip_address(T)).
is4(L, T) -> o(L, inet:is_ipv4_address(T)).
is6(L, T) -> o(L, inet:is_ipv6_address(T)).
ipf(L, X) -> o(L, inet:ip(X)).
ipa(L, S) -> o(L, inet_parse:address(S)).
ipp4(L, S) -> o(L, inet_parse:ipv4_address(S)).
ipp6(L, S) -> o(L, inet_parse:ipv6_address(S)).
dom(L, S) -> o(L, inet_parse:domain(S)).
fe(L, A) -> o(L, inet:format_error(A)).
o(L, V) -> io:format("~s=~p~n", [L, V]).
"#;

fn write_probe() -> PathBuf {
    let mut p = std::env::temp_dir();
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    p.push(format!(
        "dream-inet-parse-address-{}-{nanos}.escript",
        std::process::id()
    ));
    std::fs::write(&p, PROBE).expect("write probe escript");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mut perm = std::fs::metadata(&p).expect("stat probe").permissions();
        perm.set_mode(0o755);
        std::fs::set_permissions(&p, perm).expect("chmod probe");
    }
    p
}

/// Keep only the `Label=...` result lines, dropping each VM's incidental
/// boot/diagnostic chatter (and OTP's `catch`-deprecation noise).
fn result_lines(stdout: &[u8]) -> Vec<String> {
    String::from_utf8_lossy(stdout)
        .lines()
        .filter(|l| {
            let prefixes = [
                "pa_", "p4_", "p6_", "strict_", "nt_", "ipnt_", "is_", "is4_", "is6_", "ip_",
                "ipa_", "ipp4_", "ipp6_", "dom_", "fe_",
            ];
            prefixes.iter().any(|p| l.starts_with(p)) && l.contains('=')
        })
        .map(|l| l.to_string())
        .collect()
}

/// The deterministic IP parse / format / classify surface of `inet` and
/// `inet_parse` must be byte-identical on DREAM and OTP 29.0.1. A hard-coded
/// baseline pins the two bugs this sweep fixed (`parse_ipv6_address` v4-mapping
/// and `inet:ip/1` literal resolution) so a regression is loud even if OTP and
/// DREAM ever drift together.
#[test]
fn dream_inet_parse_address_matches_otp() {
    let Some(otp_root) = mise_otp_root() else {
        eprintln!("skip: dream_inet_parse_address_matches_otp requires mise OTP 29.0.1");
        return;
    };
    let script = write_probe();

    let otp_out = Command::new(otp_escript(&otp_root))
        .arg(&script)
        .output()
        .expect("spawn OTP escript");
    let otp_lines = result_lines(&otp_out.stdout);

    let dream_out = Command::new(dream_bin())
        .arg("escript")
        .arg(&script)
        .env("DREAM_OTP_ROOT", &otp_root)
        .env("RUST_LOG", "off")
        .output()
        .expect("spawn dream escript");
    let dream_lines = result_lines(&dream_out.stdout);

    let _ = std::fs::remove_file(&script);

    // Baseline sanity: pin the two fixed bugs and a representative slice of the
    // canonical IPv6 ntoa zero-compression so a silent OTP-baseline change is
    // caught here, not just in the DREAM-vs-OTP equality below.
    let baseline = |label: &str| -> String {
        otp_lines
            .iter()
            .find(|l| l.starts_with(&format!("{label}=")))
            .unwrap_or_else(|| panic!("OTP baseline missing label {label}"))
            .clone()
    };
    assert_eq!(
        baseline("p6_v4_full"),
        "p6_v4_full={ok,{0,0,0,0,0,65535,258,772}}",
        "sanity: OTP parse_ipv6_address v4-mapping baseline changed"
    );
    assert_eq!(
        baseline("ip_str_lit"),
        "ip_str_lit={ok,{1,2,3,4}}",
        "sanity: OTP inet:ip/1 literal-string baseline changed"
    );
    assert_eq!(
        baseline("nt_v6_two_runs"),
        "nt_v6_two_runs=\"2001:0:0:1::2\"",
        "sanity: OTP ntoa longest-run zero-compression baseline changed"
    );

    assert_eq!(
        dream_lines, otp_lines,
        "DREAM inet/inet_parse address surface diverged from OTP 29.0.1:\n  \
         dream={dream_lines:#?}\n  otp={otp_lines:#?}"
    );
}
