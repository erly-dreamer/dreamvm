//! `dream escript` SSH TCP/IP-forwarding + host-key differential: DREAM vs
//! C BEAM (OTP 29.0.1).
//!
//! The standing gate for the SSH *forwarding* (tunneling) channels and the
//! client-side *host-key verification* path -- the surfaces the SFTP / exec /
//! pubkey-auth differentials do not exercise:
//!
//!   * **direct-tcpip (local forward)** -- `ssh:tcpip_tunnel_to_server/6`. The
//!     client opens a `direct-tcpip` channel; a local listener forwards a byte
//!     stream through ssh to a target the server reaches. The probe forwards a
//!     64 KiB full-byte-range payload through an echo target and checks the
//!     SHA-256 round-trips byte-exact (the channel-open originator/connected
//!     host:port encoding + the `SSH_MSG_CHANNEL_DATA` framing have to match).
//!   * **forwarded-tcpip (remote forward)** -- `ssh:tcpip_tunnel_from_server/6`.
//!     A `tcpip-forward` global request makes the server listen and forward
//!     back to the client over a `forwarded-tcpip` channel. Same 64 KiB
//!     integrity check in reverse.
//!   * **host-key verification** -- the client `known_hosts` flow
//!     (`ssh_file:is_host_key` / `add_host_key`): first connect with
//!     `silently_accept_hosts` persists the key; a second connect with
//!     `silently_accept_hosts=false` must succeed from `known_hosts`; then the
//!     stored key is corrupted and the reconnect must be *rejected* (a real
//!     host-key MISMATCH, `user_interaction=false` so no prompt).
//!   * **ed25519 host key** -- the daemon serves an `ssh-ed25519` host key the
//!     VM generates in-process (`public_key:pem_entry_encode('PrivateKeyInfo',
//!     EdKey)` -> PKCS#8), and the client negotiates `hkey='ssh-ed25519'`.
//!
//! ## Why this gate exists (the ed25519 PKCS#8 codec divergence)
//!
//! An `ssh-ed25519` host key round-trips through `public_key`'s PKCS#8 codec:
//! `pem_entry_encode('PrivateKeyInfo', EdKey)` -> `der_encode('PrivateKeyInfo',
//! #'ECPrivateKey'{parameters={namedCurve, ?'id-Ed25519'}})` to WRITE the key,
//! and `der_decode('PrivateKeyInfo', Der)` -> `#'ECPrivateKey'{version=1, ...}`
//! to LOAD it (public_key.erl, the Edwards `CurvePrivateKey` / `OneAsymmetricKey`
//! clauses). DREAM's `public_key` ASN.1 codec (`dreamvm_bif_crypto::pki`) knew
//! the rsaEncryption and id-ecPublicKey PKCS#8 algorithms but NOT the Edwards
//! curves, so:
//!   * `der_decode('PrivateKeyInfo', <ed25519 pkcs8>)` raised
//!     `{badarg, {unsupported_type, 'CurvePrivateKey'}}`, and an ssh daemon
//!     given an `ssh_host_ed25519_key` failed with `"No host key available"`;
//!   * `pem_entry_encode('PrivateKeyInfo', EdKey)` raised
//!     `{unsupported_type, 'PrivateKeyInfo'}`, so a VM could not even write an
//!     ed25519 host key in-process.
//!
//! Both directions are closed (`dreamvm-bif-crypto::pki`:
//! `decode_private_key_info` + `encode_curve_private_key_info`, the Edwards
//! 1.3.101.112 / 1.3.101.113 branch); the byte-exact codec is the inverse of
//! the existing rsa/ec PKCS#8 paths. This test is the end-to-end proof that an
//! ssh ed25519 host key now loads, signs, and verifies across the handshake,
//! and that the tunnel channels forward bytes identically to C BEAM.
//!
//! ## Why DREAM<->DREAM (both ends on DREAM), single daemon over loopback
//!
//! Same rationale as `dream_sftp_differential.rs` / `dream_ssh_pubkey_auth_diff.rs`:
//! the DREAM ssh *client* <-> OTP ssh *daemon* handshake has a documented
//! residual (gen_tcp reader-task starvation under CPU contention times out
//! `ssh:connect` -- the single-scheduler I/O / dispatch-cliff class, see
//! `docs/crates/dreamvm-sched.md` Gate-2 + R6, and the `#[ignore]` on
//! `dream_ssh_client_otp_daemon.rs`). Running BOTH ends in one DREAM VM over
//! loopback isolates the forwarding + host-key + crypto layers from that
//! cross-VM reader residual. Each connect is short-lived (a tunnel round-trip
//! or a host-key check), so the long-lived-daemon contention that re-triggers
//! the cliff does not arise -- verified deterministic across repeated runs.
//!
//! ## Hermetic + deterministic
//!
//! Each VM generates its own ed25519 host key in-process, binds the daemon on
//! an ephemeral port (`ssh:daemon(0, ...)` + `ssh:daemon_info/1`), and the
//! tunnels/echo target use ephemeral ports -- no fixed ports, no port files, no
//! timing sleeps. `inet_db:set_lookup([file])` forces the file resolver (DREAM
//! ships no `inet_gethost_native` port; OTP honours it identically). Every line
//! is a normalized `tag=Result`, deterministic regardless of which VM ran it.
//!
//! OTP source authority (OTP 29.0.1 / ssh-6.0): `lib/ssh/src/ssh.erl`
//! (`tcpip_tunnel_to_server/6`, `tcpip_tunnel_from_server/6`, `connect/4`,
//! `daemon/2`, `connection_info/2`), `lib/ssh/src/ssh_connection.erl` (the
//! `direct-tcpip` / `forwarded-tcpip` channel-open + `tcpip-forward` global
//! request), `lib/ssh/src/ssh_file.erl` (`is_host_key` / `add_host_key`),
//! `lib/public_key/src/public_key.erl` (`der_encode/der_decode('PrivateKeyInfo',
//! _)`, the Edwards `CurvePrivateKey` / `OneAsymmetricKey` clauses).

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
    let p = std::env::temp_dir().join(format!("dream-sshtun-{tag}-{}-{nanos}", std::process::id()));
    std::fs::create_dir_all(&p).expect("create tempdir");
    p
}

/// The shared forwarding + host-key probe -- the SAME module on both VMs. Starts
/// an in-process `ssh:daemon` with an ed25519 host key and TCP/IP forwarding
/// enabled, then exercises: a direct-tcpip tunnel (64 KiB integrity), a
/// forwarded-tcpip tunnel (64 KiB integrity), the host-key reverify + mismatch
/// flow, and the negotiated host-key algorithm. Every line is a normalized
/// `tag=Result`, so the output is deterministic and identical regardless of
/// which VM ran it.
const TUNNEL_PROBE: &str = r##"#!/usr/bin/env escript
%%!
main([WorkDir]) ->
    inet_db:set_lookup([file]),
    ok = ssh:start(),
    Sys = filename:join(WorkDir, "sys"),
    User = filename:join(WorkDir, "user"),
    [ok = filelib:ensure_dir(filename:join(Dx, "x")) || Dx <- [Sys, User]],
    %% ed25519 host key, generated + PKCS#8-encoded in-process (exercises the
    %% Edwards-curve public_key codec on both VMs).
    EdKey = public_key:generate_key({namedCurve, ed25519}),
    EdPem = public_key:pem_encode([public_key:pem_entry_encode('PrivateKeyInfo', EdKey)]),
    ok = file:write_file(filename:join(Sys, "ssh_host_ed25519_key"), EdPem),
    {ok, D} = ssh:daemon(0, [{system_dir, Sys}, {user_dir, User},
        {auth_methods, "password"}, {user_passwords, [{"bob", "secret"}]},
        {tcpip_tunnel_in, true}, {tcpip_tunnel_out, true}]),
    {ok, DI} = ssh:daemon_info(D),
    Port = proplists:get_value(port, DI),
    Base = [{user, "bob"}, {password, "secret"}, {user_dir, User}, {user_interaction, false}],

    %% A plain TCP echo target both tunnels forward to.
    {ok, TgtL} = gen_tcp:listen(0, [binary, {active,false}, {reuseaddr,true}, {ip,{127,0,0,1}}]),
    {ok, TgtPort} = inet:port(TgtL),
    spawn(fun() -> echo_accept(TgtL) end),

    {ok, Conn} = ssh:connect("127.0.0.1", Port, Base ++ [{silently_accept_hosts, true}], 15000),

    %% Negotiated host-key algorithm (ed25519 served above).
    pr("hostkey_alg",
       case ssh:connection_info(Conn, [algorithms]) of
           [{algorithms, A}] -> proplists:get_value(hkey, A, undefined);
           Other0 -> Other0 end),

    %% Full-byte-range 64 KiB payload (spans many SSH_MSG_CHANNEL_DATA records).
    Big = list_to_binary([(X rem 256) || X <- lists:seq(0, 65535)]),

    %% direct-tcpip (local forward): client listens locally, forwards through ssh.
    pr("direct_tcpip",
       case ssh:tcpip_tunnel_to_server(Conn, "127.0.0.1", 0, "127.0.0.1", TgtPort, 15000) of
           {ok, LPort} -> hash_roundtrip(LPort, Big);
           E1 -> E1 end),

    %% forwarded-tcpip (remote forward): server listens, forwards back to client.
    pr("forwarded_tcpip",
       case ssh:tcpip_tunnel_from_server(Conn, "127.0.0.1", 0, "127.0.0.1", TgtPort, 15000) of
           {ok, RPort} -> hash_roundtrip(RPort, Big);
           E2 -> E2 end),

    ssh:close(Conn),

    %% host-key: known_hosts was written by the first (silent-accept) connect.
    KH = filename:join(User, "known_hosts"),
    pr("known_hosts_written", filelib:is_regular(KH)),

    %% reverify against the persisted key, no prompt -> must succeed.
    R2 = ssh:connect("127.0.0.1", Port, Base ++ [{silently_accept_hosts, false}], 15000),
    pr("known_host_reverify", conn_ok(R2)),
    close_if(R2),

    %% corrupt the stored key -> genuine host-key MISMATCH -> rejected (no prompt).
    corrupt_known_hosts(KH),
    R3 = ssh:connect("127.0.0.1", Port, Base ++ [{silently_accept_hosts, false}], 15000),
    pr("known_host_mismatch", mismatch_class(R3)),
    close_if(R3),
    halt(0).

%% A trivial TCP echo server: accept, then mirror every chunk back.
echo_accept(L) ->
    case gen_tcp:accept(L) of
        {ok, S} -> spawn(fun() -> echo_loop(S) end), echo_accept(L);
        _ -> ok end.
echo_loop(S) ->
    case gen_tcp:recv(S, 0, 5000) of
        {ok, Dt} -> gen_tcp:send(S, Dt), echo_loop(S);
        _ -> gen_tcp:close(S) end.

%% Send Msg through the tunnel's local port, read back byte_size(Msg) bytes,
%% and report {size, equal?, sha256-hex} so the line is deterministic.
hash_roundtrip(Port, Msg) ->
    case gen_tcp:connect("127.0.0.1", Port, [binary, {active,false}], 5000) of
        {ok, S} ->
            ok = gen_tcp:send(S, Msg),
            R = recv_n(S, byte_size(Msg), <<>>),
            gen_tcp:close(S),
            case R of
                {ok, Got} ->
                    {byte_size(Got), Got =:= Msg,
                     binary:encode_hex(crypto:hash(sha256, Got))};
                E -> E end;
        E -> E end.
recv_n(_S, 0, Acc) -> {ok, Acc};
recv_n(S, N, Acc) ->
    case gen_tcp:recv(S, 0, 5000) of
        {ok, D} -> recv_n(S, max(0, N - byte_size(D)), <<Acc/binary, D/binary>>);
        E -> E end.

conn_ok({ok, C}) when is_pid(C) -> ok;
conn_ok({error, _}=E) -> E.
mismatch_class({ok, _}) -> unexpected_ok;
mismatch_class({error, _}) -> rejected.
close_if({ok, C}) -> ssh:close(C);
close_if(_) -> ok.

%% Flip two interior base64 chars of each known_hosts key field so the stored
%% host key no longer matches what the daemon presents (still valid base64).
corrupt_known_hosts(KH) ->
    {ok, Bin} = file:read_file(KH),
    Lines = [corrupt_line(L) || L <- binary:split(Bin, <<"\n">>, [global])],
    file:write_file(KH, lists:join(<<"\n">>, Lines)).
corrupt_line(<<>>) -> <<>>;
corrupt_line(Line) ->
    case binary:split(Line, <<" ">>, [global]) of
        [Host, Type, Key | Rest] ->
            iolist_to_binary(lists:join(<<" ">>, [Host, Type, flip(Key) | Rest]));
        _ -> Line end.
flip(Key) when byte_size(Key) > 20 ->
    A = binary:at(Key, 10), B = binary:at(Key, 11),
    <<H:10/binary, _, _, T/binary>> = Key,
    <<H/binary, B, A, T/binary>>;
flip(Key) -> Key.

pr(Tag, Val) -> io:format("~s=~0p~n", [Tag, Val]).
"##;

/// Write the shared probe into a tempdir and return its path.
fn write_probe() -> PathBuf {
    let dir = tempdir("probe");
    let script = dir.join("tunnel_probe.escript");
    std::fs::write(&script, TUNNEL_PROBE).expect("write tunnel probe escript");
    script
}

/// Run the probe and return its normalized, sorted `tag=...` result lines (the
/// ssh/crypto report noise on stderr is dropped) -- or `Err(diagnostic)` when no
/// result line was produced. A fresh work dir per run keeps the runs
/// independent. The OTP oracle treats an empty result as fatal; the DREAM side
/// treats it as a candidate transient cliff (see `is_transient_cliff`).
fn run_probe(mut cmd: Command, script: &Path, tag: &str) -> Result<Vec<String>, String> {
    let work = tempdir(tag);
    let out = cmd
        .arg(script)
        .arg(&work)
        .output()
        .unwrap_or_else(|e| panic!("spawn {tag} tunnel probe: {e}"));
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
    if lines.is_empty() {
        return Err(format!(
            "{tag} tunnel probe produced no result lines (exit={:?})\nstdout:\n{stdout}\nstderr:\n{}",
            out.status.code(),
            String::from_utf8_lossy(&out.stderr),
        ));
    }
    Ok(lines)
}

/// True when a DREAM probe outcome is a TRANSIENT artifact of the
/// single-scheduler reader-starvation / dispatch cliff (R6 / Gate-2, see
/// `docs/crates/dreamvm-sched.md`) rather than a real forwarding/host-key
/// result. Under full-workspace parallel load the in-VM gen_tcp reader task
/// starves and the leading `{ok, Conn} = ssh:connect(...)` badmatch-crashes the
/// escript (so NO result lines are printed -- an `Err` here), or a per-`tag`
/// connect/tunnel line carries `timeout` / `"Protocol error"` / `closed`. None
/// of these is a forwarding/host-key VERDICT (an integrity hash, a host-key
/// reverify `ok` / mismatch `rejected`), so retrying a fresh one-shot run cannot
/// mask a wrong verdict -- only an unreachable/stalled connect is retried.
fn is_transient_cliff(result: &Result<Vec<String>, String>) -> bool {
    match result {
        // The leading `{ok,Conn}=ssh:connect` badmatch-crashed: no lines at all.
        Err(_) => true,
        // A `tag=...` line whose value is a bare transient-cliff token (the
        // connect/tunnel returned `{error,timeout|closed|"Protocol error"}`
        // instead of an integrity/verdict result).
        Ok(lines) => lines.iter().any(|l| {
            l.ends_with("={error,timeout}")
                || l.ends_with("={error,closed}")
                || l.ends_with(r#"={error,"Protocol error"}"#)
        }),
    }
}

/// The differential gate: the full SSH forwarding + host-key surface must
/// produce identical results under DREAM and under C BEAM.
///
/// Self-skips cleanly (no failure) when the `mise`-pinned OTP 29.0.1 is not
/// installed, so a box without `mise install` does not red the suite.
#[test]
fn dream_ssh_tunnel_and_hostkey_match_otp() {
    let Some(otp_root) = mise_otp_root() else {
        eprintln!(
            "skip: dream_ssh_tunnel_and_hostkey_match_otp requires mise OTP 29.0.1 \
             (run `mise install`)"
        );
        return;
    };

    let probe = write_probe();

    // OTP oracle: the exact result lines DREAM must reproduce. OTP never hits the
    // cliff, so an empty result here is a genuine failure -- unwrap it.
    let otp_lines = run_probe(Command::new(otp_bin(&otp_root, "escript")), &probe, "otp")
        .expect("OTP tunnel/host-key oracle must produce result lines");

    // DREAM: both ends of every tunnel + the host-key flow in one DREAM VM over
    // loopback, consuming OTP's own ssh `.beam` from the install tree. Retry ONLY
    // a transient cliff outcome (see `is_transient_cliff`) on a small scaled
    // backoff; a real result set is diffed below, so a genuine forwarding /
    // host-key divergence still fails loud.
    const MAX_ATTEMPTS: u32 = 4;
    let mut dream_result = Err(String::new());
    for attempt in 1..=MAX_ATTEMPTS {
        let mut dream_cmd = Command::new(dream_bin());
        dream_cmd
            .arg("escript")
            .env("DREAM_OTP_ROOT", &otp_root)
            .env("RUST_LOG", "off");
        dream_result = run_probe(dream_cmd, &probe, "dream");
        if !is_transient_cliff(&dream_result) || attempt == MAX_ATTEMPTS {
            break;
        }
        eprintln!(
            "retry: DREAM tunnel/host-key probe hit the transient reader-starvation \
             cliff; attempt {attempt}/{MAX_ATTEMPTS}"
        );
        std::thread::sleep(std::time::Duration::from_millis(500 * u64::from(attempt)));
    }
    let dream_lines = dream_result.unwrap_or_else(|diag| {
        panic!("DREAM tunnel/host-key probe never produced result lines:\n{diag}")
    });

    assert_eq!(
        dream_lines,
        otp_lines,
        "DREAM SSH forwarding/host-key surface diverged from C BEAM.\nDREAM:\n{}\nOTP:\n{}",
        dream_lines.join("\n"),
        otp_lines.join("\n"),
    );
}
