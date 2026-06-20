//! Differential probe for the modern `socket` module (the NIF-based socket
//! API, distinct from `gen_tcp`/`inet`) and the `gen_tcp {inet_backend, socket}`
//! option, against OTP 29.0.1.
//!
//! ## What this guards
//!
//! DREAM does not ship the `socket_nif` C NIF (`socket_nif.c` is a ~30k-line
//! driver outside the v0.6 scope). The Erlang-level `socket.beam` /
//! `prim_socket.beam` modules load fine from the OTP code path, but every
//! `prim_socket:nif_*` call falls back to its `erlang:nif_error(notsup)` body
//! -- exactly an "esock support disabled" OTP build.
//!
//! The bug this fixes: in real ERTS `prim_socket` is *preloaded*, so
//! `erl_init:start/2`'s `if_loaded(prim_socket, fun prim_socket:on_load/0 ...)`
//! always fires and populates the `persistent_term` tables
//! (`{prim_socket, protocols}`, ...) that the `socket` encoders consult. DREAM
//! ships its own `dreamvm_boot_driver` and lazy-loads `prim_socket`, so that
//! block never ran: the tables stayed empty and `socket:open(inet, stream,
//! tcp)` bottomed out in a raw `persistent_term:get/1` `badarg` (missing key)
//! instead of the OTP-faithful esock-disabled value. The boot driver now runs
//! `prim_socket:on_load/0` + `prim_net:on_load/0` up front (the `erl_init`
//! analogue), so the surface degrades like esock-disabled OTP.
//!
//! ## Why not a naive byte-compare of the whole surface
//!
//! OTP 29.0.1 ships with esock ENABLED, so `socket:open` succeeds there and
//! returns a live `#Ref`. DREAM (no NIF) returns an esock-disabled error. Those
//! cannot match byte-for-byte. So this test asserts two things:
//!
//!   1. DREAM's `socket:*` surface produces the OTP-faithful *esock-disabled*
//!      contract (an honest typed error / `notsup`, never a raw `badarg` from a
//!      missing persistent_term key, never a silent `undefined`).
//!   2. The headline `gen_tcp` round-trip with `{inet_backend, socket}` works
//!      and is byte-identical on DREAM and OTP -- DREAM's `gen_tcp` BIFs shadow
//!      the module wholesale, so the backend option is a no-op and the
//!      connect/accept/send/recv round-trip succeeds either way.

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
    let bin = PathBuf::from(env!("CARGO_BIN_EXE_dreamvm-cli"));
    assert!(bin.exists(), "CARGO_BIN_EXE_dreamvm-cli missing: {bin:?}");
    bin
}

/// The esock-disabled contract probe: each `socket:*` entry point that creates
/// or interrogates the NIF must produce an honest typed error / value, not a
/// raw `badarg` from an uninitialised persistent_term table.
const ESOCK_PROBE: &str = r#"#!/usr/bin/env escript
%%! -noshell
main(_) ->
    p("open_tcp", fun() -> socket:open(inet, stream, tcp) end),
    p("open_default", fun() -> socket:open(inet, stream, default) end),
    p("open_udp", fun() -> socket:open(inet, dgram, udp) end),
    p("which_sockets", fun() -> socket:which_sockets() end),
    p("info_nif_result", fun() -> maps:get(load_nif_result, socket:info()) end),
    p("monitor_badarg", fun() -> socket:monitor(not_a_socket) end),
    halt(0).
p(Label, F) ->
    R = try F() catch C:E -> {caught, C, E} end,
    io:format("~s=~p~n", [Label, R]).
"#;

/// The `gen_tcp {inet_backend, socket}` round-trip: a loopback
/// connect/accept/send/recv that must return the sent bytes identically on
/// DREAM and OTP.
const BACKEND_PROBE: &str = r#"#!/usr/bin/env escript
%%! -noshell
main(_) ->
    R = try
        {ok, L} = gen_tcp:listen(0, [{inet_backend, socket}, binary, {active, false}]),
        {ok, Port} = inet:port(L),
        {ok, C} = gen_tcp:connect("127.0.0.1", Port,
                                  [{inet_backend, socket}, binary, {active, false}]),
        {ok, A} = gen_tcp:accept(L),
        ok = gen_tcp:send(C, <<"hello-sock">>),
        {ok, Got} = gen_tcp:recv(A, 0, 2000),
        gen_tcp:close(C), gen_tcp:close(A), gen_tcp:close(L),
        Got
    catch Cl:E -> {caught, Cl, E} end,
    io:format("backend_roundtrip=~p~n", [R]),
    halt(0).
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

fn line_starting<'a>(stdout: &'a str, prefix: &str) -> Option<&'a str> {
    stdout.lines().find(|l| l.starts_with(prefix))
}

/// DREAM's `socket:*` surface must degrade like an esock-disabled OTP build:
/// honest typed errors / values, never a raw `badarg` from a missing
/// persistent_term key and never a silent `undefined` `load_nif_result`.
#[test]
fn dream_socket_module_esock_disabled_contract() {
    let script = write_probe("dream-socket-esock", ESOCK_PROBE);

    let dream_out = Command::new(dream_bin())
        .arg("escript")
        .arg(&script)
        .env("RUST_LOG", "off")
        .output()
        .expect("spawn dream escript");
    let _ = std::fs::remove_file(&script);

    let stdout = String::from_utf8_lossy(&dream_out.stdout);

    // A named protocol that the empty NIF-supports table cannot encode degrades
    // to the OTP `prim_socket:open/4` `throw({invalid, {protocol, _}})` ->
    // `{error, {invalid, ...}}` value -- NOT a raw badarg.
    assert_eq!(
        line_starting(&stdout, "open_tcp="),
        Some("open_tcp={error,{invalid,{protocol,tcp}}}"),
        "socket:open(inet,stream,tcp) must surface the esock-disabled \
         {{error,{{invalid,...}}}} value, not a raw badarg.\nfull stdout:\n{stdout}"
    );
    assert_eq!(
        line_starting(&stdout, "open_udp="),
        Some("open_udp={error,{invalid,{protocol,udp}}}"),
        "socket:open(inet,dgram,udp) esock-disabled contract drifted.\n{stdout}"
    );
    // The default protocol skips the supports table and reaches nif_open/4
    // directly, whose stub raises error:notsup.
    assert_eq!(
        line_starting(&stdout, "open_default="),
        Some("open_default={caught,error,notsup}"),
        "socket:open(inet,stream,default) must raise error:notsup (the \
         unloaded nif_open stub), not a badarg.\n{stdout}"
    );
    // The socket_registry process is running (prim_socket:on_load spawned it),
    // so which_sockets returns an empty list, not a badarg.
    assert_eq!(
        line_starting(&stdout, "which_sockets="),
        Some("which_sockets=[]"),
        "socket:which_sockets() must return [] (registry running), not badarg.\n{stdout}"
    );
    // socket:info/0 must report an honest "NIF not loaded" rather than the
    // silent `undefined` that an un-run on_load produced.
    assert_eq!(
        line_starting(&stdout, "info_nif_result="),
        Some("info_nif_result={error,{load,not_supported}}"),
        "socket:info() load_nif_result must be the honest {{error,{{load,\
         not_supported}}}}, not undefined.\n{stdout}"
    );
    // Pure argument validation in socket.erl (no NIF) is unaffected: a non-socket
    // arg to monitor/1 raises badarg, same as OTP.
    assert_eq!(
        line_starting(&stdout, "monitor_badarg="),
        Some("monitor_badarg={caught,error,badarg}"),
        "socket:monitor(not_a_socket) must raise badarg (pure guard).\n{stdout}"
    );
}

/// The `gen_tcp {inet_backend, socket}` connect/accept/send/recv round-trip
/// must work and be byte-identical on DREAM and OTP 29.0.1. DREAM's `gen_tcp`
/// BIFs shadow the whole module, so the backend option is a no-op and the
/// round-trip rides the same inet path either way.
#[test]
fn dream_gen_tcp_inet_backend_socket_roundtrip_matches_otp() {
    let Some(otp_root) = mise_otp_root() else {
        eprintln!("skip: requires mise OTP 29.0.1");
        return;
    };
    let script = write_probe("dream-socket-backend", BACKEND_PROBE);

    let otp_out = Command::new(otp_bin(&otp_root, "escript"))
        .arg(&script)
        .output()
        .expect("spawn OTP escript");
    let otp_line = {
        let s = String::from_utf8_lossy(&otp_out.stdout);
        line_starting(&s, "backend_roundtrip=").map(str::to_string)
    };

    let dream_out = Command::new(dream_bin())
        .arg("escript")
        .arg(&script)
        .env("RUST_LOG", "off")
        .output()
        .expect("spawn dream escript");
    let dream_line = {
        let s = String::from_utf8_lossy(&dream_out.stdout);
        line_starting(&s, "backend_roundtrip=").map(str::to_string)
    };

    let _ = std::fs::remove_file(&script);

    assert_eq!(
        otp_line.as_deref(),
        Some("backend_roundtrip=<<\"hello-sock\">>"),
        "sanity: OTP 29.0.1 {{inet_backend, socket}} round-trip baseline changed"
    );
    assert_eq!(
        dream_line, otp_line,
        "DREAM gen_tcp {{inet_backend, socket}} round-trip diverged from OTP 29.0.1:\n  \
         dream={dream_line:?}\n  otp={otp_line:?}"
    );
}
