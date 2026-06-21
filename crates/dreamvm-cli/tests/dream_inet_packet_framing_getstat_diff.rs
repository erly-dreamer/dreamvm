//! Differential tests for two loopback `gen_tcp` / `inet` divergences traced
//! 2026-06-21 during the socket option / packet-mode sweep, driving the real
//! bytecode dispatch path in `dream escript` and byte-comparing against OTP
//! 29.0.1.
//!
//! ## Residual 1: `gen_tcp:send` packet length-prefix framing
//!
//! A socket opened with `{packet, 1|2|4}` frames every `gen_tcp:send` payload
//! with a big-endian length header (`inet_drv` `tcp_send` prepends the 1-, 2-,
//! or 4-byte length per `?INET_LOPT_PACKET`). DREAM's `bif_send/2` wrote the
//! raw payload with NO header, so a `{packet, N}` peer (or `inet:recv` on the
//! same connection in raw mode) saw `<<"abc">>` where OTP put `<<0,3,"abc">>`.
//! That breaks every length-prefixed protocol on loopback (a `{packet, 2}`
//! request/response never reassembles -> the receiver `recv` times out).
//!
//! The deterministic probe: connect with `{packet, 2}`, send `<<"abc">>`, and
//! have the peer `recv` in raw (`{packet, 0}`) mode -- it must observe the
//! 2-byte length header `<<0,3,97,98,99>>`.
//!
//! ## Residual 2: `inet:getstat/1,2`
//!
//! `inet:getstat(S, What)` delegates to `prim_inet:getstat(S, What)`, guarded
//! `when is_port(S)`. DREAM sockets are resources (`is_port(S) == false`), so
//! the clause never matched -> `function_clause` and the call crashed instead
//! of returning `{ok, [{recv_oct, N}, ...]}`. DREAM now intercepts
//! `inet:getstat/1,2` as a BIF returning the live per-socket counters.
//!
//! Both are deterministic on any box (pure loopback round-trips), so the
//! comparison is exact. Skips when the mise-pinned OTP is not installed (CI
//! without `mise install`).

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

/// Probe for residual 1: a `{packet, 2}` sender's wire bytes, read raw by the
/// peer. OTP frames `<<"abc">>` as `<<0,3,97,98,99>>`; an unframed DREAM send
/// produced `<<97,98,99>>`.
const PROBE_FRAMING: &str = r#"#!/usr/bin/env escript
%%! -noshell
main(_) ->
    {ok, L} = gen_tcp:listen(0, [binary, {active, false}, {reuseaddr, true}]),
    {ok, Port} = inet:port(L),
    Parent = self(),
    spawn(fun() ->
        {ok, S} = gen_tcp:connect({127,0,0,1}, Port, [binary, {active, false}, {packet, 2}]),
        ok = gen_tcp:send(S, <<"abc">>),
        timer:sleep(300),
        gen_tcp:close(S),
        Parent ! sender_done
    end),
    {ok, A} = gen_tcp:accept(L, 3000),
    R = case gen_tcp:recv(A, 0, 3000) of
            {ok, Raw} -> Raw;
            Other -> Other
        end,
    io:format("framing=~w~n", [R]),
    receive sender_done -> ok after 3000 -> ok end,
    gen_tcp:close(A), gen_tcp:close(L),
    halt(0).
"#;

/// Probe for residual 2: `inet:getstat/1` keys (sorted) and a subset call.
/// OTP returns the full counter proplist; DREAM crashed (`is_port` clause).
const PROBE_GETSTAT: &str = r#"#!/usr/bin/env escript
%%! -noshell
main(_) ->
    {ok, L} = gen_tcp:listen(0, [binary, {active, false}, {reuseaddr, true}]),
    {ok, Port} = inet:port(L),
    Parent = self(),
    spawn(fun() ->
        {ok, S} = gen_tcp:connect({127,0,0,1}, Port, [binary, {active, false}]),
        ok = gen_tcp:send(S, <<"xyz">>),
        timer:sleep(300),
        gen_tcp:close(S),
        Parent ! sender_done
    end),
    {ok, A} = gen_tcp:accept(L, 3000),
    {ok, _} = gen_tcp:recv(A, 0, 3000),
    Keys = case inet:getstat(A) of
               {ok, Stats} -> lists:sort([K || {K, _} <- Stats]);
               E1 -> E1
           end,
    io:format("getstat_keys=~w~n", [Keys]),
    RecvPos = case inet:getstat(A, [recv_oct]) of
                  {ok, [{recv_oct, N}]} -> N >= 3;
                  E2 -> E2
              end,
    io:format("getstat_recv_oct_ge3=~w~n", [RecvPos]),
    receive sender_done -> ok after 3000 -> ok end,
    gen_tcp:close(A), gen_tcp:close(L),
    halt(0).
"#;

fn write_probe(name: &str, body: &str) -> PathBuf {
    let mut p = std::env::temp_dir();
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    p.push(format!(
        "dream-{name}-{}-{nanos}.escript",
        std::process::id()
    ));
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

/// Extract the `Label=Result` line for `label`, or `None` if absent.
fn result_line<'a>(stdout: &'a str, label: &str) -> Option<&'a str> {
    stdout.lines().find(|l| l.starts_with(&format!("{label}=")))
}

/// Run `script` under both OTP `escript` and `dream escript`, returning
/// `(otp_stdout, dream_stdout)`.
fn run_both(otp_root: &Path, script: &Path) -> (String, String) {
    let otp_out = Command::new(otp_bin(otp_root, "escript"))
        .arg(script)
        .output()
        .expect("spawn OTP escript");
    let dream_out = Command::new(dream_bin())
        .arg("escript")
        .arg(script)
        .env("DREAM_OTP_ROOT", otp_root)
        .env("RUST_LOG", "off")
        .output()
        .expect("spawn dream escript");
    (
        String::from_utf8_lossy(&otp_out.stdout).into_owned(),
        String::from_utf8_lossy(&dream_out.stdout).into_owned(),
    )
}

/// Residual 1: a `{packet, 2}` send frames its payload with a 2-byte big-endian
/// length header. DREAM must match OTP byte-for-byte (`framing=<<0,3,97,98,99>>`)
/// -- before the fix DREAM wrote the unframed `<<97,98,99>>`.
#[test]
fn packet2_send_frames_length_prefix_like_otp() {
    let Some(otp_root) = mise_otp_root() else {
        eprintln!("skip: packet2_send_* requires mise OTP 29.0.1");
        return;
    };
    let script = write_probe("inet-packet-framing", PROBE_FRAMING);
    let (otp_stdout, dream_stdout) = run_both(&otp_root, &script);
    let _ = std::fs::remove_file(&script);

    let otp_line = result_line(&otp_stdout, "framing")
        .unwrap_or_else(|| panic!("OTP did not emit framing:\n{otp_stdout}"));
    let dream_line = result_line(&dream_stdout, "framing")
        .unwrap_or_else(|| panic!("DREAM did not emit framing:\n{dream_stdout}"));

    assert_eq!(
        otp_line, "framing=<<0,3,97,98,99>>",
        "sanity: OTP 29.0.1 {{packet,2}} send-framing baseline changed"
    );
    assert_eq!(
        dream_line, otp_line,
        "gen_tcp:send {{packet,2}} length-prefix framing diverged from OTP:\n  \
         dream={dream_line}\n  otp={otp_line}\n\
         (a {{packet, N}} socket must prepend the big-endian length header on \
          send; an unframed send breaks every length-prefixed protocol)"
    );
}

/// Residual 2: `inet:getstat/1,2` returns the live counter proplist instead of
/// crashing on the `is_port` clause. The full-key set (sorted) and a positive
/// `recv_oct` after a 3-byte recv must match OTP.
#[test]
fn getstat_returns_counters_like_otp() {
    let Some(otp_root) = mise_otp_root() else {
        eprintln!("skip: getstat_* requires mise OTP 29.0.1");
        return;
    };
    let script = write_probe("inet-getstat", PROBE_GETSTAT);
    let (otp_stdout, dream_stdout) = run_both(&otp_root, &script);
    let _ = std::fs::remove_file(&script);

    for label in ["getstat_keys", "getstat_recv_oct_ge3"] {
        let otp_line = result_line(&otp_stdout, label)
            .unwrap_or_else(|| panic!("OTP did not emit {label}:\n{otp_stdout}"));
        let dream_line = result_line(&dream_stdout, label)
            .unwrap_or_else(|| panic!("DREAM did not emit {label}:\n{dream_stdout}"));
        assert_eq!(
            dream_line, otp_line,
            "inet:getstat diverged from OTP 29.0.1 for {label}:\n  \
             dream={dream_line}\n  otp={otp_line}\n\
             (inet:getstat/1,2 must return {{ok, [{{recv_oct, N}}, ...]}} -- \
              DREAM sockets are resources so the prim_inet is_port clause never \
              matched and the call crashed)"
        );
    }

    // Sanity: OTP exposes the full counter key set.
    assert_eq!(
        result_line(&otp_stdout, "getstat_keys"),
        Some(
            "getstat_keys=[recv_avg,recv_cnt,recv_dvi,recv_max,recv_oct,send_avg,send_cnt,send_max,send_oct,send_pend]"
        ),
        "sanity: OTP 29.0.1 inet:getstat/1 key set changed"
    );
}
