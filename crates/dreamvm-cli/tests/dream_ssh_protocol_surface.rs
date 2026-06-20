//! `dream escript` ssh API + protocol-surface differential: DREAM vs C BEAM
//! (OTP 29.0.1).
//!
//! This is the standing gate for the *non-load* ssh surface: the channel +
//! request-type + introspection + option-handling behaviour that does NOT
//! depend on the cross-VM socket-delivery scheduling residual. It runs an
//! in-process `ssh:daemon` and an `ssh:connect` client over loopback in ONE
//! DREAM VM, walks the `ssh` / `ssh_connection` API, and diffs the normalized
//! result lines against the SAME probe run under OTP's own `escript`.
//!
//! ## Why DREAM<->DREAM (both ends on DREAM), not DREAM<->OTP
//!
//! The DREAM ssh *client* <-> OTP ssh *daemon* handshake has a documented
//! residual: gen_tcp reader-task starvation under CPU contention times out
//! `ssh:connect` (the single-scheduler I/O / dispatch-cliff class, see
//! `docs/crates/dreamvm-sched.md` Gate-2 + the R6 socket-resource-migration
//! plan, and the `#[ignore]` on `dream_ssh_client_otp_daemon.rs`). Running BOTH
//! ends in one DREAM VM over loopback is the clean, deterministic path: it
//! isolates the ssh API + channel + introspection layers from the cross-VM
//! reader residual, and it is exactly what this test wants to gate. The OTP run
//! is the oracle for *what the shapes must be*, not a live peer. This mirrors
//! `dream_sftp_differential.rs` exactly.
//!
//! ## What it covers (the likeliest non-load divergences)
//!
//! - The `{ssh_cm, Conn, Msg}` message tuple shapes for an `exec` channel:
//!   `{data, Ch, 0, Data}`, `{eof, Ch}`, `{exit_status, Ch, S}`, `{closed, Ch}`
//!   and their delivery ORDER (the collected reply list).
//! - `ssh:connection_info/1` (the full key set) and `/2` (peer, user, sockname,
//!   client/server version, algorithms proplist keys).
//! - `ssh:daemon_info/1` key set, `ssh:channel_info/3`.
//! - `ssh_connection`: `session_channel/2,4`, `exec/4`, `subsystem/4` (missing
//!   subsystem -> `failure`), `send_eof/2`, `adjust_window/3`, second-channel
//!   reuse.
//! - The daemon option callbacks `connectfun` / `disconnectfun`.
//! - The `crypto` module surface the ssh app boots on: `code:get_mode/0`
//!   (interactive for a bare escript), `crypto:start/0` + `crypto:stop/0` (the
//!   deprecated `application:start/stop(crypto)` wrappers). These regression-
//!   guard the `init:get_argument(mode)` fix: synthesising `embedded` by default
//!   made `crypto:on_load/0` raise the "embedded mode" error and the first
//!   autoloaded `crypto:*` call surfaced a spurious `undef`.
//!
//! ## Hermetic + deterministic
//!
//! Each VM generates its own RSA host key in-process, binds the daemon on an
//! ephemeral port (`ssh:daemon(0, ...)`), reads the bound port back via
//! `ssh:daemon_info/1`, and forces `inet_db:set_lookup([file])` (DREAM ships no
//! `inet_gethost_native` resolver port; OTP honours `file` identically). The
//! exec handler echoes a fixed string, so every result line is a deterministic
//! `tag=Value` identical regardless of which VM ran it.
//!
//! ## NOT covered (out of scope -- a separate, principled divergence)
//!
//! `ssh:default_algorithms/0` reports a NARROWER kex/public_key set on DREAM
//! than on OTP (no `curve448-sha512`, no `ssh-ed448`, no `diffie-hellman-
//! group*`). This is NOT a bug to "fix" by advertising support: it is the
//! honest, crate-backed consequence of `dreamvm-bif-crypto` not implementing
//! curve448 / ed448 / finite-field DH (`crypto:supports()` advertises only
//! algorithms with a real backing BIF -- see `dreamvm-bif-crypto/src/supports.rs`
//! and ADR 0008's "no fabrication"). Advertising an unbacked algorithm would
//! make ssh negotiate a kex DREAM cannot perform. The negotiated SHARED subset
//! (curve25519 + the aes/hmac sets) is byte-identical, which is why every
//! handshake-bearing probe here matches. The narrower advertisement is left as
//! a documented capability gap, not asserted as a differential.
//!
//! OTP source authority (OTP 29.0.1 / ssh-6.0): `lib/ssh/src/ssh.erl`
//! (`connect/4`, `daemon/2`, `connection_info/1,2`, `daemon_info/1`,
//! `channel_info/3`), `lib/ssh/src/ssh_connection.erl` (`session_channel/2,4`,
//! `exec/4`, `subsystem/4`, `send_eof/2`, `adjust_window/3`), and the
//! `{ssh_cm, _, _}` message protocol in `ssh_connection_handler.erl`.

use std::path::{Path, PathBuf};
use std::process::Command;

/// The `mise`-pinned OTP install root. `None` when not installed (CI without
/// `mise install` skips rather than fails).
fn mise_otp_root() -> Option<PathBuf> {
    let home = std::env::var_os("HOME")?;
    let root = Path::new(&home).join(".local/share/mise/installs/erlang/29.0.1");
    root.is_dir().then_some(root)
}

fn otp_bin(otp_root: &Path, name: &str) -> PathBuf {
    otp_root.join("bin").join(name)
}

/// The DREAM binary under test, invoked as the `escript` subcommand.
fn dream_bin() -> PathBuf {
    let bin = PathBuf::from(env!("CARGO_BIN_EXE_dreamvm-cli"));
    assert!(bin.exists(), "CARGO_BIN_EXE_dreamvm-cli missing: {bin:?}");
    bin
}

fn tempdir(tag: &str) -> PathBuf {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let p = std::env::temp_dir().join(format!(
        "dream-ssh-proto-{tag}-{}-{nanos}",
        std::process::id()
    ));
    std::fs::create_dir_all(&p).expect("create tempdir");
    p
}

/// The ssh protocol-surface probe escript -- the SAME module on both VMs.
/// Boots an in-process `ssh:daemon` with password auth + a `{exec, {direct,F}}`
/// echo handler + connect/disconnect callbacks, opens a client connection over
/// loopback, and walks the introspection + channel + message-protocol surface.
/// Every line is a normalized `tag=Value`, deterministic across VMs.
const SSH_PROBE: &str = r##"#!/usr/bin/env escript
%%!
main([WorkDir]) ->
    SysDir = filename:join(WorkDir, "sys"),
    UserDir = filename:join(WorkDir, "user"),
    [ok = filelib:ensure_dir(filename:join(D, "x")) || D <- [SysDir, UserDir]],

    %% The crypto module surface ssh boots on. These regression-guard the
    %% init:get_argument(mode) fix: a bare escript must report `interactive`
    %% (NOT `embedded`), or crypto:on_load/0 raises and the first autoloaded
    %% crypto:* call surfaces a spurious undef.
    pr("code_get_mode", code:get_mode()),
    pr("crypto_start", crypto:start()),
    pr("crypto_stop", crypto:stop()),

    Key = public_key:generate_key({rsa, 2048, 65537}),
    Pem = public_key:pem_encode([public_key:pem_entry_encode('RSAPrivateKey', Key)]),
    ok = file:write_file(filename:join(SysDir, "ssh_host_rsa_key"), Pem),
    inet_db:set_lookup([file]),
    ok = ssh:start(),

    Self = self(),
    {ok, Daemon} = ssh:daemon(0, [
        {system_dir, SysDir},
        {user_dir, UserDir},
        {auth_methods, "password"},
        {user_passwords, [{"bob", "secret"}]},
        {exec, {direct, fun(Cmd) -> {ok, list_to_binary(["echoed:", Cmd])} end}},
        {connectfun, fun(User, _Peer, _Method) -> Self ! {connected, User}, ok end},
        {disconnectfun, fun(_Reason) -> Self ! disconnected, ok end}
    ]),

    %% daemon_info/1 -- the introspection key set.
    {ok, DInfo} = ssh:daemon_info(Daemon),
    Port = proplists:get_value(port, DInfo),
    pr("daemon_info_keys", lists:sort([K || {K, _} <- DInfo])),

    {ok, Conn} = ssh:connect("127.0.0.1", Port, [
        {user, "bob"},
        {password, "secret"},
        {user_dir, UserDir},
        {silently_accept_hosts, true},
        {user_interaction, false}
    ], 15000),

    %% connectfun must have fired with the authed user.
    receive {connected, CU} -> pr("connectfun_user", CU)
    after 5000 -> pr("connectfun_user", timeout) end,

    %% connection_info/2 -- per-key shapes (mask the volatile peer/sockname
    %% port + version string; assert the proplist TAGS, which is the contract).
    pr("ci_peer_tag", tag_of(ssh:connection_info(Conn, [peer]))),
    pr("ci_sockname_tag", tag_of(ssh:connection_info(Conn, [sockname]))),
    [{user, CIUser}] = ssh:connection_info(Conn, [user]),
    pr("ci_user", CIUser),
    pr("ci_client_version_shape", cv_shape(ssh:connection_info(Conn, [client_version]))),
    pr("ci_server_version_shape", cv_shape(ssh:connection_info(Conn, [server_version]))),

    %% connection_info/1 -- the full key set.
    AllCI = ssh:connection_info(Conn),
    pr("ci_all_keys", lists:sort([K || {K, _} <- AllCI])),

    %% the algorithms proplist key set (negotiated, shared subset).
    [{algorithms, AL}] = ssh:connection_info(Conn, [algorithms]),
    pr("ci_alg_keys", lists:sort([K || {K, _} <- AL])),

    %% exec channel: the {ssh_cm, _, _} message protocol shapes + order.
    {ok, Ch} = ssh_connection:session_channel(Conn, 15000),
    pr("exec_ret", ssh_connection:exec(Conn, Ch, "hello-world", 15000)),
    pr("exec_reply", collect(Conn, Ch, [])),

    %% channel_info/3 with empty key list.
    pr("channel_info_empty", ssh:channel_info(Conn, Ch, [])),

    %% session_channel/4 (explicit window/packet) + a second exec on it.
    {ok, Ch2} = ssh_connection:session_channel(Conn, 65536, 32768, 15000),
    pr("session_channel_4_is_int", is_integer(Ch2)),
    success = ssh_connection:exec(Conn, Ch2, "second", 15000),
    pr("exec_reply_2", collect(Conn, Ch2, [])),

    %% subsystem on a fresh channel with no registered subsystem -> failure.
    {ok, Ch3} = ssh_connection:session_channel(Conn, 15000),
    pr("subsystem_missing", ssh_connection:subsystem(Conn, Ch3, "nope", 15000)),

    %% send_eof + adjust_window return shapes.
    {ok, Ch4} = ssh_connection:session_channel(Conn, 15000),
    pr("send_eof", ssh_connection:send_eof(Conn, Ch4)),
    pr("adjust_window", ssh_connection:adjust_window(Conn, Ch4, 1024)),

    %% close returns + the disconnectfun fires.
    pr("conn_close", ssh:close(Conn)),
    receive disconnected -> pr("disconnectfun", fired)
    after 5000 -> pr("disconnectfun", timeout) end,

    halt(0).

%% Collect the {ssh_cm, Conn, Msg} channel-reply stream into a normalized,
%% order-preserving list -- the message-protocol contract under test.
collect(Conn, Ch, Acc) ->
    receive
        {ssh_cm, Conn, {data, Ch, T, Data}} -> collect(Conn, Ch, [{data, T, Data} | Acc]);
        {ssh_cm, Conn, {eof, Ch}} -> collect(Conn, Ch, [eof | Acc]);
        {ssh_cm, Conn, {exit_status, Ch, S}} -> collect(Conn, Ch, [{exit_status, S} | Acc]);
        {ssh_cm, Conn, {exit_signal, Ch, Sig, _, _}} -> collect(Conn, Ch, [{exit_signal, Sig} | Acc]);
        {ssh_cm, Conn, {closed, Ch}} -> lists:reverse([closed | Acc]);
        _Other -> collect(Conn, Ch, Acc)
    after 15000 -> {timeout, lists:reverse(Acc)}
    end.

%% The tag of the single-key connection_info/2 proplist (peer / sockname carry
%% a volatile address, so assert the tag, not the value).
tag_of([{Tag, _} | _]) -> Tag.

%% {{Major,Minor}, _VersionString} -- assert the {2,0} protocol pair, mask the
%% (identical-but-incidental) "SSH-2.0-Erlang/..." banner string.
cv_shape([{_K, {Vsn, Str}}]) when is_list(Str) -> {Vsn, is_list(Str)};
cv_shape(Other) -> Other.

pr(Tag, Val) -> io:format("~s=~p~n", [Tag, Val]).
"##;

/// Write the shared probe into a tempdir and return its path.
fn write_probe() -> PathBuf {
    let dir = tempdir("probe");
    let script = dir.join("ssh_proto_probe.escript");
    std::fs::write(&script, SSH_PROBE).expect("write ssh proto probe escript");
    script
}

/// Run the probe and return its normalized, sorted result lines (the `tag=...`
/// lines only -- ssh/crypto report noise on stderr is dropped). A fresh work
/// dir per run keeps the runs independent.
fn run_probe(mut cmd: Command, script: &Path, tag: &str) -> Vec<String> {
    let work = tempdir(tag);
    let out = cmd
        .arg(script)
        .arg(&work)
        .output()
        .unwrap_or_else(|e| panic!("spawn {tag} ssh proto probe: {e}"));
    let stdout = String::from_utf8_lossy(&out.stdout);
    let mut lines: Vec<String> = stdout
        .lines()
        .filter(|l| {
            l.split_once('=').is_some_and(|(k, _)| {
                !k.is_empty() && k.bytes().all(|b| b == b'_' || b.is_ascii_alphanumeric())
            })
        })
        .map(str::to_owned)
        .collect();
    lines.sort();
    assert!(
        !lines.is_empty(),
        "{tag} ssh proto probe produced no result lines (exit={:?})\nstdout:\n{stdout}\nstderr:\n{}",
        out.status.code(),
        String::from_utf8_lossy(&out.stderr),
    );
    lines
}

/// The differential gate: the ssh API + protocol surface (channel + message
/// shapes + introspection + option callbacks + the crypto boot surface) must
/// produce identical results under DREAM and under C BEAM.
///
/// Self-skips cleanly (no failure) when the `mise`-pinned OTP 29.0.1 is not
/// installed, so a box without `mise install` does not red the suite.
#[test]
fn dream_ssh_protocol_surface_matches_otp() {
    let Some(otp_root) = mise_otp_root() else {
        eprintln!(
            "skip: dream_ssh_protocol_surface_matches_otp requires mise OTP 29.0.1 \
             (run `mise install`)"
        );
        return;
    };

    let probe = write_probe();

    // OTP oracle: the exact result lines DREAM must reproduce.
    let otp_lines = run_probe(Command::new(otp_bin(&otp_root, "escript")), &probe, "otp");

    // DREAM: both the ssh daemon and client in one DREAM VM over loopback,
    // consuming OTP's own ssh `.beam` from the install tree (ADR 0012).
    let mut dream_cmd = Command::new(dream_bin());
    dream_cmd
        .arg("escript")
        .env("DREAM_OTP_ROOT", &otp_root)
        .env("RUST_LOG", "off");
    let dream_lines = run_probe(dream_cmd, &probe, "dream");

    assert_eq!(
        dream_lines,
        otp_lines,
        "DREAM ssh protocol surface diverged from C BEAM.\nDREAM:\n{}\nOTP:\n{}",
        dream_lines.join("\n"),
        otp_lines.join("\n"),
    );
}
